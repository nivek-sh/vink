# <img src="assets/vink.png" alt="" width="44" align="center"> vink

**Run and test Windows apps and games on a second desktop while you keep using your PC.**

vink opens a Windows Child Session with its own windows, focus, keyboard and mouse input. An agent inside the session can launch a build, interact with it and capture what happened. Control it from PowerShell, watch it from the system tray or let an AI coding agent drive it over the Model Context Protocol (MCP).

[Install](#installation) · [First run](#quick-start) · [Try the DirectX demo](examples/demo/README.md) · [Connect an AI agent](#connect-an-mcp-client) · [Compatibility](COMPATIBILITY.md) · [Troubleshooting](docs/TROUBLESHOOTING.md)

## Which build broke the game?

Two copies of a DirectX 11 app get the same seven keystrokes. The last one moves a square across the edge of the map. Build 2 keeps running. Build 4 crashes.

![Animated summary of a demo run. Build 4 crashes on the last keypress, bisect identifies build 3 as the first failure, and build 5 passes three times.](assets/regression.gif)

*Animated illustration of a real run. [See the original frames and pixel diff](examples/demo/README.md#the-story).*

- [`vink shadow`](#the-same-steps-in-both-copies) replays the recording in both copies and captures the first difference. Here it caught an access violation in `demo_mod.dll`.
- [`vink bisect`](#find-the-build-that-broke-it) tries the saved builds and finds the first one that reproduces the crash. In this run it took 14 attempts to narrow it down to **build 3**.
- [`vink repeat`](#repeat-a-case) runs the same case against the fix. **Build 5 passed 3 out of 3 times.** [`vink report`](#report-what-failed) puts the evidence in an HTML file you can open offline.

**[Run the demo yourself](examples/demo/README.md)** with the included app and five builds of a mod. Allow 4–6 minutes after compilation. Use **alpha.21 or later** for the crash detection fix in `vink case run`.

## What can I do with vink?

| I want to… | Start here |
| --- | --- |
| Test a desktop app without losing focus in my editor | [Launch Notepad, type and take a screenshot](#quick-start). Open one app or the entire session from the tray. |
| Check a local build or mod after a change | [Deploy and verify](#check-a-change-in-one-command) in one command. Inspect the settled frame, new log lines and process health. |
| Let an AI agent use a GUI | [Connect via MCP](#connect-an-mcp-client). Read controls with UI Automation, find text with OCR and request only the part of the image that changed. |
| Test a game with a controller or run two copies | Try [held keys, relative mouse and virtual gamepad](#game-input-held-keys-relative-mouse-and-virtual-gamepad), [Steam support](#steam-games) or [two copies with separate saves](#two-copies-of-the-same-app). [Discover which folders to separate](#find-what-a-new-app-needs). |
| Turn a manual bug report into a test | [Record what you do](#record-what-you-do-yourself), [generate a scenario](#make-a-test-from-a-recording) or [export a reproducible case](#share-a-run-as-a-case). |
| Catch regressions in CI | [Run TOML scenarios](#automated-tests) with screenshot checks and JUnit output on a self-hosted Windows runner. Set [performance limits](#performance-limits) or use the [Python and TypeScript SDKs](#python-and-typescript-sdks). |

## Compatibility

- **Windows 11 Pro x64** is the target for this alpha. Other Windows editions and Windows 10 are unverified. Setup needs administrator approval and your Windows account password. Hardware acceleration requires a WDDM-compatible driver. [See tested apps and GPUs](COMPATIBILITY.md).
- **The session shares your Windows account, files, registry and GPU.** Treat apps, profiles and automation as code running on your PC. The separate desktop provides no security sandbox. [Security model](SECURITY.md) · [Windows Child Sessions](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsenablechildsessions) · [GPU acceleration in RDS](https://learn.microsoft.com/en-us/windows-server/remote/remote-desktop-services/rds-supported-config#support-for-graphics-processing-unit-gpu-acceleration)
- **Game support varies.** Some features use the optional `vink_shim.dll`. Avoid these features in online games with anti-cheat. Two copies share GPU time and VRAM.

> [!WARNING]
> The alpha binaries lack an Authenticode signature. Microsoft Defender has quarantined `vink.exe` during elevated setup and when loading the shim in a game. [Check a Defender alert](#microsoft-defender-blocks-vink) · [Verify the installer before running it](#verify-the-installer-before-running-it)

## Installation

Install from a regular PowerShell window. The command below runs the current installer from the repository's `main` branch. To inspect and authenticate the script first, use the [verification instructions](#verify-the-installer-before-running-it).

```powershell
irm https://raw.githubusercontent.com/nivek-sh/vink/main/install.ps1 | iex
```

The installer verifies the signed checksums and the archive's SHA-256, installs to `%LOCALAPPDATA%\Programs\vink` and adds it to your user `PATH`. It copies example profiles to `%APPDATA%\vink\profiles` and preserves existing ones. [Release key](keys/minisign.pub) · [Installer options](#installer-options)

Run the setup command in a **new** PowerShell window.

```powershell
vink init
```

Approve the Windows prompt. `init` enables Child Sessions and the GPU policy, registers the standard agent, saves your credentials in Windows Credential Manager and runs `vink doctor`. **Restart Windows after the first setup** so the session can use your GPU. Run `vink doctor` again if anything fails.

## Quick start

With the standard agent, try the bundled Notepad profile. The session starts hidden. Run these commands from a writable folder and look for `frame.png` there.

```powershell
vink up --profile notepad
vink run --profile notepad
vink key Ctrl+N --profile notepad    # Start in a fresh tab
vink type "Testing vink" --profile notepad
vink screenshot --profile notepad --out frame.png
```

Open `frame.png` to check that it shows **Testing vink**. Right-click the vink tray icon and choose Notepad to see just that window. Use `vink preview show` for the whole desktop. Closing the preview leaves the session running.

When you're done, save any work in the Child Session before logging it off.

```powershell
vink shutdown
```

**Next steps** · [Create a profile for your app](#test-football-life-2027-or-another-app) · [Connect an MCP client](#connect-an-mcp-client) · [Run the demo](examples/demo/README.md) · [Try a real bug](docs/PILOTS.md)

## Setup reference

<details>
<summary>Startup apps, permissions, elevated agents and allowed apps</summary>

`vink init` runs `vink setup`, `vink autostart install`, `vink auth save` and `vink doctor`. You can also run those commands individually from a regular PowerShell window.

The standard agent starts through a Scheduled Task of your own account, `vink-child-agent-<your SID>`, which needs no administrator rights and exits at once on your normal desktop. Your startup programs (Task Manager > Startup apps) do not open a second time in the Child Session; `vink up --startup-apps` or `startup_apps = true` in a profile's `[session]` starts them there too. Some programs that are already open on your desktop, such as Docker Desktop, then show their window on it. Your startup settings and your normal logon stay as they are. Versions up to 0.1.0-alpha.15 registered the standard agent as one of those startup programs, so all of them opened in the session: run `vink autostart install` once after updating to change that. `vink autostart status` shows what is registered, and `vink autostart remove` removes it.

Some apps ask for administrator rights. Many launchers ask without needing them: try `run_as_invoker = true` in the profile (or `vink launch --run-as-invoker`) first, which starts them without elevation.

An app that really needs administrator rights needs the elevated agent. That agent still starts apps with your standard rights, unless the profile has `elevated = true` (or you pass `vink launch --elevated`): only then does the app run elevated, including the processes it starts. Install it with `vink init --elevated`, or with `vink autostart install --elevated` when vink is already set up (Windows asks for administrator approval; [Defender may block this step](#microsoft-defender-blocks-vink)). This copies vink to `%ProgramFiles%\vink`, which only administrators can change, and registers a Scheduled Task that starts the agent from there. Run the same command again after `vink update` so the elevated copy matches your version.

Any process running as you can reach the elevated agent, so it only launches the apps you allow, and refuses `exec`. The allow list sits in `%ProgramFiles%\vink`, so changing it asks for administrator approval; the agent reads it at every launch, so no restart is needed:

```powershell
vink allow add fl27                           # a profile: its launch_exe, args and working_dir
vink allow add fl27 --instance b              # also the copy b, with the profile's [instances] args
vink allow add "C:\Tools\tool.exe"            # an executable, without arguments
vink allow list                               # what is allowed, and what changed since
vink allow remove fl27
```

vink records each allowed app's SHA-256 and refuses to launch it after it changes; run `vink allow add` again after you update the app. Mark such profiles with `elevated = true`: `vink run` then says what is missing before it launches, and `vink doctor` checks them.

Two options change what the elevated agent accepts: `vink autostart install --elevated --allow-exec` also allows `exec` (commands run as administrator), and `--admin-clients-only` lifts the limits but only lets elevated clients connect.

The agent listens on a named pipe, `\\.\pipe\vink\<your SID>\<port>`, that only your Windows account can open; other accounts and low-integrity processes such as browser sandboxes are rejected, and clients refuse a pipe served by another account. Any process running as you can still send requests, and commands run through `exec` inherit the agent's privileges. Use elevated autostart only on a trusted machine when a test app requires it.

</details>

<details>
<summary>Microsoft Defender alerts and quarantined files</summary>

### Microsoft Defender blocks vink

If commands suddenly fail with “access denied” or “not found”, check whether Defender quarantined the executable. Reports so far include `Behavior:Win32/Persistence.A!ml` during elevated setup and `Trojan:Win32/Bearfoos.A!ml` while loading the shim in a Steam game.

1. **Check what was blocked.** Open **Windows Security** > **Virus & threat protection** > **Protection history**. The entry should name a file in `%LOCALAPPDATA%\Programs\vink` or, for the elevated agent, `%ProgramFiles%\vink`. If it names something else, do not allow it.
2. **Check where your copy came from.** Use only [this repository's releases](https://github.com/nivek-sh/vink/releases). `install.ps1` and `vink update` verify the release signature and the SHA-256 checksum of what they download. That is not the Windows signature (Authenticode) that Defender looks at.
3. **Review the detection before reinstalling.** If you think the alert is a false positive, [submit the file to Microsoft](https://www.microsoft.com/wdsi/filesubmission). Keep protection enabled. If you cannot verify the file, leave it quarantined.
4. **If you trust the files, exclude only their folder.** `scripts\defender-exclusions.ps1`, next to `vink.exe`, does it for the folders vink runs from, and `-Restore` brings back what was quarantined there. `-Path` adds others, such as the folder where you build a mod, `-Status` only shows what Defender blocked, and `-Remove` undoes it. Windows asks for administrator approval. Defender then scans nothing in those folders, including what other programs write there later.

   ```powershell
   & "$env:LOCALAPPDATA\Programs\vink\scripts\defender-exclusions.ps1" -Restore
   ```

</details>

<details>
<summary>Verify a release, choose an installer version or update vink</summary>

### Verify the installer before running it

From `v0.1.0-alpha.16` on, each release includes its installer as `vink-<tag>-install.ps1`, and as `install.ps1` with the same contents. Download it without running it:

```powershell
$tag = 'v0.1.0-alpha.24'   # the release you want
$base = "https://github.com/nivek-sh/vink/releases/download/$tag"
Invoke-WebRequest "$base/vink-$tag-install.ps1" -OutFile "vink-$tag-install.ps1"
```

Then check it in one of these two ways.

**With the GitHub attestation.** [GitHub CLI](https://cli.github.com/) checks that this repository's release workflow produced the file from that tag. It needs `gh auth login` once.

```powershell
gh attestation verify "vink-$tag-install.ps1" --repo nivek-sh/vink --signer-workflow nivek-sh/vink/.github/workflows/release.yml --source-ref "refs/tags/$tag"
```

**With the release key.** [minisign](https://jedisct1.github.io/minisign/) checks that the holder of the vink release key signed the checksums, which list the installer. `minisign` must report that the signature is verified, and the last command must print `True`.

```powershell
Invoke-WebRequest "$base/SHA256SUMS.txt" -OutFile SHA256SUMS.txt
Invoke-WebRequest "$base/SHA256SUMS.txt.minisig" -OutFile SHA256SUMS.txt.minisig
minisign -Vm SHA256SUMS.txt -P RWRTnT8YzLHrlBDklZZvz2kjChIZdGUStrzfJUeBfvLbSItduRManaw4
(Select-String "vink-$tag-install.ps1" SHA256SUMS.txt -SimpleMatch).Line.Split(' ')[0] -eq (Get-FileHash "vink-$tag-install.ps1").Hash
```

This key is only independent of GitHub if you did not get it from GitHub just now: compare it with a copy you saved earlier, or with the one in a vink source checkout you already trust.

If the check passes, run the installer. Stop if it fails.

```powershell
powershell -ExecutionPolicy Bypass -File "vink-$tag-install.ps1" -Version $tag
```

`-ExecutionPolicy Bypass` applies to this run only; Windows does not run downloaded scripts by default. Both checks tell you who published the file and that nobody changed it since. They do not tell you that the code is safe, and they do not replace the Authenticode signature that Windows looks for, which vink does not have yet.

`install.ps1` and `vink update` follow the same rules: they check the signature of `SHA256SUMS.txt`, then the archive's SHA-256, before they replace any file, and they never fall back to the checksum alone. (A `vink.exe` you build without `keys/minisign.pub` has no key to check against, and says so.) Releases `v0.1.0-alpha.1` to `v0.1.0-alpha.3` were published before signing started, so both refuse them. If you need one, download its archive from [GitHub Releases](https://github.com/nivek-sh/vink/releases) and extract it yourself; nothing checks its signature.

### Installer options

To pass options with the one-liner, run the script as a script block:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/nivek-sh/vink/main/install.ps1))) -Version v0.1.0-alpha.24
```

| Option | Effect |
|---|---|
| `-Version <tag>` | Installs a specific release. By default, the script installs the newest stable release, or the newest prerelease if there is no stable release yet. |
| `-Prerelease` | Installs the newest release even if it is a prerelease. |
| `-InstallDir <path>` | Installs to another folder. |
| `-NoPath` | Leaves your `PATH` unchanged. |
| `-SourceDir <path>` | Installs from a folder that contains `vink-<tag>-windows-x64.zip`, `SHA256SUMS.txt` and `SHA256SUMS.txt.minisig`, without downloading anything. The same checks run. |
| `-PublicKey <key>` | Trusts another minisign key instead of the vink release key, for forks that sign their own releases. |
| `-Uninstall` | Stops vink, removes its autostart entries and `PATH` entry, and deletes the installation folder. Your profiles in `%APPDATA%\vink` are kept. If you registered elevated autostart, run it from an administrator PowerShell window. |

You can also download `vink-<tag>-windows-x64.zip` from [GitHub Releases](https://github.com/nivek-sh/vink/releases) and extract it to a permanent folder yourself. Keep `vink_shim.dll` and the `profiles` folder alongside `vink.exe`.

### Updating

```powershell
vink update --check     # reports whether a newer release exists
vink update             # installs it
vink update --restart   # stops a running session, updates, and starts it again
```

While you run an alpha or beta, `vink update` follows prereleases. Stable versions only update to stable releases unless you pass `--prerelease`. Use `--version <tag>` to install a specific signed release, including an older one (`v0.1.0-alpha.4` or later).

`vink update` checks the signature of the release checksums and the archive's SHA-256 before it stops the session or replaces any file, and refuses unsigned releases, like `install.ps1`. It replaces the files in place, so autostart keeps pointing at the same `vink.exe`. It refuses to update while a session is running unless you pass `--restart`. Other vink processes, such as an MCP client running `vink mcp`, keep the previous version until you restart them. Each step (download, signature and checksum, stopping the session, installing, starting it again) is printed to stderr as it happens; with `--output json` (or when stdout is piped) a JSON summary goes to stdout. If you use elevated autostart and did not run the update as administrator, the elevated agent keeps the old version: `vink update` prints the exact `vink autostart install --elevated ...` command to run (it asks Windows for administrator approval), with your instance, `--allow-*` options and allowed apps (by profile name when a profile launches them), and warns about allowed apps that changed since they were allowed. `vink doctor` and `vink autostart status` show the same command.

</details>

## Command reference

Run `vink --help` to list commands, or `vink profile list` to see the available profiles. The tray menu lists runs by label (such as `fl27@b`) and other windows by process and title. Select an app to open `vink view`, or choose **Show side by side** when two or more runs are open. `vink stop --profile notepad` closes just the app. `vink shutdown` logs off the whole Child Session.

At a terminal, commands print readable text. When stdout is piped or redirected they print JSON, so scripts can parse it. `--output text` or `--output json` (or the `VINK_OUTPUT` environment variable) picks one explicitly. The MCP server always answers in JSON.

<details>
<summary>Profiles, deployment, runs, logs, crash reports and performance</summary>

## Test Football Life 2027 or another app

Open `%APPDATA%\vink\profiles\fl27.toml` and set `launch_exe`, `working_dir`, and the log paths to match your installation. The profile starts the launcher and waits for the `FL_2027.exe` window.

```powershell
vink run --profile fl27
vink key Down Return --profile fl27
vink screenshot --profile fl27 --out fl27.png
vink logs --profile fl27 --tail 40
vink stop --profile fl27
```

`vink run` opens the session first, or connects it again if it was disconnected. `--no-up` leaves that out.

`vink logs --profile` shows only what the profile's newest run wrote to its `[logs]` files, not lines from earlier runs. With [several copies](#two-copies-of-the-same-app) open it reads the one without a name; `--instance b` reads another, and the answer says which run it is (`run_id`, `label`). vink notes where each file ended at launch and where it ended when the run stopped. A log the app rewrites on start counts as all new. Add `--history` for the end of each file instead.

For another app, create a profile with `vink profile new`:

```powershell
vink profile new mygame --exe "C:\Games\MyGame\launcher.exe"            # target_process = launcher.exe
vink profile new mygame --exe "C:\Games\MyGame\launcher.exe" --detect   # launches it once to find the game window's process
```

`--detect` needs a running session (`vink up`). It starts the app, watches for the largest new window, records the process that owns it as `target_process`, and stops the app again. You can also copy `notepad.toml` and edit it. vink looks for profiles in this order, and the first match wins:

1. A `profiles` folder in the working directory.
2. `%APPDATA%\vink\profiles\`, where your own profiles live.
3. The `profiles` folder alongside `vink.exe`, which holds the bundled examples. `vink update` replaces these.

You can also pass a TOML file path to `--profile`. Use `[logs]` to list the logs you want to read.

A key that vink does not know is an error, so a misspelt one is not ignored. The message gives its line and the name you probably meant, and `vink doctor` checks every profile it finds.

### Deploy your build before each test

`[[deploy]]` steps prepare the app before a test. Each step either copies files or runs a command on your desktop session (not inside the Child Session), and steps run in order.

```toml
# Run your own build or install script.
[[deploy]]
run = '& "C:\Projects\my-mod\install.ps1"'
# shell = "auto"        # auto (pwsh, then powershell), pwsh, powershell, or cmd
# cwd = "C:\\Projects\\my-mod"
# timeout_ms = 600000   # default: 10 minutes

# Or copy files whose size or modification time changed.
[[deploy]]
from = "C:\\Projects\\my-mod\\build\\my_mod.dll"
to = "C:\\Games\\MyGame\\my_mod.dll"
```

```powershell
vink run --profile fl27 --deploy --restart   # stops the app, deploys, and launches it again
vink deploy --profile fl27 --dry-run         # shows what would be copied or run
```

If a command exits with a non-zero code or times out, vink stops the deploy, does not launch the app, and prints the last lines of the command output. Use `--restart` when the app locks the files you deploy, so vink closes it first.

`vink exec` runs shell commands inside the session and returns stdout, stderr, and the exit code. It uses PowerShell 7 when available and falls back to Windows PowerShell 5.1. Use `--shell cmd` to select Command Prompt.

### Check a change in one command

`vink verify` runs the whole loop after you change code: it stops the app, deploys, launches it, waits until its window shows something and settles, and reports the result.

```powershell
vink verify --profile fl27 --out fl27.png
vink verify --profile fl27 --no-deploy --quiet-ms 2000 --timeout-ms 60000
```

The report holds the time each phase took, the deploy summary, the lines the profile's log files gained during this run (not earlier ones), and lines that look like errors. It also says whether the app still runs, with the memory and processor time of each of its processes. `ok` is false, and the command exits with an error, when the window never showed anything, the app exited, or the logs show errors. `problems` says which. A window that keeps animating (a game's title screen) is waited on for up to 10 seconds and then reported as it is, with a line in `notes`. MCP clients call `vink_verify_change`, which also returns the settled frame.

### Runs

Every `launch` and `run` returns a `run_id`. The agent puts the process in a Windows Job Object, so the run knows every process the app starts, their exit codes, and when they exit. Commands that take `--run` act on that run and on nothing else:

```powershell
vink launch "C:\Tools\build.exe" --capture-output --label build   # returns run_id, e.g. rmlq2z8f1-1
vink runs                                   # every run: state, exit code, process tree with memory and CPU
vink runs --profile fl27                        # the runs of one profile
vink process-status --run rmlq2z8f1-1
vink logs --run rmlq2z8f1-1 --tail 50           # stdout/stderr (--capture-output) and new lines of each --log-file
vink stop --run rmlq2z8f1-1                     # WM_CLOSE first, then terminate after --grace-ms (default 3000)
vink kill --run rmlq2z8f1-1                     # terminate right away
```

`vink stop --profile` stops the runs that profile launched. A process started some other way keeps running, even when it has the same name. When the agent knows no run for the profile (for example, after a `vink shutdown`), it falls back to stopping the profile's `stop_processes` by name and says so. `vink stop`, and `vink run` with `--restart`, `--fresh`, `--state` or `--clean-state`, wait until what they stopped has ended (`[app] stop_timeout_ms`, default 10000). When the agent refuses, does not answer, or the app is still running by then, they fail before changing any file.

Launchers that hand off to another process, such as a game launcher that starts the game and exits, put the game outside the job. vink then links the `--wait-process` process to the run when it started in the same session after the launch. The result shows `"target_ownership": "inferred"` and a warning, because vink cannot prove the launch started it. `stop` and `kill` still stop it.

When the target process (`[app] target_process`, or `--wait-process`) ends and others of the run go on, such as a crash reporter, `vink runs` shows the run with `"target_gone": true`. Such a run no longer counts as a copy of the app, so commands with `--profile` choose the copy that is alive and `[instances] max` leaves room for a new one. Set `ends_with_target = true` in `[app]` to end the rest too, `linger_ms` (default 5000) after the target process; an app that starts itself again within that time goes on. `vink kill --profile <name> --all` ends every copy at once, and `vink stop --profile <name>` already stops them all.

`--capture-output` gives the process no console window, and its stdin reads as empty. The agent keeps the last 256 KB of each stream, plus a 256 KB buffer of `OutputDebugString` output per run (captured from both the crash monitor and the session's `DBWIN_BUFFER`). `--log-file <path>` (repeatable) names a log the app writes, so `logs --run` returns only the lines this launch added; `vink run` passes the profile's `[logs]` files. Pass `--crash-monitor` (or `crash_monitor = true` in a profile) to run the app under the in-agent mini-debugger, which adds a minidump and the faulting `module+offset` to a crash report. It is off by default because a debugger changes how some apps behave: anti-debug checks notice it, and on x64 an exception that escapes a window procedure, which Windows ignores without a debugger, becomes fatal (`0xC000041D`). FL 2027 dies that way in `sider.dll`. Without it, a crash still reports the exit code and the last frame. The agent has the last 64 runs at hand until it restarts; the history below keeps the rest. MCP clients pass `run_id` to `vink_stop`, `vink_kill`, `vink_logs` and `vink_process_status` (with no arguments, it lists the runs).

#### History

Every run leaves a record that outlives the agent, and no two runs share an id:

```powershell
vink runs --history                         # the last 50, newest last; works without a session (--limit, --label)
vink runs --run rmlq2z8f1-1                 # one run, also after its agent is gone
vink runs rm rmlq2z8f1-1                    # delete it, with its dump and image
vink runs rm --older-than 7                 # or every run that ended 7 days ago or more; --all for all
```

A record says how the run ended (`result`):

| Result | Meaning |
|---|---|
| `exited` | By itself, with `exit_code`. |
| `crashed` | A process of the run failed. Also when vink stopped the app while Windows was still reporting the failure, which takes it some seconds: `exception_code` is then `unknown`. |
| `stopped`, `killed` | `vink stop` or `vink kill` ended it. |
| `unknown` | Nobody saw it end, because the agent ended first. It may have gone well or not. |

An app that goes on after its agent ends keeps its run and its id: the next agent on the same port takes it back, and follows the processes the first one knew.

`origin` says what the run was made of, to compare it with another one: the profile and its SHA-256 with your options applied, the generation (`null` when the files came from elsewhere), the vink version, Windows, the GPU, the screen, and `initial_state`. That is `saved` with the `id` of what the state holds (`--state`), `empty` (`--clean-state` or `--fresh`), `inherited` (whatever the instance had) or `unknown`. Two runs started from the same state only if both say `empty`, or both say `saved` with the same `id`. A state saved before vink listed its files has no id, and the record says so.

`evidence` and `crash` say where the rest is: the dump, the last image, the part of each log file that the run wrote, and the state a crash left (`failed_state`). These are paths, not copies, and `missing` names the files that are gone.

Records hold the command line, so do not pass secrets there. Of the environment variables that the launch sets, they hold only the names. Everything stays on your PC: in `%LOCALAPPDATA%\vink\history` and `%LOCALAPPDATA%\vink\dumps`, or for the elevated agent in `%ProgramFiles%\vink\history`, which you can read and only administrators can change.

Choose what to keep with environment variables of your account. They apply from the next `vink up`:

| Variable | Default | |
|---|---|---|
| `VINK_HISTORY_DAYS` | `30` | Days a run is kept. `0`: no limit. |
| `VINK_HISTORY_MB` | `512` | Size of all runs with their dumps, images and output. The oldest go first. `0`: no limit. |
| `VINK_HISTORY_KEEP` | `dump,frame` | Files to keep: `dump` (with `crash_monitor`), `frame` (the last image before a crash), `output` (stdout, stderr and debug output), or `none`. |
| `VINK_HISTORY` | | `off` keeps no records. |

A profile can choose its own files with `[history] keep = ["dump", "frame", "output"]`, or `keep = []` for none. If a record cannot be written, the run goes on, and its `warnings` say so. MCP clients have `vink_history` (`action: "list"` or `"remove"`).

### Run health, crash forensics and benchmarks

`vink health` returns a single diagnostic snapshot of a run: whether it is alive, hung (`IsHungAppWindow`), or crashed; crash forensics (exception code, `<module>+0x<offset>`, minidump path, and the last frame captured before the crash); FPS, frametime percentiles, stalls, per-process VRAM and GPU usage plus adapter total and free VRAM (DXGI + PDH); present-vs-capture correlation (`presenting`, `app_hung`, `app_stopped_presenting`, `capture_stalled`); and the last stdout/stderr/`OutputDebugString`/log lines.

```powershell
vink health --profile fl27 --out last-frame.png
vink health --profile mygame --instance b      # that copy
vink health --run rmlq2z8f1-1 --tail 40
```

Crash monitoring runs inside the standard, non-elevated agent via a Win32 mini-debugger rather than `HKLM` WER `LocalDumps`, so no administrator rights are required. For frame timing, the agent opens a real-time `Microsoft-Windows-DXGI` ETW session when it has permission (Administrator or *Performance Log Users*) and otherwise falls back cleanly to WGC frame timestamps and DWM composition timing.

`vink bench` runs a profile or existing run for a fixed window after warmup and exports average FPS, 1 % low FPS, frametime p50/p95/p99, stalls, VRAM and GPU utilization to JSON. Pass `--compare` against a previous report to compute FPS and VRAM deltas.

```powershell
vink bench --profile fl27 --seconds 15 --warmup 3 --out baseline.json
vink bench --profile fl27 --seconds 15 --warmup 3 --out after.json --compare baseline.json
```

With `--times 5`, vink starts the app and measures it five times, one after the other, and gives the middle value of each number. `measurements` has all five. With `--profile`, vink closes only the copy that it started. Frame times cover at most the last 4096 frames of each measurement.

MCP clients have `vink_health` (which also attaches the last pre-crash or current frame as an inline image) and `vink_bench`.

### Performance limits

Write down what your app has to keep, next to your code, and let vink say whether it does. Put `[limits]` in a profile, for `vink bench`:

```toml
[limits]
max_start_ms = 5000          # from the launch until its window shows a picture
min_fps = 55                 # average
min_fps_1pct_low = 40        # average of the slowest 1% of the frames
max_frametime_p99_ms = 25    # 99 of 100 frames take at most this
max_vram_mb = 2000           # highest dedicated VRAM
max_crashes = 0              # measurements in which it may crash, hang or end with an error code (default 0)
times = 5                    # how many times to start the app and measure it (default 5)
seconds = 10                 # how long each time (default 10)
warmup = 2                   # seconds to wait before measuring (default 2)
# timing_source = "etw_dxgi" # only frame times from this source count (or "wgc_frame_timing")
```

```powershell
vink bench --profile mygame --out result.json     # 5 measurements, because the profile has limits
vink bench --profile mygame --times 3 --seconds 20
```

```text
mygame: over a limit
  within        max_start_ms = 5000: 1830, 1790, 2100, 1810, 1805
                5 of 5 measurements are within it
  over          min_fps = 55: 31.2, 30.8, 59.7, 31, 30.9
                4 of 5 measurements are under it
  within        max_crashes = 0: 0, 0, 0, 0, 0
                It failed in 0 of 5 measurements
Measured 5 of 5 times for 10.0 s, after 2 s of warmup. Frame times from etw_dxgi.
On Professional, build 26100, NVIDIA GeForce RTX 4060, 1280x720
```

All limits are optional. Each one is judged by itself, and a person can check it by counting:

- **Over** when more than half of the measurements asked for break it, and **within** when more than half keep it. So with 5, one slow run or two change nothing. Anything else is **inconclusive**, such as 2 against 2.
- **What was not measured counts for neither side.** It never makes a limit pass. The reason is always given: no frame times, no VRAM reported by Windows, an app that stopped drawing or was minimized, or fewer than 100 frames for the two limits about the slowest ones.
- **Frame times from different sources are not compared.** `etw_dxgi` counts the frames that the app makes, and needs an agent with permission (see above). `wgc_frame_timing` counts those that reach the screen, so it never sees more than the refresh rate. If the limit asks for more than that, it cannot tell, unless the app does not get to half of it. Set `timing_source` when your limits are for one of them.
- **A crash, a hang or an error code** counts for `max_crashes`, and the numbers of that measurement do not count. If the app is not drawing when the time is over, vink waits up to 7 seconds to see whether it crashed or hung. Every measurement matters here: one is enough to go over 0.
- **What could not be done is not the app's fault**: no agent, somebody who closed the app, or a person with control of it. It is tried again, and vink gives up after three, or at once if a person took the app: starting it again would take it from them. Then `max_crashes` is inconclusive if the missing ones could change it.

The verdict of the app is the worst of them: over, then inconclusive, then within. The exit code is 0 within the limits, 1 over one, and 2 if it is inconclusive or could not be done. The JSON has the verdict in `limits`, and in `measurements` the numbers of each run with its frame time source, its environment (Windows, GPU, screen) and the other apps that were open in the session, which share the GPU.

The start counts when the window shows something that is not all of one color, so a splash screen counts too. vink may notice it a few tenths of a second late. The first launch after Windows starts is slower than the next ones, and `crash_monitor = true` also makes the start slower: a small test app took 1.1 seconds instead of 0.3. Measure with the same GPU, screen size and power settings that the limits are for.

To measure at a certain point of the app, such as inside a level, put the same `[limits]` in a scenario of [`vink test`](#automated-tests).

</details>

<details>
<summary>Events, waits, multi-step actions, clipboard, game input and Steam</summary>

### Events

`vink events` streams what happens in the Child Session as JSON lines, so a script can wait for something instead of polling:

```powershell
vink events --process notepad.exe                          # windows shown, closed, brought to the front; run processes exiting
vink events --run rmlq2z8f1-1 --type run_ended --count 1       # wait until a run ends
vink events --log C:\Game\game.log --contains ready --count 1 --timeout-ms 60000
vink events --process game.exe --quiet-ms 1500 --type screen_stable --count 1   # wait until the window stops changing
```

| Type | When |
|---|---|
| `window_shown`, `window_closed` | A top-level window with a title appears or goes away |
| `foreground` | Another window comes to the front |
| `process_exited`, `process_crashed`, `run_ended` | A process of a run exits (with its exit code), crashes (with exception code, module+offset and minidump path), or the last process ends |
| `log_line` | A new line in a file given with `--log`, from the file's end when you start |
| `screen_stable`, `screen_changed` | The screen, or the `--process`/`--title` window, stayed unchanged for `--quiet-ms`, or changed after that |

An event of a run has its `run_id` and `run_label`. `vink kill` ends the whole run at once, so only `run_ended` comes, without a `process_exited` for each process. `--type` alone also picks the kinds to stream, and a type that cannot come, such as `log_line` without `--log`, is refused.

Every event has a `seq`. The agent keeps the last 1024 window, foreground and process events, and `--after <seq>` replays the ones after it first, so a script that starts listening after it launched an app still sees the window appear. MCP clients call `vink_wait_event` with the same filters. It returns the first matching event and an `after_seq` to pass to the next call.

Watching the screen captures a small thumbnail five times a second while the subscription lasts. It does not register frames, so frame ids from `vink_screenshot` stay valid.

### Wait for the screen

`vink wait-visual` waits on what a window (or the whole screen) shows, instead of a fixed `sleep`:

```powershell
vink wait-visual non-black --process game.exe --timeout-ms 60000   # the first real frame (not black, not a blank window)
vink wait-visual stable --profile fl27 --quiet-ms 800              # nothing changed for 800 ms (a menu finished animating)
vink wait-visual changed --process notepad.exe                     # it differs from when the wait began
```

The answer says whether the condition held (`met`), how long it took, and for `changed` how much changed and where, in window pixels. When the timeout passes first, the command prints the answer and exits with an error. vink compares a 384-pixel-wide grayscale copy every 50 ms and skips frames the window did not redraw. `--threshold` sets the share of pixels that must differ to count as a change. The default is 0.005 for `stable`, which ignores a blinking caret or a blinking "Press Enter", and 0.0002 for `changed`, which is enough for a few typed characters. MCP clients call `vink_wait_visual`. With `screenshot: true` it also returns the frame the wait ended on.

### Plans: several actions in one request

`vink act` runs a list of steps on one window as a single request. No other client's input lands between the steps, and the plan stops at the first step that fails. A wait that times out counts as a failure. It also stops, even with `--continue-on-error`, when a person takes control of the app from a live view.

```powershell
vink act --process notepad.exe '[
  {"do": "focus"},
  {"do": "key", "keys": ["Ctrl+A", "Delete"]},
  {"do": "paste", "text": "a long block of text"},
  {"do": "key", "keys": ["Return"]},
  {"do": "wait", "until": "stable", "quiet_ms": 400}
]'
vink act --profile fl27 @plan.json --continue-on-error
```

| Step | Fields |
|---|---|
| `click`, `move` | `x`, `y` (window pixels, or pixels of `frame_id`), `button` (`left`, `right`, `middle`, `x1`, `x2`), `double` |
| `drag` | `x1`, `y1`, `x2`, `y2`, `button` |
| `scroll` | `delta`, optional `x`, `y`, `horizontal` |
| `key`, `key_down`, `key_up`, `type`, `paste` | `keys` (names, numpad, punctuation, `0x1C`/`0xE048`); `lease_ms` (`key_down`); `text` (`paste` copies it and presses Ctrl+V) |
| `mouse_move_relative` | `dx`, `dy`, optional `steps`, `duration_ms` (relative `MOUSEEVENTF_MOVE` for 3D cameras) |
| `gamepad` | `buttons`, `lx`, `ly`, `rx`, `ry`, `lt`, `rt`, `hold_ms`, `delay_ms`, `slot`, `hold`, `lease_ms`, `reset`, `disconnect` |
| `focus`, `ui` | `ui` acts on a control by `name`/`control_type` with `action` and `value` |
| `wait`, `wait_window` | `until`: `stable`, `changed` or `non_black` (with `quiet_ms`, `threshold`, `timeout_ms`); `gone` |
| `wait_log` | `contains` (in any case), `since` (`plan`, the default, or `run`), `timeout_ms` (15000): waits for a line in the output or log files of the run given with `--run` or `--profile` |
| `sleep` | `ms` |

The answer lists each step with how long it took, `completed` and `failed_step`. A step that could reach another window than the one you named is refused: a click with only `--title`, or a key with only `--title` or `--hwnd` and no `focus` step before it. MCP clients call `vink_act`, which reports only what the waits saw and why a step failed, and with `screenshot: true` also returns the final frame. A plan that used to take one tool call per action takes one.

### Clipboard

`vink clipboard` reads and replaces the Child Session's clipboard. To enter long text, copy it and paste it, which is much faster than `vink type`:

```powershell
vink clipboard set --file notes.txt --paste --process notepad.exe   # copy the file's text, then Ctrl+V in Notepad
vink clipboard set "some text"
vink clipboard set --image logo.png                                 # copy a PNG image
vink clipboard get                                                  # the text, and the image size if there is one
vink clipboard get --image clip.png                                 # also save the image
```

This is the session's own clipboard. The host's clipboard is shared only when the session started with `--clipboard`. MCP clients call `vink_clipboard` with `action: "set"` and `paste: true` to enter text in one call. `action: "get"` with `image: true` returns the image inline.

### Game input: held keys, relative mouse and virtual gamepad

For games and 3D apps inside the Child Session, vink supports held keyboard keys with auto-release leases, relative mouse movement, a full scancode table (numpad, punctuation, F1–F24, locks, media, and `0xE0xx` extended scancodes), and a driverless virtual XInput gamepad:

```powershell
# Hold movement/sprint keys (automatically released when --lease-ms expires, or sooner with key-up)
vink key-down W Shift --lease-ms 2000 --process game.exe
vink key-up W Shift                     # or `vink key-up` with no keys to release all held keys

# Relative mouse movement (MOUSEEVENTF_MOVE without ABSOLUTE) for 3D cameras and raw mouse input
vink mouse-move-relative -120 45 --steps 5 --duration-ms 50 --process game.exe

# Virtual XInput gamepad (buttons, sticks -1..1, triggers 0..1, timed sequences, leased holds)
vink launch "C:\Games\game.exe" --gamepad --wait-process game.exe
vink gamepad --process game.exe --buttons a,rb --lx 1.0 --rt 1.0 --hold-ms 150
vink gamepad --process game.exe --sequence '[{"buttons":["dpad_down"]},{"buttons":["a"],"hold_ms":120}]'
vink gamepad --process game.exe --lx 1.0 --rt 1.0 --hold --lease-ms 3000
vink gamepad --process game.exe --reset

# A keyboard and mouse of its own: drive it without the focus, and several apps at once
vink launch "C:\Games\game.exe" --input shim
```

By default, keys and mouse are the session's: every app shares them, and vink brings the target window to the front first. With `--input shim` (or `input = "shim"` in a profile) the app gets its own instead, so two copies of a game can receive different keys and mouse movement at the same time and no window has to be in front. The same commands work; vink picks the right one for each window. The app also believes that it is in front all the time, so it does not pause when another window takes the focus. It covers apps that read window messages, `GetAsyncKeyState` and similar, the cursor position, raw input or DirectInput. Not covered: GameInput, Windows.Gaming.Input and 32-bit apps. The app ignores your own keyboard and mouse in the session window: drive it with vink. If an app does not react, `vink doctor` and `vink health` (`own_input`) say how it has read vink's input so far, and warn when it may read it in a way that is not covered. It injects `vink_shim.dll`, so avoid it with anti-cheat games.

[Input modes](COMPATIBILITY.md#input-modes) compares the session's input, an app's own input, the virtual gamepad and the live view: what reaches the app, what it must be, and what has been tested.

The virtual gamepad works without administrator rights or a kernel driver by hooking XInput (`xinput1_4`, `xinput1_3`, `xinput9_1_0`, including `XInputGetStateEx` ordinal 100 and dynamically loaded XInput DLLs) inside the target x64 process via `vink_shim.dll` and feeding it through per-process shared memory (`Local\vink-xinput-<pid>`). Pass `--gamepad` to `vink launch` (or `gamepad = true` in a profile) to pre-attach before the first frame, or call `vink gamepad` directly to attach on demand. The answer says whether the app has the virtual gamepad (`shim_attached`), whether this call put it there (`injected_now`), and how long ago the app last read that slot (`polled_ms_ago`, null if it never did: it reads gamepads in another way, or not now). Avoid with anti-cheat games.

MCP clients have `vink_key_down`, `vink_key_up`, `vink_mouse_move_relative`, and `vink_gamepad` (all four are also available as steps in `vink_act`). Keys and gamepad holds created over MCP are also released automatically if the MCP client disconnects.

### Steam games

A Steam game started in the Child Session does not see the Steam client on your desktop, and fails with "Steam is not running" or opens a second client. With `--steam` (or `steam = true` in a profile), the game uses the client you already have open, which stays on your desktop:

```powershell
vink launch "C:\Program Files (x86)\Steam\steamapps\common\MyGame\game.exe" --steam
```

Point it at the game's own executable, not at Steam. The game runs with your account, so your profile shows it as being played. It needs no administrator rights and changes nothing in the game. Steam runs with your standard rights and cannot follow a game that runs as administrator, so leave `elevated` off for Steam games. The Steam overlay (Shift+Tab) does not open: Steam loads it into the game but does not start its window, probably because the client and the game are in different sessions. Steam Input is untested; vink's own virtual gamepad works. If the game is not in a Steam library folder (a copy, for example), put a `steam_appid.txt` with its app id next to the executable, or it may open on your desktop.

</details>

<details>
<summary>Multiple copies, shadow comparisons, discovery, saved states and generations</summary>

### Two copies of the same app

Many apps and games refuse to start twice. `--instance` starts another copy next to the one already running:

```powershell
vink launch "C:\Games\MyGame\game.exe"
vink launch "C:\Games\MyGame\game.exe" --instance b --instance-object "MyGame Boot"
```

An app finds its other copies by a window or by a named object, usually a mutex. vink hides the windows of other copies by itself. A copy launched without `--instance` only gets this when `hide_rdp` is on; otherwise start it before the others, or give every copy a name. The objects depend on the app, so name them with `--instance-object` (repeatable, `*` matches any text), or in the profile's `[instances]` section and then use `vink run --profile mygame --instance b`. To find them, and the folders each copy needs, see [Find what a new app needs](#find-what-a-new-app-needs).

Each copy is its own run (`vink windows` reports each window's `run_id` and `run_label`). Every command that targets a window (`screenshot`, `key`, `type`, `click`, `drag`, `scroll`, `mouse-move`, `mouse-move-relative`, `key-down`, `key-up`, `focus`, `wait-window`, `wait-visual`, `ocr`, `ui-tree`, `ui-act`, `act`, `clipboard set --paste`, `gamepad`, `events`, and their MCP tools) accepts `--run <id>` (`run_id`) or `--profile <name> --instance <name>` (`profile` + `instance`) without needing an HWND:

```powershell
vink key --profile mygame --instance b Return
vink screenshot --profile mygame --instance b --out copy-b.png
vink screenshot --run rmlq2z8f1-2 --out copy-b.png
vink verify --profile mygame --instance b --out copy-b.png
```

When you pass `--profile` alone and the agent knows running copies of that profile: one running copy → vink uses it; several → vink uses the copy without an instance name; if only named instances are running, vink fails and lists them so you can pass `--instance` (it never picks one silently). When no run of that profile is known (the app was started outside vink), vink falls back to matching by process name. `vink run --instance b --restart` restarts only that copy, `vink stop --profile mygame --instance b` stops only that copy, and `vink stop --profile mygame` stops them all. `vink kill --profile mygame --instance b` and `vink bench --profile mygame --instance b` are for that copy too.

`vink health` and `vink logs` also answer about a copy that has ended. Without `--instance` they take the newest run of the copy without a name, also when it crashed and another copy is still open. When only named copies are known, they take the only one, or fail and list them if there are several.

The commands also take `--process`, `--title` and `--hwnd` for a window that belongs to no run. With `--title` or `--hwnd`, keys and mouse input first bring that window to the front.

`--run` says which copy by itself. `--profile` next to it only gives the port of its agent, and options that contradict it (`--instance`, `--pid`, `--process`) are refused.

**When the app has its own flag or environment variable to keep copies apart** (for example `-userpath <dir>` or `--user-data-dir=<dir>`), **use that first** — it is the preferred way because the app itself keeps its data apart, without file-system redirection. Put those extra arguments and environment variables under `[instances]`; they are only applied when launched with `--instance`:

```toml
[instances]
args = ["-userpath", "{instance_dir}/user"]
env = { MYGAME_PROFILE = "{instance}" }
```

`args` are added after `[app].args`, and `env` overrides the profile's own environment for the same variable name. Templates accept `{instance}` (the instance name), `{instance_dir}` (a per-app, per-instance folder created before launch under `%LOCALAPPDATA%\vink\instances\<app>\<instance>\data`, deleted by `--fresh`), and `{app_dir}`, `{documents}`, `{appdata}`, `{localappdata}`, `{locallow}`, `{saved_games}`, `{user}`.

**By default the copies share their files:** install folder, settings and saved games, so do not save in two of them at once. When the app has no flag of its own to keep them apart, list the folders each instance gets its own version of. This runs two builds of a mod side by side, from one installation:

```toml
[instances]
objects = ["MyGame Boot"]
folders = ["{app_dir}", "{documents}/My Game"]

[[deploy]]
from = "C:/mods/my_mod/build-{instance}"   # build-b for --instance b
to = "{app_dir}/mods"
```

```powershell
vink run --profile mygame                        # the installed build
vink run --profile mygame --instance b --deploy  # build b, next to it
vink compare --profile mygame --instance b --out side-by-side.png --highlight
vink compare --profile mygame --instance a --instance b --seconds 5
vink compare --run rmlq2z8f1-1 --run rmlq2z8f1-2 --no-image
```

`vink compare` (MCP tool `vink_compare`) checks two running copies in one call: it captures both windows back to back, computes the pixel diff and changed region when their sizes match (or reports both sizes and skips pixel diffing without scaling), saves or returns a side-by-side image (`--highlight` adds a third panel with changed pixels in red), and compares health state, FPS/VRAM deltas (`--seconds <n>` samples over a window instead of taking an instantaneous snapshot), and error-like log lines that appear on one side only. Pass `--no-image` (`image: false` in MCP) for the numbers only.

#### The same steps in both copies

`vink shadow` (MCP tool `vink_shadow`) is **experimental**: its name, options and result may still change. It does the steps of a [recording](#record-and-replay) in two running copies and finds the first one after which they differ. Record the steps in one copy, then put both copies where the recording began.

```powershell
vink run --profile mygame                        # both need input = "shim" in the profile
vink run --profile mygame --instance b --deploy
vink record start steps.jsonl
vink key --profile mygame Return
vink click --profile mygame 400 300 --client-area
vink record stop
# restart both copies, or go back to the same screen in both
vink shadow steps.jsonl --profile mygame --instance b --out evidence
```

- **Steps.** No copy gets a step until both are ready for it: the window, the control and the checks of the recording (`vink record expect`) are there. Then it goes to `a` and right after to `b`. Each request names its own run and window, and both copies need a keyboard and mouse of their own (`--input shim`). vink refuses to start, before sending anything, if one has none, if more than one copy fits a name, or if a step would reach both: `vink exec`, the clipboard, or a UI Automation click. Launches and stops in the recording are skipped, because both copies are already open and stay open.
- **Comparison.** After each step, vink waits until both have been the same for half a second (`--settle-ms`). A slower load is not a difference, unless it takes more than 15 seconds (`--timeout-ms`). It compares whether each copy is open, responds or crashed, its windows (process, title without digits, and size), and the picture of the window in use. `--log-errors` adds the error lines in the output and the logs. While a key or a gamepad button is held, it waits for the release to compare.
- **What may differ.** Regions that move (`--mask x,y,width,height`), how much a color may change (`--threshold`), and the share of the picture that may change (`--max-ratio`, 1% by default). Keep them in the profile, under `[shadow]`. A full-screen animation that is never at the same frame in both needs `--max-ratio`, a large region or `--no-image`.
- **Result.** It exits with 0 when they are `equal`, 1 when they are `different` and 2 when they are `not_comparable`: a picture is missing, every picture is one flat color, neither copy did the step as recorded, the app read no input, a person took control, or the time is over (`--max-ms`, 10 minutes by default). A missing picture is never equal. The result also lists what was not compared.
- **Evidence.** For a difference, a new folder inside `--out` (default: `vink\shadow` in the temporary folder) keeps the picture of each copy, their diff, the requests sent so far and the report. vink never deletes these folders. Look through one before you share it: it has what you typed and what the windows showed.
- **Stopping.** If one copy closes, a person takes control, or you press Ctrl+C, vink sends no more steps and lets go of the keys and gamepad buttons it held in both. If a step closes `a`, `b` still gets that same step, to tell whether it closes too. vink never closes a copy.

Two limits: the copies get each step a moment apart, so an app that depends on exact timing may differ by itself, and a difference that shows later than `--settle-ms` after its step counts for a later one. An MCP server answers nothing else while `vink_shadow` runs.

To watch the copies yourself, open a live view of them on your own desktop:

```powershell
vink view --profile mygame --instance a --instance b
vink view --run rmlq2z8f1-1 --fps 60 --format png
```

`vink view` shows one app in a window, or several in a grid. It plays no sound. It asks for up to 30 frames per second (`--fps`, 1 to 60), skips images for unchanged windows, and pauses requests while the view is minimized. The app's own title bar and borders are hidden; `--window-frame` shows them. Apps that draw their own title bar, such as browsers, keep it. `--max-width` sends smaller images, and `--format png` sends exact pixels instead of JPEG. By default, the view tries Windows Graphics Capture first and falls back to PrintWindow. Use `--method wgc` or `--method print-window` to pick one. The tray menu opens the same views.

To drive the app from the view, start it with `--control`, or turn on **Control with mouse and keyboard** in the menu of the view's title bar (right-click it):

```powershell
vink view --run rmlq2z8f1-1 --control
vink view --profile mygame --instance a --instance b --control --pointer free
```

Your mouse, with its side buttons, and keyboard then go to the app while the view is in front. With several apps, they go to the one you click, which gets a blue border. Alt+Tab, Alt+F4, the Windows key and media keys stay on your desktop. Letters depend on the session's keyboard layout, not on your desktop's. When your input does not reach the app, a red notice over the picture says why, for example that the session is disconnected and `vink up` connects it again.

Ctrl+Alt+Shift+D, or **Show details and keys** in the menu of the title bar, shows a panel over each app with its window title, its run, who has control and where your mouse and keyboard go, and lists the view's keys. `--details` opens the view with it shown, and `--details-key` changes its keys. The title bar names that key, so it is easy to find.

Games with a camera want the mouse's movement instead of its position. When the app hides the cursor and keeps it in place, the view keeps your mouse once you click the app (`--pointer auto`). Ctrl+Alt+Shift+M gives it back; the title bar says so, and `--release-key` changes it. The same keys capture the mouse when the view does not notice that the app wants it. `--pointer capture` keeps it from every click on the app, and `--pointer free` never does by itself. While the mouse is free and the app hides and centres its cursor, moving over the picture does not reach the app, so it does not turn the camera; a click sends the mouse again. `--pointer free` always sends it. The details panel says what the app does with its cursor.

You and an AI agent take turns in each app. Your first click, key, wheel turn or captured mouse movement takes control of that app: input from commands and MCP tools to it is refused, what was queued or half done is cancelled, and the keys, buttons and gamepads it held are released. Only moving the cursor over the app does not take control. The agent can still look: screenshots, OCR, UI trees, logs and health keep working, and so does its work in other apps. The title bar, or the header of each app in a grid, says who has control.

Give it back with **Give control back to the agent** in the menu of the view's title bar, by turning **Control with mouse and keyboard** off, or by closing the view. Switching to another window does not give it back. If the view hangs or loses its connection, the agent gets control again by itself, after 10 seconds at most (`--control-lease <ms>`). With `--control-lease 0` the view never takes control, and you share the app with the agent.

```powershell
vink control                                  # the apps that a person controls
vink control status --run rmlq2z8f1-1 --wait 60000  # wait until the person gives it back
vink control release --run rmlq2z8f1-1            # give it back from a terminal
```

The agent sees it as `controller` (`agent` or `person`) in `vink_process_status`, `vink_windows`, `vink_health` and `vink_control`, whose `wait_ms` waits for its turn. A refused input has the code `person_in_control`, or `control_changed` when you took control and gave it back before the input could run: old orders never run later. When two people watch the same app, the last one to click has control.

Apps launched with `--input shim` get your input next to whatever an AI agent does in other apps. The rest share the session's one mouse, keyboard and focus. Your view brings the app to the front, input the agent sends to another of these apps brings that one to the front, and each waits for the other to finish.

To keep what you do as steps that vink can repeat, see [Record what you do yourself](#record-what-you-do-yourself).

Nothing is copied up front, whatever the size of the game. The instance reads the original files, and those it changes, creates or deletes are kept in `%LOCALAPPDATA%\vink\instances` (`instance_files` in the output). The originals never change. An instance keeps its files between runs; `--fresh` starts it from the originals again. Without a profile, use `--instance-folder` (repeatable). Folders can start with `{app_dir}`, `{documents}`, `{appdata}`, `{localappdata}`, `{locallow}`, `{saved_games}` or `{user}`.

To see what stores are on disk and clean up old ones:

```powershell
vink instances                                # app, profile, instance, size, files, last used, running
vink instances rm mygame b                    # remove one stopped instance store
vink instances rm --older-than 7 --dry-run    # preview stores unused for 7+ days and space freed
vink instances rm --all                       # remove every stopped store (running ones are skipped)
```

`vink instances rm` refuses to remove a running instance; stop it first with `vink stop`. When all stores together pass 5 GiB (`VINK_INSTANCES_WARN_MB`, in MiB; set to `0` to disable, or override per call with `--warn-mb`), `vink instances` and `vink run --instance` print a warning naming the cleanup command. MCP clients have `vink_instances` (`action: "list"`, `"remove"` or `"discover"`).

#### Find what a new app needs

`vink instances discover` starts the app once, lets it run, stops it, and prints an `[instances]` block to paste into the profile:

```powershell
vink instances discover mygame                  # runs it for 30 s, then stops it
vink instances discover mygame --seconds 90     # for apps that take longer to reach their menu
vink instances discover mygame --output json    # the whole report, for scripts and agents
```

No copy of the app may be running. While it runs, vink records:

- **Named objects**: the mutexes, events, semaphores and sections the app's processes hold. A mutex the app created is proposed for `objects`. Events, semaphores and sections it created are added commented out, to try if a second copy still finds the first. Objects that existed before the launch, or whose name has a process id, are left out.
- **Files**: what was created or changed in `{app_dir}`, `{documents}`, `{saved_games}`, `{appdata}`, `{localappdata}`, `{locallow}`, the dot folders in `{user}`, ProgramData and Public. `{app_dir}` is proposed when the app wrote in it. Another folder is proposed when its name matches the app's profile, executable, folder or product name, or when it was created while the app ran. Other programs write at the same time, so the rest is added commented out.
- **Registry**: the keys changed under `HKCU\Software`. Copies share the registry, so these are only reported.

vink's own folders, `Temp` and GPU shader caches are left out, and so are objects that Windows or Steam's overlay make in every app that uses them. `--skip <folder>` leaves out more, `--root <folder>` watches another folder (for example the game's root, above `{app_dir}`), and `--ignore-object <name>` never proposes an object. `--keep-running` leaves the app open, but then what it writes when it closes is not seen. Read the block before you use it: a folder another program wrote may look like the app's.

#### Saved states

An instance's own files hold its saves, settings and caches next to what you deployed. Name the part that is its state, and vink can save it, put it back, or clear it without touching the deployed build:

```toml
[state]
paths = ["{documents}/My Game/Saves", "{app_dir}/settings.ini"]   # inside [instances] folders or {instance_dir}
# keep_failures = 5   # states kept after crashes, per app (0 keeps none)
```

```powershell
vink state save level3 --profile mygame --instance b        # copy what b has in its [state] paths
vink run --profile mygame --instance b --state level3       # stop b, put level3 back, launch
vink run --profile mygame --instance b --clean-state        # stop b, clear its state, keep the deployed build
vink state restore level3 --profile mygame --instance a     # a state from b goes into a stopped a too
vink state list --profile mygame                            # newest first
vink state rm level3 --profile mygame
```

Without `[state] paths`, the state is all of the instance's own files, so `--clean-state` does what `--fresh` does. A saved state holds only what the instance changed, created or deleted, never the game, and lives in `%LOCALAPPDATA%\vink\states`. `--state` runs after `--fresh` and before `--deploy`. Saving a running instance works, but files it is writing may be cut short.

A state is saved whole or not at all: if a file cannot be read, because the app has it locked for example, the save fails, and with `--force` the state it was going to replace stays. Links are the exception: they are never followed, and the save lists them as skipped. Each state keeps a list of its files with their SHA-256, and vink checks it before it stops or deletes anything, so a damaged state is never restored. Restoring and `--clean-state` change all the parts or none. If vink is killed halfway, the next `vink run`, `vink launch` or `vink state save|restore` with that instance puts back what it had. States saved by earlier versions still work, and are checked by their number of files and bytes.

When a run of an instance crashes, what it left stays in the instance until something touches it again. So before `vink run` or `vink state restore` change the instance, vink keeps that state as `failed-<run>`, and `vink state list` shows the crash next to it. That works after the agent restarts too, and each crash is kept once, even if you delete its state later. If vink cannot keep it, because a file is locked for example, or the agent does not answer, it stops there and leaves the instance as it is: run the same command again once that is solved, or set `keep_failures = 0` to go on without keeping it. It only knows about crashes that an agent saw: a run that ended with no agent to see it is `unknown`, not a crash, and its state is not kept. MCP clients have `vink_state` (`action: "save"`, `"restore"`, `"list"` or `"remove"`), and `vink_run` takes `state` and `clean_state`. Registry keys are not part of the state yet.

#### Generations

`--deploy` copies a build into an instance and forgets what was there. A generation is a complete copy of what your `[[deploy]]` steps produce, with the SHA-256 of every file, so you can choose which build an instance runs and go back:

```powershell
vink generation create --profile mygame --alias stable       # run the deploy into a new generation; no instance changes
vink run --profile mygame --instance b --generation latest   # stop b, give it the last build, launch
vink generation use stable --profile mygame --instance a     # the same for a stopped instance, without launching
vink generation rollback --profile mygame --instance b       # the one b had before
vink generation alias stable g-9b1f --profile mygame         # stable now names another one
vink generation list --profile mygame                        # ids, aliases, and which instances, saved states and cases use each
vink generation rm g-9b1f --profile mygame                   # only when no instance, alias, saved state or case uses it
vink generation rm --alias stable --profile mygame           # forget a name; its generation stays
vink generation clean --profile mygame --dry-run             # what can be deleted, what stays and why (--older-than, --keep)
```

The profile needs `[instances] folders` and `[[deploy]]`. Optionally, it can say more about what the build needs:

```toml
[generations]
base = ["{app_dir}/data.pak"]     # originals the build needs as they are now; the app's .exe is one too, unless the deploy brings its own
source = "C:/src/mygame"          # git folder the build comes from: its commit is noted down
max_mb = 20000                    # space this app's generations may take, in MiB (unset: no limit)

[[deploy]]
remove = "{app_dir}/mods/old.dll" # a file (or the files of a folder) the instance must not see; the original stays
```

- **An id names the content.** It is a hash of the files, what the deploy removes and the originals it needs. Deploying the same build again gives the same generation. `generation.json` also keeps the profile, the commit and the date, which are not part of the id. Commands take the id, its first digits (`g-` and four or more), an alias or `latest`.
- **A generation is complete or it does not exist.** The deploy writes to a separate folder in `%LOCALAPPDATA%\vink\generations`, so an interrupted or failed one leaves your generations and instances alone. vink checks the files and the originals before it stops an instance, and checks the copy again before it puts it in place, all at once.
- **Your saves stay.** Changing generation replaces only the files that came from one. `[state] paths` are never touched, and a deploy that writes in them is refused, so list your saves and settings there. If the app had changed a deployed file, that change is lost and the result says which file it was. It also counts the files that come from neither, such as logs or what an older `--deploy` left; add `--fresh` to start without them.
- **A file is deployed or it is a save, never both.** While an instance has a generation, `vink state save`, `vink state restore`, `--state` and `--clean-state` refuse a state that includes any of its files. That is always the case without `[state] paths`, because the state is then the whole instance.
- **The build can be the program itself.** If the deploy brings the app's `.exe`, that is the one the instance runs. It believes it is in the original folder, so it finds its other files there. This needs a 64-bit (x64) program and an agent that accepts any app. The elevated agent only starts the exact files an administrator allowed, so `vink run` refuses instead of testing the original one by mistake.
- **You are told what may not repeat.** `limits`, in the result of `create`, `use` and `run`, lists what could make the same generation behave differently: a deploy script that changed the original folders or wrote its temporary path in a file, programs that still run from the original folder, or a profile without `[state] paths` or `[generations] base`.

**Space.** A file that another generation already has takes no more space: `create` links to it after checking its content, and reports how much that was (`shared_bytes`). Instances get their own copies, so an app cannot change a generation, and deleting a generation leaves the files that others use.

vink never deletes a generation by itself. `vink generation clean` deletes the ones nothing needs, of one profile's app or of all of them. It keeps:

- the ones an alias names or an instance has, and the one each instance would get with `rollback`;
- the ones a saved state was made with, `failed-<run>` included: without it, the state would not repeat what it was saved from. States saved by an older vink do not say which one that was, so they keep none;
- the ones a [case](#share-a-run-as-a-case) kept here is about;
- the last one built for each app (`--keep N` for more), and with `--older-than <days>` the ones built since.

`--dry-run` shows the same result without deleting anything: what would go, what would stay and why, and how much space it would free. The [history of runs](#history) does not keep a generation, because every run would. Its records still say which one it was.

| Variable | Default | What it does |
|---|---|---|
| `VINK_GENERATIONS_MB` | no limit | Space that the generations of all apps may take, in MiB. |
| `VINK_GENERATIONS_WARN_MB` | `20480` | `create` warns above this many MiB when there is no limit. `0`: never. |

With a limit, here or in `max_mb`, `create` fails if the new generation does not fit, and says how much it needs. Your generations, aliases and instances stay as they were. The deploy has to run first to know that, so it needs disk space for a whole build meanwhile.

Profiles without generations work as before. MCP clients have `vink_generation`, and `vink_run` takes `generation`.

Some limits:

- Instances share the registry. Unity games, for example, keep their settings (PlayerPrefs) in `HKCU\Software\<studio>\<game>`, so a resolution or volume changed in one copy reaches the others, and the last copy to write wins. Their saves are in `{locallow}`, which `folders` does separate. `vink instances discover` lists the keys an app changes. If the app has an option for where it keeps its settings, use `[instances] args` or `env`.
- 32-bit programs get no `vink_shim.dll`. They always use the original folders and run from there, and `objects`, `input = "shim"` and the gamepad do not apply to them. If a 32-bit launcher starts a 64-bit game, point `launch_exe` at the game's own `.exe`.
- With the elevated agent, every program runs from the original folder, because it only starts the exact files an administrator allowed. With the standard agent, a 64-bit program that the instance has its own version of runs from the instance. `instance_program` in the launch result names the file. Task Manager and other tools may show the original path, because that is where the app believes it is.
- A file the app opens with the right to change it is copied whole into the instance the first time, even if the app then writes nothing. The copy goes to `%LOCALAPPDATA%\vink\instances`, often on another drive than the app, and the app waits for it. With the apps tried this was small (FL27's copies take 4 to 9 MB of a 151 GB install), but a large archive or database opened that way takes that long and that much space in each copy. `vink instances` shows how much each copy takes.
- Some things one Windows session cannot give each copy: an app's own services or drivers, which run outside the app and are shared, and checks tied to the machine, the drive or the install path. Kernel anti-cheat is not supported at all.
- An online service that allows one session per account refuses the second copy with the same account. Kingdom Come: Deliverance does that (error 427). Each copy needs its own account.
- Windows sees an instance's own `.exe` as another program, so the firewall may ask about it again.
- A `[[deploy]]` command only changes the instance if it installs to `{app_dir}`. A path written in the script is the original one. Pass the folder to the script: `run = '& "C:/mods/my_mod/install.ps1" -GameDir "{app_dir}"'`. vink warns about commands that do not use `{app_dir}`. In a generation, `{app_dir}` is a temporary folder: a script that writes that path into a file leaves a path that will not exist.
- Both copies must fit in your GPU's memory. Before starting another copy of a profile, `vink run` checks free dedicated VRAM against `[instances] vram_mb` (or the largest running copy of that profile) plus `[instances] vram_margin_mb` (default 512 MB). By default it warns (`[instances] vram = "warn"`); set `vram = "refuse"` or `"off"`, or override for one launch with `--vram warn|refuse|off`. Set `[instances] max = N` to cap how many live copies of the profile can run at once. If a second copy exits with code 0 within `[instances] handover_ms` (default 5000 ms, override with `--handover-ms`, `0` disables) without showing a window while another copy is running, `vink run` warns that the app probably handed the launch over to the running copy.
- This uses `vink_shim.dll`, so do not use it with online games that have anti-cheat.

</details>

<details>
<summary>MCP setup, screenshots, OCR, UI Automation and resources</summary>

## Connect an MCP client

Register `vink mcp` as a local server over `stdio` in a trusted client. After setup, try asking the agent to “Open Notepad in vink, create a new tab, type 'Hello from vink' and return a screenshot.” Adjust the configuration for your client.

```json
{
  "mcpServers": {
    "vink": {
      "command": "vink",
      "args": ["mcp"]
    }
  }
}
```

A client started before you installed vink does not see the new `PATH` until you restart it. You can also set `command` to the full path, such as `C:\\Users\\<you>\\AppData\\Local\\Programs\\vink\\vink.exe`.

vink speaks MCP revision 2026-07-28, where each request carries its protocol version and there is no `initialize` handshake. Claude Code 2.1.339 and later support it. A client that only knows older revisions gets an "Unsupported protocol version" error that lists the supported one.

The client can start apps, capture screenshots, send keyboard and mouse input, run commands, and read logs. `vink_screenshot` returns the image directly to the MCP client, as PNG or, with `format: "jpeg"`, as a smaller JPEG.

`vink mcp` lists only the tools that most work needs, because every definition takes room in the model's context: about 5,300 tokens instead of 20,400 for all of them. The last one, `vink_more`, names the others, describes them and runs them. `--tools`, or the `VINK_MCP_TOOLS` environment variable, changes the list:

```json
"args": ["mcp", "--tools", "core,ocr,exec"]
```

It takes `core` (the default), `all`, and tool names, separated by commas. `vink_exec` runs shell commands, so `vink_more` does not run it: name it in the list to use it. The list saves context and is not a permission: a client can still call any tool by its name.

Every screenshot has a frame id (`capture.frame.id`). Pass it as `frame_id` to `vink_click`, `vink_drag`, `vink_scroll` or `vink_mouse_move` and give x/y in that image's pixels, even when it was downscaled; `coord_space: "image"` does the same with the last screenshot of the target. Before sending input, vink checks that the window is still the one in the frame: same process, same place and size, in front, and not covered at that point. If anything changed it sends nothing and returns a `stale_frame` error, so the agent looks again instead of clicking blind. `vink_key` and `vink_type` take `frame_id` too, to type only into that window. On the CLI the option is `--frame <id>`.

To save image tokens, call `vink_screenshot` with `diff: true`: after the first frame it returns only the region that changed since the previous screenshot of the same target, and no image when nothing changed (when the window drew nothing new, vink answers without capturing at all). The input tools (`vink_click`, `vink_key`, `vink_type`, `vink_scroll`, `vink_drag`, `vink_mouse_move`) take `observe: true`, which captures the target before and after the action and returns what changed plus new lines in the profile's log files. `vink_diff` compares two saved screenshots.

`vink_ocr` (or `vink ocr`) reads the text in a window with the OCR engine built into Windows, so it also works in games that expose no accessibility tree. With `find` it returns the matches and their center points; pass them to `vink_click` with the same target and `client_area` to click that text.

For standard Windows apps, `vink_ui_tree` lists the window's controls through UI Automation (name, type, click point) and `vink_ui_act` invokes a button, toggles a check box, selects an item, focuses a control or sets a text box by name, without coordinates. The CLI equivalents are `vink ui-tree` and `vink ui-act`. Apps that draw their own UI, such as games and many launchers, expose no controls; use OCR for those.

`vink_observe` combines these in one call and describes a window as text: its named controls as `[type, name, center_x, center_y]`, the text OCR reads as `[text, x, y, width, height]` (without repeating control names), and what changed since the last `vink_observe` of the same target. All positions are client-area pixels, so they go straight to `vink_click` or `vink_act` with `client_area: true`. It attaches an image only when needed (`image: "auto"`). It sends the changed region when that is small, or the whole frame when few controls or text describe the window, as in a game. In Notepad the description is about 1,700 characters and no image, where a screenshot costs about 700 image tokens.

vink also offers MCP resources, which a client can read or watch instead of polling with tool calls:

| Resource | Contents |
|---|---|
| `vink://session/status` | What `vink_status` returns: the session, the agent and its state |
| `vink://windows` | The visible windows in the session |
| `vink://run/{run_id}/logs` | What a run wrote: its log files' new lines and captured output |

A client that opens `subscriptions/listen` with `resourceSubscriptions` gets `notifications/resources/updated` when one changes. Window changes come from the agent's events, a run's logs from new lines in its log files, and the status from runs ending or the session going down. Changes closer together than 250 ms are announced once.

To cut tool calls, `vink_act` runs a plan of input and waits in one call, `vink_wait_visual` replaces fixed sleeps, `vink_clipboard` pastes long text, `vink_verify_change` restarts, deploys, launches and checks an app in one call, `vink_health` summarizes run status, crash forensics, FPS/VRAM, logs and the last frame, `vink_bench` exports and compares JSON performance reports and checks the profile's `[limits]`, and `vink_compare` captures and compares two running copies side by side with pixel diff, FPS/VRAM deltas and one-sided log errors. `vink_shadow` (experimental) does a recording's steps in two copies and finds where they part ways, and `vink_report` writes a page about a case for somebody without vink (see the sections above).

</details>

<details>
<summary>Automated scenarios, visual checks and GitHub Actions</summary>

## Automated tests

`vink test` runs scenario files: a TOML file with a target and a list of steps. It needs no AI model. You can write one by hand, or [make it from a recording](#make-a-test-from-a-recording). See [examples/scenarios/notepad.toml](examples/scenarios/notepad.toml).

| Steps | What they do |
|---|---|
| `run`, `launch`, `stop`, `kill`, `exec` | Start the app of a profile or an executable, end it, run a command |
| `click`, `drag`, `move`, `scroll` | Use the mouse on a place of the window |
| `key`, `key_down`, `key_up`, `type`, `clipboard` | Use the keyboard. `text_env` in `type` takes the text from an environment variable |
| `mouse_move_relative`, `gamepad` | Use the input of a game |
| `ui` | Act on a control with UI Automation |
| `wait_window`, `wait`, `sleep` | Wait for a window to open or close, for the picture to settle or change, or for a time |
| `expect_text`, `expect_ui`, `expect_screenshot`, `expect_health`, `expect_process` | Check a text (OCR), a control, the whole window against a baseline image, or the state of the app. All but the last wait until it holds |
| `replay` | Play a recording, up to its first difference |
| `todo` | Always fails: a step that somebody still has to write |

`on` says where to use the mouse. vink waits for it, and it has to be the only one in the window:

```toml
on = { name = "Save", type = "button" }              # a control (add exact = true for the whole name)
on = { text = "Play level" }                         # a text that OCR reads
on = { image = "play.png" }                          # a PNG of that part of the window
on = { x = 120, y = 80, window = [800, 600] }        # a position, for a window of that size only
```

`at = [x, y]` picks another point than the center, counted from the top left corner of what was found. A step is for the window of `[target]` unless it has its own: `target = { title = "Options" }` is another window of the same app.

With `settle_ms` in `[options]`, vink waits before each input until the window has not changed for that long, for at most `settle_timeout_ms` (3000). Leave it out for an app that never stops moving.

```powershell
vink test examples/scenarios --junit vink-junit.xml
```

A scenario with [`[limits]`](#performance-limits) does its steps several times, and measures the app after the last one each time:

```toml
name = "Level 1 stays fast"

[target]
profile = "mygame"

[limits]
min_fps = 55
max_vram_mb = 2000

[[steps]]
do = "run"
restart = true

[[steps]]
do = "click"
on = { text = "Play level" }

[[steps]]
do = "expect_text"
text = "Level 1"
```

It measures the app that the last `run` or `launch` step started, and closes it after each measurement. The limits of the profile are not used here. A step that fails still fails the scenario, unless the app crashed: that counts for `max_crashes`. Without `max_start_ms`, vink does not wait for the first picture.

`vink test` exits with 1 when a scenario fails or is over a limit, and with 2 when nothing failed but a limit is inconclusive. It writes JUnit XML with `--junit`, and saves the last frames before the failure plus a final screenshot under `--artifacts` (default `vink-artifacts`). The first run of an `expect_screenshot` step, or a run with `--update-baselines`, writes the baseline.

For CI, the repository is also a GitHub Action. Child Sessions need Windows 11 Pro, Enterprise or Education, so use a self-hosted runner where `vink doctor` passes:

```yaml
- uses: nivek-sh/vink@v0.1.0-alpha.24
  with:
    scenarios: tests/vink
    version: v0.1.0-alpha.24
```

The runner must run in your signed-in Windows session (start it with `run.cmd`, for example from a logon task), not as a Windows service: a service runs in session 0, which cannot open a Child Session. GitHub does not charge for self-hosted runners. On a public repository, anyone who opens a pull request could run code on that machine, so only trigger the job on pushes to your branches or by hand (`workflow_dispatch`), never on `pull_request` from forks.

</details>

<details>
<summary>Record, replay and turn manual steps into a test</summary>

## Record and replay

`vink record start session.jsonl` records every request that changes the session (launches, input, UI Automation actions, commands), whether it comes from the CLI or an MCP client. `vink record stop` ends the recording, and `vink replay session.jsonl` does the same steps again. Status queries and screenshots are not recorded.

```powershell
vink record start session.jsonl
vink run --profile mygame --instance b
vink record expect --profile mygame --instance b --text "Press any key"   # the replay waits for it
vink key --profile mygame --instance b Return
vink record stop
vink replay session.jsonl
```

**Targets.** Each line says which run and window the step was for. A replay ties them to the new ones, so pids, window handles and window positions may all be different. A run is the one its recorded launch starts, or the only running one with the same label, instance and executable. Its window is the one with a title it had in the recording, ignoring digits, letter case and the `*` of an unsaved file (`--any-title` accepts the app's only window). If two copies fit, the replay stops without sending the step: name the run with `--link game@b=RUN_ID`, or start each copy with its own `--instance`. Before a click, the window is brought to the front if another copy covers the point. The replay stops if it stays covered, or if the window has another size (`--size-tolerance`, 4 pixels a side by default).

**Waits.** A step waits for its window, for the control a `ui` action uses, and for the checks added with `vink record expect`: text that OCR reads (`--text`), a control (`--ui`, `--ui-type`), what the window looks like (`--image`, saved as a PNG next to the recording) or the health of the run (`--state running`). Each wait ends after the check's own `--timeout-ms`, or 15 seconds; `vink replay --timeout-ms` replaces them all. The recorded times are only a reference. Before each input the replay waits until the window has not changed for half a second (`--settle-ms`), but no longer than the recording paused there. Pauses while a key is held are kept, and `--speed 1` keeps them all (`--speed 2` plays them twice as fast). An app that works in silence, with nothing moving on screen, needs a check to wait for.

**The first difference.** The replay stops at the first step that does not go as recorded and exits with 1. `deviation` in its result has the step, what was expected, what was found and what to try. A crash, another exit code or a wait that no longer holds count too. `--keep-going` skips the step and goes on.

**What a recording cannot do:**

- Steps that name no app, such as a click at screen coordinates, cannot be tied to one. The replay stops there unless you pass `--allow-unlinked`. Record with `--profile`, `--run` or `--process`.
- Two copies started outside vink look the same to it. Start them with `vink run` or `vink launch`.
- Commands (`vink exec`) run as recorded, with any pid or path written in them.
- Deploys, saved states and other changes to files are not in it. Put them back yourself before the replay.
- Recordings made by 0.1.0-alpha.16 or older do not say which run and window each step was for. They still play, at their recorded times (`--speed` as before), and the result says so in `limits`: a slower load, a moved window or another result goes unnoticed. The replay stops if two copies of the app are open, or if a step names a run id, a pid, a window handle or a screenshot of the recorded session, because the same id may belong to another app now. For a run id, say which run it is with `--link RECORDED=RUN_ID`. Record them again to get the rest.

A recording holds what you typed, the titles of the windows and, with `--image`, what they showed. Look through it before you share it.

### Record what you do yourself

`vink view` can write down what you do in an app with your own mouse and keyboard, as steps for `vink replay`:

```powershell
vink view --run rmlq2z8f1-1 --control --record demo.jsonl
# in the menu of the view's title bar: Record > Start recording what I do
vink replay demo.jsonl
```

**Nothing is recorded until you say so.** `--record` only names the file. The recording starts when you choose **Record > Start recording what I do** in the menu of the view's title bar (right-click it), and no command or MCP tool can start it. While it runs, a red bar at the top of the view and `[RECORDING]` in its title say so, with the app, the file and what happens to your typing. The bar is amber during a pause. In a grid, the app that is recorded also has a red border. Pause, go on and stop from the same menu. The next recording in the same view goes to `demo.2.jsonl`. An existing file is only overwritten with `--force`.

**Only what the view sent to that app is recorded.** In a grid that is the app you clicked last when you started. What you do in other apps, in other windows and on your desktop is not in the file, nor are the keys that the view keeps for itself (Alt+Tab, the Windows key, `--release-key`) or what the agent does meanwhile. Ctrl+V is recorded as that shortcut, never with what it pasted.

**What you type is left out by default.** vink cannot tell reliably when a password box has the focus: browsers, games and apps that draw their own controls do not always say so. So every key that writes something is left out, and the recording only says that there was text. Its characters never reach the disk, nor does how many there were. Enter, Tab, arrows, function keys and shortcuts with Ctrl or Alt are kept. Change it in the Record menu at any time, or start with `--record-typing`:

| `--record-typing` | In the menu | For |
|---|---|---|
| `hide` (default) | Leave out what I type | Anything that may be private |
| `text` | Write down the text I type | Filling in forms |
| `keys` | Write down the keys I press (games) | Games, where W is a movement: keeps each key and how long it was down |

vink does not notice other private things: a PIN that you click on an on-screen keypad, or what an image check shows.

**Say what you expect.** With the same menu, the recording notes what must be true at that point: the app looks as it does now, it shows a text or a control (click it), or it is running. These are the checks of `vink record expect`, and the replay waits for them. Change their tolerances or time limits in the file.

**If something goes wrong**, every step up to about a second before is already in the file. Its last line says why it ended: you stopped it, the view closed, the app ended, the connection was lost, or the input failed. If the view itself was killed there is no such line, and the replay says that too.

**What such a recording cannot do:**

- It does not start the app. Start it before the replay.
- The replay stops at text that was left out. Write the text in that line of the file and remove `blocked` and `unlinked`, or skip it with `--keep-going`.
- A drag goes straight from where it started to where it ended, so drawings and curves are lost. Moving the cursor over something without clicking is not recorded.
- Turning the camera, the wheel, a key or a second button while a mouse button is down has no step that does the same. The recording marks the place and the replay stops there.
- It does not work with `--window-frame`.

To keep what you did as a test, see [Make a test from a recording](#make-a-test-from-a-recording).

### Make a test from a recording

A replay is tied to how the app looked that day. `vink record to-scenario` writes the same steps as a scenario for `vink test`, which you can read, change and keep next to your code:

```powershell
# go back to where the recording began, then:
vink record to-scenario demo.jsonl --learn --profile mygame
vink test demo.toml
```

It works with recordings of `vink record` and of `vink view`. The result looks like this:

```toml
[[steps]]
label = "click \"Save\""
do = "click"
on = { name = "Save", type = "button", exact = true }

[[steps]]
label = "expect the text \"Saved\""
do = "expect_text"
text = "Saved"
```

**Use `--learn`.** A recording only says where each click was. With `--learn`, vink does the steps again in the running session, as `vink replay` does, and looks at what is under each click right before it. It takes the first of these that is the only one in the window: a control with a name, a text that OCR reads, or the picture around the point (saved as a PNG next to the scenario). Such a click still works when the window or the control moves. Without `--learn`, or when nothing there will do, the click is by position and a comment says so. It then needs a window of the same size.

**The checks of the recording become steps.** When the app changes, the test fails at the step that no longer works and says what it expected and what it found. Add as many checks as you need while you record: clicks alone prove little.

**What the recording does not have is marked where it happened**, and fails until you write it. `to_fill_in` in the result lists those steps:

- Hidden text becomes a `type` step that takes it from an environment variable, such as `DEMO_TEXT_1` for `demo.toml`. Set it before `--learn` and before `vink test`. For example: `$env:DEMO_TEXT_1 = Read-Host -MaskInput`. It is not written to the file or to the test's report. The screenshots of a failed test do show what the app showed.
- A gesture that vink cannot do, a pause of the recording and a step without an app become `todo` steps.

**Hidden text does not come back through what is around it.** From the last click before the hidden text on, clicks are only found by a control's name, and only if that name shows nothing of what was typed. There are no texts and no pictures from there, and the title of a window that opened later is left for you to write. Pass `--include-private` to write all of it. Checks that you added yourself are always kept, with their pictures. vink cannot know about private things that you did not type, so look through the file and its pictures before you share them.

**Start from a known state.** With `--profile`, or if you recorded the launch with `vink run`, the test starts the app again each time. Otherwise open it first. The same recording always gives the same file, and an existing one is only overwritten with `--force`.

**Limits:**

- Two copies of an app need a profile and an instance name each.
- Custom-drawn lists and sliders whose picture changes with their value are found by position.
- A picture stops matching when the theme, the scaling or the font changes.
- Files that the app had when you recorded (saved states, generations) are not part of the scenario.

</details>

<details>
<summary>Export a case, repeat it, bisect builds and create an HTML report</summary>

### Share a run as a case

A case is one file with what somebody else needs to do a run again: the steps, the profile, which build and which saved state it started from, and how it ended. Record before the app starts, and export once the run ended:

```powershell
vink record start crash.jsonl
vink run --profile mygame --instance b --generation latest --state level3
vink key --profile mygame --instance b Return          # ... until it crashes
vink record stop
# add --profile <path> if the profile is not in a profiles folder
vink case export crash.jsonl --out crash.zip           # writes nothing yet: shows all it would have, and its id
vink case export crash.jsonl --out crash.zip --reviewed c-4f0c2a91d3b8e657
```

The other person looks at it, imports it and allows it. Only then can it run:

```powershell
vink case show crash.zip                                # steps, typed text, commands, files. Runs nothing
vink case import crash.zip                              # checks every file, and that the app here is the same version
vink case trust c-4f0c
vink case run c-4f0c --up                               # same, different or inconclusive; exits with 1 unless it is the same
vink case run c-4f0c --generation latest                # the same steps with your fix
vink case list
vink case rm c-4f0c
```

**What it has.** By default: the steps and checks of the recording, the profile, the ids of the build and the state, the versions of vink and Windows and the GPU, how the run ended, and the last image before a crash (`--no-frame` leaves it out). What may be private or large is only named, unless you ask for it with `--include` (once for each: `--include state --include generation`):

| `--include` | What it adds |
|---|---|
| `state` | The files of the saved state the run started from. They are somebody's saves. |
| `generation` | The files of the build. |
| `env` | The values of the profile's variables. Otherwise only their names go, and `vink case run --env NAME=VALUE` gives them. |
| `dump` | The crash dump, which is a piece of the app's memory. |
| `output`, `logs` | What the app printed, and what its log files gained during the run. |

Without `state` or `generation`, the other person needs the same ones: `import` says what is missing. Originals that the build needs are never included, only their size and SHA-256.

**Read it before you share it.** Your folders are written as `<vink:user>` or `<vink:app_dir>`, and `export` warns when your account or computer name is still in the text. It cannot know what else is private: text typed during the recording, commands, window titles and the image go as they are. That is why the first `export` only shows them. `--reviewed` takes the id of exactly what you saw, and fails if anything changed since.

**A case does what somebody else wrote.** `show` and `import` never run anything. They reject a file with paths that leave their place, steps that a recording does not have, or content that does not match its hashes. `run` refuses until you allow that case with `vink case trust` (`--revoke` takes it back), and MCP clients have no way to do it. vink does not check whether the steps are harmless: they may include commands, and the [Child Session is not a sandbox](docs/TROUBLESHOOTING.md#known-limitations). Trust a case as you would trust a script from the same person.

**The verdict.** `run` uses an instance of its own, so it does not touch yours. `same` means that every step worked and the app ended as it did then. For a crash, that is the same exception at the same offset of the same module, or only the same exception if the profile does not have `crash_monitor = true` in `[app]`. `different` says what changed. `inconclusive` means that it could not tell: a step could not be done here, for example because a person has control of the app, or somebody closed it meanwhile. A crash that depends on timing may need [several runs](#repeat-a-case).

MCP clients have `vink_case`. Cases are kept in `%LOCALAPPDATA%\vink\cases`, and one protects its generation from `vink generation clean`.

### Repeat a case

A failure that comes only sometimes needs more than one run, and so does a fix for it. `vink repeat` (MCP tool `vink_repeat`) does a case several times, one after the other. Each attempt is a `vink case run`: it puts the case's saved state and build back first, so it does not start from what the attempt before left.

```powershell
vink repeat c-4f0c --times 20 --up                      # how often does it fail?
vink repeat c-4f0c --times 20 --generation latest --expect passed   # does the fix hold?
vink repeat c-4f0c --times 100 --until-failure          # stop at the first attempt that goes wrong
```

```text
c-4f0c2a91d3b8e657  20 of 20 attempts
  As the case: 6 of 19 (32%)
  passed      12 (63%)
  app failed  6 (32%)
  timed out   1 (5%)
  not done    1 (not in the rates)
What went wrong:
  6x app failed: crash 0xC0000005 mod.dll+0x1040, as in the case
     Attempts 2, 5, 9, 11, 16, 19
```

| Class | What it means |
|---|---|
| `passed` | Every step went as recorded, and the app did not fail. |
| `app_failed` | The app crashed, hung, or ended with an error code. |
| `timed_out` | A window, a check or the end did not come in time (`--timeout-ms`). |
| `deviated` | A step had another result than recorded, or the app ended by itself when it should not. |
| `setup_failed` | The attempt could not be done: no session or agent, a file that changed, a person with control of the app, or somebody who closed it. Windows not being able to start the app at all is here too. |

- **Not the app's fault, not in the rates.** The rates are of the attempts that could be done. Three in a row that cannot be done end the command (`--max-setup-failures`).
- **The same failure has the same signature**: for a crash, the exception and the place in the module. `failures` groups the attempts by it, with their run ids for `vink runs --run` and `vink logs --run`. Without `crash_monitor = true` in `[app]`, vink only knows the exception, so different crashes may count as one.
- **One build for all.** `--generation latest` is looked up once, so a build made meanwhile does not get mixed in. If the original files of the app change, the attempts that are left are not done.
- **What is kept.** A new folder in `--out` (default: `vink\repeat` in your temporary folder) has `summary.json`, written again after each attempt, and one `attempt-NNNN.json` with all that `vink case run` says of it.
- **Exit code.** 0 when every attempt did what `--expect` says: end as the case did (`same`, the default) or go well (`passed`). 1 when some did not, and 2 when some could not be done or the command itself failed.

If the case ended with a crash or with the app hung, and that no longer happens, each attempt waits for it until `--timeout-ms` is over (15 seconds by default). An app without files of its own (`[instances]`) starts each attempt from what it left before, and `limits` says so.

### Find the build that broke it

`vink bisect` (MCP tool `vink_bisect`) finds the first build that fails. Give it a case and a generation that does not fail. It does the case with one [generation](#generations) after another, each attempt as `vink repeat` does it, and halves what is left each time.

```powershell
vink bisect c-4f0c --good before-menu --up              # up to the generation of the case
vink bisect c-4f0c --good g-51ab --bad latest --times 5 # up to the last one built
```

```text
c-4f0c2a91d3b8e657  9 generations, 31 attempts
Failure:    crash 0xC0000005 mod.dll
First bad:  g-9b21d0c47aa1e05f, made 2026-12-10 16:20Z, 5c02f7be91aa
Last good:  g-03fe5d1c88b2746c, made 2026-12-10 15:02Z, 88d1c0e4b7f3
  Changed: app_dir\mods\mod.dll
...
A good one had to go well 5 times.
```

- **A failure is a proof, and going well once is not.** One attempt that shows the failure makes a generation bad. A good one has to go well `--times` times (3), or more if the failure does not always come: as many as it takes to miss it only 5% of the times, going by how often the bad ones failed. The last good one needs twice as many. If that is more than `--max-times` (20), it says so and blames nobody.
- **Both ends are tried first.** If the good one fails, or the bad one does not, there is nothing to look for.
- **Which failure.** The one of the case, wherever the code is in each build. If the case did not fail, it is the first failure that the bad one shows. `--any-failure` counts them all. A generation that fails in another way, or that cannot be tried, is `unknown` and is left out. If the answer depends on it, you get the candidates.
- **Which generations.** All the ones built here after the good one and before the bad one, by when each was first made. `--among g-1,g-2` names them instead, the oldest first.
- **It may have come more than once.** The search skips most generations, so it does not see a failure that went away and came back. `--all` tries every one.
- **It names a build, not a cause.** It lists the files that changed from the last good one, but does not say which of them is to blame. Without `crash_monitor = true` in `[app]`, different crashes may count as the same failure.
- **What is kept.** A new folder in `--out` (default: `vink\bisect` in your temporary folder) has `bisect.json`, written again after each attempt, and a folder for each generation with the `summary.json` of its attempts, which `vink report --with` takes.
- **Exit code.** 0 when it was found. 1 when the attempts do not say which one it is. 2 when they could not be done, when `--max-ms` was over, or when the command itself failed.

The app needs files of its own to put each generation in (`[instances]`).

### Report what failed

`vink report` turns a case into one HTML page. Anybody can open it in a browser, without vink and without a network, and see what failed, at which step, and whether a fixed build still fails. Save the result of each run of the case to a file, and name the file as the report should call it:

```powershell
vink case run c-4f0c --output json > broken.json
vink case run c-4f0c --generation latest --output json > fixed.json
vink report c-4f0c --with broken.json --with fixed.json --out report.html
```

`c-4f0c` can also be the file of a case that you did not import. Without `--with`, the report is about the original run only.

- **What it shows.** The result of each run at the top, then the first difference, the steps side by side, the crash, the pictures, and the output and logs that the case has. At the end it says what is missing. vink never estimates a number that nobody measured.
- **Other results.** `--with` also takes the `report.json` in the folder that `vink shadow` keeps, with its pictures, the file of `vink bench --out`, with the verdict of its `[limits]` if it has them, and the `summary.json` in the folder of a [`vink repeat`](#repeat-a-case), with how many attempts failed. Two benchmarks are put side by side, with the change. Each kind is recognized by its content. A result of another case is refused.
- **The same as data.** `--json report.json` writes the same content for a program to read, with a `format` number.
- **The page is safe to open.** It has no scripts and loads nothing, and the browser is told to block both. Titles, logs and file names are shown as text. Pictures are checked and written again, and anything that is not a PNG is left out.

**Read it before you share it.** The folders that vink knows are written as `<vink:user>` or `<vink:app_dir>`, also in the results and the logs, and the command warns when your account or computer name is still in the text. The crash dump never goes in. Typed text, commands, window titles, logs and pictures go as they are. `--no-pictures` leaves out every picture.

Some limits: each picture may have up to 40 million pixels, only the last 256 KB of each log go in, and `vink case run` keeps no pictures or logs of its own, so those are from the original run. A result of `vink case run` is about one run: a crash that depends on timing may stay away without a fix, so give the report a `vink repeat` too. MCP clients have `vink_report`.

</details>

<details>
<summary>SDK examples and optional local usage metrics</summary>

## Python and TypeScript SDKs

To drive vink from your own test code, use the [Python SDK](sdk/python/README.md) or the [TypeScript SDK](sdk/typescript/README.md). Both start `vink mcp` and call its tools, so they have every capability described above and the same security checks:

```python
from vink_sdk import Vink

with Vink() as vink:
    vink.run("notepad", restart=True)
    vink.key(["Ctrl+N"], process="notepad.exe")      # a new tab, not your documents
    vink.type("hello", process="notepad.exe")
    vink.click_text("File", process="notepad.exe")   # OCR, then click
```

## Usage metrics (optional, local)

Usage metrics are off by default. `vink metrics enable` starts writing one line per CLI command and MCP tool call to `%LOCALAPPDATA%\vink\metrics.jsonl`: its name, whether it succeeded, and how long it took. No arguments, paths or error messages are recorded, and nothing is sent anywhere. `vink metrics show` summarizes calls, failures and p50/p95 durations per command; `vink metrics disable` stops recording and `vink metrics clear` deletes the log.

</details>

## Documentation

- [Troubleshooting](docs/TROUBLESHOOTING.md): common errors, their fixes, and known limitations. Run `vink doctor` first.
- [Comparison](docs/COMPARISON.md): how vink compares with other tools, and when to choose them instead.
- [Pilot guide](docs/PILOTS.md): try vink on a real bug of yours, step by step, and measure whether it helps.
- [Compatibility](COMPATIBILITY.md): Windows setups and apps that have been tried. Share yours with `vink doctor --report`.
- [Architecture](docs/ARCHITECTURE.md): how the host, agent, CLI, MCP server and shim fit together.
- [Security](SECURITY.md): what vink protects, what it does not, and how to report a vulnerability.
- [Profile gallery](profiles/README.md): the bundled profiles, the profile format, and how to add yours.
- [Contributing](CONTRIBUTING.md): how to report bugs, share profiles and send changes.
- [Roadmap](docs/ROADMAP.md): what is done, what comes next, and what depends on demand.

## Build from source

Install stable Rust with the Windows MSVC toolchain and Visual Studio Build Tools with **Desktop development with C++** and the **Windows SDK**. Run these commands from an x64 Developer Command Prompt or Developer PowerShell.

```powershell
cargo test --workspace --locked
cargo build --workspace --release --locked
.\target\release\vink.exe --version
```

Cargo builds `vink.exe`, the windowless launcher `vinkw.exe` and `vink_shim.dll` under `target\release`. To update a local build, pull and rebuild. GitHub Actions publishes the Windows x64 ZIP, installer and signed checksums when a version tag matches the Cargo version.

Both executables embed [the Windows icon](assets/vink.ico). After editing [the vector source](assets/vink.svg), run `pwsh -File assets/build-icon.ps1` on Windows to regenerate the PNG and ICO before building. The smallest sizes use a wider pointer for the notification area.

## License

vink is Copyright (C) 2026 Kevin Rojas and free software under the [GNU Affero General Public License v3.0 or later](LICENSE). You can use it for any purpose, including testing commercial games and apps, without sharing your own code: the license covers vink, not the apps you test with it. If you distribute a modified vink, or offer one to others over a network (for example as a hosted service), you must publish your changes under the same license.

The [Python](sdk/python) and [TypeScript](sdk/typescript) SDKs, the [profiles](profiles) and the [examples](examples) are under the [MIT License](sdk/python/LICENSE), so you can use them in code under any license.

If you want to ship vink, or a modified vink, inside a closed-source product, ask for a commercial license by opening an issue.
