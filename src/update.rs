//! `vink update`: self-update from GitHub Releases.
//!
//! Windows cannot overwrite a running executable, but it can rename one. The
//! updater renames each file it replaces to `<name>.vink-old`, writes the new
//! file in its place, and deletes the leftovers on a later start.

use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::agent::send_request_with_timeout;
use crate::host::find_running_host_hwnd;
use crate::ops::shutdown_session;
use crate::process::{find_pids_by_name, process_image_path_for_pid};
use crate::profile::user_profiles_dir;
use crate::protocol::{AgentRequest, AgentResponse};

pub const REPO: &str = "nivek-sh/vink";
const CHECKSUMS_ASSET: &str = "SHA256SUMS.txt";
const CHECKSUMS_SIGNATURE_ASSET: &str = "SHA256SUMS.txt.minisig";
/// minisign public key of official releases (`keys/minisign.pub`, embedded by build.rs).
const RELEASE_PUBLIC_KEY: Option<&str> = option_env!("VINK_RELEASE_PUBLIC_KEY");

/// Verifies the minisign signature of the release checksums file.
fn verify_checksums_signature(sums: &[u8], signature: &str, public_key_b64: &str) -> Result<()> {
    let pk = minisign_verify::PublicKey::from_base64(public_key_b64)
        .map_err(|e| anyhow::anyhow!("Invalid embedded release key: {e}"))?;
    let sig = minisign_verify::Signature::decode(signature)
        .map_err(|e| anyhow::anyhow!("Invalid {CHECKSUMS_SIGNATURE_ASSET}: {e}"))?;
    pk.verify(sums, &sig, false).map_err(|e| {
        anyhow::anyhow!(
            "{CHECKSUMS_SIGNATURE_ASSET} does not match {CHECKSUMS_ASSET} ({e}); refusing to install."
        )
    })
}
const OLD_SUFFIX: &str = ".vink-old";
/// Release archives are a few MB; refuse anything wildly larger.
const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;

pub struct UpdateOptions {
    pub check_only: bool,
    pub version: Option<String>,
    pub prerelease: bool,
    pub force: bool,
    pub restart: bool,
    pub port: u16,
}

#[derive(Debug, Clone, Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    html_url: String,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Debug, Clone, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

pub fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("CARGO_PKG_VERSION is valid semver")
}

fn parse_tag(tag: &str) -> Option<Version> {
    Version::parse(tag.strip_prefix('v').unwrap_or(tag)).ok()
}

fn archive_name(tag: &str) -> String {
    format!("vink-{tag}-windows-x64.zip")
}

fn find_asset<'a>(release: &'a Release, name: &str) -> Option<&'a Asset> {
    release.assets.iter().find(|a| a.name == name)
}

/// Picks the release to install: the requested tag, or the newest release on
/// the channel. Prereleases are only considered when `include_prerelease`.
fn select_release<'a>(
    releases: &'a [Release],
    requested: Option<&str>,
    include_prerelease: bool,
) -> Option<(&'a Release, Version)> {
    if let Some(req) = requested {
        let want = parse_tag(req)?;
        return releases.iter().filter(|r| !r.draft).find_map(|r| {
            parse_tag(&r.tag_name)
                .filter(|v| *v == want)
                .map(|v| (r, v))
        });
    }
    releases
        .iter()
        .filter(|r| !r.draft && (include_prerelease || !r.prerelease))
        .filter(|r| find_asset(r, &archive_name(&r.tag_name)).is_some())
        .filter_map(|r| parse_tag(&r.tag_name).map(|v| (r, v)))
        .max_by(|a, b| a.1.cmp(&b.1))
}

fn http_agent() -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    ureq::Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .user_agent(format!("vink-updater/{}", env!("CARGO_PKG_VERSION")))
        .timeout_global(Some(Duration::from_secs(300)))
        .build()
        .new_agent()
}

fn fetch_releases(agent: &ureq::Agent) -> Result<Vec<Release>> {
    let url = format!("https://api.github.com/repos/{REPO}/releases?per_page=50");
    let releases: Vec<Release> = agent
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .call()
        .with_context(|| format!("Failed to query GitHub releases for {REPO}"))?
        .body_mut()
        .read_json()
        .context("Failed to parse the GitHub releases response")?;
    Ok(releases)
}

/// Prints one progress line to stderr, so stdout keeps only the JSON result.
fn step(msg: impl std::fmt::Display) {
    eprintln!("[vink update] {msg}");
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_048_576.0)
}

/// Shows how much of a download has arrived: on one line that updates in
/// place in a terminal, or every 25% when stderr goes to a file or a CI log.
struct DownloadProgress {
    total: Option<u64>,
    interactive: bool,
    last_reported: u64,
}

