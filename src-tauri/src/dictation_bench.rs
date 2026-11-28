//! Dictation / assistant accuracy harness: recorded clips through the Flo key's own pipeline
//! (`dictation::on_slice` while "talking" in 300 ms slices, `LocalWhisper::dictate` for each
//! sentence and the tail, `final_transcript`, `local_cleanup`) under the conditions a real
//! microphone produces, scored by word error rate per scenario, language and config.
//!
//! python3 scripts/dictation-bench-clips.py /tmp/flo-dictation-clips
//! FLO_DICT_MANIFEST=/tmp/flo-dictation-clips/manifest.json \
//!   FLO_DICT_CONFIGS='model=small-q5_1,auto=en|hi|gu;model=large-v3-turbo-q5_0,auto=en|hi' \
//!   cargo test --release --lib dictation_bench -- --ignored --nocapture
//!
//! Config keys (`;` between configs, `,` between keys): model (id in the models folder or a path),
//! lang (auto | en | hi | hi-en | fixed = each clip in its own language), auto (languages Auto
//! picks from, `|`-separated), prompt (1 = the dictionary words below as the speech model's
//! prompt), norm (0 = no input gain normalization), beam (beam size; 0/1 = greedy), hindi
//! (hinglish | devanagari | english: `dictation_hindi`, how Hindi speech is typed), plan (classic =
//! the pipeline before the one-decode English + Hindi path, for before/after numbers), vad (0 =
//! without the voice-activity model that drops recordings with no voice in them).
//! FLO_DICT_SCENARIOS=clean,quiet,… limits the scenarios; FLO_DICT_ONLY=prefix limits the clips;
//! FLO_DICT_OUT=report.json writes every row; FLO_DICT_DEBUG=1 prints the sentences decoded while
//! talking and the language detector's scores; FLO_DICT_DIRECT=1 decodes each recording in one
//! piece (no streaming), to tell decoder errors from segmentation ones; FLO_DICT_ORDER=alternate
//! runs English and Hindi clips in turn (every clip follows one in the other language).
//!
//! Scenarios: clean (key pressed 0.25 s early, released 0.4 s late), quiet (-30 dB), silence (1.5 s
//! before, 2 s after), onset (the first 200 ms of speech lost to a late start), noisy (room noise
//! 10 dB under the voice), quiet40 / quiet45 (speech at -40 / -45 dBFS, the levels real users'
//! microphones deliver). All sit on a -65 dBFS room floor, like a real microphone.
//!
//! Hindi / Hinglish clips are also scored against their Roman-letter reference ("roman" in the
//! manifest, `hinglish::wer` / `cer` with spelling folds) and counted as "translated" when typed
//! as English; the summary has the translation rate, Hinglish WER/CER, English WER, latency and
//! the number of decodes per clip. Each config also gets recordings without any speech (room
//! noise, a fan, typing, a hum): whatever is typed for those is a hallucination.
use super::*;
use crate::livetx::Segmenter;
use crate::stt::bench::{formatted_wer, read_wav, wer};
use crate::stt::{self, LocalWhisper};
use serde_json::{json, Value};
use std::path::PathBuf;

/// The words a user would have in their dictionary for these clips.
const VOCAB: &[&str] = &["Flo", "Priya", "Rahul", "Taj", "Slack"];

#[derive(Debug, Clone)]
struct Config {
    name: String,
    model: PathBuf,
    lang: String,
    auto: Vec<String>,
    prompt: bool,
    norm: bool,
    beam: u32,
    hindi: stt::HindiScript,
    classic: bool,
    vad: bool,
}

