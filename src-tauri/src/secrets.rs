//! BYOK API keys + database key, stored in macOS Keychain / Windows Credential Manager / the
//! Linux Secret Service (GNOME Keyring, KWallet) via the `keyring` crate.
use anyhow::{bail, Result};

const SERVICE: &str = "com.flo.flow";
pub const PROVIDERS: &[&str] = &["openai", "anthropic", "gemini", "groq", "openrouter", "slack", "minimax", "qwen", "ollama_cloud", "hermes_slack_bot", "hermes_slack_app", "sarvam", "google"];

fn entry(name: &str) -> Result<keyring::Entry> {
    Ok(keyring::Entry::new(SERVICE, name)?)
}

// ---------------------------------------------------------------------------------------------
// One Keychain item for everything (macOS).
//
// Flo is signed without an Apple Team ID, so macOS ties each Keychain item to the exact build
// that may read it. Every update is a new build, and before this change each secret (database
// key, account token, sync key, hook token, every API key) was its own item, so one update meant
// one password prompt per item. Now all of them live in a single "vault" item, read once per run
// and kept in memory: at most one prompt after an update, and none in between.
// Windows and Linux keep one entry per secret (no such prompts there, and Windows caps an entry
// at 2.5 KB).
// ---------------------------------------------------------------------------------------------

#[cfg(target_os = "macos")]
const VAULT: &str = "vault";

/// Names that used to be separate Keychain items, copied into the vault on first run.
#[cfg(target_os = "macos")]
fn legacy_names() -> Vec<String> {
    let mut v: Vec<String> = ["db-key", "claude-hook-token", "account-token", "sync-key"].iter().map(|s| s.to_string()).collect();
    v.extend(PROVIDERS.iter().map(|p| format!("api-key:{p}")));
    v
}

/// Builds the vault from the old per-secret items (empty values are skipped).
pub(crate) fn collect_legacy(names: &[String], mut read: impl FnMut(&str) -> Option<String>) -> std::collections::HashMap<String, String> {
    names.iter().filter_map(|n| read(n).filter(|v| !v.is_empty()).map(|v| (n.clone(), v))).collect()
}

#[cfg(target_os = "macos")]
static VAULT_MAP: parking_lot::Mutex<Option<std::collections::HashMap<String, String>>> = parking_lot::Mutex::new(None);

#[cfg(target_os = "macos")]
fn with_vault<T>(f: impl FnOnce(&mut std::collections::HashMap<String, String>) -> Result<T>) -> Result<T> {
    let mut g = VAULT_MAP.lock();
    if g.is_none() {
        let e = entry(VAULT)?;
        let map = match e.get_password() {
            // a vault we can't read must never look empty (that would mint a new database key)
            Ok(json) => serde_json::from_str(&json).map_err(|e| anyhow::anyhow!("Keychain vault is unreadable: {e}"))?,
            Err(keyring::Error::NoEntry) => {
                // First run with the vault: copy the old items in (their last prompts, once).
                // The old items are left in place, so nothing can be lost if this is interrupted.
                let m = collect_legacy(&legacy_names(), |n| entry(n).ok()?.get_password().ok());
                e.set_password(&serde_json::to_string(&m)?)?;
                m
            }
            Err(err) => return Err(err.into()),
        };
        *g = Some(map);
    }
    f(g.as_mut().expect("vault loaded"))
}

#[cfg(target_os = "macos")]
fn save_vault(m: &std::collections::HashMap<String, String>) -> Result<()> {
    entry(VAULT)?.set_password(&serde_json::to_string(m)?)?;
    Ok(())
}

/// Read a secret. Err = no keychain (or the user denied it); Ok(None) = not set.
fn raw_get(name: &str) -> Result<Option<String>> {
    #[cfg(target_os = "macos")]
    {
        with_vault(|m| Ok(m.get(name).cloned()))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let kr = entry(name).and_then(|e| match e.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.into()),
        });
        // Linux without a keyring: what was saved to the private file instead
        #[cfg(target_os = "linux")]
        if !matches!(kr, Ok(Some(_))) {
            if let Some(v) = fallback::path().and_then(|p| file_get(&p, name)) {
                return Ok(Some(v));
            }
        }
        kr
    }
}

