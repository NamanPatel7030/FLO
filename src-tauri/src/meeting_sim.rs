//! Meeting simulator: feeds recorded mic + call tracks through the exact live pipeline
//! (`meetpipe::Capture` → `Processor` → speaker re-clustering) with the installed Whisper and
//! voice models, instead of live capture.
//!
//! - `Flo --meeting-sim mic.wav call.wav|- out.json`: run on any two 16 kHz-or-other WAV files.
//! - `FLO_SIM_OUT=report.json cargo test --release --lib meeting_sim -- --ignored --nocapture`:
//!   the scenario harness. It speaks a scripted meeting with macOS `say` (several voices, English
//!   and Hindi), mixes the two tracks the way real calls sound (headphones, laptop-speaker echo at
//!   -10/-20 dB, the call app playing your voice back, overlaps, long silences, a 20-minute run)
//!   and checks text, speaker labels, ordering, timestamps, lost speech and duplicates.
//!   `FLO_SIM_SEG=legacy` runs the sentence policy meetings had before (a 0.7 s pause, 8 s at
//!   most) for a before/after on the same audio and engine. Live lag is modelled with a virtual
//!   clock: audio arrives in real time, each clip waits for the worker and takes as long as its
//!   decode really took.
// the scenario tools are used by the harness test only
#![cfg_attr(not(test), allow(dead_code))]
use crate::meeting::{apply_call_labels, insert_sorted, YOU};
use crate::meetpipe::{self, Capture, Change, Processor, Stats, Transcriber, RATE, SLICE};
use crate::model::MeetingSegment;
use crate::speakers::Embedder;
use crate::{audio, stt};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// On-device Whisper as the meeting's speech engine.
pub struct SimStt {
    pub w: stt::LocalWhisper,
    pub path: PathBuf,
    pub lang: String,
}

impl Transcriber for SimStt {
    fn transcribe(&mut self, samples: &[f32], context: &str, req: &meetpipe::LangReq) -> anyhow::Result<stt::Heard> {
        let s = audio::trim_silence(samples);
        let lang = req.fixed.unwrap_or(&self.lang);
        // FLO_SIM_NO_APEX: as if the Hinglish model weren't downloaded (meetpipe transliterates)
        let hindi = if std::env::var_os("FLO_SIM_NO_APEX").is_some() && req.hindi == stt::HindiScript::Hinglish { stt::HindiScript::Devanagari } else { req.hindi };
        let r = self.w.meeting_clip(&self.path, &s, lang, context, req.hint, hindi, req.preview);
        if std::env::var_os("FLO_SIM_DEBUG").is_some() {
            eprintln!("STT {:.2}s lang {lang:?} hint {:?} ctx {:?} → {:?}", s.len() as f32 / 16_000.0, req.hint, context, r);
        }
        r
    }
}

pub fn data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_default().join("com.flo.flow")
}

/// The user's speech engine and voice model, as the app would use them.
pub fn engine() -> anyhow::Result<(SimStt, Option<Arc<Embedder>>)> {
    let dir = data_dir();
    // read-only (settings::load may migrate and rewrite the file)
    let s: crate::model::Settings = std::fs::read_to_string(dir.join("settings.json")).ok().and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
    let models = dir.join("models");
    let path = stt::model_path(&models, &s.stt_model).ok_or_else(|| anyhow::anyhow!("unknown speech model {}", s.stt_model))?;
    anyhow::ensure!(path.exists(), "speech model {} isn't downloaded", s.stt_model);
    let w = stt::LocalWhisper::default();
    *w.auto_langs.lock() = stt::allowed_languages(&s.auto_languages);
    w.warm(&path);
    let lang = if s.language.is_empty() { "auto".into() } else { s.language.clone() };
    Ok((SimStt { w, path, lang }, Embedder::load(&models).map(Arc::new)))
}

#[derive(Debug, Clone)]
pub struct SimOpts {
    /// VAD units drained per loop round: 1 = the live 300 ms loop; 30 = a loop stalled for 9 s
    pub drain_slices: usize,
    /// language for both tracks (None = auto, as with Settings → Language "auto")
    pub lang: Option<String>,
    /// the sentence policy of both tracks (None = the live one, per track)
    pub seg: Option<crate::livetx::SegCfg>,
    /// also run the after-meeting pass (`meeting_polish::refine`) and report its transcript
    pub refine: bool,
}

impl Default for SimOpts {
    fn default() -> Self {
        // FLO_SIM_SEG=legacy: the policy before (0.7 s pause, 8 s cap), for before/after runs
        let legacy = std::env::var("FLO_SIM_SEG").is_ok_and(|v| v == "legacy");
        // FLO_SIM_REFINE=1: the after-meeting pass too (every turn heard again as one piece)
        Self { drain_slices: 1, lang: None, seg: legacy.then(crate::livetx::SegCfg::default), refine: std::env::var_os("FLO_SIM_REFINE").is_some() }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SimOut {
    pub transcript: Vec<MeetingSegment>,
    pub stats: Stats,
    pub wall_secs: f64,
    pub audio_secs: f64,
    pub removed: usize,
    /// paragraphs after the post-meeting polish (`meeting_polish::paragraphs`)
    pub paragraphs: usize,
    /// seconds of transcription still queued when the audio ended (virtual clock)
    pub drain_secs: f64,
    /// mean length of the clips sent to speech-to-text
    pub clip_secs: f64,
    /// the transcript after the after-meeting pass, before paragraphs (`SimOpts::refine`)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refined: Option<Vec<MeetingSegment>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refine: Option<crate::meeting_polish::RefineReport>,
    /// wall seconds the pass took
    pub refine_secs: f64,
}

/// Run both tracks through the meeting pipeline, as the live loop does (same order, same code).
pub fn simulate<T: Transcriber>(stt: T, embedder: Option<Arc<Embedder>>, mic: &[f32], call: Option<&[f32]>, o: &SimOpts) -> SimOut {
    let t = std::time::Instant::now();
    let dual = call.is_some();
    let mut cap = match o.seg {
        Some(cfg) => Capture::with_seg(dual, cfg),
        None => Capture::new(dual),
    };
    let mut p = Processor::new(stt, dual, vec![], o.lang.clone());
    // virtual clock: when the transcription worker is free again (seconds of meeting time)
    let mut free_at = 0.0f64;
    p.embedder = embedder.clone();
    if o.refine {
        p.keep = crate::meeting_polish::ClipStore::create(&std::env::temp_dir().join(format!("flo-meetsim-audio-{}", std::process::id())), "sim");
    }
    // FLO_SIM_HINDI=devanagari|english|hinglish (default: Hinglish, as in the app)
    p.hindi = stt::HindiScript::from_setting(&std::env::var("FLO_SIM_HINDI").unwrap_or_default());
    let mut transcript: Vec<MeetingSegment> = vec![];
    let mut removed = 0;
    let total = mic.len().max(call.map(|c| c.len()).unwrap_or(0));
    let step = SLICE * o.drain_slices.max(1);
    let part = |s: &[f32], a: usize, b: usize| -> Vec<f32> { (a..b).map(|i| s.get(i).copied().unwrap_or(0.0)).collect() };
    let mut apply = |changes: Vec<Change>, transcript: &mut Vec<MeetingSegment>| {
        for c in changes {
            match c {
                Change::Add(s) => insert_sorted(transcript, s),
                Change::Remove(s) => {
                    removed += 1;
                    transcript.retain(|x| !(x.t == s.t && x.text == s.text));
                }
                _ => {}
            }
        }
    };
    let mut i = 0;
    while i < total {
        let end = (i + step).min(total);
        let m = part(mic, i, end);
        let c = call.map(|c| part(c, i, end)).unwrap_or_default();
        for job in cap.push(&m, &c, end as f64 / RATE) {
            // previews don't change the note; skip them (the live loop also skips them when busy)
            if !job.chunk.partial {
                if std::env::var_os("FLO_SIM_DEBUG").is_some() {
                    eprintln!("JOB {} t0 {:.2} secs {:.2}", if job.chunk.mic { "mic " } else { "call" }, job.chunk.t0, job.chunk.secs());
                }
                let now = end as f64 / RATE;
                let spoken_until = job.chunk.t0 + job.chunk.secs();
                let t0 = std::time::Instant::now();
                let ch = p.handle(job);
                free_at = free_at.max(now) + t0.elapsed().as_secs_f64();
                p.stats.note_lag(free_at - spoken_until);
                apply(ch, &mut transcript);
            }
        }
        i = end;
    }
    let ended = total as f64 / RATE;
    for job in cap.flush() {
        let spoken_until = job.chunk.t0 + job.chunk.secs();
        let t0 = std::time::Instant::now();
        let ch = p.handle(job);
        free_at = free_at.max(ended) + t0.elapsed().as_secs_f64();
        p.stats.note_lag(free_at - spoken_until);
        apply(ch, &mut transcript);
    }
    // post-call speaker pass (as meeting::speaker_pass)
    if let Some(e) = &embedder {
        meetpipe::fill_embeddings(&mut p.call_segs, e);
    }
    if let Some((labels, _)) = meetpipe::recluster(&p.call_segs, &[]) {
        apply_call_labels(&mut transcript, &labels);
    }
    let ends: Vec<(f64, f64)> = p.turns.iter().map(|t| (t.t0, t.t1)).collect();
    let paragraphs = crate::meeting_polish::paragraphs(&transcript, &ends).len();
    let clip_secs = p.stats.audio_secs / p.stats.stt_calls.max(1) as f64;
    let wall_secs = t.elapsed().as_secs_f64();
    // the after-meeting pass, exactly as `meeting::refine_in_background` runs it
    let (mut refined, mut refine, mut refine_secs) = (None, None, 0.0);
    if let Some(store) = p.keep.take() {
        let t1 = std::time::Instant::now();
        let hindi = p.hindi;
        let (out, _, report) = crate::meeting_polish::refine(&mut p.stt, &store, &transcript, o.lang.as_deref(), hindi, crate::meeting_polish::refine_budget(ended), |_, _| true);
        refine_secs = t1.elapsed().as_secs_f64();
        (refined, refine) = (Some(out), Some(report));
    }
    SimOut { transcript, stats: p.stats.clone(), wall_secs, audio_secs: ended, removed, paragraphs, drain_secs: (free_at - ended).max(0.0), clip_secs, refined, refine, refine_secs }
}

fn read_wav(path: &str) -> anyhow::Result<Vec<f32>> {
    let mut r = hound::WavReader::open(path)?;
    let spec = r.spec();
    let ch = spec.channels.max(1) as usize;
    let raw: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => r.samples::<f32>().filter_map(|s| s.ok()).collect(),
        hound::SampleFormat::Int => {
            let max = (1i64 << (spec.bits_per_sample - 1)) as f32;
            r.samples::<i32>().filter_map(|s| s.ok()).map(|s| s as f32 / max).collect()
        }
    };
    let mono: Vec<f32> = raw.chunks(ch).map(|f| f.iter().sum::<f32>() / ch as f32).collect();
    Ok(audio::resample(&mono, spec.sample_rate, audio::TARGET_RATE))
}

/// `--meeting-sim mic.wav call.wav|- out.json`
pub fn run_files(mic: &str, call: &str, out: &str) {
    let out = if out.is_empty() { "/tmp/flo-meeting-sim.json" } else { out };
    let report = (|| -> anyhow::Result<serde_json::Value> {
        let m = read_wav(mic)?;
        let c = if call.is_empty() || call == "-" { None } else { Some(read_wav(call)?) };
        let (stt, emb) = engine()?;
        let r = simulate(stt, emb, &m, c.as_deref(), &SimOpts::default());
        Ok(serde_json::to_value(&r)?)
    })()
    .unwrap_or_else(|e| serde_json::json!({ "error": e.to_string() }));
    let txt = serde_json::to_string_pretty(&report).unwrap_or_default();
    println!("{txt}");
    let _ = std::fs::write(out, txt);
}

// ── scenario harness ───────────────────────────────────────────────────────

/// One spoken line of a scripted meeting.
#[derive(Debug, Clone)]
pub struct Line {
    pub you: bool,
    pub voice: &'static str,
    pub text: &'static str,
    /// pause before this line (from the end of the previous one; negative = overlap)
    pub gap: f64,
    /// Hindi or Hinglish speech (scored against `reference`, in Roman letters)
    pub hindi: bool,
    /// what the transcript should say when it differs from `text` (Devanagari → Hinglish)
    pub reference: &'static str,
}

impl Line {
    /// The expected transcript: Hinglish in Roman letters for Hindi lines.
    pub fn expected(&self) -> &'static str {
        if self.reference.is_empty() { self.text } else { self.reference }
    }
}

