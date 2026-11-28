//! After the meeting: make the live transcript read like a transcript, not like a list of clips.
//! Text only, on this Mac, no model call (so it takes milliseconds and can never invent words):
//!
//! - `apply_terms`: names from the invite / the meeting window / the speakers, and the user's
//!   dictionary, written the way they are spelled ("Rahool" → "Rahul"), with the same cautious
//!   matcher dictation uses (`learning::correct`: everyday words and numbers are never touched).
//! - `harmonize_hinglish`: one spelling per Hinglish word across the meeting ("nahin" / "nhi" /
//!   "nahi" → whichever this meeting uses most). Whisper respells the same word clip by clip.
//! - `paragraphs`: a speaker's consecutive clips become one paragraph (a pause shorter than
//!   `MAX_GAP_SECS`, nobody else in between), so the note reads as turns.
//!
//! The live transcript stays untouched while recording ("live fast"); this runs once, after the
//! speaker pass and before the notes are written ("final accurate").
use crate::learning::{self, Fix, TermSet, Trust};
use crate::model::MeetingSegment;
use crate::{hinglish, meeting};
use std::collections::{BTreeMap, HashMap};

/// a longer silence starts a new paragraph even for the same speaker
pub const MAX_GAP_SECS: f64 = 2.5;
/// a paragraph's lines start within this span (keeps `[mm:ss]` citations close to the words)
pub const MAX_SPAN_SECS: f64 = 40.0;
pub const MAX_WORDS: usize = 110;
/// speaking rate used when a line's end time isn't known
const WORDS_PER_SEC: f64 = 2.6;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    pub lines_before: usize,
    pub lines_after: usize,
    /// (variant, spelling used instead)
    pub spellings: Vec<(String, String)>,
    pub terms: Vec<Fix>,
}

impl Report {
    pub fn changed(&self) -> bool {
        self.lines_after != self.lines_before || !self.spellings.is_empty() || !self.terms.is_empty()
    }
}

/// Names and terms a meeting's transcript is corrected against.
#[derive(Debug, Clone, Default)]
pub struct Vocabulary {
    /// invite guests, participants seen in the meeting window, named speakers, the user
    pub names: Vec<String>,
    /// the user's dictionary
    pub dictionary: Vec<String>,
}

impl Vocabulary {
    fn term_set(&self) -> TermSet {
        let mut set = TermSet::new();
        for n in &self.names {
            let n = n.trim();
            if n.is_empty() || meeting::is_generic_label(n) || n == meeting::YOU {
                continue;
            }
            // word by word (see `apply_terms`): people are called by their first name, and a
            // surname is corrected on its own
            for part in n.split_whitespace() {
                set.add(part, true, Trust::OnScreen);
            }
        }
        for w in &self.dictionary {
            set.add(w, w.chars().next().is_some_and(char::is_uppercase), Trust::Dictionary);
        }
        set
    }
}

/// Spell names and dictionary terms the way they are written. Returns the fixes made.
///
/// One word at a time: dictation's corrector also reads two or three words as one misheard term
/// ("pre anchor" → "Priyanka"), which in Hinglish would swallow the word after a name ("Rahul ko"
/// is the name and a postposition, not a longer name). A transcript never loses a word here.
///
/// And never a Hindi word turned into a guest: everyday Hindi sits one letter from common names
/// ("mera" / Mira, "jao" / Jai, "saara" / Sara, "abhi" / Abhi), so a word becomes a name only
/// when it reads as one (`name_fix_allowed`).
pub fn apply_terms(transcript: &mut [MeetingSegment], vocab: &Vocabulary) -> Vec<Fix> {
    let set = vocab.term_set();
    if set.is_empty() {
        return vec![];
    }
    let mut all = vec![];
    for s in transcript.iter_mut() {
        if hinglish::has_devanagari(&s.text) {
            continue;
        }
        let hinglish_line = hinglish::looks_hinglish(&s.text);
        let toks: Vec<&str> = s.text.split(' ').collect();
        // the first word of a sentence carries a capital that isn't a name's
        let mut first = true;
        let firsts: Vec<bool> = toks
            .iter()
            .map(|w| {
                let f = first;
                if !w.is_empty() {
                    first = w.ends_with(['.', '?', '!', '।']);
                }
                f
            })
            .collect();
        let mut changed = false;
        let words: Vec<String> = toks
            .iter()
            .enumerate()
            .map(|(i, w)| {
                // a hyphenated or slashed token is left alone (it would be read as two words)
                if w.is_empty() || w.contains(['-', '/']) {
                    return w.to_string();
                }
                let (t, fixes) = learning::correct(w, &set);
                if fixes.is_empty() || t.split_whitespace().count() != 1 {
                    return w.to_string();
                }
                let next = toks[i + 1..].iter().find(|x| !x.is_empty()).copied();
                if !fixes.iter().all(|f| name_fix_allowed(&f.from, &f.to, firsts[i], hinglish_line, next)) {
                    return w.to_string();
                }
                changed = true;
                all.extend(fixes);
                t
            })
            .collect();
        if changed {
            s.text = words.join(" ");
        }
    }
    all
}

/// Words that follow a person in Hinglish ("Rahul ko bhej do", "Priya se pooch lo").
const AFTER_A_NAME: [&str; 10] = ["ko", "se", "ne", "ka", "ki", "ke", "ji", "bhai", "sir", "madam"];

/// May `from` be rewritten as `to`? A term written in lower case (a dictionary word like
/// "kubectl") only has to not be an everyday word. A capitalised term (a person, a product) needs
/// the word to read as a name:
/// - capitalised inside a sentence: the speech model heard a proper noun ("the Avenor deck");
/// - at the start of an English sentence: as the corrector decides ("Rahool, can you…");
/// - at the start of a Hinglish sentence: only another spelling of the name ("Rahool" / Rahul),
///   never a different word ("Mere paas…" is not Mira);
/// - lower case in English: only its capital ("karan will send it");
/// - lower case in Hinglish (that model writes names small: "raahul ko invoice bhejna hai"):
///   another spelling of the name, followed by a word that follows people ("ko", "se", "ne"…).
pub fn name_fix_allowed(from: &str, to: &str, sentence_start: bool, hinglish_line: bool, next: Option<&str>) -> bool {
    let low = letters(from);
    if low.is_empty() || hinglish::is_common_word(&low) || learning::is_common(&low) {
        return false;
    }
    if !to.chars().next().is_some_and(char::is_uppercase) {
        return true;
    }
    let exact = low == letters(to);
    let respelled = exact || hinglish::norm_word(&low) == hinglish::norm_word(&letters(to));
    let capital = from.chars().find(|c| c.is_alphabetic()).is_some_and(char::is_uppercase);
    match (capital, sentence_start, hinglish_line) {
        (true, false, _) | (true, true, false) => true,
        (true, true, true) => respelled,
        (false, _, false) => exact,
        (false, _, true) => respelled && next.is_some_and(|n| AFTER_A_NAME.contains(&letters(n).as_str())),
    }
}

