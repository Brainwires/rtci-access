//! Encrypted, device-local key→value settings store for the host daemon.
//!
//! Holds secret host settings — the rendezvous `token`, the connection
//! `password`, and any future keys — encrypted at rest under a key derived from
//! the device identity (HKDF; see [`DeviceIdentity::derive_subkey`]). It therefore
//! needs no separate passphrase and is as protected as the identity key file
//! itself. Managed from the CLI via `rmdd set <key> <value>`.
//!
//! On-disk format: `MAGIC ‖ nonce(24) ‖ XChaCha20-Poly1305(serde_json(map))`.

use crate::identity::DeviceIdentity;
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

/// HKDF info string binding the store key to its purpose (domain separation).
const SETTINGS_INFO: &[u8] = b"rmd-settings-v1";
/// File magic for the encrypted settings blob.
const MAGIC: &[u8; 4] = b"RSS1";
const NONCE_LEN: usize = 24;

/// Well-known setting keys.
pub const KEY_TOKEN: &str = "token";
pub const KEY_PASSWORD: &str = "password";
/// Rendezvous signaling WebSocket URL (e.g. `wss://reachmy.dev/ws`). When set,
/// the host uses rendezvous mode with the stored `token`.
pub const KEY_RENDEZVOUS_URL: &str = "rendezvous_url";

/// Video encode parameters. Each overrides its `RMD_*` env default when set, so
/// they can be tuned persistently via `rmdd set <key> <value>` (e.g.
/// `rmdd set fps 20` on a weak link).
pub const KEY_FPS: &str = "fps";
pub const KEY_WIDTH: &str = "width";
pub const KEY_HEIGHT: &str = "height";
pub const KEY_BITRATE: &str = "bitrate";

/// Wayland xdg-desktop-portal ScreenCast restore token. Persisted so the host
/// re-grants screen capture without re-prompting the user each session. Written
/// by the host at runtime (not via `rmdd set`); may be rotated by the portal.
pub const KEY_SCREENCAST_RESTORE_TOKEN: &str = "screencast_restore_token";

/// Wayland capture source: `monitor` (dual-use — captures the real display, shown
/// both locally and remotely) or `virtual` (headless — a virtual monitor that
/// survives with no physical display). Ignored on X11/macOS. Default `monitor`.
pub const KEY_CAPTURE_SOURCE: &str = "capture_source";

/// The native viewer: also accept a classical (not post-quantum) DTLS key
/// exchange from the host. Off by default: the viewer accepts only a
/// post-quantum hybrid (`ViewerConfig::require_post_quantum`). Read with
/// [`allow_classical_key_exchange`]; `true`/`1`/`yes`/`on` turn it on.
pub const KEY_ALLOW_CLASSICAL_KEY_EXCHANGE: &str = "allow_classical_key_exchange";

/// The setting's name until this release, when it also allowed classical v1
/// pairing (removed, L10). Still read as an alias of
/// [`KEY_ALLOW_CLASSICAL_KEY_EXCHANGE`] for one release when the new key is
/// absent; writers set the new key and remove this one.
pub const LEGACY_KEY_ALLOW_CLASSICAL_PAIRING: &str = "allow_classical_pairing";

/// Whether [`KEY_ALLOW_CLASSICAL_KEY_EXCHANGE`] is on in `store` (default off).
/// The new key wins when present; otherwise the legacy
/// [`LEGACY_KEY_ALLOW_CLASSICAL_PAIRING`] value is used.
pub fn allow_classical_key_exchange(store: &SettingsStore) -> bool {
    store
        .get(KEY_ALLOW_CLASSICAL_KEY_EXCHANGE)
        .or_else(|| store.get(LEGACY_KEY_ALLOW_CLASSICAL_PAIRING))
        .is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "true" | "1" | "yes" | "on"
            )
        })
}

/// In-memory view of the settings, persisted as one encrypted blob.
///
/// Values are held in [`Zeroizing`] strings (L9): the token and the connection
/// password live here unwrapped for the process lifetime, and a value replaced by
/// [`set`](Self::set), dropped by [`remove`](Self::remove) or by dropping the
/// store is scrubbed from memory rather than left in freed heap.
#[derive(Default)]
pub struct SettingsStore {
    map: BTreeMap<String, Zeroizing<String>>,
}

impl SettingsStore {
    /// Default store path: `<config_dir>/settings.enc` (alongside `identity.key`).
    pub fn default_path() -> PathBuf {
        config_dir().join("settings.enc")
    }

