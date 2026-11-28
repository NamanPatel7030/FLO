import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { expect, test, type Page } from "@playwright/test";

// The Content-Security-Policy the desktop app ships with (src-tauri/tauri.conf.json → app.security.csp),
// applied to the BUILT frontend in a browser: every dashboard page, the island and the permission
// guide must load and work without a single violation.
//
// What this does and doesn't prove: it is the app's own frontend under the app's own policy, in
// Chromium (≈ WebView2) and WebKit (≈ WKWebView / WebKitGTK), with the mock backend. It is not the
// real webview: Tauri's IPC (`ipc:` / `http://ipc.localhost`, allowed in connect-src) and the
// hashes Tauri adds for inline scripts at build time are imitated here, not exercised.
//
// Only against the production build (CI: `vite build && vite preview`). The Vite dev server
// injects inline scripts and a websocket that the shipped policy rightly refuses.
const BUILT = !!process.env.CI;

type Csp = Record<string, string | string[]>;
const conf = JSON.parse(readFileSync(new URL("../../src-tauri/tauri.conf.json", import.meta.url), "utf8"));
const security = conf.app.security as { csp: Csp | string | null; devCsp?: Csp | string | null; dangerousDisableAssetCspModification?: boolean | string[] };

function policy(csp: Csp, inlineScriptHashes: string[]): string {
  return Object.entries(csp)
    .map(([k, v]) => {
      let val = Array.isArray(v) ? v.join(" ") : v;
      // Tauri hashes the inline scripts of the built HTML into script-src when it bundles the app
      if (k === "script-src" && inlineScriptHashes.length) val += " " + inlineScriptHashes.map((h) => `'sha256-${h}'`).join(" ");
      return `${k} ${val}`;
    })
    .join("; ");
}

const inlineHashes = (html: string) =>
  [...html.matchAll(/<script(?![^>]*\bsrc=)[^>]*>([\s\S]*?)<\/script>/g)].map((m) => createHash("sha256").update(m[1], "utf8").digest("base64"));

/** Serve every document with the app's policy and collect what it blocks. */
async function underCsp(page: Page): Promise<string[]> {
  const violations: string[] = [];
  await page.exposeFunction("__cspViolation", (v: string) => violations.push(v));
  await page.addInitScript(() => {
    document.addEventListener("securitypolicyviolation", (e) => {
      (window as unknown as { __cspViolation: (v: string) => void }).__cspViolation(`${e.effectiveDirective} blocked ${e.blockedURI || "inline"} (${e.sourceFile ?? ""}:${e.lineNumber ?? ""})`);
    });
  });
  await page.route("**/*", async (route) => {
    if (route.request().resourceType() !== "document") return route.continue();
    const response = await route.fetch();
    const html = await response.text();
    await route.fulfill({ response, body: html, headers: { ...response.headers(), "content-security-policy": policy(security.csp as Csp, inlineHashes(html)) } });
  });
  page.on("console", (m) => {
    if (/content security policy|refused to (load|execute|apply|connect)/i.test(m.text())) violations.push(`console: ${m.text()}`);
  });
  return violations;
}

test("the app ships a real policy", () => {
  const csp = security.csp as Csp;
  expect(csp, "csp must not be null").toBeTruthy();
  expect(typeof csp).toBe("object");
  expect(csp["default-src"]).toBe("'self'");
  // no inline or eval'd script, no plugins, no frames, no form posts, no remote script or connect
  expect(csp["script-src"]).toBe("'self'");
  for (const d of ["script-src", "connect-src", "default-src"]) expect(String(csp[d])).not.toMatch(/unsafe-eval|unsafe-inline|\*|https?:(?!\/\/ipc\.localhost)/);
  expect(csp["object-src"]).toBe("'none'");
  expect(csp["frame-src"]).toBe("'none'");
  expect(csp["form-action"]).toBe("'none'");
  expect(String(csp["connect-src"])).toContain("ipc:");
  // style-src keeps 'unsafe-inline' (animation libraries add <style>); Tauri must not add a nonce
  // there, which would switch 'unsafe-inline' off
  expect(security.dangerousDisableAssetCspModification).toEqual(["style-src"]);
  // development (Vite dev server: HMR websocket, inline preamble) has its own, looser policy
  expect(String((security.devCsp as Csp)["connect-src"])).toContain("ws://localhost:1420");
});

