//! Which phones may act on this computer.
//!
//! The account session alone used to be enough: anything queued on the account server as a "phone
//! action" was applied here, so a stolen session (or the server itself) could Allow a Claude Code
//! prompt or send text into a session. Now acting needs a secret that is created HERE when the user
//! pairs a phone and reaches the phone only through the QR code on this screen:
//!
//! * "Pair your Android phone" makes a random key (`kid` + 32 bytes) and adds it to the QR payload
//!   (`…&kid=<kid>&k=<key>`). It is never sent to the account server.
//! * The phone signs every action with it: HMAC-SHA256 over
//!   `"flo-action-v1\n" + kid + "\n" + ts + "\n" + nonce + "\n" + body`, where `body` is the JSON text
//!   `{"kind":…,"target":…,"value":…}`. The server only carries that proof along.
//! * This module checks the proof (known key, fresh timestamp, unused nonce, MAC) and hands back the
//!   action from the SIGNED body. Without a valid proof only `todo_done` / `todo_reopen` still work
//!   (phones paired before this keep ticking to-dos off); approvals, replies, choices and settings
//!   are refused with a message telling the user to pair again.
//! * A key counts as paired once the phone has proved it holds it (`hello`, or any signed action).
//!   The computer's snapshot is published only while Away with such a phone (phone_state.rs).
//!
//! The keys live in `<data>/phone-trust.json`, owner-only (0600), and are forgotten on sign-out.
//! The contract for the phone app is in docs/mobile-api.md ("Who may act on the computer").
use crate::phone_state::PhoneAction;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

const FILE: &str = "phone-trust.json";
/// A key shown in a QR nobody scanned is dropped after this long (the pairing code lives 5 minutes).
pub const UNCONFIRMED_TTL_SECS: u64 = 15 * 60;
/// A signed action may be this old (the server drops actions after 10 minutes) …
pub const MAX_AGE_SECS: u64 = 15 * 60;
/// … and the phone's clock may run this far ahead.
pub const MAX_AHEAD_SECS: u64 = 5 * 60;
const MAX_KEYS: usize = 8;
const MAX_BODY: usize = 40_000;
const DOMAIN: &str = "flo-action-v1";

pub const NEEDS_PAIRING: &str = "This phone can't do that yet. On your computer open Flo, Settings, Pair your Android phone, and scan the code with the newest Flo on this phone.";
pub const UNKNOWN_KEY: &str = "This phone's pairing is no longer known to your computer. Pair it again from Flo's Settings.";
pub const BAD_PROOF: &str = "Your computer couldn't verify that this came from your paired phone.";
pub const STALE: &str = "That took too long to reach your computer (or this phone's clock is wrong). Try again.";
pub const REPLAYED: &str = "Your computer already handled that.";
pub const HELLO_OK: &str = "This phone can now approve and reply from Flo.";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Key {
    pub kid: String,
    /// base64url (no padding) of the 32 random bytes
    pub key: String,
    /// unix seconds
    pub created: u64,
    /// the phone has proved it holds this key
    #[serde(default)]
    pub confirmed: bool,
    /// the phone's name as it told us (signed), for the list in Settings
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Store {
    #[serde(default)]
    pub keys: Vec<Key>,
    /// (kid:nonce, ts) of proofs already used, kept while their timestamp is still acceptable
    #[serde(default)]
    pub seen: Vec<(String, u64)>,
}

/// The phone's signature, as the server hands it over with the action.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Proof {
    pub v: u32,
    pub kid: String,
    pub ts: u64,
    pub nonce: String,
    pub body: String,
    pub mac: String,
}

/// What the phone signed (the only thing acted on).
#[derive(Debug, Clone, PartialEq, Deserialize)]
struct Body {
    kind: String,
    target: String,
    #[serde(default)]
    value: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Authorized {
    /// apply this (from the signed body; or an unsigned to-do tick)
    Action(PhoneAction),
    /// the phone proved it holds a pairing key: nothing else to do
    Hello,
}

static LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE)
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
}

fn load(data_dir: &Path) -> Store {
    std::fs::read_to_string(path(data_dir)).ok().and_then(|raw| serde_json::from_str(&raw).ok()).unwrap_or_default()
}

