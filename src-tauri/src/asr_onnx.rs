//! On-device speech-to-text through sherpa-onnx (ONNX Runtime, CPU): the non-Whisper engines.
//! In the model list: NVIDIA Parakeet TDT 0.6B v2 (a transducer: punctuated, cased English with
//! numbers written as digits). Also runnable for benchmarks: Parakeet v3 (+24 European languages)
//! and Qwen3-ASR 0.6B (an audio LLM, 30 languages incl. Hindi; behind Whisper Large v3 on Hindi
//! and English in Flo's dictation bench, so not offered). `stt::LocalWhisper` hands a clip here
//! when the chosen model's engine isn't whisper.cpp, so every caller (dictation, assistant,
//! hands-free, meetings) works unchanged.
//!
//! Only built where sherpa-onnx is (macOS with the `diarize` feature); elsewhere these models are
//! not offered (`supported()`).
use anyhow::Result;
use std::path::Path;

/// The ONNX model families Flo runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// NeMo transducer (Parakeet TDT): encoder / decoder / joiner .onnx + tokens.txt
    NemoTransducer,
    /// Qwen3-ASR: conv_frontend / encoder / decoder .onnx + tokenizer/ (vocab.json, merges.txt)
    Qwen3,
}

/// Can this build run ONNX speech models?
pub const fn supported() -> bool {
    cfg!(all(target_os = "macos", feature = "diarize"))
}

/// Languages a family transcribes (ISO 639-1). Parakeet v3: the 25 European languages it was
/// trained on; Qwen3-ASR: its 30 (Chinese dialects left out).
pub fn languages(f: Family) -> &'static [&'static str] {
    match f {
        Family::NemoTransducer => &[
            "en", "bg", "hr", "cs", "da", "nl", "et", "fi", "fr", "de", "el", "hu", "it", "lv", "lt", "mt", "pl", "pt", "ro", "sk", "sl", "es", "sv", "ru", "uk",
        ],
        Family::Qwen3 => &[
            "zh", "en", "yue", "ar", "de", "fr", "es", "pt", "id", "it", "ko", "ru", "th", "vi", "ja", "tr", "hi", "ms", "nl", "sv", "da", "fi", "pl", "cs", "fil", "fa", "el", "hu", "mk", "ro",
        ],
    }
}

/// Can `f` transcribe `lang` ("auto" and Hinglish count as Hindi + English)?
pub fn hears(f: Family, lang: &str) -> bool {
    match lang {
        "auto" | "" => true,
        "hi-en" => languages(f).contains(&"hi"),
        l => languages(f).contains(&l),
    }
}

/// Qwen3-ASR prefixes its transcript with the language it heard ("language English<asr_text>…")
/// in some exports; keep only the transcript.
pub fn clean_text(raw: &str) -> String {
    let t = raw.rsplit("<asr_text>").next().unwrap_or(raw);
    t.replace("<|im_end|>", "").trim().to_string()
}

#[cfg(all(target_os = "macos", feature = "diarize"))]
mod imp {
    use super::*;
    use anyhow::anyhow;
    use parking_lot::Mutex;
    use std::sync::Arc;

    #[derive(Default)]
    pub struct OnnxAsr {
        rec: Mutex<Option<(String, Arc<sherpa_onnx::OfflineRecognizer>)>>,
    }

    fn threads() -> i32 {
        std::thread::available_parallelism().map(|n| n.get().clamp(2, 8) as i32).unwrap_or(4)
    }

    fn file(dir: &Path, name: &str) -> Option<String> {
        Some(dir.join(name).to_string_lossy().into_owned())
    }

    /// The model file in `dir` that is there: the int8 build when present.
    fn pick(dir: &Path, stem: &str) -> Option<String> {
        let int8 = dir.join(format!("{stem}.int8.onnx"));
        if int8.exists() {
            return Some(int8.to_string_lossy().into_owned());
        }
        file(dir, &format!("{stem}.onnx"))
    }