pub const fn you(text: &'static str, gap: f64) -> Line {
    Line { you: true, voice: "Rishi", text, gap, hindi: false, reference: "" }
}
/// you, speaking Hindi (the Indian English voice can't read Devanagari); `roman` is the
/// expected Hinglish transcript
pub const fn you_hi(text: &'static str, roman: &'static str, gap: f64) -> Line {
    Line { you: true, voice: "Lekha", text, gap, hindi: true, reference: roman }
}
/// you, speaking Hinglish (Romanized Hindi read by the Indian English voice)
pub const fn you_hinglish(text: &'static str, gap: f64) -> Line {
    Line { you: true, voice: "Rishi", text, gap, hindi: true, reference: "" }
}
pub const fn them(voice: &'static str, text: &'static str, gap: f64) -> Line {
    Line { you: false, voice, text, gap, hindi: false, reference: "" }
}
/// someone on the call speaking Hindi (Devanagari read by the Hindi voice)
pub const fn them_hi(text: &'static str, roman: &'static str, gap: f64) -> Line {
    Line { you: false, voice: "Lekha", text, gap, hindi: true, reference: roman }
}

#[derive(Debug, Clone, Default)]
pub struct Mix {
    /// call → mic through laptop speakers: (gain dB, delay ms)
    pub echo: Option<(f32, usize)>,
    /// your voice → call track (the call app plays it back): (gain dB, delay ms)
    pub playback: Option<(f32, usize)>,
    /// mic room noise RMS
    pub noise: f32,
    /// mic-only meeting (no call track)
    pub mic_only: bool,
    /// your voice at this speech level on the mic (dBFS RMS while talking); None = as recorded.
    /// Real meetings: a laptop mic at arm's length sits around -35 dBFS.
    pub you_dbfs: Option<f32>,
}

/// Where a line ended up in the mix.
#[derive(Debug, Clone)]
pub struct Placed {
    pub line: Line,
    pub start: f64,
    pub end: f64,
}

pub struct Clips {
    dir: PathBuf,
    cache: std::collections::HashMap<(String, String), Vec<f32>>,
}

impl Clips {
    pub fn new(dir: &Path) -> Self {
        let _ = std::fs::create_dir_all(dir);
        Self { dir: dir.to_path_buf(), cache: Default::default() }
    }
    pub fn get(&mut self, voice: &str, text: &str) -> Vec<f32> {
        let key = (voice.to_string(), text.to_string());
        if let Some(c) = self.cache.get(&key) {
            return c.clone();
        }
        let name = format!("c{}", self.cache.len());
        let render = || {
            let a = crate::selftest::tts_voice_to_16k(text, Some(voice), &self.dir, &name).map(|a| audio::trim_silence(&a)).unwrap_or_default();
            for ext in ["aiff", "wav"] {
                let _ = std::fs::remove_file(self.dir.join(format!("{name}.{ext}")));
            }
            a
        };
        // macOS's neural voices (Aman) don't say a sentence the same way every time, and while
        // the speech model keeps the GPU busy a rendering now and then comes out garbled (seen:
        // "Nahi, budget abhi final…" as "Popi a pooraami budget…", 0.9 s longer). That is the
        // test's voice failing, not the transcript: take the rendering that comes out twice.
        let a = pick_rendering((0..5).map(|_| render()));
        self.cache.insert(key, a.clone());
        a
    }
}

/// The first rendering of a sentence that comes out the same length twice (the usual one); when
/// no two agree, the shortest (a garbled rendering is longer: it has extra syllables). Stops
/// asking as soon as two agree, so a steady voice is rendered twice.
pub fn pick_rendering(mut renders: impl Iterator<Item = Vec<f32>>) -> Vec<f32> {
    let mut seen: Vec<Vec<f32>> = vec![];
    for a in renders.by_ref() {
        if let Some(same) = seen.iter().find(|b| b.len() == a.len() && !a.is_empty()) {
            return same.clone();
        }
        seen.push(a);
    }
    seen.into_iter().filter(|a| !a.is_empty()).min_by_key(|a| a.len()).unwrap_or_default()
}

fn db(g: f32) -> f32 {
    10f32.powf(g / 20.0)
}

fn add(dst: &mut Vec<f32>, at: usize, src: &[f32], gain: f32) {
    if dst.len() < at + src.len() {
        dst.resize(at + src.len(), 0.0);
    }
    for (i, x) in src.iter().enumerate() {
        dst[at + i] += x * gain;
    }
}

/// A small room: the direct copy plus one reflection 30 ms later.
fn add_room(dst: &mut Vec<f32>, src: &[f32], gain: f32, delay_ms: usize) {
    let d = delay_ms * 16;
    let mut copy = vec![0.0f32; d];
    copy.extend_from_slice(src);
    add(dst, 0, &copy, gain);
    let mut refl = vec![0.0f32; d + 480];
    refl.extend_from_slice(src);
    add(dst, 0, &refl, gain * 0.4);
}

