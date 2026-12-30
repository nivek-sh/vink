# Roadmap

The goal is to let a developer or coding agent run two Windows builds from the same starting state, find the first change that caused a regression and verify the fix while the developer keeps using their desktop.

## Available in 0.1.0-alpha.24

- **Reliability and safety**: the agent restarts itself after a crash, `vink up --repair` rebuilds a broken session, `vink up` connects a disconnected session again without closing its apps, and the shim that hides Remote Desktop from apps is off unless a profile turns it on.
- **Runs**: every launch is a run with its own processes, exit code, output and logs. Use `vink stop --run <id>` to target one run.
- **Fast capture**: a persistent capture engine (7 to 20 ms per window), and clicks that are checked against the frame they were aimed at.
- **Agent loop**: plans of several actions in one call (`vink act`), waits on what the screen does instead of sleeps, clipboard, one merged observation (UI Automation, OCR and what changed), and `vink verify` to restart, deploy, launch and check a build in one call.
- **Game input**: held keys, relative mouse and a virtual gamepad that needs no driver.
- **Diagnosis**: crash location with a minidump and the last frame, hangs, FPS and VRAM per run, `vink health` and `vink bench`.
- **Tests**: `vink test` scenarios with JUnit output, record and replay, screenshot comparison and a GitHub Action.
- **SDKs** for Python and TypeScript, a profile gallery and compatibility reports.
- **Multiple copies** can share one installation and keep changes to selected folders separate. Copies still share executables and registry settings.
- **Copies side by side**: select, list and clean up copies, compare two with `vink compare` and check the free GPU memory before launching another.
- **Live view**: watch one window or a grid of them with `vink view`, and drive the app from it. Supported apps can have their own keyboard and mouse. A panel over the picture lists the view's keys and says when your input did not reach the app. We tested the view's control with a physical mouse and keyboard on a small test app; a game that captures the mouse still needs testing.
- **Saved states**: save and restore an instance's files by name, start from a clean state and keep what a crash left. A restore changes everything or nothing.
- **Verified installation**: `install.ps1` and `vink update` check the release signature before they replace any file.
- **Run history**: every run leaves a record with how it ended, what it was made of and where its dump, image and output are. It outlives the agent, and each run has an id of its own.
- **Generations**: keep complete copies of what you deploy, choose which one an instance runs and go back. Saves and settings stay.
- **Replay by conditions**: a recording finds its new window and waits for what the recording saw, instead of its times. `vink view` can record what you do by hand, and `vink record to-scenario` makes a test from it.
- **Cases**: share a run as one file, do it again on another PC, repeat it to see how often it fails and write an offline HTML report.
- **Find what changed**: `vink shadow` (experimental) does the same steps in two copies and finds the first difference, and `vink bisect` finds the first generation that fails.
- **Performance limits** per profile or scenario, with a verdict for `vink bench` and `vink test`.
- **Taking turns**: your input in a live view takes control of that app, and the agent waits until you give it back.
- **A written contract**: [protocol 3 and the MCP tools](PROTOCOL.md) have a reference, and tests that tell when they change.
- **Steam** games can use the client already running on the main desktop.
- **Standard rights**: the elevated agent starts apps with your normal user rights. A profile that needs administrator rights sets `elevated = true`.
- **What a copy needs**: `vink instances discover` runs an app once and proposes the `[instances]` block for its profile.
- **A session that stays up**: it survives the program that opened it, connects again by itself, and says at once when Windows refuses the sign-in, for example because the account is locked. `vink doctor` checks the session, the account, the GPU that the session sees and Defender.
- **Fewer MCP tools listed**: 12 by default, and `vink_more` reaches the others.
- **A demo of two builds**: [examples/demo](../examples/demo/README.md) runs a crash, its diagnosis, `vink bisect` and the fix with `dx11-spin`.

## Next

1. **Try it outside this PC.** [Document compatibility](../COMPATIBILITY.md) for 20 apps across multiple PCs, run two external pilots and have somebody else reproduce a shared case. So far, cases were only tested on the PC that made them.
2. **Prepare 0.1.0.** Test startup and recovery, demonstrate the full fix and verification loop, and check a clean installation and an update. From 0.1.0 on, the names in [PROTOCOL.md](PROTOCOL.md) stay; until then an alpha may change them. Submit Scoop and winget packages after the stable release.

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
