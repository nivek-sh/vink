# The agent protocol and its contract

How protocol 3 works on the wire is in [ARCHITECTURE.md](ARCHITECTURE.md#protocol). This page is about changing it without breaking anyone: an older client with a newer agent, or the reverse. Both happen, because the elevated agent is installed apart from the CLI and a running session keeps its agent after an update.

## What is checked

Two snapshots hold the contract, as `path: type` lines:

| File | What it holds |
|---|---|
| [`tests/contract/protocol.json`](../tests/contract/protocol.json) | The protocol version, the features, the fields around each request and answer, every request with its fields, and the types of the answers. |
| [`tests/contract/mcp-tools.json`](../tests/contract/mcp-tools.json) | Every MCP tool with its arguments. |

They come from the code (`src/contract.rs`), so they cannot fall behind it. A `!` after a type marks a field that a request must have, or that an answer always has.

`cargo test` fails when the code no longer matches them:

- **A breaking change** lists what broke. Keep the old form.
- **An addition** asks you to record it. Run the command below and commit the result; its diff is what reviewers read.

```powershell
$env:VINK_UPDATE_CONTRACT = "1"; cargo test contract; Remove-Item Env:VINK_UPDATE_CONTRACT
```

Updating also accepts breaking changes, so read the diff: a removed or changed line needs a reason.

What counts as breaking:

| Change | Request or MCP argument | Answer |
|---|---|---|
| Remove or rename a request, tool, feature or field | breaks | breaks |
| Change a type, or remove a value of an enum | breaks | breaks |
| Add a value to an enum | fine | fine; clients must accept values they do not know |
| Add an optional field | fine | fine |
| Add a required field | breaks | fine |
| Required or always present → optional | fine | breaks |
| Optional → required or always present | breaks | fine |

## What is not checked

- Values written by hand with `json!` instead of a type: events, error codes, the answers of input requests, and what MCP tools return. Changing them needs the same care.
- Defaults and behavior. A test that only compares shapes cannot see a new default for `hold_ms`.
- CLI output and the profile format.

Until the stable 0.1.0 release the contract may still change on purpose, with its snapshot. After it, a breaking change waits for protocol 4.

## Version and features

Each end sends a hello with its protocol version, its vink version and its features.

- **The version** must be equal. If it is not, the agent answers `Protocol mismatch` and the connection ends.
- **The features** are optional parts. A connection uses those both ends list, so a newer client still works with an older agent for what they share.

An agent ignores request fields it does not know. That is why a new field may need a feature: without one, an older agent would accept the request and silently do something else.

## Adding to the protocol

1. Add the request, or the field with `#[serde(default)]`, in `src/protocol.rs`.
2. Ask whether an older agent would do the wrong thing without knowing it. If so, add a name to `FEATURES` in `src/wire.rs`, and make the client call `client::require` before it sends the request. `launch_env` is an example: without it, an app would start without the variables its profile sets.
3. If it can be ignored safely, such as an extra field in an answer, no feature is needed.
4. Record the addition in the snapshot.

## When protocol 4 is needed

When an older client or agent cannot be served correctly: the framing changes, a request means something else, or a field it relies on goes away. Try first to add a new request or field next to the old one.