fn save(data_dir: &Path, s: &Store) -> anyhow::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    crate::settings::write_private(&path(data_dir), serde_json::to_string(s)?.as_bytes())
}

fn prune(s: &mut Store, now: u64) {
    s.keys.retain(|k| k.confirmed || now.saturating_sub(k.created) <= UNCONFIRMED_TTL_SECS);
    s.seen.retain(|(_, ts)| now.saturating_sub(*ts) <= MAX_AGE_SECS + MAX_AHEAD_SECS);
}

fn is_kid(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_nonce(s: &str) -> bool {
    (16..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Which kinds may still arrive unsigned (from a phone paired before keys existed).
pub fn needs_proof(kind: &str) -> bool {
    !matches!(kind, "todo_done" | "todo_reopen")
}

/// A new pairing key for the QR about to be shown → (kid, key). Saved owner-only; unconfirmed
/// keys from earlier QR codes are replaced (one pairing at a time).
pub fn begin(data_dir: &Path, now: u64) -> anyhow::Result<(String, String)> {
    use rand::RngCore;
    let _g = LOCK.lock();
    let mut kid = [0u8; 8];
    let mut key = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut kid);
    rand::thread_rng().fill_bytes(&mut key);
    let kid: String = kid.iter().map(|b| format!("{b:02x}")).collect();
    let key = b64().encode(key);
    let mut s = load(data_dir);
    prune(&mut s, now);
    s.keys.retain(|k| k.confirmed);
    if s.keys.len() >= MAX_KEYS {
        s.keys.remove(0); // the oldest pairing makes room
    }
    s.keys.push(Key { kid: kid.clone(), key: key.clone(), created: now, confirmed: false, name: String::new() });
    save(data_dir, &s)?;
    Ok((kid, key))
}

/// The QR payload with the key added. The server's payload (`flo-pair://host/123456?scheme=https`)
/// is kept as is; `kid` and `k` are appended locally and never sent anywhere.
pub fn pair_payload(server_payload: &str, kid: &str, key: &str) -> String {
    let sep = if server_payload.contains('?') { '&' } else { '?' };
    format!("{server_payload}{sep}kid={kid}&k={key}")
}

/// What the MAC covers.
pub fn signed_message(kid: &str, ts: u64, nonce: &str, body: &str) -> String {
    format!("{DOMAIN}\n{kid}\n{ts}\n{nonce}\n{body}")
}

/// The MAC a phone holding `key` would send (used by the tests, and documents the contract).
#[cfg_attr(not(test), allow(dead_code))]
pub fn sign(key_b64: &str, kid: &str, ts: u64, nonce: &str, body: &str) -> Option<String> {
    let raw = b64().decode(key_b64).ok()?;
    let k = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &raw);
    Some(b64().encode(ring::hmac::sign(&k, signed_message(kid, ts, nonce, body).as_bytes()).as_ref()))
}

/// Check a proof against the store. On success the nonce is spent, the key is marked paired and
/// the signed body comes back. Nothing here touches the disk (unit-tested).
fn verify(s: &mut Store, p: &Proof, now: u64) -> Result<(Body, String), &'static str> {
    if p.v != 1 || !is_kid(&p.kid) || !is_nonce(&p.nonce) || p.body.is_empty() || p.body.len() > MAX_BODY {
        return Err(BAD_PROOF);
    }
    let Some(i) = s.keys.iter().position(|k| k.kid == p.kid) else { return Err(UNKNOWN_KEY) };
    // the MAC first: nothing else about the proof is believed before it checks out (constant time)
    let raw = b64().decode(&s.keys[i].key).map_err(|_| UNKNOWN_KEY)?;
    let mac = b64().decode(&p.mac).map_err(|_| BAD_PROOF)?;
    let k = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &raw);
    ring::hmac::verify(&k, signed_message(&p.kid, p.ts, &p.nonce, &p.body).as_bytes(), &mac).map_err(|_| BAD_PROOF)?;
    if now.saturating_sub(p.ts) > MAX_AGE_SECS || p.ts.saturating_sub(now) > MAX_AHEAD_SECS {
        return Err(STALE);
    }
    let seen = format!("{}:{}", p.kid, p.nonce);
    if s.seen.iter().any(|(n, _)| *n == seen) {
        return Err(REPLAYED);
    }
    let body: Body = serde_json::from_str(&p.body).map_err(|_| BAD_PROOF)?;
    s.seen.push((seen, p.ts));
    s.keys[i].confirmed = true;
    Ok((body, p.kid.clone()))
}

