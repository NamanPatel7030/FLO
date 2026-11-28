// The sign-in fallbacks: paste the one-time code when the browser can't hand back the link, a
// wrong password, email + password, and signing out hides the pill again.
import { appPids, assert, clickButton, ctx, info, invoke, killApp, openUrlViaOs, ready, shot, sleep, toMain, waitFor } from "../support/app.mjs";
import { PASSWORD, USER } from "../support/mock-server.mjs";

describe("sign-in fallbacks", () => {
  it("paste-code: Google sign-in finished by typing the code from the browser", async () => {
    await ready();
    await $("[data-testid=signin]").waitForDisplayed({ timeout: 30000 });
    await clickButton("Continue with Google");
    await $("[data-testid=google-wait]").waitForDisplayed();
    // the website shows the code for the sign-in Flo started, bound to the challenge it sent
    // (read from Flo itself: a CI desktop may have no browser to report the page it was asked to open)
    const pending = await waitFor(async () => (await info()).pendingSignIn, { timeout: 10000, msg: "the sign-in Flo started" });
    ctx().mock.noteConnect(pending[0], pending[1]);
    const code = ctx().mock.issueCode(null);
    const input = await $("input[aria-label='Paste code']");
    await input.setValue(code);
    await shot("paste-code");
    await clickButton("Continue");
    // the "You're in" beat, then the app (the beat can be shorter than a poll)
    await waitFor(async () => (await $("[data-testid=signin-success]").isExisting()) || !(await $("[data-testid=signin]").isExisting()), { msg: "sign-in to complete" });
    await shot("signin-success");
    await $("[data-testid=signin]").waitForDisplayed({ reverse: true, timeout: 15000 });
    const i = await info();
    assert.equal(i.signedIn, true);
    assert.ok(i.windows.find((w) => w.label === "island")?.visible, "pill visible after sign-in");
  });

  it("an expired code shows an error and stays on the sign-in screen", async () => {
    await invoke("account_logout");
    await browser.execute(() => location.reload());
    await ready();
    await $("[data-testid=signin]").waitForDisplayed({ timeout: 20000 });
    assert.equal((await info()).windows.find((w) => w.label === "island")?.visible, false, "pill hidden after sign-out");
    await clickButton("Continue with Google");
    await $("input[aria-label='Paste code']").setValue("NOPE-000");
    await clickButton("Continue");
    await waitFor(async () => /didn't work|expire|try again/i.test(await $("[data-testid=signin]").getText()), { msg: "an error message" });
    await shot("bad-code");
    assert.equal((await invoke("account_status")).signedIn, false);
  });

  it("email + password: wrong password is refused, the right one signs in", async () => {
    await clickButton("Back");
    const email = await $("input[type=email]");
    await email.setValue(USER.email);
    const pw = await $("input[type=password]");
    await pw.setValue("wrong-password");
    await browser.keys("Enter");
    await waitFor(async () => /wrong|incorrect|don.t match/i.test(await $("[data-testid=signin]").getText()), { msg: "wrong password message" });
    await shot("wrong-password");
    await pw.setValue(PASSWORD);
    await browser.keys("Enter");
    await $("[data-testid=signin]").waitForDisplayed({ reverse: true, timeout: 20000 });
    await toMain();
    assert.equal((await invoke("account_status")).user.email, USER.email);
  });

  it("a sign-in link this Flo didn't start is refused (someone else's flo://auth link)", async () => {
    await invoke("account_logout");
    await waitFor(async () => !(await invoke("account_status")).signedIn, { msg: "signed out" });
    const before = { exchanges: ctx().mock.state.exchanges.length, tokens: ctx().mock.state.tokens.size };
    // 1. nothing started here: a perfectly valid code (issued the old way, so the server alone
    //    would accept it) arrives in a link. Flo must not even ask the server.
    const foreign = ctx().mock.issueCode(null, { legacy: true });
    openUrlViaOs(`flo://auth?code=${foreign}&state=attacker-state`);
    openUrlViaOs(`flo://auth?code=${foreign}`);
    await sleep(5000);
    assert.equal(ctx().mock.state.exchanges.length, before.exchanges, "no exchange was attempted");
    assert.equal((await invoke("account_status")).signedIn, false, "still signed out");
    // 2. a sign-in IS in progress here, and a link from another sign-in (another state, a code
    //    bound to another verifier) arrives: refused, and this install's own sign-in still works
    const started = await invoke("account_google_start");
    ctx().mock.noteConnect(started.state, started.challenge);
    const theirs = ctx().mock.issueCode("their-state", { challenge: ctx().mock.challengeOf("their-verifier-their-verifier-their-verifier-x") });
    openUrlViaOs(`flo://auth?code=${theirs}&state=their-state`);
    await sleep(4000);
    assert.equal(ctx().mock.state.exchanges.length, before.exchanges, "the other attempt's link wasn't exchanged");
    //    … not even when it is dressed up with OUR state: the server refuses the code (wrong verifier)
    openUrlViaOs(`flo://auth?code=${theirs}&state=${started.state}`);
    await waitFor(() => ctx().mock.state.exchanges.length > before.exchanges, { timeout: 15000, msg: "the exchange attempt" });
    await sleep(1500);
    assert.equal(ctx().mock.state.exchanges.at(-1).ok, false, "the server refused it");
    assert.equal(ctx().mock.state.tokens.size, before.tokens, "no session was issued");
    assert.equal((await invoke("account_status")).signedIn, false, "still signed out");
    // the sign-in started here is still good
    const ours = ctx().mock.issueCode(started.state);
    await invoke("account_exchange", { code: ours, state: started.state });
    assert.equal((await invoke("account_status")).signedIn, true);
  });

  it("cold start: a flo://auth link that STARTS Flo (it wasn't running) still signs in", async () => {
    await invoke("account_logout");
    // the sign-in is started in Flo (which keeps the verifier on disk, owner-only) …
    const started = await invoke("account_google_start");
    ctx().mock.noteConnect(started.state, started.challenge);
    // … then Flo isn't running when the browser comes back: quit it, then open the link through the
    // OS URL handler (as the browser does), which starts Flo with the link as its only argument.
    // (Not through the driver: msedgedriver doesn't hand launch arguments to a WebView2 app.)
    await browser.deleteSession();
    await waitFor(() => appPids().length === 0, { timeout: 15000, msg: "Flo to quit" });
    const tokens = ctx().mock.state.tokens.size;
    const code = ctx().mock.issueCode(started.state);
    openUrlViaOs(`flo://auth?code=${code}&state=${started.state}`);
    await waitFor(() => ctx().mock.state.tokens.size > tokens, { timeout: 30000, msg: "the started Flo to exchange the link's code" });
    assert.equal(ctx().mock.state.exchanges.at(-1).verifier, true, "with the verifier it kept from before it quit");
    await sleep(2000); // let it store the session
    killApp();
    await waitFor(() => appPids().length === 0, { timeout: 15000, msg: "the link-started Flo to quit" });
    // the next normal start is signed in
    await browser.reloadSession();
    await ready();
    await waitFor(async () => (await invoke("account_status")).signedIn, { timeout: 20000, msg: "signed in after the link-started run" });
    await $("[data-testid=signin]").waitForDisplayed({ reverse: true, timeout: 20000 });
    await shot("cold-start-signed-in");
  });
});