fn letters(w: &str) -> String {
    w.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// An everyday English word (not also a Hindi one): its spelling is never a Hinglish variant.
fn english_word(w: &str) -> bool {
    learning::is_common(w) && !hinglish::is_common_word(w)
}

/// One spelling per Hinglish word across the meeting. Only words in lines that read as Hinglish,
/// only spellings that differ by Hinglish convention (`hinglish::norm_word`), never an English
/// word, a number, a capitalised word inside a sentence (a name) or a word under three letters.
/// The spelling used most wins; on a tie the everyday Hinglish one, then the longer one.
pub fn harmonize_hinglish(transcript: &mut [MeetingSegment]) -> Vec<(String, String)> {
    let candidate = |w: &str, first: bool| -> Option<String> {
        let l = letters(w);
        let name_like = !first && w.chars().next().is_some_and(char::is_uppercase);
        (l.chars().count() >= 3 && l.chars().all(|c| c.is_ascii_alphabetic()) && !name_like && !english_word(&l)).then_some(l)
    };
    let hinglish_line = |s: &MeetingSegment| !hinglish::has_devanagari(&s.text) && hinglish::looks_hinglish(&s.text);
    // key → spelling → count
    let mut groups: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    // the first word of a sentence carries a capital that isn't a name's
    let starts = |text: &str| -> Vec<bool> {
        let mut first = true;
        text.split_whitespace()
            .map(|w| {
                let f = first;
                first = w.ends_with(['.', '?', '!', '।']);
                f
            })
            .collect()
    };
    for s in transcript.iter().filter(|s| hinglish_line(s)) {
        let st = starts(&s.text);
        for (i, w) in s.text.split_whitespace().enumerate() {
            if let Some(l) = candidate(w, st[i]) {
                let key = hinglish::norm_word(&l);
                if key.chars().count() >= 2 {
                    *groups.entry(key).or_default().entry(l).or_default() += 1;
                }
            }
        }
    }
    let mut to: HashMap<String, String> = HashMap::new();
    for variants in groups.values().filter(|v| v.len() > 1) {
        let Some((best, _)) = variants.iter().max_by(|a, b| a.1.cmp(b.1).then(hinglish::is_common_word(a.0).cmp(&hinglish::is_common_word(b.0))).then(a.0.len().cmp(&b.0.len())).then(b.0.cmp(a.0))) else { continue };
        for v in variants.keys().filter(|v| *v != best) {
            to.insert(v.clone(), best.clone());
        }
    }
    if to.is_empty() {
        return vec![];
    }
    let mut used: BTreeMap<String, String> = BTreeMap::new();
    for s in transcript.iter_mut().filter(|s| hinglish_line(s)) {
        let mut out: Vec<String> = Vec::new();
        let mut changed = false;
        let st = starts(&s.text);
        for (i, w) in s.text.split_whitespace().enumerate() {
            let rep = candidate(w, st[i]).and_then(|l| to.get(&l).map(|r| (l, r)));
            match rep {
                Some((l, r)) => {
                    // keep the punctuation around the word and its capital
                    let start = w.find(|c: char| c.is_alphanumeric()).unwrap_or(0);
                    let end = w.rfind(|c: char| c.is_alphanumeric()).map(|e| e + w[e..].chars().next().map_or(1, char::len_utf8)).unwrap_or(w.len());
                    let core = &w[start..end];
                    let mut r2 = r.clone();
                    if core.chars().next().is_some_and(char::is_uppercase) {
                        let mut cs = r2.chars();
                        r2 = cs.next().map(|c| c.to_uppercase().collect::<String>() + cs.as_str()).unwrap_or_default();
                    }
                    out.push(format!("{}{}{}", &w[..start], r2, &w[end..]));
                    used.insert(l, r.clone());
                    changed = true;
                }
                None => out.push(w.to_string()),
            }
        }
        if changed {
            s.text = out.join(" ");
        }
    }
    used.into_iter().collect()
}

/// A speaker's consecutive clips as one paragraph. `ends` = (start, end) of the lines whose end
/// time is known (the pipeline's turns); other lines' ends are estimated from their words.
pub fn paragraphs(transcript: &[MeetingSegment], ends: &[(f64, f64)]) -> Vec<MeetingSegment> {
    let words = |t: &str| t.split_whitespace().count();
    let end_of = |s: &MeetingSegment| -> f64 {
        ends.iter().find(|(t0, _)| (*t0 - s.t).abs() < 1e-6).map(|e| e.1).unwrap_or(s.t + words(&s.text) as f64 / WORDS_PER_SEC)
    };
    let mut out: Vec<MeetingSegment> = Vec::with_capacity(transcript.len());
    let mut last_end = 0.0;
    for s in transcript {
        if s.text.trim().is_empty() {
            continue;
        }
        let join = out.last().is_some_and(|p| {
            p.speaker.is_some()
                && p.speaker == s.speaker
                && s.t - last_end <= MAX_GAP_SECS
                && s.t - p.t <= MAX_SPAN_SECS
                && words(&p.text) + words(&s.text) <= MAX_WORDS
                // scripts stay apart (a Devanagari line next to a Roman one)
                && hinglish::has_devanagari(&p.text) == hinglish::has_devanagari(&s.text)
        });
        let end = end_of(s);
        if join {
            if let Some(p) = out.last_mut() {
                p.text = format!("{} {}", p.text.trim_end(), s.text.trim());
            }
            last_end = last_end.max(end);
        } else {
            out.push(MeetingSegment { t: s.t, text: s.text.trim().to_string(), speaker: s.speaker.clone() });
            last_end = end;
        }
    }
    out
}

/// The whole pass, in order: terms, spellings, paragraphs.
pub fn polish(transcript: &[MeetingSegment], ends: &[(f64, f64)], vocab: &Vocabulary) -> (Vec<MeetingSegment>, Report) {
    let mut t = transcript.to_vec();
    let terms = apply_terms(&mut t, vocab);
    let spellings = harmonize_hinglish(&mut t);
    let merged = paragraphs(&t, ends);
    let report = Report { lines_before: transcript.len(), lines_after: merged.len(), spellings, terms };
    (merged, report)
}

// ── "live fast, final accurate": hear each turn again, whole ────────────────────────────────
//
// Live, a turn is transcribed clip by clip as the pauses fall ("Okay, so" / "let's start with
// the" / "pricing review"), each clip without the words around it. After the meeting the clips of
// one turn are put back together and heard once more as one piece of up to 28 s (Whisper's
// window), which is what the model was trained on. The audio for that is kept in one file on
// this Mac while the meeting runs and deleted as soon as the pass ends (or at the next start).

/// Speech kept for the pass: 90 minutes at most (≈ 173 MB on disk, nothing in memory).
pub const MAX_KEPT_SECS: f64 = 90.0 * 60.0;
/// no audio is kept with less free disk than this
const MIN_FREE_GB: f64 = 2.0;
/// one piece is at most this long (Whisper hears 30 s at a time)
pub const REFINE_MAX_SECS: f64 = 28.0;
/// silence written between two clips of a turn
const JOIN_SILENCE_SECS: f64 = 0.3;
const RATE: f64 = crate::audio::TARGET_RATE as f64;

/// Where one committed line's audio is in the file.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipRef {
    pub mic: bool,
    pub t0: f64,
    pub t1: f64,
    /// the language it was heard in ("en", "hi", "hi-en", …)
    pub lang: String,
    offset: u64,
    samples: usize,
}

