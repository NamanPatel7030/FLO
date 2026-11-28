//! Live meeting transcription: decide when to show a live partial line and when to lock a
//! sentence in, from short audio slices. Pure logic (unit tested); meeting.rs does the I/O.
//!
//! - speech ends with a natural pause (≥ PAUSE_MS of quiet) → Final (commit the sentence)
//! - speech runs on without a pause for MAX_SEGMENT_MS → Final (keep latency bounded)
//! - while someone is mid-sentence, every PARTIAL_EVERY_MS → Partial (update the live line)

pub const SLICE_MS: u64 = 300;
pub const PAUSE_MS: u64 = 700;
pub const MAX_SEGMENT_MS: u64 = 8_000;
pub const PARTIAL_EVERY_MS: u64 = 1_500;
pub const MIN_SPEECH_MS: u64 = 600;
/// RMS above this counts as speech (16 kHz float audio)
pub const SPEECH_RMS: f32 = 0.012;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    /// transcribe the pending audio and show it as the live (unfinished) line
    Partial,
    /// transcribe the pending audio, commit it as a segment, clear the buffer
    Final,
    /// pending audio was only silence — drop it
    Discard,
}

/// When a sentence ends. `Default` is the dictation policy (a 0.7 s pause, 8 s at most);
/// `SegCfg::meeting_*` are the meeting policies, which make longer turns: Whisper hears a 2 s
/// fragment much worse than a 10 s sentence, and each clip costs about the same to decode
/// whatever its length (real meetings: half the clips were under 3 s, at ~2 s of decoding each).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegCfg {
    /// a pause this long ends the sentence
    pub pause_ms: u64,
    /// while less than `short_speech_ms` was said, the pause must be this long ("Okay, so…" and
    /// the sentence it starts stay one clip)
    pub short_pause_ms: u64,
    pub short_speech_ms: u64,
    /// past this length the next short breath (`soft_pause_ms`) ends the clip
    pub soft_max_ms: u64,
    pub soft_pause_ms: u64,
    /// never longer than this (the caller cuts at the quietest point, see `Segmenter::forced`)
    pub hard_max_ms: u64,
}

impl Default for SegCfg {
    fn default() -> Self {
        Self { pause_ms: PAUSE_MS, short_pause_ms: PAUSE_MS, short_speech_ms: 0, soft_max_ms: MAX_SEGMENT_MS, soft_pause_ms: PAUSE_MS, hard_max_ms: MAX_SEGMENT_MS }
    }
}

impl SegCfg {
    /// Your microphone in a meeting: one speaker, so pauses inside a thought are bridged freely.
    pub const fn meeting_mic() -> Self {
        Self { pause_ms: 1_000, short_pause_ms: 1_400, short_speech_ms: 3_000, soft_max_ms: 12_000, soft_pause_ms: 300, hard_max_ms: 24_000 }
    }

    /// The call track: several people, so a turn still ends at a clear pause (the next voice
    /// usually starts within a second), but a two-word fragment waits a little for its sentence.
    pub const fn meeting_call() -> Self {
        Self { pause_ms: 800, short_pause_ms: 1_200, short_speech_ms: 2_500, soft_max_ms: 12_000, soft_pause_ms: 300, hard_max_ms: 24_000 }
    }
}

#[derive(Debug, Default)]
pub struct Segmenter {
    cfg: SegCfg,
    /// ms of audio in the current (uncommitted) segment
    pending_ms: u64,
    /// ms of speech in the current segment
    speech_ms: u64,
    /// ms of trailing quiet
    quiet_ms: u64,
    /// ms since the last partial
    since_partial_ms: u64,
    /// the last `Final` came from the length limit while someone was still talking
    forced: bool,
}

impl Segmenter {
    pub fn with(cfg: SegCfg) -> Self {
        Self { cfg, ..Default::default() }
    }

    /// Feed one slice (its duration and RMS); returns what to do now.
    pub fn push(&mut self, slice_ms: u64, rms: f32) -> Action {
        self.push_voiced(slice_ms, rms >= SPEECH_RMS)
    }

