# Architecture

vink has four parts. Three of them are the same `vink.exe` started with different subcommands.

```mermaid
flowchart LR
    subgraph Desktop["Your desktop session"]
        CLI["vink CLI<br/>(run, screenshot, key, ...)"]
        MCP["vink mcp<br/>(MCP server over stdio)"]
        Host["vink host<br/>(tray icon + hidden RDP control)"]
        Deploy["[[deploy]] steps<br/>(copies, host commands)"]
    end
    subgraph Child["Windows Child Session (same user, own desktop)"]
        Agent["vink agent"]
        App["App under test"]
        Shim["vink_shim.dll<br/>(optional, injected)"]
    end
    Client["MCP client<br/>(Claude Code, Codex, ...)"] -- stdio --> MCP
    CLI -- "named pipe<br/>\\.\pipe\vink\&lt;SID&gt;\&lt;port&gt;" --> Agent
    MCP -- named pipe --> Agent
    Host -- "MsTscAx ConnectToChildSession" --> Child
    Agent -- "launch, SendInput,<br/>DXGI / PrintWindow capture" --> App
    Shim -. "hides SM_REMOTESESSION" .- App
    CLI --> Deploy
```

## Components

| Component | Runs in | Source | Job |
|---|---|---|---|
| `vink view` | Desktop session | `src/view/` (`layout.rs`: targets, grid and pacing; `window.rs`: the window; `window/input.rs` and `control.rs`: its mouse and keyboard; `record.rs`, `record/steps.rs` and `window/record.rs`: recording what the person does) | Shows one or more app windows of the Child Session live. Each target has a thread that asks the agent for a `transient` screenshot with `since_frame`, so an unchanged window sends no image and the frames do not push out the ones that AI actions refer to. Each view is its own process. With `--control`, a second thread per target sends the mouse and keyboard with `live_input`; what happens while it waits for an answer goes in the next request. |
| `vink host` | Desktop session | `src/host/` (`apps.rs`: cached session app list for the tray; `rdp.rs`: the RDP client; `window.rs`: preview window and tray) | Hosts the Remote Desktop ActiveX control (`MsTscAx`) in a hidden window and connects it to the Child Session with `ConnectToChildSession`. Shows the tray icon and the optional preview window. Starts the agent as the session's start program. |
| `vink agent` | Child Session | `src/agent.rs`, `src/transport.rs` | Serves requests on a named pipe: launch apps, inject keyboard and mouse input, capture screenshots, list windows, run commands. Input only works inside the Child Session, so your own desktop never receives it. |
| CLI and `vink mcp` | Desktop session | `src/cli/`, `src/mcp/` (tool registry in `tools.rs`), `src/ops.rs` | Turn commands and MCP tool calls into agent requests; logic both share (profile resolution, `up`, `run`, window targeting) lives in `ops.rs`. Profiles (`src/profile.rs`) supply defaults; `[[deploy]]` steps run here, before the app starts. |
| Steam bridge | Agent (Child Session) | `src/steam.rs` | Off by default (`steam = true`). Object-manager symbolic links in the Child Session that lead to five named objects of the Steam client on the desktop, plus `SteamAppId` in the game's environment so Steam does not start the game again on the desktop. |
| `vink_shim.dll` | Inside the app | `crates/vink-shim`, `src/shim.rs` | Optional x64 DLL injected while the target is suspended (or on demand for gamepad). Hooks `GetSystemMetrics`/`WTSQuerySessionInformation` (for `hide_rdp`), `XInputGetState`/`Ex`/`Capabilities`/`SetState` + `LoadLibraryExW` (for virtual gamepad via `Local\vink-xinput-<pid>`), `NtCreate*`/`NtOpen*` for mutexes, events, semaphores and sections plus `FindWindow*` (for `--instance`, `instance.rs`), the `Nt*` file functions (for an instance's own folders, `files.rs`), the keyboard, cursor, focus and raw input functions of `user32.dll` (for `--input shim`, `input_hooks.rs`), and `CreateProcessInternalW` (to propagate to children). Off by default. |
| `vinkw.exe` | Anywhere | `src/bin/vinkw.rs` | Windowless launcher for scheduled tasks; starts the `vink.exe` next to it without a console. |

## Startup

1. `vink up` starts `vink host` if none is running that can connect the session, and waits for the agent. The host starts through a short-lived `vink host --detach`, so it has no parent that runs: an MCP client that ends its process tree after each turn does not take it down. It also leaves the client's job, if that job lets it.
2. The host connects the RDP control to the Child Session with your saved credentials (or Windows prompts). It listens to the control's events (`src/host/rdp.rs`) and writes where the connection is to `state.json`, and what happened to `host.log`, in `%LOCALAPPDATA%\vink\host` (`src/host/state.rs`; `VINK_HOST_DIR` and `VINK_HOST_LOG_KB` change the folder and the log's size). `vink up` reads that state, so a refused logon fails at once with its reason. After losing the connection the host connects again by itself, with longer pauses each time. It does not after a refused logon or a locked account, because each try counts towards the lock.
3. Windows logs on the Child Session. Autostart starts `vink agent --only-child-session` there through the windowless `vinkw.exe`: a Scheduled Task of your own account without administrator rights, `vink-child-agent-<your SID>`, for the standard agent, or the `vink-child-agent` one for the elevated agent. The same launchers exit immediately in your desktop session. The host also keeps your startup programs out of the session (`src/host/startup.rs`): before its Explorer runs, it creates the two volatile keys under `Explorer\SessionInfo\<session id>` with which Explorer notes that it already started them. `--startup-apps` or `startup_apps = true` turns that off, and so does a standard agent that an older version registered under the `Run` key, because Explorer has to start it. Windows does not document those keys; if a Windows version ignores them, the programs start as they would at any logon.
4. The agent creates its pipe. Each client process keeps one connection to it and sends all its requests there.

