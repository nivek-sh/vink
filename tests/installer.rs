//! End-to-end tests for `install.ps1` using local fixtures and throwaway
//! minisign keys. Every test runs against a fresh temporary directory with
//! `-InstallDir`, `-NoPath`, `-SourceDir`, and isolated `APPDATA`/`LOCALAPPDATA`/
//! `ProgramFiles` environment variables so nothing on the host is modified.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

static SEQ: AtomicU64 = AtomicU64::new(0);
const TEST_TAG: &str = "v0.1.0-test.1";

struct Fixture {
    root: PathBuf,
    release_dir: PathBuf,
    install_dir: PathBuf,
    appdata: PathBuf,
    localappdata: PathBuf,
    programfiles: PathBuf,
    archive_name: String,
    archive_path: PathBuf,
    sums_path: PathBuf,
    sig_path: PathBuf,
    keypair: minisign::KeyPair,
}

impl Fixture {
    fn new(label: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "vink-installer-test-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let release_dir = root.join("release");
        let install_dir = root.join("install");
        let appdata = root.join("appdata");
        let localappdata = root.join("localappdata");
        let programfiles = root.join("programfiles");
        for dir in [&release_dir, &appdata, &localappdata, &programfiles] {
            fs::create_dir_all(dir).unwrap();
        }

        let archive_name = format!("vink-{TEST_TAG}-windows-x64.zip");
        let archive_path = release_dir.join(&archive_name);
        let vink_exe_bytes = fs::read(env!("CARGO_BIN_EXE_vink")).unwrap();
        write_zip(
            &archive_path,
            &[
                ("vink.exe", &vink_exe_bytes),
                ("vink_shim.dll", b"new-shim-payload"),
                ("profiles/sample.toml", b"name = \"sample\"\n"),
            ],
        );

        let installer_src = repo_root().join("install.ps1");
        let installer_hash = sha256_hex(&installer_src);
        let archive_hash = sha256_hex(&archive_path);
        let sums = format!(
            "{archive_hash}  {archive_name}\n\
             {installer_hash}  vink-{TEST_TAG}-install.ps1\n\
             {installer_hash}  install.ps1\n"
        );
        let sums_path = release_dir.join("SHA256SUMS.txt");
        fs::write(&sums_path, sums.as_bytes()).unwrap();

        let keypair = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let sig = minisign::sign(
            None,
            &keypair.sk,
            sums.as_bytes(),
            Some("file:SHA256SUMS.txt"),
            None,
        )
        .unwrap()
        .into_string();
        let sig_path = release_dir.join("SHA256SUMS.txt.minisig");
        fs::write(&sig_path, sig).unwrap();

        Self {
            root,
            release_dir,
            install_dir,
            appdata,
            localappdata,
            programfiles,
            archive_name,
            archive_path,
            sums_path,
            sig_path,
            keypair,
        }
    }

    fn seed_previous_install(&self) {
        fs::create_dir_all(&self.install_dir).unwrap();
        fs::write(self.install_dir.join("vink.exe"), b"old-vink-bytes").unwrap();
        fs::write(self.install_dir.join("vink_shim.dll"), b"old-shim-bytes").unwrap();
        fs::write(self.install_dir.join("user-note.txt"), b"keep-me").unwrap();
    }

    fn assert_previous_install_unchanged(&self) {
        assert_eq!(
            fs::read(self.install_dir.join("vink.exe")).unwrap(),
            b"old-vink-bytes"
        );
        assert_eq!(
            fs::read(self.install_dir.join("vink_shim.dll")).unwrap(),
            b"old-shim-bytes"
        );
        assert_eq!(
            fs::read(self.install_dir.join("user-note.txt")).unwrap(),
            b"keep-me"
        );
        assert!(!self.install_dir.join("vink.exe.vink-old").exists());
        assert!(!self.install_dir.join("vink_shim.dll.vink-old").exists());
        assert!(!self.install_dir.join("profiles").exists());
    }