fn parse_config(spec: &str, models: &std::path::Path) -> Config {
    let mut c = Config { name: spec.to_string(), model: PathBuf::new(), lang: "auto".into(), auto: vec!["en".into(), "hi".into(), "gu".into()], prompt: false, norm: true, beam: 0, hindi: stt::HindiScript::Hinglish, classic: false, vad: true };
    let mut model = "small-q5_1".to_string();
    for kv in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        match k {
            "model" => model = v.to_string(),
            "lang" => c.lang = v.to_string(),
            "auto" => c.auto = v.split('|').map(String::from).collect(),
            "prompt" => c.prompt = v != "0",
            "norm" => c.norm = v != "0",
            "beam" => c.beam = v.parse().unwrap_or(0),
            "hindi" => c.hindi = stt::HindiScript::from_setting(v),
            "plan" => c.classic = v == "classic",
            "vad" => c.vad = v != "0",
            _ => panic!("unknown config key {k}"),
        }
    }
    c.model = stt::model_path(models, &model).unwrap_or_else(|| PathBuf::from(&model));
    c
}

/// Deterministic noise (xorshift), low-passed so it sounds like a fan / room rather than hiss.
fn room_noise(n: usize, rms_target: f32, seed: u32) -> Vec<f32> {
    let mut x = seed.max(1);
    let mut y = 0.0f32;
    let raw: Vec<f32> = (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let w = (x as f32 / u32::MAX as f32) * 2.0 - 1.0;
            y = y * 0.85 + w * 0.15;
            y
        })
        .collect();
    let r = audio::rms(&raw).max(1e-9);
    raw.iter().map(|v| v * rms_target / r).collect()
}

fn db(x: f32) -> f32 {
    10f32.powf(x / 20.0)
}

/// Level of the speech itself (RMS of the louder 20 ms frames), not diluted by pauses.
fn speech_rms(s: &[f32]) -> f32 {
    let mut e: Vec<f32> = s.chunks(320).map(audio::rms).collect();
    e.sort_by(|a, b| b.total_cmp(a));
    let top = &e[..(e.len() / 2).max(1)];
    (top.iter().map(|v| v * v).sum::<f32>() / top.len() as f32).sqrt()
}

fn mix(a: &[f32], b: &[f32]) -> Vec<f32> {
    (0..a.len().max(b.len())).map(|i| a.get(i).copied().unwrap_or(0.0) + b.get(i).copied().unwrap_or(0.0)).collect()
}

/// What the microphone hands over when the key is held around `clip` (16 kHz).
fn scenario(name: &str, clip: &[f32]) -> Vec<f32> {
    const SR: usize = 16_000;
    // a real microphone is never digital zero: a -65 dBFS room floor under everything
    let floor = |n: usize, seed: u32| room_noise(n, db(-65.0), seed);
    let wrap = |speech: &[f32], lead: f32, trail: f32| {
        let mut v = floor((lead * SR as f32) as usize, 7);
        v.extend_from_slice(speech);
        v.extend(vec![0.0; (trail * SR as f32) as usize]);
        mix(&v, &floor(v.len(), 11))
    };
    match name {
        // key pressed a moment before speaking, released a moment after
        "clean" => wrap(clip, 0.25, 0.4),
        // speaking softly / far from the mic: 30 dB quieter, same room floor
        "quiet" => wrap(&clip.iter().map(|v| v * db(-30.0)).collect::<Vec<_>>(), 0.25, 0.4),
        // the speech levels real microphones deliver (-39..-45 dBFS in users' logs)
        "quiet40" | "quiet45" => {
            let target = if name == "quiet40" { -40.0 } else { -45.0 };
            let k = db(target) / speech_rms(clip).max(1e-9);
            wrap(&clip.iter().map(|v| v * k).collect::<Vec<_>>(), 0.25, 0.4)
        }
        // a long hold: 1.5 s before the first word, 2 s after the last
        "silence" => wrap(clip, 1.5, 2.0),
        // the first word started as the key went down: the first 200 ms of speech never arrive
        "onset" => {
            let first = clip.chunks(320).position(|c| audio::rms(c) > 0.01).unwrap_or(0) * 320;
            wrap(&clip[(first + SR / 5).min(clip.len())..], 0.0, 0.4)
        }
        // a fan / café at 10 dB below the voice
        "noisy" => {
            let v = wrap(clip, 0.25, 0.4);
            let n = room_noise(v.len(), speech_rms(clip) * db(-10.0), 23);
            mix(&v, &n)
        }
        _ => panic!("unknown scenario {name}"),
    }
}

