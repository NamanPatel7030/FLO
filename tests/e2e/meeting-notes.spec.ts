import { expect, test, type Page } from "@playwright/test";

// The finished meeting note: what Flo is doing after Stop, searching the transcript, asking the
// meeting a question, and copying the whole note as Markdown.
const mock = (page: Page) => page.waitForFunction(() => !!(window as any).__floMock);
const invoke = (page: Page, cmd: string, args: Record<string, unknown> = {}) =>
  page.evaluate(([c, a]) => (window as any).__floMock.invoke(c, a), [cmd, args] as const);
const emit = (page: Page, event: string, payload: unknown) =>
  page.evaluate(([e, p]) => (window as any).__floMock.emit(e, p), [event, payload] as const);
const freeze = async (page: Page) => {
  await expect(page.getByTestId("account-pending")).toHaveCount(0, { timeout: 15_000 });
  await page.clock.pauseAt(new Date(Date.now() + 2000));
};

test("after Stop the note says what Flo is doing, step by step, then shows the notes", async ({ page }) => {
  await page.clock.install();
  await page.goto("/#/notes");
  await mock(page);
  await freeze(page);
  const note = await invoke(page, "start_meeting", { title: "Launch review" });
  await page.goto(`/#/notes/${note.id}`);
  await emit(page, "flo://meeting", { noteId: note.id, segment: { t: 1, text: "I'll write the release notes.", speaker: "You" }, partial: "", elapsedSec: 3, live: true });
  // a few seconds of talk: the note has a line or two (and no running summary yet)
  await page.clock.runFor(6000);
  await page.getByRole("button", { name: /stop & summarize/i }).click();
  const progress = page.getByTestId("meeting-progress");
  await expect(progress).toHaveText("Transcribing the last 2 clips…");
  await expect(progress).toHaveAttribute("data-stage", "transcribing");
  await page.clock.runFor(300);
  await expect(progress).toHaveText("Working out who said what…");
  await page.clock.runFor(250);
  await expect(progress).toHaveText("Writing the notes and action items…");
  // the notes show as they are written, under the step
  await page.clock.runFor(200);
  await expect(page.getByTestId("notes-draft")).toContainText("Short meeting, no major");
  await expect(page.getByTestId("notes-section")).toHaveText(["TL;DR"]);
  await expect(progress).toHaveText("Writing the notes and action items…");
  await page.clock.runFor(300);
  await expect(page.getByTestId("notes-draft")).toHaveCount(0);
  await expect(progress).toHaveCount(0);
  await expect(page.getByTestId("summary-writing")).toHaveCount(0);
  await expect(page.getByText("Short meeting, no major decisions captured.")).toBeVisible();
  // the notes are out; the transcript is still being improved, and says so next to the transcript
  const improving = page.getByTestId("transcript-improving");
  await expect(improving).toHaveText("Improving the transcript… 3 turns left");
  expect((await invoke(page, "meeting_progress", { noteId: note.id }))?.stage).toBe("refining");
  await page.clock.runFor(350);
  await expect(improving).toHaveText("Improving the transcript…");
  await expect(page.getByText("Short meeting, no major decisions captured.")).toBeVisible();
  await page.clock.runFor(350);
  await expect(improving).toHaveCount(0);
  await expect(page.getByTestId("transcript-row").first()).toBeVisible();
  expect(await invoke(page, "meeting_progress", { noteId: note.id })).toBeNull();
});

test("improving the transcript never hides the notes or shows a writing placeholder", async ({ page }) => {
  await page.goto("/#/notes/n1");
  await mock(page);
  await expect(async () => {
    await emit(page, "flo://meeting-progress", { noteId: "n1", stage: "refining", left: 5 });
    await expect(page.getByTestId("transcript-improving")).toHaveText("Improving the transcript… 5 turns left", { timeout: 1000 });
  }).toPass();
  // not a step of the write-up: no progress dots over the notes, no skeleton, the notes readable
  await expect(page.getByTestId("meeting-progress")).toHaveCount(0);
  await expect(page.getByTestId("summary-writing")).toHaveCount(0);
  await expect(page.getByText(/Team agreed to move the Apollo dashboard/)).toBeVisible();
  // the transcript stays usable meanwhile (search, rows)
  await page.getByTestId("transcript-search").fill("contrast");
  await expect(page.getByTestId("transcript-row")).toHaveCount(1);
  await page.getByTestId("transcript-search").press("Escape");
  await emit(page, "flo://meeting-progress", { noteId: "n1", stage: "done", left: 0 });
  await expect(page.getByTestId("transcript-improving")).toHaveCount(0);
  await expect(page.getByTestId("transcript-row")).toHaveCount(7);
});

