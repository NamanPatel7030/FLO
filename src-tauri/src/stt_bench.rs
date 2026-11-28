//! Reproducible on-device STT benchmark (accuracy, latency, fast-path degeneration, memory).
//!
//! Clips: a manifest of 16 kHz mono WAVs with their expected text and language (made with macOS
//! `say`; see `scripts/stt-bench-clips.py` at the repo root). Each clip runs under four conditions a real
//! microphone produces: clean, quiet (low input gain), noisy, and "streamed" (the previous
//! sentence + dictionary words passed as the prompt, like `session::stream_while_talking`).
//!
//! FLO_BENCH_MANIFEST=…/manifest.json FLO_BENCH_MODEL=…/ggml-large-v3-turbo-q5_0.bin \
//! FLO_BENCH_OUT=report.json cargo test --release --lib stt_bench -- --ignored --nocapture
//!
//! Optional: FLO_BENCH_LANG=auto (default: auto with en/hi/gu, like the user's settings) or
//! FLO_BENCH_LANG=fixed (each clip decoded in its own language).
use super::*;
use serde_json::{json, Value};

/// Lowercase, drop punctuation and the spelling variants Whisper flips between in Hindi
/// (chandrabindu ↔ anusvara, nukta), so WER measures words, not orthography.
pub fn normalize(s: &str) -> Vec<String> {
    let cleaned: String = s
        .chars()
        .filter(|c| *c != '\u{093C}' && *c != '\u{0ABC}') // nukta (Devanagari, Gujarati)
        .map(|c| match c {
            '\u{0901}' => '\u{0902}', // ँ → ं
            '\u{0A81}' => '\u{0A82}', // ઁ → ં
            '\u{0964}' | '\u{0965}' => ' ', // danda: sentence punctuation
            c if c.is_alphanumeric() || c.is_whitespace() || is_indic_mark(c) => c,
            _ => ' ',
        })
        .collect();
    cleaned.split_whitespace().map(|w| w.to_lowercase()).collect()
}

fn is_indic_mark(c: char) -> bool {
    ('\u{0900}'..='\u{097F}').contains(&c) || ('\u{0A80}'..='\u{0AFF}').contains(&c)
}

fn edit_distance<T: PartialEq>(a: &[T], b: &[T]) -> usize {
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, y) in b.iter().enumerate() {
            cur[j + 1] = (prev[j] + usize::from(x != y)).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}

/// Word error rate of `hyp` against `reference` (0 = perfect; can exceed 1 for runaway output).
pub fn wer(reference: &str, hyp: &str) -> f32 {
    let (r, h) = (normalize(reference), normalize(hyp));
    if r.is_empty() {
        return if h.is_empty() { 0.0 } else { 1.0 };
    }
    edit_distance(&r, &h) as f32 / r.len() as f32
}

/// WER that also counts formatting: words compared as written (case and punctuation kept), so
/// "Send it to Rahul." vs "send it to rahul" scores 0.75. For dictation, where the text is pasted
/// as it comes out.
pub fn formatted_wer(reference: &str, hyp: &str) -> f32 {
    let r: Vec<&str> = reference.split_whitespace().collect();
    let h: Vec<&str> = hyp.split_whitespace().collect();
    if r.is_empty() {
        return if h.is_empty() { 0.0 } else { 1.0 };
    }
    edit_distance(&r, &h) as f32 / r.len() as f32
}

/// Character error rate (spaces ignored) — fairer than WER for Indic scripts.
pub fn cer(reference: &str, hyp: &str) -> f32 {
    let r: Vec<char> = normalize(reference).concat().chars().collect();
    let h: Vec<char> = normalize(hyp).concat().chars().collect();
    if r.is_empty() {
        return if h.is_empty() { 0.0 } else { 1.0 };
    }
    edit_distance(&r, &h) as f32 / r.len() as f32
}

/// Physical memory footprint of this process in MB (what Activity Monitor shows), via footprint(1).
pub fn footprint_mb() -> Option<f64> {
    let out = std::process::Command::new("footprint").arg(std::process::id().to_string()).output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let line = s.lines().find(|l| l.contains("Footprint:"))?;
    let rest = line.split("Footprint:").nth(1)?.trim();
    let mut it = rest.split_whitespace();
    let v: f64 = it.next()?.parse().ok()?;
    Some(match it.next()? {
        "KB" => v / 1024.0,
        "MB" => v,
        "GB" => v * 1024.0,
        _ => v / (1024.0 * 1024.0),
    })
}

pub(crate) fn read_wav(path: &str) -> Vec<f32> {
    let mut r = hound::WavReader::open(path).expect("wav");
    r.samples::<i16>().filter_map(|s| s.ok()).map(|s| s as f32 / i16::MAX as f32).collect()
}

/// Deterministic pseudo-random noise (xorshift), so every run hears the same noise.
fn add_noise(s: &[f32], level: f32) -> Vec<f32> {
    let mut x: u32 = 0x9e37_79b9;
    s.iter()
        .map(|v| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            v + ((x as f32 / u32::MAX as f32) * 2.0 - 1.0) * level * 1.732
        })
        .collect()
}