fn raw_set(name: &str, value: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        with_vault(|m| {
            let prev = m.insert(name.to_string(), value.to_string());
            save_vault(m).inspect_err(|_| {
                match prev {
                    Some(p) => m.insert(name.to_string(), p),
                    None => m.remove(name),
                };
            })
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        match entry(name).and_then(|e| Ok(e.set_password(value)?)) {
            Ok(()) => {
                // Linux: a Secret Service that accepts the write but can't give it back (a keyring
                // daemon started without an unlocked login collection answers "no result found")
                // lost the sign-in at every restart. Read it back; keep the private file copy when
                // the keyring can't return it.
                #[cfg(target_os = "linux")]
                if let Some(p) = fallback::path() {
                    let readable = entry(name).ok().and_then(|e| e.get_password().ok()).as_deref() == Some(value);
                    if readable || name == "db-key" {
                        let _ = file_delete(&p, name);
                    } else {
                        log::warn!("keyring stored {name} but can't read it back; keeping a private file copy");
                        return file_set(&p, name, value);
                    }
                }
                Ok(())
            }
            // Linux with no Secret Service (no GNOME Keyring / KWallet: i3, sway, minimal
            // installs, containers): keep it in a private file in the app data folder instead of
            // failing. Sign-in used to be impossible there ("Sign-in: Platform secure storage
            // failure"). The database key keeps its own rules (db_key).
            #[cfg(target_os = "linux")]
            Err(err) if name != "db-key" && fallback::path().is_some() => {
                log::warn!("no keyring ({err}); keeping {name} in a private file");
                file_set(&fallback::path().expect("checked"), name, value)
            }
            Err(e) => Err(e),
        }
    }
}

fn raw_delete(name: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        with_vault(|m| match m.remove(name) {
            Some(_) => save_vault(m),
            None => Ok(()),
        })?;
        // also drop the pre-vault item, so a removed key can't come back from it
        let _ = entry(name).and_then(|e| Ok(e.delete_credential()));
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        #[cfg(target_os = "linux")]
        let in_file = fallback::path().map(|p| file_delete(&p, name).unwrap_or(false)).unwrap_or(false);
        #[cfg(not(target_os = "linux"))]
        let in_file = false;
        match entry(name).and_then(|e| Ok(e.delete_credential()?)) {
            Ok(()) => Ok(()),
            Err(e) if matches!(e.downcast_ref::<keyring::Error>(), Some(keyring::Error::NoEntry)) => Ok(()),
            Err(_) if in_file => Ok(()),
            Err(e) => Err(e),
        }
    }
}

// ── Linux without a keyring: a private file (0600) in the app data folder ─────────────────────

#[cfg(target_os = "linux")]
mod fallback {
    static DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    pub fn init(dir: &std::path::Path) {
        let _ = DIR.set(dir.to_path_buf());
    }
    pub fn path() -> Option<std::path::PathBuf> {
        DIR.get().map(|d| d.join(".secrets.json"))
    }
}

/// Where secrets go when the system has no keyring (Linux). Call once at start.
pub fn init_fallback(data_dir: &std::path::Path) {
    #[cfg(target_os = "linux")]
    fallback::init(data_dir);
    let _ = data_dir;
}

