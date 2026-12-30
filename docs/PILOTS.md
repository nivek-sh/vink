# Pilot Guide

This guide lets an outside team evaluate **vink** on a real task without live support from the maintainers.

It includes two tracks:

- **Track A:** Indie or AA Windows game team (engine build, mod, or standalone game).
- **Track B:** Native Windows desktop app team (Win32, WPF, WinUI, Qt, Electron, or similar).

Both tracks run one realistic bug-reproduction, diagnosis, and fix-verification loop **without vink** (your normal workflow) and **with vink**, then record the measurements in the [results form](#8-results-form).

> **Version note:** The commands in this guide exist in release `v0.1.0-alpha.23`. We checked the commands against the source code, but nobody outside the project has followed this guide yet.

---

## 1. Requirements

Before starting, check that your test machine meets these requirements (see [COMPATIBILITY.md](../COMPATIBILITY.md) and [TROUBLESHOOTING.md](TROUBLESHOOTING.md#known-limitations)):

- **OS:** Windows 11 Pro, Enterprise, or Education (x64). Windows Home cannot host Child Sessions.
- **GPU:** WDDM-compatible graphics driver.
- **Account:** Local administrator rights for one-time setup (`vink init`), plus a Windows account password for unattended Child Session logon. PIN-only Windows Hello and passwordless Microsoft Entra ID accounts are untested and will probably fail.
- **Reboot:** One Windows restart is required after the first setup so Child Sessions use the hardware GPU.
- **Security expectations:**
  - vink is a **test tool, not a sandbox**. The Child Session runs as your own Windows account and shares your files, network, and credentials ([SECURITY.md](../SECURITY.md)).
  - Do **not** test online games with kernel anti-cheat, especially with `vink_shim.dll` (`--hide-rdp`, `--gamepad`, `--instance`).
  - Alpha binaries are currently **unsigned** (no Authenticode signature yet). Microsoft Defender may quarantine `vink.exe` as a machine-learning false positive (`Behavior:Win32/Persistence.A!ml` or `Trojan:Win32/Bearfoos.A!ml`). Read [Microsoft Defender blocks vink](../README.md#microsoft-defender-blocks-vink) before installing if your organization restricts unsigned binaries.

---

## 2. Install and run the setup check

Start a timer here so you can record **time to install** in the results form.

1. Open a normal **PowerShell** window and install vink:

   ```powershell
   irm https://raw.githubusercontent.com/nivek-sh/vink/main/install.ps1 | iex
   ```

   Alternatively, download `vink-<tag>-windows-x64.zip` from [GitHub Releases](https://github.com/nivek-sh/vink/releases), verify its SHA-256 against `SHA256SUMS.txt` (or run `gh attestation verify vink-<tag>-windows-x64.zip --repo nivek-sh/vink`), and extract it to a permanent folder.

2. Open a **new** PowerShell window so `vink` is on your `PATH`, then run first-time setup (Windows asks once for administrator approval):

   ```powershell
   vink init
   ```

   > Prefer the standard (non-elevated) setup above. If your app asks for administrator rights without needing them, try `run_as_invoker = true` in its profile first. Only use `vink init --elevated` (followed by `vink allow add <profile>`) when the app truly requires elevation.

3. **Restart Windows** if this was the first time Child Sessions and the RDP hardware GPU policy were enabled.

4. After reboot, verify the installation:

   ```powershell
   vink doctor
   ```

   Fix any failing check using the command `vink doctor` prints. Save a sanitized environment summary for the results form (it contains no user names or file paths):

   ```powershell
   vink doctor --report
   ```

5. Run the 30-second smoke test with Notepad to confirm the Child Session, input, and screenshots work:

   ```powershell
   vink up --profile notepad
   vink run --profile notepad
   vink key Ctrl+N --profile notepad
   vink type "Pilot smoke test" --profile notepad
   vink screenshot --profile notepad --out smoke.png
   vink stop --profile notepad
   ```

   Open `smoke.png` and confirm it shows Notepad with `"Pilot smoke test"`. Stop the install timer here.

---

## 3. Baseline first (without vink)

Pick one real, repeatable bug or regression you can trigger on demand (for example: a UI glitch, a broken menu transition, a reproducible crash, or a frame-rate drop caused by a known commit or mod change).

Run through the task once **using your normal workflow without vink**, and record:

- **Time to reproduce:** from starting the build/app until the bug is visible and confirmed.
- **Time to diagnose:** gathering screenshots, logs, crash details, or FPS/VRAM numbers.
- **Time to verify:** deploying the fix build, restarting, repeating the steps, and confirming the fix.
- **Manual steps and interruptions:** how often you had to stop using your main desktop or switch windows.

Then repeat the same task **with vink** using Track A or Track B below.

> The second time is usually faster, because you already know the bug. To reduce that effect, use two similar bugs and swap the order for the second one, or have a different person do each run. Say in the results form which way you did it.

---

## 4. Track A — Indie / AA Windows game team

**Goal:** Reproduce a bug in a Windows game build inside the background Child Session while keeping your IDE or editor open on your main desktop, capture diagnostics (screenshot, per-run logs, health/FPS/VRAM, or crash minidump), deploy a fix build, and verify the fix plus performance delta.

### Step A1 — Create and configure a profile

Make sure the Child Session is up (`vink up`), then generate a profile for your game executable (use `--detect` if a launcher spawns a separate game process):

```powershell
vink profile new mygame --exe "C:\Path\To\MyGame.exe" --detect
```

Open `%APPDATA%\vink\profiles\mygame.toml` and fill in the parts your game needs (see [profiles/README.md](../profiles/README.md) for all keys):

```toml
[app]
name = "mygame"
launch_exe = "C:\\Path\\To\\MyGame.exe"
target_process = "MyGame.exe"
wait_timeout_ms = 45000
# Optional flags (leave off unless needed):
# gamepad = true         # virtual XInput controller (no driver; avoid with anti-cheat)
# steam = true           # use Steam already running on your desktop
# hide_rdp = true        # only if the game refuses Remote Desktop (never with anti-cheat)
# run_as_invoker = true  # skip an unneeded UAC manifest prompt
# crash_monitor = true   # opt-in minidump + module+offset (off by default: see README)

[logs]
files = [
  "C:\\Path\\To\\MyGame\\game.log",
]

# Deploy your updated build before `vink verify` or `vink run --deploy`:
[[deploy]]
from = "C:\\Path\\To\\BuildOutput\\MyGame.dll"
to = "{app_dir}\\MyGame.dll"
```

### Step A2 — Reproduce the bug in the background

Launch the game in the Child Session (your main desktop stays free):

```powershell
vink run --profile mygame --restart
vink wait-visual non-black --profile mygame --timeout-ms 60000
```

Drive the game to the failing screen using keyboard, mouse, or virtual XInput gamepad:

```powershell
# Example: keyboard navigation or camera movement
vink key Return --profile mygame
vink mouse-move-relative -120 20 --steps 5 --duration-ms 50 --profile mygame

# Example: virtual XInput gamepad sequence (requires gamepad = true or `--gamepad`)
vink gamepad --profile mygame --sequence "@gamepad.json"
```

For the gamepad example, save this as `gamepad.json` in the current folder first:

```json
[
  {"buttons": ["a"], "hold_ms": 120},
  {"buttons": ["dpad_down"]},
  {"buttons": ["a"], "hold_ms": 120}
]
```

> Use a file for JSON, as shown here. Windows PowerShell 5.1, the one that comes with Windows, removes the double quotes from JSON written directly in the command. PowerShell 7 does not.

If you want to replay the exact input sequence later without retyping it, wrap your reproduction steps with `vink record start repro.jsonl` and `vink record stop`.

To look at the live Child Session window at any time, run `vink preview show` (and `vink preview hide` when done) or use the vink icon in the Windows notification area.

### Step A3 — Diagnose and record a baseline

Capture a single health snapshot (alive/hung/crashed status, exception `module+offset` and minidump path if `crash_monitor = true`, FPS, GPU/VRAM usage, recent logs, and the last or pre-crash frame):

```powershell
vink health --profile mygame --tail 40 --out before.png
vink logs --profile mygame --tail 80
```

If you are also checking performance, find the active `run_id` with `vink runs` and take a timed FPS/VRAM baseline without restarting the game:

```powershell
vink runs
vink bench --run <run_id> --seconds 15 --warmup 3 --out baseline.json
```

### Step A4 — Deploy the fix and verify

Apply your code or asset fix on your main desktop, then stop, deploy, relaunch, and wait for the game to settle in one command:

```powershell
vink verify --profile mygame --out after.png
```

Repeat your reproduction steps (or run `vink replay repro.jsonl`), then inspect the updated state, screenshot diff, and performance delta:

```powershell
vink health --profile mygame --tail 40 --out after-repro.png
vink diff before.png after-repro.png --out diff.png
vink runs
vink bench --run <new_run_id> --seconds 15 --warmup 3 --out after.json --compare baseline.json
```

Stop the game and shut down the Child Session when finished:

```powershell
vink stop --profile mygame
vink shutdown
```

> `vink diff` ends with exit code 1 when the images differ. That is normal here.

#### Optional: two builds side by side

You can run the old and the new build at the same time. First add `[instances]` folders to the profile, as described in [Two copies of the same app](../README.md#two-copies-of-the-same-app). Then start two named copies and compare them:

```powershell
vink run --profile mygame --instance a
vink run --profile mygame --instance b --deploy
vink compare --profile mygame --instance a --instance b --out side-by-side.png --highlight
vink view --profile mygame --instance a --instance b
```

Both copies have to fit in your GPU's memory.

---

## 5. Track B — Native Windows app team

**Goal:** Reproduce a UI or functional bug in a native Windows app in the background while keeping your editor open, drive controls through UI Automation or OCR, deploy a fix build, and run a repeatable TOML scenario (`vink test`).

### Step B1 — Create and configure a profile

```powershell
vink profile new myapp --exe "C:\Path\To\MyApp.exe"
```

Edit `%APPDATA%\vink\profiles\myapp.toml` to add `[logs]` and `[[deploy]]` steps (a build command or file copy):

```toml
[app]
name = "myapp"
launch_exe = "C:\\Path\\To\\MyApp.exe"
target_process = "MyApp.exe"
wait_timeout_ms = 15000
# run_as_invoker = true  # use if the app asks for admin unnecessarily
# crash_monitor = true   # opt-in if diagnosing a crash

[capture]
client_area = true

[logs]
files = [
  "C:\\Path\\To\\MyApp\\app.log",
]

[[deploy]]
run = 'dotnet build "C:\Path\To\MyApp\MyApp.csproj" -c Debug'
```

### Step B2 — Reproduce the bug with UI Automation, plans, or OCR

Launch the app in the background and inspect its accessibility tree:

```powershell
vink run --profile myapp --restart
vink ui-tree --profile myapp
```

Act on controls by name without guessing coordinates, or combine several steps into one `vink act` plan:

```powershell
# Single UI Automation action
vink ui-act --profile myapp --name "New" --type button --action invoke

# Batched plan: focus, fill a text box, press Enter, wait for the window to settle
vink act --profile myapp "@plan.json"
```

Save the plan as `plan.json` in the current folder first. Windows PowerShell 5.1 removes the double quotes from JSON written directly in the command, so use a file:

```json
[
  {"do": "focus"},
  {"do": "ui", "name": "Search", "control_type": "edit", "action": "set_value", "value": "test query"},
  {"do": "key", "keys": ["Return"]},
  {"do": "wait", "until": "stable", "quiet_ms": 500}
]
```

For custom-drawn UI that does not expose accessibility controls, find visible text with Windows OCR or capture a screenshot with a `frame_id`:

```powershell
vink ocr --profile myapp --find "Error"
vink screenshot --profile myapp --out before.png
```

### Step B3 — Diagnose

Collect health, logs written by this run only, and the current frame:

```powershell
vink health --profile myapp --tail 40 --out before-health.png
vink logs --profile myapp --tail 80
```

If your app logs to stdout/stderr or `OutputDebugString` instead of a file, launch it once with `--capture-output` (`vink launch "C:\Path\To\MyApp.exe" --capture-output --label repro`) and inspect output with `vink logs --run <run_id> --tail 80`.

### Step B4 — Deploy the fix, verify, and run a repeatable scenario

After fixing the bug in your editor, rebuild, deploy, restart, and check the window and logs in one command:

```powershell
vink verify --profile myapp --out after.png
```

Next, save a small repeatable TOML scenario (`pilot-check.toml`, modeled on [examples/scenarios/notepad.toml](../examples/scenarios/notepad.toml)) and run it with `vink test`:

```toml
name = "Pilot verification scenario"

[target]
profile = "myapp"
client_area = true

[options]
frames_on_failure = 10
frame_interval_ms = 500

[[steps]]
do = "run"
restart = true

[[steps]]
do = "wait_window"
timeout_ms = 15000

[[steps]]
do = "ui"
name = "New"
type = "button"
action = "invoke"

[[steps]]
do = "expect_text"
text = "Expected text after fix"
timeout_ms = 5000

[[steps]]
do = "expect_process"
running = true
```

Run the scenario and confirm it passes:

```powershell
vink test pilot-check.toml --junit pilot-junit.xml --artifacts pilot-artifacts
```

(Optional: if your team uses an MCP coding agent such as Claude Code 2.1.339+, register `vink mcp` as documented in [README.md](../README.md#connect-an-mcp-client) and note whether the agent could run `vink_observe`, `vink_act`, and `vink_verify_change` on your app.)

Clean up when done:

```powershell
vink stop --profile myapp
vink shutdown
```

---

## 6. What data stays on your machine

vink runs locally and does **not** send telemetry, screenshots, logs, profiles, or credentials to any server. vink itself only uses the network when you run `install.ps1` or `vink update`, which contact GitHub.

**If you connect an AI agent through MCP, that changes.** vink gives the agent screenshots, window text and logs, and the agent may send them to its model provider. Check that provider's terms before you use a confidential build, or do the pilot with the CLI only. Your app, and any deploy command in your profile, can also use the network as usual.

vink creates files and settings in these locations on your PC. Screenshots, reports and recordings that you save with `--out`, `--artifacts` or `vink record` go where you choose:

| Location | Contents | Created when |
|---|---|---|
| `%LOCALAPPDATA%\Programs\vink\` | `vink.exe`, `vinkw.exe`, `vink_shim.dll`, bundled profiles | Running `install.ps1` |
| `%ProgramFiles%\vink\` | Administrator-protected copies and elevated allow list | Only if you ran `vink init --elevated` or `vink autostart install --elevated` |
| `%APPDATA%\vink\profiles\` | Your `.toml` profiles | Running `install.ps1` or `vink profile new` |
| `%LOCALAPPDATA%\vink\history\` | A record of each run: command line, times, result, names (not values) of the variables set | Launching an app, for 30 days (`VINK_HISTORY_DAYS`). `vink runs rm --all` deletes them |
| `%LOCALAPPDATA%\vink\dumps\` | Minidumps (with `crash_monitor`) and the last image before a crash; the output of the runs that keep it | When an app crashes, or with `output` in `VINK_HISTORY_KEEP` |
| `%ProgramFiles%\vink\history\` | The same two, for the runs of the elevated agent | Launching an app with the elevated agent. `vink autostart remove` deletes it too |
| `%LOCALAPPDATA%\vink\instances\` | Per-instance copy-on-write files | Only when using `--instance` with `[instances] folders` or `{instance_dir}` |
| `%LOCALAPPDATA%\vink\states\` | Saved instance states | When using `vink state`, or when a run of an instance crashes |
| `%LOCALAPPDATA%\vink\generations\` | Copies of the builds a profile deploys | Only when using `vink generation create` |
| `%LOCALAPPDATA%\vink\metrics.jsonl` | Command names, success, and duration (no arguments or paths) | Only if you explicitly ran `vink metrics enable` |
| `%TEMP%\vink\` | Temporary agent/MCP files | During sessions |
| Windows Credential Manager | Generic credential for Child Session logon (DPAPI-encrypted) | Running `vink init` or `vink auth save` |
| A Scheduled Task whose name starts with `vink-child-agent` | Starts `vink agent --only-child-session` in the Child Session | Running `vink init` or `vink autostart install` |
| `HKLM` Terminal Services / WinStations keys | Enables Child Sessions, RDP hardware GPU, and `DWMFRAMEINTERVAL` | One-time `vink setup` / `vink init` |

---

## 7. How to uninstall everything

Follow these steps to remove vink completely after the pilot:

1. Close any MCP client that is running `vink mcp`.
2. Remove saved Child Session credentials (if stored):

   ```powershell
   vink auth clear
   ```

3. Run the uninstaller. If you installed the **elevated** agent, run this from an **Administrator** PowerShell window:

   ```powershell
   & ([scriptblock]::Create((irm https://raw.githubusercontent.com/nivek-sh/vink/main/install.ps1))) -Uninstall
   ```

   This shuts down the Child Session, removes vink's autostart entry or Scheduled Task, removes `%LOCALAPPDATA%\Programs\vink` from your user `PATH`, and deletes the installation folder.

4. Delete remaining local data folders (only if you do not want to keep your profiles or artifacts):

   ```powershell
   Remove-Item -LiteralPath "$env:APPDATA\vink" -Recurse -Force -ErrorAction SilentlyContinue
   Remove-Item -LiteralPath "$env:LOCALAPPDATA\vink" -Recurse -Force -ErrorAction SilentlyContinue
   Remove-Item -LiteralPath "$env:TEMP\vink" -Recurse -Force -ErrorAction SilentlyContinue
   ```

   If you used the elevated agent, also remove `%ProgramFiles%\vink` from an Administrator PowerShell window:

   ```powershell
   Remove-Item -LiteralPath "$env:ProgramFiles\vink" -Recurse -Force -ErrorAction SilentlyContinue
   ```

5. If you added Microsoft Defender exclusions during the pilot, remove them before you delete the folder, with `scripts\defender-exclusions.ps1 -Remove`, or from an Administrator PowerShell window:

   ```powershell
   Remove-MpPreference -ExclusionPath "$env:LOCALAPPDATA\Programs\vink"
   Remove-MpPreference -ExclusionPath "$env:ProgramFiles\vink"
   ```

6. *(Optional)* If no other software on the machine uses Windows Child Sessions (such as Power Automate PiP or UiPath PiP), an administrator can revert the one-time `vink setup` registry values under:
   - `HKLM\SOFTWARE\Policies\Microsoft\Windows NT\Terminal Services` (`bEnumerateHWBeforeSW`, `fEnableWddmDriver`)
   - `HKLM\SYSTEM\CurrentControlSet\Control\Terminal Server\WinStations` (`DWMFRAMEINTERVAL`)

   Only remove values that were not there before the pilot: your organization may set them too. Restart Windows afterwards.

   Setup also turned on Child Sessions in Windows. vink has no command to turn them off again. An administrator can do it by calling the Windows function [`WTSEnableChildSessions`](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsenablechildsessions) with `FALSE`, from an Administrator PowerShell window:

   ```powershell
   Add-Type -Namespace Win32 -Name Wts -MemberDefinition '[DllImport("wtsapi32.dll", SetLastError = true)] public static extern bool WTSEnableChildSessions(bool enable);'
   [Win32.Wts]::WTSEnableChildSessions($false)   # True means that it worked
   ```

7. Delete the screenshots, reports and recordings that you saved during the pilot.

---

## 8. Results form

Copy this Markdown block into an issue or feedback note after completing your track. Do **not** include personal names, account emails, internal file paths, or proprietary screenshots/logs.

```markdown
## vink Pilot Results

- **Track:** Track A (Indie/AA game) / Track B (Native Windows app)
- **App type & engine/framework:** (e.g., Unity D3D11 game, Unreal D3D12 game, WPF desktop app)
- **vink version:** (`vink --version`)
- **Mode used:** Standard agent / Elevated agent (`--elevated`)
- **Shim flags used:** None / `hide_rdp` / `gamepad` / `steam` / `instance` / `input=shim` / `crash_monitor`
- **MCP agent used?** No (CLI only) / Yes (client name & version)
- **Order of the runs:** Without vink first / With vink first / Different people / Two similar bugs

### Environment (`vink doctor --report`)

<!-- Paste the sanitized output of `vink doctor --report` here -->

### Timing comparison (minutes)

| Phase | Without vink | With vink | Notes |
|---|---:|---:|---|
| Install & first-time setup (including reboot if needed) | — | | |
| Reproduce the bug | | | |
| Diagnose (logs / screenshot / health / crash / FPS) | | | |
| Deploy fix & verify | | | |
| **Total (excluding one-time install)** | | | |

### Friction and repeatability

- **Failed attempts (count & what failed):**
- **Manual steps / desktop interruptions without vink:**
- **Manual steps / desktop interruptions with vink:**
- **Did Microsoft Defender block or quarantine any file?** Yes (detection name) / No
- **Could you repeat this task alone next week without help?** Yes / Partially / No — why:
- **Did your main desktop stay usable throughout the vink run?** Yes / Partially / No — details:
- **Biggest blocker or missing feature:**
- **Would your team keep using vink after the pilot?** Yes / Maybe / No — why:
```
