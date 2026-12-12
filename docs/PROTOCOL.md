# The agent protocol and MCP tool contract

vink can update its CLI and elevated agent separately. A running Child Session also keeps its agent after an update. Changes need to work with an older agent or an older client. See [the wire format](ARCHITECTURE.md#protocol).

## What the contract covers

| Snapshot | Contents |
|---|---|
| [Agent protocol](../tests/contract/protocol.json) | Protocol number, wire magic, feature names, hello and frame envelopes, request ops and arguments, success payloads, error codes, and streamed event types and fields. |
| [MCP tools](../tests/contract/mcp-tools.json) | Tool names and advertised input schemas, including nested properties, types, required fields, enum values, and defaults. |
| [alpha.16](../tests/contract/alpha.16.json) | What the oldest supported version sends, written by its own types: its hello and every request, answer, event and error, with all their fields and with as few as possible. It never changes. |

The protocol snapshot comes from the Serde types used by the agent and client. Schemars is a dev dependency that reads the Serde attributes for both serialization and deserialization. The MCP snapshot comes from the registry that serves `tools/list`.

A trailing `!` means the key must be sent or is always written by the type. A type that includes `null` can represent a null value separately from an omitted key. After ` = ` comes the value used when the caller leaves the key out; the MCP server fills in the ones its schemas announce, so they cannot differ from what it does. Names such as `WindowInfo` refer to definitions in the same snapshot. Batch success data and a receipt's saved response carry the shapes of the underlying operation.

The snapshots check shapes and fixed defaults. Review defaults that depend on something else, validation rules, behavior, attachment contents, and any values with meanings beyond their JSON types when changing the code. The tool `vink_shadow` is experimental: the snapshot records it, but its name and fields may change before they are frozen. Error messages and tool descriptions are for people and models to read, and may change at any time. [What an MCP tool answers](#what-an-mcp-tool-answers) has its own tests. CLI output and the profile format have their own compatibility needs outside this check.

The contract remains open until the stable 0.1.0 release. At the freeze, the checked shapes and names become the baseline for changes within protocol 3.

## Version and feature negotiation

The client sends `VNK3\n`, followed by a framed `hello` with its protocol number, vink version, and the features it offers. The agent checks the protocol number against its own and returns an error if they differ. A recognizable protocol 2 JSON-line peer receives a line-format mismatch diagnostic. The client also detects an older agent's JSON-line reply.

On success the agent's hello lists the features both sides offered. The client intersects that list with its own features again. A missing feature list means an empty list. The vink version is diagnostic information. Each feature check is made by the code that needs it. In particular, the agent dispatches recognized ops even if the client omitted their feature names.

MCP has its own revision mechanism. The stdio server expects an MCP protocol revision and client capabilities in `params._meta` on calls. Tool discovery uses `tools/list`. The agent's hello and version do not control that interface.

## What an MCP tool answers

- **One text, which is all of the answer as JSON.** Images come apart, as `image` items. With `screenshot: true`, what is known of the image is in the JSON under `screenshot`, or `{"error": ...}` there if it could not be taken: the rest of the answer does not depend on it.
- **Keys stay.** There may be new ones in a later version.
- **The text of an error is for reading.** A program looks at `_meta["vink/error"]`, when there is one: `code` has the agent's error code or `timeout`, and `after_seq` the event to go on from after a `vink_wait_event` without a match. Most errors have no code.

When the time is over, `isError` depends on what was asked:

| Tool | Answer |
|---|---|
| `vink_wait_visual`, `vink_diff`, `vink_verify_change`, `vink_control` | They are questions, and the answer is no: `met`, `matches`, `ok` or `free` is `false`, without an error. |
| `vink_wait_window`, `vink_wait_event`, `vink_up` | The next step needs what they wait for: an error with the code `timeout`. An agent of alpha.16 sends no code for `vink_wait_window`. |
| `vink_act` | A step that fails or runs out of time makes the plan fail: an error with the code of that step, and the JSON with what each step did. |

Two answers have two forms. The arguments decide which one:

- `vink_process_status` (and the agent's `runs`) gives one run for a `run_id` or an `instance`, and `{"runs": [...]}` without a target.
- `vink_logs` gives what one run wrote: `run_id`, `label`, `logs` and the captured output. With `history`, or when no run of the profile followed a log file, it gives the end of the profile's log files instead: `profile` and `files`.

## Making a compatible change

- Keep existing request ops, tool names, fields, enum values, and features. Add an optional request field with a Serde default or an `Option` so older clients can still omit it. Keep the old behavior when the field is absent.
- Guard a new request or a field that affects the result with a negotiated feature. Add the name to `FEATURES` and use `client::require` or a feature check with a compatible fallback. An older agent rejects unknown ops and can silently ignore an extra field. For example, `launch_env` lets the client check support before sending environment overrides. Some fields of `launch` came without a feature of their own: `LaunchUses` in `src/client.rs` checks them against one that every agent with the field has.
- Clients should tolerate extra response fields and handle unfamiliar enum values and streamed event types. Preserve every existing response field and the guarantees about when it is present. Keep new required MCP arguments on new tools. An added required argument on an existing tool breaks old calls.

A framing change, removal or redefinition of an existing op, field, or feature, an incompatible type change, or a new required field on an existing request needs protocol 4 if the old behavior cannot be preserved. An agent version bump does not authorize breaking changes to MCP tools.

## Updating the snapshots

An additive change asks you to record it. This makes the new field, feature, or tool part of the baseline so it cannot be dropped unnoticed in a later change. A breaking change, such as a removed name or another default, reports the path and the incompatibility.

Run this from the workspace root in PowerShell to record additions in both files.

```powershell
$env:VINK_UPDATE_CONTRACT = "1"
try {
    cargo test --locked --bin vink contract::
} finally {
    Remove-Item Env:VINK_UPDATE_CONTRACT
}
```

With `1`, a breaking change still fails and nothing is written. To record one on purpose, set the variable to `breaking`. A protocol version bump may break anything, and the test lists what it breaks. Review the generated diff before committing it, and rerun the same Cargo test without the variable to check the result.