#[test]
#[ignore]
fn stt_bench() {
    let (Ok(manifest), Ok(model)) = (std::env::var("FLO_BENCH_MANIFEST"), std::env::var("FLO_BENCH_MODEL")) else {
        eprintln!("set FLO_BENCH_MANIFEST and FLO_BENCH_MODEL");
        return;
    };
    let out = std::env::var("FLO_BENCH_OUT").unwrap_or_else(|_| "stt-bench.json".into());
    let fixed = std::env::var("FLO_BENCH_LANG").map(|v| v == "fixed").unwrap_or(false);
    let clips: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
    let model = PathBuf::from(model);
    let mem_start = footprint_mb();
    let w = LocalWhisper::default();
    // FLO_BENCH_AUTO_LANGS=en,hi → the default allowed set; unset → en/hi/gu like the user's settings
    let auto: Vec<String> = std::env::var("FLO_BENCH_AUTO_LANGS").unwrap_or_else(|_| "en,hi,gu".into()).split(',').map(String::from).collect();
    *w.auto_langs.lock() = allowed_languages(&auto);
    let t = std::time::Instant::now();
    w.warm(&model);
    let load_ms = t.elapsed().as_millis();
    let mem_loaded = footprint_mb();
    // first decode compiles Metal kernels: keep it out of the numbers
    let _ = w.transcribe(&model, &vec![0.0; 16_000], "en", "");
    let dictionary = "Flo, Rahul, Dhanteras, Slack";
    let mut rows = vec![];
    let mut prev_text = String::new();
    let mut mem_peak = mem_loaded.unwrap_or(0.0);
    for c in &clips {
        let name = c["name"].as_str().unwrap();
        let lang = c["lang"].as_str().unwrap();
        let expect = c["text"].as_str().unwrap();
        let clean = read_wav(c["wav"].as_str().unwrap());
        let conditions: [(&str, Vec<f32>, String); 4] = [
            ("clean", clean.clone(), String::new()),
            ("quiet", clean.iter().map(|v| v * 0.08).collect(), String::new()),
            ("noisy", add_noise(&clean, 0.01), String::new()),
            ("streamed", clean.clone(), format!("{dictionary}. {}", text_tail(&prev_text))),
        ];
        for (cond, audio, prompt) in conditions {
            let audio = crate::audio::trim_silence(&audio);
            let secs = audio.len() as f32 / 16_000.0;
            let retries_before = w.fast_retries.load(std::sync::atomic::Ordering::Relaxed);
            let language = if fixed { lang } else { "auto" };
            let t = std::time::Instant::now();
            let text = w.transcribe(&model, &audio, language, &prompt).unwrap_or_else(|e| format!("<error {e}>"));
            let ms = t.elapsed().as_millis();
            let timing = *w.last_timing.lock();
            let retried = w.fast_retries.load(std::sync::atomic::Ordering::Relaxed) > retries_before;
            let row = json!({
                "clip": name, "lang": lang, "cond": cond, "secs": (secs * 10.0).round() / 10.0, "ms": ms,
                "detect_ms": timing.detect_ms, "detected": w.detected_lang(), "conf": (timing.confidence * 100.0).round() / 100.0,
                "retried": retried, "degenerate": is_degenerate(&text), "script_ok": script_ok(&text, lang),
                "wer": (wer(expect, &text) * 1000.0).round() / 1000.0, "cer": (cer(expect, &text) * 1000.0).round() / 1000.0,
                "text": text,
            });
            println!("{name:10} {cond:8} {ms:5} ms wer {:.2} cer {:.2} script {:5} lang {:?} | {}", row["wer"].as_f64().unwrap(), row["cer"].as_f64().unwrap(), script_ok(&text, lang), w.detected_lang(), row["text"].as_str().unwrap());
            rows.push(row);
        }
        prev_text = expect.to_string();
        mem_peak = mem_peak.max(footprint_mb().unwrap_or(0.0));
    }
    // summary per language and condition
    let mut summary = serde_json::Map::new();
    for key in ["en", "hi", "gu", "hi-en", "clean", "quiet", "noisy", "streamed", "all"] {
        let sel: Vec<&Value> = rows.iter().filter(|r| key == "all" || r["lang"] == key || r["cond"] == key).collect();
        if sel.is_empty() {
            continue;
        }
        let avg = |f: &str| sel.iter().map(|r| r[f].as_f64().unwrap_or(0.0)).sum::<f64>() / sel.len() as f64;
        let mut ms: Vec<u64> = sel.iter().map(|r| r["ms"].as_u64().unwrap_or(0)).collect();
        ms.sort();
        summary.insert(
            key.into(),
            json!({
                "n": sel.len(), "wer": (avg("wer") * 1000.0).round() / 1000.0, "cer": (avg("cer") * 1000.0).round() / 1000.0,
                "ms_mean": avg("ms").round(), "ms_p50": ms[ms.len() / 2], "ms_p90": ms[(ms.len() * 9 / 10).min(ms.len() - 1)],
                "retries": sel.iter().filter(|r| r["retried"].as_bool().unwrap_or(false)).count(),
                "script_wrong": sel.iter().filter(|r| !r["script_ok"].as_bool().unwrap_or(false)).count(),
                "degenerate_final": sel.iter().filter(|r| r["degenerate"].as_bool().unwrap_or(false)).count(),
                "wrong_lang": sel.iter().filter(|r| r["detected"].as_str().is_some_and(|d| d != r["lang"].as_str().unwrap_or(""))).count(),
            }),
        );
    }
    w.ctx.lock().clear();
    let mem_unloaded = footprint_mb();
    let report = json!({
        "model": model.file_name().unwrap().to_string_lossy(), "mode": if fixed { "fixed" } else { "auto" },
        "load_ms": load_ms, "mem_mb": { "start": mem_start, "loaded": mem_loaded, "peak": mem_peak, "after_unload": mem_unloaded },
        "summary": summary, "rows": rows,
    });
    println!("{}", serde_json::to_string_pretty(&report["summary"]).unwrap());
    println!("memory {}", report["mem_mb"]);
    std::fs::write(&out, serde_json::to_string_pretty(&report).unwrap()).unwrap();
}