fn decide(s: &mut Store, a: &PhoneAction, now: u64) -> Result<Authorized, &'static str> {
    prune(s, now);
    let proof: Option<Proof> = match &a.proof {
        None | Some(Value::Null) => None,
        Some(v) => Some(serde_json::from_value(v.clone()).map_err(|_| BAD_PROOF)?),
    };
    let Some(p) = proof else {
        return if needs_proof(&a.kind) { Err(NEEDS_PAIRING) } else { Ok(Authorized::Action(a.clone())) };
    };
    let (body, kid) = verify(s, &p, now)?;
    // the server's copy must be the action that was signed (it may have tidied the value; the
    // signed one is what gets applied)
    if body.kind != a.kind || body.target.trim() != a.target.trim() {
        return Err(BAD_PROOF);
    }
    if body.kind == "hello" {
        if body.target != kid {
            return Err(BAD_PROOF);
        }
        if let Some(name) = body.value["name"].as_str() {
            let name: String = name.chars().filter(|c| !c.is_control()).take(60).collect();
            if let Some(k) = s.keys.iter_mut().find(|k| k.kid == kid) {
                k.name = name.trim().to_string();
            }
        }
        return Ok(Authorized::Hello);
    }
    Ok(Authorized::Action(PhoneAction { id: a.id, kind: body.kind, target: body.target, value: body.value, proof: None }))
}

/// May this action from the account server be applied, and as what? Err = the message for the phone.
pub fn authorize(data_dir: &Path, a: &PhoneAction, now: u64) -> Result<Authorized, &'static str> {
    let _g = LOCK.lock();
    let mut s = load(data_dir);
    let before = s.clone();
    let r = decide(&mut s, a, now);
    if s != before {
        if let Err(e) = save(data_dir, &s) {
            // an unsaved nonce could be replayed after a restart: don't act
            log::warn!("phone trust: couldn't save: {e}");
            return Err(BAD_PROOF);
        }
    }
    r
}

/// Is there a phone that has proved it holds a pairing key made here?
pub fn has_paired(data_dir: &Path) -> bool {
    let _g = LOCK.lock();
    load(data_dir).keys.iter().any(|k| k.confirmed)
}

/// Names of the phones that can act (as they told us at pairing).
pub fn paired_names(data_dir: &Path) -> Vec<String> {
    let _g = LOCK.lock();
    load(data_dir).keys.into_iter().filter(|k| k.confirmed).map(|k| k.name).collect()
}

/// The user disconnected a phone: forget the keys paired under that name.
pub fn forget_named(data_dir: &Path, name: &str) {
    let _g = LOCK.lock();
    let mut s = load(data_dir);
    let n = s.keys.len();
    s.keys.retain(|k| !(k.confirmed && k.name == name));
    if s.keys.len() != n {
        let _ = save(data_dir, &s);
    }
}

