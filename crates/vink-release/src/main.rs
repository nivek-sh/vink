//! Release tooling for vink.
//!
//! ```text
//! vink-release keygen <out-dir>          # writes minisign.key (secret) and minisign.pub
//! vink-release sign <secret-key> <file>  # writes <file>.minisig
//! vink-release verify <public-key> <file>
//! ```
//!
//! The secret key is unencrypted so CI can use it non-interactively; store it
//! only as the `MINISIGN_SECRET_KEY` repository secret and delete local copies.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use minisign::{KeyPair, PublicKeyBox, SecretKeyBox, SignatureBox};

fn keygen(out_dir: &Path) -> Result<()> {
    let sk_path = out_dir.join("minisign.key");
    let pk_path = out_dir.join("minisign.pub");
    if sk_path.exists() || pk_path.exists() {
        bail!(
            "{} already holds a key; refusing to overwrite it",
            out_dir.display()
        );
    }
    fs::create_dir_all(out_dir)?;
    let kp = KeyPair::generate_unencrypted_keypair()?;
    fs::write(
        &sk_path,
        kp.sk
            .to_box(Some("vink release signing key"))?
            .into_string(),
    )?;
    fs::write(&pk_path, kp.pk.to_box()?.into_string())?;
    println!(
        "Secret key: {} (add it as the MINISIGN_SECRET_KEY secret, then delete it)",
        sk_path.display()
    );
    println!(
        "Public key: {} (commit it as keys/minisign.pub)",
        pk_path.display()
    );
    Ok(())
}

fn sign(secret_key: &Path, file: &Path) -> Result<PathBuf> {
    let sk_box = SecretKeyBox::from_string(&fs::read_to_string(secret_key)?)?;
    let sk = sk_box.into_unencrypted_secret_key()?;
    let data =
        fs::File::open(file).with_context(|| format!("Could not open {}", file.display()))?;
    let name = file
        .file_name()
        .and_then(|n| n.to_str())
        .context("file has no name")?;
    let trusted = format!("file:{name}");
    let sig: SignatureBox = minisign::sign(None, &sk, data, Some(&trusted), None)?;
    let mut out = file.as_os_str().to_owned();
    out.push(".minisig");
    let out = PathBuf::from(out);
    fs::write(&out, sig.into_string())?;
    Ok(out)
}

fn verify(public_key: &Path, file: &Path) -> Result<()> {
    let pk = PublicKeyBox::from_string(&fs::read_to_string(public_key)?)?.into_public_key()?;
    let mut sig_path = file.as_os_str().to_owned();
    sig_path.push(".minisig");
    let sig = SignatureBox::from_string(&fs::read_to_string(PathBuf::from(sig_path))?)?;
    minisign::verify(&pk, &sig, fs::File::open(file)?, true, false, false)?;
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["keygen", dir] => keygen(Path::new(dir)),
        ["sign", key, file] => {
            let out = sign(Path::new(key), Path::new(file))?;
            println!("Wrote {}", out.display());
            Ok(())
        }
        ["verify", key, file] => {
            verify(Path::new(key), Path::new(file))?;
            println!("Signature OK");
            Ok(())
        }
        _ => bail!(
            "usage: vink-release keygen <out-dir> | sign <secret-key> <file> | verify <public-key> <file>"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_and_verifies_a_file() {
        let dir = std::env::temp_dir().join(format!("vink-release-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        keygen(&dir).unwrap();
        let file = dir.join("SHA256SUMS.txt");
        fs::write(
            &file,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  vink-v1-windows-x64.zip\n\
             bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  vink-v1-install.ps1\n\
             bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  install.ps1\n",
        )
        .unwrap();
        let sig_path = sign(&dir.join("minisign.key"), &file).unwrap();
        let sig_text = fs::read_to_string(&sig_path).unwrap();
        let lines: Vec<&str> = sig_text.lines().collect();
        assert_eq!(lines.len(), 4);
        // "RU..." is the base64 prefix of the "ED" (0x45, 0x44) prehashed BLAKE2b-512 variant.
        assert!(
            lines[1].starts_with("RU"),
            "expected prehashed ED minisign signature, got {}",
            lines[1]
        );
        assert_eq!(lines[2], "trusted comment: file:SHA256SUMS.txt");
        verify(&dir.join("minisign.pub"), &file).unwrap();

        // A signature from another key must not verify.
        let other = dir.join("other");
        keygen(&other).unwrap();
        assert!(verify(&other.join("minisign.pub"), &file).is_err());

        fs::write(&file, "tampered  vink.zip\n").unwrap();
        assert!(verify(&dir.join("minisign.pub"), &file).is_err());
        assert!(keygen(&dir).is_err(), "keygen must not overwrite keys");
        let _ = fs::remove_dir_all(dir);
    }
}
