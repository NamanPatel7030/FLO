// Proof that an action comes from the phone that scanned the pairing code on the computer's screen
// (docs/mobile-api.md, "Who may act on the computer").
//
// The computer makes a key when it shows the QR code; the key reaches this phone only through the
// camera and never goes to Flo's server. Every action is signed with it (HMAC-SHA256) and the
// computer acts only on what was signed. Pure functions, unit-tested in __tests__/proof.test.ts
// with the same test vector as the desktop (src-tauri/src/phone_trust.rs).
import type { PairKey } from './pairing';

export interface ActionProof {
  v: 1;
  kid: string;
  /** unix seconds, this phone's clock */
  ts: number;
  nonce: string;
  /** the JSON text that was signed: {"kind":…,"target":…,"value":…} */
  body: string;
  mac: string;
}

// ── bytes ────────────────────────────────────────────────────────────────────

export function utf8(text: string): Uint8Array {
  const out: number[] = [];
  for (let i = 0; i < text.length; i++) {
    let c = text.charCodeAt(i);
    if (c >= 0xd800 && c <= 0xdbff && i + 1 < text.length) {
      const d = text.charCodeAt(i + 1);
      if (d >= 0xdc00 && d <= 0xdfff) {
        c = 0x10000 + ((c - 0xd800) << 10) + (d - 0xdc00);
        i++;
      }
    }
    if (c >= 0xd800 && c <= 0xdfff) c = 0xfffd; // a lone surrogate, as TextEncoder does
    if (c < 0x80) out.push(c);
    else if (c < 0x800) out.push(0xc0 | (c >> 6), 0x80 | (c & 63));
    else if (c < 0x10000) out.push(0xe0 | (c >> 12), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
    else out.push(0xf0 | (c >> 18), 0x80 | ((c >> 12) & 63), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
  }
  return Uint8Array.from(out);
}

const B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_';

/** base64url without padding. */
export function b64url(bytes: Uint8Array): string {
  let out = '';
  for (let i = 0; i < bytes.length; i += 3) {
    const a = bytes[i];
    const b = i + 1 < bytes.length ? bytes[i + 1] : 0;
    const c = i + 2 < bytes.length ? bytes[i + 2] : 0;
    out += B64[a >> 2] + B64[((a & 3) << 4) | (b >> 4)];
    if (i + 1 < bytes.length) out += B64[((b & 15) << 2) | (c >> 6)];
    if (i + 2 < bytes.length) out += B64[c & 63];
  }
  return out;
}

/** Null when [text] isn't base64url (padding is not accepted). */
export function fromB64url(text: string): Uint8Array | null {
  if (!/^[A-Za-z0-9_-]*$/.test(text) || text.length % 4 === 1) return null;
  const out = new Uint8Array(Math.floor((text.length * 3) / 4));
  let bits = 0;
  let acc = 0;
  let n = 0;
  for (let i = 0; i < text.length; i++) {
    acc = (acc << 6) | B64.indexOf(text[i]);
    bits += 6;
    if (bits >= 8) {
      bits -= 8;
      out[n++] = (acc >> bits) & 0xff;
    }
  }
  return out;
}

// ── SHA-256 / HMAC (FIPS 180-4, RFC 2104) ────────────────────────────────────
// Hermes has no WebCrypto, and the app has no crypto dependency: 60 lines beat a native module.

const K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
  0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
  0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
  0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);

export function sha256(data: Uint8Array): Uint8Array {
  const h = new Uint32Array([0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19]);
  const len = data.length;
  const padded = new Uint8Array((((len + 8) >> 6) + 1) << 6);
  padded.set(data);
  padded[len] = 0x80;
  const view = new DataView(padded.buffer);
  view.setUint32(padded.length - 8, Math.floor(len / 0x20000000), false);
  view.setUint32(padded.length - 4, (len << 3) >>> 0, false);
  const w = new Uint32Array(64);
  const rotr = (x: number, n: number) => (x >>> n) | (x << (32 - n));
  for (let off = 0; off < padded.length; off += 64) {
    for (let i = 0; i < 16; i++) w[i] = view.getUint32(off + i * 4, false);
    for (let i = 16; i < 64; i++) {
      const s0 = rotr(w[i - 15], 7) ^ rotr(w[i - 15], 18) ^ (w[i - 15] >>> 3);
      const s1 = rotr(w[i - 2], 17) ^ rotr(w[i - 2], 19) ^ (w[i - 2] >>> 10);
      w[i] = (w[i - 16] + s0 + w[i - 7] + s1) >>> 0;
    }
    let [a, b, c, d, e, f, g, hh] = [h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]];
    for (let i = 0; i < 64; i++) {
      const t1 = (hh + (rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25)) + ((e & f) ^ (~e & g)) + K[i] + w[i]) >>> 0;
      const t2 = ((rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22)) + ((a & b) ^ (a & c) ^ (b & c))) >>> 0;
      hh = g;
      g = f;
      f = e;
      e = (d + t1) >>> 0;
      d = c;
      c = b;
      b = a;
      a = (t1 + t2) >>> 0;
    }
    h[0] = (h[0] + a) >>> 0;
    h[1] = (h[1] + b) >>> 0;
    h[2] = (h[2] + c) >>> 0;
    h[3] = (h[3] + d) >>> 0;
    h[4] = (h[4] + e) >>> 0;
    h[5] = (h[5] + f) >>> 0;
    h[6] = (h[6] + g) >>> 0;
    h[7] = (h[7] + hh) >>> 0;
  }
  const out = new Uint8Array(32);
  const ov = new DataView(out.buffer);
  for (let i = 0; i < 8; i++) ov.setUint32(i * 4, h[i], false);
  return out;
}

