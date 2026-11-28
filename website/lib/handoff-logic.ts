/**
 * Desktop sign-in handoff, bound to the device that started it (PKCE, RFC 7636 S256).
 *
 *   Flo (desktop) keeps a random `verifier` on that computer and opens
 *     /app/connect?state=<state>&challenge=<base64url(sha256(verifier))>
 *   the signed-in browser gets a one-time code stored WITH that challenge (POST /api/app/handoff)
 *   Flo swaps it: POST /api/app/exchange {code, state, verifier}; the server recomputes the challenge.
 *
 * So a `flo://auth?code=…` link (or a pasted code) is worth nothing to any other install: it has no
 * verifier for it. Released apps (0.1.11 and older) send no challenge and no verifier; their codes are
 * stored without one ("legacy") and are redeemed the old way. The two never mix: a code issued with a
 * challenge always needs its verifier, and a verifier never redeems a code issued without a challenge.
 * Set HANDOFF_REQUIRE_PKCE=1 once every supported app sends a challenge to turn legacy codes off.
 *
 * Pure (no server-only imports) so `node --test tests/handoff-logic.test.mjs` runs it directly.
 */
import { createHash, timingSafeEqual } from "node:crypto";

/** base64url(sha256(...)) is always 43 characters. */
const CHALLENGE_RE = /^[A-Za-z0-9_-]{43}$/;
/** RFC 7636 §4.1: 43 to 128 unreserved characters. */
const VERIFIER_RE = /^[A-Za-z0-9._~-]{43,128}$/;

export const isChallenge = (s: unknown): s is string => typeof s === "string" && CHALLENGE_RE.test(s);
export const isVerifier = (s: unknown): s is string => typeof s === "string" && VERIFIER_RE.test(s);

export const challengeOf = (verifier: string) => createHash("sha256").update(verifier, "utf8").digest("base64url");

function same(a: string, b: string): boolean {
  const x = Buffer.from(a, "utf8");
  const y = Buffer.from(b, "utf8");
  return x.length === y.length && timingSafeEqual(x, y);
}

/** What /app/connect and POST /api/app/handoff accept: absent = a legacy app, present = must be well-formed. */
export function readChallenge(raw: unknown): { ok: true; challenge: string | null } | { ok: false } {
  if (raw === undefined || raw === null || raw === "") return { ok: true, challenge: null };
  return isChallenge(raw) ? { ok: true, challenge: raw } : { ok: false };
}

/** Where /app/connect sends a signed-out visitor: back here with the same state and challenge. */
export function connectPath(state: string, challenge: string | null): string {
  return `/app/connect?state=${encodeURIComponent(state)}${challenge ? `&challenge=${encodeURIComponent(challenge)}` : ""}`;
}

export type HandoffRow = { state: string; challenge: string | null };
export type Presented = { state?: string; verifier?: unknown };
export type Refusal = "state" | "verifier_missing" | "verifier_wrong" | "verifier_unexpected" | "legacy_off";

/**
 * May this (already claimed, unexpired, unused) code be redeemed by what the app presented?
 * The caller has marked the code used either way: one attempt per code.
 */
export function mayRedeem(row: HandoffRow, got: Presented, opts: { requirePkce?: boolean } = {}): { ok: true } | { ok: false; why: Refusal } {
  if (got.state && !same(got.state, row.state)) return { ok: false, why: "state" };
  const sent = got.verifier !== undefined && got.verifier !== null && got.verifier !== "";
  if (row.challenge) {
    if (!sent) return { ok: false, why: "verifier_missing" };
    if (!isVerifier(got.verifier) || !same(challengeOf(got.verifier), row.challenge)) return { ok: false, why: "verifier_wrong" };
    return { ok: true };
  }
  // issued without a challenge: only an app that sends no verifier (0.1.11 and older) may redeem it
  if (sent) return { ok: false, why: "verifier_unexpected" };
  if (opts.requirePkce) return { ok: false, why: "legacy_off" };
  return { ok: true };
}

export const requirePkce = (env: Record<string, string | undefined> = process.env) => env.HANDOFF_REQUIRE_PKCE === "1";