/// Lay the lines out in time and mix the two tracks. Returns (mic, call, placed lines).
pub fn mix(clips: &mut Clips, lines: &[Line], m: &Mix, lead_in: f64, tail: f64) -> (Vec<f32>, Vec<f32>, Vec<Placed>) {
    let mut you_clean: Vec<f32> = vec![];
    let mut call_clean: Vec<f32> = vec![];
    let mut placed = vec![];
    let mut t = lead_in;
    for l in lines {
        let a = clips.get(l.voice, l.text);
        let start = (t + l.gap).max(0.0);
        let at = (start * RATE) as usize;
        add(if l.you { &mut you_clean } else { &mut call_clean }, at, &a, 1.0);
        let end = start + a.len() as f64 / RATE;
        placed.push(Placed { line: l.clone(), start, end });
        t = t.max(end);
    }
    let n = ((t + tail) * RATE) as usize;
    you_clean.resize(n, 0.0);
    call_clean.resize(n, 0.0);
    if let Some(target) = m.you_dbfs {
        // level of the voiced 20 ms frames
        let v: Vec<f32> = you_clean.chunks(320).map(audio::rms).filter(|r| *r > 0.005).collect();
        if !v.is_empty() {
            let level = (v.iter().map(|r| r * r).sum::<f32>() / v.len() as f32).sqrt();
            let g = db(target) / level.max(1e-6);
            you_clean.iter_mut().for_each(|x| *x *= g);
        }
    }
    let mut mic = you_clean.clone();
    if let Some((g, d)) = m.echo {
        add_room(&mut mic, &call_clean, db(g), d);
    }
    let mut s: u32 = 12345;
    for x in mic.iter_mut() {
        s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        *x += ((s >> 9) as f32 / (1u32 << 23) as f32 - 0.5) * 2.0 * m.noise * 1.73;
    }
    let mut call = call_clean;
    if let Some((g, d)) = m.playback {
        add_room(&mut call, &you_clean, db(g), d);
    }
    mic.truncate(n);
    call.truncate(n);
    placed.sort_by(|a, b| a.start.total_cmp(&b.start));
    (mic, call, placed)
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Eval {
    pub lines: usize,
    pub found: usize,
    pub you_lines: usize,
    pub you_found: usize,
    /// your lines that are missing or not labelled "You"
    pub you_lost: usize,
    pub others_lines: usize,
    pub others_found: usize,
    /// found lines with the wrong side ("You" for someone else, or the reverse)
    pub wrong_side: usize,
    /// share of each other voice's lines carrying that voice's main label (1.0 = perfect)
    pub label_purity: f64,
    /// distinct other voices that got distinct labels
    pub voices_separated: bool,
    /// speaker attribution: share of the other side's lines whose label belongs to their voice
    /// (a label shared by two voices counts for the voice with more lines under it)
    pub speaker_accuracy: f64,
    /// labels used for the other side, and how many voices spoke
    pub speaker_labels: usize,
    pub speaker_voices: usize,
    /// extra copies of a line (echo duplicates)
    pub duplicates: usize,
    /// transcript lines matching no spoken line
    pub extras: usize,
    pub ts_err_mean: f64,
    pub ts_err_max: f64,
    pub order_inversions: usize,
    pub word_recall: f64,
    pub missing: Vec<String>,
}

fn coverage(expected: &str, got: &str) -> f64 {
    let e = meetpipe::norm_words(expected);
    let g = meetpipe::norm_words(got);
    if e.is_empty() {
        return 0.0;
    }
    meetpipe::lcs(&e, &g) as f64 / e.len() as f64
}

/// How much of a line's words a segment holds. Hindi lines are compared in Roman letters with
/// Hinglish spellings folded together (a Devanagari segment is transliterated first, so a line
/// written in the other script still counts as found; `score_languages` judges the script).
/// The segment a line was said in when no segment starts during the line: the last one on its
/// side that started before it (within a clip's maximum length). Longer turns put two sentences
/// of one speaker in one segment; the second sentence is in there, not missing.
fn containing(transcript: &[MeetingSegment], p: &Placed) -> Option<usize> {
    transcript.iter().enumerate().filter(|(_, s)| s.t < p.start - 1.0 && s.t > p.start - 26.0).map(|(j, _)| j).next_back()
}

/// Errors of `reference` against the best-matching stretch of `hyp` (the words before and after
/// that stretch are another sentence in the same segment, not insertions).
fn sub_edit_distance(reference: &[String], hyp: &[String]) -> usize {
    let mut prev = vec![0usize; hyp.len() + 1];
    for (i, x) in reference.iter().enumerate() {
        let mut cur = vec![i + 1; hyp.len() + 1];
        for (j, y) in hyp.iter().enumerate() {
            cur[j + 1] = (prev[j] + usize::from(x != y)).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    prev.into_iter().min().unwrap_or(reference.len())
}

fn line_coverage(line: &Line, got: &str) -> f64 {
    if !line.hindi {
        return coverage(line.text, got);
    }
    let e = crate::hinglish::norm_words(line.expected());
    let g = crate::hinglish::norm_words(&crate::hinglish::to_roman(got));
    if e.is_empty() {
        return 0.0;
    }
    meetpipe::lcs(&e, &g) as f64 / e.len() as f64
}

/// Accuracy per language: what was shown for each spoken line (every segment on the line's side
/// that starts during it), against the expected text.
#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LangEval {
    pub hindi_lines: usize,
    /// Hindi lines that came out as an English translation (Latin script, no Hindi words)
    pub translated: usize,
    /// Hindi lines shown in Devanagari
    pub devanagari: usize,
    /// Hindi lines shown in Roman letters with Hindi words (Hinglish)
    pub hinglish: usize,
    /// Hindi lines with nothing shown
    pub hindi_missing: usize,
    /// word / character error rate of Hindi lines as shown, against the Hinglish reference
    pub hindi_wer: f64,
    pub hindi_cer: f64,
    /// the same after transliterating any Devanagari (what the script alone costs)
    pub hindi_wer_roman: f64,
    pub hindi_cer_roman: f64,
    pub english_lines: usize,
    pub english_wer: f64,
    /// per Hindi line: (expected, shown)
    pub hindi_out: Vec<(String, String)>,
}

pub fn score_languages(placed: &[Placed], transcript: &[MeetingSegment]) -> LangEval {
    use crate::hinglish;
    let mut ev = LangEval::default();
    let (mut hw, mut hc, mut hwr, mut hcr, mut ew) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for p in placed {
        let side: Vec<&MeetingSegment> = transcript.iter().filter(|s| (s.speaker.as_deref() == Some(YOU)) == p.line.you).collect();
        let mut shown = side.iter().filter(|s| s.t >= p.start - 1.0 && s.t <= p.end - 0.3).map(|s| s.text.as_str()).collect::<Vec<_>>().join(" ");
        // the line may share a segment with the sentence before it (nothing starts during it), or
        // with the one after it: then it is scored against its own stretch of that segment
        let mut shared = placed.iter().any(|q| q.line.you == p.line.you && q.start > p.start && q.start - p.end < 1.6);
        if shown.trim().is_empty() {
            if let Some(s) = side.iter().filter(|s| s.t < p.start - 1.0 && s.t > p.start - 26.0).next_back() {
                shown = s.text.clone();
                shared = true;
            }
        }
        if p.line.hindi {
            ev.hindi_lines += 1;
            let r = p.line.expected();
            if shown.trim().is_empty() {
                ev.hindi_missing += 1;
            } else if hinglish::has_devanagari(&shown) {
                ev.devanagari += 1;
            } else if hinglish::looks_hinglish(&shown) {
                ev.hinglish += 1;
            } else {
                ev.translated += 1;
            }
            let roman = hinglish::to_roman(&shown);
            if shared {
                let rw = hinglish::norm_words(r);
                let sub = |h: &str| (sub_edit_distance(&rw, &hinglish::norm_words(h)) as f64 / rw.len().max(1) as f64).min(1.0);
                hw += sub(&shown);
                hwr += sub(&roman);
                // character rates aren't defined for a stretch: use the word rates
                hc += sub(&shown);
                hcr += sub(&roman);
            } else {
                hw += hinglish::wer(r, &shown).min(1.0);
                hc += hinglish::cer(r, &shown).min(1.0);
                hwr += hinglish::wer(r, &roman).min(1.0);
                hcr += hinglish::cer(r, &roman).min(1.0);
            }
            ev.hindi_out.push((r.to_string(), shown));
        } else {
            ev.english_lines += 1;
            let (e, g) = (meetpipe::norm_words(p.line.text), meetpipe::norm_words(&shown));
            let d = if shared { sub_edit_distance(&e, &g) } else { hinglish::edit_distance(&e, &g) };
            ew += if e.is_empty() { 0.0 } else { (d as f64 / e.len() as f64).min(1.0) };
        }
    }
    let n = ev.hindi_lines.max(1) as f64;
    (ev.hindi_wer, ev.hindi_cer, ev.hindi_wer_roman, ev.hindi_cer_roman) = (hw / n, hc / n, hwr / n, hcr / n);
    ev.english_wer = ew / ev.english_lines.max(1) as f64;
    ev
}

/// Word error rate of a whole side of the meeting, whatever the line breaks: every word spoken
/// on that side in order against every word shown on it in order (Hinglish spellings folded,
/// Devanagari transliterated). Unlike `score_languages` it doesn't depend on which segment a
/// sentence landed in, so transcripts cut differently (live clips, re-heard turns) compare fairly.
#[derive(Debug, Clone, Serialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrackWer {
    pub words: usize,
    pub errors: usize,
    pub wer: f64,
    /// the same split by the language of the spoken word (insertions go to the word before)
    pub english_words: usize,
    pub english_wer: f64,
    pub hindi_words: usize,
    pub hindi_wer: f64,
}

pub fn track_wer(placed: &[Placed], transcript: &[MeetingSegment]) -> TrackWer {
    use crate::hinglish;
    let (mut errs, mut words) = ([0usize; 2], [0usize; 2]);
    for you in [true, false] {
        let mut lines: Vec<&Placed> = placed.iter().filter(|p| p.line.you == you).collect();
        lines.sort_by(|a, b| a.start.total_cmp(&b.start));
        // (word, spoken in Hindi)
        let reference: Vec<(String, bool)> = lines.iter().flat_map(|p| hinglish::norm_words(p.line.expected()).into_iter().map(|w| (w, p.line.hindi))).collect();
        let hyp: Vec<String> = transcript.iter().filter(|s| (s.speaker.as_deref() == Some(YOU)) == you).flat_map(|s| hinglish::norm_words(&hinglish::to_roman(&s.text))).collect();
        let (n, m) = (reference.len(), hyp.len());
        for (_, hi) in &reference {
            words[*hi as usize] += 1;
        }
        // edit distance with a backtrace, to say which spoken word each error belongs to
        let mut d = vec![0u32; (n + 1) * (m + 1)];
        let at = |i: usize, j: usize| i * (m + 1) + j;
        for i in 0..=n {
            d[at(i, 0)] = i as u32;
        }
        for j in 0..=m {
            d[at(0, j)] = j as u32;
        }
        for i in 1..=n {
            for j in 1..=m {
                let sub = d[at(i - 1, j - 1)] + u32::from(reference[i - 1].0 != hyp[j - 1]);
                d[at(i, j)] = sub.min(d[at(i - 1, j)] + 1).min(d[at(i, j - 1)] + 1);
            }
        }
        let (mut i, mut j) = (n, m);
        while i > 0 || j > 0 {
            let lang = |i: usize| reference.get(i.saturating_sub(1)).map(|r| r.1 as usize).unwrap_or(0);
            if i > 0 && j > 0 && d[at(i, j)] == d[at(i - 1, j - 1)] + u32::from(reference[i - 1].0 != hyp[j - 1]) {
                if reference[i - 1].0 != hyp[j - 1] {
                    errs[lang(i)] += 1;
                }
                i -= 1;
                j -= 1;
            } else if i > 0 && d[at(i, j)] == d[at(i - 1, j)] + 1 {
                errs[lang(i)] += 1;
                i -= 1;
            } else {
                errs[lang(i.max(1))] += 1;
                j -= 1;
            }
        }
    }
    let rate = |e: usize, w: usize| if w == 0 { 0.0 } else { e as f64 / w as f64 };
    TrackWer {
        words: words[0] + words[1],
        errors: errs[0] + errs[1],
        wer: rate(errs[0] + errs[1], words[0] + words[1]),
        english_words: words[0],
        english_wer: rate(errs[0], words[0]),
        hindi_words: words[1],
        hindi_wer: rate(errs[1], words[1]),
    }
}

/// Score a transcript against the lines that were spoken.
pub fn evaluate(placed: &[Placed], transcript: &[MeetingSegment]) -> Eval {
    let mut ev = Eval { lines: placed.len(), ..Default::default() };
    let mut used = vec![false; transcript.len()];
    let mut matched: Vec<Option<usize>> = vec![None; placed.len()];
    let mut ts = vec![];
    let mut words_total = 0.0;
    let mut words_got = 0.0;
    // longest lines first, so a short line can't steal a long line's segment
    let mut order: Vec<usize> = (0..placed.len()).collect();
    order.sort_by_key(|i| std::cmp::Reverse(placed[*i].line.text.len()));
    for &i in &order {
        let p = &placed[i];
        let best = transcript
            .iter()
            .enumerate()
            .filter(|(j, s)| !used[*j] && s.t >= p.start - 1.0 && s.t <= p.end)
            .map(|(j, s)| (j, line_coverage(&p.line, &s.text)))
            .filter(|(_, c)| *c >= 0.5)
            .max_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((j, c)) = best {
            used[j] = true;
            matched[i] = Some(j);
            ts.push((transcript[j].t - p.start).abs());
            words_got += c * meetpipe::norm_words(p.line.text).len() as f64;
        } else if let Some((j, c)) = containing(transcript, p).map(|j| (j, line_coverage(&p.line, &transcript[j].text))).filter(|(_, c)| *c >= 0.5) {
            // said inside a longer segment that began with the sentence before (no timestamp of
            // its own to check)
            matched[i] = Some(j);
            words_got += c * meetpipe::norm_words(p.line.text).len() as f64;
        }
        words_total += meetpipe::norm_words(p.line.text).len() as f64;
    }
    let mut labels: std::collections::BTreeMap<&str, Vec<String>> = Default::default();
    for (i, p) in placed.iter().enumerate() {
        let is_you = |j: usize| transcript[j].speaker.as_deref() == Some(YOU);
        if p.line.you {
            ev.you_lines += 1;
            match matched[i] {
                Some(j) if is_you(j) => ev.you_found += 1,
                _ => ev.you_lost += 1,
            }
        } else {
            ev.others_lines += 1;
            if let Some(j) = matched[i] {
                ev.others_found += 1;
                labels.entry(p.line.voice).or_default().push(transcript[j].speaker.clone().unwrap_or_default());
            }
        }
        match matched[i] {
            Some(j) => {
                ev.found += 1;
                if is_you(j) != p.line.you {
                    ev.wrong_side += 1;
                }
            }
            None => ev.missing.push(p.line.text.to_string()),
        }
    }
    // labels: each other voice's majority label, purity, and distinct voices → distinct labels
    let mut majors = vec![];
    let (mut pure, mut all) = (0usize, 0usize);
    for ls in labels.values() {
        let mut counts: std::collections::BTreeMap<&str, usize> = Default::default();
        for l in ls {
            *counts.entry(l.as_str()).or_default() += 1;
        }
        if let Some((l, n)) = counts.iter().max_by_key(|(_, n)| **n) {
            majors.push(l.to_string());
            pure += n;
        }
        all += ls.len();
    }
    ev.label_purity = if all == 0 { 1.0 } else { pure as f64 / all as f64 };
    // from the label's side: under each label, the lines of its main voice are right
    let mut by_label: std::collections::BTreeMap<&str, std::collections::BTreeMap<&str, usize>> = Default::default();
    for (voice, ls) in &labels {
        for l in ls {
            *by_label.entry(l.as_str()).or_default().entry(*voice).or_default() += 1;
        }
    }
    let right: usize = by_label.values().map(|v| v.values().copied().max().unwrap_or(0)).sum();
    ev.speaker_accuracy = if all == 0 { 1.0 } else { right as f64 / all as f64 };
    ev.speaker_labels = by_label.len();
    ev.speaker_voices = labels.len();
    let mut uniq = majors.clone();
    uniq.sort();
    uniq.dedup();
    ev.voices_separated = uniq.len() == majors.len();
    // duplicates: an unused segment that repeats a spoken line at the same time
    for j in matched.iter().flatten() {
        used[*j] = true;
    }
    for (j, s) in transcript.iter().enumerate() {
        if used[j] {
            continue;
        }
        let dup = placed.iter().any(|p| s.t >= p.start - 1.0 && s.t <= p.end + 1.0 && line_coverage(&p.line, &s.text) >= 0.6);
        if dup {
            ev.duplicates += 1;
        } else if meetpipe::norm_words(&s.text).len() >= 2 {
            ev.extras += 1;
        }
    }
    // ordering: matched segments appear in the transcript in the order the lines started
    let seq: Vec<usize> = matched.iter().flatten().copied().collect();
    ev.order_inversions = seq.windows(2).filter(|w| w[1] < w[0]).count(); // equal = one segment
    if !ts.is_empty() {
        ev.ts_err_mean = ts.iter().sum::<f64>() / ts.len() as f64;
        ev.ts_err_max = ts.iter().copied().fold(0.0, f64::max);
    }
    ev.word_recall = if words_total > 0.0 { words_got / words_total } else { 0.0 };
    ev
}

pub fn rss_mb() -> f64 {
    let out = std::process::Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output();
    out.ok().and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<f64>().ok()).map(|kb| kb / 1024.0).unwrap_or(0.0)
}