/// The audio of a meeting's committed lines: 16-bit PCM appended to one file, an index in
/// memory. The file is removed when the store is dropped, however the meeting ends.
#[derive(Debug)]
pub struct ClipStore {
    path: std::path::PathBuf,
    file: Option<std::fs::File>,
    pub clips: Vec<ClipRef>,
    written: u64,
    max_samples: u64,
}

impl ClipStore {
    /// None when the folder can't be written or the disk is nearly full (the meeting then simply
    /// keeps its live transcript).
    pub fn create(dir: &std::path::Path, name: &str) -> Option<ClipStore> {
        std::fs::create_dir_all(dir).ok()?;
        // what was said in the meeting is for this user only: folder 0700, file 0600 (below)
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        if crate::stt::free_disk_gb(dir).is_some_and(|gb| gb < MIN_FREE_GB) {
            log::info!("meeting: not keeping audio for the after-meeting pass (disk nearly full)");
            return None;
        }
        let safe: String = name.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
        let path = dir.join(format!("{}.pcm", if safe.is_empty() { "meeting" } else { &safe }));
        let mut o = std::fs::OpenOptions::new();
        o.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let file = o.open(&path).ok()?;
        // a file of the same name left by an older build keeps its old mode: tighten it
        crate::settings::restrict(&path);
        Some(ClipStore { path, file: Some(file), clips: vec![], written: 0, max_samples: (MAX_KEPT_SECS * RATE) as u64 })
    }

    #[cfg(test)]
    pub fn with_limit(mut self, secs: f64) -> Self {
        self.max_samples = (secs * RATE) as u64;
        self
    }

    /// Keep a committed line's audio. Past the limit, or after a write error, nothing more is
    /// kept (those lines stay as they were heard live).
    pub fn push(&mut self, mic: bool, t0: f64, lang: &str, samples: &[f32]) {
        use std::io::Write;
        if samples.is_empty() || self.written + samples.len() as u64 > self.max_samples {
            return;
        }
        let Some(f) = self.file.as_mut() else { return };
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for s in samples {
            bytes.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
        }
        if let Err(e) = f.write_all(&bytes) {
            log::warn!("meeting: couldn't keep audio for the after-meeting pass: {e}");
            self.file = None;
            return;
        }
        self.clips.push(ClipRef { mic, t0, t1: t0 + samples.len() as f64 / RATE, lang: lang.to_string(), offset: self.written * 2, samples: samples.len() });
        self.written += samples.len() as u64;
    }

    /// A line was removed or cut (the copy of the other track): its audio no longer says what
    /// the line says, so it isn't heard again.
    pub fn forget(&mut self, mic: bool, t0: f64) {
        self.clips.retain(|c| !(c.mic == mic && (c.t0 - t0).abs() < 1e-6));
    }

    pub fn read(&self, c: &ClipRef) -> Option<Vec<f32>> {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = std::fs::File::open(&self.path).ok()?;
        f.seek(SeekFrom::Start(c.offset)).ok()?;
        let mut bytes = vec![0u8; c.samples * 2];
        f.read_exact(&mut bytes).ok()?;
        Some(bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).collect())
    }

    pub fn kept_secs(&self) -> f64 {
        self.written as f64 / RATE
    }

    #[cfg(test)]
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Audio left behind by a run that was killed: delete it (all of it, except a meeting that
    /// is recording right now). Returns how many files went.
    pub fn purge(dir: &std::path::Path, keep: Option<&str>) -> usize {
        let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
        let mut n = 0;
        for e in rd.flatten() {
            let p = e.path();
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
            if p.extension().is_some_and(|x| x == "pcm") && keep != Some(stem) && std::fs::remove_file(&p).is_ok() {
                n += 1;
            }
        }
        n
    }
}