## Protocol

Protocol 3 (`src/wire.rs`) runs over one persistent connection. [PROTOCOL.md](PROTOCOL.md) says how to change it without breaking older clients and agents.

1. The client sends `VNK3\n` and a hello, `{"hello": {"protocol": 3, "vink_version": "...", "features": [...]}}`.
2. The agent answers with its own hello, listing the features both ends support: today `receipts`, `lanes`, `attachments`, `events`, `game_input`, `oracles`, `run_target`, `launch_env`, `gpu_memory`, `app_input`, `live_input`, `mouse_x_buttons`, `control_turns`, `instance_programs` and `run_history`. A compatible addition is a new feature, so a client can tell what an older agent lacks and say so. Only an incompatible change bumps `protocol`; the agent then answers with `{"error": {"message": "Protocol mismatch: ..."}}`, which tells you to restart the session. A client of an older vink, which sends JSON lines, gets that error as a JSON line.
3. Every message after that is a frame: `[u32 json_len][u32 bin_len][json][bin]`, little endian. A request is `{"seq": 7, "op": "...", ...}` (requests are defined in `src/protocol.rs`); its answer carries the same `seq` and is `{"status": "ok", "data": ...}` or `{"status": "error", "message": "...", "code": "..."}`. Several requests may be in flight, and answers come back as each finishes, not in the order sent.
4. The binary part carries payloads both ways. A screenshot's image comes back there, and an image to copy (`clipboard_set`) goes there, so the agent never reads or writes files for clients and the two need no shared disk.

5. `{"seq": 9, "op": "subscribe", ...}` starts an event stream (`src/events.rs`). Its answer is `{"sub": 9, "seq": <newest event>}`; then each event arrives as `{"sub": 9, "event": {...}}` until `{"op": "unsubscribe", "sub": 9}` or the connection closes. Window events come from `SetWinEventHook` on a thread of the agent, process and crash events (`process_exited`, `process_crashed`, `run_ended`) from the Job and mini-debugger of each run, and log and screen events from a worker per subscription that polls the file or a thumbnail every 200 ms. The MCP server uses these streams for `subscriptions/listen` (`src/mcp/resources.rs`), turning events into `notifications/resources/updated`.

6. The `oracles` feature adds runtime diagnostics inside the agent:
   - **Crash forensics (`src/crash.rs`)**: an in-agent Win32 mini-debugger (`DEBUG_PROCESS` / `DebugActiveProcess`, opt-in via `crash_monitor: true`, because a debugger changes how some apps behave) catches unhandled second-chance exceptions without requiring admin or HKLM WER `LocalDumps`, writes a minidump via `MiniDumpWriteDump` next to the history of runs, resolves `<module>+0x<offset>`, saves the last WGC frame before the crash, and detects hung windows via `IsHungAppWindow`.
   - **Debug output (`src/dbwin.rs`)**: captures `OutputDebugString` per run both from `OUTPUT_DEBUG_STRING_EVENT` (when the mini-debugger is attached) and from the session-local `DBWIN_BUFFER` shared-memory listener (without `crash_monitor`, or for inferred processes).
   - **Performance & health (`src/perf.rs`, `src/health.rs`)**: `run_perf` and `run_health` (which returns the last or current frame in the binary attachment) report FPS, frametime percentiles, stalls, PDH GPU/VRAM metrics (`GPU Engine`, `GPU Process Memory`), and present-vs-capture correlation. Frame timing uses a real-time `Microsoft-Windows-DXGI` ETW session when permitted (Administrator or *Performance Log Users*) and falls back cleanly to WGC `SystemRelativeTime` plus `DwmGetCompositionTimingInfo` otherwise. The session has a fixed name (`vink-dxgi-etw`) so a restarted agent reclaims the one a killed agent left behind (ETW sessions outlive their process), and startup stops the per-PID `vink-dxgi-etw-<pid>` sessions older versions leaked. When the session runs but has no Present events for a run, `etw_note` says so, with the counts of events and presents the session saw.

