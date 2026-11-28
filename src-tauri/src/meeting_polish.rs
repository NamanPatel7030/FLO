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
        let mut changed = false;
        let words: Vec<String> = s
            .text
            .split(' ')
            .map(|w| {
                // a hyphenated or slashed token is left alone (it would be read as two words)
                if w.is_empty() || w.contains(['-', '/']) {
                    return w.to_string();
                }
                let (t, fixes) = learning::correct(w, &set);
                if fixes.is_empty() || t.split_whitespace().count() != 1 {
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
}
