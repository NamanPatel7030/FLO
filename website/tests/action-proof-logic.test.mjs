// Signed phone actions: the server carries the proof, it never checks or invents it.
// Pure: node --test tests/action-proof-logic.test.mjs
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { ACTION_KINDS, parseAction, parseProof, PROOF_LIMITS } from "../lib/desktop-state.ts";

const proof = { v: 1, kid: "0123456789abcdef", ts: 1_800_000_000, nonce: "n".repeat(22), body: '{"kind":"approve","target":"q-1","value":null}', mac: "m".repeat(43) };

test("a well-formed proof travels with the action, untouched", () => {
  assert.deepEqual(parseAction({ kind: "approve", target: "q-1", proof }), { kind: "approve", target: "q-1", value: null, proof });
  // extra fields in the proof are dropped
  assert.deepEqual(parseProof({ ...proof, extra: 1 }), proof);
  // an older phone sends none: same result as before
  assert.deepEqual(parseAction({ kind: "approve", target: "q-1" }), { kind: "approve", target: "q-1", value: null });
  assert.equal(parseProof(undefined), null);
  assert.equal(parseProof(null), null);
});

test("a malformed proof is refused, not silently dropped", () => {
  const bad = [
    { ...proof, v: 2 },
    { ...proof, kid: "XYZ" },
    { ...proof, kid: "0123456789ABCDEF" },
    { ...proof, ts: "1800000000" },
    { ...proof, ts: -1 },
    { ...proof, nonce: "short" },
    { ...proof, nonce: "has space has space!" },
    { ...proof, body: "" },
    { ...proof, body: "x".repeat(PROOF_LIMITS.bodyChars + 1) },
    { ...proof, mac: "m".repeat(42) },
    "proof",
    [],
  ];
  for (const p of bad) {
    assert.deepEqual(parseProof(p), { error: "Invalid proof." }, JSON.stringify(p).slice(0, 80));
    assert.deepEqual(parseAction({ kind: "approve", target: "q-1", proof: p }), { error: "Invalid proof." });
  }
});

test("hello is an action kind (the paired phone proving it holds the key)", () => {
  assert.ok(ACTION_KINDS.includes("hello"));
  assert.deepEqual(parseAction({ kind: "hello", target: proof.kid, proof }), { kind: "hello", target: proof.kid, value: null, proof });
});

test("the proof is stored, handed to the computer only, and the migration allows it", () => {
  const read = (p) => readFileSync(new URL(`../${p}`, import.meta.url), "utf8");
  const mobile = read("lib/mobile.ts");
  assert.match(mobile, /insert into app\.mobile_actions \(user_id, device_id, kind, target, value, proof\)/);
  // takeActions (the computer) returns it; recentActions (the phone) does not select it
  assert.match(mobile, /returning id, kind, target, value, status, message, created_at, proof`/);
  const recent = mobile.slice(mobile.indexOf("export async function recentActions"), mobile.indexOf("export async function takeActions"));
  assert.doesNotMatch(recent, /proof/);
  const m = read("supabase/migrations/0012_action_proof.sql");
  assert.match(m, /add column if not exists proof jsonb/);
  for (const k of ACTION_KINDS) assert.ok(m.includes(`'${k}'`), `the kind check allows ${k}`);
});
