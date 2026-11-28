//! Flo account (sign-in only — all user data stays on this Mac). See docs/03-accounts-contract.md.
//! The app talks to exactly one host: Settings.account_url (allow-listed for Purpose::Account).
use crate::egress::Purpose;
use crate::model::{ev, AccountUser};
use crate::state::Shared;
use crate::{secrets, settings};
use anyhow::{anyhow, bail, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;

const TOKEN: &str = "account-token";

// ── the browser sign-in this app started (PKCE, bound to this device) ────────────────────────
//
// "Continue with Google" opens {account}/app/connect?state=…&challenge=…, where challenge is
// base64url(sha256(verifier)). The verifier never leaves this computer; the website stores the
// challenge with the one-time code and only swaps the code for a session when the verifier comes
// with it. So a `flo://auth?code=…` link (or a pasted code) someone else made can't sign this
// Flo in to their account: without a sign-in started here there is no verifier, and with one,
// their code was issued for another challenge.
// The pending sign-in is kept in the app's data folder (owner-only file) so a link that STARTS
// Flo (it wasn't running when the browser came back) still finishes the sign-in begun here.

/// A browser sign-in started here and not finished yet.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PendingSignIn {
    pub state: String,
    pub verifier: String,
    /// unix seconds
    pub started: u64,
}

/// How long a started sign-in may take in the browser (the one-time code itself lives 5 minutes).
pub const PENDING_TTL_SECS: u64 = 20 * 60;
const PENDING_FILE: &str = "signin-pending.json";

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn pending_path(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join(PENDING_FILE)
}

/// Start a sign-in: new state + verifier, saved owner-only. Returns it (the caller opens the browser).
pub fn begin_pending(data_dir: &std::path::Path, now: u64) -> Result<PendingSignIn> {
    let p = PendingSignIn { state: uuid::Uuid::new_v4().simple().to_string(), verifier: crate::slack::new_verifier(), started: now };
    std::fs::create_dir_all(data_dir)?;
    settings::write_private(&pending_path(data_dir), serde_json::to_string(&p)?.as_bytes())?;
    Ok(p)
}

/// The sign-in started here, if it is still fresh. An expired or unreadable one is deleted.
pub fn load_pending(data_dir: &std::path::Path, now: u64) -> Option<PendingSignIn> {
    let path = pending_path(data_dir);
    let raw = std::fs::read_to_string(&path).ok()?;
    let p: Option<PendingSignIn> = serde_json::from_str(&raw).ok();
    match p {
        Some(p) if !p.state.is_empty() && !p.verifier.is_empty() && now >= p.started && now - p.started <= PENDING_TTL_SECS => Some(p),
        _ => {
            let _ = std::fs::remove_file(&path);
            None
        }
    }
}

pub fn clear_pending(data_dir: &std::path::Path) {
    let _ = std::fs::remove_file(pending_path(data_dir));
}

pub const NO_PENDING: &str = "This sign-in wasn't started in Flo on this computer. Click Continue with Google in Flo and finish in the browser it opens.";
pub const OTHER_ATTEMPT: &str = "This sign-in link is from another attempt. Start again from Flo.";

