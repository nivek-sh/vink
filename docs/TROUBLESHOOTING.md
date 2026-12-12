# Troubleshooting

Start with `vink doctor`. It checks the setup and prints the command that fixes each problem. MCP clients can call `vink_doctor`.

## Common errors

| Symptom | Cause | Fix |
|---|---|---|
| `Could not connect to vink agent on \\.\pipe\vink\...` | No session is running, or the agent did not start in it. | `vink up`. If it times out, run `vink doctor` and check `autostart` and `credentials`. `vink preview show` shows the Child Session desktop. If a session is open but its agent is gone, `vink up --repair` logs it off and starts a new one. |
| `Timed out ... waiting for vink-agent` after `vink up` | Autostart is missing or points to another `vink.exe`, Windows is waiting for a password, or the session is still logging on. | `vink autostart install`, then `vink auth save`. Open `vink preview show` to see a logon prompt. |
| `Protocol mismatch: ...` | The agent and the CLI (or MCP server) are different vink versions, usually after an update. An MCP client started before the update keeps running the old `vink mcp`. | `vink up --repair` (or `vink shutdown`, then `vink up`). For the elevated agent, also run `vink autostart install --elevated` (Windows asks for administrator approval). |
| `... asks to run as administrator, and this agent runs without administrator rights` | The app's manifest asks for elevation, and the standard agent cannot grant it. | Try `run_as_invoker = true` in the profile (or `--run-as-invoker`). If the app really needs administrator rights, install the elevated agent (`vink autostart install --elevated`), allow the app (`vink allow add <profile or exe>`), set `elevated = true` in the profile, then `vink shutdown` and `vink up`. |
| `Profile ... needs the elevated agent` | The profile has `elevated = true` and the session runs the standard agent. | Same as above: install the elevated agent, `vink allow add <profile>`, then `vink shutdown` and `vink up`. |
| `This elevated vink-agent only launches apps an administrator allowed` | The elevated agent limits launches for standard clients. | `vink allow add <profile or exe>` (Windows asks for administrator approval). `vink allow list` shows what is allowed. |
| `... may only be launched with the arguments an administrator allowed` | The profile's `args` changed, or a named copy adds its own `[instances] args`. | `vink allow add <profile>`, or `vink allow add <profile> --instance <name>` for a copy. |
| `Another window is on top of the app` | A window of a process vink did not launch covers the app and takes its clicks. Often it is the Windows Firewall prompt, which Windows shows once per executable path. | vink never answers it. Open the preview from the vink icon in the notification area and answer it yourself (allowing needs administrator approval; the app usually works without answering). `vink health` and `vink runs` list these windows in `covered_by`. |
| `... changed since an administrator allowed it` | The app was updated, so its SHA-256 no longer matches. | Run `vink allow add` again for it. `vink allow list` marks the changed apps. |
| `` `exec` is disabled on this elevated vink-agent `` | `exec` would run as administrator for any process. | Re-register with `--allow-exec`, or with `--admin-clients-only` and run your client elevated. |
| `Safety guard blocked input` | The agent runs in your desktop session, not the Child Session. | `vink shutdown`, then `vink up`. Only use `agent --allow-console-input` for debugging. |
| Screenshots are black | The app renders with an API the selected capture method cannot read, or the window is minimized. | The default (`auto`) uses Windows.Graphics.Capture, which sees what the compositor shows. If the result has `blank: true` (every pixel the same near-black color), restore the window, or try `--method print-window` or `--method gdi`. A dark scene is not blank. |
| `Run ... is unknown to this agent` | The agent restarted (`vink shutdown`, `vink up --repair`, a crash) or forgot the run after 64 newer ones. | `vink runs` lists the runs it knows. Stop older processes with `vink stop --profile`, which falls back to process names, or `vink kill --process`. |
| A launch warns that a process `started outside the run's job` (`target_ownership: inferred`) | The launcher handed the app to another process, which is not part of the job. | Nothing to fix: `stop` and `kill` still stop it. Point the profile at the app's own executable to make it part of the job. |
| A launch warns that a process `was already running before this launch` | Another copy of `--wait-process` was open before the launch and no new one appeared before the timeout. | The run does not include it, and `stop --run` leaves it running. Close the old copy, or raise `--timeout-ms`. |
| A request fails with `expired` | It waited longer than 15 s for its lane: another client kept the input lane busy (a long `type` or `drag`), or four long `exec` commands were running. Nothing was done. | Retry when the other work ends. `vink status` shows the busy and waiting requests per lane. |
| A request fails with `indeterminate` | The agent failed while running it, so it may have partly happened. | Take a screenshot or check the app before retrying. Report the message in the agent log as a bug. |
| `No answer from the agent ... it is still running` | The response did not arrive in time, and the agent is still working on the request. vink did not send it again. | Wait for it to end, then check the result, for example with `vink runs` or a screenshot. |
| An input tool returns `stale_frame` | The window in the frame moved, was resized, closed or restarted, another window is in front of it, or covers the point. | Take a new screenshot and use its frame id. The message says what changed. |
| A program from your startup apps shows its window on your desktop after `vink up` | The Child Session is one more logon, so Windows would start your startup apps there too. vink skips them, unless you pass `--startup-apps` or set `startup_apps = true`. It cannot skip them if an older version, up to `0.1.0-alpha.15`, registered the standard agent as one of them. If the program is already open on your desktop, its second copy may ask it to show itself. | Close the window. Run `vink autostart install` once after updating, so the agent stops being a startup program. You can also turn the program off in Task Manager > Startup apps, which also stops it from starting on your desktop. |
| An app with its own input (`--input shim`) ignores the keyboard or the mouse | It may read them through something vink does not cover, such as GameInput. `vink doctor` (`own_input`) and `vink health --run <id>` say how it has read vink's input so far. | If they show a warning, use the session's input: `input = "session"` or no `--input`. Only one app at a time can be driven that way. |
| The app runs slowly or renders in software | The RDP GPU policy is off, or Windows has not restarted since `vink setup`. | `vink setup` (Windows asks for administrator approval), then restart Windows. `vink doctor` checks both. |
| The app exits at start or says remote sessions are not supported | The app checks for Remote Desktop. | Set `hide_rdp = true` in the profile to inject `vink_shim.dll`. Do not do this for online games with anti-cheat. |
| A Steam game exits at start, says Steam is not running, or opens Steam in the Child Session | Steam games look for the client in their own Windows session. | Open Steam on your desktop and launch the game's executable with `--steam` (`steam = true` in a profile). |
| `Could not connect this session to Steam` | Steam ran in the Child Session before, and its objects are in the way. | `vink shutdown`, then `vink up`. |
| `The elevated agent cannot separate ...` | The app runs as administrator, and the folder in `[instances] folders` is protected, for example in `Program Files`. Files you can change without administrator rights would end up in an elevated app. | Leave that folder out, or install the app in a folder your account can write to. |
| An instance does not use a file you deployed | The `[[deploy]]` command wrote to the original path, or the file is an `.exe`, which always runs from the original folder. | Install to `{app_dir}` in the `[[deploy]]` step, and check the folder in `instance_files`. |
| `Instance ... is running. Stop it first` or instance stores use too much disk space | Instance stores under `%LOCALAPPDATA%\vink\instances` stay on disk between runs, and `vink instances rm` refuses to delete a store while that instance is running. | Run `vink instances` to see sizes and running status. Stop the copy first (`vink stop --profile <name> --instance <instance>` or `vink stop --run <run_id>`), then clean up with `vink instances rm <profile or app> <instance>`, `--older-than <days>`, or `--all` (add `--dry-run` to preview). Set `VINK_INSTANCES_WARN_MB` (default `5120`, `0` disables) to change the size warning. |
| `Profile '...' already has N running copies (max = N)` | `[instances] max` in the profile caps how many live copies may run at once. | Stop one of the listed runs with `vink stop --run <run_id>`, restart an existing instance with `--restart`, or raise `[instances] max` in the profile. |
| `Low GPU memory` / `Not enough GPU memory for another copy of ...` | Free dedicated VRAM on the session's GPU is less than what one copy needs (`[instances] vram_mb` or the largest running copy) plus `[instances] vram_margin_mb`. | Stop another running copy, lower graphics settings, adjust `[instances] vram_mb` / `vram_margin_mb`, or override for one launch with `vink run --vram warn` or `--vram off`. |
| `... exited with code 0 after ... ms without showing a window` (`The app probably passed the launch to the running copy`) | The second copy detected the first one through a single-instance mechanism and forwarded its command line instead of staying open. | Add the app's single-instance mutex/event/section names to `[instances] objects` in the profile, or pass an app flag that allows multiple copies. Adjust or disable the window with `[instances] handover_ms` or `--handover-ms`. |
| Antivirus flags `vink_shim.dll` or `vink.exe`, or `vink` suddenly fails with `Permission denied` or is not found | The binaries have no Authenticode signature yet, and starting by itself as administrator, DLL injection and API hooking look like malware techniques. Defender puts the file in quarantine. | Follow [Microsoft Defender blocks vink](../README.md#microsoft-defender-blocks-vink). Leaving off options that use the DLL, such as `hide_rdp`, avoids the injection. |
| `This vink was installed with Scoop` (or winget) from `vink update` | The package manager owns the files. | `scoop update vink` or `winget upgrade nivek-sh.vink`. |
| `Release ... has no SHA256SUMS.txt.minisig` | The release was published before signing started, up to `v0.1.0-alpha.3`. `vink update` and `install.ps1` refuse it. | Use a newer release. If you need that one, download its ZIP by hand: see [Verify the installer before running it](../README.md#verify-the-installer-before-running-it). |
| `[vink-supervisor] vink-agent exited ...; restarting` in the agent log | The agent crashed. The supervisor started by `vink host` and autostart restarts it, and gives up after 5 crashes within a minute. | Open an issue with `vink doctor --report` and the steps that crashed it. |

## Known limitations

- Only Windows 11 Pro x64 is verified. Home editions cannot host Child Sessions.
- Windows allows one Child Session per user, so one vink session per account. Two apps in the same session share the GPU and VRAM.
- The Child Session shares your files, network, and credentials. It is not a sandbox.
- Games with kernel anti-cheat may refuse to run in a remote session, with or without the shim.
- Some DirectX full-screen exclusive modes do not capture; use windowed or borderless mode.
- Audio is muted unless the profile or `vink up --audio` enables it.
- UI Automation and OCR are only as good as the app's accessibility data and the rendered text.
- Games started through Steam, Epic, or another launcher that is already running on your main desktop open there, in the launcher's session, not in the Child Session. Point the profile at the game's own executable, and set `steam = true` for Steam games. If the game insists on another launcher, that launcher has to run inside the Child Session too.
- Microsoft Store and Game Pass apps cannot be launched by path: their executables sit in the protected `WindowsApps` folder. vink does not launch packaged apps yet.
- vink signs in to the Child Session with your Windows password. Accounts without one (PIN-only Windows Hello, passwordless Microsoft Entra ID) are untested and will probably not sign in automatically.
- Sessions render at about 30 FPS unless `DWMFRAMEINTERVAL` is set. `vink init` sets it to 15 ms (about 60 FPS); otherwise run `vink setup --frame-interval-ms 15` as administrator. `vink doctor` warns when it is missing.
- A session keeps the resolution it started with. `vink up --width/--height` on a running session returns a warning; run `vink shutdown` first to change it.

## Collecting details for a bug report

```powershell
vink doctor --output json > doctor.json
vink status > status.json
vink logs --profile <name> --tail 200 --history
```

Attach these files and the output of the failing command to the issue.