The CLI and MCP server keep the connection for the life of the process and open a new one when the agent restarts.

### Live input

`live_input` (`src/live_input.rs`) carries what a person does at a view: cursor positions in pixels of the window, relative movement, and keys and buttons going down and up, without pauses. What is down belongs to the connection and has a 3 s lease that each request renews, so it goes up when the view closes or hangs. The answer says whether the app hides and confines the cursor; the view uses it to capture the mouse. For an app with its own input, the shim notes `SetCursor` and `ShowCursor`. These requests get no receipt, because there are many a second, and they are not recorded by `vink record`.

### Recording a person

`vink view --record` writes what a person does at the view in the format of `vink record` (`src/recorder.rs`), so `vink replay` plays it. It happens inside the view's process: the agent, the protocol and the MCP server know nothing of it, and it works with any agent that has `live_input`.

- **Consent.** The option only prepares it. `Recorder::start` has one caller, the view's own menu. The bar, the title and the menu are drawn from the recorder's state, so the view cannot record without showing it. No command or MCP tool starts one. Any program of the same user can still post messages to the view's window, as to any window; vink does not defend against that.
- **Source.** There are no hooks. Each event that the window puts in the queue of the recorded app carries a `Mark`, with its time and what the typing option was then. The sender thread hands the marked events to the recorder only after the agent accepted them. Events without a mark never join one with a mark.
- **From events to steps** (`view/record/steps.rs`, without a window or a clock). Events become clicks, double clicks, drags, wheel turns, relative movement in parts of up to 500 ms, key presses, held keys and text. What has no request that does the same becomes a step with `blocked: "gesture"`.
- **Left-out text.** A key that writes something is left out unless the person chose otherwise. The window asks `TranslateMessage` which characters a key makes, so this follows the desktop's layout and dead keys; when a letter key gives no answer, it counts as text. The window drops the characters itself. The codes of the keys stay in memory, to pair each press with its release. The step that is written has no character, key, count or duration.
- **Blocked steps** carry `unlinked` too. An older `vink replay`, which does not know `blocked`, stops at them for that reason, so the format is still 2.
- **The file** is created when the recording starts and each step is written whole, in one write. The last line is a `note` with the reason it ended. Pauses are notes as well, and their time is taken out of the clock.

### From a recording to a scenario

`vink record to-scenario` (`src/scenario/compile.rs`) and `vink test` (`src/scenario/steps.rs`) are clients of the replay: one `Replayer` sends all the input of a scenario, so the window, what covers it, held keys and their release work as in `vink replay`. `src/replay/spot.rs` has the only code that looks for a control, a text or a picture, for checks and for clicks.

- **Where the anchors come from.** A recording has points, not what was under them. Looking while it is made would be too late for a view, which tells the recorder about a click after the agent accepted it, and would delay the input of `vink record` by a UI Automation and OCR pass for each request. It would also read the screen of somebody who only asked to record input. So `learn.rs` does the steps again and looks right before each pointer request is sent (`replay::run_watched`), when the window is as the person saw it. The format of recordings does not change, old ones of format 2 work too, and it shows that the recording still plays.
- **One match or none.** An anchor has to be the only one of its kind in the window, both when it is learned and when it is used. With two, vink does not choose.
- **Hidden text.** `Privacy` in `learn.rs` decides what may be written from the last click before a hidden text on: no OCR text, no picture, and no window title that was not there before. The names of controls are compared with the hidden texts, which the user gives in environment variables to learn, and so is what OCR reads in the windows before that: the app may still show the text from when it was recorded. Nothing found is told from nothing looked at: the comment is the same.
- **The file.** `cast.rs` names apps and windows as briefly as the recording allows, and fails when two copies cannot be told apart. `compile.rs` writes the steps in order, without dates or ids, so the same recording gives the same bytes. It reads its own result back with the strict parser before it writes anything.

### Performance limits

`vink bench` and `vink test` measure with the same function, `bench::measure`, and `src/limits.rs` judges. They are clients: the agent and the protocol have nothing new.

