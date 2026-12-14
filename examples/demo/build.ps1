#Requires -Version 7
<#
.SYNOPSIS
Builds what the 60-second demo needs: the app (dx11-spin.exe) and five builds
of its mod (demo_mod.dll). Runs no app and starts no vink session.

.DESCRIPTION
Writes, in the work folder:
  app\dx11-spin.exe               the "game", the same for every build
  builds\v1..v5\demo_mod.dll      the mod: 1 and 2 good, 3 and 4 with the bug, 5 with the fix
  staging\                        where demo.ps1 puts the build that the next generation takes
  profiles\dx11-spin-demo.toml    the profile, with these paths filled in

An elevated agent only starts the exact app that an administrator allowed,
with the same arguments: allow the profile after this (see README.md).

.EXAMPLE
pwsh examples/demo/build.ps1
pwsh examples/demo/build.ps1 -WorkDir D:\vink-demo -ReplaceApp
#>
param(
    # Folder for the app, the builds and the profile. Default: target\demo in the repository.
    [string] $WorkDir,
    # Cargo's target folder. Default: $env:CARGO_TARGET_DIR, else <WorkDir>\cargo.
    [string] $CargoTargetDir,
    # Build the app again even if <WorkDir>\app\dx11-spin.exe exists. Its SHA-256
    # changes, so allow it again, and the generations made with the old one no longer run.
    [switch] $ReplaceApp
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
if (-not $WorkDir) { $WorkDir = Join-Path $repo 'target\demo' }
if (-not $CargoTargetDir) {
    $CargoTargetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $WorkDir 'cargo' }
}
$manifest = Join-Path $repo 'examples\dx11-spin\Cargo.toml'

# Each build, and whether it has the bug (the `regression` feature of demo-mod).
$builds = @(
    @{ N = 1; Bug = $false }
    @{ N = 2; Bug = $false }
    @{ N = 3; Bug = $true }
    @{ N = 4; Bug = $true }
    @{ N = 5; Bug = $false }
)

function Invoke-Cargo([string[]] $Arguments) {
    & cargo @Arguments
    if ($LASTEXITCODE -ne 0) { throw "cargo $($Arguments -join ' ') failed with $LASTEXITCODE" }
}

foreach ($dir in 'app', 'staging', 'profiles', 'builds') {
    New-Item -ItemType Directory -Force -Path (Join-Path $WorkDir $dir) | Out-Null
}
$WorkDir = (Resolve-Path $WorkDir).Path
$release = Join-Path $CargoTargetDir 'release'

# The app.
$exe = Join-Path $WorkDir 'app\dx11-spin.exe'
if ((Test-Path $exe) -and -not $ReplaceApp) {
    Write-Host "Kept $exe (-ReplaceApp builds it again)."
} else {
    Invoke-Cargo @('build', '--release', '--locked', '--manifest-path', $manifest, '-p', 'dx11-spin', '--target-dir', $CargoTargetDir)
    Copy-Item (Join-Path $release 'dx11-spin.exe') $exe -Force
    Write-Host "App: $exe"
}

# The builds of the mod. DEMO_MOD_BUILD goes into the file, so each build is a
# file of its own and a generation of its own.
$before = $env:DEMO_MOD_BUILD
try {
    foreach ($build in $builds) {
        $n = $build.N
        $env:DEMO_MOD_BUILD = "$n"
        $cargoArgs = @('build', '--release', '--locked', '--manifest-path', $manifest, '-p', 'demo-mod', '--target-dir', $CargoTargetDir)
        if ($build.Bug) { $cargoArgs += @('--features', 'regression') }
        Invoke-Cargo $cargoArgs
        $out = Join-Path $WorkDir "builds\v$n"
        New-Item -ItemType Directory -Force -Path $out | Out-Null
        Copy-Item (Join-Path $release 'demo_mod.dll') (Join-Path $out 'demo_mod.dll') -Force
        $what = if ($build.Bug) { 'with the bug' } else { 'good' }
        Write-Host "Build ${n}: $out ($what)"
    }
} finally {
    $env:DEMO_MOD_BUILD = $before
}

# The profile, with forward slashes so that TOML needs no escapes.
$template = Get-Content -Raw (Join-Path $PSScriptRoot 'dx11-spin-demo.toml')
$text = $template.Replace('@APP_EXE@', $exe.Replace('\', '/')).Replace('@STAGING@', (Join-Path $WorkDir 'staging').Replace('\', '/'))
$profilePath = Join-Path $WorkDir 'profiles\dx11-spin-demo.toml'
[IO.File]::WriteAllText($profilePath, $text)
Write-Host "Profile: $profilePath"

Write-Host ''
Write-Host 'Next, with an elevated agent, allow the app as the profile starts it (Windows asks for approval):'
Write-Host "  vink allow add `"$profilePath`""
Write-Host 'Then run the demo:'
Write-Host "  pwsh `"$(Join-Path $PSScriptRoot 'demo.ps1')`" -WorkDir `"$WorkDir`""
