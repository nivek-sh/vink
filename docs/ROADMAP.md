# Roadmap

vink is in alpha. This page says what is done, what comes next, and what will only be built if people need it. Open an issue to argue for or against anything here.

## Done in 0.1.0-alpha.4

- **Reliability**: the agent restarts itself after a crash (`--supervise`), `vink up --repair` rebuilds a broken session, and protocol mismatches say how to fix them.
- **Safer defaults**: the shim that hides Remote Desktop from apps is off unless a profile turns it on (`hide_rdp = true`).
- **Agent loop**: MCP screenshots can return only what changed (`diff`), input tools can return the result of the action (`observe`), and OCR and UI Automation let an agent find text and controls without guessing coordinates.
- **Tests**: `vink test` runs TOML scenarios with JUnit output and frames on failure, `vink record` and `vink replay` repeat a session, `vink diff` compares screenshots, and a GitHub Action runs scenarios in CI.
- **SDKs** for Python and TypeScript, a profile gallery, compatibility reports and opt-in local usage metrics.

## Next

1. **Share one session between several test runs**: a per-session input lock in the agent, so reads (screenshots, OCR, UI Automation) run in parallel and input takes turns. See [multi-session research](research/multi-session.md).
2. **More apps known to work**: grow [COMPATIBILITY.md](../COMPATIBILITY.md) and the [profile gallery](../profiles/README.md) from user reports.
3. **Game input**: raw input and gamepad support for games that ignore `SendInput`.
4. **Signed releases** by default (minisign, and Authenticode when a certificate is available).
5. **A stable 0.1.0**: freeze protocol v2 and the MCP tool names once the alpha feedback settles.

## Experiments

- **Several isolated sessions on one PC**, using extra local accounts. One question decides it: does a Child Session keep rendering and taking input while its parent session is disconnected? Details in [multi-session research](research/multi-session.md).
- **Other session backends** (Windows Server with Remote Desktop Services, future Microsoft sandboxes), behind the same CLI, MCP tools and profiles.

## Only if there is demand

vink stays a free local tool. Paid services would only make sense for work that needs machines or people, not for features of the local tool. Possible ones:

- **Hosted Windows GPU runners** for CI, running the same scenarios and profiles as a developer's PC.
- **Team features**: shared baselines for screenshot tests, a history of runs with their frames and logs.
- **Support** for studios and QA teams that depend on vink.
- **Commercial licenses** for companies that want to ship vink inside a closed-source product (see [License](../README.md#license)).

Nothing here will be built before there is evidence people want it. Evidence we will look for:

- issues and discussions asking for parallel or hosted runs, from different people;
- teams using the GitHub Action on their own self-hosted runners, and what blocks them;
- conversations with at least a handful of teams that test Windows games or desktop apps, about what they use today and what they would pay to stop doing by hand.

Usage metrics stay local and opt-in; vink never sends them anywhere, so they cannot be used as evidence. If you would pay for one of these, say so in an issue: that is the signal.