/// Decoder settings side by side, each clip in its own language (isolates decoding from language
/// detection), plus language detection on the clip-sized state vs the full 30 s window.
/// FLO_BENCH_MANIFEST=… FLO_BENCH_MODEL=… cargo test --release --lib stt_sweep -- --ignored --nocapture
#[test]
#[ignore]
fn stt_sweep() {
    let (Ok(manifest), Ok(model)) = (std::env::var("FLO_BENCH_MANIFEST"), std::env::var("FLO_BENCH_MODEL")) else { return };
    let clips: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
    let model = PathBuf::from(model);
    let w = LocalWhisper::default();
    w.warm(&model);
    let _ = w.decode_with(&model, &vec![0.0; 16_000], "en", "", DecodeOpts::SAFE);
    let base = DecodeOpts { clip_ctx: true, audio_ctx: 0, fallback: true, cap_tokens: true, single_segment: true, no_timestamps: true };
    let variants: Vec<(&str, DecodeOpts)> = match std::env::var("FLO_SWEEP").as_deref() {
        Ok("all") => vec![
            ("legacy_fast", DecodeOpts::LEGACY_FAST),
            ("clip+fallback+cap", base),
            ("clip+cap", DecodeOpts { fallback: false, ..base }),
            ("full+fallback+cap", DecodeOpts { clip_ctx: false, ..base }),
            ("full_greedy+cap", DecodeOpts { clip_ctx: false, fallback: false, ..base }),
            ("safe", DecodeOpts::SAFE),
        ],
        _ => vec![
            ("clip+fallback+cap", base),
            ("ctx768+fallback+cap", DecodeOpts { clip_ctx: false, audio_ctx: 768, ..base }),
            ("full_greedy+cap", DecodeOpts { clip_ctx: false, fallback: false, ..base }),
        ],
    };
    let cands: Vec<String> = ["en", "hi", "gu"].iter().map(|s| s.to_string()).collect();
    let mut agg: std::collections::BTreeMap<String, (f64, f64, u128, usize, usize, usize, Vec<u128>)> = Default::default();
    let mut det = (0usize, 0usize, 0u128, 0u128, 0usize);
    let mut prev = String::new();
    for c in &clips {
        let name = c["name"].as_str().unwrap();
        let lang = c["lang"].as_str().unwrap();
        let expect = c["text"].as_str().unwrap();
        let clean = crate::audio::trim_silence(&read_wav(c["wav"].as_str().unwrap()));
        let conds = [("clean", clean.clone(), String::new()), ("noisy", add_noise(&clean, 0.01), String::new()), ("streamed", clean.clone(), format!("Flo, Rahul, Dhanteras, Slack. {}", text_tail(&prev)))];
        for (cond, audio, prompt) in &conds {
            for (vname, o) in &variants {
                let t = std::time::Instant::now();
                let r = w.decode_with(&model, audio, lang, prompt, *o);
                let ms = t.elapsed().as_millis();
                let ((text, conf), state) = match r {
                    Ok(v) => v,
                    Err(e) => {
                        println!("{name} {cond} {vname} error {e}");
                        continue;
                    }
                };
                let e = agg.entry(vname.to_string()).or_default();
                e.0 += wer(expect, &text) as f64;
                e.1 += cer(expect, &text) as f64;
                e.2 += ms;
                e.3 += 1;
                e.4 += usize::from(text.trim().is_empty());
                e.5 += usize::from(is_degenerate(&text));
                e.6.push(ms);
                println!("{name:10} {cond:8} {vname:18} {ms:5} ms wer {:.2} conf {conf:.2} plausible {} | {text}", wer(expect, &text), plausible(&text, lang));
                if *vname == "clip+fallback+cap" && *cond != "streamed" {
                    // language detection on the decode's own (clip-sized) state
                    let mut state = state;
                    let t = std::time::Instant::now();
                    let small = w.lang_from_state(&model, &mut state, &cands);
                    let small_ms = t.elapsed().as_millis();
                    let t = std::time::Instant::now();
                    let full = w.detect_language(&model, audio, &cands).ok();
                    let full_ms = t.elapsed().as_millis();
                    det.0 += usize::from(small.as_deref() == Some(lang));
                    det.1 += usize::from(full.as_deref() == Some(lang));
                    det.2 += small_ms;
                    det.3 += full_ms;
                    det.4 += 1;
                    println!("    detect: decoder-step {small:?} {small_ms} ms | full-window {full:?} {full_ms} ms (truth {lang})");
                }
            }
        }
        prev = expect.to_string();
    }
    println!("\nvariant              n   WER    CER   ms_mean  ms_p90 empty degenerate");
    for (k, (wsum, csum, ms, n, empty, degen, mut all)) in agg {
        all.sort();
        let p90 = all[(all.len() * 9 / 10).min(all.len() - 1)];
        println!("{k:18} {n:3} {:.3} {:.3} {:7.0} {p90:7} {empty:5} {degen:5}", wsum / n as f64, csum / n as f64, ms as f64 / n as f64);
    }
    println!(
        "language detection: decoder-step correct {}/{} mean {} ms | full-window correct {}/{} mean {} ms",
        det.0,
        det.4,
        det.2 / det.4.max(1) as u128,
        det.1,
        det.4,
        det.3 / det.4.max(1) as u128
    );
}