    /// Load and decrypt the store at `path` using a key derived from `identity`.
    /// A missing file yields an empty store; a present-but-undecryptable file is
    /// an error (wrong identity or corruption).
    pub fn load(identity: &DeviceIdentity, path: &Path) -> anyhow::Result<Self> {
        let blob = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            map: decrypt(identity, &blob)?,
        })
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.map.get(key).map(|v| v.as_str())
    }

    /// Set `key`; a previous value is zeroized as it is dropped.
    pub fn set(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.map.insert(key.into(), Zeroizing::new(value.into()));
    }

    /// Remove `key`; returns whether it was present.
    pub fn remove(&mut self, key: &str) -> bool {
        self.map.remove(key).is_some()
    }

    /// The setting keys currently stored (sorted). Values are never exposed here.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.map.keys().map(String::as_str)
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Encrypt and atomically write the store to `path` (dir created; file 0600,
    /// unique temp + fsync + rename via [`crate::identity::atomic_write_secret`]).
    pub fn save(&self, identity: &DeviceIdentity, path: &Path) -> anyhow::Result<()> {
        let blob = encrypt(identity, &self.map)?;
        crate::identity::atomic_write_secret(path, &blob)
    }
}

/// Exclusive advisory lock over the settings file for the guard's lifetime.
///
/// Callers hold it across a whole load-modify-save so a concurrent writer (the
/// host's automatic restore-token refresh vs. a `rmdd set`) can't interleave and
/// silently drop one update (M4). The lock is released when the guard drops.
#[must_use = "the lock is released as soon as the guard is dropped"]
pub struct SettingsLock {
    #[cfg(unix)]
    _file: std::fs::File,
}

/// Acquire the settings lock, blocking until it's available. On non-unix targets
/// this is a no-op guard (advisory locking is unix-only here).
pub fn lock(path: &Path) -> anyhow::Result<SettingsLock> {
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let lock_path = path.with_extension("lock");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)?;
        // SAFETY: valid fd from `file`; LOCK_EX blocks until we hold the lock.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(SettingsLock { _file: file })
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(SettingsLock {})
    }
}

