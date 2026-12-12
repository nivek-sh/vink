# Roadmap

The goal is to let a developer or coding agent run two Windows builds from the same starting state, find the first change that caused a regression and verify the fix while the developer keeps using their desktop.

## Available in 0.1.0-alpha.16

- **Reliability and safety**: the agent restarts itself after a crash, `vink up --repair` rebuilds a broken session, and the shim that hides Remote Desktop from apps is off unless a profile turns it on.
- **Runs**: every launch is a run with its own processes, exit code, output and logs. Use `vink stop --run <id>` to target one run.
- **Fast capture**: a persistent capture engine (7 to 20 ms per window), and clicks that are checked against the frame they were aimed at.
- **Agent loop**: plans of several actions in one call (`vink act`), waits on what the screen does instead of sleeps, clipboard, one merged observation (UI Automation, OCR and what changed), and `vink verify` to restart, deploy, launch and check a build in one call.
- **Game input**: held keys, relative mouse and a virtual gamepad that needs no driver.
- **Diagnosis**: crash location with a minidump and the last frame, hangs, FPS and VRAM per run, `vink health` and `vink bench`.
- **Tests**: `vink test` scenarios with JUnit output, record and replay, screenshot comparison and a GitHub Action.
- **SDKs** for Python and TypeScript, a profile gallery and compatibility reports.
- **Multiple copies** can share one installation and keep changes to selected folders separate. Copies still share executables and registry settings.
- **Copies side by side**: select, list and clean up copies, compare two with `vink compare` and check the free GPU memory before launching another.
- **Live view**: watch one window or a grid of them with `vink view`, and drive the app from it. Supported apps can have their own keyboard and mouse. We tested the view's control with a script; a physical mouse captured by a game still needs testing.
- **Saved states**: save and restore an instance's files by name, start from a clean state and keep what a crash left. A restore changes everything or nothing.
- **Verified installation**: `install.ps1` and `vink update` check the release signature before they replace any file.
- **Steam** games can use the client already running on the main desktop.

## Next

1. **Make failures reproducible.** Keep each deployed build immutable and separate from saved data and runtime changes. Retain local run history across agent restarts. Replay a case on another PC, repeat it to measure intermittent failures and share an offline report.
2. **Find regressions.** Drive two builds through the same checkpoints, capture the first difference and narrow down the first failing build. Record a manual walkthrough as a test, hand control between the user and an agent and check performance limits in separate runs.
3. **Prepare 0.1.0.** In parallel, test startup and recovery, [document compatibility](../COMPATIBILITY.md) for 20 apps across multiple PCs and run two external pilots. Demonstrate the full fix and verification loop before freezing [protocol 3 and MCP tool names](PROTOCOL.md). Submit Scoop and winget packages after the stable release.

We are investigating Authenticode signing and tracking Defender detections separately. The stable release can ship without Authenticode if a suitable signing option is unavailable. We will document exactly what users can verify.

See the [working roadmap in Spanish](plans/ROADMAP-V2.md#orden-de-trabajo) for dependencies, acceptance tests and known gaps.

## Experiments after 0.1.0

- Test whether pausing an app helps agents that cannot keep up with real-time input.
- Evaluate hidden desktops for Windows Home, then other session backends and GPU sharing in VMs if teams need stronger isolation.
- Explore deeper graphics diagnostics, agent evaluation and a shared native automation protocol when an external integration needs them.

Several sessions on one PC through extra local accounts turned out not to be possible: Windows allows one connected Child Session per machine. See the [session backends research](research/session-backends.md).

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
