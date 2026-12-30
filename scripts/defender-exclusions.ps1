<#
.SYNOPSIS
  Adds or removes Microsoft Defender folder exclusions for vink and for the
  folders you name, and shows what Defender blocked there.

.DESCRIPTION
  The alpha binaries are unsigned, and Defender has quarantined them as
  machine-learning false positives. An exclusion stops that for one folder.
  Defender then scans nothing in it, so exclude only folders whose contents
  you trust: the vink install folders, or the folder where you build a mod.

  With no options it excludes the folders where vink is installed. It asks for
  administrator approval once. -Status changes nothing.

.PARAMETER Path
  More folders or files to exclude, such as the build folder of a mod or a
  local `target` folder.

.PARAMETER NoDefaults
  Leave the vink install folders out, and use only -Path.

.PARAMETER Remove
  Remove these exclusions instead of adding them.

.PARAMETER Restore
  After adding, also bring back the files that Defender quarantined in those
  folders in the last -Days days.

.PARAMETER Status
  Only show the folders, whether they are excluded, and what Defender blocked
  in them. Reading the list of exclusions needs an administrator PowerShell.

.PARAMETER Days
  How far back to look for blocked files (default 30).

.EXAMPLE
  .\defender-exclusions.ps1
  Excludes the vink install folders.

.EXAMPLE
  .\defender-exclusions.ps1 -Path D:\Games\MyGame\mods\build -Restore
  Also excludes a mod build folder, and restores what was quarantined there.

.EXAMPLE
  .\defender-exclusions.ps1 -Status
  .\defender-exclusions.ps1 -Remove
#>
[CmdletBinding()]
param(
    [string[]]$Path = @(),
    [switch]$NoDefaults,
    [switch]$Remove,
    [switch]$Restore,
    [switch]$Status,
    [int]$Days = 30,
    # Internal: the elevated copy gets the folders already resolved, because
    # an administrator account has other environment variables.
    [string]$Resolved,
    [string]$LogFile
)

$ErrorActionPreference = 'Stop'

function Write-Line([string]$Text) {
    Write-Host $Text
    if ($LogFile) { Add-Content -LiteralPath $LogFile -Value $Text -Encoding UTF8 }
}

function Test-Admin {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    (New-Object Security.Principal.WindowsPrincipal $id).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)
}

# The folders vink runs from on this PC.
function Get-VinkFolders {
    $found = @()
    $cmd = Get-Command vink.exe -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($cmd) { $found += Split-Path -Parent $cmd.Source }
    foreach ($base in $env:LOCALAPPDATA, $env:ProgramFiles) {
        if (-not $base) { continue }
        foreach ($rel in 'Programs\vink', 'vink') {
            $dir = Join-Path $base $rel
            if (Test-Path -LiteralPath (Join-Path $dir 'vink.exe')) { $found += $dir }
        }
    }
    $found
}