impl Drop for ClipStore {
    fn drop(&mut self) {
        self.file = None;
        let _ = std::fs::remove_file(&self.path);
        // and the folder, when nothing else is in it (it is made again for the next meeting)
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

/// Clips of one turn that are heard again as one piece.
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    /// the transcript lines it replaces (next to each other, one speaker)
    pub lines: Vec<usize>,
    /// their clips (`ClipStore::clips`), in order
    pub clips: Vec<usize>,
    /// first clip's start to last clip's end
    pub secs: f64,
}

fn hindi_lang(l: &str) -> bool {
    l == "hi" || l == crate::stt::HINGLISH
}

/// Which lines are heard again together: lines next to each other in the transcript from one
/// speaker on one track, in one language (Hindi / Hinglish goes to another model than English),
/// a pause of at most `MAX_GAP_SECS` between them, `REFINE_MAX_SECS` in all, and each with its
/// audio kept. A line on its own is left alone: hearing the same clip again says the same.
pub fn refine_groups(transcript: &[MeetingSegment], clips: &[ClipRef]) -> Vec<Group> {
    let clip_of = |s: &MeetingSegment| {
        let mic = s.speaker.as_deref() == Some(meeting::YOU);
        clips.iter().position(|c| c.mic == mic && (c.t0 - s.t).abs() < 1e-6)
    };
    let mut out: Vec<Group> = vec![];
    let mut cur: Option<Group> = None;
    let close = |g: Option<Group>, out: &mut Vec<Group>| {
        if let Some(g) = g.filter(|g| g.lines.len() >= 2) {
            out.push(g);
        }
    };
    for (i, s) in transcript.iter().enumerate() {
        let Some(k) = clip_of(s).filter(|_| s.speaker.is_some()) else {
            close(cur.take(), &mut out);
            continue;
        };
        let c = &clips[k];
        let joins = cur.as_ref().is_some_and(|g| {
            let (first, last) = (&clips[g.clips[0]], &clips[g.clips[g.clips.len() - 1]]);
            let prev = &transcript[g.lines[g.lines.len() - 1]];
            g.lines[g.lines.len() - 1] + 1 == i
                && prev.speaker == s.speaker
                && hindi_lang(&first.lang) == hindi_lang(&c.lang)
                && c.t0 >= last.t1 - 0.05
                && c.t0 - last.t1 <= MAX_GAP_SECS
                && c.t1 - first.t0 <= REFINE_MAX_SECS
        });
        if joins {
            if let Some(g) = cur.as_mut() {
                g.lines.push(i);
                g.clips.push(k);
                g.secs = c.t1 - clips[g.clips[0]].t0;
            }
        } else {
            close(cur.take(), &mut out);
            cur = Some(Group { lines: vec![i], clips: vec![k], secs: c.t1 - c.t0 });
        }
    }
    close(cur.take(), &mut out);
    out
}

/// Is the second hearing believable as the same words heard better? Not noise or a loop, the
/// same script, about as many words, and mostly the words heard live (a "better" line that says
/// something else, or a translation, is not a correction). Otherwise the live lines stay.
pub fn accept_refined(live: &str, refined: &str, secs: f32) -> bool {
    let (a, b) = (hinglish::norm_words(live), hinglish::norm_words(refined));
    if b.is_empty() || crate::stt::is_hallucination(refined, secs) || crate::stt::is_degenerate(refined) {
        return false;
    }
    if hinglish::has_devanagari(live) != hinglish::has_devanagari(refined) {
        return false;
    }
    let (n, m) = (a.len() as f32, b.len() as f32);
    m >= 0.75 * n && m <= 1.35 * n + 2.0 && crate::meetpipe::lcs(&a, &b) as f32 >= 0.6 * n
}

/// What the pass did (logged, and reported by the simulator).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RefineReport {
    /// turns of two or more clips
    pub groups: usize,
    /// heard again
    pub heard: usize,
    /// second hearing used
    pub replaced: usize,
    /// second hearing not believable: the live lines stay
    pub kept_live: usize,
    pub lines_before: usize,
    pub lines_after: usize,
    /// audio heard again, and how long that took
    pub audio_secs: f64,
    pub decode_secs: f64,
    /// why it ended early ("budget", "cancelled"); None = every turn was heard
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped: Option<String>,
}

/// The time the pass may spend decoding: a quarter of the meeting, 30 s to 5 min.
pub fn refine_budget(meeting_secs: f64) -> std::time::Duration {
    std::time::Duration::from_secs_f64((20.0 + 0.25 * meeting_secs).clamp(30.0, 300.0))
}

/// The turns in the order they are heard again: the ones with the most short clips first (a 1 s
/// clip is where hearing it alone costs most), so a budget that runs out spends itself well.
fn refine_order(groups: &[Group], clips: &[ClipRef]) -> Vec<usize> {
    let short = |g: &Group| g.clips.iter().filter(|k| clips[**k].t1 - clips[**k].t0 < 3.0).count();
    let mut order: Vec<usize> = (0..groups.len()).collect();
    order.sort_by_key(|i| (std::cmp::Reverse(short(&groups[*i])), *i));
    order
}

/// Hear every turn of two or more clips again as one piece and replace its lines with the
/// result, when believable. `step(done, total)` is asked before each turn: false cancels (what
/// was done so far is kept). Returns the new transcript, the end time of every replaced line
/// (for `paragraphs`) and the report. Lines keep their start time and speaker; a line without
/// kept audio is never touched.
pub fn refine<T: crate::meetpipe::Transcriber>(
    stt: &mut T,
    store: &ClipStore,
    transcript: &[MeetingSegment],
    fixed_lang: Option<&str>,
    hindi: crate::stt::HindiScript,
    budget: std::time::Duration,
    mut step: impl FnMut(usize, usize) -> bool,
) -> (Vec<MeetingSegment>, Vec<(f64, f64)>, RefineReport) {
    let groups = refine_groups(transcript, &store.clips);
    let mut report = RefineReport { groups: groups.len(), lines_before: transcript.len(), lines_after: transcript.len(), ..Default::default() };
    // line index → (replacement, last line of its group)
    let mut replace: BTreeMap<usize, (String, usize)> = BTreeMap::new();
    let mut ends = vec![];
    let mut spent = std::time::Duration::ZERO;
    for (n, gi) in refine_order(&groups, &store.clips).into_iter().enumerate() {
        if spent >= budget {
            report.stopped = Some("budget".into());
            break;
        }
        if !step(n, groups.len()) {
            report.stopped = Some("cancelled".into());
            break;
        }
        let g = &groups[gi];
        let mut audio: Vec<f32> = Vec::with_capacity((g.secs * RATE) as usize + 16_000);
        let mut ok = true;
        for (j, k) in g.clips.iter().enumerate() {
            let c = &store.clips[*k];
            if j > 0 {
                let gap = (c.t0 - store.clips[g.clips[j - 1]].t1).clamp(0.0, JOIN_SILENCE_SECS);
                audio.extend(std::iter::repeat_n(0.0, (gap * RATE) as usize));
            }
            match store.read(c) {
                Some(a) => audio.extend(a),
                None => ok = false,
            }
        }
        if !ok {
            continue;
        }
        let lang = &store.clips[g.clips[0]].lang;
        let req = crate::meetpipe::LangReq { fixed: fixed_lang, hint: (!lang.is_empty()).then_some(lang.as_str()), hindi, preview: false };
        let secs = audio.len() as f32 / RATE as f32;
        let started = std::time::Instant::now();
        // no context: the names and the dictionary are in the engine's prompt already, and
        // Whisper repeats a previous line it is given when a clip is unclear
        let heard = stt.transcribe(&audio, "", &req);
        spent += started.elapsed();
        report.heard += 1;
        report.audio_secs += secs as f64;
        let live = g.lines.iter().map(|i| transcript[*i].text.trim()).collect::<Vec<_>>().join(" ");
        let text = heard.ok().map(|h| crate::meetpipe::render_hindi(&h, hindi).trim().to_string()).unwrap_or_default();
        if accept_refined(&live, &text, secs) {
            report.replaced += 1;
            let (first, last) = (g.lines[0], g.lines[g.lines.len() - 1]);
            replace.insert(first, (text, last));
            ends.push((transcript[first].t, store.clips[g.clips[g.clips.len() - 1]].t1));
        } else {
            report.kept_live += 1;
        }
    }
    report.decode_secs = spent.as_secs_f64();
    let mut out = Vec::with_capacity(transcript.len());
    let mut skip_to = 0;
    for (i, s) in transcript.iter().enumerate() {
        if i < skip_to {
            continue;
        }
        match replace.remove(&i) {
            Some((text, last)) => {
                out.push(MeetingSegment { t: s.t, text, speaker: s.speaker.clone() });
                skip_to = last + 1;
            }
            None => out.push(s.clone()),
        }
    }
    report.lines_after = out.len();
    (out, ends, report)
}

