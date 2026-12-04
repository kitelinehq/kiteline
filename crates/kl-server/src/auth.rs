//! Password, devices, pair codes and sign-in rate limits.
//!
//! Trust model (multi-user Linux safe): the password, pair codes and device approval are managed by
//! the CLI as the owning user (files are 0600 under a 0700 dir). The web API can only *use* them:
//! sign in with password (+ pair code → approved, else pending), or with a pair code alone when
//! `pair_without_password` is on (the code is single-use, 10 minutes, shown only on this computer's
//! screen). Nothing is trusted just because
//! it came from 127.0.0.1, since other local users and tunnels also arrive there.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use argon2::password_hash::{rand_core::OsRng as PhOsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use chrono::{DateTime, Utc};
use kl_core::{store, Paths};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const COOKIE: &str = "kl_session";
pub const SESSION_DAYS: i64 = 30;
pub const PAIR_CODE_MINUTES: i64 = 10;
const MIN_PASSWORD: usize = 8;
const MAX_PASSWORD: usize = 128;

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_hash: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceStatus {
    Pending,
    Approved,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub id: String,
    pub name: String,
    /// sha256(secret) of the session cookie; the secret itself is never stored.
    pub key_hash: String,
    pub status: DeviceStatus,
    pub created_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    #[serde(default)]
    pub last_ip: String,
    /// This device's Web Push subscription. Lives on the device so sign-out and `kl devices revoke`
    /// take it with them. Never sent to any client: the endpoint is a capability.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push: Option<PushSub>,
    /// Hashes of endpoints the push service declared dead (404/410, key mismatch), newest last. The app
    /// may still hold such a subscription; it must not be accepted again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub push_gone: Vec<String>,
    /// May commit and push from the Changes view. Off until allowed on the computer (`kl devices allow-commit`);
    /// the phone itself can only turn it off.
    #[serde(default)]
    pub may_commit: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushSub {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
    pub created_at: DateTime<Utc>,
    /// Add "<tool>: <command>" to approval notifications (they can show on the lock screen).
    #[serde(default)]
    pub show_details: bool,
    /// Also notify when an agent finishes a turn.
    #[serde(default = "yes")]
    pub finished: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct DevicesFile {
    #[serde(default)]
    pub devices: Vec<Device>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairCode {
    pub hash: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct PairingFile {
    #[serde(default)]
    pub codes: Vec<PairCode>,
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// A device id: never starts with `-` or `_`, so `kl devices revoke <id>` never reads it as an option.
pub fn device_id() -> String {
    loop {
        let id = random_token(9);
        if id.starts_with(|c: char| c.is_ascii_alphanumeric()) {
            return id;
        }
    }
}

pub fn random_token(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    rand::rngs::OsRng.fill_bytes(&mut b);
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn hash_password(pw: &str) -> anyhow::Result<String> {
    let n = pw.chars().count();
    anyhow::ensure!((MIN_PASSWORD..=MAX_PASSWORD).contains(&n), "password must be {MIN_PASSWORD}–{MAX_PASSWORD} characters");
    let salt = SaltString::generate(&mut PhOsRng);
    Ok(Argon2::default().hash_password(pw.as_bytes(), &salt).map_err(|e| anyhow::anyhow!("{e}"))?.to_string())
}

pub fn verify_password(hash: &str, pw: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok())
}

/// The CLI side: edits files directly (works whether or not the daemon runs).
pub struct AuthFiles {
    pub settings: PathBuf,
    pub devices: PathBuf,
    pub pairing: PathBuf,
    /// Held (flock) by every read-modify-write of `devices`, CLI and server alike, so neither can write back
    /// a copy that misses the other's change (a revoke must stick).
    pub devices_lock: PathBuf,
}

/// An exclusive `flock` on the devices lock file; released on drop.
pub struct DevicesLock(fs::File);

impl DevicesLock {
    pub fn take(path: &std::path::Path) -> anyhow::Result<Self> {
        use std::os::unix::io::AsRawFd;
        let f = fs::OpenOptions::new().create(true).truncate(false).write(true).open(path)?;
        kl_core::paths::set_mode(path, 0o600)?;
        loop {
            if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } == 0 {
                return Ok(DevicesLock(f));
            }
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::Interrupted {
                return Err(anyhow::anyhow!("locking {}: {e}", path.display()));
            }
        }
    }
}

impl Drop for DevicesLock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

impl AuthFiles {
    pub fn new(paths: &Paths) -> Self {
        AuthFiles {
            settings: paths.settings_file(),
            devices: paths.devices_file(),
            pairing: paths.data.join("pairing.json"),
            devices_lock: paths.data.join("devices.lock"),
        }
    }

    pub fn password_set(&self) -> anyhow::Result<bool> {
        Ok(store::read_json::<Settings>(&self.settings)?.password_hash.is_some())
    }

    pub fn set_password(&self, pw: &str) -> anyhow::Result<()> {
        let mut s: Settings = store::read_json(&self.settings)?;
        s.password_hash = Some(hash_password(pw)?);
        store::write_json(&self.settings, &s)
    }

    /// New single-use pair code (returned once, stored hashed).
    pub fn new_pair_code(&self) -> anyhow::Result<String> {
        let code = random_token(12);
        let mut f: PairingFile = store::read_json(&self.pairing)?;
        let now = Utc::now();
        f.codes.retain(|c| c.expires_at > now);
        f.codes.push(PairCode { hash: sha256_hex(code.as_bytes()), expires_at: now + chrono::Duration::minutes(PAIR_CODE_MINUTES) });
        store::write_json(&self.pairing, &f)?;
        Ok(code)
    }

    /// Consume a pair code: true once per valid, unexpired code.
    pub fn take_pair_code(&self, code: &str) -> anyhow::Result<bool> {
        let mut f: PairingFile = store::read_json(&self.pairing)?;
        let now = Utc::now();
        let h = sha256_hex(code.as_bytes());
        let before = f.codes.len();
        let hit = f.codes.iter().any(|c| c.expires_at > now && ct_eq(&c.hash, &h));
        f.codes.retain(|c| c.expires_at > now && !ct_eq(&c.hash, &h));
        if hit || f.codes.len() != before {
            store::write_json(&self.pairing, &f)?;
        }
        Ok(hit)
    }

    pub fn devices(&self) -> anyhow::Result<Vec<Device>> {
        Ok(store::read_json::<DevicesFile>(&self.devices)?.devices)
    }

    pub fn update_devices(&self, f: impl FnOnce(&mut Vec<Device>)) -> anyhow::Result<()> {
        let _lock = DevicesLock::take(&self.devices_lock)?;
        let mut file: DevicesFile = store::read_json(&self.devices)?;
        f(&mut file.devices);
        store::write_json(&self.devices, &file)
    }

    /// Approve by id or unique id prefix. Returns the approved device.
    pub fn approve(&self, id: &str) -> anyhow::Result<Device> {
        self.update_one(id, |d| d.status = DeviceStatus::Approved)
    }

    /// Allow or stop commit and push from the Changes view (id or unique id prefix). Allowing is done only
    /// here, on the computer; a phone can only turn it off for itself.
    pub fn set_may_commit(&self, id: &str, on: bool) -> anyhow::Result<Device> {
        self.update_one(id, |d| d.may_commit = on)
    }

    /// Change the one device whose id starts with `id`. Returns it as changed.
    fn update_one(&self, id: &str, f: impl FnOnce(&mut Device)) -> anyhow::Result<Device> {
        let mut found = None;
        let mut err = None;
        self.update_devices(|ds| {
            let hits: Vec<usize> = ds.iter().enumerate().filter(|(_, d)| d.id.starts_with(id)).map(|(i, _)| i).collect();
            match hits.as_slice() {
                [i] => {
                    f(&mut ds[*i]);
                    found = Some(ds[*i].clone());
                }
                [] => err = Some(anyhow::anyhow!("no device with id {id}")),
                _ => err = Some(anyhow::anyhow!("id prefix {id} matches {} devices", hits.len())),
            }
        })?;
        err.map_or_else(|| Ok(found.unwrap()), Err)
    }

    pub fn revoke(&self, id: &str) -> anyhow::Result<usize> {
        let mut n = 0;
        self.update_devices(|ds| {
            let before = ds.len();
            ds.retain(|d| !d.id.starts_with(id));
            n = before - ds.len();
        })?;
        Ok(n)
    }
}

/// Server side: cached view of the auth files, reloaded when they change on disk (CLI edits). Every change
/// to the devices goes through `mutate`: under the devices lock, on a fresh read of the file.
pub struct AuthState {
    pub files: AuthFiles,
    settings: (Option<Stamp>, Settings),
    devices: (Option<Stamp>, DevicesFile),
    limiter: RateLimiter,
}

/// What identifies one version of a file: an atomic rename gives a new inode even within one mtime tick.
type Stamp = (SystemTime, u64, u64);

fn stamp(p: &std::path::Path) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::metadata(p).ok()?;
    Some((m.modified().ok()?, m.ino(), m.len()))
}

#[derive(Debug, Clone, PartialEq)]
pub enum SignIn {
    Approved(String),
    Pending(String),
    BadPassword,
    /// Pair code alone: unknown, used or expired.
    BadPairCode,
    NoPassword,
    RateLimited,
}

impl AuthState {
    pub fn new(paths: &Paths) -> Self {
        AuthState {
            files: AuthFiles::new(paths),
            settings: (None, Settings::default()),
            devices: (None, DevicesFile::default()),
            limiter: RateLimiter::default(),
        }
    }

    fn refresh(&mut self) {
        let m = stamp(&self.files.settings);
        if m != self.settings.0 || m.is_none() {
            self.settings = (m, store::read_json(&self.files.settings).unwrap_or_default());
        }
        let m = stamp(&self.files.devices);
        if m != self.devices.0 || m.is_none() {
            self.devices = (m, store::read_json(&self.files.devices).unwrap_or_default());
        }
    }

    /// Change the devices: lock, re-read the file (whatever the cache says), apply, write if changed.
    pub fn mutate<R>(&mut self, f: impl FnOnce(&mut Vec<Device>) -> R) -> R {
        let lock = DevicesLock::take(&self.files.devices_lock);
        if let Err(e) = &lock {
            tracing::error!("devices lock: {e:#}");
        }
        let mut file = match store::read_json::<DevicesFile>(&self.files.devices) {
            Ok(f) => f,
            Err(e) => {
                tracing::error!("reading devices: {e:#}");
                self.devices.1.clone()
            }
        };
        let before = file.devices.clone();
        let r = f(&mut file.devices);
        if file.devices != before {
            if let Err(e) = store::write_json(&self.files.devices, &file) {
                tracing::error!("saving devices: {e}");
            }
        }
        self.devices = (stamp(&self.files.devices), file);
        drop(lock);
        r
    }

    pub fn password_set(&mut self) -> bool {
        self.refresh();
        self.settings.1.password_hash.is_some()
    }

    /// Sign in with the password; a valid pair code makes the device approved at once.
    /// Returns the cookie value (`<id>.<secret>`) on success.
    pub fn sign_in(&mut self, password: &str, pair_code: Option<&str>, name: &str, ip: &str) -> SignIn {
        self.sign_in_with(password, pair_code, name, ip, false)
    }

    /// `code_alone`: an empty password plus a valid pair code is enough.
    pub fn sign_in_with(&mut self, password: &str, pair_code: Option<&str>, name: &str, ip: &str, code_alone: bool) -> SignIn {
        if !self.limiter.allow(ip) {
            return SignIn::RateLimited;
        }
        self.refresh();
        let Some(hash) = self.settings.1.password_hash.clone() else { return SignIn::NoPassword };
        let code = pair_code.filter(|c| !c.is_empty());
        let approved = match code {
            Some(c) if code_alone && password.is_empty() => {
                if !self.files.take_pair_code(c).unwrap_or(false) {
                    return SignIn::BadPairCode;
                }
                true
            }
            _ => {
                if !verify_password(&hash, password) {
                    return SignIn::BadPassword;
                }
                code.is_some_and(|c| self.files.take_pair_code(c).unwrap_or(false))
            }
        };
        let id = device_id();
        let secret = random_token(32);
        let now = Utc::now();
        let device = Device {
            id: id.clone(),
            name: kl_parsers::text::truncate_chars(name.trim(), 60),
            key_hash: sha256_hex(secret.as_bytes()),
            status: if approved { DeviceStatus::Approved } else { DeviceStatus::Pending },
            created_at: now,
            last_seen_at: now,
            last_ip: ip.to_string(),
            push: None,
            push_gone: Vec::new(),
            may_commit: false,
        };
        self.mutate(|ds| ds.push(device));
        let cookie = format!("{id}.{secret}");
        if approved {
            SignIn::Approved(cookie)
        } else {
            SignIn::Pending(cookie)
        }
    }

    /// Device for a cookie value, if the secret matches and it has not expired.
    pub fn device(&mut self, cookie: &str, ip: &str) -> Option<Device> {
        let (id, secret) = cookie.split_once('.')?;
        self.refresh();
        let h = sha256_hex(secret.as_bytes());
        let now = Utc::now();
        let idx = self.devices.1.devices.iter().position(|d| d.id == id && ct_eq(&d.key_hash, &h))?;
        let d = &self.devices.1.devices[idx];
        if now.signed_duration_since(d.last_seen_at) > chrono::Duration::days(SESSION_DAYS) {
            return None;
        }
        let stale = now.signed_duration_since(d.last_seen_at) > chrono::Duration::minutes(5) || d.last_ip != ip;
        if !stale {
            return Some(d.clone());
        }
        // Written on a fresh read under the lock: a device revoked meanwhile stays revoked (and is refused).
        let id = id.to_string();
        self.mutate(|ds| {
            let d = ds.iter_mut().find(|d| d.id == id)?;
            d.last_seen_at = now;
            d.last_ip = ip.to_string();
            Some(d.clone())
        })
    }

    pub fn sign_out(&mut self, id: &str) {
        self.mutate(|ds| ds.retain(|d| d.id != id));
    }

    pub fn devices(&mut self) -> Vec<Device> {
        self.refresh();
        self.devices.1.devices.clone()
    }

    /// Change one device and save. False when there is no such device (revoked meanwhile).
    pub fn update_device(&mut self, id: &str, f: impl FnOnce(&mut Device)) -> bool {
        self.mutate(|ds| ds.iter_mut().find(|d| d.id == id).map(f).is_some())
    }

    /// A device that may still receive pushes: it exists, is approved and its sign-in has not expired.
    pub fn push_target(&mut self, id: &str) -> Option<Device> {
        self.refresh();
        let d = self.devices.1.devices.iter().find(|d| d.id == id)?;
        let fresh = Utc::now().signed_duration_since(d.last_seen_at) <= chrono::Duration::days(SESSION_DAYS);
        (d.status == DeviceStatus::Approved && fresh).then(|| d.clone())
    }
}

/// Sign-in attempts: 8 per minute per IP, 60 per hour overall (Shed's limits).
#[derive(Default)]
pub struct RateLimiter {
    per_ip: HashMap<String, VecDeque<Instant>>,
    global: VecDeque<Instant>,
}

impl RateLimiter {
    pub fn allow(&mut self, ip: &str) -> bool {
        let now = Instant::now();
        let minute = Duration::from_secs(60);
        let hour = Duration::from_secs(3600);
        while self.global.front().is_some_and(|t| now.duration_since(*t) > hour) {
            self.global.pop_front();
        }
        let q = self.per_ip.entry(ip.to_string()).or_default();
        while q.front().is_some_and(|t| now.duration_since(*t) > minute) {
            q.pop_front();
        }
        if q.len() >= 8 || self.global.len() >= 60 {
            return false;
        }
        q.push_back(now);
        self.global.push_back(now);
        if self.per_ip.len() > 10_000 {
            self.per_ip.retain(|_, q| !q.is_empty());
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, AuthState) {
        let t = tempfile::tempdir().unwrap();
        let paths = Paths::with(t.path().join("d"), t.path());
        paths.ensure().unwrap();
        let st = AuthState::new(&paths);
        (t, st)
    }

    #[test]
    fn password_rules_and_verify() {
        assert!(hash_password("short").is_err());
        let h = hash_password("correct horse").unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(verify_password(&h, "correct horse"));
        assert!(!verify_password(&h, "wrong horse!"));
        assert!(!verify_password("garbage", "x"));
    }

    #[test]
    fn sign_in_pending_then_cli_approve() {
        let (_t, mut st) = setup();
        assert_eq!(st.sign_in("whatever1", None, "phone", "1.1.1.1"), SignIn::NoPassword);
        st.files.set_password("correct horse").unwrap();
        assert_eq!(st.sign_in("nope nope", None, "phone", "1.1.1.1"), SignIn::BadPassword);
        let SignIn::Pending(cookie) = st.sign_in("correct horse", None, "phone", "1.1.1.1") else { panic!() };
        let d = st.device(&cookie, "1.1.1.1").unwrap();
        assert_eq!(d.status, DeviceStatus::Pending);
        // CLI approves (writes the file); server sees it on next request.
        std::thread::sleep(std::time::Duration::from_millis(20));
        st.files.approve(&d.id[..4]).unwrap();
        assert_eq!(st.device(&cookie, "1.1.1.1").unwrap().status, DeviceStatus::Approved);
        // Wrong secret, unknown id.
        assert!(st.device(&format!("{}.bad", d.id), "1.1.1.1").is_none());
        assert!(st.device("nodot", "1.1.1.1").is_none());
        st.sign_out(&d.id);
        assert!(st.device(&cookie, "1.1.1.1").is_none());
    }

    #[test]
    fn pair_code_approves_once() {
        let (_t, mut st) = setup();
        st.files.set_password("correct horse").unwrap();
        let code = st.files.new_pair_code().unwrap();
        assert!(matches!(st.sign_in("correct horse", Some(&code), "p1", "ip1"), SignIn::Approved(_)));
        assert!(matches!(st.sign_in("correct horse", Some(&code), "p2", "ip2"), SignIn::Pending(_)), "single use");
        assert!(!st.files.take_pair_code("made-up").unwrap());
    }

    #[test]
    fn device_ids_never_look_like_an_option() {
        for _ in 0..2000 {
            let id = device_id();
            assert!(id.starts_with(|c: char| c.is_ascii_alphanumeric()), "{id}");
            assert_eq!(id.len(), 12);
        }
    }

    #[test]
    fn rate_limit_per_ip() {
        let mut r = RateLimiter::default();
        for _ in 0..8 {
            assert!(r.allow("a"));
        }
        assert!(!r.allow("a"));
        assert!(r.allow("b"));
    }

    #[test]
    fn secrets_are_not_stored() {
        let (t, mut st) = setup();
        st.files.set_password("correct horse").unwrap();
        let SignIn::Pending(cookie) = st.sign_in("correct horse", None, "phone", "ip") else { panic!() };
        let secret = cookie.split_once('.').unwrap().1;
        let on_disk = fs::read_to_string(t.path().join("d/devices.json")).unwrap();
        assert!(!on_disk.contains(secret));
        let settings = fs::read_to_string(t.path().join("d/settings.json")).unwrap();
        assert!(!settings.contains("correct horse"));
    }
}
