# Profile gallery

A profile is a TOML file that tells vink how to start an app, which window to wait for, how to stop it, and where its logs are. vink looks for profiles in `.\profiles` under the current folder, then in `%APPDATA%\vink\profiles`, then in the `profiles` folder next to `vink.exe`. The installer copies the profiles below to your folder without overwriting your changes.

| Profile | App | Notes |
| --- | --- | --- |
| [`notepad`](notepad.toml) | Windows Notepad | Smoke test. Works on any Windows 11 Pro install with no changes. Notepad reopens the tabs of your last session, so press `Ctrl+N` before typing. |
| [`fl27`](fl27.toml) | SP Football Life 2027 with Sider | Edit the paths to match your install. Needs `hide_rdp = true`. Shows a `[logs]` section and commented `[[deploy]]` steps. |
| [`beamng`](beamng.toml) | BeamNG.drive (Steam) | Copies with their own settings, mods and cache through the game's `-userpath` option, with no DLL injected. Put a different mod in each copy's `user\mods` folder to compare them. Save a copy's setup with `vink state save` and start from it with `vink run --state`. Its window is taller than a 720-pixel session, so use keys in the lower part of its menus. |
| [`vlc`](vlc.toml) | VLC media player (64-bit) | A desktop app without a game engine. Each copy keeps its own settings, because vink redirects `%APPDATA%\vlc`; that loads `vink_shim.dll` into VLC. |

Results for other apps, including ones without a profile here, are in [COMPATIBILITY.md](../COMPATIBILITY.md).

## Write a profile

Let vink write one for you:

```powershell
vink profile new mygame --exe "C:\Games\MyGame\launcher.exe"           # target_process = launcher.exe
vink profile new mygame --exe "C:\Games\MyGame\launcher.exe" --detect  # launch once and find the real game window
```

`--detect` needs a running session (`vink up`). It is useful when a launcher starts a different process that owns the game window.

## Format

Only `[app].name` and `[app].launch_exe` are required. Everything else has the default shown.