#[cfg(all(test, feature = "local-stt", target_os = "macos"))]
mod harness {
    use super::*;
    use serde_json::json;

    const Y: [&str; 6] = [
        "Okay, let's get started with the pricing review for the launch.",
        "I can send the updated deck to everyone by Friday.",
        "Can we move the design review to Tuesday afternoon?",
        "Great, I will book the meeting room for that.",
        "Let me check the analytics dashboard and get back to you.",
        "Thanks everyone, that was a really useful discussion.",
    ];
    const A: [&str; 5] = [
        "Sounds good. I looked at the numbers from last quarter.",
        "Our conversion rate went up by about twelve percent.",
        "Tuesday works for me, but not before two o'clock.",
        "Please also share the customer feedback summary.",
        "I think we should talk to the sales team about this.",
    ];
    const B: [&str; 4] = [
        "I agree with that plan. Marketing needs the final copy next week.",
        "I will draft the announcement email tomorrow morning.",
        "Let's keep the budget under fifty thousand dollars.",
        "Can someone send me the contract before the weekend?",
    ];
    /// your Hindi lines (Devanagari, read by the Hindi voice) and their Hinglish transcripts
    const H: [(&str, &str); 3] = [
        ("कल सुबह दस बजे मीटिंग है, सबको याद दिला देना।", "Kal subah das baje meeting hai, sabko yaad dila dena."),
        ("मुझे राहुल को इनवॉइस भेजना है।", "Mujhe Rahul ko invoice bhejna hai."),
        ("आज का काम पूरा हो गया, अब घर जा रहा हूँ।", "Aaj ka kaam poora ho gaya, ab ghar ja raha hoon."),
    ];
    /// Hindi on the call, with English words mixed in the way people talk
    const HC: [(&str, &str); 4] = [
        ("मैं कल मीटिंग में बताऊँगा कि डेक रेडी है।", "Main kal meeting mein bataunga ki deck ready hai."),
        ("क्लाइंट ने प्राइसिंग पर फीडबैक दिया है, हमें बजट थोड़ा कम करना होगा।", "Client ne pricing par feedback diya hai, hume budget thoda kam karna hoga."),
        ("ठीक है, मैं शाम तक रिपोर्ट भेज दूँगी।", "Theek hai, main shaam tak report bhej dungi."),
        ("मैं आपसे बात कर रही थी, लेकिन कॉल कट गया।", "Main aapse baat kar rahi thi, lekin call cut gaya."),
    ];
    /// your Hinglish lines, read in Roman letters by the Indian English voice
    const R: [&str; 3] = [
        "Haan, main kal tak presentation bhej dunga, tension mat lo.",
        "Yaar, client ka feedback abhi tak nahi aaya, kya karein?",
        "Theek hai, Monday ko meeting rakhte hain aur sab final kar lete hain.",
    ];

