//! Web Push wire format: RFC 8291 message encryption (`aes128gcm`, RFC 8188) and RFC 8292 VAPID.
//!
//! RustCrypto rather than ring: the RFC 8291 test vector needs a fixed sender key, and ring only makes
//! ephemeral ECDH keys.

use std::path::Path;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use base64::Engine;
use hkdf::Hkdf;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{PublicKey, SecretKey};
use rand::RngCore;
use sha2::Sha256;

/// Record size written in the header. One record per message, so it only has to exceed the body.
pub const RECORD_SIZE: u32 = 4096;
/// Bytes before the ciphertext: salt (16) ‖ rs (4) ‖ idlen (1) ‖ sender public key (65).
pub const HEADER_LEN: usize = 86;
const TAG_LEN: usize = 16;
/// Push services take at most 4096 bytes of body: header + one record (plaintext, delimiter, padding) + tag.
pub const MAX_BODY: usize = 4096;
pub const MAX_RECORD: usize = MAX_BODY - HEADER_LEN - TAG_LEN;

pub fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Browsers hand out unpadded base64url; accept padded and standard base64 too.
pub fn unb64(s: &str) -> Option<Vec<u8>> {
    let s = s.trim().trim_end_matches('=');
    URL_SAFE_NO_PAD.decode(s).or_else(|_| STANDARD_NO_PAD.decode(s)).ok()
}

/// A browser subscription's public key (`p256dh`): an uncompressed P-256 point on the curve.
pub fn parse_ua_key(p256dh: &str) -> Option<PublicKey> {
    let bytes = unb64(p256dh)?;
    if bytes.len() != 65 || bytes[0] != 4 {
        return None;
    }
    PublicKey::from_sec1_bytes(&bytes).ok()
}

pub fn parse_auth(auth: &str) -> Option<[u8; 16]> {
    unb64(auth)?.try_into().ok()
}

/// Encrypt one message for one subscription. `pad` zero bytes follow the 0x02 delimiter (RFC 8188 padding),
/// so the push service sees the padded length, not the real one.
pub fn encrypt(
    plaintext: &[u8],
    pad: usize,
    ua_public: &PublicKey,
    auth: &[u8; 16],
    sender: &SecretKey,
    salt: &[u8; 16],
) -> anyhow::Result<Vec<u8>> {
    let ua_bytes = ua_public.to_encoded_point(false);
    let as_bytes = sender.public_key().to_encoded_point(false);
    let shared = p256::ecdh::diffie_hellman(sender.to_nonzero_scalar(), ua_public.as_affine());

    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(ua_bytes.as_bytes());
    key_info.extend_from_slice(as_bytes.as_bytes());
    let mut ikm = [0u8; 32];
    Hkdf::<Sha256>::new(Some(auth), shared.raw_secret_bytes()).expand(&key_info, &mut ikm).map_err(|_| anyhow::anyhow!("hkdf"))?;
    let prk = Hkdf::<Sha256>::new(Some(salt), &ikm);
    let mut cek = [0u8; 16];
    let mut nonce = [0u8; 12];
    prk.expand(b"Content-Encoding: aes128gcm\0", &mut cek).map_err(|_| anyhow::anyhow!("hkdf"))?;
    prk.expand(b"Content-Encoding: nonce\0", &mut nonce).map_err(|_| anyhow::anyhow!("hkdf"))?;

    let mut record = Vec::with_capacity(plaintext.len() + 1 + pad);
    record.extend_from_slice(plaintext);
    record.push(2); // last (and only) record
    record.resize(record.len() + pad, 0);
    anyhow::ensure!(record.len() <= MAX_RECORD, "push message too large");
    let sealed =
        Aes128Gcm::new(&cek.into()).encrypt(Nonce::from_slice(&nonce), record.as_slice()).map_err(|_| anyhow::anyhow!("aes-gcm"))?;

    let mut out = Vec::with_capacity(HEADER_LEN + sealed.len());
    out.extend_from_slice(salt);
    out.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    out.push(65);
    out.extend_from_slice(as_bytes.as_bytes());
    out.extend_from_slice(&sealed);
    Ok(out)
}

/// `encrypt` with a fresh sender key and salt, as every real message must have.
pub fn encrypt_fresh(plaintext: &[u8], pad: usize, ua_public: &PublicKey, auth: &[u8; 16]) -> anyhow::Result<Vec<u8>> {
    let sender = SecretKey::random(&mut rand::rngs::OsRng);
    let mut salt = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    encrypt(plaintext, pad, ua_public, auth, &sender, &salt)
}

