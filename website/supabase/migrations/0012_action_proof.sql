-- Phone actions signed with a key only the phone and the computer hold.
--
-- Before: the computer applied any action queued under the account (Allow a Claude Code prompt,
-- send text into a session), so the account session alone was enough to act on the computer.
-- Now the pairing QR on the computer's screen carries a random key that never reaches this server;
-- the phone signs each action with it and the computer acts only on what was signed.
--
--   proof  {v:1, kid, ts, nonce, body, mac}: stored as sent and handed to the computer with the
--          action (GET /api/app/requests?actions=1). The server cannot check it and does not try.
--   hello  a new action kind: the just-paired phone proves it holds the key (target = key id).
--
-- Run this BEFORE deploying the website code that writes the column. Re-runnable.
alter table app.mobile_actions add column if not exists proof jsonb;

alter table app.mobile_actions drop constraint if exists mobile_actions_proof_size;
alter table app.mobile_actions add constraint mobile_actions_proof_size
  check (proof is null or octet_length(proof::text) <= 200000);

alter table app.mobile_actions drop constraint if exists mobile_actions_kind_check;
alter table app.mobile_actions add constraint mobile_actions_kind_check
  check (kind in ('todo_done', 'todo_reopen', 'approve', 'reject', 'setting', 'reply', 'choose', 'hello'));
