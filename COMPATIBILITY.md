# Compatibility

Which Windows setups and apps vink has been tried with. Results depend on the app, the GPU driver and the Windows build, so treat a row as "worked for someone", not a guarantee.

To add your result, run `vink doctor --report`, then open a [compatibility report](https://github.com/nivek-sh/vink/issues/new?template=compatibility.yml) and paste the output. The report includes your Windows build, GPU and check results, but no user names or paths.

## Windows

| Windows | Build | GPU | vink | Result |
|---|---|---|---|---|
| Windows 11 Pro x64 | 26300 | NVIDIA GeForce RTX 4060 Ti | 0.1.0-alpha.3, 0.1.0-alpha.4 | Works (maintainer's machine) |

Requirements, from `vink doctor`:

- Windows 11 Pro, Enterprise or Education. Home cannot host Child Sessions.
- Child Sessions enabled and the RDP hardware GPU policy set (`vink setup`).
- A WDDM GPU driver. Without one, apps render in software.

## Apps

| App | Profile | Shim (`hide_rdp`) | Result | Notes |
|---|---|---|---|---|
| Notepad (Windows 11) | `notepad` | off | Works | Used by the end-to-end test and the example scenario. Reopens the tabs of its last session, so press `Ctrl+N` before typing. |
| SP Football Life 2027 (with Sider) | `fl27` | on | Works | Starts through its launcher; needs the elevated agent on some installs (`vink init --elevated`, then `vink allow add fl27`). |

## Known not to work

- Games with kernel anti-cheat usually refuse to run in a remote session, with or without the shim. Do not use the shim with online games.
- See [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md#known-limitations) for other limitations.