- **One after the other.** A `Series` says which measurement comes next. Each one starts the app, waits for the warmup, measures and closes the run it started, because two copies would share the GPU.
- **The start** is from `started_ms` of the run, which the agent writes down, until `wait_visual` sees a picture. Both use the clock of the same computer. An app that is already open cannot be measured like that.
- **The verdict** needs more than half of the measurements that were asked for, not of those that worked. So what is missing can never turn it around. `Limits::read` and `Limits::trust` are the only places that decide that a number does not count, and both give a reason.
- **Crashing looks like not drawing.** Windows takes seconds to end an app that crashed, and five to say that one hangs. If the app is not drawing at the end, `measure` waits until it draws again, fails, or 7 seconds pass. Then it closes it and asks again how the run ended, because the agent sees then that Windows was reporting a failure.

### Turns between a person and the agent

The agent process decides who controls each app (`src/turns.rs`, feature `control_turns`). An app is a run with all its processes, or a process that no run owns. It is the agent's, which means everyone's, until a `live_input` with `control_lease_ms` presses, types, turns the wheel or moves a captured mouse. From then on the app belongs to that connection.

- **One counter orders everything.** A request takes its value when its frame is read, before it gets a thread or waits for a lane, and every change of control raises it. A request may act on an app only while no other connection controls it and control has not changed since the request arrived. So an old order stays cancelled after control is given back.
- **The check happens at every event.** The request runs with its order on its thread. It names the app before it brings a window to the front, and each press, movement, character and gamepad state is sent under the table's lock (`turns::send`), so a change of control comes before the event or after it. Pauses and the waits of a batch end at once (`turns::pause`). What goes up is never refused. UI Automation actions are checked right before they run, not under the lock, because an app may answer them only after a dialog closes.
- **A change takes effect before its own event waits for the lane.** The order that runs there stops, releases what it pressed and leaves the lane, and held keys, buttons and gamepads of that app go up. The batch ends at that step whatever `stop_on_error` says. A batch that acts on several apps stops as a whole when a person takes one of them.
- **Passing over an app does not wait.** A view sends one request at a time, so a cursor position that waited for the lane would hold back the click that stops the agent. While an action runs there, the positions of a person who does not control the app are dropped.
- **Errors.** `person_in_control`: a person has the app now. `control_changed`: a person took it after the request arrived, and it is free again. Both messages name the app; the first says how to get control back.
- **Getting it back.** `{"op": "control", "action": "release"}` without a target gives back what the connection controls, and with one that app, whoever has it. Closing the connection gives it back at once. A view that stays silent loses it after its lease (10 s by default, 1 s to 10 min); any `live_input` of the connection renews it, and the view sends one every 250 ms while it has control, also when it is not in front. The next person to press something takes over from the previous one.
- **Asking.** `{"op": "control"}` says who controls an app, or lists those that people control, and `wait_ms` waits until no person does. `runs`, `run_health` and `windows` carry `controller`.

Only input is refused: `key`, `key_down`, `key_up`, `type_text`, the mouse requests, `gamepad`, `focus`, `ui_act`, `live_input`, and the batches with them. Input without a target counts as input to the window in front or under the point. A view that sends no `control_lease_ms`, such as an older one, shares the app as before and is refused while another person controls it. Apps that use the session's input still share its one lane, cursor and focus, so a person who controls one of them waits for the agent's action in another to finish.

### Lanes, deadlines and receipts

The agent runs each request on its own thread, in a lane (`src/dispatch.rs`):

| Lane | Requests | Runs |
|---|---|---|
| input | `key`, `key_down`, `key_up`, `type_text`, `mouse_move`, `mouse_move_relative`, `click`, `drag`, `scroll`, `gamepad`, `focus`, `ui_act`, `clipboard_set`, `live_input` with events, `batch` (its steps run in order inside the lane, waits included) | One at a time, so two clients never interleave their input. An app with its own input (`input = "shim"`) has an input lane of its own |
| exec | `exec` | Up to four at a time |
| free | everything else: captures, queries, `wait_window`, `wait_visual`, `launch`, `kill`, `stop` | Right away |

A screenshot or a `wait_window` therefore never waits for input, and `kill` never waits for a long command.

Two optional request fields change how it runs:

- `"deadline_ms": N` bounds how long it may wait for its lane. A request that cannot start in time returns `code: "expired"`, and nothing was done. The CLI and MCP server send 15 s for input and exec requests.
- `"id": "..."` asks for a receipt. The response then carries `"receipt": {"id", "op", "lane", "state", "queued_ms", "run_ms"}`, with `state` one of `queued`, `started`, `done`, `expired` or `indeterminate` (the agent failed while running it, so it may have partly happened). Sending the same id again returns the first result with `"replayed": true` instead of acting twice, and waits for it while it still runs. `{"op": "receipt", "request_id": "..."}` reads a receipt without waiting. Reusing an id for a different request returns `code: "id_reused"`.

