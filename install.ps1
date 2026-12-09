<#
.SYNOPSIS
    Installs, updates, or uninstalls vink for the current user.

.DESCRIPTION
    Downloads a vink release from GitHub, verifies its SHA-256 checksum,
    installs it to %LOCALAPPDATA%\Programs\vink, adds that folder to the user
    PATH, and copies the example profiles to %APPDATA%\vink\profiles without
    overwriting existing ones. No administrator rights are required.

    Quick install:
        irm https://raw.githubusercontent.com/nivek-sh/vink/main/install.ps1 | iex

    With parameters:
        & ([scriptblock]::Create((irm https://raw.githubusercontent.com/nivek-sh/vink/main/install.ps1))) -Version v0.1.0-alpha.2

.PARAMETER Version
    Release tag to install, such as v0.1.0-alpha.2. Defaults to the newest
    stable release, or the newest prerelease if no stable release exists.

.PARAMETER Prerelease
    Install the newest release even if it is a prerelease.

.PARAMETER InstallDir
    Installation folder. Defaults to %LOCALAPPDATA%\Programs\vink.

.PARAMETER NoPath
    Do not add the installation folder to the user PATH.

.PARAMETER Uninstall
    Remove vink, its autostart entries, and its PATH entry. User profiles in
    %APPDATA%\vink are kept.
#>
[CmdletBinding()]
param(
    [string]$Version,
    [switch]$Prerelease,
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\vink'),
    [switch]$NoPath,
    [switch]$Uninstall
)

# Run in a child scope so `irm | iex` does not change the caller's session settings.
& {
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Set-StrictMode -Version Latest

$Repo = 'nivek-sh/vink'
$OldSuffix = '.vink-old'

function Write-Step([string]$Message) {
    Write-Host "==> $Message" -ForegroundColor Cyan
}

function Get-UserPath {
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment')
    try {
        # Read the raw value so %VARIABLES% are preserved when writing it back.
        return [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    } finally {
        $key.Close()
    }
}

function Set-UserPath([string]$Value) {
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
    try {
        $key.SetValue('Path', $Value, [Microsoft.Win32.RegistryValueKind]::ExpandString)
    } finally {
        $key.Close()
    }
    # Setting any user variable through .NET broadcasts WM_SETTINGCHANGE, so
    # Explorer and new terminals pick up the new PATH without signing out.
    [Environment]::SetEnvironmentVariable('VINK_INSTALLER_REFRESH', '1', 'User')
    [Environment]::SetEnvironmentVariable('VINK_INSTALLER_REFRESH', $null, 'User')
}

function Test-SamePath([string]$A, [string]$B) {
    $expanded = [Environment]::ExpandEnvironmentVariables($A).TrimEnd('\')
    return $expanded -ieq $B.TrimEnd('\')
}

function Add-ToUserPath([string]$Dir) {
    $entries = @((Get-UserPath) -split ';' | Where-Object { $_ })
    if ($entries | Where-Object { Test-SamePath $_ $Dir }) {
        return $false
    }
    Set-UserPath (($entries + $Dir) -join ';')
    return $true
}

function Remove-FromUserPath([string]$Dir) {
    $entries = @((Get-UserPath) -split ';' | Where-Object { $_ })
    $kept = @($entries | Where-Object { -not (Test-SamePath $_ $Dir) })
    if ($kept.Count -eq $entries.Count) {
        return $false
    }
    Set-UserPath ($kept -join ';')
    return $true
}

function Test-Administrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    return ([Security.Principal.WindowsPrincipal]$identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Get-AutostartTargets {
    # Standard autostart (0.1.0-alpha.10+): a Run entry starting the vinkw.exe
    # next to the vink.exe that registered it.
    $runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    $run = (Get-ItemProperty -LiteralPath $runKey -Name 'vink-child-agent' -ErrorAction SilentlyContinue).'vink-child-agent'
    if ($run -and $run -match '^"([^"]+)"') {
        [pscustomobject]@{ Launcher = "$runKey\vink-child-agent"; Exe = (Join-Path (Split-Path -Parent $Matches[1]) 'vink.exe') }
    }
    # Older launchers embed the path of the vink.exe that registered them.
    $launchers = @(
        (Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Startup\vink-child-agent.vbs'),
        (Join-Path $env:LOCALAPPDATA 'vink\vink-child-agent.vbs')
    )
    foreach ($launcher in $launchers) {
        if (Test-Path -LiteralPath $launcher) {
            $match = Select-String -LiteralPath $launcher -Pattern '"""([^"]+\.exe)""' | Select-Object -First 1
            if ($match) {
                [pscustomobject]@{ Launcher = $launcher; Exe = $match.Matches[0].Groups[1].Value }
            }
        }
    }
    # Elevated autostart runs a protected copy in Program Files and records
    # which user installation registered it.
    $marker = Join-Path (Get-ElevatedDir) 'installed-from.txt'
    if (Test-Path -LiteralPath $marker) {
        [pscustomobject]@{ Launcher = $marker; Exe = (Get-Content -LiteralPath $marker -Raw).Trim() }
    }
}

function Get-ElevatedDir {
    $root = if ($env:ProgramW6432) { $env:ProgramW6432 } else { $env:ProgramFiles }
    return Join-Path $root 'vink'
}

function Get-ElevatedVersion {
    $elevatedExe = Join-Path (Get-ElevatedDir) 'vink.exe'
    if (Test-Path -LiteralPath $elevatedExe) {
        return (& $elevatedExe --version)
    }
    return $null
}

function Move-Aside([string]$Path) {
    # A running .exe cannot be overwritten, but it can be renamed.
    $backup = "$Path$OldSuffix"
    if (Test-Path -LiteralPath $backup) {
        try { Remove-Item -LiteralPath $backup -Force } catch { $backup = "$Path$OldSuffix.$PID" }
    }
    Move-Item -LiteralPath $Path -Destination $backup -Force
}

function Select-Release {
    $headers = @{ Accept = 'application/vnd.github+json'; 'X-GitHub-Api-Version' = '2022-11-28' }
    if ($Version) {
        $tag = if ($Version.StartsWith('v')) { $Version } else { "v$Version" }
        return Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/tags/$tag" -Headers $headers -UseBasicParsing
    }
    # GitHub lists releases newest first; /releases/latest skips prereleases.
    # Assign first: Invoke-RestMethod writes a JSON array to the pipeline as a
    # single object, so piping it directly would filter the whole array at once.
    $all = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases?per_page=50" -Headers $headers -UseBasicParsing
    $releases = @($all | Where-Object { -not $_.draft })
    $stable = @($releases | Where-Object { -not $_.prerelease })
    if (-not $Prerelease -and $stable.Count -gt 0) {
        return $stable[0]
    }
    if ($releases.Count -eq 0) {
        throw "No releases of vink were found in $Repo."
    }
    if (-not $Prerelease) {
        Write-Host "No stable release yet; installing the newest prerelease." -ForegroundColor Yellow
    }
    return $releases[0]
}

function Install-Vink {
    if ([Environment]::Is64BitOperatingSystem -eq $false) {
        throw 'vink requires 64-bit Windows.'
    }

    $hadInstall = Test-Path -LiteralPath (Join-Path $InstallDir 'vink.exe')

    Write-Step 'Finding the release'
    $release = Select-Release
    $tag = $release.tag_name
    $archiveName = "vink-$tag-windows-x64.zip"
    $archiveAsset = $release.assets | Where-Object { $_.name -eq $archiveName } | Select-Object -First 1
    $sumsAsset = $release.assets | Where-Object { $_.name -eq 'SHA256SUMS.txt' } | Select-Object -First 1
    if (-not $archiveAsset) { throw "Release $tag has no $archiveName asset." }
    if (-not $sumsAsset) { throw "Release $tag has no SHA256SUMS.txt; refusing to install an unverified download. Try a newer release." }

    $work = Join-Path ([IO.Path]::GetTempPath()) "vink-install-$PID"
    if (Test-Path -LiteralPath $work) { Remove-Item -LiteralPath $work -Recurse -Force }
    New-Item -ItemType Directory -Path $work | Out-Null
    try {
        Write-Step "Downloading vink $tag"
        $archive = Join-Path $work $archiveName
        $sums = Join-Path $work 'SHA256SUMS.txt'
        Invoke-WebRequest -Uri $sumsAsset.browser_download_url -OutFile $sums -UseBasicParsing
        Invoke-WebRequest -Uri $archiveAsset.browser_download_url -OutFile $archive -UseBasicParsing

        Write-Step 'Verifying the SHA-256 checksum'
        $expected = Get-Content -LiteralPath $sums | ForEach-Object {
            $parts = $_ -split '\s+', 2
            if ($parts.Count -eq 2 -and $parts[1].TrimStart('*') -eq $archiveName) { $parts[0].ToLowerInvariant() }
        } | Select-Object -First 1
        if (-not $expected) { throw "SHA256SUMS.txt has no entry for $archiveName." }
        $actual = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actual -ne $expected) { throw "Checksum mismatch for ${archiveName}: expected $expected, got $actual." }

        $staging = Join-Path $work 'staging'
        Expand-Archive -LiteralPath $archive -DestinationPath $staging
        if (-not (Test-Path -LiteralPath (Join-Path $staging 'vink.exe'))) { throw 'The release archive does not contain vink.exe.' }

        Write-Step "Installing to $InstallDir"
        New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
        Get-ChildItem -LiteralPath $staging -Recurse -File | ForEach-Object {
            $relative = $_.FullName.Substring($staging.Length).TrimStart('\')
            $dest = Join-Path $InstallDir $relative
            New-Item -ItemType Directory -Path (Split-Path -Parent $dest) -Force | Out-Null
            if (Test-Path -LiteralPath $dest) { Move-Aside $dest }
            Copy-Item -LiteralPath $_.FullName -Destination $dest
        }
    } finally {
        Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
    }

    $userProfiles = Join-Path $env:APPDATA 'vink\profiles'
    New-Item -ItemType Directory -Path $userProfiles -Force | Out-Null
    Get-ChildItem -LiteralPath (Join-Path $InstallDir 'profiles') -Filter '*.toml' -ErrorAction SilentlyContinue | ForEach-Object {
        $dest = Join-Path $userProfiles $_.Name
        if (-not (Test-Path -LiteralPath $dest)) {
            Copy-Item -LiteralPath $_.FullName -Destination $dest
            Write-Host "    Added example profile $dest"
        }
    }

    if (-not $NoPath) {
        if (Add-ToUserPath $InstallDir) {
            Write-Step 'Added vink to your user PATH'
        }
        if (-not (($env:Path -split ';') | Where-Object { $_ -and (Test-SamePath $_ $InstallDir) })) {
            $env:Path = "$env:Path;$InstallDir"
        }
    }

    $exe = Join-Path $InstallDir 'vink.exe'
    $installed = & $exe --version
    Write-Host ''
    Write-Host "Installed $installed to $InstallDir" -ForegroundColor Green
    Write-Host "Edit your profiles in $userProfiles"

    $stale = @(Get-AutostartTargets | Where-Object { -not (Test-SamePath $_.Exe $exe) })
    if ($stale.Count -gt 0) {
        Write-Host ''
        Write-Host 'Your vink autostart still points to another vink.exe:' -ForegroundColor Yellow
        $stale | ForEach-Object { Write-Host "    $($_.Exe)" }
        Write-Host 'Register it again with the installed version (--elevated asks Windows for administrator approval):'
        Write-Host '    vink autostart install --elevated'
    } elseif ((Get-ElevatedVersion) -and (Get-ElevatedVersion) -ne $installed) {
        Write-Host ''
        Write-Host "The elevated agent in $(Get-ElevatedDir) still runs $(Get-ElevatedVersion)." -ForegroundColor Yellow
        Write-Host 'Update it (Windows asks for administrator approval):'
        Write-Host '    vink autostart install --elevated'
    } elseif (-not (Get-AutostartTargets)) {
        Write-Host ''
        Write-Host 'Next steps (see the README for details):'
        Write-Host '    vink init                  # one UAC prompt; add --elevated for admin apps'
    }
    if ($hadInstall) {
        Write-Host ''
        Write-Host 'If a vink session was running, restart it with `vink shutdown` and `vink up` to use the new version.'
        Write-Host 'Next time, `vink update --restart` does this for you.'
    }
    if (-not $NoPath) {
        Write-Host ''
        Write-Host 'Open a new terminal to use `vink` from any folder.'
    }
}

function Uninstall-Vink {
    $exe = Join-Path $InstallDir 'vink.exe'
    if (Test-Path -LiteralPath $exe) {
        Write-Step 'Stopping vink'
        & $exe shutdown | Out-Null

        # Autostart is registered per user, not per install: only remove it
        # when it launches the vink.exe being uninstalled.
        $targets = @(Get-AutostartTargets)
        if (@($targets | Where-Object { Test-SamePath $_.Exe $exe }).Count -gt 0) {
            $status = & $exe autostart status | ConvertFrom-Json
            if ($status.elevated_task_installed -and -not (Test-Administrator)) {
                throw 'The elevated vink autostart task is installed. Run the uninstall from an administrator PowerShell so it can be removed.'
            }
            Write-Step 'Removing autostart'
            & $exe autostart remove | Out-Null
        } elseif ($targets.Count -gt 0) {
            Write-Host "    Autostart launches another vink.exe ($($targets[0].Exe)); left unchanged."
        }
    }

    if (Remove-FromUserPath $InstallDir) {
        Write-Step 'Removed vink from your user PATH'
    }

    if (Test-Path -LiteralPath $InstallDir) {
        Write-Step "Deleting $InstallDir"
        try {
            Remove-Item -LiteralPath $InstallDir -Recurse -Force
        } catch {
            throw "Could not delete $InstallDir. Close any running vink processes (such as an MCP client using ``vink mcp``) and run the uninstall again."
        }
    }
    Write-Host ''
    Write-Host 'vink was uninstalled.' -ForegroundColor Green
    Write-Host "Your profiles in $(Join-Path $env:APPDATA 'vink') were kept. Delete that folder to remove them."
}

# Windows PowerShell 5.1 may default to TLS 1.0, which GitHub rejects.
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

if ($Uninstall) {
    Uninstall-Vink
} else {
    Install-Vink
}
}