export function hmacSha256(key: Uint8Array, message: Uint8Array): Uint8Array {
  const k = new Uint8Array(64);
  k.set(key.length > 64 ? sha256(key) : key);
  const inner = new Uint8Array(64 + message.length);
  const outer = new Uint8Array(64 + 32);
  for (let i = 0; i < 64; i++) {
    inner[i] = k[i] ^ 0x36;
    outer[i] = k[i] ^ 0x5c;
  }
  inner.set(message, 64);
  outer.set(sha256(inner), 64);
  return sha256(outer);
}

// ── the proof ────────────────────────────────────────────────────────────────

/** The JSON text that gets signed. `value` is null when the action has none. */
export function actionBody(kind: string, target: string, value: unknown): string {
  return JSON.stringify({ kind, target, value: value === undefined ? null : value });
}

/** mac = base64url(HMAC-SHA256(k, "flo-action-v1\n" + kid + "\n" + ts + "\n" + nonce + "\n" + body)) */
export function actionMac(key: PairKey, ts: number, nonce: string, body: string): string {
  const raw = fromB64url(key.k);
  if (!raw || raw.length !== 32) throw new Error('This phone has no valid pairing key.');
  return b64url(hmacSha256(raw, utf8(`flo-action-v1\n${key.kid}\n${ts}\n${nonce}\n${body}`)));
}

let counter = 0;

/**
 * 22 characters of [A-Za-z0-9_-], never reused. What matters to the computer is that a nonce is
 * used once (it can't be forged without the key either way), so this mixes every source the phone
 * has: the system's random numbers when the runtime offers them, the clock, a counter and
 * Math.random.
 */
export function newNonce(extra = ''): string {
  const seed = new Uint8Array(32);
  const c = (globalThis as { crypto?: { getRandomValues?: (a: Uint8Array) => unknown } }).crypto;
  try {
    c?.getRandomValues?.(seed);
  } catch {
    /* no secure random in this runtime */
  }
  const perf = (globalThis as { performance?: { now?: () => number } }).performance;
  const mix = `${Date.now()}|${perf?.now?.() ?? 0}|${++counter}|${Math.random()}|${Math.random()}|${Math.random()}|${extra}|${b64url(seed)}`;
  return b64url(sha256(utf8(mix)).slice(0, 16));
}

/** A fresh proof (new ts + nonce) for one attempt of one action. */
export function signAction(
  key: PairKey,
  kind: string,
  target: string,
  value: unknown,
  at: { now?: number; nonce?: string } = {},
): ActionProof {
  const ts = Math.floor((at.now ?? Date.now()) / 1000);
  const nonce = at.nonce ?? newNonce(key.kid);
  const body = actionBody(kind, target, value);
  return { v: 1, kid: key.kid, ts, nonce, body, mac: actionMac(key, ts, nonce, body) };
}

/** Kinds the computer refuses without a proof (ticking to-dos still works for phones paired earlier). */
export function needsProof(kind: string): boolean {
  return kind !== 'todo_done' && kind !== 'todo_reopen';
}

export const PAIR_AGAIN_TITLE = 'Pair again to approve from your phone';
export const PAIR_AGAIN_BODY =
  'Answering Claude and changing settings on your computer now needs the code on its screen. On your computer open Flo, Settings, Pair your Android phone, then scan the code here. Notifications, Ask and Dictate keep working.';

/**
 * What a refused action means for this phone (the computer's messages, docs/mobile-api.md):
 *  - 'unknown': the computer no longer knows this phone's key: forget it and pair again
 *  - 'unpaired': an action without a proof was refused: pair again
 *  - 'stale': the clock or the network was too slow: try again
 *  - 'old-desktop': the computer's Flo doesn't know `hello` yet: keep the key, say hello later
 */
export function refusal(message: string | null | undefined): 'unknown' | 'unpaired' | 'stale' | 'old-desktop' | null {
  const m = (message ?? '').toLowerCase();
  if (!m) return null;
  if (m.includes('no longer known')) return 'unknown';
  if (m.includes("can't do that yet") || m.includes('pair this phone again')) return 'unpaired';
  if (m.includes('took too long to reach') || m.includes('clock is wrong')) return 'stale';
  if (m.includes("doesn't know that action")) return 'old-desktop';
  return null;
}