    fn run_installer(&self, shell: &str, public_key_b64: &str) -> Output {
        let script = repo_root().join("install.ps1");
        Command::new(shell)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(&script)
            .args(["-Version", TEST_TAG, "-NoPath", "-InstallDir"])
            .arg(&self.install_dir)
            .arg("-SourceDir")
            .arg(&self.release_dir)
            .args(if public_key_b64.is_empty() {
                vec![]
            } else {
                vec!["-PublicKey", public_key_b64]
            })
            .env("APPDATA", &self.appdata)
            .env("LOCALAPPDATA", &self.localappdata)
            .env("ProgramFiles", &self.programfiles)
            .env("ProgramW6432", &self.programfiles)
            // The modules of PowerShell 7 do not load in 5.1, which would
            // inherit this from a `cargo test` started in PowerShell 7.
            .env_remove("PSModulePath")
            .output()
            .unwrap_or_else(|e| panic!("failed to run {shell}: {e}"))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn write_zip(path: &Path, files: &[(&str, &[u8])]) {
    let file = fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    for (name, bytes) in files {
        zip.start_file(*name, options).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap();
}

fn sha256_hex(path: &Path) -> String {
    let mut file = fs::File::open(path).unwrap();
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What the script wrote, on one line: PowerShell breaks long errors at the
/// width of the console, and PowerShell 7 starts each piece with a `|`.
fn combined_output(out: &Output) -> String {
    let text = format!(
        "stdout: {} stderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let words: Vec<&str> = text.split_whitespace().filter(|w| *w != "|").collect();
    words.join(" ")
}

fn pwsh_is_runnable() -> bool {
    Command::new("pwsh")
        .args(["-NoProfile", "-NonInteractive", "-Command", "1"])
        .output()
        .is_ok_and(|o| o.status.success())
}

fn run_matrix_for_shell(shell: &str) {
    // 0. Without -PublicKey, only the official key is trusted.
    {
        let fx = Fixture::new(&format!("{shell}-official-key"));
        fx.seed_previous_install();
        let out = fx.run_installer(shell, "");
        let text = combined_output(&out);
        assert!(!out.status.success(), "{shell}: {text}");
        assert!(text.contains("key ID does not match"), "{text}");
        fx.assert_previous_install_unchanged();
    }

    // 1. Valid clean install.
    {
        let fx = Fixture::new(&format!("{shell}-clean"));
        let out = fx.run_installer(shell, &fx.keypair.pk.to_base64());
        assert!(
            out.status.success(),
            "{shell} clean install failed:\n{}",
            combined_output(&out)
        );
        let text = combined_output(&out);
        assert!(text.contains("Installed vink"), "{text}");
        assert_eq!(
            fs::read(fx.install_dir.join("vink_shim.dll")).unwrap(),
            b"new-shim-payload"
        );
        assert_eq!(
            fs::read(fx.install_dir.join("profiles/sample.toml")).unwrap(),
            b"name = \"sample\"\n"
        );
        assert_eq!(
            fs::read(fx.appdata.join("vink/profiles/sample.toml")).unwrap(),
            b"name = \"sample\"\n"
        );
    }

    // 2. Valid update over an existing installation.
    {
        let fx = Fixture::new(&format!("{shell}-update"));
        fx.seed_previous_install();
        let out = fx.run_installer(shell, &fx.keypair.pk.to_base64());
        assert!(
            out.status.success(),
            "{shell} update failed:\n{}",
            combined_output(&out)
        );
        assert_eq!(
            fs::read(fx.install_dir.join("vink_shim.dll")).unwrap(),
            b"new-shim-payload"
        );
        assert_eq!(
            fs::read(fx.install_dir.join("vink.exe.vink-old")).unwrap(),
            b"old-vink-bytes"
        );
        assert_eq!(
            fs::read(fx.install_dir.join("vink_shim.dll.vink-old")).unwrap(),
            b"old-shim-bytes"
        );
        assert_eq!(
            fs::read(fx.install_dir.join("user-note.txt")).unwrap(),
            b"keep-me"
        );
    }

    // 3. Missing signature.
    {
        let fx = Fixture::new(&format!("{shell}-missing-sig"));
        fx.seed_previous_install();
        fs::remove_file(&fx.sig_path).unwrap();
        let out = fx.run_installer(shell, &fx.keypair.pk.to_base64());
        assert!(!out.status.success(), "{shell} accepted missing signature");
        let text = combined_output(&out);
        assert!(
            text.contains("refusing to install an unsigned release"),
            "{text}"
        );
        fx.assert_previous_install_unchanged();
    }

    // 4. Wrong signature (signed by a different key).
    {
        let fx = Fixture::new(&format!("{shell}-wrong-key"));
        fx.seed_previous_install();
        let other = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let sums_bytes = fs::read(&fx.sums_path).unwrap();
        let wrong_sig = minisign::sign(
            None,
            &other.sk,
            sums_bytes.as_slice(),
            Some("file:SHA256SUMS.txt"),
            None,
        )
        .unwrap()
        .into_string();
        fs::write(&fx.sig_path, wrong_sig).unwrap();
        let out = fx.run_installer(shell, &fx.keypair.pk.to_base64());
        assert!(
            !out.status.success(),
            "{shell} accepted wrong key signature"
        );
        let text = combined_output(&out);
        assert!(text.contains("key ID does not match"), "{text}");
        fx.assert_previous_install_unchanged();
    }

    // 5. Tampered trusted comment in signature (same key ID and valid primary sig).
    {
        let fx = Fixture::new(&format!("{shell}-bad-comment"));
        fx.seed_previous_install();
        let sig = fs::read_to_string(&fx.sig_path).unwrap();
        fs::write(
            &fx.sig_path,
            sig.replace("file:SHA256SUMS.txt", "file:OTHER.txt"),
        )
        .unwrap();
        let out = fx.run_installer(shell, &fx.keypair.pk.to_base64());
        assert!(
            !out.status.success(),
            "{shell} accepted tampered trusted comment"
        );
        let text = combined_output(&out);
        assert!(
            text.contains("trusted comment signature is invalid"),
            "{text}"
        );
        fx.assert_previous_install_unchanged();
    }

    // 6. Altered ZIP (signature and checksums valid, archive bytes changed).
    {
        let fx = Fixture::new(&format!("{shell}-altered-zip"));
        fx.seed_previous_install();
        write_zip(&fx.archive_path, &[("vink.exe", b"tampered-exe-bytes")]);
        let out = fx.run_installer(shell, &fx.keypair.pk.to_base64());
        assert!(!out.status.success(), "{shell} accepted altered ZIP");
        let text = combined_output(&out);
        assert!(text.contains("Checksum mismatch"), "{text}");
        fx.assert_previous_install_unchanged();
    }

    // 7. Altered sums file (attacker updates sums to match a tampered ZIP without the signing key).
    {
        let fx = Fixture::new(&format!("{shell}-altered-sums"));
        fx.seed_previous_install();
        write_zip(&fx.archive_path, &[("vink.exe", b"attacker-exe-bytes")]);
        let attacker_hash = sha256_hex(&fx.archive_path);
        fs::write(
            &fx.sums_path,
            format!("{attacker_hash}  {}\n", fx.archive_name),
        )
        .unwrap();
        let out = fx.run_installer(shell, &fx.keypair.pk.to_base64());
        assert!(!out.status.success(), "{shell} accepted altered sums file");
        let text = combined_output(&out);
        assert!(text.contains("does not match SHA256SUMS.txt"), "{text}");
        fx.assert_previous_install_unchanged();
    }
}

/// A copy that fails halfway puts the previous files back.
fn run_rollback_for_shell(shell: &str) {
    let fx = Fixture::new(&format!("{shell}-rollback"));
    fx.seed_previous_install();
    // A file where the installer needs a folder: vink.exe and the shim are
    // replaced before it gets here.
    fs::write(fx.install_dir.join("profiles"), b"in the way").unwrap();
    let out = fx.run_installer(shell, &fx.keypair.pk.to_base64());
    let text = combined_output(&out);
    assert!(!out.status.success(), "{shell}: {text}");
    assert!(text.contains("Installing to"), "{text}");
    assert_eq!(
        fs::read(fx.install_dir.join("profiles")).unwrap(),
        b"in the way"
    );
    fs::remove_file(fx.install_dir.join("profiles")).unwrap();
    fx.assert_previous_install_unchanged();
}

#[test]
fn installer_embeds_repo_public_key() {
    let pk_content = fs::read_to_string(repo_root().join("keys/minisign.pub")).unwrap();
    let repo_key = pk_content
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("untrusted comment:"))
        .unwrap();
    let script = fs::read_to_string(repo_root().join("install.ps1")).unwrap();
    let expected = format!("$ReleasePublicKey = '{repo_key}'");
    assert!(
        script.contains(&expected),
        "the key in install.ps1 does not match keys/minisign.pub ({repo_key})"
    );
}

#[test]
fn install_ps1_windows_powershell_5_1() {
    run_matrix_for_shell("powershell.exe");
    run_rollback_for_shell("powershell.exe");
}

#[test]
fn install_ps1_powershell_7() {
    if !pwsh_is_runnable() {
        eprintln!("PowerShell 7 (pwsh) is not installed; skipped.");
        return;
    }
    run_matrix_for_shell("pwsh");
    run_rollback_for_shell("pwsh");
}