    /// a third and fourth voice on the call
    const C: [&str; 3] = [
        "From the engineering side, the build is ready for testing.",
        "We found two bugs in the payment flow yesterday.",
        "I can fix both of them before Thursday evening.",
    ];
    /// Hinglish on the call, read in Roman letters by an Indian English voice
    const RC: [&str; 3] = [
        "Haan, lekin client ko pehle demo dikhana padega.",
        "Theek hai, main kal subah sabko update bhej dunga.",
        "Nahi, budget abhi final nahi hua hai, thoda time lagega.",
    ];

    /// Four people on the call and you, English and Hinglish in turn (how the user's meetings go).
    fn mixed_four_speakers() -> Vec<Line> {
        let them_hinglish = |t: &'static str, gap: f64| Line { you: false, voice: "Aman", text: t, gap, hindi: true, reference: "" };
        vec![
            you(Y[0], 0.0),
            them("Samantha", A[0], 0.8),
            them_hinglish(RC[0], 0.9),
            you_hinglish(R[0], 0.9),
            them("Daniel", B[0], 0.8),
            them("Karen", C[0], 0.9),
            them_hinglish(RC[1], 1.0),
            you(Y[1], 0.8),
            them("Karen", C[1], 0.9),
            them("Samantha", A[1], 1.1),
            you_hinglish(R[1], 0.9),
            them_hinglish(RC[2], 0.9),
            them("Daniel", B[1], 1.0),
            them("Karen", C[2], 0.9),
            you(Y[5], 0.8),
        ]
    }

    /// People think aloud: a short opener, a breath, then the sentence; and long turns of several
    /// sentences with only a breath between them (real meetings: half the clips were under 3 s,
    /// and anything past 8 s was cut wherever the limit fell).
    fn fragments_and_long_turns() -> Vec<Line> {
        vec![
            you("Okay, so.", 0.0),
            you(Y[0], 0.85),
            you(Y[1], 0.4),
            you(Y[2], 0.35),
            them("Samantha", "Right.", 0.9),
            them("Samantha", A[0], 0.85),
            them("Samantha", A[1], 0.4),
            them("Samantha", A[2], 0.35),
            them("Samantha", A[3], 0.4),
            you("Yeah, sure.", 0.9),
            you(Y[3], 0.85),
            them("Daniel", B[0], 1.0),
            them("Daniel", B[1], 0.35),
            them("Daniel", B[2], 0.4),
            them("Daniel", B[3], 0.35),
            you(Y[4], 0.9),
            you(Y[5], 0.4),
        ]
    }

    /// The reported bug: three English turns on each track first (the old pipeline then locked both
    /// tracks to English), then Hindi on both tracks.
    fn hindi_after_english() -> Vec<Line> {
        vec![
            you(Y[0], 0.0),
            them("Samantha", A[0], 0.8),
            you(Y[1], 0.9),
            them("Daniel", B[0], 0.8),
            you(Y[2], 0.9),
            them("Samantha", A[1], 0.8),
            them_hi(HC[0].0, HC[0].1, 1.0),
            you_hi(H[0].0, H[0].1, 0.9),
            them_hi(HC[1].0, HC[1].1, 0.9),
            you_hi(H[1].0, H[1].1, 0.9),
            them_hi(HC[3].0, HC[3].1, 0.9),
            you_hi(H[2].0, H[2].1, 0.9),
        ]
    }

    /// A Hinglish meeting: you in Romanized Hinglish, Hindi with English words on the call, one
    /// English turn.
    fn hinglish_meeting() -> Vec<Line> {
        vec![
            you_hinglish(R[0], 0.0),
            them_hi(HC[0].0, HC[0].1, 0.9),
            you_hinglish(R[1], 0.9),
            them_hi(HC[1].0, HC[1].1, 0.9),
            them("Samantha", A[2], 1.0),
            you_hinglish(R[2], 0.9),
            them_hi(HC[2].0, HC[2].1, 0.9),
        ]
    }

    fn alternating() -> Vec<Line> {
        vec![
            you(Y[0], 0.0),
            them("Samantha", A[0], 0.8),
            you(Y[1], 0.9),
            them("Daniel", B[0], 0.8),
            them("Samantha", A[1], 1.2),
            you(Y[2], 0.7),
            them("Daniel", B[1], 1.0),
            them("Samantha", A[2], 1.3),
            you(Y[3], 0.8),
        ]
    }

    struct Case {
        name: &'static str,
        lines: Vec<Line>,
        mix: Mix,
        opts: SimOpts,
        tail: f64,
    }

    fn cases() -> Vec<Case> {
        let headphones = Mix { noise: 0.001, ..Default::default() };
        let speakers = |g: f32| Mix { echo: Some((g, 45)), noise: 0.002, ..Default::default() };
        vec![
            Case { name: "only_you", lines: Y[..4].iter().enumerate().map(|(i, t)| you(t, if i == 0 { 0.0 } else { 1.5 })).collect(), mix: headphones.clone(), opts: SimOpts::default(), tail: 2.0 },
            Case { name: "only_you_mic_only", lines: Y[..3].iter().map(|t| you(t, 1.5)).collect(), mix: Mix { mic_only: true, noise: 0.001, ..Default::default() }, opts: SimOpts::default(), tail: 2.0 },
            Case {
                name: "only_call",
                lines: vec![them("Samantha", A[0], 0.0), them("Samantha", A[1], 1.2), them("Daniel", B[0], 1.0), them("Daniel", B[1], 1.2)],
                mix: headphones.clone(),
                opts: SimOpts::default(),
                tail: 2.0,
            },
            Case { name: "alternating_headphones", lines: alternating(), mix: headphones.clone(), opts: SimOpts::default(), tail: 2.0 },
            Case { name: "echo_-10dB", lines: alternating(), mix: speakers(-10.0), opts: SimOpts::default(), tail: 2.0 },
            Case { name: "echo_-20dB", lines: alternating(), mix: speakers(-20.0), opts: SimOpts::default(), tail: 2.0 },
            Case {
                name: "overlap_echo_-20dB",
                lines: vec![
                    them("Samantha", A[1], 0.0),
                    you(Y[1], -1.5), // you start talking 1.5 s before she finishes
                    them("Daniel", B[2], 0.8),
                    you(Y[2], -2.0),
                    them("Samantha", A[3], 1.0),
                ],
                mix: speakers(-20.0),
                opts: SimOpts::default(),
                tail: 2.0,
            },
            Case { name: "your_voice_played_back_in_call", lines: alternating(), mix: Mix { playback: Some((-6.0, 180)), noise: 0.001, ..Default::default() }, opts: SimOpts::default(), tail: 2.0 },
            Case {
                name: "silence_gaps",
                lines: vec![you(Y[0], 0.0), them("Samantha", A[0], 20.0), you(Y[1], 15.0), them("Daniel", B[0], 25.0)],
                mix: speakers(-20.0),
                opts: SimOpts::default(),
                tail: 6.0,
            },
            Case {
                name: "hindi_you_english_call",
                lines: vec![you_hi(H[0].0, H[0].1, 0.0), them("Samantha", A[0], 0.9), you_hi(H[1].0, H[1].1, 0.9), them("Daniel", B[0], 0.9), you_hi(H[2].0, H[2].1, 0.9)],
                mix: headphones.clone(),
                opts: SimOpts::default(),
                tail: 2.0,
            },
            Case { name: "hindi_after_english", lines: hindi_after_english(), mix: headphones.clone(), opts: SimOpts::default(), tail: 2.0 },
            Case { name: "hindi_after_english_echo_-20dB", lines: hindi_after_english(), mix: speakers(-20.0), opts: SimOpts::default(), tail: 2.0 },
            Case { name: "hinglish_meeting", lines: hinglish_meeting(), mix: headphones.clone(), opts: SimOpts::default(), tail: 2.0 },
            Case { name: "stalled_loop_9s_drains_echo_-10dB", lines: alternating(), mix: speakers(-10.0), opts: SimOpts { drain_slices: 30, ..Default::default() }, tail: 2.0 },
            Case { name: "mixed_4_speakers_headphones", lines: mixed_four_speakers(), mix: headphones.clone(), opts: SimOpts::default(), tail: 2.0 },
            Case { name: "mixed_4_speakers_echo_-15dB", lines: mixed_four_speakers(), mix: speakers(-15.0), opts: SimOpts::default(), tail: 2.0 },
            Case {
                name: "overlaps_3_speakers_echo_-15dB",
                lines: vec![
                    them("Samantha", A[0], 0.0),
                    you(Y[1], -1.2),
                    them("Daniel", B[0], 0.7),
                    them("Karen", C[0], -0.8), // two people on the call at once
                    you_hinglish(R[2], 0.8),
                    them("Samantha", A[2], -1.5),
                    them("Karen", C[2], 0.9),
                    you(Y[3], -1.0),
                ],
                mix: speakers(-15.0),
                opts: SimOpts::default(),
                tail: 2.0,
            },
            Case { name: "quiet_mic_-35dBFS_headphones", lines: mixed_four_speakers(), mix: Mix { noise: 0.0008, you_dbfs: Some(-35.0), ..Default::default() }, opts: SimOpts::default(), tail: 2.0 },
            Case { name: "quiet_mic_-35dBFS_echo_-20dB", lines: alternating(), mix: Mix { echo: Some((-20.0, 45)), noise: 0.0008, you_dbfs: Some(-35.0), ..Default::default() }, opts: SimOpts::default(), tail: 2.0 },
            Case { name: "fragments_and_long_turns", lines: fragments_and_long_turns(), mix: headphones.clone(), opts: SimOpts::default(), tail: 2.0 },
        ]
    }

