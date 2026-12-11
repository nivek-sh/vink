# How vink compares with alternatives

This page compares **vink** with other tools that run Windows apps out of the way, drive their UI, run multiple copies, or automate game testing.

**Evidence and limits of this comparison**

- **None of the alternatives listed here have been tested by us.** Every statement about an alternative comes from its public primary documentation, source repository, or release notes as read on **2026-12-11** (versions and dates are noted per tool).
- Claims about **vink** reflect the current repository state (`v0.1.0-alpha.15` releases plus changes merged to `main` through commit `a84ef80`, including `vink compare`, `vink view`, `vink state`, and `--input shim`). Planned features are excluded.
- Where public primary documentation did not state whether a tool supports a capability, this page writes **not found** instead of guessing "no".
- Where an alternative is a better fit than vink, this page says so directly.

---

## Where vink is weak today

Before looking at other tools, here are vink's current weaknesses:

- **Windows edition:** Child Sessions require Windows 11 Pro, Enterprise, or Education. Windows Home cannot host Child Sessions ([COMPATIBILITY.md](../COMPATIBILITY.md)).
- **Setup friction:** First-time setup needs administrator approval (`vink init` / `vink setup`), a reboot for hardware GPU acceleration in Remote Desktop sessions, and a Windows account password stored in Windows Credential Manager (PIN-only Windows Hello and passwordless Entra ID accounts are untested and likely fail; see [TROUBLESHOOTING.md](TROUBLESHOOTING.md#known-limitations)).
- **Unsigned binaries and Defender blocks:** Alpha releases have no Authenticode code signature yet. Microsoft Defender has quarantined `vink.exe` as `Behavior:Win32/Persistence.A!ml` after elevated autostart installation and `Trojan:Win32/Bearfoos.A!ml` during shim injection into a Steam DRM game ([README.md](../README.md#microsoft-defender-blocks-vink)).
- **Narrow test matrix:** [COMPATIBILITY.md](../COMPATIBILITY.md) currently lists one Windows 11 Pro machine (build 26300, RTX 4060 Ti) and two bundled profiles (Notepad and SP Football Life 2027). Broader hardware and app coverage is unverified.
- **No anti-cheat games:** Kernel anti-cheat systems usually refuse to run in remote sessions and treat DLL injection (`vink_shim.dll`) as tampering ([SECURITY.md](../SECURITY.md)).
- **Not a security sandbox:** The Child Session runs as your own Windows account and shares your files, network, and credentials ([SECURITY.md](../SECURITY.md)).
- **Instance and architecture limits:** Windows allows only one connected Child Session per PC. The shim (`vink_shim.dll`) is x64-only (32-bit processes are skipped). Separate copies still share `.exe` files and the Windows registry.
- **License:** vink itself is licensed under [AGPL-3.0-or-later](../LICENSE) (SDKs, profiles, and examples are MIT). Teams that want permissive terms for embedding the runtime itself may prefer an MIT-licensed tool.

---

## Quick overview of the whole job

Every row below except **vink** is **documented by the vendor (not tested by us)** as of 2026-12-11.

| Tool | Primary job | Run out of the way (Windows) | Control & AI interface | Run two copies | Inspect results | Crash & perf diagnostics | App integration needed | Price & license |
|---|---|---|---|---|---|---|---|---|
| **vink** (`0.1.0-alpha.15` + `main`) | Background GPU app/game test runner for devs & AI agents | Windows Child Session (host GPU via RDS, 1 session/PC) | CLI, MCP (`2026-07-28`), Python/TS SDK; keys, mouse, relative mouse, UIA, OCR, driverless XInput shim, per-app shim input | Yes (`--instance`, mutex/window hiding, copy-on-write file folders, named states, `vink compare`, `vink view`) | WGC/PrintWindow/GDI/DXGI screenshots, `diff`, `vink view`, per-run logs, `vink test` (JUnit) | In-agent mini-debugger (opt-in minidump + `module+offset` + last frame), `IsHungAppWindow`, DXGI ETW / WGC FPS, PDH GPU/VRAM (`vink health`, `vink bench`) | None (external); optional profile TOML; optional x64 shim | Free; AGPL-3.0-or-later (SDKs/profiles/examples: MIT) |
| **Anode** (`v0.11.5`, 2026-12-02) | Background Windows desktop for AI agents | Windows Child Session ("the Seat", 1/PC, agent leases) | MCP (41 `seat_*` tools), CLI, `.mcpb`; UIA (`seat_observe`, `seat_element`), mouse, keys, pen/touch, optional ViGEmBus + HidHide gamepad | Single seat; single-instance conflicts noted; per-copy file isolation not found | Screenshots, UIA text, window queries | Not found | None (external) | Free; MIT (optional paid Business license for procurement/triage) |
| **Power Automate for desktop (PiP)** | Attended Windows RPA | Child Session or Virtual Desktop (preview) | Low-code flow designer, UIA, simulate/hardware input (Child Session only), cloud triggers | Not found (single-instance app conflicts documented) | Flow run logs; screenshots not supported in Virtual Desktop preview | Not found | None (external) | Proprietary; Power Automate Premium $15/user/month for full attended RPA features |
| **UiPath PiP (Robot session)** | Attended enterprise RPA | Child Session or Virtual Desktop (`New Desktop`, works on Windows Home) | UiPath Studio/Assistant, UIA, Simulate/Windows Messages; Hardware Events & image automation in Child Session only | Not found | Studio/Orchestrator logs, live PiP preview | Not found | None (external) | Proprietary; free Community plan (1 Pro user, non-enterprise); paid plans from ~$25/mo and custom Enterprise |
| **Microsoft Copilot Studio Computer Use / Windows 365 for Agents** | Cloud & enterprise computer-using agents | Hosted Edge browser, Windows 365 Cloud PC pools, or BYOM via Power Automate | Vision + reasoning CUA tool in Copilot Studio; MCP inside Windows 365 Cloud PC | Pool of Cloud PCs (parallel VMs) | Session monitoring in Copilot Studio | Not found | None (external) | Proprietary; Copilot Credits + Windows 365 for Agents ($0.40/hr pay-as-you-go + $5/mo always-available, US reference) |
| **Microsoft Research HCU** (`microsoft/Hybrid-Computer-Use`) | Unified OS automation MCP server | Runs on current desktop (separate desktop not found) | MCP server combining shell/code, accessibility (Windows UIA, macOS AX, Linux AT-SPI2), and visual GUI | Not found | Accessibility trees, screenshots, command output | Not found | None (external) | Free; MIT |
| **Windows 11 Agent Workspace** | OS-level isolated session for AI agents | Separate Windows session under a dedicated non-admin agent account (Insider preview) | Packaged MSIX MCP connectors registered with ODR; no public third-party GUI/GPU API found | One workspace per agent (documented) | User can view and take over agent session | Not found | Packaged MSIX MCP connector | Included in Windows 11 Insider preview; proprietary |
| **Cua** (`trycua/cua`) | Cross-OS computer-use agent infrastructure | Local background `cua-driver` (Windows UIA + `PostMessage`) or QEMU/Docker/Lume VMs | Python/TS/Rust SDKs, `cua` daemon, UIA + `PostMessage` + synthetic cursor overlay | Multiple VMs or Cua Spaces (2 Free, 5 Pro/Teams) | Screenshots, accessibility trees | Not found | None (external) | Core SDK/driver/Lume: MIT; Cua Spaces: FSL-1.1-MIT; hosted tiers Free / Pro / Teams |
| **Nucleus Co-op** (`v2.4.x`, 2025) + **ProtoInput** | Local split-screen multiplayer for PC games | Foreground split-screen windows on user desktop (not hidden/background) | Human peripherals (multiple keyboards, mice, controllers) via ProtoInput hooks; no AI/CLI/MCP found | Yes: core job (800+ community handlers, symlinks, mutexes, fake focus, LAN/Steam emulators) | Live split-screen windows only; no screenshot/test runner found | Not found | Per-game community handler script | Free; GPL-3.0 |
| **Mod Organizer 2** (`v2.5.2`, 2024; `v2.5.3` beta) / **USVFS** | Non-destructive mod manager & virtual filesystem | Launches on user desktop (no separate desktop) | Manual GUI / CLI launch; no UI automation or AI interface | Multiple MO2 instances via `--multiple` and separate mod profiles | Mod conflict view and game launch; no capture or assertions found | Not found | Per-game MO2 plugin (USVFS itself is generic Win32 API hooking) | Free; GPL-3.0 |
| **GameDriver** | Engine-level automated game & XR testing | Runs Editor, standalone builds, or target devices; separate desktop not found | C#/NUnit scripts, `HierarchyPath` queries, Test Assistant with embedded MCP server (`--mcp`), input recorder | Multi-device / CI runner nodes | Engine object/property assertions, logs, CI reports | Not found (focuses on test automation, not crash dumps) | **Yes:** engine agent plugin required (Unity, Unreal, Godot) | Proprietary; commercial project-based / node licenses (14-day trial) |
| **GamePilot** (`gamepilot.ai`) | Runtime bug context & AI fix verification for games | Not found | Unity SDK + MCP server for AI coding agents | Not found | Captured game state, player actions, network activity | Bug reproduction context (crash dumps/VRAM not found) | **Yes:** Unity SDK integration required | Proprietary; Early Access (no public pricing) |
| **Obvra** (`obvra.com`) | Visual AI game testing & automated playtesting | Obvra Desktop (local) or Obvra Cloud | Visual AI agent trained from recorded gameplay; API access | Parallel runs across local and hosted clients | Screenshots, action traces, AI visual analysis | Bug reproduction; minidumps/VRAM not found | None (visual, engine-agnostic) | Proprietary; Free Capture tier; paid Desktop/Cloud plans (reported from ~$44/mo) |
| **modl.ai** (`modl:test`) | Cloud AI bot QA for game studios | Cloud-hosted test runners | Autonomous AI bots guided by plain-language goals; CI/CD API | Scalable cloud bot runs | Video recordings, issue logs, visual/logic anomaly reports | Crash detection and performance telemetry | Optional Unity/Unreal plugins; engine-agnostic workflows documented | Proprietary; B2B quote-based enterprise pricing |

---

## Detailed comparisons

### 1. Background Windows desktops for AI agents and RPA

#### Anode (`skulitom/Anode`)
*Read on 2026-12-11 from [github.com/skulitom/Anode](https://github.com/skulitom/Anode) and [GitHub Releases](https://github.com/skulitom/Anode/releases) (latest found: `v0.11.5`, released 2026-12-02). Not tested by us.*

Anode is vink's closest direct peer. Both tools open a Windows Child Session ("the Seat" in Anode) and expose an MCP server and CLI so coding agents like Claude Code or Codex can drive Windows desktop apps without taking over the main desktop.

- **What Anode documents:** 41 `seat_*` MCP tools including `seat_lease` (turns between agents), `seat_run`, `seat_windows`, `seat_observe` (UI Automation control listing), `seat_element` (UIA actions), `seat_wait`, `seat_screenshot`, pen and touch simulation, and optional virtual Xbox 360 gamepad input via ViGEmBus plus HidHide. Distributed with checksums and `.mcpb` bundles. No telemetry. Requires Windows 10/11 Pro, Enterprise, Education, or Server (no Home) and shares your user account and files (not a security sandbox).
- **License & price:** MIT License (free for commercial use). An optional paid "Anode Business licence" on Gumroad adds invoicing and `[business]` issue triage without changing the MIT code.
- **Differences from vink:**
  - Anode uses **MIT**, supports **pen/touch simulation**, ships **`.mcpb` bundles**, and coordinates multiple agents taking turns with explicit session leases.
  - vink focuses more heavily on **games, mods, and build verification**: driverless per-process XInput hooking (no ViGEmBus/HidHide kernel drivers), `--input shim` for driving multiple apps at once without focus contention, `--instance` copy-on-write file redirection and named saved states (`vink state`), Steam desktop bridge (`--steam`), side-by-side `vink compare` and live `vink view`, opt-in crash forensics (minidump + `module+offset` + pre-crash frame), and DXGI ETW / PDH FPS and VRAM benchmarks (`vink health`, `vink bench`).
- **When Anode is the better choice:** When you want an MIT-licensed background Windows desktop for general desktop/GUI automation, need pen or touch input, want `.mcpb` packaging, or prefer not to inject a custom DLL into target apps.

#### Power Automate for desktop — Picture-in-Picture (PiP)
*Read on 2026-12-11 from [Run a desktop flow in picture-in-picture](https://learn.microsoft.com/en-us/power-automate/desktop-flows/run-desktop-flows-pip) and [Power Automate pricing](https://www.microsoft.com/en-us/power-platform/products/power-automate/pricing). Not tested by us.*

- **What Microsoft documents:** Runs attended desktop flows in a separate window using either **Child session** (Windows 10/11 Pro/Enterprise or Windows Server 2016/2019/2022) or **Virtual desktop (Preview)**. Requires administrator rights once to enable PiP (`PAD.ChildSession.Installer.Host.exe` or MSI switch) and local logon/network-access user rights. In Virtual Desktop preview mode, physical mouse/keyboard input, screenshots, and image-based actions are not supported. PIN sign-in only works on first initialization, and single-instance apps (such as Office) can conflict across sessions.
- **License & price:** Proprietary. Full attended desktop automation with cloud triggers and enterprise management requires Power Automate Premium ($15/user/month billed annually).
- **When Power Automate PiP is the better choice:** When your team already uses Microsoft 365 / Power Platform, wants a Microsoft-signed low-code RPA tool with enterprise governance, and is automating business apps rather than testing GPU games or driving apps from coding agents.

#### UiPath Picture-in-Picture (Robot session)
*Read on 2026-12-11 from [UiPath Robot Picture in Picture](https://docs.uipath.com/robot/other/latest/user-guide/robot-picture-in-picture), [PiP - Child Session](https://docs.uipath.com/assistant/other/latest/user-guide/assistant-pip-child-session), [PiP - Virtual Desktop](https://docs.uipath.com/assistant/other/latest/user-guide/assistant-pip-virtual-desktop), and [UiPath pricing](https://www.uipath.com/pricing). Not tested by us.*

- **What UiPath documents:** Supports two PiP backends: **Child Session** (Windows Pro/Enterprise; supports Hardware Events and Image-Based Automation) and **Virtual Desktop** (`New Desktop`, same Windows session, no re-authentication, supports **Windows 8/10/11 including Home**, faster startup — but does **not** support Hardware Events or Image-Based Automation, and preview only displays the primary monitor). Requires admin rights once to enable (`ENABLE_PIP=1` or `UiRobot.exe PiP --Enable`). ARM is not supported.
- **License & price:** Proprietary. Free Community plan for individuals/small non-enterprise use (includes 1 Pro user, 1 Plus user, 1 Unattended Robot); paid plans start around $25/month and scale to custom Enterprise licensing.
- **When UiPath PiP is the better choice:** For enterprise RPA workflows, teams already invested in UiPath Studio/Orchestrator, or Windows Home users who only need `Simulate` / `Windows Messages` automation on a virtual desktop.

#### Microsoft Computer Use (Copilot Studio & Windows 365 for Agents) and Microsoft Research HCU
*Read on 2026-12-11 from [Copilot Studio computer use](https://learn.microsoft.com/en-us/microsoft-copilot-studio/computer-use), [Configure where computer use runs](https://learn.microsoft.com/en-us/microsoft-copilot-studio/configure-where-computer-use-runs), [Windows 365 for Agents](https://learn.microsoft.com/en-us/windows-365/agents/introduction-windows-365-for-agents), [Windows 365 for Agents pricing](https://learn.microsoft.com/en-us/windows-365/agents/pricing-paygo-always-available), and [microsoft/Hybrid-Computer-Use](https://github.com/microsoft/Hybrid-Computer-Use). Not tested by us.*

Microsoft has two distinct offerings in this area:

1. **Copilot Studio Computer Use + Windows 365 for Agents (commercial cloud):** Runs vision-driven computer-use agents either in a Microsoft-hosted Edge browser, in managed **Windows 365 Cloud PC pools** (Entra-joined, Intune-governed VMs checked out per task and reset on check-in, with MCP tools inside the Cloud PC), or on bring-your-own machines via Power Automate. Pricing uses Copilot Credits plus Cloud PC compute (documented US reference: $0.40/hour pay-as-you-go rounded up to the hour, plus $5/month per always-available Cloud PC). Dedicated GPU SKUs for agent Cloud PC pools were **not found** in the documented specs.
2. **Microsoft Research Hybrid Computer Use (HCU, `microsoft/Hybrid-Computer-Use`):** An open-source (**MIT**) MCP server for Windows, macOS, and Linux that unifies programmatic (shell/code), semantic (Windows UIA, macOS AX, Linux AT-SPI2), and visual (screenshots/input) channels for coding agents. It does not document a separate Windows desktop/Child Session, virtual gamepad, or GPU/crash diagnostics.

- **When Microsoft's offerings are the better choice:** Choose Copilot Studio + Windows 365 for Agents when an enterprise needs cloud-hosted, Intune-managed Windows VMs that reset cleanly after every task and do not need local GPU rendering. Choose Microsoft Research HCU when you want an MIT-licensed, cross-platform MCP server operating directly on a desktop without Child Session setup.

#### Windows 11 Agent Workspace
*Read on 2026-12-11 from [Experimental agentic features](https://support.microsoft.com/en-us/windows/ai/ai-features/experimental-agentic-features) and [Agent identity](https://learn.microsoft.com/en-us/windows/security/application-security/agent-identity). Not tested by us.*

- **What Microsoft documents:** An experimental Windows 11 Insider preview feature that runs AI agents (such as Copilot Actions) in a separate Windows session under a dedicated non-admin agent account ("lighter than a full virtual machine"). Users can watch or take over the session, and file access is scoped rather than inheriting the user's full account privileges. Third-party integration currently targets packaged MSIX MCP connectors registered through Windows' on-device registry; no public third-party GUI or GPU automation API was found, and GPU acceleration inside Agent Workspace was not found in public docs.
- **License & price:** Included with Windows 11 (currently Insider preview, opt-in by administrator).
- **When Agent Workspace is the better choice:** Once generally available and open to third-party developers, its dedicated non-admin agent account gives a real security boundary that vink's same-user Child Session cannot provide. Today, it cannot replace vink for local testing of arbitrary apps or games.

#### Cua (`trycua/cua` / `cua.ai`)
*Read on 2026-12-11 from [github.com/trycua/cua](https://github.com/trycua/cua), [GitHub Releases](https://github.com/trycua/cua/releases), and [cua.ai](https://cua.ai). Not tested by us.*

- **What Cua documents:** Cross-OS (Windows, macOS, Linux) computer-use infrastructure with Python, TypeScript, Swift, and Kotlin SDKs. On Windows, `cua-driver` (Rust) automates native apps in the background using UI Automation, MSAA, and `PostMessage` with a transparent synthetic cursor overlay so it does not steal the user's focus or cursor. For full isolation, Cua also provides QEMU/Docker sandboxes (`qemu-docker`), `Lume` (macOS/Linux VMs), and hosted Cua Spaces. Releases include signed catalogs, SBOMs, and SHA-256 checksums. Native Windows GPU acceleration inside its QEMU VMs was **not found** in the docs, and repository issues note edge cases with `PostMessage` on certain Chromium/Electron/XAML apps.
- **License & price:** Core SDKs, `cua-driver`, and `Lume` are **MIT** (certain optional extensions carry AGPL notices for redistribution/hosting). Cua Spaces is source-available under **FSL-1.1-MIT** (converts to MIT after two years), with a Free tier and paid Pro/Teams plans.
- **When Cua is the better choice:** When you need cross-platform (macOS, Linux, and Windows) agent automation, full VM isolation via Docker/QEMU or Lume, MIT-licensed core SDKs, or signed release artifacts without requiring Windows Pro Child Sessions.

---

### 2. Multi-instance and virtual filesystem tools for Windows games

#### Nucleus Co-op + ProtoInput
*Read on 2026-12-11 from [SplitScreen-Me/splitscreenme-nucleus](https://github.com/SplitScreen-Me/splitscreenme-nucleus), [GitHub Releases](https://github.com/SplitScreen-Me/splitscreenme-nucleus/releases) (`v2.4.x`, September 2025), and [Ilyaki/ProtoInput](https://github.com/Ilyaki/ProtoInput). Not tested by us.*

- **What Nucleus Co-op documents:** Launches multiple instances of a single Windows PC game for local split-screen play across 800+ games using community handler scripts. Uses symlinks for per-instance files, handles single-instance mutexes, manages window positioning/borders, integrates LAN/Steam emulators (e.g., Goldberg), and uses **ProtoInput** to hook Windows input and focus APIs so multiple mice, keyboards, and controllers drive separate game windows at the same time. Notably, its GitHub release ZIPs are password-protected (`nucleus`) to avoid Defender/browser false positives on its hook DLLs.
- **License & price:** Free; **GPL-3.0**.
- **What is not found / out of scope:** Background Child Session execution, CLI/MCP automation for AI agents, screenshots/OCR/visual diff, and crash or FPS/VRAM diagnostics.
- **When Nucleus Co-op is the better choice:** Whenever the goal is human local split-screen co-op across an existing library of 800+ PC games, or when you need a mature, battle-tested handler catalog for multi-instance multiplayer on the foreground desktop.

#### Mod Organizer 2 (MO2) and USVFS
*Read on 2026-12-11 from [ModOrganizer2/modorganizer](https://github.com/ModOrganizer2/modorganizer/releases) (`v2.5.2`, August 2024; `v2.5.3` beta, 2025) and [ModOrganizer2/usvfs](https://github.com/ModOrganizer2/usvfs). Not tested by us.*

- **What MO2 / USVFS documents:** USVFS is a user-space virtual filesystem library that uses Windows API hooking to overlay mod directories onto a game folder on the fly without administrator rights and without modifying the game installation. Files virtually unlinked or overlaid are visible only to the launched process tree and disappear when it exits. MO2 wraps USVFS with profile management, conflict resolution, and support for multiple MO2 instances (`--multiple`). Unlike vink's x64-only shim, USVFS has long-standing support for both 32-bit and 64-bit game mod ecosystems.
- **License & price:** Free; **GPL-3.0**.
- **What is not found / out of scope:** Separate desktop/background execution, input automation, screenshots, MCP/AI control, and crash or GPU performance diagnostics.
- **When MO2 / USVFS is the better choice:** For managing large mod load orders, resolving file conflicts across hundreds of mods, or running 32-bit modded games where you only need virtualized mod files and do not need background automation.

---

### 3. Automated game testing and AI QA platforms

#### GameDriver
*Read on 2026-12-11 from [gamedriver.io](https://www.gamedriver.io), [gamedriver.io/pricing](https://gamedriver.io/pricing), [kb.gamedriver.io](https://kb.gamedriver.io), and [github.com/GameDriver-io](https://github.com/GameDriver-io). Not tested by us.*

- **What GameDriver documents:** Commercial test automation framework for Unity, Unreal Engine, and Godot across Windows, macOS, iOS, Android, consoles (PlayStation, Xbox, Nintendo Switch), and XR headsets. Requires adding the GameDriver agent plugin to the game build (e.g., `.unitypackage` / `GDIOAgent` in Unity, `Plugins/GameDriver` in Unreal). Tests query and manipulate internal engine objects, components, and properties using `HierarchyPath` (`HPath`) from C#/NUnit scripts, CI/CD pipelines, or the standalone **GameDriver Test Assistant**, which also ships an embedded **MCP server (`--mcp`)** for Claude Code and Claude Desktop.
- **License & price:** Proprietary commercial project-based and node/runner licenses (unlimited team contributors per licensed project; 14-day free trial; public price list not found).
- **Differences from vink:** Because GameDriver lives inside the engine, its tests can inspect exact scene graphs, object properties, and cross-platform builds (including consoles and mobile) without brittle pixel coordinates. However, it requires modifying/rebuilding the game with its plugin, so it cannot test third-party binaries, closed games, mods without source, or general Win32 desktop apps. Separate background desktop isolation and OS-level crash minidumps were not found.
- **When GameDriver is the better choice:** For Unity, Unreal, or Godot studios that own the game source, want deterministic scene-graph assertions, or need tests to run across consoles, mobile, and XR as well as PC.

#### GamePilot (`gamepilot.ai`)
*Read on 2026-12-11 from [gamepilot.ai](https://www.gamepilot.ai/). Not tested by us.*

- **What GamePilot documents:** A lightweight Unity SDK (currently in Early Access) that captures runtime context — game state, player actions, and network activity — when bugs occur, and exposes that context to AI coding agents over **MCP** so agents can reproduce issues and verify fixes without parsing raw logs manually.
- **License & price:** Proprietary; Early Access (apply on site; public pricing not found).
- **Differences from vink:** Deep in-engine state and network capture for Unity, rather than an OS-level runner for arbitrary Windows executables, multi-copy comparison, or desktop apps. Support for non-Unity engines, local background sessions, and minidump/VRAM telemetry was not found.
- **When GamePilot is the better choice:** For Unity teams looking for automatic in-engine state and network capture fed directly into AI debugging agents via MCP.

#### Obvra (`obvra.com`)
*Read on 2026-12-11 from [obvra.com](https://obvra.com/). Not tested by us.*

- **What Obvra documents:** Visual AI game testing and automated playtesting platform that learns from recorded gameplay to run repeatable regression tests and bug reproduction across engines (Unity, Unreal, Godot, GameMaker, custom, web, Android emulators) without engine SDK hooks. Offers **Obvra Desktop** (local Windows execution) and **Obvra Cloud** (managed parallel execution) plus API access.
- **License & price:** Proprietary SaaS. Free "Obvra Capture" tier for recording/analysis; paid Desktop and Cloud tiers unlock automated playback and parallel runners (third-party listings cite plans starting around $44/month; exact current pricing requires checking the portal).
- **Differences from vink:** Focuses on visual AI playtesting and cloud-managed regression runs with no engine integration. Low-level Windows diagnostics (minidumps, `module+offset`, DXGI ETW frametimes, per-process VRAM), copy-on-write instance folders, and open-source local CLI/MCP control were not found.
- **When Obvra is the better choice:** For QA teams that want a hosted or desktop visual-AI playtesting product without maintaining scripts, Child Sessions, or local test runners.

#### modl.ai (`modl:test`)
*Read on 2026-12-11 from [modl.ai](https://modl.ai/). Not tested by us.*

- **What modl.ai documents:** Enterprise AI QA platform (`modl:test`) where teams upload playable builds and configure test goals in plain language. Autonomous AI bots play the game in the cloud, reporting crashes, visual/logic anomalies, video recordings, logs, and performance telemetry, with CI/CD triggers. Supports Unity and Unreal plugins as well as engine-agnostic / API workflows.
- **License & price:** Proprietary B2B SaaS; demo-led custom studio pricing (public pricing not found).
- **Differences from vink:** Managed cloud bot farm for large-scale exploratory playtesting, rather than a free local developer workstation tool for fast edit-deploy-verify loops and side-by-side local build checks.
- **When modl.ai is the better choice:** For studios with B2B QA budgets that want autonomous exploratory playtesting bots running at scale in the cloud on every build.

---

## Summary: when vink makes sense (and when it does not)

**Use vink when** you are on Windows 11 Pro/Enterprise/Education, want a free local CLI + MCP tool that runs GPU-accelerated Windows apps or single-player/offline games in a background session while you keep working, need zero source-code changes in the app, and benefit from combining input automation (including driverless XInput and per-process shim input), per-instance copy-on-write folders, side-by-side comparison (`vink compare` / `vink view`), crash forensics, and FPS/VRAM measurement in one tool.

**Pick another tool instead when:**
- You need an **MIT license** for general desktop agent automation on a Windows Child Session → **Anode**.
- You need **cross-platform** (macOS/Linux/Windows) agent automation or **VM isolation** → **Cua** (or **Microsoft Research HCU** for a lightweight cross-OS MCP server).
- You need **Windows Home** support today for basic UI automation → **UiPath PiP (Virtual Desktop)** or **Cua Driver** (noting their input/rendering limits).
- You need **real security isolation** from your user account → a VM (**Cua**, Hyper-V/Sandbox) or cloud Cloud PCs (**Windows 365 for Agents**), or watch **Windows 11 Agent Workspace**.
- You own a **Unity, Unreal, or Godot** codebase and want scene-graph queries and console/mobile/XR coverage → **GameDriver** (or **GamePilot** for Unity runtime bug capture).
- You want **hosted cloud AI playtesting** without managing local machines → **Obvra** or **modl.ai**.
- You want **human local split-screen** or **large mod-order management** → **Nucleus Co-op** or **Mod Organizer 2 / USVFS**.
- You are testing an **online game with kernel anti-cheat** → do not use vink's shim (and expect remote sessions to be blocked); test on a dedicated physical machine instead.