/// Sign-out, a different account server, or no phones left: nothing may act any more.
pub fn forget_all(data_dir: &Path) {
    let _g = LOCK.lock();
    let _ = std::fs::remove_file(path(data_dir));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: u64 = 1_800_000_000;

    fn dir() -> PathBuf {
        std::env::temp_dir().join(format!("flo-phone-trust-{}", uuid::Uuid::new_v4()))
    }

    fn action(kind: &str, target: &str, value: Value, proof: Option<Value>) -> PhoneAction {
        PhoneAction { id: 1, kind: kind.into(), target: target.into(), value, proof }
    }

    fn proof(kid: &str, key: &str, ts: u64, nonce: &str, body: &Value) -> Value {
        let body = body.to_string();
        json!({ "v": 1, "kid": kid, "ts": ts, "nonce": nonce, "body": body, "mac": sign(key, kid, ts, nonce, &body).unwrap() })
    }

    fn signed(kid: &str, key: &str, nonce: &str, kind: &str, target: &str, value: Value) -> PhoneAction {
        let body = json!({ "kind": kind, "target": target, "value": value });
        action(kind, target, value, Some(proof(kid, key, NOW, nonce, &body)))
    }

    #[test]
    fn the_mac_is_hmac_sha256_over_the_documented_message() {
        // fixed vector for the phone app (docs/mobile-api.md): key = 32 zero bytes
        let key = b64().encode([0u8; 32]);
        assert_eq!(key, "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
        let body = r#"{"kind":"approve","target":"q-1","value":null}"#;
        assert_eq!(signed_message("0123456789abcdef", 1_800_000_000, "nonce-nonce-nonce", body), format!("flo-action-v1\n0123456789abcdef\n1800000000\nnonce-nonce-nonce\n{body}"));
        let mac = sign(&key, "0123456789abcdef", 1_800_000_000, "nonce-nonce-nonce", body).unwrap();
        assert_eq!(mac.len(), 43);
        assert_eq!(mac, TEST_VECTOR_MAC);
    }
    /// HMAC-SHA256(32 zero bytes, the message above), base64url without padding.
    const TEST_VECTOR_MAC: &str = "o2jP-0v-Vd1T_xRLjjlLr20DIX5u9NabwF9PXPMGMp8";

    #[test]
    fn the_key_goes_into_the_qr_and_nowhere_else() {
        let d = dir();
        let (kid, key) = begin(&d, NOW).unwrap();
        assert!(is_kid(&kid));
        assert_eq!(b64().decode(&key).unwrap().len(), 32);
        assert_eq!(pair_payload("flo-pair://flo.example.com/483920?scheme=https", &kid, &key), format!("flo-pair://flo.example.com/483920?scheme=https&kid={kid}&k={key}"));
        assert_eq!(pair_payload("flo-pair://h/483920", "a", "b"), "flo-pair://h/483920?kid=a&k=b");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(path(&d)).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // shown, not scanned: not a paired phone
        assert!(!has_paired(&d));
        // a second QR replaces the first unscanned one
        let (kid2, _) = begin(&d, NOW + 1).unwrap();
        assert_eq!(load(&d).keys.iter().map(|k| k.kid.clone()).collect::<Vec<_>>(), [kid2]);
        std::fs::remove_dir_all(d).ok();
    }

    #[test]
    fn approvals_replies_and_settings_need_a_paired_phone() {
        let d = dir();
        // the account session alone (no proof): refused, with what to do about it
        for kind in ["approve", "reject", "reply", "choose", "setting", "hello", "something_new"] {
            assert_eq!(authorize(&d, &action(kind, "q-1", json!("x"), None), NOW), Err(NEEDS_PAIRING), "{kind}");
        }
        // a phone paired before keys existed still ticks to-dos off
        let t = action("todo_done", "t1", Value::Null, None);
        assert_eq!(authorize(&d, &t, NOW), Ok(Authorized::Action(t.clone())));
        assert!(!needs_proof("todo_reopen") && needs_proof("approve"));
        // a proof for a key this computer never made
        let other = b64().encode([7u8; 32]);
        assert_eq!(authorize(&d, &signed("00000000000000aa", &other, "nonce-0000000001", "approve", "q-1", Value::Null), NOW), Err(UNKNOWN_KEY));
        assert!(!path(&d).exists(), "refusals store nothing");
    }

    #[test]
    fn a_paired_phone_is_obeyed_once_per_action_and_only_as_signed() {
        let d = dir();
        let (kid, key) = begin(&d, NOW).unwrap();
        // hello: the phone proves it holds the key (and names itself)
        let hello = signed(&kid, &key, "nonce-0000000001", "hello", &kid, json!({ "name": "Pixel 9" }));
        assert_eq!(authorize(&d, &hello, NOW), Ok(Authorized::Hello));
        assert!(has_paired(&d));
        assert_eq!(paired_names(&d), ["Pixel 9"]);
        // a signed approval
        let ok = signed(&kid, &key, "nonce-0000000002", "approve", "q-1", Value::Null);
        assert_eq!(authorize(&d, &ok, NOW), Ok(Authorized::Action(action("approve", "q-1", Value::Null, None))));
        // the same proof again (a replay by the server, or its one-minute retry): refused, also after a restart
        assert_eq!(authorize(&d, &ok, NOW + 5), Err(REPLAYED));
        // the server swaps what the proof is attached to: refused
        let mut swapped = signed(&kid, &key, "nonce-0000000003", "reject", "q-1", Value::Null);
        swapped.kind = "approve".into();
        assert_eq!(authorize(&d, &swapped, NOW), Err(BAD_PROOF));
        let mut retarget = signed(&kid, &key, "nonce-0000000004", "approve", "q-1", Value::Null);
        retarget.target = "q-2".into();
        assert_eq!(authorize(&d, &retarget, NOW), Err(BAD_PROOF));
        // the server rewrites the reply text: the SIGNED text is what's applied
        let mut reply = signed(&kid, &key, "nonce-0000000005", "reply", "s1", json!("run the tests"));
        reply.value = json!("rm -rf everything");
        assert_eq!(authorize(&d, &reply, NOW), Ok(Authorized::Action(action("reply", "s1", json!("run the tests"), None))));
        // a wrong key, a tampered body, a stale or far-future timestamp
        let wrong = b64().encode([9u8; 32]);
        assert_eq!(authorize(&d, &signed(&kid, &wrong, "nonce-0000000006", "approve", "q-1", Value::Null), NOW), Err(BAD_PROOF));
        let mut tampered = signed(&kid, &key, "nonce-0000000007", "approve", "q-1", Value::Null);
        tampered.proof.as_mut().unwrap()["body"] = json!(r#"{"kind":"approve","target":"q-9","value":null}"#);
        tampered.target = "q-9".into();
        assert_eq!(authorize(&d, &tampered, NOW), Err(BAD_PROOF));
        let body = json!({ "kind": "approve", "target": "q-1", "value": null });
        let old = action("approve", "q-1", Value::Null, Some(proof(&kid, &key, NOW - MAX_AGE_SECS - 1, "nonce-0000000008", &body)));
        assert_eq!(authorize(&d, &old, NOW), Err(STALE));
        let ahead = action("approve", "q-1", Value::Null, Some(proof(&kid, &key, NOW + MAX_AHEAD_SECS + 1, "nonce-0000000009", &body)));
        assert_eq!(authorize(&d, &ahead, NOW), Err(STALE));
        // a hello for another key id than the one that signed it
        assert_eq!(authorize(&d, &signed(&kid, &key, "nonce-0000000010", "hello", "ffffffffffffffff", Value::Null), NOW), Err(BAD_PROOF));
        // garbage where the proof should be
        assert_eq!(authorize(&d, &action("approve", "q-1", Value::Null, Some(json!("yes"))), NOW), Err(BAD_PROOF));
        std::fs::remove_dir_all(d).ok();
    }

    #[test]
    fn unscanned_keys_expire_and_disconnecting_forgets() {
        let d = dir();
        let (kid, key) = begin(&d, NOW).unwrap();
        // the QR was never scanned: its key is gone after a while
        let late = NOW + UNCONFIRMED_TTL_SECS + 1;
        let body = json!({ "kind": "approve", "target": "q-1", "value": null });
        let a = action("approve", "q-1", Value::Null, Some(proof(&kid, &key, late, "nonce-0000000001", &body)));
        assert_eq!(authorize(&d, &a, late), Err(UNKNOWN_KEY));
        // a paired phone stays paired …
        let (kid, key) = begin(&d, NOW).unwrap();
        assert_eq!(authorize(&d, &signed(&kid, &key, "nonce-0000000002", "hello", &kid, json!({ "name": "Pixel 9" })), NOW), Ok(Authorized::Hello));
        let far = NOW + 90 * 24 * 3600;
        let a = action("approve", "q-1", Value::Null, Some(proof(&kid, &key, far, "nonce-0000000003", &body)));
        assert!(matches!(authorize(&d, &a, far), Ok(Authorized::Action(_))));
        // … until it is disconnected, or the user signs out
        forget_named(&d, "Pixel 9");
        assert!(!has_paired(&d));
        let a = action("approve", "q-1", Value::Null, Some(proof(&kid, &key, far, "nonce-0000000004", &body)));
        assert_eq!(authorize(&d, &a, far), Err(UNKNOWN_KEY));
        let (kid, key) = begin(&d, NOW).unwrap();
        assert_eq!(authorize(&d, &signed(&kid, &key, "nonce-0000000005", "hello", &kid, Value::Null), NOW), Ok(Authorized::Hello));
        forget_all(&d);
        assert!(!has_paired(&d) && !path(&d).exists());
        std::fs::remove_dir_all(d).ok();
    }
}