/// Recordings with sound but no speech, as a held key in a quiet or noisy room delivers them.
fn no_speech() -> Vec<(&'static str, Vec<f32>)> {
    const SR: usize = 16_000;
    let floor = |secs: f32| room_noise((secs * SR as f32) as usize, db(-65.0), 5);
    // short broadband bursts: typing next to the microphone
    let mut typing = floor(4.0);
    for k in 0..14 {
        let at = SR / 4 + k * (SR / 4);
        for (i, v) in room_noise(SR / 100, db(-22.0), 31 + k as u32).into_iter().enumerate() {
            typing[at + i] += v * (1.0 - i as f32 / (SR / 100) as f32);
        }
    }
    // a breath / a bump: half a second of louder noise in the middle
    let mut bump = floor(3.0);
    for (i, v) in room_noise(SR / 2, db(-30.0), 41).into_iter().enumerate() {
        bump[SR + i] += v;
    }
    let hum: Vec<f32> = (0..SR * 3).map(|i| (i as f32 * 2.0 * std::f32::consts::PI * 120.0 / SR as f32).sin() * db(-38.0)).collect();
    vec![
        ("room", floor(3.0)),
        ("fan45", mix(&floor(4.0), &room_noise(SR * 4, db(-45.0), 17))),
        ("fan35", mix(&floor(4.0), &room_noise(SR * 4, db(-35.0), 19))),
        ("fan25", mix(&floor(4.0), &room_noise(SR * 4, db(-25.0), 29))),
        ("typing", typing),
        ("bump", bump),
        ("hum", mix(&floor(3.0), &hum)),
    ]
}

/// What a dictation produces from `mic`: the same steps as `session::finish`. Returns the text,
/// the decode time spent after the key was released (the wait the user sees) and the total.
fn run_pipeline(w: &LocalWhisper, c: &Config, mic: &[f32], lang: &str) -> (String, u128, u128) {
    let vocab: Vec<String> = if c.prompt { VOCAB.iter().rev().map(|s| s.to_string()).collect() } else { vec![] };
    let mut seg = Segmenter::default();
    let mut pending = vec![];
    let mut committed: Vec<String> = vec![];
    let mut context = String::new();
    let slice = (crate::livetx::SLICE_MS as usize) * 16;
    let t_all = std::time::Instant::now();
    if std::env::var_os("FLO_DICT_DIRECT").is_some() {
        // one decode of the whole recording, no streaming (to tell decoder errors from segmentation)
        let t = w.dictate_as(&c.model, mic, lang, &stt_prompt(&vocab, ""), c.hindi).map(|h| h.text).unwrap_or_default();
        let ms = t_all.elapsed().as_millis();
        return (local_cleanup(&t, &[]), ms, ms);
    }
    let mut rest: &[f32] = &[];
    for ch in mic.chunks(slice) {
        if ch.len() < slice {
            rest = ch;
            break;
        }
        if let Some(a) = on_slice(&mut seg, &mut pending, ch) {
            let secs = a.len() as f32 / 16_000.0;
            if let Ok(t) = w.dictate_as(&c.model, &a, lang, &stt_prompt(&vocab, &context), c.hindi).map(|h| h.text) {
                if keep_chunk(&t, secs) {
                    context = crate::text::truncate_chars(&t, 200);
                    committed.push(t.trim().to_string());
                }
            }
        }
    }
    let mut samples = std::mem::take(&mut pending);
    samples.extend_from_slice(rest);
    let tail_voiced = audio::voiced_ms(&samples);
    if committed.is_empty() && tail_voiced < MIN_TAIL_VOICED_MS {
        return (String::new(), 0, t_all.elapsed().as_millis()); // "I didn't hear anything"
    }
    let secs = samples.len() as f32 / 16_000.0;
    let t_tail = std::time::Instant::now();
    let tail = if tail_voiced >= MIN_TAIL_VOICED_MS {
        let ctx = committed.last().map(|c| crate::text::truncate_chars(c, 200)).unwrap_or_default();
        w.dictate_as(&c.model, &samples, lang, &stt_prompt(&vocab, &ctx), c.hindi).map(|h| h.text).unwrap_or_default()
    } else {
        String::new()
    };
    let tail_ms = t_tail.elapsed().as_millis();
    if std::env::var_os("FLO_DICT_DEBUG").is_some() {
        eprintln!("   committed {committed:?} tail {:.1}s {tail:?}", samples.len() as f32 / 16_000.0);
    }
    let raw = final_transcript(committed, tail, secs).unwrap_or_default();
    (local_cleanup(&raw, &[]), tail_ms, t_all.elapsed().as_millis())
}