/// Speaker labels the user changed while the pass ran ("Speaker 2" → "Rahul"): `before` is the
/// transcript as it was written when the pass began, `now` as it is. A label that became one
/// other label everywhere it can be compared is carried over to the new transcript.
pub fn carry_renames(before: &[MeetingSegment], now: &[MeetingSegment], refined: &mut [MeetingSegment]) {
    let mut map: BTreeMap<String, Option<String>> = BTreeMap::new();
    for b in before {
        let (Some(old), Some(cur)) = (b.speaker.as_ref(), now.iter().find(|n| (n.t - b.t).abs() < 1e-6).and_then(|n| n.speaker.as_ref())) else { continue };
        match map.get(old) {
            None => {
                map.insert(old.clone(), Some(cur.clone()));
            }
            // one label that turned into two: the user relabelled single lines; leave it
            Some(Some(seen)) if seen != cur => {
                map.insert(old.clone(), None);
            }
            _ => {}
        }
    }
    for s in refined.iter_mut() {
        if let Some(Some(new)) = s.speaker.as_ref().and_then(|l| map.get(l)) {
            if s.speaker.as_ref() != Some(new) {
                s.speaker = Some(new.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(t: f64, who: &str, text: &str) -> MeetingSegment {
        MeetingSegment { t, text: text.into(), speaker: Some(who.into()) }
    }

    #[test]
    fn a_speakers_consecutive_clips_become_one_paragraph() {
        let t = vec![
            seg(10.0, "You", "Okay, so"),
            seg(11.6, "You", "let's start with the pricing review."),
            seg(15.0, "Rahul", "Sure."),
            seg(16.2, "Rahul", "I looked at the numbers."),
            seg(30.0, "Rahul", "One more thing about the launch."),
            seg(33.0, "You", "Go ahead."),
        ];
        // ends known for the first two; the rest estimated from their words
        let p = paragraphs(&t, &[(10.0, 11.0), (11.6, 14.2)]);
        let got: Vec<(f64, &str, &str)> = p.iter().map(|s| (s.t, s.speaker.as_deref().unwrap_or(""), s.text.as_str())).collect();
        assert_eq!(
            got,
            vec![
                (10.0, "You", "Okay, so let's start with the pricing review."),
                (15.0, "Rahul", "Sure. I looked at the numbers."),
                // 12 s of silence: a new paragraph for the same speaker
                (30.0, "Rahul", "One more thing about the launch."),
                (33.0, "You", "Go ahead."),
            ]
        );
    }

    #[test]
    fn paragraphs_stay_short_enough_to_cite_and_never_cross_speakers_or_scripts() {
        // a 5-minute monologue in 4 s clips: several paragraphs, none spanning more than 40 s
        let t: Vec<MeetingSegment> = (0..75).map(|i| seg(i as f64 * 4.0, "Speaker 1", "we shipped the new build and the numbers look good today")).collect();
        let p = paragraphs(&t, &[]);
        assert!(p.len() >= 7 && p.len() <= 12, "{}", p.len());
        for w in p.windows(2) {
            assert!(w[1].t - w[0].t <= MAX_SPAN_SECS + 4.0);
        }
        assert!(p.iter().all(|s| s.text.split_whitespace().count() <= MAX_WORDS));
        // every word survives
        assert_eq!(p.iter().map(|s| s.text.split_whitespace().count()).sum::<usize>(), 75 * 11);
        // unlabelled lines and different scripts are never glued
        let t = vec![MeetingSegment { t: 0.0, text: "hello there".into(), speaker: None }, MeetingSegment { t: 1.0, text: "more words".into(), speaker: None }, seg(2.0, "You", "ठीक है"), seg(3.0, "You", "theek hai")];
        assert_eq!(paragraphs(&t, &[]).len(), 4);
    }

    #[test]
    fn hinglish_words_get_one_spelling_per_meeting() {
        let mut t = vec![
            seg(0.0, "You", "Haan, main kal tak bhej dunga, tension nahi lo."),
            seg(5.0, "Speaker 1", "Theek hai, lekin client ka feedback nahin aaya."),
            seg(9.0, "You", "Nahi aaya? Thik hai, main dekh leta hoon."),
            seg(14.0, "Speaker 1", "Accha, kal subah baat karte hain. Nahi to late ho jayega."),
            seg(20.0, "You", "Acha theek hai."),
            // English lines are never touched
            seg(25.0, "Speaker 1", "We need to thank the client and take the deck to them."),
        ];
        let fixes = harmonize_hinglish(&mut t);
        assert!(fixes.contains(&("nahin".into(), "nahi".into())), "{fixes:?}");
        assert!(fixes.contains(&("thik".into(), "theek".into())), "{fixes:?}");
        assert_eq!(t[1].text, "Theek hai, lekin client ka feedback nahi aaya.");
        // capital and punctuation kept
        assert_eq!(t[2].text, "Nahi aaya? Theek hai, main dekh leta hoon.");
        // "accha" / "acha" once each: the everyday spelling wins the tie, whichever it is, and
        // both lines agree
        let a = t[3].text.split(',').next().unwrap_or("").to_lowercase();
        assert!(t[4].text.to_lowercase().starts_with(&a), "{} vs {}", t[3].text, t[4].text);
        assert_eq!(t[5].text, "We need to thank the client and take the deck to them.");
        // a word after a full stop keeps its capital ("Nahi to late…")
        assert!(t[3].text.contains(". Nahi to late"), "{}", t[3].text);
    }

    #[test]
    fn english_words_and_names_are_not_respelled_as_hinglish() {
        let mut t = vec![
            // "me" / "mein", "he" / "hai", "do" / "do", "to" / "toh" fold together in
            // `hinglish::norm_word`: they are different words and stay
            seg(0.0, "You", "Mujhe lagta hai he will send me the deck, toh main do din mein kar dunga."),
            seg(6.0, "Speaker 1", "Haan to theek hai, Mein bhi dekh lunga. Was it sent?"),
            // a name spelled two ways is the term corrector's job, not a Hinglish variant
            seg(12.0, "You", "Kal Rahul aur Rahool dono aayenge, theek hai."),
        ];
        let before: Vec<String> = t.iter().map(|s| s.text.clone()).collect();
        let fixes = harmonize_hinglish(&mut t);
        assert_eq!(t.iter().map(|s| s.text.clone()).collect::<Vec<_>>(), before, "{fixes:?}");
    }

    #[test]
    fn names_from_the_invite_and_dictionary_fix_near_misses_only() {
        let vocab = Vocabulary { names: vec!["Rahul Mehta".into(), "Priyanka Shah".into(), "Speaker 2".into(), "You".into()], dictionary: vec!["Avenuor".into(), "Tauri".into()] };
        let mut t = vec![
            seg(0.0, "You", "Rahool, can you share the Avenor deck with Priyanka?"),
            seg(5.0, "Speaker 1", "Sure, I will part it out and send the tory build today."),
            seg(9.0, "You", "Kal Rahul ko bhej dena, theek hai."),
        ];
        let fixes = apply_terms(&mut t, &vocab);
        assert_eq!(t[0].text, "Rahul, can you share the Avenuor deck with Priyanka?");
        // everyday words are never turned into names or terms
        assert!(t[1].text.contains("part it out"), "{}", t[1].text);
        assert_eq!(t[2].text, "Kal Rahul ko bhej dena, theek hai.");
        assert!(fixes.iter().any(|f| f.from == "Rahool" && f.to == "Rahul"), "{fixes:?}");
        // a surname is corrected on its own, and no line ever loses or gains a word
        let mut v = vec![seg(0.0, "You", "Rahool Mehtaa ko bol do, Priyanka se baat ho gayi.")];
        apply_terms(&mut v, &vocab);
        assert_eq!(v[0].text, "Rahul Mehta ko bol do, Priyanka se baat ho gayi.");
        // nothing to correct against → nothing changes
        let mut u = vec![seg(0.0, "You", "Rahool is here.")];
        assert!(apply_terms(&mut u, &Vocabulary::default()).is_empty());
    }

    /// Everyday Hindi words sit one letter away from common names ("karna" / Karan, "mera" /
    /// Mira, "sara" / Sara, "aman" / Aman). A guest list must never turn them into people.
    #[test]
    fn everyday_hinglish_words_are_never_respelled_as_a_guests_name() {
        let vocab = Vocabulary { names: vec!["Karan Shah".into(), "Mira Nair".into(), "Sara Khan".into(), "Aman Gupta".into(), "Jai Kumar".into(), "Tanu".into(), "Abhi".into()], dictionary: vec![] };
        let lines = [
            "Humein budget thoda kam karna hoga, mera kaam ho gaya.",
            "Sara kaam aaj hi karna hai, tum jao main dekh leta hoon.",
            "Abhi tak feedback nahi aaya, tanu ko bol do aur karan se bhi pooch lo.",
            "Mere paas time nahi hai, saara data abhi tak nahi mila hai.",
            // the Hinglish model writes names small and its own way: followed by "ko", a person
            "Mujhe kaaran ko invoice bhejna hai.",
            // English: only a capital for a name already spelled right
            "I think karan will send it, and we are more or less done.",
        ];
        let mut t: Vec<MeetingSegment> = lines.iter().enumerate().map(|(i, l)| seg(i as f64 * 5.0, "You", l)).collect();
        let fixes = apply_terms(&mut t, &vocab);
        let got: Vec<&str> = t.iter().map(|s| s.text.as_str()).collect();
        // names written in lower case get their capital; no other word changes
        assert_eq!(
            got,
            vec![
                "Humein budget thoda kam karna hoga, mera kaam ho gaya.",
                "Sara kaam aaj hi karna hai, tum jao main dekh leta hoon.",
                "Abhi tak feedback nahi aaya, Tanu ko bol do aur Karan se bhi pooch lo.",
                "Mere paas time nahi hai, saara data abhi tak nahi mila hai.",
                "Mujhe Karan ko invoice bhejna hai.",
                "I think Karan will send it, and we are more or less done.",
            ],
            "{fixes:?}"
        );
        // the rule itself
        assert!(name_fix_allowed("Rahool", "Rahul", true, true, Some("Mehtaa")));
        assert!(name_fix_allowed("Avenor", "Avenuor", false, false, Some("deck")));
        assert!(!name_fix_allowed("Mere", "Mira", true, true, Some("paas")));
        assert!(!name_fix_allowed("jao", "Jai", false, true, Some("main")));
        assert!(!name_fix_allowed("saara", "Sara", false, true, Some("data")));
        assert!(!name_fix_allowed("abhi", "Abhi", false, true, Some("ko")));
        assert!(!name_fix_allowed("mira", "Mira", false, true, Some("kaam")));
        assert!(name_fix_allowed("mira", "Mira", false, true, Some("ko,")));
        assert!(!name_fix_allowed("more", "Mira", false, false, Some("or")));
        // a dictionary word written small isn't a name: the corrector's own caution is enough
        assert!(name_fix_allowed("kubecuttle", "kubectl", false, false, None));
    }

    #[test]
    fn polish_reports_what_it_did_and_keeps_every_word() {
        let t = vec![seg(0.0, "You", "Haan theek hai,"), seg(1.5, "You", "main Rahool ko bol dunga."), seg(6.0, "Speaker 1", "Thik hai.")];
        let (p, r) = polish(&t, &[], &Vocabulary { names: vec!["Rahul".into()], dictionary: vec![] });
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].text, "Haan theek hai, main Rahul ko bol dunga.");
        assert_eq!(p[1].text, "Theek hai.");
        assert_eq!((r.lines_before, r.lines_after), (3, 2));
        assert!(r.changed());
        let (_, r) = polish(&[seg(0.0, "You", "All good.")], &[], &Vocabulary::default());
        assert!(!r.changed());
    }

    // ── the after-meeting pass ──────────────────────────────────────────────

    fn tmp(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("flo-polish-{}-{name}", std::process::id()))
    }

    fn tone(secs: f64, amp: f32) -> Vec<f32> {
        (0..(secs * 16_000.0) as usize).map(|i| (i as f32 * 0.31).sin() * amp).collect()
    }

    /// Answers from a script, and remembers how much audio each call was given.
    struct Script {
        replies: Vec<&'static str>,
        heard_secs: Vec<f64>,
        hints: Vec<Option<String>>,
    }

    impl crate::meetpipe::Transcriber for Script {
        fn transcribe(&mut self, samples: &[f32], context: &str, req: &crate::meetpipe::LangReq) -> anyhow::Result<crate::stt::Heard> {
            assert_eq!(context, "", "a second hearing is never prompted with a previous line");
            self.heard_secs.push(samples.len() as f64 / 16_000.0);
            self.hints.push(req.hint.map(String::from));
            let t = if self.replies.is_empty() { "" } else { self.replies.remove(0) };
            Ok(crate::stt::Heard { text: t.into(), raw: t.into(), lang: req.hint.unwrap_or("en").into() })
        }
    }

    fn script(replies: &[&'static str]) -> Script {
        Script { replies: replies.to_vec(), heard_secs: vec![], hints: vec![] }
    }

    #[test]
    fn kept_audio_reads_back_is_bounded_and_is_deleted_with_the_store() {
        let dir = tmp("store");
        let path;
        {
            let mut st = ClipStore::create(&dir, "note-1/../x").expect("store").with_limit(10.0);
            path = st.path().to_path_buf();
            // the name can't leave the folder
            assert_eq!(path.parent(), Some(dir.as_path()));
            let (a, b) = (tone(1.0, 0.2), tone(2.0, 0.05));
            st.push(true, 3.0, "en", &a);
            st.push(false, 4.5, "hi", &b);
            assert_eq!(st.clips.len(), 2);
            assert!((st.clips[1].t1 - 6.5).abs() < 1e-9);
            let back = st.read(&st.clips[1]).expect("read");
            assert_eq!(back.len(), b.len());
            assert!(back.iter().zip(&b).all(|(x, y)| (x - y).abs() < 1e-3));
            let back = st.read(&st.clips[0]).expect("read");
            assert!(back.iter().zip(&a).all(|(x, y)| (x - y).abs() < 1e-3));
            // past the limit nothing more is kept (and nothing breaks)
            st.push(true, 20.0, "en", &tone(8.0, 0.1));
            assert_eq!(st.clips.len(), 2);
            assert!((st.kept_secs() - 3.0).abs() < 1e-9);
            // a removed line's audio is forgotten
            st.forget(false, 4.5);
            assert_eq!(st.clips.len(), 1);
            assert_eq!(std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0), 3 * 16_000 * 2);
        }
        assert!(!path.exists(), "the audio file is deleted when the meeting's store is dropped");
        assert!(!dir.exists(), "and so is its folder, once empty");
        // files a killed run left behind are purged at the next start, except a live meeting's
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("old.pcm"), b"x").unwrap();
        std::fs::write(dir.join("live.pcm"), b"x").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        assert_eq!(ClipStore::purge(&dir, Some("live")), 1);
        assert!(dir.join("live.pcm").exists() && dir.join("notes.txt").exists() && !dir.join("old.pcm").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn meeting_audio_is_readable_by_this_user_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmp("perms");
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        // a folder and a file left open by an older build are tightened as well
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(dir.join("m.pcm"), b"old").unwrap();
        std::fs::set_permissions(dir.join("m.pcm"), std::fs::Permissions::from_mode(0o644)).unwrap();
        let st = ClipStore::create(&dir, "m").expect("store");
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(st.path()), 0o600);
        assert_eq!(std::fs::metadata(st.path()).unwrap().len(), 0, "the old contents are gone");
        drop(st);
        assert!(!dir.exists(), "deleted with the store, folder included");
        // quitting (or the next start after a crash) leaves nothing behind either
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("left.pcm"), b"x").unwrap();
        assert_eq!(ClipStore::purge(&dir, None), 1);
        assert!(std::fs::remove_dir(&dir).is_ok(), "nothing else was in it");
    }

    /// A store with one clip per line (`secs` long), on the track its speaker implies.
    fn store_for(name: &str, lines: &[(f64, &str, f64, &str)]) -> (ClipStore, Vec<MeetingSegment>) {
        let mut st = ClipStore::create(&tmp(name), "m").expect("store");
        let mut t = vec![];
        for (t0, who, secs, lang) in lines {
            st.push(*who == "You", *t0, lang, &tone(*secs, 0.1));
            t.push(seg(*t0, who, "words said here"));
        }
        (st, t)
    }

    #[test]
    fn a_turn_is_grouped_by_speaker_pause_language_and_length() {
        let (st, mut t) = store_for(
            "groups",
            &[
                (0.0, "You", 1.0, "en"),
                (1.5, "You", 3.0, "en"),
                (5.0, "You", 2.0, "en"),
                // someone else: a new turn
                (8.0, "Speaker 1", 2.0, "en"),
                // same speaker, but Hindi now (another model hears it): apart
                (10.5, "Speaker 1", 2.0, "hi"),
                (13.0, "Speaker 1", 2.0, "hi-en"),
                // 6 s of silence: apart
                (21.0, "Speaker 1", 2.0, "hi"),
                // a line on its own
                (30.0, "You", 4.0, "en"),
                // a monologue: pieces of at most 28 s
                (40.0, "Speaker 2", 12.0, "en"),
                (52.2, "Speaker 2", 12.0, "en"),
                (64.4, "Speaker 2", 12.0, "en"),
                (76.6, "Speaker 2", 3.0, "en"),
            ],
        );
        let g = refine_groups(&t, &st.clips);
        let lines: Vec<Vec<usize>> = g.iter().map(|g| g.lines.clone()).collect();
        assert_eq!(lines, vec![vec![0, 1, 2], vec![4, 5], vec![8, 9], vec![10, 11]]);
        assert!((g[0].secs - 7.0).abs() < 1e-6);
        assert!(g.iter().all(|g| g.secs <= REFINE_MAX_SECS));
        // a line whose audio wasn't kept (removed as an echo, or past the limit) breaks the turn
        t[1].t += 0.01;
        let g = refine_groups(&t, &st.clips);
        assert_eq!(g.iter().map(|g| g.lines.clone()).collect::<Vec<_>>(), vec![vec![4, 5], vec![8, 9], vec![10, 11]]);
    }

    #[test]
    fn a_second_hearing_is_used_only_when_it_is_the_same_words_heard_better() {
        let live = "Okay so lets start with the pricing review for the lunch";
        assert!(accept_refined(live, "Okay, so let's start with the pricing review for the launch.", 6.0));
        // lost half the turn / a loop / something else entirely / another script / nothing
        assert!(!accept_refined(live, "Okay, so let's start.", 6.0));
        assert!(!accept_refined(live, &"the pricing review ".repeat(12), 6.0));
        assert!(!accept_refined(live, "Thank you for watching, please subscribe to the channel today.", 6.0));
        assert!(!accept_refined("main kal deck bhej dunga", "मैं कल डेक भेज दूंगा", 3.0));
        assert!(!accept_refined(live, "", 6.0));
        // Hinglish spellings count as the same words; a translation doesn't
        assert!(accept_refined("haan main kal tak bhej dunga theek hai", "Haan, main kal tak bhej doonga, thik hai.", 4.0));
        assert!(!accept_refined("haan main kal tak bhej dunga theek hai", "Yes, I will send it by tomorrow, okay.", 4.0));
    }

    #[test]
    fn turns_are_heard_again_whole_and_replace_their_live_lines() {
        let (st, mut t) = store_for("refine", &[(0.0, "You", 1.0, "en"), (1.5, "You", 3.0, "en"), (6.0, "Speaker 1", 3.0, "hi-en"), (9.5, "Speaker 1", 3.5, "hi"), (14.0, "You", 2.0, "en")]);
        t[0].text = "Okay so".into();
        t[1].text = "lets start with the pricing review for the lunch".into();
        t[2].text = "haan theek hai".into();
        t[3].text = "main kal tak deck bhej dunga".into();
        t[4].text = "Great.".into();
        // the turn with the short clip is heard first; the Hindi turn's second hearing is a
        // translation and is not used
        let mut stt = script(&["Okay, so let's start with the pricing review for the launch.", "Yes okay, I will send the deck by tomorrow."]);
        let mut steps = vec![];
        let (out, ends, r) = refine(&mut stt, &st, &t, None, crate::stt::HindiScript::Hinglish, std::time::Duration::from_secs(60), |d, n| {
            steps.push((d, n));
            true
        });
        let got: Vec<(f64, &str, &str)> = out.iter().map(|s| (s.t, s.speaker.as_deref().unwrap_or(""), s.text.as_str())).collect();
        assert_eq!(
            got,
            vec![
                (0.0, "You", "Okay, so let's start with the pricing review for the launch."),
                (6.0, "Speaker 1", "haan theek hai"),
                (9.5, "Speaker 1", "main kal tak deck bhej dunga"),
                (14.0, "You", "Great."),
            ]
        );
        assert_eq!((r.groups, r.heard, r.replaced, r.kept_live, r.lines_before, r.lines_after), (2, 2, 1, 1, 5, 4));
        assert_eq!(r.stopped, None);
        assert_eq!(steps, vec![(0, 2), (1, 2)]);
        // one piece of audio per turn: both clips and the pause between them (0.3 s at most)
        assert!((stt.heard_secs[0] - 4.3).abs() < 0.01, "{:?}", stt.heard_secs);
        assert!((stt.heard_secs[1] - 6.8).abs() < 0.01, "{:?}", stt.heard_secs);
        // each turn is heard in the language it was spoken in
        assert_eq!(stt.hints, vec![Some("en".to_string()), Some("hi-en".to_string())]);
        // the replaced line ends where its last clip ended (paragraphs need it)
        assert_eq!(ends, vec![(0.0, 4.5)]);
    }

    #[test]
    fn the_pass_stops_at_its_budget_or_when_cancelled_and_keeps_what_it_did() {
        let lines = [(0.0, "You", 1.0, "en"), (1.5, "You", 3.0, "en"), (10.0, "Speaker 1", 4.0, "en"), (14.5, "Speaker 1", 4.0, "en")];
        let (st, t) = store_for("budget", &lines);
        // cancelled before the second turn (a new meeting began): the first replacement stays
        let mut stt = script(&["words said here words said here", "words said here words said here"]);
        let (out, _, r) = refine(&mut stt, &st, &t, None, crate::stt::HindiScript::Hinglish, std::time::Duration::from_secs(60), |done, _| done < 1);
        assert_eq!((r.heard, r.replaced, out.len()), (1, 1, 3));
        assert_eq!(r.stopped.as_deref(), Some("cancelled"));
        // no time left: nothing is heard and the transcript is returned as it was
        let mut stt = script(&[]);
        let (out, ends, r) = refine(&mut stt, &st, &t, None, crate::stt::HindiScript::Hinglish, std::time::Duration::ZERO, |_, _| true);
        assert_eq!(out, t);
        assert!(ends.is_empty());
        assert_eq!((r.heard, r.stopped.as_deref()), (0, Some("budget")));
        assert!(stt.heard_secs.is_empty());
        // the budget grows with the meeting, within 30 s … 5 min
        assert_eq!(refine_budget(60.0).as_secs(), 35);
        assert_eq!(refine_budget(10.0).as_secs(), 30);
        assert_eq!(refine_budget(3600.0).as_secs(), 300);
    }

    #[test]
    fn a_rename_made_while_the_pass_ran_is_kept() {
        let before = vec![seg(0.0, "You", "a"), seg(5.0, "Speaker 1", "b"), seg(9.0, "Speaker 2", "c"), seg(12.0, "Speaker 1", "d")];
        let mut now = before.clone();
        for s in now.iter_mut().filter(|s| s.speaker.as_deref() == Some("Speaker 1")) {
            s.speaker = Some("Rahul".into());
        }
        let mut refined = vec![seg(0.0, "You", "a"), seg(5.0, "Speaker 1", "b better"), seg(9.0, "Speaker 2", "c"), seg(12.0, "Speaker 1", "d better")];
        carry_renames(&before, &now, &mut refined);
        let who: Vec<&str> = refined.iter().filter_map(|s| s.speaker.as_deref()).collect();
        assert_eq!(who, vec!["You", "Rahul", "Speaker 2", "Rahul"]);
        assert_eq!(refined[1].text, "b better");
        // a label that became two different ones isn't a rename: left alone
        let mut now2 = before.clone();
        now2[1].speaker = Some("Rahul".into());
        let mut refined2 = vec![seg(5.0, "Speaker 1", "b"), seg(12.0, "Speaker 1", "d")];
        carry_renames(&before, &now2, &mut refined2);
        assert!(refined2.iter().all(|s| s.speaker.as_deref() == Some("Speaker 1")));
    }
}