fn encrypt(
    identity: &DeviceIdentity,
    map: &BTreeMap<String, Zeroizing<String>>,
) -> anyhow::Result<Vec<u8>> {
    let key = identity.derive_subkey(SETTINGS_INFO);
    let cipher = XChaCha20Poly1305::new(key.as_ref().into());
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::getrandom(&mut nonce).map_err(|e| anyhow::anyhow!("getrandom: {e}"))?;
    // The plaintext holds secrets — scrub it after encrypting.
    let view: BTreeMap<&str, &str> = map.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let pt = Zeroizing::new(serde_json::to_vec(&view)?);
    let ct = cipher
        .encrypt(XNonce::from_slice(&nonce), pt.as_slice())
        .map_err(|_| anyhow::anyhow!("settings encryption failed"))?;
    let mut out = Vec::with_capacity(4 + NONCE_LEN + ct.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

fn decrypt(
    identity: &DeviceIdentity,
    blob: &[u8],
) -> anyhow::Result<BTreeMap<String, Zeroizing<String>>> {
    let header = 4 + NONCE_LEN;
    anyhow::ensure!(
        blob.len() > header && &blob[..4] == MAGIC,
        "not a settings file"
    );
    let nonce = &blob[4..header];
    let ct = &blob[header..];
    let key = identity.derive_subkey(SETTINGS_INFO);
    let cipher = XChaCha20Poly1305::new(key.as_ref().into());
    let pt = Zeroizing::new(cipher.decrypt(XNonce::from_slice(nonce), ct).map_err(|_| {
        anyhow::anyhow!("cannot decrypt settings (wrong identity or corrupt file)")
    })?);
    // Each value `String` moves into its `Zeroizing` wrapper (no copy left behind).
    let map: BTreeMap<String, String> = serde_json::from_slice(&pt)?;
    Ok(map
        .into_iter()
        .map(|(k, v)| (k, Zeroizing::new(v)))
        .collect())
}

/// The directory holding this host's identity, settings, and token.
///
/// Resolution order:
/// 1. `RMD_STATE_DIR` — used verbatim (no `rmd` suffix). The **system-mode
///    broker** points this at `/var/lib/rmd`, a path owned by the dedicated `rmd`
///    user rather than any human's home. This must be checked first so a broker
///    running as `rmd` (which may still have a `$HOME`/`XDG_CONFIG_HOME`) reads
///    the system store, not a stray per-user one.
/// 2. `$XDG_CONFIG_HOME/rmd` if set.
/// 3. `$HOME/.config/rmd`.
///
/// All four secret locations (settings.enc, identity.key, token, authorized_keys)
/// derive from this, so the broker and CLI agree on where state lives.
pub fn config_dir() -> PathBuf {
    if let Ok(state) = std::env::var("RMD_STATE_DIR")
        && !state.is_empty()
    {
        return PathBuf::from(state);
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("rmd");
    }
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA")
            && !appdata.is_empty()
        {
            return PathBuf::from(appdata).join("rmd");
        }
        if let Ok(profile) = std::env::var("USERPROFILE")
            && !profile.is_empty()
        {
            return PathBuf::from(profile).join(".config").join("rmd");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".config").join("rmd")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::DeviceIdentity;

    fn temp_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rmd-settings-{}-{}.enc", std::process::id(), tag))
    }

    #[test]
    fn roundtrip_and_wrong_identity_fails() {
        let id = DeviceIdentity::generate().unwrap();
        let path = temp_path("roundtrip");
        let _ = std::fs::remove_file(&path);

        let mut s = SettingsStore::default();
        assert!(
            !allow_classical_key_exchange(&s),
            "a classical key exchange is off by default"
        );
        s.set(KEY_ALLOW_CLASSICAL_KEY_EXCHANGE, "true");
        assert!(allow_classical_key_exchange(&s));
        s.set(KEY_ALLOW_CLASSICAL_KEY_EXCHANGE, "false");
        assert!(!allow_classical_key_exchange(&s));
        s.remove(KEY_ALLOW_CLASSICAL_KEY_EXCHANGE);
        s.set(KEY_TOKEN, "tok-123");
        s.set(KEY_PASSWORD, "taco");
        s.save(&id, &path).unwrap();

        // Same identity → values decrypt.
        let loaded = SettingsStore::load(&id, &path).unwrap();
        assert_eq!(loaded.get(KEY_TOKEN), Some("tok-123"));
        assert_eq!(loaded.get(KEY_PASSWORD), Some("taco"));
        let keys: Vec<&str> = loaded.keys().collect();
        assert_eq!(keys, vec![KEY_PASSWORD, KEY_TOKEN]); // BTreeMap → sorted

        // A different identity cannot decrypt it.
        let other = DeviceIdentity::generate().unwrap();
        assert!(SettingsStore::load(&other, &path).is_err());

        // The blob is not plaintext.
        let raw = std::fs::read(&path).unwrap();
        assert!(!raw.windows(4).any(|w| w == b"taco"));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn missing_file_is_empty_and_remove_works() {
        let id = DeviceIdentity::generate().unwrap();
        let path = temp_path("missing");
        let _ = std::fs::remove_file(&path);

        let mut s = SettingsStore::load(&id, &path).unwrap();
        assert!(s.is_empty());
        s.set(KEY_PASSWORD, "x");
        assert!(s.remove(KEY_PASSWORD));
        assert!(!s.remove(KEY_PASSWORD));
    }

    /// The pre-rename key `allow_classical_pairing` is still honoured when the new
    /// key is absent, and the new key wins when both are set.
    #[test]
    fn legacy_allow_classical_pairing_is_an_alias() {
        let mut s = SettingsStore::default();
        s.set(LEGACY_KEY_ALLOW_CLASSICAL_PAIRING, "on");
        assert!(allow_classical_key_exchange(&s), "legacy key read as alias");
        s.set(KEY_ALLOW_CLASSICAL_KEY_EXCHANGE, "false");
        assert!(!allow_classical_key_exchange(&s), "the new key wins");
        s.remove(KEY_ALLOW_CLASSICAL_KEY_EXCHANGE);
        s.set(LEGACY_KEY_ALLOW_CLASSICAL_PAIRING, "false");
        s.set(KEY_ALLOW_CLASSICAL_KEY_EXCHANGE, "yes");
        assert!(allow_classical_key_exchange(&s), "the new key wins");
    }

    /// L9: values live in `Zeroizing` strings (scrubbed on overwrite, removal and
    /// drop), and the on-disk format did not change: a blob of a plain
    /// `{"key": "value"}` JSON map, as earlier versions wrote it, still loads.
    #[test]
    fn values_are_zeroizing_and_the_format_is_unchanged() {
        let mut s = SettingsStore::default();
        s.set(KEY_PASSWORD, "first");
        s.set(KEY_PASSWORD, "second");
        let held: &BTreeMap<String, Zeroizing<String>> = &s.map;
        assert_eq!(held.get(KEY_PASSWORD).map(|v| v.as_str()), Some("second"));

        let id = DeviceIdentity::generate().unwrap();
        let key = id.derive_subkey(SETTINGS_INFO);
        let cipher = XChaCha20Poly1305::new(key.as_ref().into());
        let nonce = [7u8; NONCE_LEN];
        let ct = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                br#"{"password":"pw","token":"tok"}"#.as_slice(),
            )
            .unwrap();
        let mut blob = MAGIC.to_vec();
        blob.extend_from_slice(&nonce);
        blob.extend_from_slice(&ct);
        let path = temp_path("legacy");
        std::fs::write(&path, &blob).unwrap();
        let loaded = SettingsStore::load(&id, &path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(loaded.get(KEY_PASSWORD), Some("pw"));
        assert_eq!(loaded.get(KEY_TOKEN), Some("tok"));
    }

    #[cfg(unix)]
    #[test]
    fn saved_file_is_0600() {
        use std::os::unix::fs::PermissionsExt;
        let id = DeviceIdentity::generate().unwrap();
        let path = temp_path("perms");
        let _ = std::fs::remove_file(&path);
        let mut s = SettingsStore::default();
        s.set(KEY_TOKEN, "t");
        s.save(&id, &path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = std::fs::remove_file(&path);
    }
}
