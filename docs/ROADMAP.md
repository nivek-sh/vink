# Roadmap

vink is in alpha. This page says what is done, what comes next, and what will only be built if people need it. Open an issue to argue for or against anything here.

## Done so far

Released, up to 0.1.0-alpha.14:

- **Reliability and safety**: the agent restarts itself after a crash, `vink up --repair` rebuilds a broken session, and the shim that hides Remote Desktop from apps is off unless a profile turns it on.
- **Runs**: every launch is a run with its own processes, exit code, output and logs. `vink stop` never touches a process outside the run.
- **Fast capture**: a persistent capture engine (7 to 20 ms per window), and clicks that are checked against the frame they were aimed at.
- **Agent loop**: plans of several actions in one call (`vink act`), waits on what the screen does instead of sleeps, clipboard, one merged observation (UI Automation, OCR and what changed), and `vink verify` to restart, deploy, launch and check a build in one call.
- **Game input**: held keys, relative mouse and a virtual gamepad that needs no driver.
- **Diagnosis**: crash location with a minidump and the last frame, hangs, FPS and VRAM per run, `vink health` and `vink bench`.
- **Tests**: `vink test` scenarios with JUnit output, record and replay, screenshot comparison and a GitHub Action.
- **SDKs** for Python and TypeScript, a profile gallery and compatibility reports.

On `main`, in the next alpha:

- **Steam games** use the Steam client that is open on your desktop.
- **Two copies of the same app** at once, each with its own build of a mod, settings and saved games, from one installation.

## Next

In this order:

1. **Finish the copies**: choose a copy by name in every command, list and clean them, compare two of them in one call, and warn when the GPU has no room for another one.
2. **See an app, or two side by side**, in its own window from the tray, instead of the whole session.
3. **Input per process**, so two copies take keyboard and mouse input at the same time.
4. **Reproducible runs**: saved app state, deploys you can roll back, and a package of a failed run that someone else can repeat.
5. **Signed releases** (Authenticode) and more apps in [COMPATIBILITY.md](../COMPATIBILITY.md).
6. **A stable 0.1.0**: freeze protocol 3 and the MCP tool names, then publish to Scoop and winget.

The working plans, with every item and its state, are in [docs/plans](plans/) (in Spanish).

## Experiments

- **Time control**: freeze the app's clock while the agent thinks, and step it forward.
- **No Child Session**: apps on a hidden desktop of your own session, which would also work on Windows 11 Home.
- **A VM with the GPU shared** (GPU-PV), for apps that cannot share a session: kernel anti-cheat, their own drivers.
- **Other session backends** (Windows Server with Remote Desktop Services, future Microsoft sandboxes), behind the same CLI, MCP tools and profiles.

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