    /// Same as `push`, with the speech decision made by the caller (meetpipe adapts it to the
    /// track's noise floor, so a quiet mic still counts as speech).
    pub fn push_voiced(&mut self, slice_ms: u64, voiced: bool) -> Action {
        let c = self.cfg;
        self.pending_ms += slice_ms;
        self.since_partial_ms += slice_ms;
        if voiced {
            self.speech_ms += slice_ms;
            self.quiet_ms = 0;
        } else {
            self.quiet_ms += slice_ms;
        }
        if self.speech_ms == 0 {
            // nothing said yet: don't let silence pile up
            if self.pending_ms >= 2_000 {
                self.reset();
                return Action::Discard;
            }
            return Action::None;
        }
        let enough = self.speech_ms >= MIN_SPEECH_MS;
        let pause = if self.pending_ms >= c.soft_max_ms {
            c.soft_pause_ms
        } else if self.speech_ms < c.short_speech_ms {
            c.short_pause_ms
        } else {
            c.pause_ms
        };
        if !enough && self.quiet_ms >= pause.max(c.pause_ms) {
            // a blip (cough, click) and then a pause: drop it now. Waiting for the length limit
            // glued it to the next sentence and cut that sentence in half. In a meeting the wait
            // is the short-fragment pause: "Right." and the sentence that follows 0.9 s later are
            // one clip, not a dropped word and a sentence.
            self.reset();
            return Action::Discard;
        }
        let over = self.pending_ms >= c.hard_max_ms;
        if (enough && self.quiet_ms >= pause) || over {
            let a = if enough { Action::Final } else { Action::Discard };
            let forced = over && self.quiet_ms < pause;
            self.reset();
            self.forced = forced && a == Action::Final;
            return a;
        }
        if enough && self.quiet_ms == 0 && self.since_partial_ms >= PARTIAL_EVERY_MS {
            self.since_partial_ms = 0;
            return Action::Partial;
        }
        Action::None
    }

    /// Did the last `Final` cut a sentence at the length limit (no pause)? The caller may then
    /// cut a little earlier, between words, and hand the rest back with `carry`.
    pub fn forced(&self) -> bool {
        self.forced
    }

    /// Audio (all of it speech) cut off the end of the last forced `Final`: it starts the next
    /// segment.
    pub fn carry(&mut self, ms: u64) {
        self.pending_ms += ms;
        self.speech_ms += ms;
        self.since_partial_ms += ms;
    }

    /// Force-commit at the end of the meeting.
    pub fn flush(&mut self) -> Action {
        let a = if self.speech_ms >= MIN_SPEECH_MS { Action::Final } else { Action::Discard };
        self.reset();
        a
    }