    /// Minutes of talk shaped like the user's real meetings (their log: clips of 3.8 s on average,
    /// half under 3 s): turns of one to four sentences with only a breath between them, one-word
    /// openers before a turn, English and Hinglish, three people on the call, the odd long pause.
    fn realistic_lines(target: f64, clips: &mut Clips) -> Vec<Line> {
        const OPEN_EN: [&str; 4] = ["Okay, so.", "Right.", "Yeah, sure.", "Well."];
        let breath = [0.35, 0.5, 0.4, 0.65, 0.3, 0.9];
        let mut out: Vec<Line> = vec![];
        let mut t = 0.0;
        let mut k = 0usize;
        while t < target {
            let who = k % 5;
            let between = [0.9, 1.2, 0.8, 1.5, 1.0][k % 5] + if k % 17 == 16 { 9.0 } else { 0.0 };
            let n = [2, 1, 3, 2, 4, 1, 2][k % 7];
            let mut turn: Vec<Line> = vec![];
            let mk = |i: usize, gap: f64| -> Line {
                let j = k / 5 + i;
                match who {
                    0 => you(Y[j % Y.len()], gap),
                    1 => them("Samantha", A[j % A.len()], gap),
                    2 => you_hinglish(R[j % R.len()], gap),
                    3 => them("Daniel", B[j % B.len()], gap),
                    _ => them_hi(HC[j % HC.len()].0, HC[j % HC.len()].1, gap),
                }
            };
            // every third English turn opens with a word and a breath
            if k % 3 == 0 && (who == 0 || who == 1 || who == 3) {
                let o = OPEN_EN[(k / 3) % OPEN_EN.len()];
                turn.push(match who {
                    0 => you(o, between),
                    1 => them("Samantha", o, between),
                    _ => them("Daniel", o, between),
                });
            }
            for i in 0..n {
                let gap = if turn.is_empty() { between } else if i == 0 { 0.85 } else { breath[(k + i) % breath.len()] };
                turn.push(mk(i, gap));
            }
            for l in turn {
                t += l.gap + clips.get(l.voice, l.text).len() as f64 / RATE;
                out.push(l);
            }
            k += 1;
        }
        out
    }

    /// ~20 minutes of alternating turns, with the odd long pause, laptop speakers at -20 dB.
    fn long_lines(target: f64, clips: &mut Clips) -> Vec<Line> {
        let mut out = vec![];
        let mut t = 0.0;
        let mut k = 0usize;
        while t < target {
            let gap = [0.8, 1.1, 0.9, 1.6, 0.7, 2.4][k % 6] + if k % 23 == 22 { 12.0 } else { 0.0 };
            let l = match k % 6 {
                0 => you(Y[(k / 6) % Y.len()], gap),
                1 => them("Samantha", A[(k / 6) % A.len()], gap),
                2 => them("Daniel", B[(k / 6) % B.len()], gap),
                3 => you_hinglish(R[(k / 6) % R.len()], gap),
                4 => them("Karen", C[(k / 6) % C.len()], gap),
                _ => them_hi(HC[(k / 6) % HC.len()].0, HC[(k / 6) % HC.len()].1, gap),
            };
            t += gap + clips.get(l.voice, l.text).len() as f64 / RATE;
            out.push(l);
            k += 1;
        }
        out
    }

    /// One engine for every scenario: the models load once (a load inside a scenario would count
    /// as seconds of live lag on its first clips).
    type Engine = (SimStt, Option<Arc<Embedder>>);

    fn warm_engine(clips: &mut Clips) -> Engine {
        let (mut stt, emb) = engine().expect("speech model");
        // one English and one Hindi clip: the routed model and the Hinglish model are in memory
        for (voice, text) in [("Samantha", A[0]), ("Lekha", H[1].0)] {
            let a = clips.get(voice, text);
            let _ = stt.transcribe(&a, "", &meetpipe::LangReq { fixed: None, hint: None, hindi: stt::HindiScript::Hinglish, preview: false });
        }
        (stt, emb)
    }

    fn run_case(name: &str, lines: &[Line], m: &Mix, o: &SimOpts, tail: f64, clips: &mut Clips, eng: &mut Engine) -> (serde_json::Value, Eval, SimOut) {
        let (mic, call, placed) = mix(clips, lines, m, 1.0, tail);
        let call = if m.mic_only { None } else { Some(call.as_slice()) };
        let r = simulate(&mut eng.0, eng.1.clone(), &mic, call, o);
        let ev = evaluate(&placed, &r.transcript);
        let lang = score_languages(&placed, &r.transcript);
        let lines_out: Vec<String> = r.transcript.iter().take(40).map(|s| format!("[{:6.1}] {}: {}", s.t, s.speaker.clone().unwrap_or_default(), s.text)).collect();
        let ms_per_clip = r.stats.stt_ms as f64 / r.stats.stt_calls.max(1) as f64;
        let mut v = json!({ "name": name, "eval": ev, "lang": lang, "stats": r.stats, "removed": r.removed, "wallSecs": r.wall_secs, "audioSecs": r.audio_secs,
            "rtf": r.wall_secs / r.audio_secs.max(1.0), "msPerClip": ms_per_clip, "clipSecs": r.clip_secs, "paragraphs": r.paragraphs, "drainSecs": r.drain_secs, "transcript": lines_out });
        let live_wer = track_wer(&placed, &r.transcript);
        v["trackWer"] = json!(live_wer);
        eprintln!("   whole-track WER {:.3} ({} errors / {} words; English {:.3}, Hindi {:.3})", live_wer.wer, live_wer.errors, live_wer.words, live_wer.english_wer, live_wer.hindi_wer);
        if let (Some(t2), Some(rep)) = (&r.refined, &r.refine) {
            let (ev2, wer2) = (evaluate(&placed, t2), track_wer(&placed, t2));
            let lines2: Vec<String> = t2.iter().take(40).map(|s| format!("[{:6.1}] {}: {}", s.t, s.speaker.clone().unwrap_or_default(), s.text)).collect();
            v["refine"] = json!({ "report": rep, "secs": r.refine_secs, "eval": ev2, "trackWer": wer2, "lang": score_languages(&placed, t2), "transcript": lines2 });
            eprintln!("   after-meeting pass: {} of {} turns heard again in {:.1}s ({} replaced, {} kept live{}), {} → {} lines | found {}/{} dups {} wrong_side {} | whole-track WER {:.3} → {:.3} (English {:.3} → {:.3}, Hindi {:.3} → {:.3})",
                rep.heard, rep.groups, r.refine_secs, rep.replaced, rep.kept_live, rep.stopped.as_deref().map(|w| format!(", stopped: {w}")).unwrap_or_default(), rep.lines_before, rep.lines_after,
                ev2.found, ev2.lines, ev2.duplicates, ev2.wrong_side, live_wer.wer, wer2.wer, live_wer.english_wer, wer2.english_wer, live_wer.hindi_wer, wer2.hindi_wer);
        }
        eprintln!("{name}: found {}/{} you_lost {} wrong_side {} dups {} extras {} purity {:.2} ts_max {:.2}s wall {:.1}s stt {:.0} ms/clip (max {}) en_wer {:.3}",
            ev.found, ev.lines, ev.you_lost, ev.wrong_side, ev.duplicates, ev.extras, ev.label_purity, ev.ts_err_max, r.wall_secs, ms_per_clip, r.stats.stt_max_ms, lang.english_wer);
        eprintln!("   clips {} of {:.1}s on average | lag avg {:.1}s max {:.1}s | {:.1}s still queued at the end | {} lines → {} paragraphs | speakers {:.2} ({} labels / {} voices)",
            r.stats.stt_calls, r.clip_secs, r.stats.lag_avg_secs, r.stats.lag_max_secs, r.drain_secs, r.transcript.len(), r.paragraphs, ev.speaker_accuracy, ev.speaker_labels, ev.speaker_voices);
        if lang.hindi_lines > 0 {
            eprintln!("   hindi {}: translated {} devanagari {} hinglish {} missing {} | wer {:.3} cer {:.3} | after transliteration wer {:.3} cer {:.3}",
                lang.hindi_lines, lang.translated, lang.devanagari, lang.hinglish, lang.hindi_missing, lang.hindi_wer, lang.hindi_cer, lang.hindi_wer_roman, lang.hindi_cer_roman);
            for (e, g) in &lang.hindi_out {
                eprintln!("     want {e:?}\n     got  {g:?}");
            }
        }
        (v, ev, r)
    }

