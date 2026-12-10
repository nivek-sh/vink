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
| `vink host` | Desktop session | `src/host/` (`rdp.rs`: the RDP client; `window.rs`: preview window and tray) | Hosts the Remote Desktop ActiveX control (`MsTscAx`) in a hidden window and connects it to the Child Session with `ConnectToChildSession`. Shows the tray icon and the optional preview window. Starts the agent as the session's start program. |
| `vink agent` | Child Session | `src/agent.rs`, `src/transport.rs` | Serves requests on a named pipe: launch apps, inject keyboard and mouse input, capture screenshots, list windows, run commands. Input only works inside the Child Session, so your own desktop never receives it. |
| CLI and `vink mcp` | Desktop session | `src/cli/`, `src/mcp/` (tool registry in `tools.rs`), `src/ops.rs` | Turn commands and MCP tool calls into agent requests; logic both share (profile resolution, `up`, `run`, window targeting) lives in `ops.rs`. Profiles (`src/profile.rs`) supply defaults; `[[deploy]]` steps run here, before the app starts. |
| `vink_shim.dll` | Inside the app | `crates/vink-shim` | Optional. Hooks `GetSystemMetrics` and `WTSQuerySessionInformation` so apps that refuse remote sessions run. Off for new profiles (`hide_rdp = false`). |
| `vinkw.exe` | Anywhere | `src/bin/vinkw.rs` | Windowless launcher for scheduled tasks; starts the `vink.exe` next to it without a console. |

## Startup

