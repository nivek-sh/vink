# Research: running several isolated sessions in parallel

> **Superseded in part (2026-12-10)** by [session-backends.md](session-backends.md). Option B does not work: Microsoft documents that *"a system can only have one active and connected child session at any given time"*, so a second account's Child Session gives no parallelism. Option E is no longer rejected: a D3D11 app on a hidden desktop kept rendering at 60 FPS and `PrintWindow` captured it; input would go through per-process hooks in the shim instead of `SendInput`.

Status: open. Nothing here is implemented yet. Claims marked **verify** have not been tested on a real machine and must be checked before any design depends on them.

## The limit today

vink runs everything in one Windows Child Session. Windows allows one Child Session per user session: `WTSGetChildSessionId` returns a single child for the calling session, and `ConnectToChildSession` connects to that one. So one Windows account gives one vink session, and every app in it shares:

- **input**: `SendInput` goes to the foreground window of the session, so two tests that type or click at the same time interfere;
- **the GPU and VRAM**: two heavy apps compete as they would on a normal desktop;
- **the user profile**: files, registry and credentials are the user's own.

Running tests in parallel needs either more sessions or a way to share one session safely.

## Options

| Option | Isolated input | Real GPU | Windows edition | Main cost | Status |
| --- | --- | --- | --- | --- | --- |
| A. Several apps in the one Child Session, input serialized | No (taken in turns) | Yes | Pro, Enterprise | Tests wait for each other during input | Possible now |
| B. Extra local accounts, each with its own Child Session | Yes | Yes (**verify**) | Pro, Enterprise | One logged-on session per account; setup per account | Experiment |
| C. Windows Server with Remote Desktop Services, one account per worker | Yes | Yes with a supported GPU configuration | Server | Server licence plus RDS CALs | Plausible |
| D. Hyper-V VMs with GPU partitioning | Yes | Partial, not supported on client editions | Pro, Enterprise | Boot time, guest licences, fragile drivers | Not recommended now |
| E. Extra desktops in one session (`CreateDesktop`) | No: input goes only to the active input desktop | **verify**: GPU apps on a non-visible desktop may not present frames | Any | Breaks the promise of not disturbing the user | Rejected |
| F. Patching the Remote Desktop service to allow concurrent sessions | Yes | Yes | Pro | Breaks the Windows licence terms | Rejected |

### A. Share one session, take turns for input

The cheapest step. Several apps already run side by side in one session; what breaks is simultaneous input. If the agent held a per-session input lock and focused the target window before each input request, several test runs could share one session: screenshots, OCR, UI Automation reads and process checks would run in parallel, and only `key`, `type`, `click`, `drag`, `scroll` and `ui_act` would wait their turn. UI Automation actions (`Invoke`, `SetValue`) do not need the foreground, so tests that use them could avoid the lock for most steps.

This gives throughput for many small apps, not isolation: tests still share files, the clipboard and the GPU.

### B. One Child Session per extra local account

Each account has its own parent session, so each can have its own Child Session. Client editions allow only one *active* interactive session at a time, but fast user switching keeps other accounts logged on in a disconnected state. The open questions:

1. Does a Child Session keep running, rendering with the GPU and accepting input, while its parent session is disconnected? (**verify**: this decides the whole option.)
2. How does vink start `vink host` in a disconnected session? A scheduled task "at log on" for each worker account is the likely route.
3. The agent's pipe name includes the user SID, so a controller in the main account cannot reach a worker's agent today. It would need a pipe with an ACL that grants the controlling user access, plus the same identity checks vink does now.
4. GPU memory: every session adds its own desktop composition cost.

If question 1 is yes, this is the best option for Windows Pro: real isolation of files and credentials as well as input.

### C. Windows Server and Remote Desktop Services

Windows Server allows many concurrent sessions. Beyond the two administrative sessions it needs the RDS role and Client Access Licences. GPU acceleration in RDS sessions is documented by Microsoft for supported configurations. Each worker account gets a normal RDP session, and vink's agent could run in it directly without a Child Session. This is the route for CI runners and a hosted service, not for a developer laptop.

### D. Virtual machines

A clean VM per test gives the strongest isolation, but GPU partitioning (GPU-PV) on client Hyper-V is not a supported configuration, boot takes tens of seconds, and every guest needs a Windows licence. Worth revisiting only if Microsoft ships a supported, scriptable sandbox with GPU access.

## Recommendation

1. **Now**: document the limit (done in Troubleshooting) and keep one session per account.
2. **Next**: option A, a per-session input lock in the agent, because it needs no new Windows features and helps every user.
3. **Experiment**: option B, question 1 first. Steps: create a second local account, enable Child Sessions for it, start `vink host` there with a scheduled task, switch back to the main account, and check from that account that the worker's Child Session still renders (screenshots change) and accepts input. Record GPU memory per session.
4. **Later, for CI or hosting**: option C, only once there is demand for parallel runs (see [Roadmap](../ROADMAP.md)).

## Sources

- [WTSEnableChildSessions](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsenablechildsessions), [WTSGetChildSessionId](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsgetchildsessionid)
- [Supported configurations for Remote Desktop Services, including GPU acceleration](https://learn.microsoft.com/en-us/windows-server/remote/remote-desktop-services/rds-supported-config)
- [License Remote Desktop Services with client access licenses](https://learn.microsoft.com/en-us/windows-server/remote/remote-desktop-services/rds-client-access-license)
- [SendInput](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput): input goes to the input desktop of the session.