    /// The after-meeting pass may only make a transcript better: every line still there, on the
    /// right side, nothing doubled, and no more word errors than the live transcript had.
    fn refine_failures(name: &str, v: &serde_json::Value, live: &Eval) -> Vec<String> {
        let r = &v["refine"];
        if r.is_null() {
            return vec![];
        }
        let n = |k: &str| r["eval"][k].as_u64().unwrap_or(0) as usize;
        let (before, after) = (v["trackWer"]["errors"].as_u64().unwrap_or(0), r["trackWer"]["errors"].as_u64().unwrap_or(0));
        let mut out = vec![];
        let mut check = |ok: bool, what: String| {
            if !ok {
                out.push(format!("{name}: after-meeting pass: {what}"));
            }
        };
        check(n("found") >= live.found, format!("{} of {} lines found, {} before it", n("found"), live.lines, live.found));
        check(n("wrongSide") <= live.wrong_side && n("youLost") <= live.you_lost, "lines moved to the wrong side".into());
        check(n("duplicates") <= live.duplicates, format!("{} duplicate lines", n("duplicates")));
        // one word of slack: a re-heard turn may spell a number or a name differently
        check(after <= before + 1, format!("{after} word errors, {before} before it"));
        out
    }

    fn report_path() -> String {
        std::env::var("FLO_SIM_OUT").unwrap_or_else(|_| "/tmp/flo-meeting-sim.json".into())
    }

    /// Download the Hinglish model (as Settings → Voice would) into the app's models folder:
    /// `cargo test --release --lib fetch_hinglish_model -- --ignored --nocapture`.
    #[test]
    #[ignore = "downloads 1.6 GB"]
    fn fetch_hinglish_model() {
        let models = data_dir().join("models");
        let egress = crate::egress::Egress::new();
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let last = std::cell::Cell::new(0u64);
        rt.block_on(stt::download_model(&egress, &models, "hinglish-apex", |p| {
            if p.received / 100_000_000 != last.get() {
                last.set(p.received / 100_000_000);
                eprintln!("{} / {} MB", p.received / 1_000_000, p.total / 1_000_000);
            }
        }))
        .expect("download");
        assert!(models.join("ggml-hinglish-apex.bin").exists());
    }