/// Zero bytes to add so that plaintext + delimiter + padding is a multiple of 256.
pub fn pad_for(len: usize) -> usize {
    ((256 - (len + 1) % 256) % 256).min(MAX_RECORD.saturating_sub(len + 1))
}

/// This install's VAPID key (ES256). The public half is the app's `applicationServerKey`.
pub struct Vapid {
    key: SigningKey,
    public: String,
}

impl Vapid {
    pub fn generate() -> Self {
        Self::from_secret(SecretKey::random(&mut rand::rngs::OsRng))
    }

    fn from_secret(secret: SecretKey) -> Self {
        let public = b64(secret.public_key().to_encoded_point(false).as_bytes());
        Vapid { key: SigningKey::from(secret), public }
    }

    /// Key file text: the 32-byte private scalar, base64url.
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let bytes = unb64(text).ok_or_else(|| anyhow::anyhow!("not base64url"))?;
        anyhow::ensure!(bytes.len() == 32, "expected 32 bytes, found {}", bytes.len());
        Ok(Self::from_secret(SecretKey::from_slice(&bytes).map_err(|_| anyhow::anyhow!("not a P-256 private key"))?))
    }

    pub fn to_text(&self) -> String {
        format!("{}\n", b64(&self.key.to_bytes()))
    }

    /// Read the key file, or create it (0600) when it does not exist. A file that exists but does not parse
    /// is an error, never replaced: every phone is subscribed to this key, so a new one would silently cut them off.
    pub fn load_or_create(path: &Path) -> anyhow::Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).map_err(|e| anyhow::anyhow!("{} is damaged ({e})", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Written whole to a private temp file, then linked into place: the link fails if another
                // process made the key first (create-new), and nobody ever reads a half-written key.
                let v = Self::generate();
                let tmp = path.with_extension(format!("tmp{}-{:016x}", std::process::id(), rand::random::<u64>()));
                {
                    use std::io::Write;
                    use std::os::unix::fs::OpenOptionsExt;
                    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
                    f.write_all(v.to_text().as_bytes())?;
                    f.sync_all()?;
                }
                let linked = std::fs::hard_link(&tmp, path);
                let _ = std::fs::remove_file(&tmp);
                match linked {
                    Ok(()) => Ok(v),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Self::load_or_create(path),
                    Err(e) => Err(anyhow::anyhow!("{}: {e}", path.display())),
                }
            }
            Err(e) => Err(anyhow::anyhow!("{}: {e}", path.display())),
        }
    }

    /// Uncompressed public point, unpadded base64url (65 bytes).
    pub fn public_key(&self) -> &str {
        &self.public
    }

    /// RFC 8292 JWT: ES256, signature as raw r ‖ s.
    pub fn jwt(&self, aud: &str, exp: i64, sub: &str) -> String {
        let header = b64(br#"{"typ":"JWT","alg":"ES256"}"#);
        let claims = b64(serde_json::json!({ "aud": aud, "exp": exp, "sub": sub }).to_string().as_bytes());
        let input = format!("{header}.{claims}");
        let sig: Signature = self.key.sign(input.as_bytes());
        format!("{input}.{}", b64(&sig.to_bytes()))
    }

    pub fn authorization(&self, jwt: &str) -> String {
        format!("vapid t={jwt}, k={}", self.public)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::signature::Verifier;
    use p256::ecdsa::VerifyingKey;

    fn d(s: &str) -> Vec<u8> {
        unb64(s).unwrap()
    }

    /// RFC 8291 Appendix A, byte for byte.
    #[test]
    fn rfc8291_appendix_a() {
        let plaintext = d("V2hlbiBJIGdyb3cgdXAsIEkgd2FudCB0byBiZSBhIHdhdGVybWVsb24");
        assert_eq!(plaintext, b"When I grow up, I want to be a watermelon");
        let sender = SecretKey::from_slice(&d("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw")).unwrap();
        assert_eq!(
            b64(sender.public_key().to_encoded_point(false).as_bytes()),
            "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8"
        );
        let ua = parse_ua_key("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4").unwrap();
        let auth = parse_auth("BTBZMqHH6r4Tts7J_aSIgg").unwrap();
        let salt: [u8; 16] = d("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap();
        let out = encrypt(&plaintext, 0, &ua, &auth, &sender, &salt).unwrap();
        assert_eq!(
            b64(&out),
            "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"
        );
    }

    #[test]
    fn fresh_messages_differ_and_pad_to_256() {
        let ua = SecretKey::random(&mut rand::rngs::OsRng).public_key();
        let auth = [7u8; 16];
        let msg = b"{\"v\":1}";
        let pad = pad_for(msg.len());
        assert_eq!((msg.len() + 1 + pad) % 256, 0);
        let a = encrypt_fresh(msg, pad, &ua, &auth).unwrap();
        let b = encrypt_fresh(msg, pad, &ua, &auth).unwrap();
        assert_ne!(a, b, "new salt and sender key each time");
        assert_eq!(a.len(), HEADER_LEN + 256 + 16);
        assert_eq!(pad_for(255), 0);
        assert_eq!(pad_for(256), 255);
        let too_big = vec![b'x'; MAX_RECORD];
        assert!(encrypt_fresh(&too_big, 0, &ua, &auth).is_err(), "no room for the delimiter");
        let largest = vec![b'x'; MAX_RECORD - 1];
        assert_eq!(pad_for(largest.len()), 0, "padding never pushes the body over 4096");
        assert_eq!(encrypt_fresh(&largest, pad_for(largest.len()), &ua, &auth).unwrap().len(), MAX_BODY);
        let near = vec![b'x'; 3900];
        assert_eq!(encrypt_fresh(&near, pad_for(near.len()), &ua, &auth).unwrap().len(), MAX_BODY);
    }

    #[test]
    fn key_checks() {
        assert!(parse_ua_key("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4").is_some());
        let mut off_curve = d("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4");
        off_curve[64] ^= 1;
        assert!(parse_ua_key(&b64(&off_curve)).is_none(), "not a point on P-256");
        assert!(parse_ua_key(&b64(&[4u8; 33])).is_none(), "wrong length");
        assert!(parse_ua_key("not base64!").is_none());
        assert!(parse_auth("BTBZMqHH6r4Tts7J_aSIgg").is_some());
        assert!(parse_auth("BTBZMqHH6r4Tts7J_aSI").is_none(), "auth is 16 bytes");
    }

    #[test]
    fn vapid_jwt_verifies_with_the_public_key() {
        let v = Vapid::generate();
        let jwt = v.jwt("https://fcm.googleapis.com", 1_900_000_000, "https://kiteline.dev");
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        assert!(!jwt.contains('='), "unpadded");
        let header: serde_json::Value = serde_json::from_slice(&d(parts[0])).unwrap();
        assert_eq!(header["alg"], "ES256");
        let claims: serde_json::Value = serde_json::from_slice(&d(parts[1])).unwrap();
        assert_eq!(claims["aud"], "https://fcm.googleapis.com");
        assert_eq!(claims["exp"], 1_900_000_000);
        assert_eq!(claims["sub"], "https://kiteline.dev");
        let sig = d(parts[2]);
        assert_eq!(sig.len(), 64, "raw r||s, not DER");
        let pubkey = d(v.public_key());
        assert_eq!(pubkey.len(), 65);
        let vk = VerifyingKey::from_sec1_bytes(&pubkey).unwrap();
        vk.verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &Signature::from_slice(&sig).unwrap()).unwrap();
        assert_eq!(v.authorization("a.b.c"), format!("vapid t=a.b.c, k={}", v.public_key()));
    }

    #[test]
    fn key_file_is_private_kept_and_never_replaced_when_damaged() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("push-vapid.key");
        let a = Vapid::load_or_create(&p).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let b = Vapid::load_or_create(&p).unwrap();
        assert_eq!(a.public_key(), b.public_key(), "same key on the next start");
        std::fs::write(&p, "garbage").unwrap();
        assert!(Vapid::load_or_create(&p).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "garbage", "a damaged key file is left for the person to look at");
        // Two processes starting at once end up with one key.
        let q = t.path().join("race.key");
        let keys: Vec<String> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..8).map(|_| s.spawn(|| Vapid::load_or_create(&q).unwrap().public_key().to_string())).collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert!(keys.iter().all(|k| *k == keys[0]), "every caller got the key that is on disk");
    }
}
