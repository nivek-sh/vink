# Compatibility

Which Windows setups and apps vink has been tried with. Results depend on the app, the GPU driver and the Windows build, so treat a row as "worked for someone", not a guarantee.

To add your result, follow [How to test an app](#how-to-test-an-app), run `vink doctor --report`, then open a [compatibility report](https://github.com/nivek-sh/vink/issues/new?template=compatibility.yml) and paste the output. The report includes your Windows build, GPU and driver, vink version, agent mode and check results, but no user names or paths.

## Windows

Each PC with results has a letter. The Apps table refers to it.

| PC | Windows | Build | GPU | Driver | vink versions tried |
|---|---|---|---|---|---|
| A | Windows 11 Pro x64 | 26300 | NVIDIA GeForce RTX 4060 Ti 8 GB | not recorded | 0.1.0-alpha.3 to 0.1.0-alpha.17 (maintainer's PC) |

`vink doctor --report` gives the Windows build, the GPU with its driver version, the vink version and the agent mode. To add your PC, open a compatibility report: it gets the next letter.

Requirements, from `vink doctor`:

- Windows 11 Pro, Enterprise or Education. Home cannot host Child Sessions.
- Child Sessions enabled and the RDP hardware GPU policy set (`vink setup`).
- A WDDM GPU driver. Without one, apps render in software.

## Apps

Goal: 20 apps checked on more than one PC. So far, every result below comes from PC A only.

Each check has one of four results:

- **works**: the check passed every time it was tried, with only profile settings and flags.
- **partial**: it passed with a workaround, only some of the times, or only in part. The notes say which.
- **incompatible**: it failed. The notes say how, and why if known.
- **untested**: nobody tried it with the vink version in the row.

Columns:

- **Agent**: the agent that ran the app, `standard` or `elevated` (`vink init --elevated`).
- **Profile**: the profile and the settings that matter: `hide_rdp`, `input = "shim"`, `steam`, `[instances]`.
- **Start**, **Two copies**, **Data isolation**, **Input** and **Replay**: the checks in [How to test an app](#how-to-test-an-app).
- **vink**: the version tested. `dev` means a build from `main` before that release.

| App | PC | vink | Date | Agent | Profile | Start | Two copies | Data isolation | Input | Replay | Notes |
|---|---|---|---|---|---|---|---|---|---|---|---|
| dx11-spin (vink's D3D11 test app, [`examples/dx11-spin`](examples/dx11-spin)) | A | 0.1.0-alpha.16 to 0.1.0-alpha.17 dev | 2026-12-10 to 2026-12-12 | standard, elevated | written by the tests; `input = "shim"`, `[instances] folders = ["{app_dir}"]` | works | works | works | works | works | The app vink's own end-to-end tests use. Two copies at 66 FPS each. With its own input, each copy reads keys, clicks, relative mouse and gamepad sent to it, through all four input paths. The replay sends each step to the right copy after a restart. |
| Notepad (Windows 11) | A | 0.1.0-alpha.16 | 2026-12-11 | elevated | `notepad` | works | partial | untested | works | untested | Copy `b` opens its window in the first Notepad process, and `vink run` warns that `b` handed over to it. Reopens the tabs of its last session, so press `Ctrl+N` before typing. |
| SP Football Life 2027 (with Sider) | A | 0.1.0-alpha.16 dev | 2026-12-11 | elevated | `fl27`; `hide_rdp`, `input = "shim"`, `[instances] objects` and `folders` | works | works | works | works | untested | Starts through its launcher. Needs the elevated agent on some installs (`vink init --elevated`, then `vink allow add fl27`). Two copies need its boot mutex in `[instances] objects`. Tried in menus and up to the line-ups of a quick match, not in a full match. Each copy loads its own mod build; the original install and saves did not change. Reads input through messages and raw input. |
| Big Ambitions (Unity 2022.3) | A | 0.1.0-alpha.16 dev | 2026-12-11 | elevated | own; `input = "shim"`, `[instances] folders = ["{app_dir}", "{locallow}/Hovgaard Games/Big Ambitions"]` | works | works | works | works | untested | Without both folders, the second copy hangs while loading. The original saves did not change. Two copies took different clicks at once. Reads input through messages, raw input and the cursor. |
| Cyberpunk 2077 (GOG) | A | 0.1.0-alpha.14 | 2026-12-10 | standard | `vink launch`, no profile | works | works | untested | untested | untested | From the [instance study](docs/research/instance-spike.md). Two copies at 33 FPS each on the title screen; two copies in game would not fit in 8 GB of VRAM. Mods (CET) write inside the install folder. |
| BeamNG.drive | A | 0.1.0-alpha.14 | 2026-12-10 | standard | `vink launch`, no profile | works | works | untested | untested | untested | From the instance study. Each copy needs its own `-userpath <folder>`; in a profile, `[instances] args = ["-userpath", "{instance_dir}/user"]`. Without it the second copy exits with `0xC0000409`. |
| The Executive (Unity, Steam) | A | 0.1.0-alpha.14 | 2026-12-10 | standard | `vink launch` and the study's Steam bridge script | works | works | untested | untested | untested | From the instance study. Without Steam in the session it exits at start. With the bridge it starts, and two copies ran at once. vink now has the bridge as `steam = true`. |
| Kingdom Come: Deliverance (Steam) | A | 0.1.0-alpha.15 dev | 2026-12-10 | not recorded | `vink launch` with the Steam bridge, `--instance` and `--instance-object` | works | works | untested | untested | untested | Two copies in the main menu after renaming its two mutexes (`[instances] objects`). Windows Firewall asks about network access in the session; it kept running without an answer. |
| Skyrim Special Edition (Steam) | A | 0.1.0-alpha.15 dev | 2026-12-10 | not recorded | `vink launch` with the Steam bridge, `--hide-rdp` and `--instance` | works | works | untested | untested | untested | Refuses remote desktop without `hide_rdp`. Looks for its other copy by window class; the shim hides it. Windows Defender once flagged the unsigned `vink.exe` while the shim loaded into it. |
| Little Nightmares (Unreal Engine 4, Steam) | A | 0.1.0-alpha.16 dev | 2026-12-11 | elevated | `hide_rdp`, `steam`, `[instances] objects` | partial | incompatible | untested | untested | untested | Reached its title screen on 2026-12-10; on 2026-12-11 it stayed on its loading screen, cause not found. The second copy gets past its mutex, then exits with `0xC0000409`, cause not found. |
| Mod Organizer 2.5.2 | A | 0.1.0-alpha.14 | 2026-12-10 | standard | `vink launch`, no profile | untested | untested | untested | untested | untested | The instance study needed a test agent: vink's job object blocked MO2 from starting games. vink lets such apps start other programs since then, but nobody tried MO2 again. Two copies need MO2's own `--multiple`; without it the second hands its work to the first and exits. |

## How to test an app

Use a PC where `vink doctor` shows no `[FAIL]`. Every step uses the CLI. `myapp` is your profile's name.

**Do not use the shim with online games or games with anti-cheat.** The shim is `vink_shim.dll`. vink loads it into the app with `hide_rdp = true`, `input = "shim"`, a gamepad, and `[instances] objects` or `folders`. Anti-cheat may see it as a cheat and ban the account.

1. **Prepare.**
   - `vink up` starts the session.
   - `vink profile new myapp --exe "<path to the app's exe>" --detect` writes a profile.
   - Set `hide_rdp = true` only if the app refuses to run in remote desktop.
2. **Start.**
   - `vink run -P myapp`.
   - `vink windows` lists the app's window with its run.
   - `vink screenshot -P myapp -o start.png` shows the app, not a black or empty picture.
   - Result: works if both hold.
3. **Input.**
   - Send what the app uses: `vink key -P myapp Escape`, `vink click -P myapp <x> <y>`, `vink type -P myapp "hello"`.
   - For games, also try `vink key-down`, `vink mouse-move-relative` and `vink gamepad`.
   - Take a screenshot after each one: the app reacted.
   - With `input = "shim"`, `vink doctor` has an `own_input` line that says how the app read the input.
4. **Two copies.**
   - Leave the first copy open and run `vink run -P myapp --instance b`.
   - `vink compare -P myapp --instance b` shows both copies side by side. Both must draw.
   - Then send a key with `--instance b`: only `b` reacts.
   - If the second copy says it is already running, or closes, the app looks for its other copy. Write what it said in the notes. Some apps pass with `[instances] objects`: see [`profiles/fl27.toml`](profiles/fl27.toml).
   - If `vink run` warns that `b` handed over to another copy, the result is partial.
5. **Data isolation.**
   - Find where the app writes its settings and saves. List them in `[instances] folders`, such as `{app_dir}`, `{documents}/MyGame` or `{locallow}/Studio/Game`. If the app has an option for its data folder, use `[instances] args` with `{instance_dir}` instead.
   - Before the test, note a hash of the original settings or save file: `Get-FileHash <file>`.
   - In copy `b`, change a setting or save. Then `vink stop -P myapp --instance b`.
   - `vink instances` lists the files of `b`. The original file has the same hash as before.
   - Start `b` again: the change is still there.
6. **Replay.**
   - `vink stop -P myapp`, then `vink record start test.jsonl`.
   - `vink run -P myapp`, then a few `vink key` or `vink click` steps with `-P myapp`.
   - Add a check: `vink record expect -P myapp --text "<text on screen>"`.
   - `vink record stop`, then `vink stop -P myapp`.
   - `vink replay test.jsonl` starts the app again and does the same steps. It works if it ends without a difference (exit code 0).
7. **Clean up and report.**
   - `vink stop -P myapp --instance b`, `vink stop -P myapp`, `vink instances rm myapp b`.
   - With the session still running, run `vink doctor --report`. Open a [compatibility report](https://github.com/nivek-sh/vink/issues/new?template=compatibility.yml) and paste the output, with one result per check.

## Known not to work

- Games with kernel anti-cheat usually refuse to run in a remote session, with or without the shim. Do not use the shim with online games.
- See [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md#known-limitations) for other limitations.
