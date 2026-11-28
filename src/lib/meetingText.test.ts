import { describe, expect, it } from "vitest";
import { markMatches, noteMarkdown, progressLabel, searchTranscript } from "./meetingText";
import type { Note } from "./types";

const segs = [
  { t: 2, text: "Let's start with the pricing review.", speaker: "You" },
  { t: 9, text: "Haan, client ka feedback abhi tak nahi aaya.", speaker: "Rahul" },
  { t: 15, text: "I can send the deck by Friday.", speaker: "Speaker 2" },
  { t: 21, text: "कल सुबह दस बजे मीटिंग है", speaker: "Rahul" },
];

describe("searchTranscript", () => {
  it("finds rows by every word, any case, in text or speaker", () => {
    expect(searchTranscript(segs, "pricing")).toEqual([0]);
    expect(searchTranscript(segs, "FEEDBACK client")).toEqual([1]);
    expect(searchTranscript(segs, "rahul")).toEqual([1, 3]);
    expect(searchTranscript(segs, "rahul मीटिंग")).toEqual([3]);
    expect(searchTranscript(segs, "deck monday")).toEqual([]);
  });
  it("an empty query matches nothing", () => {
    expect(searchTranscript(segs, "  ")).toEqual([]);
  });
});

describe("markMatches", () => {
  it("splits a line at the query's words", () => {
    expect(markMatches("Send the Deck by Friday", "deck fri")).toEqual([
      { v: "Send the ", hit: false },
      { v: "Deck", hit: true },
      { v: " by ", hit: false },
      { v: "Fri", hit: true },
      { v: "day", hit: false },
    ]);
    expect(markMatches("nothing here", "")).toEqual([{ v: "nothing here", hit: false }]);
  });
  it("keeps every character of the line", () => {
    const line = "कल सुबह दस बजे मीटिंग है, deck ready";
    expect(markMatches(line, "deck मीटिंग").map((p) => p.v).join("")).toBe(line);
  });
});

describe("noteMarkdown", () => {
  const note: Note = {
    id: "n",
    title: "Pricing sync",
    kind: "meeting",
    transcript: [segs[0], { t: 5, text: "And the launch date.", speaker: "You" }, segs[1], segs[2]],
    summary: "## TL;DR\nPricing stays; deck goes out Friday.\n## Decisions\n- Keep the price (You) [00:02]",
    actionItems: ["Speaker 2: send the deck (due Friday)", "You: book the room"],
    durationSec: 1480,
    createdAt: "2026-11-27T06:59:37Z",
    live: false,
  } as Note;

  it("exports notes, a checklist and the transcript by speaker turn", () => {
    const md = noteMarkdown(note, (w) => (w === "You" ? "Parth" : (w ?? "")));
    expect(md.startsWith("# Pricing sync\n")).toBe(true);
    expect(md).toContain("25 min");
    expect(md).toContain("## TL;DR\nPricing stays; deck goes out Friday.");
    expect(md).not.toContain("## Summary");
    expect(md).toContain("## Action items\n\n- [ ] Speaker 2: send the deck (due Friday)\n- [ ] You: book the room");
    // one heading per turn: the second "You" line follows without repeating the name
    expect(md).toContain("**Parth** [0:02]  \nLet's start with the pricing review.\n\nAnd the launch date.\n\n**Rahul** [0:09]  \n");
    expect(md.match(/\*\*Parth\*\*/g)?.length).toBe(1);
    expect(md.endsWith("\n")).toBe(true);
    expect(md).not.toMatch(/\n{3,}/);
  });

  it("wraps a plain summary in a section and skips empty parts", () => {
    const md = noteMarkdown({ ...note, summary: "- one\n- two", actionItems: [], transcript: [] });
    expect(md).toContain("## Summary\n\n- one\n- two");
    expect(md).not.toContain("## Action items");
    expect(md).not.toContain("## Transcript");
  });
});

describe("progressLabel", () => {
  it("says what Flo is doing after Stop", () => {
    expect(progressLabel({ stage: "transcribing", left: 7 })).toBe("Transcribing the last 7 clips…");
    expect(progressLabel({ stage: "transcribing", left: 1 })).toBe("Transcribing the last words…");
    expect(progressLabel({ stage: "speakers", left: 0 })).toMatch(/who said what/);
    expect(progressLabel({ stage: "polishing", left: 0 })).toMatch(/transcript/);
    expect(progressLabel({ stage: "notes", left: 0 })).toMatch(/notes/);
    // after the notes: the transcript is heard again, turn by turn
    expect(progressLabel({ stage: "refining", left: 12 })).toBe("Improving the transcript… 12 turns left");
    expect(progressLabel({ stage: "refining", left: 1 })).toBe("Improving the transcript…");
    expect(progressLabel({ stage: "done", left: 0 })).toBe("");
    expect(progressLabel(null)).toBe("");
  });
});
