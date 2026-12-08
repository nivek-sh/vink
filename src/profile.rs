use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::protocol::DEFAULT_PORT;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub app: AppSection,
    #[serde(default)]
    pub session: SessionSection,
    #[serde(default)]
    pub capture: CaptureSection,
    #[serde(default)]
    pub logs: LogsSection,
    #[serde(default)]
    pub deploy: Vec<DeployEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSection {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub launch_exe: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub target_process: Option<String>,
    #[serde(default = "default_wait_timeout_ms")]
    pub wait_timeout_ms: u64,
    #[serde(default = "default_true")]
    pub hide_rdp: bool,
    #[serde(default)]
    pub run_as_invoker: bool,
    #[serde(default)]
    pub stop_processes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSection {
    #[serde(default = "default_width")]
    pub width: i32,
    #[serde(default = "default_height")]
    pub height: i32,
    #[serde(default = "default_true")]
    pub background: bool,
    #[serde(default)]
    pub audio: bool,
    #[serde(default)]
    pub clipboard: bool,
    #[serde(default)]
    pub port: Option<u16>,
}

impl Default for SessionSection {
    fn default() -> Self {
        Self {
            width: default_width(),
            height: default_height(),
            background: true,
            audio: false,
            clipboard: false,
            port: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureSection {
    #[serde(default = "default_true")]
    pub client_area: bool,
    #[serde(default)]
    pub max_width: Option<u32>,
}

impl Default for CaptureSection {
    fn default() -> Self {
        Self {
            client_area: true,
            max_width: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LogsSection {
    #[serde(default)]
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeployEntry {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProfileSummary {
    pub name: String,
    pub description: Option<String>,
    pub path: String,
    pub launch_exe: String,
    pub target_process: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeployReport {
    pub dry_run: bool,
    pub copied: Vec<String>,
    pub skipped: Vec<String>,
    pub bytes_copied: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct LogFileTail {
    pub path: String,
    pub exists: bool,
    pub size_bytes: u64,
    pub total_lines: usize,
    pub lines: Vec<String>,
}

fn default_true() -> bool {
    true
}

fn default_wait_timeout_ms() -> u64 {
    30_000
}

fn default_width() -> i32 {
    1280
}

fn default_height() -> i32 {
    720
}

impl Profile {
    pub fn effective_port(&self, cli_port: u16) -> u16 {
        if cli_port != DEFAULT_PORT {
            cli_port
        } else {
            self.session.port.unwrap_or(cli_port)
        }
    }

    pub fn processes_to_stop(&self) -> Vec<String> {
        if !self.app.stop_processes.is_empty() {
            return self.app.stop_processes.clone();
        }
        let mut procs = Vec::new();
        if let Some(tp) = &self.app.target_process {
            procs.push(tp.clone());
        }
        if let Some(fname) = Path::new(&self.app.launch_exe)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
        {
            if !procs.iter().any(|p| p.eq_ignore_ascii_case(&fname)) {
                procs.push(fname);
            }
        }
        procs
    }
}

/// `%APPDATA%\vink\profiles`, where users keep their own editable profiles.
pub fn user_profiles_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|appdata| PathBuf::from(appdata).join("vink").join("profiles"))
}

pub fn profile_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("profiles"));
    }

    // User profiles take precedence over the examples bundled with the install,
    // so `vink update` can refresh the bundled copies without hiding user edits.
    if let Some(dir) = user_profiles_dir() {
        dirs.push(dir);
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            dirs.push(exe_dir.join("profiles"));
            // Support running directly from target/release/vink.exe inside the repo.
            if let Some(repo_root) = exe_dir.parent().and_then(Path::parent) {
                dirs.push(repo_root.join("profiles"));
            }
        }
    }

    let mut deduped = Vec::new();
    for d in dirs {
        if !deduped.contains(&d) {
            deduped.push(d);
        }
    }
    deduped
}

pub fn resolve_profile_path(spec: &str) -> Result<PathBuf> {
    let direct = PathBuf::from(spec);
    if direct.is_file() {
        return Ok(direct);
    }

    let file_name = if spec.to_lowercase().ends_with(".toml") {
        spec.to_string()
    } else {
        format!("{spec}.toml")
    };

    let dirs = profile_search_dirs();
    for dir in &dirs {
        let candidate = dir.join(&file_name);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }

    let searched: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
    bail!(
        "Profile '{spec}' not found. Searched: {}",
        searched.join(", ")
    );
}

pub fn load_profile(spec: &str) -> Result<(PathBuf, Profile)> {
    let path = resolve_profile_path(spec)?;
    let content = fs::read_to_string(&path)
        .with_context(|| format!("Failed reading profile {}", path.display()))?;
    let profile: Profile = toml::from_str(&content)
        .with_context(|| format!("Failed parsing TOML profile {}", path.display()))?;
    Ok((path, profile))
}

pub fn list_profiles() -> Vec<ProfileSummary> {
    let mut results = Vec::new();
    let mut seen_names = Vec::new();

    for dir in profile_search_dirs() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("toml") {
                continue;
            }
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(prof) = toml::from_str::<Profile>(&content) else {
                continue;
            };
            let key = prof.app.name.to_lowercase();
            if seen_names.contains(&key) {
                continue;
            }
            seen_names.push(key);
            results.push(ProfileSummary {
                name: prof.app.name,
                description: prof.app.description,
                path: path.display().to_string(),
                launch_exe: prof.app.launch_exe,
                target_process: prof.app.target_process,
            });
        }
    }

    results.sort_by(|a, b| a.name.cmp(&b.name));
    results
}

fn file_needs_copy(src: &Path, dst: &Path, force: bool) -> Result<bool> {
    if force || !dst.exists() {
        return Ok(true);
    }
    let src_meta = fs::metadata(src)?;
    let dst_meta = fs::metadata(dst)?;
    if src_meta.len() != dst_meta.len() {
        return Ok(true);
    }
    match (src_meta.modified(), dst_meta.modified()) {
        (Ok(sm), Ok(dm)) => Ok(sm > dm),
        _ => Ok(true),
    }
}

fn copy_path_recursive(
    src: &Path,
    dst: &Path,
    force: bool,
    dry_run: bool,
    report: &mut DeployReport,
) -> Result<()> {
    if !src.exists() {
        bail!("Deploy source path does not exist: {}", src.display());
    }

    if src.is_dir() {
        if !dry_run {
            fs::create_dir_all(dst)
                .with_context(|| format!("Creating deploy destination dir {}", dst.display()))?;
        }
        for entry in fs::read_dir(src)
            .with_context(|| format!("Reading deploy source dir {}", src.display()))?
        {
            let entry = entry?;
            let child_src = entry.path();
            let child_dst = dst.join(entry.file_name());
            copy_path_recursive(&child_src, &child_dst, force, dry_run, report)?;
        }
        return Ok(());
    }

    let final_dst = if dst.is_dir() {
        let fname = src
            .file_name()
            .context("Deploy source file has no filename")?;
        dst.join(fname)
    } else {
        dst.to_path_buf()
    };

    if file_needs_copy(src, &final_dst, force)? {
        let len = fs::metadata(src)?.len();
        if !dry_run {
            if let Some(parent) = final_dst.parent() {
                if !parent.as_os_str().is_empty() {
                    fs::create_dir_all(parent)?;
                }
            }
            fs::copy(src, &final_dst).with_context(|| {
                format!(
                    "Failed copying {} -> {}",
                    src.display(),
                    final_dst.display()
                )
            })?;
        }
        report.copied.push(format!(
            "{} -> {}",
            src.display(),
            final_dst.display()
        ));
        report.bytes_copied += len;
    } else {
        report.skipped.push(final_dst.display().to_string());
    }
    Ok(())
}

pub fn run_deploy(profile: &Profile, force: bool, dry_run: bool) -> Result<DeployReport> {
    let mut report = DeployReport {
        dry_run,
        copied: Vec::new(),
        skipped: Vec::new(),
        bytes_copied: 0,
    };

    for entry in &profile.deploy {
        copy_path_recursive(
            Path::new(&entry.from),
            Path::new(&entry.to),
            force,
            dry_run,
            &mut report,
        )?;
    }

    Ok(report)
}

pub fn read_profile_logs(
    profile: &Profile,
    tail_lines: usize,
    filter_substring: Option<&str>,
) -> Vec<LogFileTail> {
    let filter_lower = filter_substring.map(|s| s.to_lowercase());
    let mut out = Vec::new();

    for path_str in &profile.logs.files {
        if let Some(ref f) = filter_lower {
            if !path_str.to_lowercase().contains(f) {
                continue;
            }
        }
        let path = Path::new(path_str);
        if !path.is_file() {
            out.push(LogFileTail {
                path: path_str.clone(),
                exists: false,
                size_bytes: 0,
                total_lines: 0,
                lines: Vec::new(),
            });
            continue;
        }

        let size_bytes = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let raw_bytes = fs::read(path).unwrap_or_default();
        let text = String::from_utf8_lossy(&raw_bytes);
        let all_lines: Vec<String> = text.lines().map(|l| l.to_string()).collect();
        let total_lines = all_lines.len();
        let start = total_lines.saturating_sub(tail_lines);
        let lines = all_lines[start..].to_vec();

        out.push(LogFileTail {
            path: path_str.clone(),
            exists: true,
            size_bytes,
            total_lines,
            lines,
        });
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_profile_toml_with_defaults() {
        let raw = r#"
[app]
name = "fl27"
launch_exe = "C:\\Games\\FL 2027 start.exe"
target_process = "FL_2027.exe"
stop_processes = ["FL_2027.exe", "sider.exe"]

[logs]
files = ["C:\\Games\\sider.log"]
"#;
        let prof: Profile = toml::from_str(raw).unwrap();
        assert_eq!(prof.app.name, "fl27");
        assert!(prof.app.hide_rdp);
        assert_eq!(prof.session.width, 1280);
        assert_eq!(prof.session.height, 720);
        assert!(prof.session.background);
        assert!(prof.capture.client_area);
        assert_eq!(prof.processes_to_stop(), vec!["FL_2027.exe", "sider.exe"]);
    }

    #[test]
    fn deploy_copies_incrementally_and_skips_unchanged() {
        let tmp = std::env::temp_dir().join(format!("vink_deploy_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let src_dir = tmp.join("src");
        let dst_dir = tmp.join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(src_dir.join("mod.dll"), b"hello-mod").unwrap();

        let prof = Profile {
            app: AppSection {
                name: "test".into(),
                description: None,
                launch_exe: "app.exe".into(),
                args: vec![],
                working_dir: None,
                target_process: None,
                wait_timeout_ms: 5000,
                hide_rdp: true,
                run_as_invoker: false,
                stop_processes: vec![],
            },
            session: SessionSection::default(),
            capture: CaptureSection::default(),
            logs: LogsSection::default(),
            deploy: vec![DeployEntry {
                from: src_dir.display().to_string(),
                to: dst_dir.display().to_string(),
            }],
        };

        let r1 = run_deploy(&prof, false, false).unwrap();
        assert_eq!(r1.copied.len(), 1);
        assert_eq!(r1.skipped.len(), 0);
        assert_eq!(r1.bytes_copied, 9);

        let r2 = run_deploy(&prof, false, false).unwrap();
        assert_eq!(r2.copied.len(), 0);
        assert_eq!(r2.skipped.len(), 1);

        let r3 = run_deploy(&prof, true, false).unwrap();
        assert_eq!(r3.copied.len(), 1);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn reads_tail_of_profile_logs() {
        let tmp = std::env::temp_dir().join(format!("vink_log_test_{}.log", std::process::id()));
        fs::write(&tmp, "line1\nline2\nline3\nline4\n").unwrap();

        let prof = Profile {
            app: AppSection {
                name: "test".into(),
                description: None,
                launch_exe: "app.exe".into(),
                args: vec![],
                working_dir: None,
                target_process: None,
                wait_timeout_ms: 5000,
                hide_rdp: true,
                run_as_invoker: false,
                stop_processes: vec![],
            },
            session: SessionSection::default(),
            capture: CaptureSection::default(),
            logs: LogsSection {
                files: vec![tmp.display().to_string(), r"C:\does\not\exist.log".into()],
            },
            deploy: vec![],
        };

        let tails = read_profile_logs(&prof, 2, None);
        assert_eq!(tails.len(), 2);
        assert!(tails[0].exists);
        assert_eq!(tails[0].total_lines, 4);
        assert_eq!(tails[0].lines, vec!["line3", "line4"]);
        assert!(!tails[1].exists);

        let _ = fs::remove_file(&tmp);
    }
}