/// Spoken-number and spelling variants Whisper flips between, so WER counts words, not formatting.
fn canon(s: &str) -> String {
    const NUM: &[&str] = &["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven", "twelve"];
    let s = s.replace('%', " percent").replace("to-do", "todo").replace("To-do", "todo").replace("to do", "todo");
    s.split_whitespace()
        .map(|w| {
            let core: String = w.chars().filter(|c| c.is_alphanumeric()).collect();
            match core.parse::<usize>() {
                Ok(n) if n < NUM.len() => NUM[n].to_string(),
                _ => w.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn score(expect: &str, alt: Option<&str>, hyp: &str) -> f32 {
    let a = wer(&canon(expect), &canon(hyp));
    alt.map(|b| a.min(wer(&canon(b), &canon(hyp)))).unwrap_or(a)
}

fn pct(mut v: Vec<u128>, p: usize) -> u128 {
    if v.is_empty() {
        return 0;
    }
    v.sort();
    v[(v.len() * p / 100).min(v.len() - 1)]
}

/// A line typed for Hindi speech that is English: Latin letters without any Hindi word in it.
fn is_translation(text: &str) -> bool {
    !text.trim().is_empty() && !crate::hinglish::has_devanagari(text) && !crate::hinglish::looks_hinglish(text)
}

#[test]
#[ignore]
fn dictation_bench() {
    let Ok(manifest) = std::env::var("FLO_DICT_MANIFEST") else {
        eprintln!("set FLO_DICT_MANIFEST (python3 scripts/dictation-bench-clips.py makes the clips)");
        return;
    };
    let models = crate::meeting_sim::data_dir().join("models");
    let configs: Vec<Config> = std::env::var("FLO_DICT_CONFIGS")
        .unwrap_or_else(|_| "model=small-q5_1".into())
        .split(';')
        .filter(|s| !s.trim().is_empty())
        .map(|s| parse_config(s, &models))
        .collect();
    let scenarios: Vec<String> =
        std::env::var("FLO_DICT_SCENARIOS").unwrap_or_else(|_| "clean,quiet,silence,onset,noisy".into()).split(',').map(String::from).collect();
    let only = std::env::var("FLO_DICT_ONLY").unwrap_or_default();
    let clips: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
    let mut clips: Vec<&Value> = clips.iter().filter(|c| only.is_empty() || c["name"].as_str().unwrap().starts_with(&only)).collect();
    // FLO_DICT_ORDER=alternate: English and Hindi clips in turn, so every clip follows one in the
    // other language (the worst case for anything that starts from the previous clip's language)
    if std::env::var("FLO_DICT_ORDER").as_deref() == Ok("alternate") {
        let (en, other): (Vec<&Value>, Vec<&Value>) = clips.iter().partition(|c| c["lang"] == "en");
        clips = (0..en.len().max(other.len())).flat_map(|i| [en.get(i).copied(), other.get(i).copied()]).flatten().collect();
    }
    let mut rows = vec![];
    let mut summaries = vec![];
    for c in &configs {
        assert!(c.model.exists(), "model {} isn't downloaded", c.model.display());
        let w = LocalWhisper::default();
        *w.auto_langs.lock() = stt::allowed_languages(&c.auto);
        w.set_bench_knobs(c.norm, c.beam);
        w.classic.store(c.classic, std::sync::atomic::Ordering::Relaxed);
        w.no_vad.store(!c.vad, std::sync::atomic::Ordering::Relaxed);
        // both models of the English + Hindi path loaded before the first clip, as key-down does
        for m in stt::warm_targets(&c.model, &c.lang.replace("fixed", "auto"), &stt::allowed_languages(&c.auto), stt::dictation_script(&c.lang, c.hindi), None, stt::models_kept()) {
            w.warm(&m);
        }
        w.warm(&c.model);
        let _ = w.transcribe(&c.model, &vec![0.0; 16_000], "en", ""); // Metal kernels compile on the first decode
        let mut cfg_rows: Vec<Value> = vec![];
        for clip in &clips {
            let name = clip["name"].as_str().unwrap();
            let clang = clip["lang"].as_str().unwrap();
            let expect = clip["text"].as_str().unwrap();
            let alt = clip["alt"].as_str();
            let audio_clip = read_wav(clip["wav"].as_str().unwrap());
            let lang = if c.lang == "fixed" { clang.to_string() } else { c.lang.clone() };
            for sc in &scenarios {
                let mic = scenario(sc, &audio_clip);
                let before = w.decodes.load(std::sync::atomic::Ordering::Relaxed);
                let (text, tail_ms, total_ms) = run_pipeline(&w, c, &mic, &lang);
                let decodes = w.decodes.load(std::sync::atomic::Ordering::Relaxed) - before;
                let e = score(expect, alt, &text);
                // formatting (case + punctuation) as pasted, English only (Indic scripts have none)
                let fmt = if clang == "en" { formatted_wer(expect, &text).min(alt.map(|a| formatted_wer(a, &text)).unwrap_or(f32::MAX)) } else { 0.0 };
                println!("[{}] {name:8} {sc:8} wer {e:.2} tail {tail_ms:4} ms lang {:?} | {text}", c.name, w.detected_lang());
                // Hindi / Hinglish speech: typed as Hinglish, in Devanagari, or translated into English?
                let hindi_speech = clang == "hi" || clang == "hi-en";
                // typed from the English decoder (a translation, or English-sounding gibberish)
                let translated = hindi_speech && is_translation(&text) && w.detected_lang().as_deref() == Some("en");
                let roman = clip["roman"].as_str();
                let (hwer, hcer) = match roman {
                    Some(r) => {
                        let shown = crate::hinglish::to_roman(&text);
                        (crate::hinglish::wer(r, &shown).min(1.0), crate::hinglish::cer(r, &shown).min(1.0))
                    }
                    None => (0.0, 0.0),
                };
                let row = json!({
                    "translated": translated, "devanagari": crate::hinglish::has_devanagari(&text), "hwer": hwer, "hcer": hcer, "roman": roman.is_some(),
                    "config": c.name, "clip": name, "lang": clang, "kind": clip["kind"], "scenario": sc,
                    "secs": (audio_clip.len() as f32 / 1600.0).round() / 10.0, "wer": e, "fmt_wer": fmt, "tail_ms": tail_ms, "total_ms": total_ms,
                    "detected": w.detected_lang(), "empty": text.trim().is_empty(), "text": text, "decodes": decodes,
                });
                cfg_rows.push(row);
            }
        }
        // summary: by scenario, by language group, by kind
        let group = |f: &dyn Fn(&Value) -> bool| -> (f64, usize) {
            let sel: Vec<&Value> = cfg_rows.iter().filter(|r| f(r)).collect();
            let n = sel.len();
            ((sel.iter().map(|r| r["wer"].as_f64().unwrap().min(1.0)).sum::<f64>() / n.max(1) as f64 * 1000.0).round() / 1000.0, n)
        };
        let mut sum = serde_json::Map::new();
        for sc in &scenarios {
            sum.insert(sc.clone(), json!(group(&|r| r["scenario"] == sc.as_str()).0));
        }
        sum.insert("indian_en".into(), json!(group(&|r| r["clip"].as_str().unwrap().trim_start_matches("d_").starts_with("in_en")).0));
        sum.insert("us_en".into(), json!(group(&|r| r["clip"].as_str().unwrap().trim_start_matches("d_").starts_with("us_en")).0));
        sum.insert("hindi".into(), json!(group(&|r| r["lang"] == "hi").0));
        // real-style dictation (numbers, emails, times, names) and formatting as pasted
        sum.insert("real".into(), json!(group(&|r| r["clip"].as_str().unwrap().starts_with("d_")).0));
        let en_clean: Vec<&Value> = cfg_rows.iter().filter(|r| r["lang"] == "en" && r["scenario"] == "clean").collect();
        sum.insert("fmt_en".into(), json!(((en_clean.iter().map(|r| r["fmt_wer"].as_f64().unwrap().min(1.0)).sum::<f64>() / en_clean.len().max(1) as f64) * 1000.0).round() / 1000.0));
        sum.insert("hinglish".into(), json!(group(&|r| r["lang"] == "hi-en").0));
        sum.insert("assistant".into(), json!(group(&|r| r["kind"] == "assistant").0));
        sum.insert("all".into(), json!(group(&|_| true).0));
        // the Hinglish contract: Hindi / Hinglish speech is never typed as an English translation
        let hindi_rows: Vec<&Value> = cfg_rows.iter().filter(|r| r["lang"] == "hi" || r["lang"] == "hi-en").collect();
        let n_hi = hindi_rows.len().max(1) as f64;
        let rate = |k: &str| (hindi_rows.iter().filter(|r| r[k].as_bool().unwrap()).count() as f64 / n_hi * 1000.0).round() / 1000.0;
        sum.insert("translated".into(), json!(rate("translated")));
        sum.insert("translated_n".into(), json!(hindi_rows.iter().filter(|r| r["translated"].as_bool().unwrap()).count()));
        sum.insert("devanagari".into(), json!(rate("devanagari")));
        let roman_rows: Vec<&Value> = hindi_rows.iter().copied().filter(|r| r["roman"].as_bool().unwrap()).collect();
        let mean = |rs: &[&Value], k: &str| ((rs.iter().map(|r| r[k].as_f64().unwrap()).sum::<f64>() / rs.len().max(1) as f64) * 1000.0).round() / 1000.0;
        sum.insert("hinglish_wer".into(), json!(mean(&roman_rows, "hwer")));
        sum.insert("hinglish_cer".into(), json!(mean(&roman_rows, "hcer")));
        let en_rows: Vec<&Value> = cfg_rows.iter().filter(|r| r["lang"] == "en").collect();
        sum.insert("en_wer".into(), json!(mean(&en_rows, "wer")));
        // latency per clip, all scenarios: total (decode while talking + at release) and at release
        for (k, rs) in [("en", &en_rows), ("hi", &hindi_rows)] {
            let total: Vec<u128> = rs.iter().map(|r| r["total_ms"].as_u64().unwrap() as u128).collect();
            let tail: Vec<u128> = rs.iter().map(|r| r["tail_ms"].as_u64().unwrap() as u128).collect();
            sum.insert(format!("{k}_total_ms_p50"), json!(pct(total.clone(), 50)));
            sum.insert(format!("{k}_total_ms_p95"), json!(pct(total, 95)));
            sum.insert(format!("{k}_tail_ms_p50"), json!(pct(tail.clone(), 50)));
            sum.insert(format!("{k}_tail_ms_p95"), json!(pct(tail, 95)));
        }
        sum.insert("empty".into(), json!(cfg_rows.iter().filter(|r| r["empty"].as_bool().unwrap()).count()));
        // decodes per recording (sentences decoded while talking + the tail), and the wait at
        // release for recordings up to 10 s
        let dec: Vec<u64> = cfg_rows.iter().map(|r| r["decodes"].as_u64().unwrap()).collect();
        sum.insert("decodes_mean".into(), json!(((dec.iter().sum::<u64>() as f64 / dec.len().max(1) as f64) * 100.0).round() / 100.0));
        sum.insert("decodes_max".into(), json!(dec.iter().max().copied().unwrap_or(0)));
        let short: Vec<u128> = cfg_rows.iter().filter(|r| r["secs"].as_f64().unwrap() <= 10.0).map(|r| r["tail_ms"].as_u64().unwrap() as u128).collect();
        sum.insert("tail_ms_p50_all".into(), json!(pct(short.clone(), 50)));
        sum.insert("tail_ms_p95_all".into(), json!(pct(short, 95)));
        // recordings without speech: anything typed is a hallucination
        let mut invented = vec![];
        for (name, mic) in no_speech() {
            let (text, _, _) = run_pipeline(&w, c, &mic, &c.lang.replace("fixed", "auto"));
            println!("[{}] {name:10} no speech | {text}", c.name);
            if !text.trim().is_empty() {
                invented.push(json!({ "clip": name, "text": text }));
            }
        }
        sum.insert("hallucinated".into(), json!(format!("{}/{}", invented.len(), no_speech().len())));
        sum.insert("hallucinations".into(), json!(invented));
        let clean: Vec<&Value> = cfg_rows.iter().filter(|r| r["scenario"] == "clean").collect();
        sum.insert("tail_ms_p50".into(), json!(pct(clean.iter().map(|r| r["tail_ms"].as_u64().unwrap() as u128).collect(), 50)));
        // a ~5 s clip, decoded end to end (no streaming head start): the worst case at release
        let five: Vec<u128> = clean.iter().filter(|r| (4.0..=6.5).contains(&r["secs"].as_f64().unwrap())).map(|r| r["total_ms"].as_u64().unwrap() as u128).collect();
        sum.insert("five_sec_total_ms_p50".into(), json!(pct(five, 50)));
        // memory with this model loaded (the process footprint; one config runs at a time)
        sum.insert("ram_mb".into(), json!(crate::stt::bench::footprint_mb().map(|m| m.round()).unwrap_or(0.0)));
        println!("\n== {} ==\n{}", c.name, serde_json::to_string_pretty(&sum).unwrap());
        summaries.push(json!({ "config": c.name, "summary": sum }));
        rows.extend(cfg_rows);
    }
    println!("\nconfig | {} | indian_en | us_en | hindi | hinglish | assistant | real | fmt_en | all | empty | tail p50 ms | 5 s clip p50 ms | RAM MB", scenarios.join(" | "));
    for s in &summaries {
        let m = &s["summary"];
        let cells: Vec<String> = scenarios.iter().map(|k| format!("{:.3}", m[k].as_f64().unwrap())).collect();
        println!(
            "{} | {} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} | {} | {} | {} | {}",
            s["config"].as_str().unwrap(),
            cells.join(" | "),
            m["indian_en"].as_f64().unwrap(),
            m["us_en"].as_f64().unwrap(),
            m["hindi"].as_f64().unwrap(),
            m["hinglish"].as_f64().unwrap(),
            m["assistant"].as_f64().unwrap(),
            m["real"].as_f64().unwrap(),
            m["fmt_en"].as_f64().unwrap(),
            m["all"].as_f64().unwrap(),
            m["empty"],
            m["tail_ms_p50"],
            m["five_sec_total_ms_p50"],
            m["ram_mb"]
        );
    }
    if let Ok(out) = std::env::var("FLO_DICT_OUT") {
        std::fs::write(out, serde_json::to_string_pretty(&json!({ "summaries": summaries, "rows": rows })).unwrap()).unwrap();
    }
}

/// The neural voice-activity model against the energy rule: speech found (ms) in every clip under
/// each scenario and in the recordings without speech.
/// FLO_VAD_MODEL=…/silero_vad.onnx FLO_DICT_MANIFEST=… cargo test --release --lib vad_probe -- --ignored --nocapture
#[cfg(all(target_os = "macos", feature = "diarize"))]
#[test]
#[ignore]
fn vad_probe() {
    let (Ok(manifest), Ok(model)) = (std::env::var("FLO_DICT_MANIFEST"), std::env::var("FLO_VAD_MODEL")) else { return };
    let model = PathBuf::from(model);
    let clips: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
    let ms = |spans: &[(usize, usize)]| spans.iter().map(|(a, b)| b - a).sum::<usize>() / 16;
    let thresholds = [0.3f32, 0.5];
    let probe = |name: &str, mic: &[f32]| {
        let (norm, gain) = audio::normalize_speech(&audio::trim_silence(mic));
        let mut line = format!("{name:22} {:5.1}s energy {:5} ms gain {gain:4.1}x", mic.len() as f32 / 16_000.0, audio::voiced_ms(mic));
        let mut found = vec![];
        for t in thresholds {
            let t0 = std::time::Instant::now();
            let raw = ms(&crate::asr_onnx::vad::speech_spans(&model, mic, t).unwrap());
            let us = t0.elapsed().as_micros();
            let n = ms(&crate::asr_onnx::vad::speech_spans(&model, &norm, t).unwrap());
            line += &format!(" | t{t} raw {raw:5} norm {n:5} ({us} us)");
            found.push((raw, n));
        }
        println!("{line}");
        found
    };
    println!("-- recordings without speech (anything found is a false alarm)");
    for (name, mic) in no_speech() {
        probe(name, &mic);
    }
    println!("-- speech");
    let mut missed = vec![0usize; thresholds.len() * 2];
    let mut n = 0;
    for c in &clips {
        let clip = read_wav(c["wav"].as_str().unwrap());
        for sc in ["clean", "quiet40", "quiet45", "noisy", "onset"] {
            let f = probe(&format!("{} {sc}", c["name"].as_str().unwrap()), &scenario(sc, &clip));
            n += 1;
            for (i, (raw, norm)) in f.iter().enumerate() {
                missed[i * 2] += usize::from(*raw < 250);
                missed[i * 2 + 1] += usize::from(*norm < 250);
            }
        }
    }
    println!("speech recordings with under 250 ms found, of {n}: {missed:?} (per threshold: raw, normalized)");
}

#[test]
fn scenarios_shape_the_audio_like_a_microphone() {
    let clip: Vec<f32> = (0..16_000).map(|i| (i as f32 / 6.0).sin() * 0.1).collect();
    let quiet = scenario("quiet", &clip);
    assert!(speech_rms(&quiet) < speech_rms(&clip) * 0.05);
    assert!(scenario("silence", &clip).len() > clip.len() + 16_000 * 3);
    assert_eq!(scenario("onset", &clip).len(), clip.len() - 16_000 / 5 + 6_400);
    assert!(!audio::is_digital_silence(&scenario("clean", &vec![0.0; 1600])));
    assert_eq!(canon("ten percent of 4 to-do"), "ten percent of four todo");
    assert_eq!(score("Kal meeting hai", Some("कल मीटिंग है"), "कल मीटिंग है।"), 0.0);
    assert!(is_translation("Send the deck in tomorrow's meeting."));
    assert!(!is_translation("Kal meeting mein deck bhej dena."));
    assert!(!is_translation("कल मीटिंग में डेक भेज देना।"));
    assert!(!is_translation(""));
    let q = scenario("quiet40", &clip);
    assert!((audio::dbfs(speech_rms(&q)) + 40.0).abs() < 1.5, "{}", audio::dbfs(speech_rms(&q)));
}
