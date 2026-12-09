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
4. The agent creates its pipe. Clients connect, send one JSON line (`{"v": 2, "op": "...", ...}`), and read one JSON line back.

## Protocol

Requests and responses are single JSON lines, defined in `src/protocol.rs`. `v` is `PROTOCOL_VERSION`; the agent rejects other versions with a message that tells you to restart the session. Responses are `{"status": "ok", "data": ...}` or `{"status": "error", "message": "..."}`.

## Security boundaries

See [SECURITY.md](../SECURITY.md). In short: the pipe admits only your account, an elevated agent limits what standard clients can do, and the elevated task runs from `%ProgramFiles%\vink`.

## Testing

- `cargo test --workspace` runs the unit tests: the wire protocol, MCP tool schemas against their argument types, profiles, deploy steps, the named-pipe transport and the agent's exec/launch policy. None of them need a Child Session.
- `tests/e2e.rs` drives Notepad in a real Child Session. It runs only with `VINK_E2E=1` (add `VINK_E2E_SHUTDOWN=1` to log the session off afterwards).
- CI also measures coverage with `cargo llvm-cov` and keeps the lcov report as a build artifact.