/// May this code be exchanged, and with which verifier?
/// * nothing pending here → never (someone else's link or code);
/// * a link (`from_link`) must carry the state of the sign-in started here;
/// * a pasted code has no state: it is bound by the verifier alone (the website checks it).
pub fn pending_for(pending: Option<&PendingSignIn>, got_state: Option<&str>, from_link: bool) -> std::result::Result<PendingSignIn, &'static str> {
    let Some(p) = pending else { return Err(NO_PENDING) };
    match got_state {
        Some(got) if link_answers_pending(Some(&p.state), Some(got)) => Ok(p.clone()),
        Some(_) => Err(OTHER_ATTEMPT),
        None if from_link => Err(OTHER_ATTEMPT),
        None => Ok(p.clone()),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountStatus {
    pub signed_in: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<AccountUser>,
    pub account_url: String,
    /// token cached but the account server couldn't be reached
    pub offline: bool,
}

/// The app session token (None when not signed in). Used by the phone relay (push.rs).
pub(crate) fn session_token() -> Option<String> {
    secrets::get_secret(TOKEN)
}

pub fn base(st: &Shared) -> String {
    st.settings().account_url.trim_end_matches('/').to_string()
}

fn host_of(url: &str) -> Option<String> {
    url::Url::parse(url).ok()?.host_str().map(String::from)
}

/// Allow-list the configured account host (call on start and when the setting changes).
pub fn allow_host(st: &Shared) {
    if let Some(h) = host_of(&base(st)) {
        st.egress.allow_account_host(&h);
    }
}

pub(crate) async fn call(st: &Shared, method: &str, path: &str, body: Option<Value>, bearer: Option<&str>) -> Result<(u16, Value)> {
    let url = format!("{}{path}", base(st));
    st.egress.check(&url, Purpose::Account, true)?;
    let client = st.egress.client(Purpose::Account, true);
    let mut req = if method == "GET" { client.get(&url) } else { client.post(&url) };
    if let Some(b) = body {
        req = req.json(&b);
    }
    if let Some(t) = bearer {
        req = req.bearer_auth(t);
    }
    let resp = req.timeout(std::time::Duration::from_secs(8)).send().await.map_err(|e| {
        if e.is_connect() || e.is_timeout() {
            anyhow!("Can't reach your Flo account server. Check your internet connection.")
        } else {
            anyhow!(e)
        }
    })?;
    let code = resp.status().as_u16();
    let v: Value = resp.json().await.unwrap_or(json!({}));
    st.egress.record(&url, Purpose::Account, v.to_string().len() as u64);
    Ok((code, v))
}

fn parse_user(v: &Value) -> Option<AccountUser> {
    serde_json::from_value(v.clone()).ok()
}

fn remember(st: &Shared, token: &str, user: &AccountUser) -> Result<()> {
    secrets::set_secret(TOKEN, token)?;
    let mut s = st.settings();
    s.account_user = Some(user.clone());
    if s.user_name.trim().is_empty() {
        s.user_name = user.name.split_whitespace().next().unwrap_or("").to_string();
    }
    settings::save(&st.data_dir, &s)?;
    *st.settings.write() = s;
    st.signed_in.store(true, Ordering::SeqCst);
    crate::set_island_visible(&st.app, true);
    st.emit(ev::ACCOUNT, json!({ "signedIn": true, "user": user }));
    Ok(())
}

/// Fast, no-network guess used at startup (token in keychain + cached user).
/// Is sign-in actually enforced? Only when a real deployed account server is configured.
/// Default (empty / localhost / http) = offline-first: Flo works without an account.
pub fn enforced(st: &Shared) -> bool {
    // desktop E2E test builds: the local mock account server is enforced like the live one
    if crate::e2e::account_url().is_some() {
        return true;
    }
    let url = base(st);
    url.starts_with("https://") && !url.contains("localhost") && !url.contains("127.0.0.1")
}

pub fn cached_signed_in(st: &Shared) -> bool {
    // offline-first: usable unless an account server is enforced and we have no session
    !enforced(st) || (st.settings().account_user.is_some() && secrets::get_secret(TOKEN).is_some())
}

/// What the saved sign-in says, without asking the account server.
pub fn cached_status(st: &Shared) -> AccountStatus {
    let signed_in = cached_signed_in(st);
    let user = if signed_in { st.settings().account_user.clone() } else { None };
    AccountStatus { signed_in, user, account_url: base(st), offline: false }
}

pub async fn status(st: &Shared) -> AccountStatus {
    let s = status_inner(st).await;
    // the pill follows the account: hidden while signed out
    crate::set_island_visible(&st.app, s.signed_in);
    s
}

async fn status_inner(st: &Shared) -> AccountStatus {
    let account_url = base(st);
    let cached = st.settings().account_user.clone();
    if !enforced(st) {
        // offline-first: no account server configured → always usable
        st.signed_in.store(true, Ordering::SeqCst);
        return AccountStatus { signed_in: true, user: cached, account_url, offline: false };
    }
    let Some(token) = secrets::get_secret(TOKEN) else {
        st.signed_in.store(false, Ordering::SeqCst);
        return AccountStatus { signed_in: false, user: None, account_url, offline: false };
    };
    // the same signed-in answer is reused for 5 minutes (the app asks on launch and when screens open)
    let token_key = crate::cache::hash_parts(&[&account_url, &token]);
    if let Some(user) = crate::cache::ACCOUNT.lock().get(&token_key) {
        st.signed_in.store(user.is_some(), Ordering::SeqCst);
        return AccountStatus { signed_in: user.is_some(), user, account_url, offline: false };
    }
    match call(st, "GET", "/api/app/me", None, Some(&token)).await {
        Ok((200, v)) => {
            let user = parse_user(&v["user"]).or(cached);
            crate::cache::ACCOUNT.lock().insert(token_key, user.clone());
            st.signed_in.store(user.is_some(), Ordering::SeqCst);
            AccountStatus { signed_in: user.is_some(), user, account_url, offline: false }
        }
        Ok((401, _)) => {
            let _ = logout(st);
            AccountStatus { signed_in: false, user: None, account_url, offline: false }
        }
        _ => {
            // server unreachable: keep working offline with the cached account
            let ok = cached.is_some();
            st.signed_in.store(ok, Ordering::SeqCst);
            AccountStatus { signed_in: ok, user: cached, account_url, offline: true }
        }
    }
}

pub async fn login(st: &Shared, email: &str, password: &str) -> Result<AccountUser> {
    let (code, v) = call(st, "POST", "/api/app/login", Some(json!({ "email": email.trim(), "password": password })), None).await?;
    if code != 200 {
        bail!("{}", v["error"].as_str().unwrap_or("Wrong email or password."));
    }
    let token = v["token"].as_str().ok_or_else(|| anyhow!("bad response from account server"))?;
    let user = parse_user(&v["user"]).ok_or_else(|| anyhow!("bad response from account server"))?;
    remember(st, token, &user)?;
    Ok(user)
}

/// Start "Continue with Google": open the website, which hands back a one-time code.
pub fn google_start(st: &Shared) -> Result<String> {
    let p = begin_pending(&st.data_dir, now_secs())?;
    tauri_plugin_opener::open_url(connect_url(&base(st), &p), None::<&str>)?;
    Ok(p.state)
}

/// The page the browser opens: the state and the S256 challenge, never the verifier.
pub fn connect_url(base: &str, p: &PendingSignIn) -> String {
    format!("{base}/app/connect?state={}&challenge={}", p.state, crate::slack::challenge_of(&p.verifier))
}

/// Swap a one-time code for a session. Only for a sign-in started here: the verifier goes with it.
/// `from_link`: the code came in a `flo://auth` link (which must carry our state), not typed in.
pub async fn exchange(st: &Shared, code: &str, state: Option<&str>, from_link: bool) -> Result<AccountUser> {
    let pending = load_pending(&st.data_dir, now_secs());
    let p = pending_for(pending.as_ref(), state.filter(|s| !s.is_empty()), from_link).map_err(|why| anyhow!(why))?;
    let (c, v) = call(st, "POST", "/api/app/exchange", Some(json!({ "code": code.trim(), "state": p.state, "verifier": p.verifier })), None).await?;
    if c != 200 {
        // the pending sign-in stays: a mistyped code can be typed again
        bail!("{}", v["error"].as_str().unwrap_or("That code expired. Try again."));
    }
    let token = v["token"].as_str().ok_or_else(|| anyhow!("bad response"))?;
    let user = parse_user(&v["user"]).ok_or_else(|| anyhow!("bad response"))?;
    clear_pending(&st.data_dir);
    remember(st, token, &user)?;
    Ok(user)
}

pub fn logout(st: &Shared) -> Result<()> {
    let _ = secrets::delete_secret(TOKEN);
    crate::cache::clear_personal();
    let mut s = st.settings();
    s.account_user = None;
    settings::save(&st.data_dir, &s)?;
    *st.settings.write() = s;
    st.signed_in.store(false, Ordering::SeqCst);
    crate::set_island_visible(&st.app, cached_signed_in(st));
    st.emit(ev::ACCOUNT, json!({ "signedIn": false }));
    Ok(())
}

/// `flo://auth?code=…&state=…` → (code, state)
pub fn parse_deep_link(url: &str) -> Option<(String, Option<String>)> {
    let u = url::Url::parse(url).ok()?;
    if u.scheme() != "flo" || !(u.host_str() == Some("auth") || u.path().trim_matches('/') == "auth") {
        return None;
    }
    let code = u.query_pairs().find(|(k, _)| k == "code")?.1.to_string();
    let state = u.query_pairs().find(|(k, _)| k == "state").map(|(_, v)| v.to_string());
    (!code.is_empty()).then_some((code, state))
}

/// Does the link carry the state of the sign-in this app started? Compared without an early exit.
pub fn link_answers_pending(pending: Option<&str>, got: Option<&str>) -> bool {
    match (pending, got) {
        (Some(want), Some(got)) if !want.is_empty() && want.len() == got.len() => want.bytes().zip(got.bytes()).fold(0u8, |d, (a, b)| d | (a ^ b)) == 0,
        _ => false,
    }
}

pub fn handle_deep_link(st: Shared, url: String) {
    let Some((code, state)) = parse_deep_link(&url) else { return };
    // decided before anything goes to the network: no sign-in started here, no exchange
    if let Err(why) = pending_for(load_pending(&st.data_dir, now_secs()).as_ref(), state.as_deref(), true) {
        log::warn!("sign-in link ignored: it doesn't answer a sign-in started in this app");
        st.toast("error", why);
        return;
    }
    tauri::async_runtime::spawn(async move {
        match exchange(&st, &code, state.as_deref(), true).await {
            Ok(_) => crate::show_dashboard(&st.app, None),
            Err(e) => st.toast("error", format!("Sign-in: {e}")),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flo_auth_links() {
        assert_eq!(parse_deep_link("flo://auth?code=abc&state=s1"), Some(("abc".into(), Some("s1".into()))));
        assert_eq!(parse_deep_link("flo://auth/?code=abc"), Some(("abc".into(), None)));
        assert!(parse_deep_link("flo://other?code=abc").is_none());
        assert!(parse_deep_link("https://auth?code=abc").is_none());
        assert!(parse_deep_link("flo://auth?code=").is_none());
    }
}

#[cfg(test)]
mod link_tests {
    use super::*;

    fn dir() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("flo-signin-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn states_are_compared_exactly() {
        assert!(link_answers_pending(Some("abc123"), Some("abc123")));
        assert!(!link_answers_pending(Some("abc123"), Some("abc124")));
        assert!(!link_answers_pending(Some("abc123"), Some("abc1234")));
        assert!(!link_answers_pending(Some(""), Some("")));
    }

    #[test]
    fn a_link_or_code_without_a_sign_in_started_here_is_refused() {
        // an attacker's flo://auth?code=… on a signed-out (or signed-in) install: nothing pending
        assert_eq!(pending_for(None, Some("s1"), true), Err(NO_PENDING));
        assert_eq!(pending_for(None, None, true), Err(NO_PENDING));
        // the paste-code box is held to the same rule
        assert_eq!(pending_for(None, None, false), Err(NO_PENDING));
    }

    #[test]
    fn only_the_attempt_started_here_is_answered() {
        let p = PendingSignIn { state: "s1".into(), verifier: "v".repeat(43), started: 100 };
        assert_eq!(pending_for(Some(&p), Some("s1"), true), Ok(p.clone()));
        // a link from another attempt, or one that hides its state
        assert_eq!(pending_for(Some(&p), Some("s2"), true), Err(OTHER_ATTEMPT));
        assert_eq!(pending_for(Some(&p), None, true), Err(OTHER_ATTEMPT));
        // a pasted code carries no state: the verifier binds it (the website checks the challenge)
        assert_eq!(pending_for(Some(&p), None, false), Ok(p.clone()));
        assert_eq!(pending_for(Some(&p), Some("s2"), false), Err(OTHER_ATTEMPT));
    }

    #[test]
    fn the_pending_sign_in_survives_a_restart_and_expires() {
        let d = dir();
        let p = begin_pending(&d, 1_000).unwrap();
        assert_eq!(p.verifier.len(), 43);
        // cold start: a new process reads the same verifier back
        assert_eq!(load_pending(&d, 1_000 + 60), Some(p.clone()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(pending_path(&d)).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // a second start replaces the first (its link is then "another attempt")
        let q = begin_pending(&d, 1_100).unwrap();
        assert_ne!((q.state.as_str(), q.verifier.as_str()), (p.state.as_str(), p.verifier.as_str()));
        assert_eq!(pending_for(load_pending(&d, 1_101).as_ref(), Some(&p.state), true), Err(OTHER_ATTEMPT));
        // expired: gone from disk too
        assert_eq!(load_pending(&d, 1_100 + PENDING_TTL_SECS + 1), None);
        assert!(!pending_path(&d).exists());
        // used: cleared
        begin_pending(&d, 2_000).unwrap();
        clear_pending(&d);
        assert_eq!(load_pending(&d, 2_001), None);
        // garbage on disk is not a sign-in
        std::fs::write(pending_path(&d), "{").unwrap();
        assert_eq!(load_pending(&d, 2_001), None);
        std::fs::remove_dir_all(d).ok();
    }

    #[test]
    fn the_browser_gets_the_challenge_never_the_verifier() {
        let p = PendingSignIn { state: "abc".into(), verifier: "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".into(), started: 0 };
        let url = connect_url("https://flo.example.com", &p);
        assert_eq!(url, "https://flo.example.com/app/connect?state=abc&challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        assert!(!url.contains(&p.verifier));
    }
}