impl DownloadProgress {
    fn new(total: Option<u64>) -> Self {
        Self {
            total,
            interactive: io::stderr().is_terminal(),
            last_reported: 0,
        }
    }

    fn update(&mut self, done: u64) {
        let Some(total) = self.total.filter(|&t| t > 0) else {
            return;
        };
        let percent = done * 100 / total;
        if self.interactive {
            eprint!(
                "\r[vink update]   {percent:>3}%  {} of {}",
                megabytes(done),
                megabytes(total)
            );
            let _ = io::stderr().flush();
        } else if percent >= self.last_reported + 25 {
            self.last_reported = percent - percent % 25;
            step(format_args!("  {}%", self.last_reported));
        }
    }

    fn finish(&self) {
        if self.interactive && self.total.is_some_and(|t| t > 0) {
            eprintln!();
        }
    }
}

fn download_to(agent: &ureq::Agent, url: &str, dest: &Path, show_progress: bool) -> Result<()> {
    let resp = agent
        .get(url)
        .call()
        .with_context(|| format!("Failed to download {url}"))?;
    let total = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let mut reader = resp.into_body().into_reader().take(MAX_ARCHIVE_BYTES + 1);
    let mut file =
        fs::File::create(dest).with_context(|| format!("Failed to create {}", dest.display()))?;
    let mut progress = show_progress.then(|| DownloadProgress::new(total));
    let mut buf = vec![0u8; 64 * 1024];
    let mut written = 0u64;
    loop {
        let n = reader
            .read(&mut buf)
            .with_context(|| format!("Failed while downloading {url}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .with_context(|| format!("Failed to write {}", dest.display()))?;
        written += n as u64;
        if let Some(p) = progress.as_mut() {
            p.update(written);
        }
    }
    if let Some(p) = &progress {
        p.finish();
    }
    if written > MAX_ARCHIVE_BYTES {
        bail!("Download of {url} exceeded {MAX_ARCHIVE_BYTES} bytes; aborting.");
    }
    Ok(())
}

pub(crate) fn sha256_hex(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Finds the hash for `file_name` in a `sha256sum`-style file (`<hex>  <name>`).
fn expected_hash(checksums: &str, file_name: &str) -> Option<String> {
    checksums.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        if parts.next().is_some() {
            return None;
        }
        (name == file_name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    })
}

/// Why a release without a signature is refused. install.ps1 says the same.
fn unsigned_release(tag: &str) -> String {
    format!(
        "Release {tag} has no {CHECKSUMS_SIGNATURE_ASSET}; refusing to install an unsigned release. Releases before v0.1.0-alpha.4 are not signed."
    )
}

/// Verifies `SHA256SUMS.txt` against its minisign signature (when a release
/// public key is configured) and returns `(expected_sha256, signature_verified)`.
fn verify_checksums_and_lookup(
    sums_bytes: &[u8],
    signature: Option<&str>,
    public_key_b64: Option<&str>,
    archive_name: &str,
    tag: &str,
) -> Result<(String, bool)> {
    let signature_verified = match public_key_b64 {
        Some(key) => {
            let sig = signature.with_context(|| unsigned_release(tag))?;
            step("Verifying the release signature...");
            verify_checksums_signature(sums_bytes, sig, key)?;
            step("  Signature OK.");
            true
        }
        None => {
            step("This build has no release key; checking the SHA-256 checksum only.");
            false
        }
    };
    let sums = std::str::from_utf8(sums_bytes)
        .with_context(|| format!("{CHECKSUMS_ASSET} is not valid UTF-8"))?;
    let expected = expected_hash(sums, archive_name)
        .with_context(|| format!("{CHECKSUMS_ASSET} has no entry for {archive_name}"))?;
    Ok((expected, signature_verified))
}

/// Verifies the archive SHA-256 against `expected_sha256` and extracts it to `staging`.
fn verify_archive_and_stage(
    archive_path: &Path,
    archive_name: &str,
    expected_sha256: &str,
    staging: &Path,
) -> Result<Vec<PathBuf>> {
    let actual = sha256_hex(archive_path)?;
    if actual != expected_sha256 {
        bail!("Checksum mismatch for {archive_name}: expected {expected_sha256}, got {actual}.");
    }
    step("  SHA-256 checksum OK.");
    let files = extract_archive(archive_path, staging)?;
    step(format_args!("Extracted {} files.", files.len()));
    Ok(files)
}

/// Converts a ZIP entry name into a safe relative path. Accepts both `/` and
/// `\` separators (older `Compress-Archive` wrote backslashes) and rejects
/// absolute paths or `..` components.
fn safe_relative_path(name: &str) -> Option<PathBuf> {
    let normalized = name.replace('\\', "/");
    if normalized.starts_with('/') {
        return None;
    }
    let mut out = PathBuf::new();
    for part in normalized.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        let comp = Path::new(part).components().next()?;
        match comp {
            Component::Normal(p) if Path::new(part).components().count() == 1 => out.push(p),
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// Extracts the archive into `staging` and returns the relative paths of the files.
fn extract_archive(archive: &Path, staging: &Path) -> Result<Vec<PathBuf>> {
    let file = fs::File::open(archive)?;
    let mut zip = zip::ZipArchive::new(file).context("Downloaded file is not a valid ZIP")?;
    let mut files = Vec::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let name = entry.name()?.into_owned();
        let Some(rel) = safe_relative_path(&name) else {
            bail!("Refusing unsafe path in release archive: {name}");
        };
        if entry.is_dir() || name.ends_with('/') || name.ends_with('\\') {
            continue;
        }
        let dest = staging.join(&rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = fs::File::create(&dest)?;
        io::copy(&mut entry, &mut out)?;
        files.push(rel);
    }
    if !files.iter().any(|f| f == Path::new("vink.exe")) {
        bail!("Release archive does not contain vink.exe");
    }
    Ok(files)
}

fn old_path_for(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(OLD_SUFFIX);
    PathBuf::from(s)
}

/// Moves `path` aside so a new file can take its place, even while it is running.
pub(crate) fn move_aside(path: &Path) -> Result<PathBuf> {
    let mut backup = old_path_for(path);
    if backup.exists() && fs::remove_file(&backup).is_err() {
        // A previous leftover is still in use; pick a unique name instead.
        let mut s = backup.into_os_string();
        s.push(format!(".{}", std::process::id()));
        backup = PathBuf::from(s);
    }
    fs::rename(path, &backup)
        .with_context(|| format!("Failed to move {} aside", path.display()))?;
    Ok(backup)
}

/// Copies staged files over the install, rolling back on the first failure.
fn apply_files(staging: &Path, install_dir: &Path, files: &[PathBuf]) -> Result<()> {
    let mut done: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let result = (|| -> Result<()> {
        for rel in files {
            let dest = install_dir.join(rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            let backup = if dest.exists() {
                Some(move_aside(&dest)?)
            } else {
                None
            };
            done.push((dest.clone(), backup));
            fs::copy(staging.join(rel), &dest)
                .with_context(|| format!("Failed to write {}", dest.display()))?;
        }
        Ok(())
    })();

    if result.is_err() {
        for (dest, backup) in done.into_iter().rev() {
            let _ = fs::remove_file(&dest);
            if let Some(b) = backup {
                let _ = fs::rename(&b, &dest);
            }
        }
    }
    result
}

/// Copies bundled example profiles into the user profile folder when missing,
/// never overwriting profiles the user may have edited.
fn seed_user_profiles(install_dir: &Path) -> Vec<String> {
    let mut seeded = Vec::new();
    let (Some(user_dir), Ok(entries)) = (
        user_profiles_dir(),
        fs::read_dir(install_dir.join("profiles")),
    ) else {
        return seeded;
    };
    if fs::create_dir_all(&user_dir).is_err() {
        return seeded;
    }
    for entry in entries.flatten() {
        let src = entry.path();
        if src.extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }
        let Some(name) = src.file_name() else {
            continue;
        };
        let dest = user_dir.join(name);
        if !dest.exists() && fs::copy(&src, &dest).is_ok() {
            seeded.push(dest.display().to_string());
        }
    }
    seeded
}

/// Deletes `*.vink-old` leftovers from a previous update. Files still in use
/// by an older running vink process are skipped and retried next time.
pub fn cleanup_stale_update_files() {
    let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
    else {
        return;
    };
    for d in [
        dir.clone(),
        dir.join("profiles"),
        dir.join("assets"),
        dir.join("scripts"),
    ] {
        let Ok(entries) = fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_old = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains(OLD_SUFFIX));
            if is_old {
                let _ = fs::remove_file(path);
            }
        }
    }
}

/// True when running from a Cargo build directory (`<repo>\target\<profile>\vink.exe`).
/// The package manager that owns an installation folder, with its update command.
fn package_manager(exe_dir: &Path) -> Option<(&'static str, &'static str)> {
    let parts: Vec<String> = exe_dir
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    let has = |a: &str, b: &str| parts.windows(2).any(|w| w[0] == a && w[1] == b);
    if has("scoop", "apps") {
        Some(("Scoop", "scoop update vink"))
    } else if has("winget", "packages") {
        Some(("winget", "winget upgrade nivek-sh.vink"))
    } else {
        None
    }
}

fn is_dev_build(exe_dir: &Path) -> bool {
    let Some(target) = exe_dir.parent() else {
        return false;
    };
    target
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("target"))
        && target
            .parent()
            .is_some_and(|repo| repo.join("Cargo.toml").is_file())
}

fn session_is_running(port: u16) -> bool {
    find_running_host_hwnd().is_some()
        || matches!(
            send_request_with_timeout(port, &AgentRequest::Status, Duration::from_millis(400)),
            Ok(AgentResponse::Ok { .. })
        )
}

/// Other vink.exe processes started from this install (e.g. `vink mcp`).
fn other_running_instances(exe: &Path) -> Vec<u32> {
    let me = std::process::id();
    let exe = fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    find_pids_by_name("vink.exe")
        .into_iter()
        .filter(|&pid| pid != me)
        .filter(|&pid| {
            process_image_path_for_pid(pid)
                .map(|p| fs::canonicalize(&p).unwrap_or(p) == exe)
                .unwrap_or(false)
        })
        .collect()
}

pub fn run_update(opts: UpdateOptions) -> Result<serde_json::Value> {
    let current = current_version();
    let include_prerelease = opts.prerelease || !current.pre.is_empty();
    let channel = if include_prerelease {
        "prerelease"
    } else {
        "stable"
    };

    let agent = http_agent();
    if !opts.check_only {
        step(format_args!(
            "Installed: {current}. Looking on GitHub for the newest {}...",
            if include_prerelease {
                "release, prereleases included"
            } else {
                "stable release"
            }
        ));
    }
    let releases = fetch_releases(&agent)?;
    let Some((release, target)) =
        select_release(&releases, opts.version.as_deref(), include_prerelease)
    else {
        match &opts.version {
            Some(v) => bail!("Release {v} was not found in {REPO}."),
            None => bail!("No {channel} release of vink was found in {REPO}."),
        }
    };
    let update_available = target > current;

    if opts.check_only {
        return Ok(serde_json::json!({
            "current_version": current.to_string(),
            "latest_version": target.to_string(),
            "update_available": update_available,
            "channel": channel,
            "release_url": release.html_url,
        }));
    }

    if !opts.check_only {
        step(format_args!(
            "Latest release: {} ({target}).",
            release.tag_name
        ));
    }
    if target == current && !opts.force {
        return Ok(serde_json::json!({
            "updated": false,
            "current_version": current.to_string(),
            "message": "vink is already up to date.",
        }));
    }
    if target < current && opts.version.is_none() && !opts.force {
        return Ok(serde_json::json!({
            "updated": false,
            "current_version": current.to_string(),
            "latest_version": target.to_string(),
            "message": "The installed version is newer than the latest published release.",
        }));
    }

    let exe = std::env::current_exe().context("Could not locate vink.exe")?;
    let install_dir = exe
        .parent()
        .context("vink.exe has no parent directory")?
        .to_path_buf();
    if is_dev_build(&install_dir) {
        bail!(
            "This vink.exe is a development build in {}. Update it with `git pull` and `cargo build --release`, or install vink with install.ps1.",
            install_dir.display()
        );
    }
    if let Some((manager, command)) = package_manager(&install_dir) {
        bail!(
            "This vink was installed with {manager}. Update it with `{command}` so {manager} keeps track of it."
        );
    }

    let was_running = session_is_running(opts.port);
    if was_running && !opts.restart {
        bail!(
            "A vink session is running. Run `vink shutdown` first, or use `vink update --restart` to stop it, update, and start it again."
        );
    }

    let archive_name = archive_name(&release.tag_name);
    let archive_asset = find_asset(release, &archive_name)
        .with_context(|| format!("Release {} has no {archive_name} asset", release.tag_name))?;
    let checksums_asset = find_asset(release, CHECKSUMS_ASSET).with_context(|| {
        format!(
            "Release {} has no {CHECKSUMS_ASSET}; refusing to install an unverified download.",
            release.tag_name
        )
    })?;
    let sig_asset = if RELEASE_PUBLIC_KEY.is_some() {
        Some(
            find_asset(release, CHECKSUMS_SIGNATURE_ASSET)
                .with_context(|| unsigned_release(&release.tag_name))?,
        )
    } else {
        None
    };

    let work_dir = std::env::temp_dir().join(format!("vink-update-{}", std::process::id()));
    let _ = fs::remove_dir_all(&work_dir);
    fs::create_dir_all(&work_dir)?;
    let result = (|| -> Result<serde_json::Value> {
        let archive_path = work_dir.join(&archive_name);
        let sums_path = work_dir.join(CHECKSUMS_ASSET);
        step(format_args!("Downloading {CHECKSUMS_ASSET}..."));
        download_to(
            &agent,
            &checksums_asset.browser_download_url,
            &sums_path,
            false,
        )?;
        let sig_text = if let Some(sig_asset) = sig_asset {
            let sig_path = work_dir.join(CHECKSUMS_SIGNATURE_ASSET);
            step(format_args!("Downloading {CHECKSUMS_SIGNATURE_ASSET}..."));
            download_to(&agent, &sig_asset.browser_download_url, &sig_path, false)?;
            Some(fs::read_to_string(&sig_path)?)
        } else {
            None
        };

        // Verify the signed checksums before downloading the archive or touching the install.
        let sums_bytes = fs::read(&sums_path)?;
        let (expected, signature_verified) = verify_checksums_and_lookup(
            &sums_bytes,
            sig_text.as_deref(),
            RELEASE_PUBLIC_KEY,
            &archive_name,
            &release.tag_name,
        )?;

        step(format_args!("Downloading {archive_name}..."));
        download_to(
            &agent,
            &archive_asset.browser_download_url,
            &archive_path,
            true,
        )?;

        let staging = work_dir.join("staging");
        let files = verify_archive_and_stage(&archive_path, &archive_name, &expected, &staging)?;

        let shutdown = if was_running {
            step("Stopping the session (this closes the apps running in it)...");
            let out = shutdown_session(opts.port, false);
            std::thread::sleep(Duration::from_millis(1_000));
            Some(out)
        } else {
            None
        };

        // Before the files change: a process that keeps running follows its
        // renamed vink.exe, and is no longer found by this path.
        let still_running = other_running_instances(&exe);
        step(format_args!("Installing into {}...", install_dir.display()));
        apply_files(&staging, &install_dir, &files)?;
        let seeded = seed_user_profiles(&install_dir);
        let elevated_hint = crate::autostart::refresh_elevated_copy();
        if let Some(hint) = &elevated_hint {
            step(hint);
        }

        let restarted = if was_running {
            step("Starting the session again with the new version...");
            // Start the session with the new binary, not this (old) process.
            let status = std::process::Command::new(&exe)
                .args(["--port", &opts.port.to_string(), "up"])
                .stdout(std::process::Stdio::null())
                .status();
            Some(status.map(|s| s.success()).unwrap_or(false))
        } else {
            None
        };

        if restarted == Some(false) {
            step("  The session did not come back; run `vink up` to see why.");
        }
        step(format_args!("Updated {current} -> {target}."));

        let mut notes: Vec<String> = elevated_hint.into_iter().collect();
        if !still_running.is_empty() {
            let note = format!(
                "{} other vink process(es) (e.g. `vink mcp`) keep running the previous version until restarted: PIDs {:?}",
                still_running.len(),
                still_running
            );
            step(&note);
            notes.push(note);
        }

        Ok(serde_json::json!({
            "updated": true,
            "from_version": current.to_string(),
            "to_version": target.to_string(),
            "install_dir": install_dir.display().to_string(),
            "files": files.iter().map(|f| f.display().to_string()).collect::<Vec<_>>(),
            "seeded_user_profiles": seeded,
            "session_shutdown": shutdown,
            "session_restarted": restarted,
            "notes": notes,
            "release_url": release.html_url,
            "signature_verified": signature_verified,
        }))
    })();
    let _ = fs::remove_dir_all(&work_dir);
    result
}

/// Text for people. The progress lines on stderr already tell an update's
/// story, so an update that ran prints nothing more; `--check` and the
/// "nothing to do" answers get a sentence or two.
pub fn render_text(value: &serde_json::Value) -> Option<String> {
    let s = |key: &str| value.get(key).and_then(|v| v.as_str()).unwrap_or("?");
    if value.get("updated").and_then(|v| v.as_bool()) == Some(true) {
        return Some(String::new());
    }
    if let Some(available) = value.get("update_available").and_then(|v| v.as_bool()) {
        let current = s("current_version");
        let latest = s("latest_version");
        return Some(if available {
            format!(
                "vink {current} is installed; {latest} is available ({}).\nRun `vink update` to install it.\n",
                s("release_url")
            )
        } else {
            format!(
                "vink {current} is installed; it is the newest release{}.\n",
                if s("channel") == "prerelease" {
                    " (prereleases included)"
                } else {
                    ""
                }
            )
        });
    }
    value
        .get("message")
        .and_then(|v| v.as_str())
        .map(|m| format!("{m}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_after_an_update_is_left_to_the_progress_lines() {
        let done = serde_json::json!({ "updated": true, "notes": ["x"] });
        assert_eq!(render_text(&done).as_deref(), Some(""));
        let check = serde_json::json!({
            "current_version": "0.1.0",
            "latest_version": "0.2.0",
            "update_available": true,
            "channel": "stable",
            "release_url": "u",
        });
        assert!(render_text(&check).unwrap().contains("Run `vink update`"));
        let same =
            serde_json::json!({ "updated": false, "message": "vink is already up to date." });
        assert_eq!(
            render_text(&same).as_deref(),
            Some("vink is already up to date.\n")
        );
    }

    /// Downloads a published release with progress output. Needs the network,
    /// so it only runs with `cargo test -- --ignored download_shows_progress --nocapture`.
    #[test]
    #[ignore]
    fn download_shows_progress() {
        let dir = std::env::temp_dir().join(format!("vink-dl-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("vink.zip");
        let url = format!(
            "https://github.com/{REPO}/releases/download/v0.1.0-alpha.5/vink-v0.1.0-alpha.5-windows-x64.zip"
        );
        download_to(&http_agent(), &url, &dest, true).unwrap();
        assert!(fs::metadata(&dest).unwrap().len() > 1_000_000);
        fs::remove_dir_all(&dir).unwrap();
    }

    fn rel(tag: &str, prerelease: bool, with_asset: bool) -> Release {
        Release {
            tag_name: tag.into(),
            draft: false,
            prerelease,
            html_url: String::new(),
            assets: if with_asset {
                vec![Asset {
                    name: archive_name(tag),
                    browser_download_url: String::new(),
                }]
            } else {
                vec![]
            },
        }
    }

    #[test]
    fn selects_newest_on_channel() {
        let releases = vec![
            rel("v0.1.0-alpha.2", true, true),
            rel("v0.1.0-alpha.10", true, true),
            rel("v0.0.9", false, true),
            rel("v0.2.0-alpha.1", true, false),
        ];
        let (r, _) = select_release(&releases, None, true).unwrap();
        assert_eq!(r.tag_name, "v0.1.0-alpha.10");
        let (r, _) = select_release(&releases, None, false).unwrap();
        assert_eq!(r.tag_name, "v0.0.9");
        let (r, _) = select_release(&releases, Some("0.1.0-alpha.2"), false).unwrap();
        assert_eq!(r.tag_name, "v0.1.0-alpha.2");
        assert!(select_release(&releases, Some("v9.9.9"), true).is_none());
    }

    #[test]
    fn apply_files_moves_existing_files_aside() {
        let root = std::env::temp_dir().join(format!("vink-apply-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (staging, install) = (root.join("staging"), root.join("install"));
        fs::create_dir_all(staging.join("profiles")).unwrap();
        fs::create_dir_all(&install).unwrap();
        fs::write(staging.join("vink.exe"), "new").unwrap();
        fs::write(staging.join("profiles").join("a.toml"), "profile").unwrap();
        fs::write(install.join("vink.exe"), "old").unwrap();

        let files = vec![PathBuf::from("vink.exe"), PathBuf::from("profiles/a.toml")];
        apply_files(&staging, &install, &files).unwrap();

        assert_eq!(fs::read_to_string(install.join("vink.exe")).unwrap(), "new");
        assert_eq!(
            fs::read_to_string(old_path_for(&install.join("vink.exe"))).unwrap(),
            "old"
        );
        assert_eq!(
            fs::read_to_string(install.join("profiles").join("a.toml")).unwrap(),
            "profile"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_checksum_lines() {
        let hash = "a".repeat(64);
        let installer_hash = "c".repeat(64);
        let sums = format!(
            "{hash}  vink-v1-windows-x64.zip\n{installer_hash}  vink-v1-install.ps1\n{installer_hash}  install.ps1\n{}  other.zip\n",
            "b".repeat(64)
        );
        assert_eq!(expected_hash(&sums, "vink-v1-windows-x64.zip"), Some(hash));
        assert_eq!(
            expected_hash(&sums, "vink-v1-install.ps1"),
            Some(installer_hash.clone())
        );
        assert_eq!(expected_hash(&sums, "install.ps1"), Some(installer_hash));
        assert_eq!(expected_hash(&sums, "missing.zip"), None);
        // Rejects non-hex hashes and extra trailing tokens.
        let bad_hex = format!("{}  vink-v1-windows-x64.zip\n", "z".repeat(64));
        assert_eq!(expected_hash(&bad_hex, "vink-v1-windows-x64.zip"), None);
        let extra = format!("{}  vink-v1-windows-x64.zip extra\n", "a".repeat(64));
        assert_eq!(expected_hash(&extra, "vink-v1-windows-x64.zip"), None);
    }

    #[test]
    fn rejects_unsafe_archive_paths() {
        assert_eq!(
            safe_relative_path("profiles\\fl27.toml"),
            Some(PathBuf::from("profiles/fl27.toml"))
        );
        assert_eq!(
            safe_relative_path("vink.exe"),
            Some(PathBuf::from("vink.exe"))
        );
        assert_eq!(safe_relative_path("../evil.exe"), None);
        assert_eq!(safe_relative_path("C:\\Windows\\evil.exe"), None);
        assert_eq!(safe_relative_path("/abs/evil.exe"), None);
    }
}

#[cfg(test)]
mod signature_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("vink-update-{label}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_release_zip(path: &Path, files: &[(&str, &[u8])]) {
        let file = fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        for (name, bytes) in files {
            zip.start_file(*name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    fn seed_previous_install(install_dir: &Path) {
        fs::create_dir_all(install_dir).unwrap();
        fs::write(install_dir.join("vink.exe"), b"old-vink-exe").unwrap();
        fs::write(install_dir.join("vink_shim.dll"), b"old-shim-dll").unwrap();
        fs::write(install_dir.join("keep.txt"), b"keep-me").unwrap();
    }

    fn assert_previous_install_unchanged(install_dir: &Path) {
        assert_eq!(
            fs::read(install_dir.join("vink.exe")).unwrap(),
            b"old-vink-exe"
        );
        assert_eq!(
            fs::read(install_dir.join("vink_shim.dll")).unwrap(),
            b"old-shim-dll"
        );
        assert_eq!(fs::read(install_dir.join("keep.txt")).unwrap(), b"keep-me");
        assert!(!old_path_for(&install_dir.join("vink.exe")).exists());
        assert!(!old_path_for(&install_dir.join("vink_shim.dll")).exists());
    }

    fn run_local_update_pipeline(
        sums_bytes: &[u8],
        sig: Option<&str>,
        public_key_b64: Option<&str>,
        tag: &str,
        archive_path: &Path,
        staging: &Path,
        install_dir: &Path,
    ) -> Result<(Vec<PathBuf>, bool)> {
        let name = archive_name(tag);
        let (expected, sig_ok) =
            verify_checksums_and_lookup(sums_bytes, sig, public_key_b64, &name, tag)?;
        let files = verify_archive_and_stage(archive_path, &name, &expected, staging)?;
        apply_files(staging, install_dir, &files)?;
        Ok((files, sig_ok))
    }

    #[test]
    fn verifies_signed_checksums_and_rejects_tampering() {
        let kp = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let sums = b"abc  vink-v1-windows-x64.zip\n";
        let sig = minisign::sign(None, &kp.sk, &sums[..], None, None)
            .unwrap()
            .into_string();
        let key = kp.pk.to_base64();

        verify_checksums_signature(sums, &sig, &key).unwrap();
        let err = verify_checksums_signature(b"evil  vink.zip\n", &sig, &key).unwrap_err();
        assert!(err.to_string().contains("does not match"), "{err:#}");
    }

    #[test]
    fn embedded_public_key_matches_repo_key_file() {
        let pk_file = Path::new(env!("CARGO_MANIFEST_DIR")).join("keys/minisign.pub");
        let content = fs::read_to_string(&pk_file).unwrap();
        let expected = content
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("untrusted comment:"))
            .unwrap();
        assert_eq!(RELEASE_PUBLIC_KEY, Some(expected));
    }

    #[test]
    fn verified_update_replaces_files_and_keeps_backups() {
        let root = temp_dir("valid");
        let install = root.join("install");
        let staging = root.join("staging");
        seed_previous_install(&install);

        let tag = "v0.1.0-test.1";
        let archive = root.join(archive_name(tag));
        write_release_zip(
            &archive,
            &[
                ("vink.exe", b"new-vink-exe"),
                ("vink_shim.dll", b"new-shim-dll"),
                ("profiles/sample.toml", b"name = 'sample'\n"),
            ],
        );
        let zip_hash = sha256_hex(&archive).unwrap();
        let sums = format!(
            "{zip_hash}  {}\n{}  vink-{tag}-install.ps1\n{}  install.ps1\n",
            archive_name(tag),
            "1".repeat(64),
            "1".repeat(64),
        );
        let kp = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let sig = minisign::sign(
            None,
            &kp.sk,
            sums.as_bytes(),
            Some("file:SHA256SUMS.txt"),
            None,
        )
        .unwrap()
        .into_string();

        let (files, sig_ok) = run_local_update_pipeline(
            sums.as_bytes(),
            Some(&sig),
            Some(&kp.pk.to_base64()),
            tag,
            &archive,
            &staging,
            &install,
        )
        .unwrap();
        assert!(sig_ok);
        assert_eq!(files.len(), 3);
        assert_eq!(fs::read(install.join("vink.exe")).unwrap(), b"new-vink-exe");
        assert_eq!(
            fs::read(old_path_for(&install.join("vink.exe"))).unwrap(),
            b"old-vink-exe"
        );
        assert_eq!(
            fs::read(install.join("vink_shim.dll")).unwrap(),
            b"new-shim-dll"
        );
        assert_eq!(fs::read(install.join("keep.txt")).unwrap(), b"keep-me");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn failed_verifications_leave_existing_install_untouched() {
        let root = temp_dir("failures");
        let tag = "v0.1.0-test.1";
        let archive = root.join(archive_name(tag));
        write_release_zip(
            &archive,
            &[
                ("vink.exe", b"new-vink-exe"),
                ("vink_shim.dll", b"new-shim"),
            ],
        );
        let zip_hash = sha256_hex(&archive).unwrap();
        let sums = format!("{zip_hash}  {}\n", archive_name(tag));
        let kp = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let other_kp = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let good_sig = minisign::sign(
            None,
            &kp.sk,
            sums.as_bytes(),
            Some("file:SHA256SUMS.txt"),
            None,
        )
        .unwrap()
        .into_string();
        let wrong_key_sig = minisign::sign(
            None,
            &other_kp.sk,
            sums.as_bytes(),
            Some("file:SHA256SUMS.txt"),
            None,
        )
        .unwrap()
        .into_string();
        let key_b64 = kp.pk.to_base64();

        // 1. Missing signature.
        let install = root.join("install-missing-sig");
        seed_previous_install(&install);
        let err = run_local_update_pipeline(
            sums.as_bytes(),
            None,
            Some(&key_b64),
            tag,
            &archive,
            &root.join("staging-missing-sig"),
            &install,
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("refusing to install an unsigned release"),
            "{err:#}"
        );
        assert_previous_install_unchanged(&install);

        // 2. Wrong signature (different key).
        let install = root.join("install-wrong-sig");
        seed_previous_install(&install);
        let err = run_local_update_pipeline(
            sums.as_bytes(),
            Some(&wrong_key_sig),
            Some(&key_b64),
            tag,
            &archive,
            &root.join("staging-wrong-sig"),
            &install,
        )
        .unwrap_err();
        assert!(err.to_string().contains("does not match"), "{err:#}");
        assert_previous_install_unchanged(&install);

        // 3. Altered sums file (with original signature).
        let install = root.join("install-altered-sums");
        seed_previous_install(&install);
        let altered_archive = root.join("altered-for-sums.zip");
        write_release_zip(&altered_archive, &[("vink.exe", b"attacker-vink")]);
        let altered_sums = format!(
            "{}  {}\n",
            sha256_hex(&altered_archive).unwrap(),
            archive_name(tag)
        );
        let err = run_local_update_pipeline(
            altered_sums.as_bytes(),
            Some(&good_sig),
            Some(&key_b64),
            tag,
            &altered_archive,
            &root.join("staging-altered-sums"),
            &install,
        )
        .unwrap_err();
        assert!(err.to_string().contains("does not match"), "{err:#}");
        assert_previous_install_unchanged(&install);

        // 4. Altered ZIP (valid signed sums, modified ZIP).
        let install = root.join("install-altered-zip");
        seed_previous_install(&install);
        let tampered_zip = root.join("tampered.zip");
        write_release_zip(&tampered_zip, &[("vink.exe", b"tampered-vink")]);
        let err = run_local_update_pipeline(
            sums.as_bytes(),
            Some(&good_sig),
            Some(&key_b64),
            tag,
            &tampered_zip,
            &root.join("staging-altered-zip"),
            &install,
        )
        .unwrap_err();
        assert!(err.to_string().contains("Checksum mismatch"), "{err:#}");
        assert_previous_install_unchanged(&install);

        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod package_manager_tests {
    use super::*;

    #[test]
    fn detects_package_managed_installs() {
        assert_eq!(
            package_manager(Path::new(r"C:\Users\a\scoop\apps\vink\current")).map(|m| m.0),
            Some("Scoop")
        );
        assert_eq!(
            package_manager(Path::new(
                r"C:\Users\a\AppData\Local\Microsoft\WinGet\Packages\nivek-sh.vink_Microsoft.Winget.Source_8wekyb3d8bbwe"
            ))
            .map(|m| m.0),
            Some("winget")
        );
        assert!(package_manager(Path::new(r"C:\Users\a\AppData\Local\Programs\vink")).is_none());
    }
}
