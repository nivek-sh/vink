# How vink compares with alternatives

This page compares vink with other tools that run Windows apps out of the way, drive them, run several copies, or test games.

**How to read it**

- **We have not tested any of the alternatives.** What we say about them comes from their own sites, documentation and repositories, read on **11 December 2026**. These tools change often, so follow the links before you decide.
- What we say about vink was checked against this repository. It describes release `0.1.0-alpha.22`. Planned features are left out.
- **"Not found"** means that we did not find it in the pages we read. It does not mean that the tool cannot do it.
- We make vink, so read our conclusions with that in mind. Corrections are welcome as an [issue](https://github.com/nivek-sh/vink/issues).

## The short answer

| You want | Look at |
|---|---|
| An agent that drives Windows apps in a background session, under the MIT license | [Anode](#anode) or [BgDesk](#bgdesk) |
| Several agents working at the same time in one background session, without injecting a DLL | [BgDesk](#bgdesk) |
| Background automation on Windows Home, macOS or Linux | [Cua Driver](#cua). For business processes on Windows Home, [UiPath's virtual desktop](#uipath-picture-in-picture) |
| Business processes automated by a supported, low-code product | [Power Automate](#power-automate-picture-in-picture) or [UiPath](#uipath-picture-in-picture) |
| Managed cloud PCs for agents, away from your own machine | [Windows 365 for Agents](#microsoft-computer-use) |
| A security boundary for code you do not trust | A virtual machine. vink is not one |
| To play a game in local split screen | [Nucleus Co-op](#nucleus-co-op) |
| To manage a large set of mods | [Mod Organizer 2](#mod-organizer-2-and-usvfs) |
| Tests that read the objects inside your Unity or Unreal game | [GameDriver](#gamedriver) |
| Bug context captured inside your Unity game, also in production | [GamePilot](#gamepilot) |
| AI testers that learn your game, locally or hosted | [Obvra](#obvra) or [modl.ai](#modlai) |
| To run a GPU app or an offline game in the background, compare two copies, and get logs, crash data and FPS from one local tool | vink, if its [limits](#where-vink-is-weak) fit |

## Where vink is weak

- **Windows edition.** It needs Windows 11 Pro, Enterprise or Education. Home cannot host Child Sessions. Only Windows 11 Pro has been tried.
- **Setup.** The first setup needs administrator approval and a restart. vink signs in with your Windows password. Accounts that only have a PIN, or no password, are untested and will probably not sign in automatically.
- **Unsigned binaries.** Microsoft Defender has blocked vink twice that we know of. See [Microsoft Defender blocks vink](../README.md#microsoft-defender-blocks-vink).
- **Few tests on other machines.** [COMPATIBILITY.md](../COMPATIBILITY.md) lists one PC, the maintainer's, and two apps.
- **No anti-cheat games.** They may refuse to run in a remote session, and anti-cheat systems treat the optional DLL (`vink_shim.dll`) as tampering.
- **Not a sandbox.** Apps run as your Windows account, with your files, network and credentials. See [SECURITY.md](../SECURITY.md).
- **One session.** Windows allows one Child Session, so every app shares it, along with the GPU and its memory.
- **Copies are only partly separate.** They share the registry, so settings an app keeps there (Unity games do) are the same in every copy. 32-bit programs, and every program with the elevated agent, run the original `.exe`. The DLL does not work in 32-bit apps.
- **Young project.** The first commit is from December 2026, and it has one maintainer.
- **License.** vink is AGPL-3.0-or-later. Using it to test your app does not affect your app's license, but shipping a modified vink, or offering one as a service, means publishing your changes. The SDKs, profiles and examples are MIT.

## Side by side

The vink rows are checked against our code. **Everything else is documented by the vendor and not tested by us.**

### Running and controlling the app

| Tool | Where the app runs | How it is controlled | Two copies at once |
|---|---|---|---|
| **vink** | A Windows Child Session on your PC, using its GPU | CLI, MCP, Python and TypeScript. Keys, mouse, UI Automation, OCR, virtual gamepad without a driver | Yes. It hides copies from each other and can give each its own files, saved states and input |
| **Anode** | A Windows child session on your PC, using its GPU if you turn that on | CLI and MCP. Keys, mouse, UI Automation, optional virtual gamepad with a driver | Not found. Its docs say that single-instance apps are shared |
| **BgDesk** | A Windows child session, split into up to 12 areas | MCP. Keys, mouse, drag, a clipboard per agent | Yes for Chromium and Electron apps, each with its own data folder. Other single-instance apps: one area only |
| **Power Automate** | A child session, or a virtual desktop (preview) | Low-code flows | Not found. Some apps cannot run in both sessions |
| **UiPath** | A child session, or a virtual desktop | UiPath workflows | Not found |
| **Copilot Studio computer use** | A hosted browser, a pool of cloud PCs, or your own machine | Instructions in plain language | Several cloud PCs. On your own machine, runs wait in a queue |
| **HCU** | The desktop you are signed in to | MCP, CLI and Python. Accessibility tree, screenshots, keys and mouse | Not found |
| **Agent Workspace** | A separate Windows session with its own account | Agents such as Copilot Actions | Not found |
| **Cua Driver** | Your own session, behind your windows | CLI, MCP and SDKs | Not found |
| **Nucleus Co-op** | Your desktop, in split screen | People, each with a controller, keyboard or mouse | Yes, its main purpose. More than 800 games, by its own count |
| **Mod Organizer 2** | Your desktop | A person | Not found for games |
| **GameDriver** | Where your game runs, including consoles and XR | Tests that call its API inside the game | Not found |
| **GamePilot** | Where your game runs | Replays a captured session. MCP gives agents the context | Not found |
| **Obvra** | Your machines, or its cloud | An AI that learns from your recorded play | Yes, several game clients in parallel |
| **modl.ai** | Its service, from a build you upload | Tasks in plain language | Not found |

### Results, setup and cost

| Tool | Results and diagnosis | Permissions and setup | Change the app? | Price and license |
|---|---|---|---|---|
| **vink** | Screenshots, image diff, side-by-side comparison, the first build that fails, live view, logs and history per run, HTML report, JUnit. Crash exit code and last frame; optional minidump with module and offset. FPS, GPU and VRAM | Administrator once, restart, Windows password | No. Some options inject a DLL | Free, AGPL-3.0-or-later |
| **Anode** | Screenshots, control tree, command output, seat audio. Crash dumps and FPS reports not found | Administrator once. Windows password if you sign in with a PIN. Restart for the GPU option | No | Free, MIT. Optional business licence |
| **BgDesk** | Live view of every agent with a timeline, screenshots. Crash and performance data not found | Administrator once, Windows password, no restart | No | Free, MIT |
| **Power Automate** | Debugging in the flow designer. Crash and performance data not found | Administrator once, sign-in | No | [Premium: US$15 per user a month](https://www.microsoft.com/en-us/power-platform/products/power-automate/pricing), billed yearly |
| **UiPath** | Live preview. Crash and performance data not found | Administrator once for the child session | No | [Free Community plan; Basic from US$25 a month](https://www.uipath.com/pricing) |
| **Copilot Studio computer use** | Step log and screen preview. Crash and performance data not found | A Microsoft tenant. Your own machine needs Power Automate | No | Copilot Studio, plus [US$0.40 an hour per cloud PC](https://learn.microsoft.com/en-us/windows-365/agents/pricing-paygo-always-available) in the US |
| **HCU** | Screenshots and accessibility changes after each action | You build it yourself. Windows 10 or 11, macOS, Linux | No | Free, MIT |
| **Agent Workspace** | Not found for developers | Windows preview build. An administrator turns it on | Not found | Part of Windows |
| **Cua Driver** | Screenshots, window state, recordings. Crash and performance data not found | No administrator step found | No | Free, MIT |
| **Nucleus Co-op** | Not found | .NET and Visual C++ runtimes | A handler script for each game | Free, GPL-3.0 |
| **Mod Organizer 2** | Not found | No administrator rights for its file system | No | Free, GPL-3.0 |
| **GameDriver** | Checks on objects inside the game | Its agent in your build | **Yes** | Commercial. Amounts not found |
| **GamePilot** | Game state, input, network, logs, video and device data for each bug | Its SDK in your build | **Yes** (Unity) | Early access. Price not found |
| **Obvra** | Screenshots, step history, failure analysis. Minidumps not found | Its desktop client, or nothing local | No | [Free recorder. Desktop from US$44 a month](https://www.obvra.com/pricing). Managed cloud costs more |
| **modl.ai** | Bug reports with video, logs, severity and performance drops. Minidumps not found | Upload a build | No | By quote. Price not found |

## Background desktops

### Anode

[Repository](https://github.com/skulitom/Anode) · version 0.11.5, 2 December 2026 · MIT

Anode is one of the two closest tools to vink. It opens the same kind of Windows session, which it calls the *seat*, and lets Claude Code, Codex and other MCP clients work there.

Several things that vink does, Anode also documents:

- Running games on your real GPU at up to 60 FPS in the background session ([setup options](https://github.com/skulitom/Anode/blob/main/docs/USAGE.md)).
- Starting Steam games there [with the Steam client on your desktop](https://github.com/skulitom/Anode/blob/main/docs/USAGE.md#launch-a-steam-game-with-a-joystick).
- A virtual Xbox 360 controller. It needs the ViGEmBus driver, and HidHide to keep the controller away from your own desktop. vink needs no driver, but injects a DLL into the game instead.

Anode also has things that vink does not: turns for several agents that share the desktop, audio recording, display size and scaling changes while apps run, and Android emulators. You can install it with winget or Scoop.

We did not find these in its docs: separate files for each copy of an app, two copies with separate input, visual comparison of two builds, crash dumps, or FPS and VRAM reports. Its own comparison says that it has no OCR.

Anode shares some of vink's limits. It does not run on Windows Home, it is not a sandbox, its builds are unsigned, and its authors say that it is young and has few users.

**Choose Anode** for general desktop work by AI agents, if you want the MIT license, if several agents take turns, or if you do not want a DLL injected into your app.

### BgDesk

[Repository](https://github.com/enwong93-sketch/background-computer-use) · version 2.0.0, 17 October 2026 · MIT

BgDesk uses the same kind of Windows session, but divides one large screen into areas. Each agent gets its own, up to 12, with its own windows and clipboard. Many actions go straight to the window as messages, so agents work in parallel. The rest take turns with the real mouse and keyboard.

A local web page shows every agent live. You can take over an agent's area with your own mouse and keyboard, then hand it back. An agent can also ask you to step in. vink has a live view where you can take over an app and give it back, but no request for help and no separate area for each agent.

Its README says that game engines were not tested. We did not find a virtual gamepad, crash data, performance data or separate game files for each copy.

**Choose BgDesk** when several agents need to work in browsers, Electron apps and ordinary Windows programs at the same time.

### Power Automate picture-in-picture

[Documentation](https://learn.microsoft.com/en-us/power-automate/desktop-flows/run-desktop-flows-pip) · updated 25 February 2026 · commercial

Microsoft's own use of the same technology. Flows run in a child session, or in a virtual desktop (preview). The virtual desktop does not support physical mouse and keyboard input, screenshots or image-based actions. Picture-in-picture only works for attended runs, and the child session does not support Windows Home.

**Choose it** to automate business apps, above all if your company already uses Power Platform and needs support and central management.

### UiPath picture-in-picture

Documentation: [overview](https://docs.uipath.com/assistant/standalone/latest/user-guide/picture-in-picture), [child session](https://docs.uipath.com/assistant/standalone/latest/user-guide/pip-child-session), [virtual desktop](https://docs.uipath.com/assistant/standalone/latest/user-guide/pip-virtual-desktop), [comparison of both](https://docs.uipath.com/assistant/standalone/latest/user-guide/technology-comparison) · commercial

UiPath offers the same two choices. Hardware input and image-based automation only work in the child session. The virtual desktop starts faster and also runs on Windows Home.

**Choose it** if your team already builds automations in UiPath, or needs its management and support.

### Microsoft computer use

Microsoft has two separate products with similar names.

**Copilot Studio computer use** ([documentation](https://learn.microsoft.com/en-us/microsoft-copilot-studio/computer-use), [where it runs](https://learn.microsoft.com/en-us/microsoft-copilot-studio/configure-where-computer-use-runs), updated 13 November 2026) follows plain-language instructions on a Windows machine. That can be a hosted browser (preview), a pool of cloud PCs (preview) or your own machine. Microsoft recommends a dedicated machine. The cloud PCs come from [Windows 365 for Agents](https://learn.microsoft.com/en-us/windows-365/agents/introduction-windows-365-for-agents), which has its own [MCP server](https://learn.microsoft.com/en-us/microsoft-copilot-studio/mcp-windows-365-agents) and [resets each PC after use](https://learn.microsoft.com/en-us/windows-365/agents/agent-session-lifecycle). We found nothing about GPU models for these PCs.

**Hybrid Computer Use (HCU)** ([repository](https://github.com/microsoft/Hybrid-Computer-Use), version 1.0.1, 16 November 2026, MIT) is an open-source MCP server from Microsoft Research for Windows, macOS and Linux. It groups up to 64 actions in one call and refuses to act when the screen changed after the plan was made. It sends real input to the desktop you are signed in to, and its README recommends a dedicated desktop or a disposable virtual machine for untrusted tasks.

**Choose Windows 365 for Agents** for managed PCs that start clean. **Choose HCU** for an agent that has a whole desktop to itself.

### Agent Workspace

[Documentation](https://support.microsoft.com/en-us/windows/ai/ai-features/experimental-agentic-features) · last update noted on the page: 5 December 2025 · Windows preview

Windows runs the agent in a separate session, under its own account, with limited access to your files. That is a real boundary, which vink does not have. The page describes it as an early preview. We did not find a way for other developers to drive any app in it, or anything about GPU use.

**Choose it** when it is available to you and the boundary between the agent and your account matters most.

### Cua

[Repository](https://github.com/trycua/cua) · Cua Driver 0.73.7 · MIT, except Cua Spaces (FSL-1.1-MIT)

Cua Driver works in your own session on Windows, macOS and Linux, without moving your pointer or taking focus where the app allows it. It refuses the actions that it cannot do in the background. On Windows its [support table](https://cua.ai/docs/cua-driver/concepts/platform-support) covers Electron, Tauri, WPF, WinUI 3 and WebView2, and says that some background gestures in Chromium are refused or unproven. We found nothing about games.

The project also has an SDK for local virtual machines and containers, and Cua Spaces, an app that gives agents full desktops. Its Windows version is a preview.

**Choose it** for Windows Home, macOS or Linux, for ordinary apps that accept background input, or when you want a virtual machine for each agent.

## Several copies and separate files

### Nucleus Co-op

[Repository](https://github.com/SplitScreen-Me/splitscreenme-nucleus) · version 2.4.2, 23 August 2026 · GPL-3.0

Nucleus Co-op starts several copies of a game so that people can play together on one PC. It links the game files, deals with single-instance checks, sends each controller to its own window and connects the copies. [ProtoInput](https://github.com/Ilyaki/ProtoInput) (MIT), which it includes, redirects mice and keyboards with hooks inside the game.

vink's `--instance` and `--input shim` use the same general ideas, and Nucleus Co-op had them first, for many more games. Its release notes also warn about antivirus detections. We did not find background sessions, control by scripts or agents, screenshots or diagnosis.

**Choose it** to play. Its game handlers are also the better starting point for a game that vink cannot start twice.

### Mod Organizer 2 and USVFS

[Mod Organizer 2](https://github.com/ModOrganizer2/modorganizer/releases) 2.5.2, 4 August 2024 · [USVFS](https://github.com/ModOrganizer2/usvfs) 0.5.7.2, 1 June 2025 · GPL-3.0

USVFS shows a program files that are really somewhere else, without changing the original folder and without administrator rights. Mod Organizer 2 uses it to manage mods. vink's separate folders for each copy solve a similar problem. USVFS can be built for 32-bit apps, which vink's DLL does not support. Its README still calls it alpha, although Mod Organizer 2 has used it for years.

**Choose it** to install, order and combine mods. You can use both: vink tests the result.

## Game testing

### GameDriver

[Unity API](https://github.com/GameDriver-io/gdio.unity_api.doc) · [Unreal API](https://github.com/GameDriver-io/gdio.unreal_api.doc) · [MCP setup](https://kb.gamedriver.io/gamedriver-mcp-configuration) · [pricing](https://www2.gamedriver.io/en-us/pricing) · commercial

> Its website refused our automated requests. This section relies on its GitHub documentation and on search results for its own pages, so check it first.

GameDriver adds an agent to your Unity or Unreal game. Tests then find and check objects inside the game instead of reading pixels. It lists consoles and XR devices as well as PC. Its Test Assistant includes an MCP server.

**Choose it** if you own the source and want precise checks on game objects, or tests on consoles and headsets. vink is for what it cannot cover: a build without its agent, a mod for someone else's game, or a desktop app.

### GamePilot

[Website](https://www.gamepilot.ai/) · no version shown · commercial, early access

An SDK for Unity that records what happened around a bug: game state, input, network, logs, video and device data. It can replay the session to reproduce the bug and to check the fix, and gives the context to AI agents through MCP.

**Choose it** for Unity games, above all for bugs that happen on players' or testers' devices. vink only sees what happens on your PC, and cannot read the state inside the game.

### Obvra

[Website](https://obvra.com/) · [pricing](https://www.obvra.com/pricing) · no version shown · commercial

You play once while it records. Obvra turns that into a test that finds its targets on the screen, then runs it on later builds. It lists Unity, Unreal, Godot, GameMaker and RPG Maker, and can run several game clients at the same time, on your machines or in its cloud. We did not find whether its desktop client leaves your mouse and keyboard free.

**Choose it** if testers who do not write scripts need to create the tests, or if you want someone else to build and run them. With vink, you or your agent write the steps.

### modl.ai

[Website](https://modl.ai/) · no version shown · commercial

You upload a build and describe the tests in plain language. AI agents play it and report visual faults, missing assets, crashes and performance drops, with video and logs. It needs no SDK or plugin. The site says that it supports Android and desktop, that it works best with mobile games and games with clear menus, and that it does not yet fully support very fast games.

**Choose it** to test every build at scale without using your own machines, if you can upload your build to a service.

## What is, and is not, particular to vink

Running apps in a background Child Session is not unique: Anode, BgDesk, Power Automate and UiPath all do it. Nor are Steam support, a virtual gamepad, a live view with control, or several copies of a game.

What we did not find in any other single tool here is the combination: an external, local tool that runs two copies of an unmodified app or game in the background, keeps their files apart, gives each its own input, and compares their images, logs, crashes, FPS and VRAM. If you do not need that combination, one of the tools above may suit you better.
