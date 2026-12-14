#Requires -Version 7
<#
.SYNOPSIS
The 60-second demo of vink, end to end: the same steps on two builds, where
they part, which build broke it, the fix and its check, and a report.

.DESCRIPTION
Run build.ps1 first. With an elevated agent, allow the profile it writes.

Acts (pass -Pause to wait for Enter before each, to film them):
  1. Setup: four generations (builds 1-4 of the mod), and a bug report: the
     steps recorded on build 4, where the app crashes, kept as a case.
  2. The same steps on build 2 (copy a) and build 4 (copy b): vink shadow.
  3. Diagnosis: the crash of copy b, then vink bisect over builds 1-4.
  4. The fix: build 5 becomes a generation.
  5. Check: vink repeat with build 5, and vink shadow with builds 2 and 5.
  6. vink report: one page with the case, build 4 and build 5.

Everything goes to a new folder in <WorkDir>\results. The script starts only
copies of the dx11-spin-demo profile, through `vink run` and the case
commands, and at the end stops them and removes their instances, saved
states, generations and case (-Keep leaves those). The run records stay in
`vink runs --history`.

.EXAMPLE
pwsh examples/demo/demo.ps1
pwsh examples/demo/demo.ps1 -Pause -BisectTimes 2
#>
param(
    # The folder that build.ps1 wrote. Default: target\demo in the repository.
    [string] $WorkDir,
    # The vink command to use.
    [string] $Vink = 'vink',
    # The steps: keys for the green square. The 7th takes it over the edge of the map.
    [string[]] $Keys = @('Right', 'Right', 'Down', 'Right', 'Right', 'Right', 'Right'),
    # Longest wait, in a case, for each window and check and for the crash (vink's default: 15000).
    [int] $TimeoutMs = 5000,
    # How many times a build must go well for vink bisect to call it good.
    [int] $BisectTimes = 3,
    # How many times vink repeat does the case with the fix.
    [int] $RepeatTimes = 3,
    # Do not open `vink view` with both copies.
    [switch] $NoView,
    # Wait for Enter before each act.
    [switch] $Pause,
    # Keep the generations, saved states, instances and case at the end.
    [switch] $Keep,
    # Open the report in the browser at the end.
    [switch] $OpenReport
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
if (-not $WorkDir) { $WorkDir = Join-Path $repo 'target\demo' }
$WorkDir = (Resolve-Path $WorkDir).Path
$Vink = (Get-Command $Vink -CommandType Application).Source

$name = 'dx11-spin-demo'
$prof = Join-Path $WorkDir "profiles\$name.toml"
$appExe = Join-Path $WorkDir 'app\dx11-spin.exe'
$staging = Join-Path $WorkDir 'staging'
foreach ($file in @($prof, $appExe) + (1..5 | ForEach-Object { Join-Path $WorkDir "builds\v$_\demo_mod.dll" })) {
    if (-not (Test-Path $file)) { throw "$file is missing: run build.ps1 first." }
}
$results = Join-Path $WorkDir ('results\' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
New-Item -ItemType Directory -Path $results | Out-Null
$recording = Join-Path $results 'steps.jsonl'

$script:ids = [ordered]@{}      # alias (v1..v5) => generation id
$script:case = $null
$script:recordingOn = $false
$script:view = $null

# Runs vink with JSON output. Fails unless the exit code is one of $Ok.
function Invoke-Vink([string[]] $Arguments, [int[]] $Ok = @(0)) {
    $text = (& $Vink @Arguments) -join "`n"
    $code = $LASTEXITCODE
    $json = $null
    if ($text.Trim()) {
        try { $json = $text | ConvertFrom-Json -Depth 100 } catch { $json = $null }
    }
    if ($code -notin $Ok) { throw "vink $($Arguments -join ' ') exited with $code`n$text" }
    [pscustomobject]@{ Code = $code; Json = $json; Text = $text }
}

function Start-Act([string] $Title) {
    Write-Host ''
    Write-Host "== $Title" -ForegroundColor Cyan
    if ($Pause) { Read-Host '   Press Enter to start' | Out-Null }
}

function Write-Line([string] $Text) { Write-Host "   $Text" }

# "build 3" for a generation id, or its start.
function Get-BuildName([string] $Id) {
    foreach ($alias in $script:ids.Keys) {
        $full = $script:ids[$alias]
        if ($Id -and ($full.StartsWith($Id) -or $Id.StartsWith($full))) { return "build $($alias.Substring(1)) ($Id)" }
    }
    return $Id
}

# The first object under $Node that has an exception_code: a crash report.
function Find-Crash($Node) {
    if ($null -eq $Node -or $Node -is [string] -or $Node -is [ValueType]) { return $null }
    if ($Node -is [System.Collections.IEnumerable]) {
        foreach ($item in $Node) { $found = Find-Crash $item; if ($found) { return $found } }
        return $null
    }
    if ($Node.PSObject.Properties['exception_code']) { return $Node }
    foreach ($p in $Node.PSObject.Properties) { $found = Find-Crash $p.Value; if ($found) { return $found } }
    return $null
}

function New-Generation([int] $N) {
    Copy-Item (Join-Path $WorkDir "builds\v$N\demo_mod.dll") (Join-Path $staging 'demo_mod.dll') -Force
    $g = (Invoke-Vink @('generation', 'create', '--profile', $prof, '--alias', "v$N")).Json
    $script:ids["v$N"] = $g.id
    Write-Line "build $N -> generation $($g.id)"
}

# Stops the copy, gives it the generation and an empty state, and launches it.
function Start-Copy([string] $Instance, [string] $Generation) {
    Invoke-Vink @('run', '--profile', $prof, '--instance', $Instance, '--generation', $Generation, '--clean-state') | Out-Null
    Write-Line "copy $Instance runs $(Get-BuildName $script:ids[$Generation])"
}

function Stop-Copy([string] $Instance) {
    Invoke-Vink @('stop', '--profile', $prof, '--instance', $Instance) -Ok 0, 1, 2 | Out-Null
}

function Wait-Crash([string] $Instance, [int] $Seconds = 15) {
    $deadline = (Get-Date).AddSeconds($Seconds)
    do {
        $crash = Find-Crash (Invoke-Vink @('health', '--profile', $prof, '--instance', $Instance) -Ok 0, 1, 2).Json
        if ($crash) { return $crash }
        Start-Sleep -Milliseconds 500
    } while ((Get-Date) -lt $deadline)
    return $null
}

function Open-View {
    if ($NoView -or $script:view) { return }
    $viewArgs = @('view', '--profile', "`"$prof`"", '--instance', 'a', '--instance', 'b')
    $script:view = Start-Process -FilePath $Vink -ArgumentList $viewArgs -NoNewWindow -PassThru
    Start-Sleep -Seconds 2
}

function Close-View {
    if ($script:view -and -not $script:view.HasExited) { Stop-Process -Id $script:view.Id -ErrorAction SilentlyContinue }
    $script:view = $null
}

function Invoke-Shadow([string] $Out) {
    $s = (Invoke-Vink @('shadow', $recording, '--profile', $prof, '--instance', 'a', '--instance', 'b', '--out', $Out) -Ok 0, 1, 2).Json
    switch ($s.outcome) {
        'different' {
            $d = $s.difference
            Write-Line "Different after step $($d.step) ($($d.kind)): $($d.what)"
            Write-Line "  a: $($d.a)"
            Write-Line "  b: $($d.b)"
        }
        'equal' { Write-Line "Equal: $($s.steps_to_do) steps, the same in both copies at $($s.equal_checkpoints) comparisons" }
        default { Write-Line "Not comparable: $($s.not_comparable.message)" }
    }
    return $s
}

function Save-Text([string] $Path, [string] $Text) { [IO.File]::WriteAllText($Path, $Text) }

function Remove-DemoLeftovers {
    if ($script:recordingOn) { Invoke-Vink @('record', 'stop') -Ok 0, 1, 2 | Out-Null }
    Close-View
    # Every copy that this profile started: a, b, and those of the case.
    Invoke-Vink @('stop', '--profile', $prof) -Ok 0, 1, 2 | Out-Null
    if ($Keep) {
        Write-Line 'Kept the generations, saved states, instances and case (-Keep).'
        return
    }
    if ($script:case) { Invoke-Vink @('case', 'rm', $script:case) -Ok 0, 1, 2 | Out-Null }
    foreach ($state in (Invoke-Vink @('state', 'list', '--profile', $prof) -Ok 0, 1, 2).Json.states) {
        Invoke-Vink @('state', 'rm', $state.name, '--profile', $prof) -Ok 0, 1, 2 | Out-Null
    }
    foreach ($store in (Invoke-Vink @('instances') -Ok 0, 1, 2).Json.instances) {
        $ours = $store.profile -in @($name, $prof) -or ($store.exe -and $store.exe -ieq $appExe)
        if ($ours) { Invoke-Vink @('instances', 'rm', $store.app_key, $store.instance) -Ok 0, 1, 2 | Out-Null }
    }
    foreach ($n in 1..5) { Invoke-Vink @('generation', 'rm', '--alias', "v$n", '--profile', $prof) -Ok 0, 1, 2 | Out-Null }
    foreach ($g in (Invoke-Vink @('generation', 'list', '--profile', $prof) -Ok 0, 1, 2).Json.generations) {
        Invoke-Vink @('generation', 'rm', $g.id, '--profile', $prof) -Ok 0, 1, 2 | Out-Null
    }
    $left = (Invoke-Vink @('generation', 'list', '--profile', $prof) -Ok 0, 1, 2).Json.generations
    if ($left) { Write-Warning "Generations left: $(($left | ForEach-Object id) -join ', ')" }
}

$outputBefore = $env:VINK_OUTPUT
$env:VINK_OUTPUT = 'json'
Push-Location $WorkDir
try {
    Start-Act '1. Setup: builds 1-4 as generations, and the bug report on build 4'
    Invoke-Vink @('up') | Out-Null
    # Copies left by an earlier demo that ended halfway.
    Invoke-Vink @('stop', '--profile', $prof) -Ok 0, 1, 2 | Out-Null
    foreach ($n in 1..4) { New-Generation $n }

    Invoke-Vink @('record', 'start', $recording) | Out-Null
    $script:recordingOn = $true
    Start-Copy 'b' 'v4'
    for ($i = 0; $i -lt $Keys.Count; $i++) {
        # The last key crashes build 4, which may end that request too.
        $ok = if ($i -eq $Keys.Count - 1) { @(0, 1, 2) } else { @(0) }
        Invoke-Vink @('key', '--profile', $prof, '--instance', 'b', $Keys[$i]) -Ok $ok | Out-Null
    }
    $crash = Wait-Crash 'b'
    Invoke-Vink @('record', 'stop') | Out-Null
    $script:recordingOn = $false
    if (-not $crash) { throw 'Build 4 did not crash: check that build.ps1 built builds\v4 with the bug.' }
    Write-Line "build 4 crashed: $($crash.summary)"

    $zip = Join-Path $results 'case.zip'
    $exportArgs = @('case', 'export', $recording, '--out', $zip, '--profile', $prof, '--include', 'generation', '--force')
    $review = (Invoke-Vink $exportArgs).Json
    if ($review.names_you) { Write-Warning "Your account or computer name is still in: $($review.names_you -join '; ')" }
    Invoke-Vink ($exportArgs + @('--reviewed', $review.id)) | Out-Null
    $script:case = (Invoke-Vink @('case', 'import', $zip)).Json.id
    Invoke-Vink @('case', 'trust', $script:case) | Out-Null
    Write-Line "case $($script:case): $zip"

    Start-Act '2. The same steps on build 2 (a) and build 4 (b)'
    Start-Copy 'a' 'v2'
    Start-Copy 'b' 'v4'
    Open-View
    $broken = Invoke-Shadow (Join-Path $results 'shadow')
    if ($broken.outcome -ne 'different') { Write-Warning 'Expected the copies to differ.' }
    if ($broken.evidence.folder) {
        Copy-Item $broken.evidence.folder (Join-Path $results 'shadow-v2-v4') -Recurse
        Write-Line "Evidence: $(Join-Path $results 'shadow-v2-v4')"
    }

    Start-Act '3. Diagnosis: the crash, and the build that brought it'
    $crash = Wait-Crash 'b' 5
    if ($crash) {
        Write-Line "b: $($crash.summary)"
        if ($crash.access_violation) { Write-Line "   $($crash.access_violation)" }
        if ($crash.minidump_path) { Write-Line "   minidump: $($crash.minidump_path)" }
        if ($crash.last_frame_path) { Write-Line "   last frame: $($crash.last_frame_path)" }
    }
    Close-View
    Stop-Copy 'a'
    Stop-Copy 'b'
    $bisectArgs = @('bisect', $script:case, '--good', 'v1', '--bad', 'v4', '--times', "$BisectTimes", '--timeout-ms', "$TimeoutMs", '--out', (Join-Path $results 'bisect'))
    $bisect = (Invoke-Vink $bisectArgs -Ok 0, 1, 2).Json
    Write-Line "bisect: $($bisect.outcome), $($bisect.attempts) attempts"
    Write-Line "First bad: $(Get-BuildName $bisect.first_bad)"
    Write-Line "Last good: $(Get-BuildName $bisect.last_good)"
    if ($bisect.changes) { Write-Line "Changed: $($bisect.changes | ConvertTo-Json -Depth 6 -Compress)" }
    if ($bisect.dir) { Write-Line "Results: $($bisect.dir)" }

    Start-Act '4. The fix: build 5 puts the check for the edge of the map back'
    New-Generation 5

    Start-Act '5. Check: the case with build 5, and the same steps on builds 2 and 5'
    $repeatArgs = @('repeat', $script:case, '--generation', 'v5', '--expect', 'passed', '--times', "$RepeatTimes", '--timeout-ms', "$TimeoutMs", '--out', (Join-Path $results 'repeat'))
    $repeat = (Invoke-Vink $repeatArgs -Ok 0, 1, 2).Json
    $passed = if ($repeat.classes.passed) { $repeat.classes.passed } else { 0 }
    Write-Line "build 5: $passed of $($repeat.counted) attempts passed (as expected: $($repeat.as_expected))"
    $repeatCopy = Join-Path $results 'v5-repeated'
    if ($repeat.dir) { Copy-Item $repeat.dir $repeatCopy -Recurse }

    Start-Copy 'a' 'v2'
    Start-Copy 'b' 'v5'
    Open-View
    $fixed = Invoke-Shadow (Join-Path $results 'shadow')
    if ($fixed.outcome -ne 'equal') { Write-Warning 'Expected the copies to be equal.' }
    Close-View
    Stop-Copy 'a'
    Stop-Copy 'b'

    # One run of the case with each build, for the report.
    $v4 = Join-Path $results 'v4-latest.json'
    $v5 = Join-Path $results 'v5-fixed.json'
    Save-Text $v4 (Invoke-Vink @('case', 'run', $script:case, '--timeout-ms', "$TimeoutMs") -Ok 0, 1).Text
    Save-Text $v5 (Invoke-Vink @('case', 'run', $script:case, '--generation', 'v5', '--timeout-ms', "$TimeoutMs") -Ok 0, 1).Text

    Start-Act '6. The report'
    $report = Join-Path $results 'report.html'
    $reportArgs = @('report', $script:case, '--with', $v4, '--with', $v5)
    if (Test-Path (Join-Path $repeatCopy 'summary.json')) { $reportArgs += @('--with', (Join-Path $repeatCopy 'summary.json')) }
    $shadowReport = Join-Path $results 'shadow-v2-v4\report.json'
    if (Test-Path $shadowReport) { $reportArgs += @('--with', $shadowReport) }
    $reportArgs += @('--out', $report, '--json', (Join-Path $results 'report.json'), '--force')
    Invoke-Vink $reportArgs | Out-Null
    Write-Line "Report: $report"
    Write-Line "Case: $(Join-Path $results 'case.zip'), steps: $recording"
    if ($OpenReport) { Invoke-Item $report }
} finally {
    Write-Host ''
    Write-Host '== Cleanup' -ForegroundColor Cyan
    try { Remove-DemoLeftovers } catch { Write-Warning "Cleanup: $_" }
    Pop-Location
    $env:VINK_OUTPUT = $outputBefore
    Write-Line "Results: $results"
}
