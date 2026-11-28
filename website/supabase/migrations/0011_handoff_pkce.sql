-- Desktop sign-in handoff bound to the device that started it (PKCE S256, lib/handoff-logic.ts).
--
-- Before: any Flo install could redeem any handoff code, so a `flo://auth?code=…` link made by
-- someone else signed a signed-out Flo in to THEIR account. Now the app that starts a browser
-- sign-in keeps a random verifier and sends only its SHA-256 (the challenge) through the browser;
-- the challenge is stored with the one-time code and POST /api/app/exchange needs the verifier.
--
-- challenge is null only for codes asked for by apps released before this (0.1.11 and older, which
-- send no challenge); those are redeemed the old way and only by an app that sends no verifier.
--
-- Run this BEFORE deploying the website code that reads the column. Re-runnable.
alter table app.handoffs add column if not exists challenge text;

alter table app.handoffs drop constraint if exists handoffs_challenge_shape;
alter table app.handoffs add constraint handoffs_challenge_shape
  check (challenge is null or challenge ~ '^[A-Za-z0-9_-]{43}$');

comment on table app.handoffs is
  'Desktop sign-in handoff: a signed-in browser (/app/connect) gets a one-time code (5 min) bound to the '
  'desktop''s random state and to the S256 challenge of a verifier that never leaves that computer; the app '
  'redeems it once at /api/app/exchange with the verifier. challenge is null only for apps older than 0.1.12.';