test.describe("under the shipped policy", () => {
  test.skip(!BUILT, "needs the production build (run with CI=1): the dev server's own inline scripts would trip the policy");

  test("the policy is enforced by the browser (an inline script is blocked)", async ({ page }) => {
    const violations = await underCsp(page);
    await page.goto("/#/home");
    await expect(page.locator("#root")).not.toBeEmpty();
    expect(violations).toEqual([]);
    await page.evaluate(() => {
      const s = document.createElement("script");
      s.textContent = "window.__injected = 1";
      document.body.appendChild(s);
    });
    await expect.poll(() => violations.length).toBeGreaterThan(0);
    expect(violations.join("\n")).toMatch(/script-src/);
    expect(await page.evaluate(() => (window as unknown as { __injected?: number }).__injected)).toBeUndefined();
  });

  test("every dashboard page renders with no violation", async ({ page }) => {
    test.slow();
    const violations = await underCsp(page);
    const errors: string[] = [];
    page.on("pageerror", (e) => errors.push(e.message));
    const pages = [
      "home", "assistant", "todos", "projects", "projects/p", "notes", "notes/n1", "analytics", "history", "typing", "context",
      "skills", "skills/knowledge", "skills/connections", "agent", "agent/slack", "agent/engine", "agent/apps", "agent/customize",
      "settings", "settings/general", "settings/appearance", "settings/voice", "settings/ai", "settings/privacy", "settings/integrations",
      "settings/permissions", "settings/notch", "settings/account", "settings/about", "settings/dictionary",
    ];
    for (const p of pages) {
      await page.goto(`/#/${p}`);
      await expect(page.locator("#root")).not.toBeEmpty();
      await page.waitForTimeout(400);
    }
    // something interactive: open and close the phone pairing dialog (QR drawn as inline SVG)
    await page.goto("/#/settings/general");
    const pair = page.getByRole("button", { name: /pair your android phone/i });
    if (await pair.count()) {
      await pair.first().click();
      await expect(page.getByTestId("pair-dialog")).toBeVisible();
      await page.waitForTimeout(600);
    }
    expect(errors).toEqual([]);
    expect(violations).toEqual([]);
  });

  test("the sign-in screen renders with no violation", async ({ browser }) => {
    const ctx = await browser.newContext({ storageState: { cookies: [], origins: [] } });
    const page = await ctx.newPage();
    const violations = await underCsp(page);
    await page.goto("/#/home");
    await expect(page.locator("#root")).not.toBeEmpty();
    await page.waitForTimeout(800);
    expect(violations).toEqual([]);
    await ctx.close();
  });

  test("the island and the permission guide render with no violation", async ({ page }) => {
    const violations = await underCsp(page);
    const errors: string[] = [];
    page.on("pageerror", (e) => errors.push(e.message));
    for (const p of ["island", "island?demo=1", "perm-guide"]) {
      await page.goto(`/#/${p}`);
      // a different hash on the same document doesn't reload it: force the route's own bundle path
      await page.reload();
      await expect(page.locator("#root")).not.toBeEmpty();
      await page.waitForTimeout(600);
    }
    // the island reacting to events (listening, a Claude card, now playing artwork as a data: URL)
    await page.goto("/#/island");
    await page.reload();
    await page.evaluate(() => {
      const m = (window as unknown as { __floMock?: { emit?: (e: string, p: unknown) => void } }).__floMock;
      m?.emit?.("flo://state", { state: "listening" });
    });
    await page.waitForTimeout(600);
    expect(errors).toEqual([]);
    expect(violations).toEqual([]);
  });
});
