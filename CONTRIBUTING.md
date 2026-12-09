# Contributing to vink

Thanks for helping. The most useful contributions right now, in order:

1. **Compatibility reports.** Try an app or game and file a [compatibility report](https://github.com/nivek-sh/vink/issues/new?template=compatibility.yml) with your `vink doctor --report` output. Every report makes [COMPATIBILITY.md](COMPATIBILITY.md) more useful.
2. **Profiles.** Add a tested profile to the [profile gallery](profiles/README.md).
3. **Bug reports** with steps to reproduce and `vink doctor --report`.
4. **Code and documentation.** For anything larger than a small fix, open an issue first so we can agree on the approach.

Security problems go to the private channel in [SECURITY.md](SECURITY.md), not to a public issue.

## Set up

You need Windows 11 Pro or Enterprise (Child Sessions are not available on Home), stable Rust with the MSVC toolchain, and Visual Studio Build Tools with **Desktop development with C++** and the **Windows SDK**.

```powershell
cargo build --workspace
cargo test --workspace --locked
```

[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) explains how the host, agent, CLI, MCP server and shim fit together and where each lives in `src/`.

## Before you open a pull request

CI runs these on Windows, and a pull request must pass them:

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

Also:

- **Tests.** Add unit tests for new logic. Code that needs a live Child Session goes in `tests/e2e.rs`, which runs only with `VINK_E2E=1`; say in the pull request whether you ran it. `VINK_E2E_REPAIR=1` also breaks the session on purpose (`vink shutdown --keep-session` stops only the agent) and checks that `vink up --repair` recovers it; it closes every app in the Child Session.
- **Protocol.** If you add or change a request in `src/protocol.rs`, keep the round-trip tests passing. A change that old agents or clients cannot read needs a new protocol version.
- **MCP tools.** Add tools to the registry in `src/mcp/tools.rs` with a typed arguments struct. The schema tests check that every property in the schema is read.
- **Input safety.** Anything that sends input must go through the agent's checks that the target is inside the Child Session. Never add a path that sends input to the user's desktop.
- **Docs.** Update the README, Troubleshooting or Architecture when behavior changes. Write plainly, for someone who has not read the code.
- **Dependencies.** Keep them few. Explain any new crate in the pull request.

Changes that need a real session (host, RDP, input, capture) are hard to test in CI. Describe what you tried by hand: Windows version, GPU, the commands you ran and what happened.

## Commits

Use [Conventional Commits](https://www.conventionalcommits.org/): `feat(mcp): ...`, `fix(agent): ...`, `docs: ...`, `test: ...`, `ci: ...`, `refactor: ...`. One logical change per commit, with a body that says why when it is not obvious.

## SDKs

The [Python](sdk/python) and [TypeScript](sdk/typescript) SDKs talk to `vink mcp`, so a new MCP tool is available to them at once through `call()`. Add a typed helper only for tools most users need.

## License of contributions

vink is under the AGPL-3.0-or-later; the SDKs, profiles and examples are under MIT. By opening a pull request you agree that:

1. your contribution is under the same license as the files it changes;
2. you have the right to contribute it (it is your own work, or you have permission);
3. you grant Kevin Rojas, the maintainer of vink, a perpetual, worldwide, non-exclusive, royalty-free license to use, modify and distribute your contribution under other license terms as well, including commercial licenses.

Point 3 lets the project offer commercial licenses to companies that cannot use AGPL code, which pays for its development. Your contribution always stays available under the open-source license.
