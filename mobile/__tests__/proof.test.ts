import { ApiError, claimPairing, createHttpApi, type FetchLike } from '../src/api/client';
import { parseComputer } from '../src/lib/computer';
import { isPairKey, parsePairPayload, type PairKey } from '../src/lib/pairing';
import { actionBody, actionMac, b64url, fromB64url, hmacSha256, needsProof, newNonce, refusal, sha256, signAction, utf8 } from '../src/lib/proof';

const ZERO_KEY: PairKey = { kid: '0123456789abcdef', k: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA' };
// node's crypto as the oracle (the app itself has no crypto dependency; no @types/node here)
type NodeBytes = Uint8Array & { toString(enc: 'hex' | 'base64url'): string };
interface NodeHash {
  update(data: Uint8Array | string, enc?: 'utf8'): NodeHash;
  digest(enc: 'hex' | 'base64url'): string;
}
const { createHash, createHmac, randomBytes } = jest.requireActual('crypto') as {
  createHash(alg: string): NodeHash;
  createHmac(alg: string, key: Uint8Array): NodeHash;
  randomBytes(n: number): NodeBytes;
};
const hex = (b: Uint8Array) => Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('');

describe('sha256 / hmac (pure JS, checked against node:crypto)', () => {
  it('matches the FIPS vectors', () => {
    expect(hex(sha256(utf8('')))).toBe('e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855');
    expect(hex(sha256(utf8('abc')))).toBe('ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad');
  });

  it('matches node for every length around the block boundaries', () => {
    for (const n of [0, 1, 54, 55, 56, 57, 63, 64, 65, 119, 120, 128, 1000]) {
      const data = randomBytes(n);
      expect(hex(sha256(data))).toBe(createHash('sha256').update(data).digest('hex'));
    }
  });

  it('hmac matches RFC 4231 case 2 and node for short, block-sized and long keys', () => {
    expect(hex(hmacSha256(utf8('Jefe'), utf8('what do ya want for nothing?')))).toBe('5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843');
    for (const keyLen of [1, 32, 64, 65, 131]) {
      const key = randomBytes(keyLen);
      const msg = randomBytes(200);
      expect(hex(hmacSha256(key, msg))).toBe(createHmac('sha256', key).update(msg).digest('hex'));
    }
  });

  it('utf8 and base64url agree with node (Hindi, emoji, every tail length)', () => {
    const text = 'नमस्ते 👋 "quoted" \n ok';
    expect(hex(sha256(utf8(text)))).toBe(createHash('sha256').update(text, 'utf8').digest('hex'));
    for (let n = 0; n < 40; n++) {
      const b = randomBytes(n);
      expect(b64url(b)).toBe(b.toString('base64url'));
      expect(hex(fromB64url(b64url(b))!)).toBe(b.toString('hex'));
    }
    expect(fromB64url('a+b/')).toBeNull();
    expect(fromB64url('abc=')).toBeNull();
  });
});

describe('the action proof (docs/mobile-api.md, phone-contract test vector)', () => {
  it('reproduces the contract test vector', () => {
    const body = '{"kind":"approve","target":"q-1","value":null}';
    expect(actionBody('approve', 'q-1', undefined)).toBe(body);
    expect(actionMac(ZERO_KEY, 1800000000, 'nonce-nonce-nonce', body)).toBe('o2jP-0v-Vd1T_xRLjjlLr20DIX5u9NabwF9PXPMGMp8');
    expect(signAction(ZERO_KEY, 'approve', 'q-1', undefined, { now: 1800000000_000, nonce: 'nonce-nonce-nonce' })).toEqual({
      v: 1,
      kid: '0123456789abcdef',
      ts: 1800000000,
      nonce: 'nonce-nonce-nonce',
      body,
      mac: 'o2jP-0v-Vd1T_xRLjjlLr20DIX5u9NabwF9PXPMGMp8',
    });
  });

  it('signs the value inside the body (reply text, choice, setting)', () => {
    expect(JSON.parse(signAction(ZERO_KEY, 'reply', 's1', 'हाँ, go "ahead"').body)).toEqual({ kind: 'reply', target: 's1', value: 'हाँ, go "ahead"' });
    expect(JSON.parse(signAction(ZERO_KEY, 'choose', 's1', { id: 'q', answers: [['A']] }).body)).toEqual({ kind: 'choose', target: 's1', value: { id: 'q', answers: [['A']] } });
    expect(JSON.parse(signAction(ZERO_KEY, 'setting', 'sounds', false).body)).toEqual({ kind: 'setting', target: 'sounds', value: false });
  });

  it('a verifier with the key accepts it, and rejects a changed body', () => {
    const key: PairKey = { kid: 'a1b2c3d4e5f60718', k: randomBytes(32).toString('base64url') };
    const p = signAction(key, 'reply', 'sess-1', 'ship it');
    const mac = (body: string) => createHmac('sha256', fromB64url(key.k)!).update(`flo-action-v1\n${p.kid}\n${p.ts}\n${p.nonce}\n${body}`).digest('base64url');
    expect(p.mac).toBe(mac(p.body));
    expect(p.mac).not.toBe(mac(p.body.replace('ship it', 'rm -rf')));
    expect(p.mac).toMatch(/^[A-Za-z0-9_-]{43}$/);
    expect(Math.abs(p.ts - Date.now() / 1000)).toBeLessThan(5);
    expect(Number.isInteger(p.ts)).toBe(true);
  });

  it('never reuses a nonce and keeps to the allowed alphabet and length', () => {
    const seen = new Set<string>();
    for (let i = 0; i < 2000; i++) {
      const n = newNonce();
      expect(n).toMatch(/^[A-Za-z0-9_-]{16,64}$/);
      seen.add(n);
    }
    expect(seen.size).toBe(2000);
    // also with no secure random and a frozen clock
    const now = jest.spyOn(Date, 'now').mockReturnValue(1);
    const rnd = jest.spyOn(Math, 'random').mockReturnValue(0.5);
    try {
      expect(newNonce()).not.toBe(newNonce());
    } finally {
      now.mockRestore();
      rnd.mockRestore();
    }
  });

  it('refuses to sign with a damaged key', () => {
    expect(() => signAction({ kid: ZERO_KEY.kid, k: 'short' }, 'approve', 'q', undefined)).toThrow();
  });

  it('knows which kinds need a proof and what the computer\'s refusals mean', () => {
    expect(needsProof('todo_done')).toBe(false);
    expect(needsProof('todo_reopen')).toBe(false);
    for (const k of ['approve', 'reject', 'reply', 'choose', 'setting', 'hello']) expect(needsProof(k)).toBe(true);
    expect(refusal("This phone's pairing is no longer known to your computer. Pair it again from Flo's Settings.")).toBe('unknown');
    expect(refusal("This phone can't do that yet. On your computer open Flo, Settings, Pair your Android phone, and scan the code with the newest Flo on this phone.")).toBe('unpaired');
    expect(refusal("That took too long to reach your computer (or this phone's clock is wrong). Try again.")).toBe('stale');
    expect(refusal("Flo on your computer doesn't know that action yet. Update Flo.")).toBe('old-desktop');
    expect(refusal('That question already closed on your computer.')).toBeNull();
    expect(refusal(null)).toBeNull();
  });
});

describe('the pairing QR code', () => {
  const K = 'q83vEjRWeJCrze8SNFZ4kKvN7xI0VniQq83vEjRWeJA';
  it('reads kid + k next to the code', () => {
    expect(parsePairPayload(`flo-pair://flo.hellonaman.com/483920?scheme=https&kid=0123456789abcdef&k=${K}`)).toEqual({
      server: 'https://flo.hellonaman.com',
      code: '483920',
      key: { kid: '0123456789abcdef', k: K },
    });
    expect(parsePairPayload(`flo-pair://192.168.1.20:3000/483920?k=${K}&kid=0123456789abcdef`)?.key).toEqual({ kid: '0123456789abcdef', k: K });
  });

  it('still pairs, without a key, when the key is missing or malformed (an older desktop)', () => {
    const bare = { server: 'https://flo.hellonaman.com', code: '483920' };
    expect(parsePairPayload('flo-pair://flo.hellonaman.com/483920')).toEqual(bare);
    expect(parsePairPayload('flo-pair://flo.hellonaman.com/483920?scheme=https&kid=0123456789abcdef')).toEqual(bare);
    expect(parsePairPayload(`flo-pair://flo.hellonaman.com/483920?k=${K}`)).toEqual(bare);
    expect(parsePairPayload(`flo-pair://flo.hellonaman.com/483920?kid=0123456789ABCDEF&k=${K}`)).toEqual(bare); // uppercase hex
    expect(parsePairPayload(`flo-pair://flo.hellonaman.com/483920?kid=0123456789abcde&k=${K}`)).toEqual(bare); // 15 hex
    expect(parsePairPayload(`flo-pair://flo.hellonaman.com/483920?kid=0123456789abcdef&k=${K}=`)).toEqual(bare); // padded
    expect(parsePairPayload(`flo-pair://flo.hellonaman.com/483920?kid=0123456789abcdef&k=${K.slice(1)}`)).toEqual(bare); // 42 chars
  });

  it('isPairKey', () => {
    expect(isPairKey({ kid: '0123456789abcdef', k: K })).toBe(true);
    expect(isPairKey({ kid: '0123456789abcdef' })).toBe(false);
    expect(isPairKey(null)).toBe(false);
  });
});

describe('the API client and the key', () => {
  const KEY: PairKey = { kid: 'a1b2c3d4e5f60718', k: randomBytes(32).toString('base64url') };
  function server() {
    const calls: { url: string; method: string; body: string; headers: Record<string, string> }[] = [];
    const fn: FetchLike = async (url, init) => {
      const body = typeof init?.body === 'string' ? init.body : '';
      calls.push({ url, method: init?.method ?? 'GET', body, headers: (init?.headers ?? {}) as Record<string, string> });
      if (url.endsWith('/pair/claim')) return new Response(JSON.stringify({ deviceToken: 'tok', user: { name: 'N', email: 'e' } }), { status: 200 });
      const b = body ? JSON.parse(body) : {};
      return new Response(JSON.stringify({ action: { id: 7, kind: b.kind, target: b.target, value: b.value ?? null, status: 'pending' } }), { status: 202 });
    };
    return { fn, calls };
  }
  const verify = (p: { kid: string; ts: number; nonce: string; body: string; mac: string }) =>
    createHmac('sha256', fromB64url(KEY.k)!).update(`flo-action-v1\n${p.kid}\n${p.ts}\n${p.nonce}\n${p.body}`).digest('base64url') === p.mac;

  it('claims with the six digits only: the key never goes to the server', async () => {
    const { fn, calls } = server();
    const target = parsePairPayload(`flo-pair://flo.app/483920?kid=${KEY.kid}&k=${KEY.k}`)!;
    await claimPairing(target.server, { code: target.code, deviceName: 'Pixel', platform: 'android' }, fn);
    expect(JSON.parse(calls[0].body)).toEqual({ code: '483920', deviceName: 'Pixel', platform: 'android' });
    expect(JSON.stringify(calls)).not.toContain(KEY.k);
    expect(calls[0].url).not.toContain('kid');
  });

  it('signs every action, with a fresh nonce each time, and never sends the key', async () => {
    const { fn, calls } = server();
    const api = createHttpApi('https://flo.app', 'tok', fn, () => KEY);
    await api.sendAction('approve', 'q-1');
    await api.sendAction('approve', 'q-1');
    await api.sendAction('reply', 's1', 'yes please');
    await api.sendAction('setting', 'sounds', true);
    await api.sendAction('todo_done', 't1');
    const sent = calls.map((c) => JSON.parse(c.body));
    for (const b of sent) {
      expect(b.proof.v).toBe(1);
      expect(b.proof.kid).toBe(KEY.kid);
      expect(verify(b.proof)).toBe(true);
      const signed = JSON.parse(b.proof.body);
      expect(signed.kind).toBe(b.kind);
      expect(signed.target).toBe(b.target);
      expect(signed.value).toEqual(b.value ?? null);
      expect(Object.keys(signed).sort()).toEqual(['kind', 'target', 'value']);
    }
    expect(sent[0].proof.nonce).not.toBe(sent[1].proof.nonce);
    expect(JSON.stringify(calls)).not.toContain(KEY.k);
  });

  it('says hello with the device name inside the signed body only', async () => {
    const { fn, calls } = server();
    const api = createHttpApi('https://flo.app', 'tok', fn, () => KEY);
    const a = await api.hello("Parth's Pixel 9");
    expect(a.kind).toBe('hello');
    const b = JSON.parse(calls[0].body);
    expect(calls[0].url).toBe('https://flo.app/api/mobile/actions');
    expect({ kind: b.kind, target: b.target, value: b.value }).toEqual({ kind: 'hello', target: KEY.kid, value: null });
    expect(JSON.parse(b.proof.body)).toEqual({ kind: 'hello', target: KEY.kid, value: { name: "Parth's Pixel 9" } });
    expect(verify(b.proof)).toBe(true);
  });

  it('a phone without a key: to-dos go unsigned, everything else asks to pair again without a request', async () => {
    const { fn, calls } = server();
    const api = createHttpApi('https://flo.app', 'tok', fn);
    await api.sendAction('todo_done', 't1');
    expect(JSON.parse(calls[0].body)).toEqual({ kind: 'todo_done', target: 't1' });
    for (const kind of ['approve', 'reject', 'reply', 'choose', 'setting'] as const) {
      await expect(api.sendAction(kind, 'x', kind === 'reply' ? 'hi' : undefined)).rejects.toThrow(/Pair again to approve from your phone/);
    }
    await expect(api.hello('Pixel')).rejects.toBeInstanceOf(ApiError);
    expect(calls).toHaveLength(1);
  });

  it('picks up a key that arrives later (pairing again) without a new client', async () => {
    const { fn, calls } = server();
    let key: PairKey | null = null;
    const api = createHttpApi('https://flo.app', 'tok', fn, () => key);
    await expect(api.sendAction('approve', 'q')).rejects.toThrow();
    key = KEY;
    await api.sendAction('approve', 'q');
    expect(verify(JSON.parse(calls[0].body).proof)).toBe(true);
  });

  it('a null snapshot is normal (you are at your computer) and hello actions are kept', () => {
    const snap = parseComputer({ state: null, updatedAt: null, actions: [{ id: 3, kind: 'hello', target: KEY.kid, value: null, status: 'done', message: 'This phone can now approve and reply from Flo.' }] });
    expect(snap.state).toBeNull();
    expect(snap.actions[0]).toMatchObject({ kind: 'hello', status: 'done' });
    expect(parseComputer({}).state).toBeNull();
  });
});
