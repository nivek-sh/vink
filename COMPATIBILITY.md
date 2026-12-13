# Compatibility

Which Windows setups and apps vink has been tried with. Results depend on the app, the GPU driver and the Windows build, so treat a row as "worked for someone", not a guarantee.

To add your result, run `vink doctor --report`, then open a [compatibility report](https://github.com/nivek-sh/vink/issues/new?template=compatibility.yml) and paste the output. The report includes your Windows build, GPU and check results, but no user names or paths.

## Windows

| Windows | Build | GPU | vink | Result |
|---|---|---|---|---|
| Windows 11 Pro x64 | 26300 | NVIDIA GeForce RTX 4060 Ti | 0.1.0-alpha.3, 0.1.0-alpha.4 | Works (maintainer's machine) |

Requirements, from `vink doctor`:

- Windows 11 Pro, Enterprise or Education. Home cannot host Child Sessions.
- Child Sessions enabled and the RDP hardware GPU policy set (`vink setup`).
- A WDDM GPU driver. Without one, apps render in software.

## Apps

| App | Profile | Shim (`hide_rdp`) | Result | Notes |
|---|---|---|---|---|
| Notepad (Windows 11) | `notepad` | off | Works | Used by the end-to-end test and the example scenario. Reopens the tabs of its last session, so press `Ctrl+N` before typing. |
| SP Football Life 2027 (with Sider) | `fl27` | on | Works | Starts through its launcher; needs the elevated agent on some installs (`vink init --elevated`, then `vink allow add fl27`). |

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
| Live view | Pointer conversion, absolute mice, which keys stay on the desktop, held keys and buttons with leases, X1/X2 held together, taking and giving back control | None | A person with `--pointer capture` on dx11-spin: clicks, captured mouse movement, arrow keys, control taken and given back; the disconnected notice | Physical X1/X2 buttons. `--pointer auto` and `--pointer free` with a real mouse. Absolute pointer through Remote Desktop. Mixed DPI. Whether the release key leaks a key to the app |
| Plans and scenarios | Scenarios on a simulated agent: drags, wheel, gamepad, two copies, dialogs | None for scenarios | X1/X2 in a plan. Scenarios with `dx11-spin --form` | Scenarios with a real game, with two copies at once and with the gamepad, live |

Known flaky tests: `direct_input_reads_the_apps_own_keyboard_and_mouse` sometimes misses one mouse movement, and `two_apps_get_different_input_at_the_same_time` sometimes gets the wrong key messages. Both fail only when all tests run together. The cause is not known yet, so a real game might also miss input.

## Known not to work

- Games with kernel anti-cheat usually refuse to run in a remote session, with or without the shim. Do not use the shim with online games.
- See [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md#known-limitations) for other limitations.