    #[test]
    #[ignore = "needs the installed Whisper + voice models and macOS `say`; run with --ignored"]
    fn meeting_sim_scenarios() {
        let tmp = std::env::temp_dir().join(format!("flo-meetsim-{}", std::process::id()));
        let mut clips = Clips::new(&tmp);
        let mut eng = warm_engine(&mut clips);
        // FLO_SIM_ONLY=a,b: only the scenarios whose name contains one of these (in the usual order)
        let only = std::env::var("FLO_SIM_ONLY").ok();
        let wanted = |name: &str| only.as_deref().is_none_or(|o| o.split(',').any(|part| !part.is_empty() && name.contains(part)));
        let mut rows = vec![];
        let mut failures = vec![];
        for c in cases() {
            if !wanted(c.name) {
                continue;
            }
            let (v, ev, r) = run_case(c.name, &c.lines, &c.mix, &c.opts, c.tail, &mut clips, &mut eng);
            let mut check = |ok: bool, what: &str| {
                if !ok {
                    failures.push(format!("{}: {what}", c.name));
                }
            };
            check(ev.you_lost == 0, &format!("{} of your lines lost or mislabelled ({:?})", ev.you_lost, ev.missing));
            check(ev.found == ev.lines, &format!("{} of {} lines missing: {:?}", ev.lines - ev.found, ev.lines, ev.missing));
            check(ev.wrong_side == 0, &format!("{} lines on the wrong side", ev.wrong_side));
            check(ev.duplicates == 0, &format!("{} duplicate lines", ev.duplicates));
            check(ev.order_inversions == 0, &format!("{} ordering inversions", ev.order_inversions));
            check(ev.ts_err_max <= 0.8, &format!("timestamp off by {:.2}s", ev.ts_err_max));
            if c.lines.iter().any(|l| l.hindi) {
                // Hindi is never translated, and comes out in Roman letters (Hinglish, the default)
                let n = |k: &str| v["lang"][k].as_u64().unwrap_or(0);
                check(n("translated") == 0, &format!("{}/{} Hindi lines came out as English translations", n("translated"), n("hindiLines")));
                check(n("hinglish") == n("hindiLines"), &format!("{}/{} Hindi lines in Hinglish ({} Devanagari, {} missing)", n("hinglish"), n("hindiLines"), n("devanagari"), n("hindiMissing")));
                let english_call = c.lines.iter().filter(|l| !l.you && !l.hindi).count();
                let eng = r.transcript.iter().filter(|s| s.speaker.as_deref() != Some(YOU) && s.text.is_ascii() && !crate::hinglish::looks_hinglish(&s.text)).count();
                check(eng >= english_call, &format!("{eng}/{english_call} English call lines in English"));
            }
            if c.lines.iter().any(|l| l.voice == "Daniel") && c.lines.iter().any(|l| l.voice == "Samantha") {
                // two voices must come apart. With three or four, two alike voices may still share
                // a label (Samantha / Karen): reported as `speakerAccuracy`, gated at 2 of 3 lines
                let voices = ev.speaker_voices;
                if voices <= 2 {
                    check(ev.voices_separated && ev.label_purity >= 0.8, &format!("speakers not separated (purity {:.2})", ev.label_purity));
                } else {
                    check(ev.label_purity >= 0.8 && ev.speaker_accuracy >= 0.66, &format!("speakers mixed up (purity {:.2}, attribution {:.2}, {} labels for {voices} voices)", ev.label_purity, ev.speaker_accuracy, ev.speaker_labels));
                }
            }
            failures.extend(refine_failures(c.name, &v, &ev));
            rows.push(v);
            let _ = std::fs::write(report_path(), serde_json::to_string_pretty(&json!({ "scenarios": rows, "failures": failures })).unwrap_or_default());
        }
        if only.is_none() || wanted("realistic_talk") {
            let mins: f64 = std::env::var("FLO_SIM_REAL_MIN").ok().and_then(|v| v.parse().ok()).unwrap_or(10.0);
            let lines = realistic_lines(mins * 60.0, &mut clips);
            let (v, ev, r) = run_case("realistic_talk", &lines, &Mix { echo: Some((-20.0, 45)), noise: 0.002, ..Default::default() }, &SimOpts::default(), 3.0, &mut clips, &mut eng);
            let ratio = ev.found as f64 / ev.lines as f64;
            // one-word openers under 0.6 s with nothing after them may go unheard; sentences may not
            if ratio < 0.95 || ev.you_lost as f64 > ev.you_lines as f64 * 0.05 || ev.duplicates > 2 || ev.wrong_side > 0 || r.wall_secs > r.audio_secs {
                failures.push(format!("realistic_talk: found {:.3}, you_lost {}, dups {}, wrong side {}, wall {:.0}s for {:.0}s audio: {:?}", ratio, ev.you_lost, ev.duplicates, ev.wrong_side, r.wall_secs, r.audio_secs, ev.missing.iter().take(8).collect::<Vec<_>>()));
            }
            failures.extend(refine_failures("realistic_talk", &v, &ev));
            rows.push(v);
            let _ = std::fs::write(report_path(), serde_json::to_string_pretty(&json!({ "scenarios": rows, "failures": failures })).unwrap_or_default());
        }
        if only.is_none() || wanted("long_20min") {
            let mins: f64 = std::env::var("FLO_SIM_LONG_MIN").ok().and_then(|v| v.parse().ok()).unwrap_or(20.0);
            let lines = long_lines(mins * 60.0, &mut clips);
            if std::env::var_os("FLO_SIM_DEBUG").is_some() {
                let (_, _, placed) = mix(&mut clips, &lines, &Mix::default(), 1.0, 3.0);
                for p in &placed {
                    eprintln!("LINE {:7.2}-{:7.2} {} {}", p.start, p.end, p.line.voice, p.line.text);
                }
            }
            let rss0 = rss_mb();
            let (mut v, ev, r) = run_case("long_20min", &lines, &Mix { echo: Some((-20.0, 45)), noise: 0.002, ..Default::default() }, &SimOpts::default(), 3.0, &mut clips, &mut eng);
            let rss1 = rss_mb();
            v["rssMbBefore"] = json!(rss0);
            v["rssMbAfter"] = json!(rss1);
            eprintln!("   memory: {rss0:.0} MB before, {rss1:.0} MB after ({:.0} min of meeting, after-meeting pass included)", r.audio_secs / 60.0);
            let ratio = ev.found as f64 / ev.lines as f64;
            if ratio < 0.97 || ev.you_lost as f64 > ev.you_lines as f64 * 0.03 || ev.duplicates > 2 || ev.order_inversions > 0 || r.wall_secs > r.audio_secs {
                failures.push(format!("long_20min: found {:.3}, you_lost {}, dups {}, inversions {}, wall {:.0}s for {:.0}s audio", ratio, ev.you_lost, ev.duplicates, ev.order_inversions, r.wall_secs, r.audio_secs));
            }
            failures.extend(refine_failures("long_20min", &v, &ev));
            rows.push(v);
        }
        let _ = std::fs::remove_dir_all(&tmp);
        let _ = std::fs::write(report_path(), serde_json::to_string_pretty(&json!({ "scenarios": rows, "failures": failures })).unwrap_or_default());
        if std::env::var("FLO_SIM_SEG").is_ok_and(|v| v == "legacy") {
            // the "before" run is a measurement, not a gate
            eprintln!("legacy sentence policy, {} check(s) failed:\n{}", failures.len(), failures.join("\n"));
            return;
        }
        assert!(failures.is_empty(), "meeting sim failures:\n{}", failures.join("\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluation_counts_lost_duplicate_and_mislabelled_lines() {
        let placed = vec![
            Placed { line: you("I can send the updated deck by Friday", 0.0), start: 1.0, end: 3.5 },
            Placed { line: them("Samantha", "Our conversion rate went up by twelve percent", 0.0), start: 4.0, end: 6.5 },
            Placed { line: them("Daniel", "Let's keep the budget under fifty thousand", 0.0), start: 7.0, end: 9.5 },
        ];
        let seg = |t: f64, who: &str, text: &str| MeetingSegment { t, text: text.into(), speaker: Some(who.into()) };
        let tr = vec![
            seg(1.1, "You", "I can send the updated deck by Friday."),
            seg(4.1, "Speaker 1", "Our conversion rate went up by 12 percent."),
            seg(4.2, "You", "Our conversion rate went up by twelve percent"), // echo copy
            seg(7.1, "You", "Let's keep the budget under fifty thousand."), // wrong side
        ];
        let e = evaluate(&placed, &tr);
        assert_eq!((e.found, e.you_found, e.you_lost), (3, 1, 0));
        // the closer copy wins Samantha's line, the other one counts as a duplicate
        assert_eq!(e.duplicates, 1, "{e:?}");
        assert_eq!(e.wrong_side, 2, "{e:?}");
        let e = evaluate(&placed[..1], &[]);
        assert_eq!((e.found, e.you_lost, e.missing.len()), (0, 1, 1));
    }

    #[test]
    fn hindi_lines_are_scored_in_roman_letters_and_translations_are_counted() {
        let placed = vec![
            Placed { line: you_hi("मुझे राहुल को इनवॉइस भेजना है।", "Mujhe Rahul ko invoice bhejna hai.", 0.0), start: 1.0, end: 3.5 },
            Placed { line: them_hi("मैं आपसे बात कर रही थी।", "Main aapse baat kar rahi thi.", 0.0), start: 4.0, end: 6.5 },
            Placed { line: you_hinglish("Haan, main kal tak deck bhej dunga.", 0.0), start: 7.0, end: 9.5 },
            Placed { line: them("Samantha", "Tuesday works for me.", 0.0), start: 10.0, end: 12.0 },
        ];
        let seg = |t: f64, who: &str, text: &str| MeetingSegment { t, text: text.into(), speaker: Some(who.into()) };
        let tr = vec![
            seg(1.1, "You", "Mujhe Rahul ko invoice bhejna hai."),
            seg(4.1, "Speaker 1", "I was talking to you."),
            seg(7.1, "You", "हाँ, मैं कल तक डेक भेज दूँगा।"),
            seg(10.1, "Speaker 2", "Tuesday works for me."),
        ];
        let l = score_languages(&placed, &tr);
        assert_eq!((l.hindi_lines, l.hinglish, l.translated, l.devanagari, l.hindi_missing), (3, 1, 1, 1, 0));
        assert_eq!((l.english_lines, l.english_wer), (1, 0.0));
        // the Devanagari line is right once transliterated; the translation stays wrong
        assert!(l.hindi_wer_roman < l.hindi_wer, "{l:?}");
        // a Devanagari line still counts as found (its script is judged here, not in `evaluate`)
        assert_eq!(evaluate(&placed, &tr).found, 3);
    }

    #[test]
    fn whole_track_wer_ignores_line_breaks_and_splits_errors_by_language() {
        let lines = [you("Send the deck by Friday evening.", 0.0), them_hi("मैं कल भेज दूंगा", "main kal bhej dunga", 1.0), you("Thanks a lot.", 1.0)];
        let placed: Vec<Placed> = lines.iter().enumerate().map(|(i, l)| Placed { line: l.clone(), start: i as f64 * 5.0, end: i as f64 * 5.0 + 3.0 }).collect();
        let seg = |t: f64, who: &str, text: &str| MeetingSegment { t, text: text.into(), speaker: Some(who.into()) };
        // the same words in one segment or three: no errors either way
        let one = vec![seg(0.0, YOU, "Send the deck by Friday evening. Thanks a lot."), seg(5.0, "Speaker 1", "Main kal bhej doonga.")];
        let three = vec![seg(0.0, YOU, "Send the deck"), seg(1.5, YOU, "by Friday evening."), seg(5.0, "Speaker 1", "मैं कल भेज दूंगा"), seg(10.0, YOU, "Thanks a lot.")];
        for t in [&one, &three] {
            let w = track_wer(&placed, t);
            assert_eq!((w.words, w.errors, w.english_words, w.hindi_words), (13, 0, 9, 4), "{w:?}");
        }
        // one English word wrong, one Hindi word missing, one extra word after the Hindi line
        let bad = vec![seg(0.0, YOU, "Send the desk by Friday evening. Thanks a lot."), seg(5.0, "Speaker 1", "Main kal dunga okay")];
        let w = track_wer(&placed, &bad);
        assert_eq!(w.errors, 3, "{w:?}");
        assert!((w.english_wer - 1.0 / 9.0).abs() < 1e-9 && (w.hindi_wer - 2.0 / 4.0).abs() < 1e-9, "{w:?}");
        // a side with nothing shown: every word is an error
        assert_eq!(track_wer(&placed, &[]).errors, 13);
    }

    #[test]
    fn a_garbled_voice_rendering_is_not_the_one_the_meeting_is_spoken_with() {
        let (good, bad) = (vec![0.1f32; 400], vec![0.2f32; 520]);
        // garbled first, then the usual one twice: the usual one, and nothing more is rendered
        let mut asked = 0;
        let got = pick_rendering([bad.clone(), good.clone(), good.clone(), bad.clone()].into_iter().inspect(|_| asked += 1));
        assert_eq!((got.len(), asked), (400, 3));
        // a steady voice is rendered twice
        let mut asked = 0;
        assert_eq!(pick_rendering(std::iter::repeat_n(good.clone(), 5).inspect(|_| asked += 1)).len(), 400);
        assert_eq!(asked, 2);
        // never the same twice: the shortest; a voice that isn't installed gives nothing
        assert_eq!(pick_rendering([vec![0.0; 500], vec![0.0; 430], vec![0.0; 470]].into_iter()).len(), 430);
        assert!(pick_rendering([vec![], vec![]].into_iter()).is_empty());
    }

    #[test]
    fn mixing_places_lines_and_echo() {
        let mut clips = Clips { dir: std::env::temp_dir(), cache: Default::default() };
        clips.cache.insert(("Rishi".into(), "a".into()), vec![0.5; 16_000]);
        clips.cache.insert(("Samantha".into(), "b".into()), vec![0.5; 16_000]);
        let (mic, call, placed) = mix(&mut clips, &[you("a", 0.0), them("Samantha", "b", 1.0)], &Mix { echo: Some((-20.0, 50)), ..Default::default() }, 1.0, 1.0);
        assert_eq!(placed[0].start, 1.0);
        assert_eq!(placed[1].start, 3.0);
        assert_eq!(mic.len(), call.len());
        // the call line leaks into the mic 50 ms later at -20 dB
        assert!((mic[(3.1 * RATE) as usize] - 0.05).abs() < 0.03);
        assert_eq!(mic[(3.02 * RATE) as usize], 0.0);
        assert_eq!(call[(1.5 * RATE) as usize], 0.0);
    }
}
