//! Self-signed certificate for the optional LAN HTTPS listener.
//!
//! Phones show a warning for self-signed certs and iOS will not run service workers on them, so
//! this is for quick LAN use; the recommended phone path is a tunnel or Tailscale (real HTTPS).

use std::fs;
use std::path::Path;

use kl_core::paths::set_mode;
use sha2::{Digest, Sha256};

pub struct CertFiles {
    pub cert_pem: String,
    pub key_pem: String,
    /// SHA-256 of the DER certificate, `AB:CD:…`, to compare on the phone.
    pub fingerprint: String,
}

/// Load `tls/cert.pem` + `tls/key.pem`, creating them (valid ~1 year) if missing.
pub fn load_or_create(dir: &Path, hostnames: &[String]) -> anyhow::Result<CertFiles> {
    let (cert_p, key_p) = (dir.join("cert.pem"), dir.join("key.pem"));
    if !(cert_p.exists() && key_p.exists()) {
        fs::create_dir_all(dir)?;
        set_mode(dir, 0o700)?;
        let mut names: Vec<String> = vec!["localhost".into(), "127.0.0.1".into()];
        names.extend(hostnames.iter().cloned());
        names.dedup();
        let ck = rcgen::generate_simple_self_signed(names)?;
        kl_core::store::write_atomic(&key_p, ck.key_pair.serialize_pem().as_bytes())?;
        kl_core::store::write_atomic(&cert_p, ck.cert.pem().as_bytes())?;
    }
    let cert_pem = fs::read_to_string(&cert_p)?;
    let key_pem = fs::read_to_string(&key_p)?;
    let der = pem_body(&cert_pem)?;
    let fingerprint = Sha256::digest(&der).iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":");
    Ok(CertFiles { cert_pem, key_pem, fingerprint })
}

fn pem_body(pem: &str) -> anyhow::Result<Vec<u8>> {
    use base64::Engine;
    let b64: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    Ok(base64::engine::general_purpose::STANDARD.decode(b64)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_once_and_reuses() {
        let t = tempfile::tempdir().unwrap();
        let a = load_or_create(&t.path().join("tls"), &["mybox.local".into()]).unwrap();
        let b = load_or_create(&t.path().join("tls"), &[]).unwrap();
        assert_eq!(a.fingerprint, b.fingerprint);
        assert_eq!(a.fingerprint.len(), 32 * 3 - 1);
        assert!(a.cert_pem.contains("BEGIN CERTIFICATE"));
    }
}
