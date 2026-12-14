# Security

vink automates apps in a Windows Child Session. It is a **test tool, not a sandbox**: the Child Session runs as your Windows account and shares your files, network, and credentials. Treat anything you run with vink as code you trust.

## Reporting a vulnerability

Report vulnerabilities privately through [GitHub security advisories](https://github.com/nivek-sh/vink/security/advisories/new). Please do not open a public issue.

## What vink protects

| Asset | Protection |
|---|---|
| The agent's request channel | A named pipe, `\\.\pipe\vink\<your SID>\<port>`, whose DACL admits only your account and SYSTEM. Its mandatory label rejects low-integrity writers such as browser sandboxes. Clients connect at identification level and refuse a pipe served by another account. The agent creates the first pipe instance exclusively and always keeps one open, so another process cannot take over the name while the agent runs. |
| Elevated autostart | The Scheduled Task runs `vinkw.exe` from `%ProgramFiles%\vink`, which only administrators can change. System tools are started from `System32` by full path. |
| An elevated agent reachable by standard processes | `exec` is off unless an administrator registered it with `--allow-exec`. Launches are limited to executables an administrator allowed, only while their SHA-256 matches, only with the arguments recorded when they were allowed (none for an executable, the profile's for a profile), and only from the executable's folder or the profile's working folder. The allow list lives in `%ProgramFiles%\vink`, and `vink allow` changes it only with administrator approval. The executable stays open without write or delete sharing from the hash check until the process exists. Screenshots come back in the answer; the agent never writes a file for a client. The shim is loaded only from `%ProgramFiles%\vink`. Apps start with your standard rights, unless the request asks to keep administrator rights (`elevated = true` in the profile). An instance's own folders are kept where you can write without administrator rights, so the agent only separates folders you can already change without them. With `--admin-clients-only`, the pipe admits only elevated administrators instead. |
| The history of an elevated agent's runs | Records, dumps and images are in `%ProgramFiles%\vink\history\<your SID>`, which only administrators can change and your account can read. Requests never say where to write: the folder is fixed and file names come from run ids the agent makes. Values of environment variables are never written, only their names. |
| Apps on your main desktop | The agent only finds, stops and reports on processes in its own Child Session, and refuses a PID from another session. |
| Your Windows password | Stored in Windows Credential Manager as a generic credential, encrypted at rest with DPAPI. vink wipes its in-memory copies after handing the password to the RDP control. Run `vink auth clear` to have Windows prompt at each session start instead (Windows Hello works if your account uses it). |
| Updates | `vink update` and `install.ps1` require a valid minisign signature of the checksums, made with the release key (`keys/minisign.pub`), and then verify the archive's SHA-256, before they replace any file. `install.ps1` cannot check itself: the README says how to verify it first. A build without an embedded key only checks the SHA-256 in `vink update`. Releases carry GitHub build provenance; verify a download with `gh attestation verify vink-<tag>-windows-x64.zip --repo nivek-sh/vink`. |

## What vink does not protect against

- **Processes running as you.** Any process in your account can open the agent pipe and launch apps, send input, read screenshots, or run `exec` (on a non-elevated agent). This matches what such a process could already do on your desktop.
- **Reading the history of runs.** Processes running as you can read it, and ask the agent to delete it. With `--admin-clients-only` they cannot ask the agent, but still can read the files. It holds command lines, and dumps hold memory of the app: do not pass secrets in arguments, and set `VINK_HISTORY_KEEP=none` or `VINK_HISTORY=off` if it should not be kept.
- **Reading the saved password.** DPAPI protects the credential from other accounts and from offline disk access, not from your own processes: any program running as you can read it in clear text with `CredReadW`. With a Microsoft account this is your account password. If that matters to you, run `vink auth clear` and type the password when the session starts, or use a local account for vink.
- **Elevated apps you allow.** An allowed app runs elevated. If it lives in a folder you can write to, a process running as you can plant DLLs or files the app loads. The SHA-256 pin covers only the executable itself.
- **Input into elevated windows.** An elevated agent sends keyboard and mouse input for standard clients. If an app that runs elevated (`elevated = true`) can open a shell or a file dialog, that input can reach it.
- **The shim.** `vink_shim.dll` is injected only when you ask for it (`hide_rdp = true` in a profile, `vink launch --hide-rdp`, or `hide_rdp` in the `vink_launch` MCP tool), or for `--gamepad` and `--instance`. With `hide_rdp` it hides that the session is remote; with `--instance` it hides the app's other copies, and changes which files the app uses in the instance's own folders. Anti-cheat systems and some antivirus products treat this as tampering. Do not use it with online games or software whose terms forbid it.
- **Other accounts with administrator rights**, and anyone with physical access to an unlocked machine.

## Hardening checklist

1. Prefer the standard (non-elevated) autostart. Use `--elevated` only for apps that require it.
2. With `--elevated`, allow specific apps (`vink allow add <profile or exe>`) instead of enabling `--allow-exec`, or use `--admin-clients-only` and run your MCP client elevated. Try `run_as_invoker = true` before deciding an app needs the elevated agent.
3. Keep `hide_rdp = false` in profiles for apps that work without the shim.
4. Run `vink doctor` after installing or updating to check autostart, the elevated copy, and credentials.