function Resolve-Targets([string[]]$Items) {
    $seen = @{}
    foreach ($item in $Items) {
        if (-not $item) { continue }
        $full = [IO.Path]::GetFullPath($item).TrimEnd('\')
        if ($full.Length -le 2) { $full += '\' }
        $key = $full.ToLowerInvariant()
        if (-not $seen.ContainsKey($key)) { $seen[$key] = $full }
    }
    @($seen.Values | Sort-Object)
}

# An exclusion this wide would switch Defender off for most of the PC.
function Test-TooWide([string]$Target) {
    $wide = @($env:SystemDrive, $env:SystemRoot, $env:ProgramFiles, ${env:ProgramFiles(x86)},
        $env:ProgramData, $env:USERPROFILE, $env:LOCALAPPDATA, $env:APPDATA, $env:PUBLIC) |
        Where-Object { $_ } | ForEach-Object { $_.TrimEnd('\').ToLowerInvariant() }
    $t = $Target.TrimEnd('\').ToLowerInvariant()
    ($t.Length -le 2) -or ($wide -contains $t)
}

function Test-Under([string]$File, [string[]]$Targets) {
    foreach ($t in $Targets) {
        $root = $t.TrimEnd('\')
        if ($File -ieq $root -or $File.StartsWith($root + '\', [StringComparison]::OrdinalIgnoreCase)) {
            return $true
        }
    }
    $false
}

# What Defender detected or quarantined under the targets.
function Get-Blocked([string[]]$Targets, [int]$Days) {
    $filter = @{
        LogName   = 'Microsoft-Windows-Windows Defender/Operational'
        Id        = 1116, 1117
        StartTime = (Get-Date).AddDays(-$Days)
    }
    $events = @(Get-WinEvent -FilterHashtable $filter -ErrorAction SilentlyContinue)
    foreach ($e in $events) {
        $name = if ($e.Message -match '(?m)^\s*Name:\s*(.+)$') { $Matches[1].Trim() } else { '?' }
        foreach ($m in [regex]::Matches($e.Message, 'file:_([^;\r\n]+)')) {
            $file = $m.Groups[1].Value.Trim()
            if (Test-Under $file $Targets) {
                [pscustomobject]@{ When = $e.TimeCreated; Id = $e.Id; Name = $name; File = $file }
            }
        }
    }
}

function Show-Status([string[]]$Targets, [int]$Days) {
    $excluded = $null
    if (Test-Admin) {
        $excluded = @((Get-MpPreference).ExclusionPath | Where-Object { $_ })
    }
    Write-Line 'Folders:'
    foreach ($t in $Targets) {
        $state = if ($null -eq $excluded) { 'unknown (needs administrator)' }
        elseif ($excluded | Where-Object { $_.TrimEnd('\') -ieq $t.TrimEnd('\') }) { 'excluded' }
        else { 'NOT excluded' }
        Write-Line "  $t : $state"
    }
    # Defender logs the same file several times in one detection.
    $blocked = @(Get-Blocked $Targets $Days |
        Group-Object { '{0:yyyyMMddHHmm}|{1}|{2}|{3}' -f $_.When, $_.Id, $_.Name, $_.File } |
        ForEach-Object { $_.Group[0] } | Sort-Object When)
    if ($blocked.Count -eq 0) {
        Write-Line "Defender blocked nothing in them in the last $Days days."
    } else {
        Write-Line "Blocked in the last $Days days:"
        foreach ($b in $blocked) {
            $what = if ($b.Id -eq 1117) { 'action taken' } else { 'detected' }
            Write-Line ("  {0:yyyy-MM-dd HH:mm}  {1}  {2}  {3}" -f $b.When, $what, $b.Name, $b.File)
        }
    }
}

# ---- which folders -------------------------------------------------------

if ($Resolved) {
    $targets = @($Resolved -split '\|' | Where-Object { $_ })
} else {
    $items = @($Path)
    if (-not $NoDefaults) { $items += @(Get-VinkFolders) }
    $targets = @(Resolve-Targets $items)
}
if ($targets.Count -eq 0) {
    throw 'No folder to work on: vink was not found, and -Path names none.'
}
foreach ($t in $targets) {
    if (Test-TooWide $t) {
        throw "Refusing '$t': an exclusion that wide leaves most of the PC unscanned. Name the folder that holds the files."
    }
}

if ($Status) {
    Show-Status $targets $Days
    return
}

# ---- administrator -------------------------------------------------------

if (-not (Test-Admin)) {
    $log = Join-Path ([IO.Path]::GetTempPath()) ("vink-defender-{0}.log" -f [Guid]::NewGuid().ToString('N'))
    $list = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', ('"{0}"' -f $PSCommandPath),
        '-Resolved', ('"{0}"' -f ($targets -join '|')), '-LogFile', ('"{0}"' -f $log), '-Days', $Days)
    if ($Remove) { $list += '-Remove' }
    if ($Restore) { $list += '-Restore' }
    Write-Host 'Changing Defender exclusions needs administrator rights; Windows will ask for approval.'
    try {
        $proc = Start-Process powershell.exe -Verb RunAs -WindowStyle Hidden -Wait -PassThru -ArgumentList $list
    } catch {
        throw 'Administrator approval was declined, so nothing changed.'
    }
    if (Test-Path -LiteralPath $log) {
        Get-Content -LiteralPath $log -Encoding UTF8 | ForEach-Object { Write-Host $_ }
        Remove-Item -LiteralPath $log -ErrorAction SilentlyContinue
    }
    exit $proc.ExitCode
}

# ---- change --------------------------------------------------------------

try {
    foreach ($t in $targets) {
        if ($Remove) {
            Remove-MpPreference -ExclusionPath $t
            Write-Line "Removed the exclusion for $t"
        } else {
            Add-MpPreference -ExclusionPath $t
            Write-Line "Excluded $t"
        }
    }

    # Defender can refuse without an error (tamper protection or a policy).
    $now = @((Get-MpPreference).ExclusionPath | Where-Object { $_ })
    $failed = @()
    foreach ($t in $targets) {
        $present = [bool]($now | Where-Object { $_.TrimEnd('\') -ieq $t.TrimEnd('\') })
        if ($present -eq [bool]$Remove) { $failed += $t }
    }
    if ($failed.Count -gt 0) {
        throw "Defender did not apply the change for: $($failed -join ', '). Tamper protection or an organization policy may manage the exclusions."
    }

    if ($Restore -and -not $Remove) {
        $tool = Join-Path $env:ProgramFiles 'Windows Defender\MpCmdRun.exe'
        $files = @(Get-Blocked $targets $Days | Where-Object { $_.Id -eq 1117 } |
            Select-Object -ExpandProperty File -Unique |
            Where-Object { -not (Test-Path -LiteralPath $_) })
        if ($files.Count -eq 0) { Write-Line 'Nothing to restore.' }
        foreach ($f in $files) {
            & $tool -Restore -FilePath $f | Out-Null
            $state = if (Test-Path -LiteralPath $f) { 'Restored' } else { 'Could not restore' }
            Write-Line "$state $f"
        }
    }
    Show-Status $targets $Days
} catch {
    Write-Line "Error: $($_.Exception.Message)"
    exit 1
}