/// Where the time goes: state creation (Metal init), and encoder cost by window size.
#[test]
#[ignore]
fn stt_micro() {
    let Ok(model) = std::env::var("FLO_BENCH_MODEL") else { return };
    let model = PathBuf::from(model);
    let w = LocalWhisper::default();
    w.warm(&model);
    let ctx = w.context(&model).unwrap();
    let t = std::time::Instant::now();
    for _ in 0..5 {
        drop(ctx.create_state().unwrap());
    }
    println!("create_state: {} ms each", t.elapsed().as_millis() / 5);
    let audio: Vec<f32> = (0..16_000 * 3).map(|i| (i as f32 / 9.0).sin() * 0.1).collect();
    let mut state = ctx.create_state().unwrap();
    state.pcm_to_mel(&audio, threads()).unwrap();
    let _ = state.lang_detect(0, threads());
    for n in [384, 512, 768, 1024, 1500] {
        // prime the state's window with a 1-token decode at this size, then time detection (encode + 1 step)
        let mut p = whisper_rs::FullParams::new(whisper_rs::SamplingStrategy::Greedy { best_of: 1 });
        p.set_audio_ctx(n);
        p.set_max_tokens(1);
        p.set_language(Some("en"));
        let t = std::time::Instant::now();
        state.full(p, &audio).unwrap();
        let full_ms = t.elapsed().as_millis();
        let t = std::time::Instant::now();
        let _ = state.lang_detect(0, threads());
        println!("audio_ctx {n:4}: encode+1 token {} ms (whisper_full 1 token incl. mel {full_ms} ms)", t.elapsed().as_millis());
    }
}

/// How much speech the voice-activity gate finds in each clip (it decides "I didn't hear anything").
#[test]
#[ignore]
fn vad_bench() {
    let Ok(manifest) = std::env::var("FLO_BENCH_MANIFEST") else { return };
    let clips: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
    for c in &clips {
        let clean = read_wav(c["wav"].as_str().unwrap());
        let secs = clean.len() as f32 / 16_000.0;
        let quiet: Vec<f32> = clean.iter().map(|v| v * 0.08).collect();
        let trimmed = crate::audio::trim_silence(&clean);
        println!(
            "{:10} {:5.1}s rms {:.3} voiced clean {:5} trimmed {:5} quiet {:5} quiet-noisy {:5}",
            c["name"].as_str().unwrap(),
            secs,
            crate::audio::rms(&clean),
            crate::audio::voiced_ms(&clean),
            crate::audio::voiced_ms(&trimmed),
            crate::audio::voiced_ms(&quiet),
            crate::audio::voiced_ms(&add_noise(&quiet, 0.003)),
        );
    }
}

/// Is `text` written in the script `lang` should come out in? English and Hinglish: Latin only;
/// Hindi: Devanagari; Gujarati: Gujarati script (no Devanagari).
pub fn script_ok(text: &str, lang: &str) -> bool {
    let deva = text.chars().filter(|c| ('\u{0900}'..='\u{097F}').contains(c)).count();
    let guj = text.chars().filter(|c| ('\u{0A80}'..='\u{0AFF}').contains(c)).count();
    let other = text.chars().filter(|c| c.is_alphabetic() && !c.is_ascii() && !('\u{0900}'..='\u{097F}').contains(c) && !('\u{0A80}'..='\u{0AFF}').contains(c)).count();
    match lang {
        "en" | "hi-en" => deva + guj + other == 0 && text.chars().any(|c| c.is_ascii_alphabetic()),
        "hi" => deva > 0 && guj == 0 && other == 0,
        "gu" => guj > 0 && deva == 0 && other == 0,
        _ => true,
    }
}