    pub fn config(dir: &Path, f: Family) -> sherpa_onnx::OfflineRecognizerConfig {
        let mut c = sherpa_onnx::OfflineRecognizerConfig::default();
        c.model_config.num_threads = threads();
        c.model_config.provider = Some("cpu".into());
        c.model_config.debug = false;
        match f {
            Family::NemoTransducer => {
                c.model_config.transducer.encoder = pick(dir, "encoder");
                c.model_config.transducer.decoder = pick(dir, "decoder");
                c.model_config.transducer.joiner = pick(dir, "joiner");
                c.model_config.tokens = file(dir, "tokens.txt");
                c.model_config.model_type = Some("nemo_transducer".into());
                c.decoding_method = Some("greedy_search".into());
            }
            Family::Qwen3 => {
                c.model_config.qwen3_asr.conv_frontend = pick(dir, "conv_frontend");
                c.model_config.qwen3_asr.encoder = pick(dir, "encoder");
                c.model_config.qwen3_asr.decoder = pick(dir, "decoder");
                c.model_config.qwen3_asr.tokenizer = file(dir, "tokenizer");
                c.model_config.qwen3_asr.max_new_tokens = 256;
            }
        }
        c
    }

    impl OnnxAsr {
        fn recognizer(&self, dir: &Path, f: Family) -> Result<Arc<sherpa_onnx::OfflineRecognizer>> {
            if !dir.is_dir() {
                anyhow::bail!("Speech model not downloaded yet. Open Settings → Voice and download it.");
            }
            let key = dir.to_string_lossy().to_string();
            let mut g = self.rec.lock();
            if let Some((k, r)) = g.as_ref() {
                if *k == key {
                    return Ok(r.clone());
                }
            }
            *g = None; // free the old model before loading the next
            let t = std::time::Instant::now();
            let r = Arc::new(sherpa_onnx::OfflineRecognizer::create(&config(dir, f)).ok_or_else(|| anyhow!("couldn't load the speech model in {key}"))?);
            log::info!("onnx speech model loaded in {} ms", t.elapsed().as_millis());
            *g = Some((key, r.clone()));
            Ok(r)
        }

        pub fn load(&self, dir: &Path, f: Family) -> Result<()> {
            self.recognizer(dir, f).map(|_| ())
        }

        pub fn is_loaded(&self) -> bool {
            self.rec.lock().is_some()
        }

        pub fn unload(&self) -> bool {
            self.rec.lock().take().is_some()
        }

        /// One clip (16 kHz mono) → text. `hotwords` (the user's dictionary words) bias the
        /// transducer's search where the model supports it.
        pub fn transcribe(&self, dir: &Path, f: Family, samples: &[f32]) -> Result<String> {
            let r = self.recognizer(dir, f)?;
            let s = r.create_stream();
            // a little trailing silence lets the transducer flush its last word
            let mut buf = samples.to_vec();
            buf.extend(std::iter::repeat_n(0.0f32, crate::audio::TARGET_RATE as usize / 2));
            s.accept_waveform(crate::audio::TARGET_RATE as i32, &buf);
            r.decode(&s);
            let res = s.get_result().ok_or_else(|| anyhow!("no result from the speech model"))?;
            Ok(clean_text(&res.text))
        }
    }
}

#[cfg(not(all(target_os = "macos", feature = "diarize")))]
mod imp {
    use super::*;

    #[derive(Default)]
    pub struct OnnxAsr;

    impl OnnxAsr {
        pub fn load(&self, _dir: &Path, _f: Family) -> Result<()> {
            anyhow::bail!("This build can't run this speech model. Choose a Whisper model in Settings → Voice.")
        }
        pub fn is_loaded(&self) -> bool {
            false
        }
        pub fn unload(&self) -> bool {
            false
        }
        pub fn transcribe(&self, _dir: &Path, _f: Family, _samples: &[f32]) -> Result<String> {
            anyhow::bail!("This build can't run this speech model. Choose a Whisper model in Settings → Voice.")
        }
    }
}

pub use imp::OnnxAsr;

/// Where the voice is in a clip, by a neural voice-activity model (Silero VAD through
/// sherpa-onnx; `audio::voiced_ms` is the energy rule used everywhere else). Energy can't tell
/// typing, a fan or a bump from a voice; this model can, so a recording without speech is never
/// handed to Whisper, which would write a sentence for it ("And I'll see you next time.").
#[cfg(all(target_os = "macos", feature = "diarize"))]
pub mod vad {
    use parking_lot::Mutex;
    use std::path::Path;

