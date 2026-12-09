use anyhow::{Result, bail};

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum AutostartAction {
    Install,
    Remove,
    Status,
}

const ELEVATED_TASK_NAME: &str = "vink-child-agent";

fn startup_vbs_path() -> Result<std::path::PathBuf> {
    let appdata = std::env::var("APPDATA")
        .map_err(|_| anyhow::anyhow!("APPDATA environment variable not set"))?;
    Ok(std::path::PathBuf::from(appdata)
        .join(r"Microsoft\Windows\Start Menu\Programs\Startup")
        .join("vink-child-agent.vbs"))
}

fn elevated_vbs_path() -> Result<std::path::PathBuf> {
    let local_appdata = std::env::var("LOCALAPPDATA")
        .map_err(|_| anyhow::anyhow!("LOCALAPPDATA environment variable not set"))?;
    Ok(std::path::PathBuf::from(local_appdata)
        .join("vink")
        .join("vink-child-agent.vbs"))
}

fn current_windows_user_id() -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    let domain = std::env::var("USERDOMAIN")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_default();
    if !domain.is_empty() && !user.is_empty() {
        format!("{domain}\\{user}")
    } else {
        user
    }
}

fn write_hidden_launcher_vbs(path: &std::path::Path, port: u16) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let exe = std::env::current_exe()?;
    let exe_str = exe.to_string_lossy().replace('"', "\"\"");
    let vbs = format!(
        "Set sh = CreateObject(\"WScript.Shell\")\r\nsh.Run \"\"\"{exe_str}\"\" agent --only-child-session --port {port}\", 0, False\r\n"
    );
    std::fs::write(path, vbs)?;
    Ok(())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn is_elevated_task_installed() -> bool {
    std::process::Command::new("schtasks.exe")
        .args(["/Query", "/TN", ELEVATED_TASK_NAME])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn install_elevated_task(port: u16) -> Result<()> {
    let vbs_path = elevated_vbs_path()?;
    write_hidden_launcher_vbs(&vbs_path, port)?;

    let user_id = current_windows_user_id();
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n\
<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\r\n\
  <RegistrationInfo>\r\n\
    <Description>Starts vink-agent elevated inside Windows Child Sessions (exits immediately in main console session).</Description>\r\n\
  </RegistrationInfo>\r\n\
  <Triggers>\r\n\
    <LogonTrigger>\r\n\
      <Enabled>true</Enabled>\r\n\
      <UserId>{user}</UserId>\r\n\
    </LogonTrigger>\r\n\
  </Triggers>\r\n\
  <Principals>\r\n\
    <Principal id=\"Author\">\r\n\
      <UserId>{user}</UserId>\r\n\
      <LogonType>InteractiveToken</LogonType>\r\n\
      <RunLevel>HighestAvailable</RunLevel>\r\n\
    </Principal>\r\n\
  </Principals>\r\n\
  <Settings>\r\n\
    <MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>\r\n\
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\r\n\
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\r\n\
    <AllowHardTerminate>true</AllowHardTerminate>\r\n\
    <StartWhenAvailable>false</StartWhenAvailable>\r\n\
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>\r\n\
    <AllowStartOnDemand>true</AllowStartOnDemand>\r\n\
    <Enabled>true</Enabled>\r\n\
    <Hidden>true</Hidden>\r\n\
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\r\n\
    <Priority>7</Priority>\r\n\
  </Settings>\r\n\
  <Actions Context=\"Author\">\r\n\
    <Exec>\r\n\
      <Command>wscript.exe</Command>\r\n\
      <Arguments>//B &quot;{vbs}&quot;</Arguments>\r\n\
    </Exec>\r\n\
  </Actions>\r\n\
</Task>\r\n",
        user = xml_escape(&user_id),
        vbs = xml_escape(&vbs_path.display().to_string()),
    );

    let xml_path = vbs_path.with_extension("xml");
    let mut utf16_bytes = vec![0xFFu8, 0xFEu8];
    for u in xml.encode_utf16() {
        utf16_bytes.extend_from_slice(&u.to_le_bytes());
    }
    std::fs::write(&xml_path, &utf16_bytes)?;

    let out = std::process::Command::new("schtasks.exe")
        .args([
            "/Create",
            "/TN",
            ELEVATED_TASK_NAME,
            "/XML",
            &xml_path.display().to_string(),
            "/F",
        ])
        .output()?;
    let _ = std::fs::remove_file(&xml_path);

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        bail!(
            "Failed to register elevated Scheduled Task '{ELEVATED_TASK_NAME}'. Run this command once in an Administrator PowerShell.\nstdout: {stdout}\nstderr: {stderr}"
        );
    }

    if let Ok(non_elev_vbs) = startup_vbs_path()
        && non_elev_vbs.exists()
    {
        let _ = std::fs::remove_file(non_elev_vbs);
    }

    Ok(())
}

pub fn handle_autostart(action: AutostartAction, elevated: bool, port: u16) -> Result<()> {
    let vbs_path = startup_vbs_path()?;
    match action {
        AutostartAction::Install => {
            if elevated {
                install_elevated_task(port)?;
                println!(
                    "Installed ELEVATED Child Session autostart task ('{ELEVATED_TASK_NAME}') for user '{}'.\n(Exits immediately in your main console session; starts vink-agent elevated without UAC whenever a Child Session opens.)",
                    current_windows_user_id()
                );
            } else {
                write_hidden_launcher_vbs(&vbs_path, port)?;
                println!(
                    "Installed standard (non-elevated) Child Session autostart launcher:\n  {}\n(Tip: for UAC/Admin apps like FL 2027, run `vink autostart install --elevated` once as Administrator.)",
                    vbs_path.display()
                );
            }
        }
        AutostartAction::Remove => {
            let mut removed = false;
            if vbs_path.exists() {
                std::fs::remove_file(&vbs_path)?;
                println!("Removed Startup launcher: {}", vbs_path.display());
                removed = true;
            }
            if is_elevated_task_installed() {
                let _ = std::process::Command::new("schtasks.exe")
                    .args(["/Delete", "/TN", ELEVATED_TASK_NAME, "/F"])
                    .output();
                println!("Removed elevated Scheduled Task: {ELEVATED_TASK_NAME}");
                removed = true;
            }
            if let Ok(evbs) = elevated_vbs_path()
                && evbs.exists()
            {
                let _ = std::fs::remove_file(evbs);
            }
            if !removed {
                println!("No autostart launcher or Scheduled Task was installed.");
            }
        }
        AutostartAction::Status => {
            println!(
                "{}",
                serde_json::json!({
                    "elevated_task_installed": is_elevated_task_installed(),
                    "elevated_task_name": ELEVATED_TASK_NAME,
                    "startup_vbs_installed": vbs_path.exists(),
                    "startup_vbs_path": vbs_path.display().to_string(),
                })
            );
        }
    }
    Ok(())
}