fn file_map(path: &std::path::Path) -> std::collections::HashMap<String, String> {
    std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn file_get(path: &std::path::Path, name: &str) -> Option<String> {
    file_map(path).remove(name).filter(|v| !v.is_empty())
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn file_set(path: &std::path::Path, name: &str, value: &str) -> Result<()> {
    // a file that is there but can't be parsed must not be replaced by one holding only this
    // secret: that would silently drop every other key
    if std::fs::read_to_string(path).is_ok_and(|s| !s.trim().is_empty() && serde_json::from_str::<std::collections::HashMap<String, String>>(&s).is_err()) {
        bail!("The saved-keys file is damaged ({}). Move it away and add your keys again.", path.display());
    }
    let mut m = file_map(path);
    m.insert(name.to_string(), value.to_string());
    write_private(path, &serde_json::to_string(&m)?)
}

/// true when it was there
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn file_delete(path: &std::path::Path, name: &str) -> Result<bool> {
    let mut m = file_map(path);
    if m.remove(name).is_none() {
        return Ok(false);
    }
    write_private(path, &serde_json::to_string(&m)?)?;
    Ok(true)
}

/// Keys read once per run (each Keychain read can trigger a macOS prompt).
static CACHE: parking_lot::Mutex<Option<std::collections::HashMap<String, String>>> = parking_lot::Mutex::new(None);

pub fn set_api_key(provider: &str, key: &str) -> Result<()> {
    if !PROVIDERS.contains(&provider) {
        bail!("unknown provider {provider}");
    }
    let key = key.trim();
    if key.is_empty() {
        bail!("empty key");
    }
    raw_set(&format!("api-key:{provider}"), key)?;
    CACHE.lock().get_or_insert_with(Default::default).insert(provider.to_string(), key.to_string());
    Ok(())
}

/// Tests only (the screen eval's live run): use this key for `provider` without the keychain.
#[cfg(test)]
pub fn use_key_for_tests(provider: &str, key: &str) {
    CACHE.lock().get_or_insert_with(Default::default).insert(provider.to_string(), key.to_string());
}

pub fn get_api_key(provider: &str) -> Option<String> {
    if let Some(k) = CACHE.lock().as_ref().and_then(|m| m.get(provider).cloned()) {
        return Some(k);
    }
    let k = raw_get(&format!("api-key:{provider}")).ok()??;
    CACHE.lock().get_or_insert_with(Default::default).insert(provider.to_string(), k.clone());
    Some(k)
}

/// Like get_api_key but never hangs the caller on a pending Keychain prompt.
pub async fn get_api_key_async(provider: &str) -> anyhow::Result<Option<String>> {
    if let Some(k) = CACHE.lock().as_ref().and_then(|m| m.get(provider).cloned()) {
        return Ok(Some(k));
    }
    let p = provider.to_string();
    match tokio::time::timeout(std::time::Duration::from_secs(25), tokio::task::spawn_blocking(move || get_api_key(&p))).await {
        Ok(Ok(k)) => Ok(k),
        Ok(Err(e)) => Err(e.into()),
        Err(_) if cfg!(target_os = "macos") => anyhow::bail!(
            "macOS is asking whether Flo may use your saved {provider} key. Click “Always Allow” in the Keychain prompt (it may be behind other windows)."
        ),
        Err(_) => anyhow::bail!("Your system keyring didn't answer for the saved {provider} key. If it asked to be unlocked, unlock it and try again."),
    }
}

pub fn delete_api_key(provider: &str) -> Result<()> {
    if let Some(m) = CACHE.lock().as_mut() {
        m.remove(provider);
    }
    raw_delete(&format!("api-key:{provider}"))
}

fn random_hex32() -> String {
    use rand::RngCore;
    let mut b = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn write_private(path: &std::path::Path, s: &str) -> Result<()> {
    use std::io::Write;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    // written next to the file (private from the first byte) and renamed over it, so a crash
    // mid-write can't leave half a file of keys
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let written = (|| -> Result<()> {
        let mut f = o.open(&tmp)?;
        f.write_all(s.as_bytes())?;
        f.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// Generic named secret in the keychain (e.g. the account token).
pub fn set_secret(name: &str, value: &str) -> Result<()> {
    raw_set(name, value)
}

pub fn get_secret(name: &str) -> Option<String> {
    raw_get(name).ok().flatten().filter(|s| !s.is_empty())
}

pub fn delete_secret(name: &str) -> Result<()> {
    raw_delete(name)
}

/// The database key as a pre-vault Keychain item (macOS only; elsewhere the entry is the store).
fn legacy_db_key() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        entry("db-key").ok()?.get_password().ok().filter(|k| k.len() == 64)
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// 32-byte hex key for SQLCipher; created on first run.
///
/// Keychain first. A private key file (`.dbkey`, 0600) is used only when it already exists, or —
/// for a fresh install on a machine with no keychain service at all (CI, headless Linux) — created.
/// It never replaces an existing key, so a temporary keychain hiccup can't orphan the database.
pub fn db_key(data_dir: &std::path::Path, db_exists: bool) -> Result<String> {
    let file = data_dir.join(".dbkey");
    if let Ok(k) = std::fs::read_to_string(&file) {
        if k.trim().len() == 64 {
            return Ok(k.trim().to_string());
        }
    }
    match raw_get("db-key").and_then(|v| match v {
        Some(k) if k.len() == 64 => Ok(k),
        // never mint a new key while an older Keychain item still holds one
        _ if legacy_db_key().is_some() => {
            let k = legacy_db_key().expect("checked");
            raw_set("db-key", &k)?;
            Ok(k)
        }
        _ => {
            let k = random_hex32();
            raw_set("db-key", &k)?;
            Ok(k)
        }
    }) {
        Ok(k) => Ok(k),
        Err(err) if !db_exists => {
            log::warn!("no keychain ({err}); using a private key file for the new database");
            let k = random_hex32();
            write_private(&file, &k)?;
            Ok(k)
        }
        Err(err) => Err(err),
    }
}

static HOOK_TOKEN: parking_lot::Mutex<Option<String>> = parking_lot::Mutex::new(None);

/// Random token used to authenticate Claude Code hook calls to the local listener.
/// Falls back to an in-memory token if there's no keychain (hooks then refresh on start).
pub fn hook_token() -> Result<String> {
    if let Some(t) = HOOK_TOKEN.lock().clone() {
        return Ok(t);
    }
    let t = match raw_get("claude-hook-token").and_then(|v| match v {
        Some(k) if !k.is_empty() => Ok(k),
        _ => {
            let k = uuid::Uuid::new_v4().simple().to_string();
            raw_set("claude-hook-token", &k)?;
            Ok(k)
        }
    }) {
        Ok(t) => t,
        Err(err) => {
            log::warn!("no keychain for hook token ({err}); using a session token");
            uuid::Uuid::new_v4().simple().to_string()
        }
    };
    *HOOK_TOKEN.lock() = Some(t.clone());
    Ok(t)
}

/// Are two secrets equal? Takes the same time wherever they differ (no early exit), so a caller
/// can't learn a token byte by byte from how long the answer takes.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

#[cfg(test)]
mod ct_tests {
    #[test]
    fn secrets_compare_exactly() {
        assert!(super::ct_eq(b"abc123", b"abc123"));
        assert!(!super::ct_eq(b"abc123", b"abc124"));
        assert!(!super::ct_eq(b"abc123", b"abc12"));
        assert!(!super::ct_eq(b"", b""), "an empty token never matches");
    }
}

#[cfg(test)]
mod file_fallback_tests {
    #[test]
    fn set_get_delete_in_a_private_file() {
        let dir = std::env::temp_dir().join(format!("flo-secrets-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(".secrets.json");
        assert_eq!(super::file_get(&p, "account-token"), None);
        super::file_set(&p, "account-token", "tok").unwrap();
        super::file_set(&p, "api-key:openai", "sk").unwrap();
        assert_eq!(super::file_get(&p, "account-token").as_deref(), Some("tok"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(super::file_delete(&p, "account-token").unwrap());
        assert!(!super::file_delete(&p, "account-token").unwrap());
        assert_eq!(super::file_get(&p, "account-token"), None);
        assert_eq!(super::file_get(&p, "api-key:openai").as_deref(), Some("sk"));
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod vault_tests {
    use super::collect_legacy;

    #[test]
    fn copies_only_present_non_empty_items() {
        let names: Vec<String> = ["db-key", "account-token", "sync-key", "api-key:openai"].iter().map(|s| s.to_string()).collect();
        let m = collect_legacy(&names, |n| match n {
            "db-key" => Some("a".repeat(64)),
            "account-token" => Some(String::new()),
            "api-key:openai" => Some("sk-test".into()),
            _ => None,
        });
        assert_eq!(m.len(), 2);
        assert_eq!(m["db-key"], "a".repeat(64));
        assert_eq!(m["api-key:openai"], "sk-test");
        assert!(!m.contains_key("account-token"));
    }
}

#[cfg(test)]
mod file_store_tests {
    use super::*;

    #[test]
    fn the_keys_file_is_private_replaced_whole_and_never_clobbered_when_damaged() {
        let dir = std::env::temp_dir().join(format!("flo-secrets-test-{}", random_hex32()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".secrets.json");
        file_set(&path, "api-key:a", "one").unwrap();
        file_set(&path, "api-key:b", "two").unwrap();
        assert_eq!(file_get(&path, "api-key:a").as_deref(), Some("one"));
        assert_eq!(file_get(&path, "api-key:b").as_deref(), Some("two"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // no temporary copy of the keys is left behind
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).collect();
        assert_eq!(left, vec![".secrets.json".to_string()]);
        // a damaged file is reported, not replaced by a file holding only the new key
        std::fs::write(&path, "{\"api-key:a\": \"one\", \"api-").unwrap();
        assert!(file_set(&path, "api-key:c", "three").is_err());
        assert!(std::fs::read_to_string(&path).unwrap().contains("api-key:a"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