fn text_tail(s: &str) -> String {
    crate::text::truncate_chars(s, 200)
}

#[cfg(test)]
mod metric_tests {
    use super::*;

    #[test]
    fn wer_ignores_case_punctuation_and_hindi_spelling_variants() {
        assert_eq!(wer("Send the deck to Rahul by Friday.", "send the deck to rahul by friday"), 0.0);
        assert_eq!(wer("घर जा रहा हूँ।", "घर जा रहा हूं"), 0.0);
        assert_eq!(wer("हाँ।", "हाँ"), 0.0);
        assert!((wer("a b c d", "a x c d") - 0.25).abs() < 1e-6);
        assert!(wer("a b", "a b a b a b a b") > 1.0); // runaway output counts against it
        assert!(cer("કાલે મીટિંગ છે", "કાલે મીટીંગ છે") > 0.0);
    }

    #[test]
    fn script_check_per_language() {
        assert!(script_ok("Send it.", "en"));
        assert!(!script_ok("प्लीस सेंड", "en"));
        assert!(script_ok("कल meeting है", "hi"));
        assert!(!script_ok("काले सवारे 10 वागे meeting छे", "gu"));
        assert!(script_ok("કાલે સવારે 10 વાગે meeting છે", "gu"));
        assert!(!script_ok("Aš nuca am pôruta", "gu"));
        assert!(script_ok("Kal meeting hai", "hi-en"));
    }
}

/// Gujarati / Hindi / English probe: each clip decoded in every candidate language (fast and full
/// window), Whisper's full-window language probabilities, and the Hindi decode re-scripted to
/// Gujarati. Shows what the model can do per language, independent of detection.
/// FLO_BENCH_MANIFEST=… FLO_BENCH_MODEL=… cargo test --release --lib stt_lang_probe -- --ignored --nocapture
#[test]
#[ignore]
fn stt_lang_probe() {
    let (Ok(manifest), Ok(model)) = (std::env::var("FLO_BENCH_MANIFEST"), std::env::var("FLO_BENCH_MODEL")) else { return };
    let only = std::env::var("FLO_PROBE_ONLY").unwrap_or_default();
    let clips: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
    let model = PathBuf::from(model);
    let w = LocalWhisper::default();
    w.warm(&model);
    let _ = w.decode_with(&model, &vec![0.0; 16_000], "en", "", DecodeOpts::SAFE);
    for c in &clips {
        let name = c["name"].as_str().unwrap();
        if !only.is_empty() && !name.starts_with(&only) {
            continue;
        }
        let expect = c["text"].as_str().unwrap();
        let audio = crate::audio::trim_silence(&read_wav(c["wav"].as_str().unwrap()));
        let ctx = w.context(&model).unwrap();
        let mut state = ctx.create_state().unwrap();
        state.pcm_to_mel(&padded(&audio), threads()).unwrap();
        let (_, probs) = state.lang_detect(0, threads()).unwrap();
        let p = |l: &str| whisper_rs::get_lang_id(l).and_then(|i| probs.get(i as usize).copied()).unwrap_or(0.0);
        let mut top: Vec<(usize, f32)> = probs.iter().copied().enumerate().collect();
        top.sort_by(|a, b| b.1.total_cmp(&a.1));
        let top3: Vec<String> = top.iter().take(3).map(|(i, v)| format!("{}:{v:.2}", whisper_rs::get_lang_str(*i as i32).unwrap_or("?"))).collect();
        println!("{name:10} [{}] LID en {:.2} hi {:.2} gu {:.2} | top {}", c["lang"], p("en"), p("hi"), p("gu"), top3.join(" "));
        for lang in ["en", "hi", "gu"] {
            for (oname, o) in [("fast", DecodeOpts::FAST), ("full", DecodeOpts::ACCURATE)] {
                let ((text, conf), _) = w.decode_with(&model, &audio, lang, &prompt_for(lang, ""), o).unwrap();
                let extra = if lang == "hi" { format!(" | as gu: cer {:.2}", cer(expect, &crate::text::devanagari_to_gujarati(&text))) } else { String::new() };
                println!("   {lang} {oname}: cer {:.2} conf {conf:.2}{extra} | {text}", cer(expect, &text));
            }
        }
    }
}

