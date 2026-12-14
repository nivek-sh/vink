use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(path_var) = env::var("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if let Ok(entries) = fs::read_dir(kits_bin) {
        let mut versions: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path().join("x64").join("rc.exe"))
            .filter(|p| p.is_file())
            .collect();
        versions.sort();
        if let Some(latest) = versions.pop() {
            return Some(latest);
        }
    }

    None
}

fn main() {
    println!("cargo:rerun-if-changed=assets/vink.rc");
    println!("cargo:rerun-if-changed=assets/vink.ico");

    // Embed the release signing key, when the repository has one, so
    // `vink update` can verify signed checksums.
    println!("cargo:rerun-if-changed=keys");
    if let Ok(pk) = fs::read_to_string("keys/minisign.pub")
        && let Some(key) = pk
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("untrusted comment:"))
    {
        println!("cargo:rustc-env=VINK_RELEASE_PUBLIC_KEY={key}");
    }

    // clap's derived parser for the large `Commands` enum needs more than the
    // default 1 MB main-thread stack in unoptimized builds.
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bin=vink=/STACK:8388608");
    }

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let rc_file = manifest_dir.join("assets").join("vink.rc");
    let ico_file = manifest_dir.join("assets").join("vink.ico");
    if !rc_file.is_file() || !ico_file.is_file() {
        return;
    }

    let Some(rc_exe) = find_rc_exe() else {
        println!(
            "cargo:warning=rc.exe not found; building vink.exe without embedded icon resource"
        );
        return;
    };

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let res_file = out_dir.join("vink.res");

    let status = Command::new(&rc_exe)
        .args(["/nologo", "/fo"])
        .arg(&res_file)
        .arg(&rc_file)
        .status();

    match status {
        Ok(s) if s.success() && res_file.is_file() => {
            println!("cargo:rustc-link-arg-bin=vink={}", res_file.display());
            println!("cargo:rustc-link-arg-bin=vinkw={}", res_file.display());
        }
        Ok(s) => {
            println!("cargo:warning=rc.exe exited with status {s}; building without embedded icon");
        }
        Err(e) => {
            println!("cargo:warning=Failed running rc.exe: {e}; building without embedded icon");
        }
    }
}