The CLI and MCP server give every action an id, except `live_input`. When a response is lost, they read the receipt instead of sending the request again. The agent keeps the last 512 receipts in memory, so they do not survive an agent restart. `status` reports how busy the input and exec lanes are.

## History of runs

`src/runs.rs` keeps the last 64 runs with their handles, and they go with the agent. `src/history.rs` keeps one JSON file per run. The agent writes it, never a client, so a result does not depend on who is connected: when the run starts, when its processes change, when it crashes and when it ends. A thread writes them in order, each one aside and then renamed, so a killed agent leaves the previous version or the new one.

- **Ids** are `r<time>-<n>`: when the agent launched its first run, in base 36, and a counter. An agent that finds that start in its history takes the next one. Clients treat them as plain text.
- **Where.** The standard agent uses `%LOCALAPPDATA%\vink\history`, and `%LOCALAPPDATA%\vink\dumps` for dumps, images and output. The elevated one uses `%ProgramFiles%\vink\history\<SID>\runs` and `dumps`, created with a DACL of its own: administrators and SYSTEM change it, the user reads it, others get nothing. It never works in folders the user controls, where a link could make it write as an administrator. Clients read both folders themselves, with or without an agent, and ask the agent (`runs_forget`) to delete from its own.
- **Records are not trusted** when they are read back. Their size, format and id are checked, what cannot be read is listed and skipped, and files are deleted by the run id their name starts with, never by a path in a record.
- **When an agent starts**, it looks at the records without a result. If the agent of one still runs, it leaves it alone. If processes of the run are still there (same id and same start time), and the run was of the same port and session, it goes on with it under the same id. It has no job for it, so it follows only the processes that were known. Otherwise the result is `unknown`, unless its crash was already written down. A client that finds no agent tells the same, without writing it.
- **A failed app that gets stopped.** Windows ends a process some seconds after it fails, when `WerFault.exe` has reported it. So before ending a run, the agent looks for a `WerFault.exe` of Windows whose parent is a process of the run, and records a crash. Before that process exists there is no proof, and the run counts as stopped.
- **What a client adds.** The launch's `context` carries what only the client knows (profile, generation, initial state). The agent checks its form and writes it down; it decides nothing with it, except which files to keep.

## Cases

`src/case/` turns a recorded run into a file for somebody else (E6.3b). All of it runs in the client, with the user's rights.

- **The file** is a ZIP with `case.json` and the files it lists, each with its size and SHA-256. The id is the SHA-256 of `case.json`, which says nothing of when it was exported, so the same content always gives the same id. That is what makes the two-step export work: `--reviewed <id>` builds it again and writes it only if the id has not changed.
- **Folders** are written as `<vink:user>`, `<vink:app_dir>` or `<vink:instance_dir>` (`places.rs`) and become those of the other computer on import. Launches in the recording lose their arguments and variables: the profile has them.
- **Reading one is reading untrusted data** (`package.rs`). Names, number of files, unpacked size (`--max-mb`) and every hash are checked before anything is kept. Only the steps that a recording can have are accepted. The build and the state go through `generation::adopt` and `state::adopt`, which accept only paths inside the folders the profile separates.
- **Permission** is in `local.json`, next to the case and not part of it: the file cannot bring its own. Importing the same case again keeps it only for the same app.
- **Running one** (`run.rs`) is `vink run` with the case's profile in the instance `case-<8 digits>`, and then `vink replay`, with its launches led to that run. The verdict compares how it ended with what the case says.

## Reports

`src/report/` makes one HTML page from a case and from results that other commands saved (E6.6). It runs in the client and asks the agent nothing.

- **One value, two files.** `build.rs` makes a `Report`. `--json` writes it, and `html.rs` makes the page from it and from nothing else, so both say the same. There is no date of when it was made: the same input gives the same bytes.
- **Everything in it is untrusted.** Only `html.rs` writes markup. Its `raw` takes text that is fixed in the source (`&'static str`), and all the rest goes through `text`, which shows control and direction characters as codes and escapes the markup. The page has no scripts, and its content policy allows only images inside the page and the one style whose hash it names.
- **Pictures** (`evidence.rs`) are read only from the case, or by their fixed names next to the `report.json` of a comparison, never by a path in a result. The size in the header is checked before decoding, and the picture is encoded again, so nothing else in the file comes along.
- **Results** (`results.rs`) are told apart by their content. A new kind is a new variant of `Found`.
- **What a run means.** The verdict `different` covers both a fix and a new failure. So the report looks at how the app ended and where the steps stopped: it says "does not fail" only when every step went as recorded and the app did not end with an error.