    /// Silero's frame: 32 ms at 16 kHz.
    const WINDOW: usize = 512;

    /// The model itself (1.8 MB, MIT; see silero_vad.LICENSE next to this file), shipped inside
    /// the app so the check works offline from the first clip.
    pub const MODEL: &[u8] = include_bytes!("silero_vad.onnx");
    pub const MODEL_SHA256: &str = "a35ebf52fd3ce5f1469b2a36158dba761bc47b973ea3382b3186ca15b1f5af28";
    /// Silero's default speech-probability cut. On Flo's bench it finds 0 ms of speech in typing,
    /// fans, a hum and a bump, and at least 660 ms in every spoken clip down to -45 dBFS.
    pub const THRESHOLD: f32 = 0.5;

    /// The model as a file in `dir` (the speech models' folder; sherpa-onnx loads from a path),
    /// written on first use and again if it isn't the shipped one.
    pub fn model_file(dir: &Path) -> Option<std::path::PathBuf> {
        let p = dir.join(".silero_vad.onnx");
        if p.metadata().map(|m| m.len()).ok() != Some(MODEL.len() as u64) {
            std::fs::write(&p, MODEL).ok()?;
        }
        Some(p)
    }

    /// Is there a voice in this clip (already trimmed and brought to a normal level)? None when
    /// the model can't run: the caller then goes by the energy rule alone, as before.
    pub fn has_speech(dir: &Path, samples: &[f32]) -> Option<bool> {
        Some(!speech_spans(&model_file(dir)?, samples, THRESHOLD)?.is_empty())
    }

    static DETECTOR: Mutex<Option<(String, sherpa_onnx::VoiceActivityDetector)>> = Mutex::new(None);

    /// Speech stretches in `samples` (16 kHz mono) as sample ranges, or None when the model can't
    /// be loaded. `threshold` is Silero's speech probability cut (0.5 is its default).
    pub fn speech_spans(model: &Path, samples: &[f32], threshold: f32) -> Option<Vec<(usize, usize)>> {
        let key = format!("{}@{threshold}", model.display());
        let mut g = DETECTOR.lock();
        if g.as_ref().is_none_or(|(k, _)| *k != key) {
            let mut c = sherpa_onnx::VadModelConfig::default();
            c.silero_vad.model = Some(model.to_string_lossy().to_string());
            c.silero_vad.threshold = threshold;
            c.silero_vad.min_silence_duration = 0.3;
            c.silero_vad.min_speech_duration = 0.1;
            c.silero_vad.window_size = WINDOW as i32;
            c.silero_vad.max_speech_duration = 120.0;
            c.sample_rate = crate::audio::TARGET_RATE as i32;
            c.num_threads = 1;
            *g = Some((key, sherpa_onnx::VoiceActivityDetector::create(&c, 130.0)?));
        }
        let (_, d) = g.as_ref()?;
        d.reset();
        d.clear();
        for w in samples.chunks(WINDOW) {
            if w.len() == WINDOW {
                d.accept_waveform(w);
            } else {
                // the last, short frame padded with silence
                let mut last = w.to_vec();
                last.resize(WINDOW, 0.0);
                d.accept_waveform(&last);
            }
        }
        d.flush();
        let mut out = vec![];
        while let Some(seg) = d.front() {
            let start = seg.start().max(0) as usize;
            out.push((start.min(samples.len()), (start + seg.n().max(0) as usize).min(samples.len())));
            drop(seg);
            d.pop();
        }
        Some(out)
    }

