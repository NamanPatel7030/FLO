// A stand-in for everything Flo talks to on the network during the E2E run, on 127.0.0.1:
// the Flo account server (sign-in, /me, update check) and the speech model host. The app is
// pointed here by FLO_E2E_ACCOUNT_URL / FLO_E2E_MODEL_URL (test builds only, see src-tauri/src/e2e.rs).
import http from "node:http";
import fs from "node:fs";
import crypto from "node:crypto";

export const USER = { id: "u_e2e", email: "e2e@flo.test", name: "Ada Tester" };
export const PASSWORD = "correct-horse-battery";

export async function startMock({ modelFile } = {}) {
  const state = {
    connects: [], // states seen on /app/connect (the browser leg of Google sign-in)
    challenges: new Map(), // state → PKCE challenge Flo sent with it (base64url(sha256(verifier)))
    exchanges: [], // every POST /api/app/exchange: { code, state, verifier: bool, ok }
    opened: [], // URLs the app asked the "browser" to open
    requests: [], // every request, "METHOD /path"
    tokens: new Set(),
    codes: new Map(), // one-time code → { state (null: any), challenge (null: issued the pre-PKCE way) }
    update: null, // { version, notes } → the update endpoint offers it
    modelDownloads: 0,
  };

  const json = (res, code, body) => {
    res.writeHead(code, { "content-type": "application/json" });
    res.end(JSON.stringify(body ?? {}));
  };
  const readBody = (req) =>
    new Promise((resolve) => {
      let b = "";
      req.on("data", (c) => (b += c));
      req.on("end", () => {
        try {
          resolve(JSON.parse(b || "{}"));
        } catch {
          resolve({});
        }
      });
    });
  // the browser leg: Flo opens /app/connect?state=…&challenge=… (the challenge of a verifier it keeps)
  const noteConnect = (state_, challenge) => {
    if (!state_) return;
    state.connects.push(state_);
    if (challenge) state.challenges.set(state_, challenge);
  };
  const challengeOf = (verifier) => crypto.createHash("sha256").update(String(verifier), "utf8").digest("base64url");
  const issueToken = () => {
    const t = "tok_" + crypto.randomBytes(12).toString("hex");
    state.tokens.add(t);
    return t;
  };

  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url, "http://127.0.0.1");
    state.requests.push(`${req.method} ${url.pathname}`);
    const p = url.pathname;

    // ── test-side helpers ──────────────────────────────────────────────────────────────
    if (p === "/__e2e/open") {
      // the fake browser (support/fake-browser.sh) reports what Flo asked it to open
      const target = url.searchParams.get("url") ?? "";
      state.opened.push(target);
      try {
        const t = new URL(target);
        if (t.pathname === "/app/connect") noteConnect(t.searchParams.get("state"), t.searchParams.get("challenge"));
      } catch {}
      return json(res, 200, { ok: true });
    }

    // ── account server ─────────────────────────────────────────────────────────────────
    if (p === "/app/connect") {
      noteConnect(url.searchParams.get("state"), url.searchParams.get("challenge"));
      res.writeHead(200, { "content-type": "text/html" });
      return res.end("<p>Signed in with Google (mock). You can go back to Flo.</p>");
    }
    if (p === "/api/app/exchange" && req.method === "POST") {
      const b = await readBody(req);
      // like the website (website/lib/handoff-logic.ts): a code issued with a challenge needs the
      // matching verifier; one issued without (apps before PKCE) is redeemed only without one; every
      // code is spent by its first attempt
      const code = String(b.code ?? "").trim().toUpperCase();
      const seen = { code, state: b.state ?? null, verifier: !!b.verifier, ok: false };
      state.exchanges.push(seen);
      if (!state.codes.has(code)) return json(res, 400, { error: "That code expired. Try again." });
      const want = state.codes.get(code);
      state.codes.delete(code);
      if (want.state && b.state && want.state !== b.state) return json(res, 400, { error: "state mismatch" });
      const pkceOk = want.challenge ? !!b.verifier && challengeOf(b.verifier) === want.challenge : !b.verifier;
      if (!pkceOk) return json(res, 401, { error: "That code is invalid, used or expired. Start sign-in again from Flo." });
      seen.ok = true;
      return json(res, 200, { token: issueToken(), user: USER });
    }
    if (p === "/api/app/login" && req.method === "POST") {
      const b = await readBody(req);
      if (b.email === USER.email && b.password === PASSWORD) return json(res, 200, { token: issueToken(), user: USER });
      return json(res, 401, { error: "Wrong email or password." });
    }
    if (p === "/api/app/me") {
      const t = (req.headers.authorization ?? "").replace(/^Bearer\s+/i, "");
      return state.tokens.has(t) ? json(res, 200, { user: USER }) : json(res, 401, { error: "signed out" });
    }
    if (p.startsWith("/api/updates/")) {
      if (!state.update) {
        res.writeHead(204);
        return res.end();
      }
      return json(res, 200, { version: state.update.version, notes: state.update.notes ?? "", pub_date: new Date().toISOString(), url: "https://example.invalid/flo.tar.gz", signature: "" });
    }

    // ── speech models: every file is the small real Whisper model the harness fetched ──
    if (p.startsWith("/models/")) {
      if (!modelFile || !fs.existsSync(modelFile)) return json(res, 404, { error: "no model fixture (run npm run fetch-model)" });
      const size = fs.statSync(modelFile).size;
      const range = /bytes=(\d+)-/.exec(req.headers.range ?? "");
      const start = range ? Number(range[1]) : 0;
      if (start >= size) {
        res.writeHead(416);
        return res.end();
      }
      state.modelDownloads++;
      res.writeHead(range ? 206 : 200, {
        "content-type": "application/octet-stream",
        "content-length": String(size - start),
        ...(range ? { "content-range": `bytes ${start}-${size - 1}/${size}` } : {}),
      });
      return fs.createReadStream(modelFile, { start }).pipe(res);
    }

    // anything else Flo might ask its account host (sync, phone relay, usage…): nothing here
    json(res, 404, {});
  });

  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  const port = server.address().port;
  return {
    url: `http://127.0.0.1:${port}`,
    state,
    /**
     * A one-time code, as the website would show it after Google sign-in: bound to the challenge Flo
     * sent for that sign-in. `forState` null = a pasted code (no state check); the challenge is then
     * the one of the latest sign-in Flo started. `opts.challenge` overrides it (e.g. someone else's
     * sign-in), `opts.legacy` issues it the pre-PKCE way (no challenge).
     */
    issueCode(forState = null, opts = {}) {
      const c = "E2E-" + crypto.randomBytes(3).toString("hex").toUpperCase();
      const latest = state.connects.at(-1);
      const challenge = opts.legacy ? null : (opts.challenge ?? state.challenges.get(forState ?? latest) ?? null);
      state.codes.set(c, { state: forState, challenge });
      return c;
    },
    /** tell the mock about a sign-in Flo started when the fake browser couldn't report it */
    noteConnect,
    challengeOf,
    close: () => new Promise((r) => server.close(r)),
  };
}