/// Language identification on dictation-sized clips: Whisper's detector on the clip-sized encoder
/// window (what `transcribe` uses) vs the full 30 s window, and the confidence of a decode in each
/// candidate language (a wrong-language decode is a translation, usually less sure of itself).
/// FLO_DICT_MANIFEST=… FLO_BENCH_MODEL=… cargo test --release --lib lid_probe -- --ignored --nocapture
#[test]
#[ignore]
fn lid_probe() {
    let (Ok(manifest), Ok(model)) = (std::env::var("FLO_DICT_MANIFEST"), std::env::var("FLO_BENCH_MODEL")) else { return };
    let clips: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
    let model = PathBuf::from(model);
    let w = LocalWhisper::default();
    w.warm(&model);
    let _ = w.decode_with(&model, &vec![0.0; 16_000], "en", "", DecodeOpts::SAFE);
    let cands: Vec<String> = vec!["en".into(), "hi".into()];
    for c in &clips {
        let name = c["name"].as_str().unwrap();
        let clean = crate::audio::trim_silence(&read_wav(c["wav"].as_str().unwrap()));
        for (cond, audio) in [("clean", clean.clone()), ("noisy", add_noise(&clean, 0.02))] {
            let mut line = format!("{name:8} {cond:6} [{}]", c["lang"].as_str().unwrap());
            for lang in ["en", "hi"] {
                let t = std::time::Instant::now();
                let ((text, conf), mut state) = w.decode_with(&model, &audio, lang, "", DecodeOpts::FAST).unwrap();
                let ms = t.elapsed().as_millis();
                if lang == "en" {
                    let ctx = w.context(&model).unwrap();
                    state.decode(&[ctx.token_sot()], 0, threads()).unwrap();
                    let logits = state.get_logits().unwrap();
                    let scored: Vec<(String, f32)> = cands.iter().map(|l| (l.clone(), logits[ctx.token_lang(whisper_rs::get_lang_id(l).unwrap()) as usize])).collect();
                    let clip_p = lang_probs(&scored)[0].1;
                    let t = std::time::Instant::now();
                    let mut st = ctx.create_state().unwrap();
                    st.pcm_to_mel(&padded(&audio), threads()).unwrap();
                    let (_, probs) = st.lang_detect(0, threads()).unwrap();
                    let full_ms = t.elapsed().as_millis();
                    let pe = probs[whisper_rs::get_lang_id("en").unwrap() as usize];
                    let ph = probs[whisper_rs::get_lang_id("hi").unwrap() as usize];
                    line += &format!(" | clip-LID en {clip_p:.2} | full-LID en {:.2} ({full_ms} ms)", pe / (pe + ph));
                }
                line += &format!(" | {lang} conf {conf:.2} {ms} ms {:?}", crate::text::truncate_chars(&text, 40));
            }
            println!("{line}");
        }
    }
}

/// One raw whisper.cpp pass for `stt_profile`: (text, mean token probability, ms).
#[allow(clippy::too_many_arguments)]
fn prof_pass(ctx: &whisper_rs::WhisperContext, state: &mut whisper_rs::WhisperState, audio: &[f32], lang: &str, prompt: &str, audio_ctx: i32, max_tokens: i32, n_threads: i32, fallback: bool) -> (String, f32, u128) {
    let mut p = whisper_rs::FullParams::new(whisper_rs::SamplingStrategy::Greedy { best_of: 1 });
    p.set_language(Some(lang));
    p.set_translate(false);
    p.set_print_progress(false);
    p.set_print_realtime(false);
    p.set_print_special(false);
    p.set_print_timestamps(false);
    p.set_suppress_blank(true);
    p.set_no_context(true);
    p.set_no_timestamps(true);
    p.set_single_segment(true);
    if audio_ctx > 0 {
        p.set_audio_ctx(audio_ctx);
    }
    if !fallback {
        p.set_temperature_inc(0.0);
    }
    if max_tokens > 0 {
        p.set_max_tokens(max_tokens);
    }
    p.set_n_threads(n_threads);
    if !prompt.is_empty() {
        p.set_initial_prompt(prompt);
    }
    let buf = padded(audio);
    let t = std::time::Instant::now();
    state.full(p, &buf).unwrap();
    let ms = t.elapsed().as_millis();
    let eot = ctx.token_eot();
    let mut out = String::new();
    let mut probs = vec![];
    for i in 0..state.full_n_segments().unwrap_or(0) {
        out.push_str(&state.full_get_segment_text_lossy(i).unwrap_or_default());
        for j in 0..state.full_n_tokens(i).unwrap_or(0) {
            if let Ok(d) = state.full_get_token_data(i, j) {
                if d.id < eot {
                    probs.push(d.p);
                }
            }
        }
    }
    (out.trim().to_string(), mean_confidence(&probs), ms)
}

