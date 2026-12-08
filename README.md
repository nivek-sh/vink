# vink

<img src="assets/vink.png" alt="vink logo" width="96">

**vink** runs and automates Windows desktop apps in the background. It opens a Windows Child Session with its own desktop, window focus, and keyboard and mouse input. An agent can launch an app, capture screenshots, and interact with it while you keep using your PC.

vink is designed for testing software, games, and mods. It uses the host GPU through Windows Remote Desktop Services and shares the host's resources and file system. Manage a session from PowerShell, the Windows notification area, or an MCP client.

## Compatibility

- This alpha targets **Windows 11 Pro x64**. Initial setup requires administrator privileges. Hardware acceleration requires a WDDM-compatible graphics driver.
- Windows 10 and other Windows editions are unverified. This alpha ships Windows x64 binaries only.
- vink includes profiles for Notepad and **SP Football Life 2027**. Graphics and input compatibility vary by app. When you run two games at once, they share GPU capacity and VRAM.

Microsoft documents the APIs and graphics support vink uses. [Windows Child Sessions](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsenablechildsessions) · [GPU acceleration in RDS](https://learn.microsoft.com/en-us/windows-server/remote/remote-desktop-services/rds-supported-config#support-for-graphics-processing-unit-gpu-acceleration)

## Installation

1. Download `vink-v<version>-windows-x64.zip` from [GitHub Releases](https://github.com/nivek-sh/vink/releases) and extract it to a permanent location, such as `C:\Tools\vink`. Keep `vink_shim.dll` and the `profiles` folder alongside `vink.exe`.
2. Open **PowerShell as administrator**, switch to that folder, and enable Child Sessions.

   ```powershell
   .\vink.exe setup
   ```

3. Open a regular **PowerShell** window in the same folder, register the agent to start automatically, and follow the prompt to save your credentials in Windows Credential Manager.

   ```powershell
   .\vink.exe autostart install
   .\vink.exe auth save
   ```

4. Restart Windows if `setup` just enabled the graphics policy. For apps that require administrator privileges, including some FL27 installations, register the agent again with `.\vink.exe autostart install --elevated` from an administrator PowerShell window.

The agent listens on `127.0.0.1` and accepts requests from local processes. Commands run through `exec` inherit the agent's privileges. Use elevated autostart only on a trusted machine when a test app requires it.

## Quick start

```powershell
.\vink.exe profiles
.\vink.exe up --profile notepad
.\vink.exe run --profile notepad
.\vink.exe type "Testing vink" --profile notepad
.\vink.exe screenshot --profile notepad --out frame.png
.\vink.exe preview show
.\vink.exe preview hide
.\vink.exe shutdown
```

`up` opens the session with its preview hidden. Use the vink icon in the Windows notification area to show it. Clicking **X** hides the preview and keeps the session running. `stop --profile notepad` closes the app, while `shutdown` also logs off the Child Session.

## Test Football Life 2027 or another app

Copy `profiles\fl27.toml` to `profiles\fl27.local.toml`. Set `launch_exe`, `working_dir`, and the log paths to match your installation. The profile starts the launcher and waits for the `FL_2027.exe` window.

```powershell
.\vink.exe run --profile fl27.local --up
.\vink.exe key Down Return --profile fl27.local
.\vink.exe screenshot --profile fl27.local --out fl27.png
.\vink.exe logs --profile fl27.local --tail 40
.\vink.exe stop --profile fl27.local
```

For another app, start with `profiles\notepad.toml`. vink looks for profiles in a `profiles` folder in the working directory or alongside the executable, and in `%APPDATA%\vink\profiles\`. You can also pass a TOML file path to `--profile`. Use `[[deploy]]` to copy test files and `[logs]` to list the logs you want to read.

`vink exec` runs shell commands inside the session and returns stdout, stderr, and the exit code. It uses PowerShell 7 when available and falls back to Windows PowerShell 5.1. Use `--shell cmd` to select Command Prompt.

## Connect an MCP client

Register `vink.exe mcp` as a local server over `stdio`. Adjust the configuration for your client and installation path.

```json
{
  "mcpServers": {
    "vink": {
      "command": "C:\\Tools\\vink\\vink.exe",
      "args": ["mcp"]
    }
  }
}
```

The client can start apps, capture screenshots, send keyboard and mouse input, run commands, and read logs. `vink_screenshot` returns the PNG directly to the MCP client.

## Build from source

Install stable Rust with the Windows MSVC toolchain and Visual Studio Build Tools with **Desktop development with C++** and the **Windows SDK**. Run these commands from an x64 Developer Command Prompt or Developer PowerShell.

```powershell
cargo test --workspace --locked
cargo build --workspace --release --locked
.\target\release\vink.exe --version
```

Cargo builds `target\release\vink.exe` and `target\release\vink_shim.dll`. GitHub Actions builds and publishes the Windows x64 ZIP when you push a tag that matches the Cargo version, such as `v0.1.0-alpha.1`.