## Shim

`vink_shim.dll` is injected only when requested while the target process is created with `CREATE_SUSPENDED`:

1. `CreateRemoteThread(LoadLibraryW, dll_path)` maps the DLL. `DllMain` only saves its module handle and calls `DisableThreadLibraryCalls` — no hooks, module loads, or memory-protection changes run under the Windows loader lock.
2. `src/shim.rs` reads the RVA of `VinkShimInit` from the DLL's PE64 export table, finds the loaded 64-bit module base via `EnumProcessModulesEx`, and runs `CreateRemoteThread(remote_base + rva, flags)` before `ResumeThread`.
3. Inline hooks (`crates/vink-shim/src/hook.rs`) decode and relocate prologues (including RIP-relative instructions and branches) with `iced-x86` (`Decoder` + `BlockEncoder`). Each trampoline/relay page is allocated `PAGE_READWRITE`, written, and flipped to `PAGE_EXECUTE_READ` (strict W^X, never RWX).
4. Virtual XInput gamepad (`crates/vink-shim/src/xinput.rs`, `src/gamepad.rs`): when `FLAG_XINPUT` is enabled (at launch via `--gamepad` / `gamepad = true`, or attached on demand by `vink gamepad` / `vink_gamepad`), the shim hooks `xinput1_4.dll`, `xinput1_3.dll`, and `xinput9_1_0.dll` (including ordinal 100 `XInputGetStateEx` and late `LoadLibraryExW` loads) and reads lock-free seqlock state from `Local\vink-xinput-<pid>`. No kernel driver or administrator privileges are required, and state is isolated per PID inside the Child Session.

