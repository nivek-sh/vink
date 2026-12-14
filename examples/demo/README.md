# Demo: find a regression in a DirectX 11 app

This demo shows the whole loop with the test app `dx11-spin`. Two builds get the same steps side by side, in a Child Session next to your desktop. One of them crashes. vink finds the build that brought the crash, the fix goes in, and vink checks it and writes a report.

The full run takes about **4–6 minutes** after compilation. The app and mod are in this repository. See the [animated walkthrough](../../README.md#which-build-broke-the-game) or [record a 60-second video](#a-60-second-video).

## The story

`dx11-spin` stands for a game. `demo_mod.dll` (`examples/dx11-spin/demo-mod`) stands for the mod you work on. `dx11-spin --mod demo_mod.dll` loads the mod. Each time the green square moves, the app tells the mod, and the mod counts the visits to each tile of a 320-pixel map. The app draws the right edge of that map as a grey line.

There are five builds of the mod:

| Build | What changed | Result |
|---|---|---|
| 1 | | good |
| 2 | only the build number | good |
| 3 | leaves out the check for the edge of the map (`--features regression`) | crashes when the square crosses the line: `0xC0000005` in `demo_mod.dll` |
| 4 | only the build number | crashes in the same way |
| 5 | the fix: the check is back | good |

The steps are seven arrow keys: Right, Right, Down, Right, Right, Right, Right. The seventh one takes the square over the line.

![Actual shadow capture. Build 2 reaches the grey line, build 4 stops one move earlier, and the diff highlights the two edges of the square in red.](../../assets/shadow-comparison.png)

*From left to right, `vink shadow` saved build 2, the last frame of build 4 and the pixel diff. Open the [full-size capture](../../assets/shadow-comparison.png) to see the 20-pixel gap. The crash report identifies the exception and the module.*

**Why the builds are of the mod and not of the app.** An elevated agent only starts the exact `.exe` that an administrator allowed, so it refuses a generation that brings its own `.exe`. With the bug in the mod, one allowed app serves every build, on the elevated agent and on the standard one. This is also how a mod developer works: one installed game, many builds of the mod.

## What you need

- vink set up (`vink doctor` passes), built from this repository or running `0.1.0-alpha.21` or later. Earlier versions of `vink case run` could miss the crash while bisecting builds.
- Rust (stable, x64 MSVC) and PowerShell 7.
- Nothing else open in the session that the demo could confuse: it uses the profile `dx11-spin-demo` and the copies `a` and `b`.

## Files

| File | What it is |
|---|---|
| [`dx11-spin-demo.toml`](dx11-spin-demo.toml) | The profile, with two paths that `build.ps1` fills in. |
| [`build.ps1`](build.ps1) | Builds the app and the five builds of the mod. Starts nothing. |
| [`demo.ps1`](demo.ps1) | Does the whole demo with `vink` commands, then stops and removes what it started. |
| [`../dx11-spin/demo-mod`](../dx11-spin/demo-mod/src/lib.rs) | The mod. The bug is the `#[cfg(not(feature = "regression"))]` check. |

## 1. Build

```powershell
pwsh examples/demo/build.ps1
```

It writes everything in `target\demo` (`-WorkDir` picks another folder, `-CargoTargetDir` another Cargo folder):

```text
App: <repo>\target\demo\app\dx11-spin.exe
Build 1: <repo>\target\demo\builds\v1 (good)
Build 2: <repo>\target\demo\builds\v2 (good)
Build 3: <repo>\target\demo\builds\v3 (with the bug)
Build 4: <repo>\target\demo\builds\v4 (with the bug)
Build 5: <repo>\target\demo\builds\v5 (good)
Profile: <repo>\target\demo\profiles\dx11-spin-demo.toml
```

`app\dx11-spin.exe` is kept when it exists, so an allowed app stays allowed. `-ReplaceApp` builds it again; then allow it again.

## 2. Allow the app on an elevated agent

Skip this with a standard agent. An elevated agent only starts apps that an administrator allowed, with the same arguments. Allow the profile, which allows its app with its arguments (Windows asks for approval):

```powershell
vink allow add "<repo>\target\demo\profiles\dx11-spin-demo.toml"
```

That one entry is:

- the program `<repo>\target\demo\app\dx11-spin.exe`;
- the arguments `--still --width 800 --height 450 --mod demo_mod.dll`.

It covers the copies `a` and `b` and the copies that `vink case run`, `vink repeat` and `vink bisect` make, because the profile adds no arguments per copy. The builds of the mod need no entry: they are files that a generation puts in the copy's folder. `vink allow list` says when the app changed since it was allowed.

## 3. Run it

```powershell
pwsh examples/demo/demo.ps1             # all of it, in about 4 to 6 minutes
pwsh examples/demo/demo.ps1 -Pause      # waits for Enter before each act, to film them
```

Options: `-WorkDir` (the folder of `build.ps1`), `-Vink` (another `vink.exe`), `-TimeoutMs` (5000: how long a case waits for its crash), `-BisectTimes` (3), `-RepeatTimes` (3), `-NoView`, `-OpenReport`, and `-Keep` to keep the generations, saved states, instances and case for more commands by hand.

While act 1 records, do not send other commands or MCP calls to vink: `vink record` keeps every request that changes the session, from any client.

What it prints, act by act. Ids, run ids and offsets change every time.

```text
== 1. Setup: builds 1-4 as generations, and the bug report on build 4
   build 1 -> generation g-…
   build 2 -> generation g-…
   build 3 -> generation g-…
   build 4 -> generation g-…
   copy b runs build 4 (g-…)
   build 4 crashed: exception 0xC0000005 (EXCEPTION_ACCESS_VIOLATION) in demo_mod.dll+0x…
   case c-…: <results>\case.zip

== 2. The same steps on build 2 (a) and build 4 (b)
   copy a runs build 2 (g-…)
   copy b runs build 4 (g-…)
   Different after step 9 (…): …            b crashed, a did not
   Evidence: <results>\shadow-v2-v4

== 3. Diagnosis: the crash, and the build that brought it
   b: exception 0xC0000005 (EXCEPTION_ACCESS_VIOLATION) in demo_mod.dll+0x…
      read from 0x0000000000000000
      minidump: …\dumps\….dmp
      last frame: ….png
   bisect: found, … attempts
   First bad: build 3 (g-…)
   Last good: build 2 (g-…)
   Changed: {"changed":{… "app_dir\\demo_mod.dll" …}}

== 4. The fix: build 5 puts the check for the edge of the map back
   build 5 -> generation g-…

== 5. Check: the case with build 5, and the same steps on builds 2 and 5
   build 5: 3 of 3 attempts passed (as expected: True)
   copy a runs build 2 (g-…)
   copy b runs build 5 (g-…)
   Equal: 7 steps, the same in both copies at … comparisons

== 6. The report
   Report: <results>\report.html
   Case: <results>\case.zip, steps: <results>\steps.jsonl

== Cleanup
   Results: <work>\results\<date>-<time>
```

`<results>` is a new folder in `target\demo\results` for each run. It keeps:

| File | |
|---|---|
| `steps.jsonl` | The script records a stop, a launch and seven keys. The last key is step 9. |
| `case.zip` | The case: the steps, the profile, build 4's `demo_mod.dll` (`--include generation`), and how the run ended, with its last image. |
| `shadow-v2-v4\` | The evidence of `vink shadow`: both pictures, their diff and the steps sent. |
| `bisect\` | `bisect.json` and the attempts of each build. |
| `v5-repeated\` | `vink repeat` with build 5. |
| `v4-latest.json`, `v5-fixed.json` | One `vink case run` with each build. |
| `report.html`, `report.json` | The report: the case, build 4, build 5, the repeat and the shadow. |

At the end the script stops the copies of the profile, and removes the case, the saved states (vink keeps one as `failed-<run>` after each crash), the instances and the generations. It never stops another app. The run records stay in `vink runs --history`, and the session stays open.

## The same, by hand

From the work folder, with `$p` the profile:

```powershell
cd target\demo
$p = "$PWD\profiles\dx11-spin-demo.toml"
vink up

# Builds 1 to 4 as generations: put each build where the profile deploys from
foreach ($n in 1..4) {
    Copy-Item "builds\v$n\demo_mod.dll" staging -Force
    vink generation create --profile $p --alias "v$n"
}

# The bug report: the steps on build 4, recorded from before the launch
vink record start steps.jsonl
vink run --profile $p --instance b --generation v4 --clean-state
foreach ($k in 'Right', 'Right', 'Down', 'Right', 'Right', 'Right', 'Right') { vink key --profile $p --instance b $k }
vink health --profile $p --instance b        # crashed: 0xC0000005 in demo_mod.dll+0x…
vink record stop
vink case export steps.jsonl --out case.zip --profile $p --include generation   # shows it, and its id
vink case export steps.jsonl --out case.zip --profile $p --include generation --reviewed c-…
vink case import case.zip
vink case trust c-…

# The same steps on build 2 and build 4
vink run --profile $p --instance a --generation v2 --clean-state
vink run --profile $p --instance b --generation v4 --clean-state
vink view --profile $p --instance a --instance b                 # in another terminal
vink shadow steps.jsonl --profile $p --instance a --instance b   # Different after step 8: b crashed

# Which build brought it
vink health --profile $p --instance b
vink stop --profile $p
vink bisect c-… --good v1 --bad v4 --timeout-ms 5000             # First bad: build 3. Changed: app_dir\demo_mod.dll

# The fix, and its check
Copy-Item builds\v5\demo_mod.dll staging -Force
vink generation create --profile $p --alias v5
vink repeat c-… --generation v5 --expect passed --times 3 --timeout-ms 5000   # 3 of 3 passed
vink run --profile $p --instance a --generation v2 --clean-state
vink run --profile $p --instance b --generation v5 --clean-state
vink shadow steps.jsonl --profile $p --instance a --instance b   # Equal
vink stop --profile $p

# The report
vink case run c-… --timeout-ms 5000 --output json > v4-latest.json                    # same: still crashes
vink case run c-… --generation v5 --timeout-ms 5000 --output json > v5-fixed.json     # different: no crash
vink report c-… --with v4-latest.json --with v5-fixed.json --out report.html
```

`--timeout-ms 5000` shortens the wait for a crash that does not come: a good build waits that long in each attempt. `vink bisect` tries each end first, and a build counts as good after 3 clean attempts (6 for the last good one), so it takes about two minutes.

## A 60-second video

Film your own desktop, in use, with the view of both copies beside it. Run `demo.ps1 -Pause`, start the recording before act 2, and speed up the waits.

| Time | On screen | From |
|---|---|---|
| 0-6 s | The desktop in use: an editor, a browser. A `vink view` window shows copy `a` (build 2) and copy `b` (build 4) side by side. | act 2 |
| 6-16 s | `vink shadow` sends the seven keys to both. The two green squares move together. On the last key, `a` reaches the line and `b` crashes. The script reports a difference at step 9, counting the stop and launch. | act 2 |
| 16-22 s | `vink health` on `b`: `0xC0000005` in `demo_mod.dll`, a minidump and the last frame. | act 3 |
| 22-34 s | `vink bisect`, sped up: build 1 good, build 4 bad, then build 3 bad and build 2 good. First bad: build 3. Changed: `demo_mod.dll`. | act 3 |
| 34-40 s | The fix in the editor: the check for the edge is back. Build 5 becomes a generation. | act 4 |
| 40-50 s | `vink repeat` with build 5: 3 of 3 passed. `vink shadow` with builds 2 and 5: equal, both squares cross the line. | act 5 |
| 50-60 s | `report.html` in the browser: build 4 fails at step 7, build 5 does not. Links to `case.zip`, `steps.jsonl` and the report. | act 6 |

## Before you publish the results

- `vink case export` and `vink report` write your folders as `<vink:user>` and `<vink:app_dir>`, and say when your account or computer name is still in a text. `demo.ps1` prints that warning. Read `steps.jsonl`, `case.zip` (`vink case show case.zip`) and `report.html` before you share them.
- Windows' linker stamps the time in each build, so somebody who builds the demo again gets other SHA-256 values. Your `case.zip` then needs `vink case import case.zip --exe <their dx11-spin.exe> --allow-other-base` on their computer.

## Limits

- `--still` keeps the picture the same in both copies, so `vink shadow` compares the images. Without it, the animation differs between copies and `vink shadow` needs `--no-image`.
- `vink test` scenarios cannot choose a generation, so this demo uses a case for each build instead.
