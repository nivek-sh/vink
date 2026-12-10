<#
.SYNOPSIS
    Runs the parallel-instances discovery spike on one app (PLAN-SESSION-BACKENDS, phase 2c).

.DESCRIPTION
    1. Snapshots named objects, HKCU\Software and recent files.
    2. Launches the app in the vink Child Session and waits.
    3. Reports what it created and wrote.
    4. Launches a second instance and reports whether it survives, shows a
       window or a dialog, and the memory of both.
    Writes a JSON report next to -Out.

.EXAMPLE
    ./instance-spike.ps1 -Name executive -Exe 'C:\Games\vink-instances\executive-b\The Executive.exe' -Out C:\temp\spike
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Name,
    [Parameter(Mandatory)][string]$Exe,
    [string]$Cwd,
    [string[]]$Arguments = @(),
    [string]$Process,                 # process to watch (default: the exe's name)
    [string[]]$ExtraRoots = @(),      # extra folders to watch for writes (install dir is added)
    [switch]$HideRdp,                 # inject vink's shim so the app does not see Remote Desktop
    [int]$WarmupSeconds = 40,
    [int]$SecondSeconds = 30,
    [string]$Vink = "$env:LOCALAPPDATA\vink-dev\vink.exe",
    [Parameter(Mandatory)][string]$Out
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'instance-discovery.ps1')
New-Item -ItemType Directory -Force $Out | Out-Null
if (-not $Cwd) { $Cwd = Split-Path $Exe }
if (-not $Process) { $Process = [IO.Path]::GetFileNameWithoutExtension($Exe) }
$noise = '\\(zen|t3code-v2|wsl|Microsoft\\PowerShell|Microsoft\\Windows\\Recent|Microsoft\\Edge|Google|Mozilla|discord|Code|Slack|Spotify|nvtopps|Drs|claude|\.t3|npm-cache|pip|cargo|rustup)(\\|$)'

function Invoke-Vink { param([string[]]$A) $o = & $Vink @A 2>&1 | Out-String; try { $o | ConvertFrom-Json } catch { [pscustomobject]@{ raw = $o.Trim() } } }

function Get-AppWindows {
    $all = & $Vink windows --all | ConvertFrom-Json
    $all | Where-Object { $_.process_name -ieq "$Process.exe" -and $_.visible -and $_.width -gt 0 }
}

function Get-AppProcesses {
    Get-Process $Process -ErrorAction SilentlyContinue | Select-Object Id, SessionId,
        @{ n = 'mb'; e = { [int]($_.WorkingSet64 / 1MB) } }, @{ n = 'exited'; e = { $_.HasExited } }
}

$sid = (& $Vink status | ConvertFrom-Json).agent.session_id
$report = [ordered]@{ name = $Name; exe = $Exe; session = $sid }

# --- first instance -------------------------------------------------------
$objBefore = Get-NamedObjects -SessionId $sid
Export-Registry (Join-Path $Out "$Name-reg-before.reg")
$t0 = Get-Date
$launchArgs = @('launch', $Exe, '--cwd', $Cwd) + ($Arguments | ForEach-Object { '--args'; $_ })
if ($HideRdp) { $launchArgs += '--hide-rdp' }
$first = Invoke-Vink $launchArgs
$report.first_launch = $first
Start-Sleep $WarmupSeconds
$objAfter = Get-NamedObjects -SessionId $sid
Export-Registry (Join-Path $Out "$Name-reg-after.reg")
$report.first_processes = @(Get-AppProcesses)
$report.first_windows = @(Get-AppWindows | Select-Object hwnd, pid, title, width, height)
$report.named_objects = @(Compare-NamedObjects $objBefore $objAfter |
    Where-Object { $_.name -notmatch '^(SM0:|DirectInput\.|NVIDIA/|C:\*|DBWin|MSCTF|CicLoad|Ctf|ShimCache|vink)' } |
    Sort-Object scope, type, name)
$report.registry = @(Compare-Registry (Join-Path $Out "$Name-reg-before.reg") (Join-Path $Out "$Name-reg-after.reg") |
    Where-Object { $_.key -notmatch 'Explorer\\SessionInfo|Search\\JumplistData|DirectInput\\MostRecentApplication|UserAssist|BagMRU|Bags\\' })
$roots = @(Get-DefaultRoots) + $ExtraRoots + (Split-Path $Exe)
$report.files = @(Snapshot-Files -Roots $roots -Since $t0 | Where-Object { $_.path -notmatch $noise })
$win = $report.first_windows | Sort-Object { $_.width * $_.height } -Descending | Select-Object -First 1
if ($win) { & $Vink screenshot --hwnd $win.hwnd --client-area --max-width 480 --out (Join-Path $Out "$Name-first.png") | Out-Null }

# --- second instance ------------------------------------------------------
$beforeIds = @($report.first_processes.Id)
$second = Invoke-Vink $launchArgs
$report.second_launch = $second
Start-Sleep $SecondSeconds
$procs = @(Get-AppProcesses)
$report.second_processes = $procs
$wins = @(Get-AppWindows | Select-Object hwnd, pid, title, width, height)
$report.second_windows = $wins
$newIds = @($procs.Id | Where-Object { $beforeIds -notcontains $_ })
$report.second_alive = $newIds.Count -gt 0
foreach ($w in ($wins | Where-Object { $newIds -contains $_.pid })) {
    $png = Join-Path $Out "$Name-second-$($w.hwnd).png"
    & $Vink screenshot --hwnd $w.hwnd --max-width 480 --out $png | Out-Null
    $ocr = & $Vink ocr --hwnd $w.hwnd 2>&1 | Out-String
    $text = ([regex]::Matches($ocr, '"text":\s*"([^"]*)"') | Select-Object -First 1).Groups[1].Value
    $w | Add-Member -NotePropertyName text -NotePropertyValue $text
}
$report.first_still_alive = @($procs.Id | Where-Object { $beforeIds -contains $_ }).Count -gt 0

# --- clean up -------------------------------------------------------------
& $Vink kill --process "$Process.exe" | Out-Null
$report | ConvertTo-Json -Depth 6 | Set-Content (Join-Path $Out "$Name.json")
$report | ConvertTo-Json -Depth 6