/// Where a clip's time goes, model by model: cold load, state creation, encoder cost by window,
/// decoder cost, threads, prompt, and what each model writes for English / Hindi / Hinglish
/// speech with the language fixed to "en" or "hi" (one pass, no detection).
/// FLO_DICT_MANIFEST=… FLO_PROF_MODELS='a.bin;b.bin' cargo test --release --lib stt_profile -- --ignored --nocapture
/// FLO_PROF_LEVEL=-35 scales the speech to that dBFS first (then Flo's own front end runs).
#[test]
#[ignore]
fn stt_profile() {
    let (Ok(manifest), Ok(models)) = (std::env::var("FLO_DICT_MANIFEST"), std::env::var("FLO_PROF_MODELS")) else { return };
    let only = std::env::var("FLO_DICT_ONLY").unwrap_or_default();
    let level: Option<f32> = std::env::var("FLO_PROF_LEVEL").ok().and_then(|v| v.parse().ok());
    let clips: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
    let clips: Vec<&Value> = clips.iter().filter(|c| only.is_empty() || c["name"].as_str().unwrap().starts_with(&only)).collect();
    let n_thr = threads() as i32;
    for model in models.split(';').filter(|m| !m.is_empty()) {
        let model = PathBuf::from(model);
        let name = model.file_name().unwrap().to_string_lossy().to_string();
        let w = LocalWhisper::default();
        let t = std::time::Instant::now();
        let ctx = w.context(&model).unwrap();
        let load_ms = t.elapsed().as_millis();
        let t = std::time::Instant::now();
        let mut state = ctx.create_state().unwrap();
        let first_state = t.elapsed().as_millis();
        let silence = vec![0.0f32; 16_000 * 2];
        let t = std::time::Instant::now();
        let _ = prof_pass(&ctx, &mut state, &silence, "en", "", 384, 4, n_thr, false);
        let first_decode = t.elapsed().as_millis();
        let t = std::time::Instant::now();
        for _ in 0..3 {
            drop(ctx.create_state().unwrap());
        }
        let state_ms = t.elapsed().as_millis() / 3;
        println!("== {name}: load {load_ms} ms, first state {first_state} ms, first decode (kernels) {first_decode} ms, create_state {state_ms} ms, RAM {:?} MB", footprint_mb().map(|m| m.round()));
        // encoder cost by window (1 token), three runs each
        let tone: Vec<f32> = (0..16_000 * 5).map(|i| (i as f32 / 9.0).sin() * 0.1).collect();
        for n in [256, 384, 512, 768, 1024, 1500] {
            let ms: Vec<u128> = (0..3).map(|_| prof_pass(&ctx, &mut state, &tone, "en", "", n, 1, n_thr, false).2).collect();
            println!("   encode audio_ctx {n:4}: {ms:?} ms");
        }
        let mut agg: std::collections::BTreeMap<String, (f64, usize, Vec<u128>, f64, usize)> = Default::default();
        for c in &clips {
            let cname = c["name"].as_str().unwrap();
            let clang = c["lang"].as_str().unwrap();
            let expect = c["text"].as_str().unwrap();
            let roman = c["roman"].as_str();
            let mut raw = read_wav(c["wav"].as_str().unwrap());
            if let Some(db) = level {
                let k = 10f32.powf(db / 20.0) / crate::audio::speech_level(&raw).max(1e-9);
                raw = add_noise(&raw.iter().map(|v| v * k).collect::<Vec<_>>(), 0.0006);
            }
            let (audio, _) = crate::audio::normalize_speech(&crate::audio::trim_silence(&raw));
            let secs = audio.len() as f32 / 16_000.0;
            let clip_ctx = audio_ctx_for(secs);
            let prompt = "Flo, Priya, Rahul, Taj, Slack.";
            // a window with less margin and a lower floor than `audio_ctx_for`
            let tight = ((((secs + 0.5) * 50.0).ceil() as i32 + 63) / 64 * 64).clamp(192, 1500);
            // `audio_ctx_for` with a floor of 256 frames instead of 384
            let floor256 = ((((secs + 1.0) * 50.0).ceil() as i32 + 63) / 64 * 64).clamp(256, 1500);
            // (variant, language, prompt, window, threads, fresh state, fallback). A state is only
            // reused once, to show why Flo never does: a state that last ran a larger window
            // decodes garbage on a smaller one.
            let all: Vec<(&str, &str, &str, i32, i32, bool, bool)> = vec![
                ("en clip", "en", "", clip_ctx, n_thr, true, true),
                ("en clip reused-state", "en", "", clip_ctx, n_thr, false, true),
                ("en clip 4thr", "en", "", clip_ctx, 4, true, true),
                ("en clip nofallback", "en", "", clip_ctx, n_thr, true, false),
                ("en clip prompt", "en", prompt, clip_ctx, n_thr, true, true),
                ("en clip hinglish-prompt", "en", HINGLISH_PROMPT, clip_ctx, n_thr, true, true),
                ("en tight", "en", "", tight, n_thr, true, true),
                ("en floor256", "en", "", floor256, n_thr, true, true),
                ("en floor256 hinglish-prompt", "en", HINGLISH_PROMPT, floor256, n_thr, true, true),
                ("en ctx768", "en", "", 768.max(clip_ctx), n_thr, true, true),
                ("en full", "en", "", 0, n_thr, true, true),
                ("hi clip", "hi", "", clip_ctx, n_thr, true, true),
                ("hi full", "hi", "", 0, n_thr, true, true),
            ];
            let pick = std::env::var("FLO_PROF_VARIANTS").unwrap_or_default();
            let variants: Vec<_> = all.into_iter().filter(|v| pick.is_empty() || pick.split(',').any(|p| p == v.0)).collect();
            for (v, lang, pr, actx, thr, fresh, fb) in variants {
                let (text, conf, ms) = if fresh {
                    let t = std::time::Instant::now();
                    let mut st = ctx.create_state().unwrap();
                    let r = prof_pass(&ctx, &mut st, &audio, lang, pr, actx, max_tokens_for(secs, lang), thr, fb);
                    (r.0, r.1, t.elapsed().as_millis())
                } else {
                    prof_pass(&ctx, &mut state, &audio, lang, pr, actx, max_tokens_for(secs, lang), thr, fb)
                };
                let text = collapse_loops(&text);
                let shown = crate::hinglish::to_roman(&text);
                let (e, hw) = (wer(expect, &text).min(1.0), roman.map(|r| crate::hinglish::wer(r, &shown).min(1.0)));
                let translated = (clang == "hi" || clang == "hi-en") && !text.is_empty() && !crate::hinglish::has_devanagari(&text) && !crate::hinglish::looks_hinglish(&text);
                let a = agg.entry(format!("{clang:5} {v}")).or_default();
                a.0 += hw.unwrap_or(e as f64);
                a.1 += 1;
                a.2.push(ms);
                a.3 += conf as f64;
                a.4 += usize::from(translated);
                println!("{cname:9} {secs:4.1}s {v:24} {ms:5} ms conf {conf:.2} wer {:.2}{} | {text}", hw.unwrap_or(e as f64), if translated { " TRANSLATED" } else { "" });
            }
        }
        println!("\n== {name}: speech-lang variant | n | WER (Hinglish WER for hi / hi-en) | conf | translated | ms p50 | ms p95");
        for (k, (wsum, n, mut ms, conf, tr)) in agg {
            ms.sort();
            println!("{k:32} | {n:2} | {:.3} | {:.2} | {tr:2} | {:5} | {:5}", wsum / n as f64, conf / n as f64, ms[ms.len() / 2], ms[(ms.len() * 95 / 100).min(ms.len() - 1)]);
        }
    }
}