```toml
[app]
name = "mygame"                 # must match the file name (mygame.toml)
description = "My game"         # optional, shown by `vink profile list`
launch_exe = "C:\\Games\\MyGame\\launcher.exe"
args = []
working_dir = "C:\\Games\\MyGame"   # optional; defaults to the folder of launch_exe
target_process = "MyGame.exe"   # process that owns the window to wait for
# ends_with_target = true       # when target_process ends, end what it left running too (a helper, a crash reporter)
# linger_ms = 5000              # with ends_with_target: how long the rest may go on after it
wait_timeout_ms = 30000         # how long `vink run` waits for that window
hide_rdp = false                # inject vink_shim.dll for apps that refuse remote sessions
steam = false                   # Steam game: use the Steam client open on your desktop
run_as_invoker = false          # skip an unneeded UAC prompt (sets __COMPAT_LAYER=RunAsInvoker)
elevated = false                # the app really needs administrator rights: use the elevated agent (see below)
stop_processes = ["MyGame.exe", "launcher.exe"]   # what `vink stop` ends
# stop_timeout_ms = 10000       # how long a stopped copy may take to end before vink gives up without changing its files

[session]
width = 1280
height = 720
background = true               # keep the host window behind your other windows
audio = false
clipboard = false
startup_apps = false            # start your own startup programs (Task Manager > Startup apps) in the session too
# wait_unlock_ms = 600000       # if Windows locked your account, how long to wait for it (default 0: fail at once)
# reconnect_attempts = 5        # how often `vink host` connects again by itself after losing the session
# port = 47292                  # use a separate agent instance for this profile

[capture]
client_area = true              # screenshots without the window frame
# max_width = 1280              # scale screenshots down to this width (default 1024)

[logs]
files = []                      # files `vink logs` and `observe` read

# `vink instances discover <profile>` runs the app once and proposes objects and folders.
# objects and folders apply to 64-bit processes only, and copies share the registry.
[instances]
objects = []                    # mutexes and other named objects the app uses to allow only one copy (`vink run --instance b`)
folders = []                    # folders each instance has its own version of, e.g. ["{app_dir}", "{documents}/My Game"]. Also {appdata}, {localappdata}, {locallow}, {saved_games}, {user}
args = []                       # extra arguments added after [app].args for --instance (preferred when the app has its own flag); accepts {instance}, {instance_dir} (created before launch) and the folder variables above
env = {}                        # extra environment variables for --instance (same variables; wins over the base environment)
# max = 2                       # refuse to start another copy when this many copies of the profile are already running (unset: no limit)
# vram = "warn"                 # when free VRAM looks too small for another copy: "warn" (default), "refuse", or "off" (override with --vram)
# vram_mb = 5000                # dedicated VRAM (MB) one copy needs (unset: largest running copy of this profile)
# vram_margin_mb = 512          # extra free VRAM headroom (MB) kept alongside vram_mb (default 512)
# handover_ms = 5000            # warn if another copy exits with code 0 within this window without showing a window (default 5000; 0 disables; override with --handover-ms)

# What part of an instance is its state, for `vink state` and `vink run --state` / `--clean-state`.
# [state]
# paths = ["{documents}/My Game/Saves"]   # inside [instances] folders or {instance_dir} (unset: all the instance's own files)
# keep_failures = 5             # states kept as failed-<run> after a crash, per app (0 keeps none)

# Complete copies of what the [[deploy]] steps below produce, for `vink generation` and `vink run --generation`.
# [generations]
# base = ["{app_dir}/data.pak"] # originals the build needs as they are now, besides the app's .exe
# source = "C:/src/my_app"      # git folder the build comes from: its commit is noted down
# max_mb = 20000                # space this app's generations may take, in MiB: one that does not fit is not created (unset: no limit but VINK_GENERATIONS_MB)

# When two copies of the app count as the same, for `vink shadow` (experimental). Flags replace these; --mask adds to `ignore`.
# [shadow]
# ignore = ["0,0,300,40"]       # regions of the client area that may differ: "x,y,width,height"
# threshold = 8                 # largest difference per color channel, 0-255 (default 8)
# max_ratio = 0.01              # largest share of changed pixels, 0-1 (default 0.01)
# timeout_ms = 15000            # longest wait until both are ready for a step, and the same after it (default 15000)
# settle_ms = 500               # how long both must stay the same before the next step (default 500)
# any_title = false             # the window titles may differ

# What the app has to keep, for `vink bench`: see "Performance limits" in the README. Leave out what does not matter.
# [limits]
# max_start_ms = 5000           # from the launch until its window shows a picture
# min_fps = 55                  # average
# min_fps_1pct_low = 40         # average of the slowest 1% of the frames
# max_frametime_p99_ms = 25
# max_vram_mb = 2000            # highest dedicated VRAM
# max_crashes = 0               # measurements in which it may crash, hang or end with an error code (default 0)
# times = 5                     # measurements, one after the other (default 5)
# seconds = 10                  # of each measurement (default 10)
# warmup = 2                    # seconds before it (default 2)
# timing_source = "etw_dxgi"    # only frame times from this source count, or from "wgc_frame_timing" (unset: any, but the same in all)

# Optional steps for `vink run --deploy`, in order. Each copies a file or runs a command on your desktop session.
# [[deploy]]
# run = '& "C:\path\to\build.ps1"'   # add an argument with "{app_dir}" if it installs files, so `--instance` works
# shell = "auto"                # auto, pwsh, powershell or cmd
# timeout_ms = 600000
#
# [[deploy]]
# from = "C:\\path\\to\\build\\mod.dll"
# to = "{app_dir}\\mods\\mod.dll"   # {app_dir}: the folder of launch_exe, or the instance's own version of it
#
# {instance} in a step is the name given to --instance, to pick a build: from = "C:\\mods\\build-{instance}"
```

An app whose manifest asks for administrator rights fails to start on the standard agent. Try `run_as_invoker = true` first: many launchers ask without needing it. If the app really needs the rights, set `elevated = true`, install the elevated agent with `vink autostart install --elevated`, and allow the profile with `vink allow add <name>`. Without `elevated = true`, the elevated agent starts the app with your standard rights. `vink run` and `vink doctor` then tell you when something is missing, or when the app changed and must be allowed again.

`hide_rdp = true` hooks Windows APIs inside the app. Leave it off unless the app refuses to start in a Child Session, and never use it with online games that have anti-cheat. See [SECURITY.md](../SECURITY.md).

## Add a profile to the gallery

1. Test the profile: `vink run --profile mygame`, then a screenshot, some input and `vink stop --profile mygame`.
2. Use paths from a default install, and add a comment at the top if users have to change them.
3. Don't include anything personal: user names in paths, license keys, tokens or save files.
4. Open a pull request that adds `profiles/<name>.toml`, a row in the table above, and a row in [COMPATIBILITY.md](../COMPATIBILITY.md) with your `vink doctor --report` details.

`cargo test` checks that every bundled profile parses and that its file name matches `[app].name`.
