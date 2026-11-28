// Desktop sign-in handoff (PKCE bound to the device). Pure: node --test tests/handoff-logic.test.mjs
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { challengeOf, connectPath, isChallenge, isVerifier, mayRedeem, readChallenge, requirePkce } from "../lib/handoff-logic.ts";

// RFC 7636 appendix B (the desktop app's test uses the same pair)
const VERIFIER = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

test("the challenge is S256 of the verifier", () => {
  assert.equal(challengeOf(VERIFIER), CHALLENGE);
  assert.ok(isChallenge(CHALLENGE));
  assert.ok(isVerifier(VERIFIER));
  for (const bad of ["", "short", CHALLENGE + "x", CHALLENGE.slice(0, 42) + "=", 5, null, undefined]) assert.equal(isChallenge(bad), false, String(bad));
  for (const bad of ["", "a".repeat(42), "a".repeat(129), "has space".repeat(6), null]) assert.equal(isVerifier(bad), false, String(bad));
});

test("a code issued with a challenge needs the matching verifier", () => {
  const row = { state: "s1", challenge: CHALLENGE };
  assert.deepEqual(mayRedeem(row, { state: "s1", verifier: VERIFIER }), { ok: true });
  // a pasted code carries no state: the verifier alone binds it
  assert.deepEqual(mayRedeem(row, { verifier: VERIFIER }), { ok: true });
  // the attack: someone else's link opened on an install that never started this sign-in
  assert.deepEqual(mayRedeem(row, { state: "s1" }), { ok: false, why: "verifier_missing" });
  assert.deepEqual(mayRedeem(row, { state: "s1", verifier: "" }), { ok: false, why: "verifier_missing" });
  assert.deepEqual(mayRedeem(row, { state: "s1", verifier: "x".repeat(43) }), { ok: false, why: "verifier_wrong" });
  assert.deepEqual(mayRedeem(row, { state: "s1", verifier: 42 }), { ok: false, why: "verifier_wrong" });
  assert.deepEqual(mayRedeem(row, { state: "other", verifier: VERIFIER }), { ok: false, why: "state" });
});

test("released apps (no challenge, no verifier) still sign in; the two kinds never mix", () => {
  const legacy = { state: "s1", challenge: null };
  assert.deepEqual(mayRedeem(legacy, { state: "s1" }), { ok: true });
  assert.deepEqual(mayRedeem(legacy, {}), { ok: true });
  assert.deepEqual(mayRedeem(legacy, { state: "nope" }), { ok: false, why: "state" });
  // a new app never redeems a code that was issued without its challenge
  assert.deepEqual(mayRedeem(legacy, { state: "s1", verifier: VERIFIER }), { ok: false, why: "verifier_unexpected" });
  // and legacy codes can be switched off once old apps are gone
  assert.deepEqual(mayRedeem(legacy, { state: "s1" }, { requirePkce: true }), { ok: false, why: "legacy_off" });
  assert.deepEqual(mayRedeem({ state: "s1", challenge: CHALLENGE }, { state: "s1", verifier: VERIFIER }, { requirePkce: true }), { ok: true });
  assert.equal(requirePkce({ HANDOFF_REQUIRE_PKCE: "1" }), true);
  assert.equal(requirePkce({}), false);
});

test("the connect page accepts no challenge (old apps) or a well-formed one, never a broken one", () => {
  assert.deepEqual(readChallenge(undefined), { ok: true, challenge: null });
  assert.deepEqual(readChallenge(""), { ok: true, challenge: null });
  assert.deepEqual(readChallenge(CHALLENGE), { ok: true, challenge: CHALLENGE });
  assert.deepEqual(readChallenge("<script>"), { ok: false });
  assert.deepEqual(readChallenge(["a"]), { ok: false });
});

test("signing in on the way keeps the state and the challenge", () => {
  assert.equal(connectPath("abc", CHALLENGE), `/app/connect?state=abc&challenge=${CHALLENGE}`);
  assert.equal(connectPath("a b", null), "/app/connect?state=a%20b");
});

test("the routes use it: challenge stored with the code, verifier checked at exchange, code burnt on any attempt", () => {
  const read = (p) => readFileSync(new URL(`../${p}`, import.meta.url), "utf8");
  const db = read("lib/db.ts");
  assert.match(db, /insert into app\.handoffs \(code, state, challenge, user_id, expires_at\)/);
  assert.match(db, /update app\.handoffs set used = true[\s\S]*returning user_id, state, challenge/);
  assert.match(db, /mayRedeem\(/);
  assert.match(read("app/api/app/exchange/route.ts"), /body\.verifier/);
  assert.match(read("app/api/app/handoff/route.ts"), /readChallenge\(body\.challenge\)/);
  assert.match(read("app/app/connect/page.tsx"), /connectPath\(state, challenge\)/);
  const m = read("supabase/migrations/0011_handoff_pkce.sql");
  assert.match(m, /alter table app\.handoffs add column if not exists challenge text/);
});