    /// Free the model (with the speech models, when Flo has been idle).
    pub fn unload() {
        *DETECTOR.lock() = None;
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn noise(n: usize, level: f32, seed: u32) -> Vec<f32> {
            let mut x = seed;
            (0..n)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    ((x as f32 / u32::MAX as f32) * 2.0 - 1.0) * level
                })
                .collect()
        }

        #[test]
        fn the_shipped_model_is_the_pinned_one() {
            use sha2::{Digest, Sha256};
            let hex: String = Sha256::digest(MODEL).iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(hex, MODEL_SHA256);
        }

        #[test]
        fn sound_without_a_voice_has_no_speech() {
            let dir = std::env::temp_dir().join(format!("flo-vad-test-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            // a fan, typing (short loud clicks), a hum, digital silence: energy calls some of these
            // speech, the voice-activity model none
            let fan = noise(16_000 * 3, 0.05, 7);
            let mut typing = noise(16_000 * 3, 0.001, 9);
            for k in 0..10 {
                for (i, v) in noise(160, 0.3, 11 + k).into_iter().enumerate() {
                    typing[4_000 + k as usize * 4_000 + i] += v;
                }
            }
            let hum: Vec<f32> = (0..16_000 * 3).map(|i| (i as f32 * 0.047).sin() * 0.1).collect();
            assert!(crate::audio::voiced_ms(&typing) > 0, "the energy rule hears typing as speech");
            for (name, clip) in [("fan", fan), ("typing", typing), ("hum", hum), ("silence", vec![0.0; 16_000 * 2])] {
                assert_eq!(has_speech(&dir, &clip), Some(false), "{name}");
                assert_eq!(speech_spans(&model_file(&dir).unwrap(), &clip, THRESHOLD), Some(vec![]), "{name}");
            }
            // the file is written once and reused; a damaged copy is replaced
            let f = model_file(&dir).unwrap();
            std::fs::write(&f, b"broken").unwrap();
            assert_eq!(std::fs::metadata(model_file(&dir).unwrap()).unwrap().len(), MODEL.len() as u64);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qwen_language_prefix_is_dropped() {
        assert_eq!(clean_text("language Hindi<asr_text>कल मीटिंग है।"), "कल मीटिंग है।");
        assert_eq!(clean_text(" Send it. "), "Send it.");
    }

    /// Raw output and decode time of an ONNX model on the bench clips, outside the dictation
    /// pipeline: FLO_ONNX_MODEL=<model folder> FLO_DICT_MANIFEST=…/manifest.json
    /// cargo test --release --lib onnx_probe -- --ignored --nocapture
    #[cfg(all(target_os = "macos", feature = "diarize", feature = "local-stt"))]
    #[test]
    #[ignore]
    fn onnx_probe() {
        let (Ok(dir), Ok(man)) = (std::env::var("FLO_ONNX_MODEL"), std::env::var("FLO_DICT_MANIFEST")) else {
            eprintln!("set FLO_ONNX_MODEL and FLO_DICT_MANIFEST");
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        let f = crate::stt::onnx_family(&dir).expect("an ONNX model folder");
        let asr = OnnxAsr::default();
        let t = std::time::Instant::now();
        asr.load(&dir, f).unwrap();
        println!("load {} ms", t.elapsed().as_millis());
        let clips: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(man).unwrap()).unwrap();
        let mut rtf = vec![];
        for c in &clips {
            let s = crate::stt::bench::read_wav(c["wav"].as_str().unwrap());
            let t = std::time::Instant::now();
            let text = asr.transcribe(&dir, f, &s).unwrap();
            let ms = t.elapsed().as_millis();
            let secs = s.len() as f32 / 16_000.0;
            rtf.push(ms as f32 / 1000.0 / secs);
            println!("{:9} {:4.1}s {:5} ms | {text}", c["name"].as_str().unwrap(), secs, ms);
        }
        rtf.sort_by(|a, b| a.total_cmp(b));
        println!("RTF p50 {:.3} (decode time / audio time); RAM {:?} MB", rtf[rtf.len() / 2], crate::stt::bench::footprint_mb());
    }

    #[test]
    fn language_coverage() {
        assert!(hears(Family::NemoTransducer, "en"));
        assert!(!hears(Family::NemoTransducer, "hi"));
        assert!(!hears(Family::NemoTransducer, "hi-en"));
        assert!(hears(Family::Qwen3, "hi"));
        assert!(hears(Family::Qwen3, "hi-en"));
        assert!(!hears(Family::Qwen3, "gu"));
    }
}
