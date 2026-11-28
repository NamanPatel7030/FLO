# Flo accounts — contract between website, app UI and app backend

Flo stays local-first: the account only gates sign-in and downloads. Dictation, notes, to-dos,
screen text and keys never leave the Mac. The app talks to exactly one account host (egress guard).

## Website (Next.js, `website/`)
Env: `NEXT_PUBLIC_SUPABASE_URL`, `NEXT_PUBLIC_SUPABASE_ANON_KEY`, `DATABASE_URL` (Supabase transaction
pooler), `AUTH_SECRET` (random 32+ bytes; signs app tokens), `SITE_URL`, `DOWNLOAD_MAC/WINDOWS/LINUX`
(server-only). Setup: `docs/supabase-setup.md`.

Pages: `/` landing · `/signup` · `/login` · `/download` (requires session → else `/signup?next=/download`)
· `/app/connect?state=…` (signs in if needed, then hands a code to the app) · `/auth/callback` (Supabase
email links + Google) · `/auth/forgot` · `/auth/reset` · `/privacy` · `/terms`.

Auth: Supabase Auth. Google is the primary sign-in; email + password (with email confirmation, resend
and password reset) is the secondary path. Website sessions are Supabase cookies (`@supabase/ssr`,
refreshed by `middleware.ts`). Account ids are Supabase user uuids; `public.profiles` holds
name/avatar (`supabase/migrations/0001_init.sql`). `/api/app/login` checks the password with
Supabase server-side and returns Flo's own app token, so the desktop contract below is unchanged.
Supabase links Google and email sign-ins with the same verified email to one user.

### App API (JSON)
| Method | Path | Body / headers | 200 response | Errors |
|---|---|---|---|---|
| POST | `/api/app/login` | `{email, password}` | `{token, user}` | 401 `{error}` (wrong password, or "Confirm your email first…"), 429, 503 |
| GET | `/api/app/me` | `Authorization: Bearer <token>` | `{user}` | 401 |
| POST | `/api/app/handoff` | `{state, challenge}` (needs website session) | `{code}` (one-time, 5 min) | 400 (malformed challenge), 401 |
| POST | `/api/app/exchange` | `{code, state?, verifier}` | `{token, user}` | 400/401 |

`user = {id, email, name, image}` (`id` = Supabase user uuid, `image` may be null). `token` = JWT HS256 signed with `AUTH_SECRET`, claims
`sub, email, name, iat, exp` (30 days).

Google from the app: app opens `${SITE_URL}/app/connect?state=<random>&challenge=<S256>` in the browser →
(signed out) `/login?next=/app/connect?state=…&challenge=…` → Continue with Google → Supabase → Google →
`/auth/callback?next=…` (PKCE code exchange, cookie session) → back on `/app/connect` → calls
`/api/app/handoff` → redirects to `flo://auth?code=<code>&state=<state>` and ALSO shows the code with a
Copy button (manual fallback). App calls `/api/app/exchange` with its verifier.

### The sign-in is bound to the device that started it (PKCE, RFC 7636 S256)
A `flo://auth?code=…` link (or a pasted code) must not sign in an install that didn't start that sign-in:
otherwise anyone could send a link that signs a signed-out Flo in to THEIR account.

- The app makes a random `verifier` (32 bytes, base64url) when it starts a browser sign-in and keeps it
  in its data folder (`signin-pending.json`, owner-only, 20 minutes), so a link that STARTS Flo still
  finishes the sign-in begun on that computer. Only `challenge = base64url(sha256(verifier))` goes
  through the browser.
- The website stores the challenge with the one-time code (`app.handoffs.challenge`, migration
  `0011_handoff_pkce.sql`). `/api/app/exchange` recomputes it from the verifier. A code is spent by its
  first attempt, right or wrong (`website/lib/handoff-logic.ts`).
- The app refuses, before any network call, a link or code when no sign-in is pending on this computer
  ("This sign-in wasn't started in Flo on this computer…") and a link whose `state` isn't the pending
  one. The paste-code box goes through the same check; a pasted code has no state and is bound by the
  verifier alone.
- Compatibility: apps up to 0.1.11 send no challenge and no verifier. Their codes are stored with
  `challenge = null` and redeemed the old way, and ONLY by a request without a verifier. Those installs
  stay exposed until they update. When no supported app is older than 0.1.12, set
  `HANDOFF_REQUIRE_PKCE=1` on the website to refuse challenge-less codes.
- Rollout order: (1) run migration `0011_handoff_pkce.sql`, (2) deploy the website, (3) release the app.
  The migration must be in before the website code (the code writes the new column). The website must be
  out before the app so that every code a new app asks for is bound on the server from its first day; a
  new app against the old website still signs in (the old site ignores challenge and verifier) and is
  protected only by its own check (no pending sign-in or another state → refused). Old apps keep working
  against the new website.

Other hardening in the app: `Settings.accountUrl` may only be changed to an `https://` address without
`user:password@` (plain http only for localhost), and changing it to another server signs the app out
(the session token made for one server is never sent to another).

## App backend (Rust) — Tauri commands
- `account_status() -> {signedIn, user?, accountUrl, offline}` (offline = token cached but server unreachable)
- `account_login({email, password}) -> user`
- `account_google_start() -> {state, challenge}` (opens the browser; the verifier stays in the backend)
- `account_exchange({code, state?}) -> user` (manual paste or deep link)
- `account_logout()`
- event `flo://account` → `{signedIn, user?}` when the deep link completes sign-in
- `Settings.accountUrl` (default: build-time `FLO_ACCOUNT_URL`, else `http://localhost:3000`)
- Token stored in the Keychain (`account-token`); cached user in settings for offline start.

## Onboarding (app UI)
Gate: if `!signedIn` → Sign-in screen (email/password, "Continue with Google", "Create account" link
to `${accountUrl}/signup`). After sign-in, if `!settings.onboarded` → onboarding:
1. About you — name, role (developer, founder, designer, student, sales, writer, other),
   what you'll use Flo for (multi-select: emails, Slack/WhatsApp, coding prompts, docs, notes, meetings),
   languages (English, Hindi, Gujarati, Hinglish, other), apps you live in.
2. Personalise — derive system prompt + dictionary seeds + suggested shortcuts (shown, editable).
3. Permissions (live).
4. Voice model (download / cloud key).
5. Demos (interactive, live): Hold ⌃ → dictate into a demo text box; ⌃+Space hands-free;
   Hold fn → ask "what's on my screen"; tray demo (fake Claude session); meeting detection preview.
6. Done → `onboarded = true`.