/// The compact copies end to end: two full-precision models loaded and decoding, the copies made
/// in the background, the loaded models swapped for them, then a cold load of both.
/// FLO_COMPACT_DIR is a scratch folder holding (links to) ggml-hinglish-apex.bin and
/// ggml-large-v3-turbo.bin; the copies are written there.
/// FLO_COMPACT_DIR=… FLO_DICT_MANIFEST=… cargo test --release --lib compact_copy_real -- --ignored --nocapture
#[test]
#[ignore]
fn compact_copy_real() {
    let (Ok(dir), Ok(manifest)) = (std::env::var("FLO_COMPACT_DIR"), std::env::var("FLO_DICT_MANIFEST")) else { return };
    let dir = PathBuf::from(dir);
    let (apex, turbo) = (dir.join("ggml-hinglish-apex.bin"), dir.join("ggml-large-v3-turbo.bin"));
    let clips: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
    let clip = |name: &str| read_wav(clips.iter().find(|c| c["name"] == name).unwrap()["wav"].as_str().unwrap());
    let (en, hi) = (clip("in_en1"), clip("hien_r3"));
    let w = Arc::new(LocalWhisper::default());
    *w.auto_langs.lock() = vec!["en".into(), "hi".into()];
    let say = |w: &LocalWhisper| {
        let t = std::time::Instant::now();
        let a = w.dictate_as(&apex, &en, "auto", "", HindiScript::Hinglish).unwrap().text;
        let b = w.dictate_as(&apex, &hi, "auto", "", HindiScript::Hinglish).unwrap().text;
        (a, b, t.elapsed().as_millis())
    };
    let t = std::time::Instant::now();
    w.warm(&apex);
    w.warm(&turbo);
    let cold_full = t.elapsed().as_millis();
    let before = say(&w);
    println!("full precision: cold load of both {cold_full} ms, RAM {:?} MB, {before:?}", footprint_mb().map(|m| m.round()));
    let t = std::time::Instant::now();
    w.compact_in_background(vec![apex.clone(), turbo.clone()]);
    while w.compacting.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(t.elapsed().as_secs() < 300, "the copies were never finished");
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    assert!(file_to_load(&apex) != apex && file_to_load(&turbo) != turbo, "no compact copies in {}", dir.display());
    let after = say(&w);
    println!("compact copies made and swapped in after {} ms: RAM {:?} MB, {after:?}", t.elapsed().as_millis(), footprint_mb().map(|m| m.round()));
    w.unload();
    let t = std::time::Instant::now();
    w.warm(&apex);
    w.warm(&turbo);
    println!("compact: cold load of both {} ms, RAM {:?} MB, {:?}", t.elapsed().as_millis(), footprint_mb().map(|m| m.round()), say(&w));
    // a second request has nothing left to do
    w.compact_in_background(vec![apex.clone(), turbo.clone()]);
    assert!(!w.compacting.load(std::sync::atomic::Ordering::SeqCst));
}
