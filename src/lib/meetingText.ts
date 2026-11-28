// Meeting-note text helpers: searching the transcript, the Markdown export, and what Flo is doing
// with a stopped meeting (pure, unit tested).
import type { MeetingProgress, MeetingSegment, Note } from "./types";
import { formatClock } from "./format";

const fold = (s: string) => s.toLocaleLowerCase().normalize("NFKD").replace(/[̀-ͯ]/g, "");

/** Rows that contain every word of the query (in the text or the speaker's name), any case. */
export function searchTranscript(segs: MeetingSegment[], query: string): number[] {
  const words = fold(query).split(/\s+/).filter(Boolean);
  if (!words.length) return [];
  const out: number[] = [];
  segs.forEach((s, i) => {
    const hay = fold(`${s.speaker ?? ""} ${s.text}`);
    if (words.every((w) => hay.includes(w))) out.push(i);
  });
  return out;
}

export type Marked = { v: string; hit: boolean };

/** A line split where the query's words occur, for highlighting. */
export function markMatches(text: string, query: string): Marked[] {
  const words = fold(query).split(/\s+/).filter((w) => w.length > 0);
  if (!words.length) return [{ v: text, hit: false }];
  // folding keeps the length for the scripts Flo transcribes (Latin, Devanagari); when it
  // doesn't (rare ligatures), fall back to no highlight rather than a wrong one
  const hay = fold(text);
  if (hay.length !== text.length) return [{ v: text, hit: false }];
  const hit = new Array<boolean>(text.length).fill(false);
  for (const w of words) {
    for (let i = hay.indexOf(w); i !== -1; i = hay.indexOf(w, i + w.length)) hit.fill(true, i, i + w.length);
  }
  const out: Marked[] = [];
  for (let i = 0; i < text.length; ) {
    let j = i;
    while (j < text.length && hit[j] === hit[i]) j++;
    out.push({ v: text.slice(i, j), hit: hit[i] });
    i = j;
  }
  return out;
}

/** The whole note as Markdown: notes, action items as a checklist, then the transcript by speaker turn. */
export function noteMarkdown(note: Note, displayName: (who?: string) => string = (w) => w ?? ""): string {
  const when = new Date(note.createdAt);
  const date = Number.isNaN(when.getTime()) ? "" : when.toLocaleString([], { year: "numeric", month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
  const mins = Math.max(1, Math.round(note.durationSec / 60));
  const out: string[] = [`# ${note.title}`, "", [date, `${mins} min`].filter(Boolean).join(" · ")];
  if (note.summary.trim()) {
    // structured notes already carry their own "## " sections
    out.push("", /^##\s+\S/m.test(note.summary) ? note.summary.trim() : `## Summary\n\n${note.summary.trim()}`);
  }
  if (note.actionItems.length) {
    out.push("", "## Action items", "", ...note.actionItems.map((a) => `- [ ] ${a}`));
  }
  if (note.transcript.length) {
    out.push("", "## Transcript", "");
    let prev: string | undefined;
    for (const s of note.transcript) {
      const who = displayName(s.speaker);
      if (who && who !== prev) out.push(`**${who}** [${formatClock(s.t)}]  `, s.text, "");
      else if (who) out.push(s.text, "");
      else out.push(`[${formatClock(s.t)}] ${s.text}`, "");
      prev = who || undefined;
    }
  }
  return out.join("\n").replace(/\n{3,}/g, "\n\n").trimEnd() + "\n";
}

/** What Flo is doing with a meeting after Stop, in words. */
export function progressLabel(p: Pick<MeetingProgress, "stage" | "left"> | null | undefined): string {
  switch (p?.stage) {
    case "transcribing":
      return p.left > 1 ? `Transcribing the last ${p.left} clips…` : "Transcribing the last words…";
    case "speakers":
      return "Working out who said what…";
    case "polishing":
      return "Tidying the transcript…";
    case "notes":
      return "Writing the notes and action items…";
    // the notes are out; every turn is heard once more, whole, and its lines replaced
    case "refining":
      return p.left > 1 ? `Improving the transcript… ${p.left} turns left` : "Improving the transcript…";
    default:
      return "";
  }
}

/** Steps of writing a meeting up, in order (the progress dots). "refining" comes after the
 *  notes and is shown with the transcript, not as a step of the write-up. */
export const PROGRESS_STAGES = ["transcribing", "speakers", "polishing", "notes"] as const;