    fn reset(&mut self) {
        *self = Segmenter { cfg: self.cfg, ..Default::default() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(s: &mut Segmenter, slices: &[(u64, f32)]) -> Vec<Action> {
        slices.iter().map(|(ms, r)| s.push(*ms, *r)).filter(|a| *a != Action::None).collect()
    }

    fn feed(s: &mut Segmenter, speech_ms: u64, quiet_ms: u64) -> Vec<Action> {
        let mut v = vec![(100, 0.05); (speech_ms / 100) as usize];
        v.extend(vec![(100, 0.0); (quiet_ms / 100) as usize]);
        run(s, &v)
    }

    /// Real meetings: half the clips were under 3 s ("Okay, so" … "let's start"), which Whisper
    /// hears badly and which cost a full decode each. A short fragment now waits for its sentence.
    #[test]
    fn meeting_fragment_waits_for_the_rest_of_the_sentence() {
        let mut s = Segmenter::with(SegCfg::meeting_call());
        // 1.2 s said, a 0.9 s breath (ended the clip before), then 4 s more and a real pause
        let mut acts = feed(&mut s, 1_200, 900);
        assert!(!acts.contains(&Action::Final), "{acts:?}");
        acts.extend(feed(&mut s, 4_000, 900));
        assert_eq!(acts.iter().filter(|a| **a == Action::Final).count(), 1, "{acts:?}");
        // a short answer followed by silence still commits, just a little later
        let acts = feed(&mut s, 900, 1_300);
        assert_eq!(acts.last(), Some(&Action::Final));
    }

    /// "Right." (0.4 s) … 0.9 s … the sentence. The word was dropped as a blip (under 0.6 s of
    /// speech, then a pause); in a meeting it now waits for the sentence and is heard with it.
    #[test]
    fn meeting_one_word_opener_is_kept_with_the_sentence_after_it() {
        let mut s = Segmenter::with(SegCfg::meeting_call());
        let mut acts = feed(&mut s, 400, 900);
        assert!(acts.is_empty(), "{acts:?}");
        acts.extend(feed(&mut s, 3_500, 900));
        assert_eq!(acts.iter().filter(|a| **a == Action::Final).count(), 1, "{acts:?}");
        assert!(!acts.contains(&Action::Discard));
        // a click followed by real silence is still dropped
        assert_eq!(feed(&mut s, 200, 1_300), vec![Action::Discard]);
        // dictation: unchanged (0.7 s)
        let mut d = Segmenter::default();
        assert_eq!(feed(&mut d, 400, 800), vec![Action::Discard]);
    }

    #[test]
    fn meeting_turn_runs_past_eight_seconds_and_ends_at_the_next_breath() {
        let mut s = Segmenter::with(SegCfg::meeting_mic());
        // 13 s of talking with 0.4 s breaths every 4 s: one clip, cut at the first breath past 12 s
        let mut acts = vec![];
        for _ in 0..3 {
            acts.extend(feed(&mut s, 4_000, 400));
        }
        assert_eq!(acts.iter().filter(|a| **a == Action::Final).count(), 1, "{acts:?}");
        assert!(!s.forced());
        // dictation keeps its 8 s limit
        let mut d = Segmenter::default();
        let acts = feed(&mut d, 9_000, 0);
        assert!(acts.contains(&Action::Final));
        assert!(d.forced());
    }

    #[test]
    fn meeting_monologue_without_a_breath_is_cut_at_the_hard_limit_and_says_so() {
        let mut s = Segmenter::with(SegCfg::meeting_call());
        let acts = feed(&mut s, 23_900, 0);
        assert!(!acts.contains(&Action::Final));
        assert_eq!(feed(&mut s, 100, 0), vec![Action::Final]);
        assert!(s.forced());
        // the caller cut 1.5 s earlier (between words): that audio opens the next clip
        s.carry(1_500);
        let acts = feed(&mut s, 1_000, 1_000);
        assert_eq!(acts.last(), Some(&Action::Final));
        assert!(!s.forced());
    }

    #[test]
    fn sentence_then_pause_commits() {
        let mut s = Segmenter::default();
        let mut v = vec![(300, 0.05); 7]; // 2.1 s speech
        v.extend(vec![(300, 0.0); 3]); // 0.9 s pause
        assert_eq!(run(&mut s, &v), vec![Action::Partial, Action::Final]);
    }

    #[test]
    fn long_monologue_is_cut_at_max_segment() {
        let mut s = Segmenter::default();
        let acts = run(&mut s, &vec![(300, 0.05); 30]); // 9 s, no pause
        assert!(acts.contains(&Action::Final));
        assert!(acts.iter().filter(|a| **a == Action::Partial).count() >= 4);
    }

    #[test]
    fn silence_is_discarded_not_transcribed() {
        let mut s = Segmenter::default();
        assert_eq!(run(&mut s, &vec![(300, 0.0); 7]), vec![Action::Discard]);
    }

    #[test]
    fn cough_is_ignored() {
        let mut s = Segmenter::default();
        let mut v = vec![(300, 0.05); 1]; // 0.3 s blip
        v.extend(vec![(300, 0.0); 30]);
        assert!(!run(&mut s, &v).contains(&Action::Final));
    }

    #[test]
    fn blip_then_pause_is_dropped_before_the_next_sentence() {
        let mut s = Segmenter::default();
        let mut v = vec![(100, 0.05); 2]; // 0.2 s click
        v.extend(vec![(100, 0.0); 8]); // pause
        assert_eq!(run(&mut s, &v), vec![Action::Discard]);
        // the next sentence starts fresh (not glued to the blip, not cut at 8 s)
        let mut v = vec![(100, 0.05); 30];
        v.extend(vec![(100, 0.0); 8]);
        assert_eq!(run(&mut s, &v).last(), Some(&Action::Final));
    }

    #[test]
    fn flush_commits_trailing_speech() {
        let mut s = Segmenter::default();
        run(&mut s, &vec![(300, 0.05); 3]);
        assert_eq!(s.flush(), Action::Final);
        assert_eq!(s.flush(), Action::Discard);
    }
}
