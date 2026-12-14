# Compatibility

Which Windows setups and apps vink has been tried with. Results depend on the app, the GPU driver and the Windows build, so treat a row as "worked for someone", not a guarantee.

To add your result, follow [How to test an app](#how-to-test-an-app), run `vink doctor --report`, then open a [compatibility report](https://github.com/nivek-sh/vink/issues/new?template=compatibility.yml) and paste the output. The report includes your Windows build, GPU and driver, vink version, agent mode and check results, but no user names or paths.

## Windows

Each PC with results has a letter. The Apps table refers to it.

| PC | Windows | Build | GPU | Driver | vink versions tried |
|---|---|---|---|---|---|
| A | Windows 11 Pro x64 | 26300 | NVIDIA GeForce RTX 4060 Ti 8 GB | 32.0.16.2147 (recorded 2026-12-13) | 0.1.0-alpha.3 to 0.1.0-alpha.20 (maintainer's PC) |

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
| VLC media player 3 (64-bit) | A | 0.1.0-alpha.19 | 2026-12-13 | elevated | [`vlc`](profiles/vlc.toml); `[instances] folders = ["{appdata}/vlc"]` | works | works | works | partial | untested | Each copy writes its own `%APPDATA%\vlc`, and the original folder did not change. A click on the volume of copy `b` changed only `b`. `Ctrl+Up` sent to it did not change the volume. |
| Notepad (Windows 11) | A | 0.1.0-alpha.16 | 2026-12-11 | elevated | `notepad` | works | partial | untested | works | untested | Copy `b` opens its window in the first Notepad process, and `vink run` warns that `b` handed over to it. Reopens the tabs of its last session, so press `Ctrl+N` before typing. |
| SP Football Life 2027 (with Sider) | A | 0.1.0-alpha.16 dev | 2026-12-11 | elevated | `fl27`; `hide_rdp`, `input = "shim"`, `[instances] objects` and `folders` | works | works | works | works | untested | Starts through its launcher. Needs the elevated agent on some installs (`vink init --elevated`, then `vink allow add fl27`). From alpha.20 the profile also needs `elevated = true`, which the gallery profile has after alpha.20. Two copies need its boot mutex in `[instances] objects`. Tried in menus and up to the line-ups of a quick match, not in a full match. Each copy loads its own mod build; the original install and saves did not change. Reads input through messages and raw input. |
| SP Football Life 2027 (with Sider) | A | 0.1.0-alpha.20 | 2026-12-14 | elevated | `fl27` with `elevated = true` | works | untested | untested | untested | untested | With `elevated = true` the launcher starts as administrator (`elevated: true` in the answer) and the game reaches its loading screen. Since alpha.20 the elevated agent starts apps with standard rights unless the profile asks, and this launcher asks for administrator rights. |
| Big Ambitions (Unity 2022.3) | A | 0.1.0-alpha.16 dev | 2026-12-11 | elevated | own; `input = "shim"`, `[instances] folders = ["{app_dir}", "{locallow}/Hovgaard Games/Big Ambitions"]` | works | works | works | works | untested | Without both folders, the second copy hangs while loading. The original saves did not change. Two copies took different clicks at once. Reads input through messages, raw input and the cursor. |
| Cyberpunk 2077 (GOG) | A | 0.1.0-alpha.14 | 2026-12-10 | standard | `vink launch`, no profile | works | works | untested | untested | untested | From the [instance study](docs/research/instance-spike.md). Two copies at 33 FPS each on the title screen; two copies in game would not fit in 8 GB of VRAM. Mods (CET) write inside the install folder. |
| BeamNG.drive (Steam) | A | 0.1.0-alpha.19 | 2026-12-13 | elevated | [`beamng`](profiles/beamng.toml); `[instances] args = ["-userpath", "{instance_dir}/user"]`, `[state] paths` | works | works | works | partial | untested | Each copy keeps settings, mods and cache in its own `-userpath` folder; without it the second copy exits with `0xC0000409`. Two copies in the main menu at once, about 1 GB of VRAM each. A copy's state saved with `vink state save` and restored with `vink run --state` skipped the first-run privacy screen, also in a second copy; `--clean-state` brought it back. The original user folder did not change. Its window is taller than a 720-pixel session, so clicks on the lower part of its menus land off the screen without an error; keys work. |
| The Executive (Unity, Steam) | A | 0.1.0-alpha.14 | 2026-12-10 | standard | `vink launch` and the study's Steam bridge script | works | works | untested | untested | untested | From the instance study. Without Steam in the session it exits at start. With the bridge it starts, and two copies ran at once. vink now has the bridge as `steam = true`. |
| Kingdom Come: Deliverance (Steam) | A | 0.1.0-alpha.15 dev | 2026-12-10 | not recorded | `vink launch` with the Steam bridge, `--instance` and `--instance-object` | works | works | untested | untested | untested | Two copies in the main menu after renaming its two mutexes (`[instances] objects`). Windows Firewall asks about network access in the session; it kept running without an answer. |
| Kingdom Come: Deliverance (Steam) | A | 0.1.0-alpha.19 | 2026-12-13 | elevated | `steam`, `[instances] objects` and `folders` | incompatible | untested | untested | untested | untested | With the elevated agent it hangs on its splash screen, also without the shim. The cause is the same as for Skyrim below. Its game log is written to the install folder, not next to the exe, so `{app_dir}` does not cover it. |
| Kingdom Come: Deliverance (Steam) | A | 0.1.0-alpha.19 dev (8.11) | 2026-12-13 | elevated | `steam`, `[instances] objects` and `folders` | works | incompatible | untested | untested | untested | With the agent starting apps with standard rights, one copy reaches its main menu at about 95 FPS. A second copy stays on its loading screen while its online SDK (PROS) tries to connect, also with the whole install folder separated; what the copies share is not found yet. |
| Kingdom Come: Deliverance (Steam) | A | 0.1.0-alpha.20 | 2026-12-14 | elevated | `steam`, `[instances] objects` and `folders` | works | incompatible | untested | untested | untested | The game's online service refuses the second copy: its log says `Sign in to this account is performed from another PC` (error 427), and it keeps reconnecting. The service allows one session per account, so two copies would need two accounts. |
| Skyrim Special Edition (Steam) | A | 0.1.0-alpha.15 dev | 2026-12-10 | not recorded | `vink launch` with the Steam bridge, `--hide-rdp` and `--instance` | works | works | untested | untested | untested | Refuses remote desktop without `hide_rdp`. Looks for its other copy by window class; the shim hides it. Windows Defender once flagged the unsigned `vink.exe` while the shim loaded into it. |
| Skyrim Special Edition (Steam) | A | 0.1.0-alpha.19 | 2026-12-13 | elevated | `steam`, `hide_rdp`, `[instances] folders` | incompatible | untested | untested | untested | untested | With the elevated agent it hangs with a black window. The elevated agent starts the game with administrator rights, so the Steam client on the desktop cannot open its process: Steam drops it after 2 seconds and the game waits for Steam. With the standard agent it worked (row above). |
| Skyrim Special Edition (Steam) | A | 0.1.0-alpha.19 dev (8.11) | 2026-12-13 | elevated | `steam`, `hide_rdp`, `[instances] folders` | works | works | works | untested | untested | With the agent starting apps with standard rights, two copies reach the main menu at once, at 60 FPS each. Each copy wrote its own `Plugins.txt`, and the original folders did not change. |
| Skyrim Special Edition (Steam) | A | 0.1.0-alpha.20 | 2026-12-14 | elevated | `steam`, `hide_rdp`, `[instances] folders` | works | untested | untested | works | untested | Steam tracks the game and loads its overlay into it, but does not start the overlay window, so Shift+Tab opens nothing. With the standard agent on 2026-12-10 it did, when Steam had started a client next to the game; starting the game with a limited token does not change it. vink's virtual gamepad and the keyboard move the main menu. Steam Input with a physical controller is untested. |
| Little Nightmares (Unreal Engine 4, Steam) | A | 0.1.0-alpha.16 dev | 2026-12-11 | elevated | `hide_rdp`, `steam`, `[instances] objects` | partial | incompatible | untested | untested | untested | Reached its title screen on 2026-12-10 with the standard agent; on 2026-12-11 it stayed on its loading screen with the elevated agent, most likely for the same reason as Skyrim on 2026-12-13 (not tried again). The second copy gets past its mutex, then exits with `0xC0000409`, cause not found. |
| Little Nightmares (Unreal Engine 4, Steam) | A | 0.1.0-alpha.19 dev (8.11) | 2026-12-13 | elevated | `hide_rdp`, `steam`, `[instances] objects` | works | incompatible | untested | untested | untested | With the agent starting apps with standard rights, it reaches its title screen. A second copy exits with code 1 and opens Steam's error reporter. |
| Little Nightmares (Unreal Engine 4, Steam) | A | 0.1.0-alpha.20 | 2026-12-14 | elevated | `hide_rdp`, `steam`, `[instances] objects` and `folders` | works | incompatible | untested | untested | untested | A second copy alone reaches its loading screen. With the first copy running, it stops with `FILE SIGNATURE VERIFICATION FAILED` and a fatal error (`0xC0000409`) through Steam's crash handler, also with its own `{app_dir}/Atlas/Saved`. Cause not found. |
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

## Input modes

vink has several ways to give input to an app in the Child Session. This section says what each one delivers, what the app must be, and how far each claim has been tested. "Untested" means that no test or live run has checked it, not that it fails.

- **Session input** is the default (`input = "session"`, or no `--input`). vink sends real keyboard and mouse input to the session with `SendInput`. Every app in the session shares it.
- **Own input** (`input = "shim"`, `--input shim`). `vink_shim.dll` gives the app its own keyboard, cursor and focus in shared memory. vink writes them and posts the window messages. See [Game input](README.md#game-input-held-keys-relative-mouse-and-virtual-gamepad).
- **Virtual gamepad** (`gamepad = true`, `--gamepad`, or `vink gamepad`). `vink_shim.dll` answers the app's XInput calls with a controller that vink drives. It works next to either of the two above.
- **Live view** (`vink view --control`). Your own mouse and keyboard, sent to the app through the agent. It uses the session input or the app's own input, whichever the app has.
- **Plans and scenarios** (`vink act`, `vink_act`, `vink test`, and replayed recordings). They send the same requests as single commands, so they use the app's mode too.

### What reaches the app

| Mode | Keys | Text | Mouse, absolute | Mouse, relative | Buttons | Wheel | Gamepad |
|---|---|---|---|---|---|---|---|
| Session input | Yes, by scancode, also held with a lease | Yes, as Unicode characters. Line breaks and tabs are key presses | Yes, the session's cursor | Yes (`MOUSEEVENTF_MOVE`) | Left, right, middle, X1, X2, double click | Vertical and horizontal | No |
| Own input | Yes, as window messages, key state and raw keyboard, with the app's keyboard layout | Yes, as `WM_CHAR`. Line breaks and tabs are key presses | Yes, the app's own cursor, kept inside the app's `ClipCursor` area | Yes, as raw mouse movement. The app's cursor moves by the same amount | Left, right, middle, X1, X2. A double click only if the window class asks for one | Vertical and horizontal | No |
| Virtual gamepad | No | No | No | No | No | No | Yes: buttons, both sticks, both triggers, up to 4 controllers |
| Live view | Yes, your physical keys. The Windows key, media keys, Alt+Tab, Alt+F4 and the view's own keys stay on your desktop | Characters without a key, such as from the emoji panel | Yes, while the view does not keep your mouse | Yes, while the view keeps your mouse (`--pointer`). Absolute mice, as seen through Remote Desktop, are turned into movement | Left, right, middle, X1, X2. An agent older than `alpha.16` drops X1 and X2 | Vertical and horizontal | No: your physical controller does not reach the app |
| Plans and scenarios | Yes | Yes | Yes | Yes (`mouse_move_relative`) | Yes, also in `drag` | Yes | Yes (`gamepad` step) |

### What the app must be, and other limits

| Mode | App | Input APIs covered | Window in front | Two copies at once | Session disconnected |
|---|---|---|---|---|---|
| Session input | Any. Nothing is injected | Any API that reads the session's keyboard and mouse | Yes. vink brings it to the front before keys, clicks, wheel and text. A mouse move alone does not | No. Copies take turns, and each gets only what is sent to it | No. Windows refuses the input, and vink says to run `vink up` |
| Own input | 64-bit, launched by vink with `--input shim`. 32-bit apps and their 32-bit child processes keep the session input, and the launch says so. Not for games with anti-cheat | Window messages; `GetAsyncKeyState`, `GetKeyState`, `GetKeyboardState`; `GetCursorPos` and the other cursor functions; Raw Input (by message and by `GetRawInputBuffer`); DirectInput, which reads through Raw Input. Not covered: GameInput, Windows.Gaming.Input, low-level hooks | No. The app believes it is in front all the time. A minimized window is restored without the focus | Yes, different keys, mouse and clicks at the same time | Untested. This mode does not use `SendInput` |
| Virtual gamepad | 64-bit. 32-bit processes are refused. Not for games with anti-cheat | XInput: `xinput1_4`, `xinput1_3`, `xinput9_1_0`, also loaded later. Not covered: DirectInput controllers, Windows.Gaming.Input, GameInput | No | Yes: each process has its own controller state | Untested |
| Live view | As the app's mode | As the app's mode | The view must be in front on your desktop. With session input, it also brings the app's window to the front for keys, clicks, wheel and text | You drive one app at a time: the one you click | No. A red notice over the picture says so |
| Plans and scenarios | As the app's mode | As the app's mode | As the app's mode | With own input, requests for different apps run at the same time | As the app's mode |

Other limits:

- With own input, the app ignores the session's keyboard and mouse, also yours in the session window. Drive it with vink or the view.
- `vink doctor` and `vink health` (`own_input`) say how an app with own input has read vink's input. They warn when it has read none, or loads GameInput and reads only window messages.
- Right after logon, Windows refuses session input for a moment. vink tries again for up to 3 s (`VINK_INPUT_WAIT_MS`). A lock screen or an administrator prompt in the session also blocks it.
- The live view uses the session's keyboard layout, not your desktop's.

### How it is tested

Unit tests run in CI with `cargo test --workspace`. The end-to-end tests in [tests/e2e.rs](tests/e2e.rs) need a real Child Session and run only with `VINK_E2E=1`. They drive copies of `dx11-spin`, which shows in its title what input it got. Live runs were done by hand on the maintainer's machine.

| Mode | Unit tests (CI) | End-to-end (`VINK_E2E=1`) | Live, by hand | Untested |
|---|---|---|---|---|
| Session input | Key names and scancodes, X1/X2 flags, how relative movement is split, held keys and leases. They never send real input | Keys, text, clicks, right, middle, X1 and X2, both wheels, two copies taking turns, input refused while disconnected and working again after `vink up` | X1/X2 clicks, double clicks, drags and plans in a test window and in Explorer | Relative movement: no test checks it. 32-bit apps. GameInput. Mixed DPI |
| Own input | Two hidden test apps driven at once with the real hooks: keys, text, held keys, relative and absolute mouse, clicks, double clicks, wheel, messages, key state, cursor, Raw Input by message and by thread, DirectInput, X1/X2, kept focus, the GameInput warning | Two copies at once (keys, relative mouse, clicks), every button and both wheels, the session's mouse kept away | Two dx11-spin, two FL27 (menus only), two Big Ambitions (Unity, new Input System) | DirectInput in a real app. SDL3 and Unreal. GameInput. A real game during play |
| Virtual gamepad | Button and stick parsing, shared memory, the XInput hook after a late load, releasing an app's gamepad when a person takes control | None | dx11-spin; FL27 from the title screen to kick-off with the gamepad alone; gamepad in one FL27 while the other got arrow keys; without the focus | Two gamepads in two copies at the same time. 32-bit apps (refused). A disconnected session |
| Live view | Pointer conversion, absolute mice, which keys stay on the desktop, held keys and buttons with leases, X1/X2 held together, taking and giving back control | None | A person with `--pointer capture` on dx11-spin: clicks, captured mouse movement, arrow keys, control taken and given back; the disconnected notice. Physical X1/X2 buttons and both wheels on dx11-spin. The agent restarting while the view was open. Windows scale changed from 100 % to 125 % with the view open. `--pointer auto` in Cyberpunk 2077: a click captures the mouse for the camera, the release key gives it back, and moving over the view then leaves the camera alone | `--pointer free` with a real mouse. Absolute pointer through Remote Desktop. Two monitors with different scales. Whether the release key leaks a key to the app. |
| Plans and scenarios | Scenarios on a simulated agent: drags, wheel, gamepad, two copies, dialogs | None for scenarios | X1/X2 in a plan. Scenarios with `dx11-spin --form` | Scenarios with a real game, with two copies at once and with the gamepad, live |

`direct_input_reads_the_apps_own_keyboard_and_mouse` and `two_apps_get_different_input_at_the_same_time` used to fail sometimes when all tests ran together. The shim did not lose any input: the test app read it before DirectInput was ready, or while its own loop was paused. The tests now wait for the app, and passed 120 times out of 120 under load.

## Known not to work

- Games with kernel anti-cheat usually refuse to run in a remote session, with or without the shim. Do not use the shim with online games.
- Two copies with the same account in a game whose online service allows one session per account. Kingdom Come: Deliverance refuses the second (error 427). Each copy needs its own account.
- Separate copies of 32-bit apps. The shim is 64-bit only, so 32-bit processes share the original folders and named objects.
- An app's own services or drivers, and checks tied to the machine or the install path. Copies share them.
- Copies share the registry. Unity games keep their settings there, so a setting changed in one copy reaches the others. The limits at the end of [Two copies of the same app](README.md#two-copies-of-the-same-app) say more.
- See [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md#known-limitations) for other limitations.