1. `vink up` starts `vink host` if it is not running and waits for the agent.
2. The host connects the RDP control to the Child Session with your saved credentials (or Windows prompts).
3. Windows logs on the Child Session. Autostart starts `vink agent --only-child-session` there through the windowless `vinkw.exe`: a `vink-child-agent` entry under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` for the standard agent, or the `vink-child-agent` Scheduled Task for the elevated one. The same launchers exit immediately in your desktop session.
4. The agent creates its pipe. Each client process keeps one connection to it and sends all its requests there.

## Protocol

Protocol 3 (`src/wire.rs`) runs over one persistent connection:

1. The client sends `VNK3\n` and a hello, `{"hello": {"protocol": 3, "vink_version": "...", "features": [...]}}`.
2. The agent answers with its own hello, listing the features both ends support: today `receipts`, `lanes`, `attachments`, `events` and `oracles`. A compatible addition is a new feature, so a client can tell what an older agent lacks and say so. Only an incompatible change bumps `protocol`; the agent then answers with `{"error": {"message": "Protocol mismatch: ..."}}`, which tells you to restart the session. A client of an older vink, which sends JSON lines, gets that error as a JSON line.
3. Every message after that is a frame: `[u32 json_len][u32 bin_len][json][bin]`, little endian. A request is `{"seq": 7, "op": "...", ...}` (requests are defined in `src/protocol.rs`); its answer carries the same `seq` and is `{"status": "ok", "data": ...}` or `{"status": "error", "message": "...", "code": "..."}`. Several requests may be in flight, and answers come back as each finishes, not in the order sent.
4. The binary part carries payloads both ways. A screenshot's image comes back there, and an image to copy (`clipboard_set`) goes there, so the agent never reads or writes files for clients and the two need no shared disk.

5. `{"seq": 9, "op": "subscribe", ...}` starts an event stream (`src/events.rs`). Its answer is `{"sub": 9, "seq": <newest event>}`; then each event arrives as `{"sub": 9, "event": {...}}` until `{"op": "unsubscribe", "sub": 9}` or the connection closes. Window events come from `SetWinEventHook` on a thread of the agent, process and crash events (`process_exited`, `process_crashed`, `run_ended`) from the Job and mini-debugger of each run, and log and screen events from a worker per subscription that polls the file or a thumbnail every 200 ms. The MCP server uses these streams for `subscriptions/listen` (`src/mcp/resources.rs`), turning events into `notifications/resources/updated`.

6. The `oracles` feature adds runtime diagnostics inside the agent:
   - **Crash forensics (`src/crash.rs`)**: an in-agent Win32 mini-debugger (`DEBUG_PROCESS` / `DebugActiveProcess`, opt-out via `crash_monitor: false`) catches unhandled second-chance exceptions without requiring admin or HKLM WER `LocalDumps`, writes a minidump via `MiniDumpWriteDump` to `%LOCALAPPDATA%\vink\dumps`, resolves `<module>+0x<offset>`, saves the last WGC frame before the crash, and detects hung windows via `IsHungAppWindow`.
   - **Debug output (`src/dbwin.rs`)**: captures `OutputDebugString` per run both from `OUTPUT_DEBUG_STRING_EVENT` (when the mini-debugger is attached) and from the session-local `DBWIN_BUFFER` shared-memory listener (when `crash_monitor: false` or for inferred processes).
   - **Performance & health (`src/perf.rs`, `src/health.rs`)**: `run_perf` and `run_health` (which returns the last or current frame in the binary attachment) report FPS, frametime percentiles, stalls, PDH GPU/VRAM metrics (`GPU Engine`, `GPU Process Memory`), and present-vs-capture correlation. Frame timing uses a real-time `Microsoft-Windows-DXGI` ETW session when permitted (Administrator or *Performance Log Users*) and falls back cleanly to WGC `SystemRelativeTime` plus `DwmGetCompositionTimingInfo` otherwise.

The CLI and MCP server keep the connection for the life of the process and open a new one when the agent restarts.

### Lanes, deadlines and receipts

The agent runs each request on its own thread, in a lane (`src/dispatch.rs`):

| Lane | Requests | Runs |
|---|---|---|
| input | `key`, `type_text`, `mouse_move`, `click`, `drag`, `scroll`, `focus`, `ui_act`, `clipboard_set`, `batch` (its steps run in order inside the lane, waits included) | One at a time, so two clients never interleave their input |
| exec | `exec` | Up to four at a time |
| free | everything else: captures, queries, `wait_window`, `wait_visual`, `launch`, `kill`, `stop` | Right away |

A screenshot or a `wait_window` therefore never waits for input, and `kill` never waits for a long command.

Two optional request fields change how it runs:

- `"deadline_ms": N` bounds how long it may wait for its lane. A request that cannot start in time returns `code: "expired"`, and nothing was done. The CLI and MCP server send 15 s for input and exec requests.
- `"id": "..."` asks for a receipt. The response then carries `"receipt": {"id", "op", "lane", "state", "queued_ms", "run_ms"}`, with `state` one of `queued`, `started`, `done`, `expired` or `indeterminate` (the agent failed while running it, so it may have partly happened). Sending the same id again returns the first result with `"replayed": true` instead of acting twice, and waits for it while it still runs. `{"op": "receipt", "request_id": "..."}` reads a receipt without waiting. Reusing an id for a different request returns `code: "id_reused"`.

The CLI and MCP server give every action an id. When a response is lost, they read the receipt instead of sending the request again. The agent keeps the last 512 receipts in memory, so they do not survive an agent restart. `status` reports how busy the input and exec lanes are.

## Security boundaries

See [SECURITY.md](../SECURITY.md). In short: the pipe admits only your account, an elevated agent limits what standard clients can do, and the elevated task runs from `%ProgramFiles%\vink`.

## Testing

- `cargo test --workspace` runs the unit tests: the wire protocol, lanes and receipts, MCP tool schemas against their argument types, profiles, deploy steps, the named-pipe transport and the agent's exec/launch policy. None of them need a Child Session.
- `tests/e2e.rs` drives Notepad in a real Child Session. It runs only with `VINK_E2E=1` (add `VINK_E2E_SHUTDOWN=1` to log the session off afterwards).
- CI also measures coverage with `cargo llvm-cov` and keeps the lcov report as a build artifact.