5. Instance folders (`crates/vink-shim/src/files.rs`, `src/instances.rs`): the app keeps its paths, and the shim answers from the instance's store (`%LOCALAPPDATA%\vink\instances\<app>\<instance>\<drive>\...`) or from the original. Opening a file to write copies it to the store first, deleting an original leaves a `.vink-deleted` mark, and listings merge both sides. Originals are never opened with rights that could change them. It works on the `Nt*` functions, so it covers every Win32 variant, the C runtime and the DLL loader. An executable that the instance does not have its own version of keeps its path, so the firewall and the elevated agent's allow list need nothing new.
   - Programs (`src/process.rs`, `crates/vink-shim/src/programs.rs`): the hooks cannot change which file Windows creates a process from. When the instance has its own version of a program, vink starts that file suspended and writes the original path over the one in its process parameters (`early.rs`, `run_as`). Before any of its code runs, the process then looks for its DLLs in the original folder, and `GetModuleFileName` gives the original path. The shim does the same for the programs the app starts. An agent that only starts allowed files (`launch_restricted`) never does, because the store belongs to the user: the client refuses a generation that brings the app's program, and the agent starts the original with a warning otherwise.
   - Saved states (`src/state.rs`, `vink state`, `vink run --state` and `--clean-state`) copy the part of a store named by the profile's `[state] paths` to `%LOCALAPPDATA%\vink\states\<app>\<name>`, deletion marks included, and put it back. The client does it, with the user's rights, and copies never follow links. Before `vink run` or `vink state restore` touch an instance, the client asks the agent and the history of runs whether the instance's last run crashed, and if so keeps its state as `failed-<run>` first. `.failures.json` remembers the crashes already kept, so deleting a `failed-<run>` does not bring it back. If it cannot ask or cannot keep it, it changes and launches nothing. The elevated agent copies nothing inside folders the user controls. A state's `files.json` lists its files with their SHA-256, and `state.json` holds the hash of that list. A restore (`src/swap.rs`) copies the parts to `<store>\.vink-swap\new`, checks them there, writes `journal.json` with the parts, and then only renames: what was there to `old`, the new version into place. Removing the journal completes the change. While there is a journal, the client puts `old` back before it uses the store, and the agent refuses to launch with it. A lock file that Windows deletes with its process keeps two clients from changing the same store or the same app's states.
   - Generations (`src/generation.rs`, `vink generation`, `vink run --generation`) are complete copies of what the `[[deploy]]` steps write, in `%LOCALAPPDATA%\vink\generations\<app>\<id>`. The deploy runs against an empty store in `.partial-<pid>-<ms>`, held with a lock file so that another client can tell it from one that was killed. Then its folders move to `files\`, named after what they are (`app_dir\mods\a.dll`) and not after the drive, `manifest.json` lists files, removed originals, empty folders and the originals it needs with their SHA-256, and the folder gets its final name with one rename. The id is the start of that manifest's SHA-256. Putting one in an instance uses `src/swap.rs` with one part per file, and the record of what the instance has (`.vink-generation.json` in the store) is another part, so files and record change together. Files are not shared between generations and instances: each instance has its own copy. That record is also what tells deployed files from state: saving, restoring or cleaning a state that includes one of them is refused. `create` compares size and date of the original folders before and after the deploy's commands, and looks for the name of the temporary folder in the files it wrote (up to 64 MiB each), to warn about what would not repeat.
   - Space of the generations (`src/generation/storage.rs`). Before a generation gets its name, each of its files that another one has, of any app, becomes a hard link to it. The link is read back and stays only if its SHA-256 is the expected one. Ids, manifests and folders are the same as without links, so an older vink reads them, and there is no shared folder or count of uses to keep right: NTFS keeps a file until its last name goes. Writing in place would change all its names, so links never leave the generations folder. Instances get copies, and files that a deploy script linked from somewhere else are copied first. Names of one file also share its date, attributes and alternate streams, and only files with the same read-only, hidden and system attributes are linked. Where links are not possible (another file system, or the 1024 names that NTFS allows), the generation keeps its own copy.
     - The limits (`VINK_GENERATIONS_MB`, `[generations] max_mb`) count each file once. `create` checks them when the generation is complete, with a lock on the generations folder if the limit is for all apps, and before it changes anything.
     - `Holders::of` is the one function that lists what needs a generation: aliases, the record of each instance (and the one it had before, while a change is not finished), the generation `rollback` would give, and `generation` in the `state.json` of saved states. To protect generations from another place, add it there. If one of those files cannot be read, nothing of that app is deleted.
     - A vink that is about to put a generation in an instance keeps its manifest open, and Windows does not rename a folder with an open file. Deleting is one rename to `.partial-removed-<pid>-<id>`, a second look at what needs it (and the rename back if something does), and then the files. The next `create` or `clean` removes what an interruption leaves. `clean --dry-run` runs the same code up to that rename.
   - A process loads the DLLs it imports, and runs their start code, before the thread of step 1. Mod loaders such as a `dinput8.dll` next to the game live there. So `crates/vink-shim/src/early.rs` first changes the suspended process's import table: the shim comes first, and DLLs the instance has its own version of are named by full path. The table is put back once they are loaded. In this case `DllMain` installs the file hooks, which only touch `ntdll.dll`.

6. Input per app (`crates/vink-shim/src/input_hooks.rs`, `input_shm.rs`, `src/app_input.rs`): with `FLAG_INPUT` (`--input shim` / `input = "shim"`), the shim creates `Local\vink-input-<pid>` and answers `GetAsyncKeyState`, `GetKeyState`, `GetKeyboardState`, the cursor functions, `ClipCursor`, `GetForegroundWindow`/`GetActiveWindow`/`GetFocus`, `GetRawInputData` and `GetRawInputBuffer` from it, never from the session. The agent opens that memory, writes the state first and then posts the window messages that go with it, without `SendInput` and without focusing the window. Whether a process has that memory decides how the agent sends it input, so requests need no new field. The app's raw mouse and keyboard registrations are only noted down, or it would also get the input meant for other apps. A `WM_INPUT` from the agent carries a marked `lParam` that names an event in the shared memory. DirectInput reads through these same functions, so it needs no hook of its own.
   - `input_focus.rs` puts a window procedure in front of each top-level window's (it hooks `CreateWindowEx`), which drops `WM_ACTIVATEAPP`, `WM_ACTIVATE` and `WM_KILLFOCUS` when the focus goes to another app. The window in front is the first visible one until the agent sends input to another.
   - `PeekMessage` and `GetMessage` blank the keyboard and mouse messages that come from the session (`GetCurrentInputMessageSource`); posted ones have no source. `TrackMouseEvent` does nothing, because the session's cursor is elsewhere. `MsgWaitForMultipleObjects` also wakes for posted messages when the app waits for input.
   - Input without a target goes to the window in front or under the point. When that app has its own input, the agent uses it.

**WoW64 (32-bit) decision:** `vink_shim.dll` is x64-only. Modern Windows games and vink's Windows 11 Pro x64 target are 64-bit, while supporting WoW64 would require shipping a second `vink_shim32.dll`, resolving 32-bit `LoadLibraryW` across architectures, and maintaining dual-ABI hooks. When a 32-bit target is launched with shim features enabled, `IsWow64Process` skips injection with a `shim_note` advising to launch the 64-bit game executable directly if a 32-bit launcher spawned it.

## The same steps in two copies

`vink shadow` (`src/shadow/`, experimental) is a client: it needs nothing new from the agent. It reuses `vink replay` for everything a step does, `vink compare` to choose the two copies and to find error lines, and `src/imagediff.rs` for the pictures. A second engine would have to solve again how a recorded step finds its window.

- **Why a recording.** Its lines already say the run and window of each step, with points relative to that window and the checks to wait for. Scenarios (`src/scenario/`) name their target once, for a person to read, and do not say which run and window each step was recorded on, so they cannot be played on two copies in turn.
- **Two replayers.** `src/shadow/pair.rs` has one `Replayer` per copy, tied to its run (`Replayer::bind`). For each step it asks both whether they are `ready`, which looks once and sends no input, until both are or the deadline passes. Then each does its `step`.
- **The guard.** Each replayer talks to the agent through a `Side` (`src/shadow/guard.rs`). It refuses a request that does not name its own run, a window of another run, and keyboard or mouse input for a process without its own input. It also ends everything at once when a person takes control, the time is over, vink is interrupted, the agent does not answer or the other copy closed. From then on only releases pass.
- **Releases.** Key presses and gamepad holds are sent with `release_on_disconnect`, so the agent lets go of them if vink is killed. A copy without windows gets no `key_up`: the agent could not tell which app it is for and would release that key in all of them.
- **Checkpoints.** `src/shadow/look.rs` compares once. `pair.rs` repeats it until both have been the same for `settle_ms`, or what is different has lasted until the deadline. When a comparison is impossible until then, the result is `not_comparable`, never `equal`.

The tests (`src/shadow/tests.rs`) run two copies of a made-up app on the fake agent of the replay tests, with a clock that only moves when someone waits.

## The same case several times

`vink repeat` (`src/case/repeat.rs`) is a loop over `vink case run`, and it adds nothing to how a case is done. `Ready` (`src/case/run.rs`) is what the two share: a case that was checked once, with its generation chosen and held open so that nobody deletes it.

- **Two questions, two answers.** `judge` says whether an attempt ended as the case did (`verdict`). `classify` says how it went, whatever the case expects (`class`): for a case that crashed, the attempt that shows the bug again is `same` and `app_failed`.
- **Whose fault it was.** `not_the_app` decides it for both, so `inconclusive` and `setup_failed` always go together. It looks at the kind of the replay's deviation (`Kind::is_of_the_setup`) and at whether a request from outside ended the run. An error before or between the steps is also of the setup.
- **The loop knows no agent.** It gets its attempts, its clock and its folder from a `Stage`, so the tests give it attempts with known results.

## The first build that fails

`vink bisect` (`src/case/bisect.rs`) does the case with one generation after another. An attempt is one more turn of the loop of `vink repeat`, so each generation gets the same `summary.json`.

- **Only counts are kept.** `Search::result` works out what a generation is from its attempts each time. When a good one fails later, or when the failure turns out to be less frequent, the answer changes by itself and the search goes on from there. No generation is crossed out for good.
- **How many times is enough.** `needed` takes the failure rate of the bad generations, all together, and works out how many attempts must go well to miss the failure 5% of the times.
- **Places in the code move.** `likeness` compares crashes by exception and module, without the offset, because each build has its code somewhere else.
- **The order is when each was first made** (`created_ms`), which making the same one again does not change. One that came with a case has the time when it came, so it is left out unless it is an end or `--among` names it.
- **The search knows no agent.** It gets its attempts and its clock from a `Lab`. One test does 1,200 searches with failures by chance, and checks how many blame the wrong build.

## Security boundaries

See [SECURITY.md](../SECURITY.md). In short: the pipe admits only your account, an elevated agent limits what standard clients can do, and the elevated task runs from `%ProgramFiles%\vink`.

## Testing

- `cargo test --workspace` runs the unit tests: the wire protocol, lanes and receipts, MCP tool schemas against their argument types, profiles, deploy steps, the named-pipe transport, the turns between a person and the agent, and the agent's exec/launch policy. None of them need a Child Session, and none can touch the desktop's mouse and keyboard: `SendInput` is off in tests.
- `tests/e2e.rs` drives copies of the sample app `examples/dx11-spin` in a real Child Session. It runs only with `VINK_E2E=1` (add `VINK_E2E_SHUTDOWN=1` to log the session off afterwards, and `VINK_E2E_REPAIR=1` to also break a session on purpose and repair it).
- CI also measures coverage with `cargo llvm-cov` and keeps the lcov report as a build artifact.
