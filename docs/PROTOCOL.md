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

The snapshots check shapes and fixed defaults. Review defaults that depend on something else, validation rules, behavior, attachment contents, and any values with meanings beyond their JSON types when changing the code. The tool `vink_shadow` is experimental: the snapshot records it, but its name and fields may change before they are frozen. Error messages, tool descriptions, MCP result payloads, CLI output, and the profile format have their own compatibility needs outside this check.

The contract remains open until the stable 0.1.0 release. At the freeze, the checked shapes and names become the baseline for changes within protocol 3.

## Version and feature negotiation

The client sends `VNK3\n`, followed by a framed `hello` with its protocol number, vink version, and the features it offers. The agent checks the protocol number against its own and returns an error if they differ. A recognizable protocol 2 JSON-line peer receives a line-format mismatch diagnostic. The client also detects an older agent's JSON-line reply.

On success the agent's hello lists the features both sides offered. The client intersects that list with its own features again. A missing feature list means an empty list. The vink version is diagnostic information. Each feature check is made by the code that needs it. In particular, the agent dispatches recognized ops even if the client omitted their feature names.

MCP has its own revision mechanism. The stdio server expects an MCP protocol revision and client capabilities in `params._meta` on calls. Tool discovery uses `tools/list`. The agent's hello and version do not control that interface.

## Making a compatible change

- Keep existing request ops, tool names, fields, enum values, and features. Add an optional request field with a Serde default or an `Option` so older clients can still omit it. Keep the old behavior when the field is absent.
- Guard a new request or a field that affects the result with a negotiated feature. Add the name to `FEATURES` and use `client::require` or a feature check with a compatible fallback. An older agent rejects unknown ops and can silently ignore an extra field. For example, `launch_env` lets the client check support before sending environment overrides.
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