test("a note with a rolling summary keeps it on screen while the detailed notes are written", async ({ page }) => {
  await page.goto("/#/notes/n1");
  await mock(page);
  await expect(page.getByTestId("meeting-progress")).toHaveCount(0);
  // (the page subscribes a moment after it renders: send the step until it is shown)
  await expect(async () => {
    await emit(page, "flo://meeting-progress", { noteId: "n1", stage: "polishing", left: 0 });
    await expect(page.getByTestId("meeting-progress")).toHaveText("Tidying the transcript…", { timeout: 1000 });
  }).toPass();
  // the summary written so far stays readable
  await expect(page.getByText(/Team agreed to move the Apollo dashboard/)).toBeVisible();
  // another note's progress is not this note's
  await emit(page, "flo://meeting-progress", { noteId: "other", stage: "notes", left: 0 });
  await expect(page.getByTestId("meeting-progress")).toHaveText("Tidying the transcript…");
  await emit(page, "flo://meeting-progress", { noteId: "n1", stage: "done", left: 0 });
  await expect(page.getByTestId("meeting-progress")).toHaveCount(0);
});

test("searching the transcript shows the matching lines with who said them, highlighted", async ({ page }) => {
  await page.goto("/#/notes/n1");
  await mock(page);
  const rows = page.getByTestId("transcript-row");
  await expect(rows).toHaveCount(7, { timeout: 20_000 }); // a cold route compile on a busy machine
  const search = page.getByTestId("transcript-search");
  await search.fill("contrast");
  await expect(rows).toHaveCount(1);
  await expect(page.getByTestId("transcript-search-count")).toHaveText("1 line");
  await expect(page.getByTestId("transcript-hit")).toHaveText("contrast");
  await expect(rows.first().getByTestId("speaker-tag")).toHaveText("Speaker 1");
  // a speaker's name finds their lines; Hindi text is searchable too
  await search.fill("speaker 2");
  await expect(rows).toHaveCount(2);
  await search.fill("कार्ड्स");
  await expect(rows).toHaveCount(1);
  await search.fill("zebra");
  await expect(rows).toHaveCount(0);
  await expect(page.getByTestId("transcript-search-empty")).toContainText("zebra");
  // Escape clears the search and the whole transcript is back
  await search.press("Escape");
  await expect(search).toHaveValue("");
  await expect(rows).toHaveCount(7);
});

test("ask this meeting: the answer cites transcript lines and a click shows the line", async ({ page }) => {
  await page.goto("/#/notes/n1");
  await mock(page);
  const ask = page.getByTestId("meeting-ask-input");
  await ask.fill("Who owns the component library?");
  await ask.press("Enter");
  const answer = page.getByTestId("meeting-ask-answer");
  await expect(answer).toContainText("Ana, can you own the component library?");
  await expect(answer).toContainText("From this meeting's transcript only.");
  // the [mm:ss] in the answer jumps to that line, even with a search hiding it
  await page.getByTestId("transcript-search").fill("contrast");
  await expect(page.getByTestId("transcript-row")).toHaveCount(1);
  await answer.getByTestId("summary-ts").first().click();
  await expect(page.getByTestId("transcript-row")).toHaveCount(7);
  await expect(page.locator('[data-testid="transcript-row"][data-t="88"]')).toBeVisible();
  // a question the transcript can't answer says so instead of making something up
  await ask.fill("What is the weather in Zanzibar tomorrow?");
  await ask.press("Enter");
  await expect(answer).toContainText("The transcript doesn't say.");
});

test("copy as Markdown puts the notes, a checklist and the transcript on the clipboard", async ({ page, browserName }) => {
  test.skip(browserName !== "chromium", "clipboard read permission is a Chromium feature");
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.goto("/#/notes/n1");
  await mock(page);
  await page.getByTestId("copy-markdown").getByRole("button").click();
  await expect(page.getByText("Copied the whole note as Markdown")).toBeVisible();
  const md = await page.evaluate(() => navigator.clipboard.readText());
  expect(md).toContain("# Design sync · Apollo");
  expect(md).toContain("## Action items");
  expect(md).toContain("- [ ] Speaker 2: finalize the component library by Monday");
  expect(md).toContain("## Transcript");
  expect(md).toContain("**Parth** [0:04]");
  expect(md).toContain("Launch target is still the twentieth.");
});
