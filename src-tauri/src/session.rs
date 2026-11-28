//! Push-to-talk sessions: dictation (speak → clean text pasted) and assistant (speak → action).
use crate::audio::{self, Recorder};
use crate::egress::Purpose;
use crate::llm::{self, ChatRequest, LlmConfig};
use crate::model::*;
use crate::state::{ActiveSession, Shared};
use crate::{assistant, dictation, platform, prompts, settings as cfg, stt, text};
use anyhow::{anyhow, Result};
use std::time::Instant;

const MIN_HOLD_MS: u128 = 250;
/// a single push-to-talk recording never runs longer than this
const MAX_RECORDING_SECS: u64 = 120;
/// hands-free recordings may run longer
const MAX_HANDS_FREE_SECS: u64 = 600;

/// First-run setup's try-out is on screen. A dictation made while Flo's own window is in front is
/// then handed to that screen (final transcript event) instead of switching to the last other app
/// and pasting there, which is what normally happens when Flo is frontmost.
static SETUP_CAPTURE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_setup_capture(on: bool) {
    SETUP_CAPTURE.store(on, std::sync::atomic::Ordering::SeqCst);
}

/// Keep the text inside Flo (no app switch, no paste)? Only while setup asked for it and only when
/// Flo itself is the frontmost app, so dictating into another app during setup still pastes there.
fn keep_in_flo(capture: bool, front_pid: i32, own_pid: u32) -> bool {
    capture && front_pid > 0 && front_pid as u32 == own_pid
}

/// ctrl/fn + Space: keep listening after the keys are released.
pub fn lock(st: &Shared, mode: Mode) {
    use std::sync::atomic::Ordering;
    let mut g = st.session.lock();
    match g.as_mut() {
        Some(s) => {
            s.locked = true;
            st.state(Phase::Listening, s.mode, Some("hands-free".into()));
        }
        None => st.lock_pending.store(true, Ordering::SeqCst), // start still in progress
    }
    let _ = mode;
}

/// `via_hotkey`: started by holding a key → if the key is already up when we're ready
/// (quick tap released during the ~300 ms start), cancel instead of recording forever.
pub fn start(st: &Shared, mode: Mode, via_hotkey: bool) -> Result<()> {
    if !st.signed_in.load(std::sync::atomic::Ordering::SeqCst) {
        crate::show_dashboard(&st.app, None);
        return Err(anyhow!("Sign in to Flo to start dictating."));
    }
    let mut guard = st.session.lock();
    if guard.is_some() {
        return Ok(());
    }
    // the microphone first: reading the selection (a Cmd+C round trip, up to 0.3 s when nothing is
    // selected) used to run before it, so an assistant command spoken right away lost its first word
    let t_press = Instant::now();
    let app = st.clone();
    let path = match mode {
        Mode::Assistant => "assistant",
        _ => "dictation",
    };
    let recorder = Recorder::start_as(path, move |rms| app.emit(ev::LEVEL, LevelEvent { rms }))
        .map_err(|e| anyhow!("Microphone unavailable ({e}). Allow Flo in System Settings → Privacy → Microphone."))?;
    let mic_ms = t_press.elapsed().as_millis();
    let front = st.target_app();
    // screen-aware vocabulary: read the words around the focus while the user talks (learning.rs)
    crate::learning::begin(st, &front.name);
    let selection = if mode == Mode::Assistant { platform::copy_selection() } else { None };
    log::info!("listening ({mode:?}): microphone open {mic_ms} ms after the key, ready {} ms", t_press.elapsed().as_millis());
    let s = st.settings();
    // speed: open the connection to the AI provider now (DNS + TLS, no data), so the request
    // sent after the key is released doesn't start with a handshake
    prewarm_llm(st, mode, &s);
    // the front window's text (accessibility first, OCR as a fallback), read while the user speaks
    let screen = if mode == Mode::Assistant && s.assistant_screen_context {
        let (s2, f2) = (s.clone(), front.clone());
        Some(tauri::async_runtime::spawn_blocking(move || crate::screen_ctx::capture(&s2, &f2, platform::permissions().screen)))
    } else {
        None
    };
    let locked = st.lock_pending.swap(false, std::sync::atomic::Ordering::SeqCst);
    if via_hotkey && !locked && !st.ptt_down.load(std::sync::atomic::Ordering::SeqCst) {
        // released while we were starting → it was a tap, not push-to-talk
        let _ = recorder.stop();
        st.state(Phase::Idle, mode, None);
        return Ok(());
    }
    let started = Instant::now();
    // speed: start loading the speech model now, in parallel with the user talking (the one the
    // clip will really go to: Auto with the Hinglish model chosen decodes with the general one)
    let local = s.stt_provider == "local";
    if local {
        stt::warm_in_background(st.whisper.clone(), &st.models_dir, &s);
    }
    // speed: transcribe finished sentences while still talking (dictation and assistant, on-device),
    // so on release only the last few seconds still need decoding
    let stream = (local && matches!(mode, Mode::Dictation | Mode::Assistant)).then(|| std::sync::Arc::new(crate::state::StreamBuf::default()));
    let stream_task = stream.clone().map(|buf| tauri::async_runtime::spawn(stream_while_talking(st.clone(), started, buf)));
    *guard = Some(ActiveSession { mode, recorder, front, selection, started, screen, locked, stream, stream_task });
    // emit while holding the lock so a concurrent cancel/stop can't be overtaken by "listening"
    st.state(Phase::Listening, mode, locked.then(|| "hands-free".to_string()));
    drop(guard);
    // watchdog: never record forever (hands-free gets longer)
    let st2 = st.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(MAX_RECORDING_SECS)).await;
        let state = st2.session.lock().as_ref().map(|s| (s.started == started, s.locked));
        let Some((true, locked)) = state else { return };
        if locked {
            tokio::time::sleep(std::time::Duration::from_secs(MAX_HANDS_FREE_SECS - MAX_RECORDING_SECS)).await;
            if st2.session.lock().as_ref().map(|s| s.started != started).unwrap_or(true) {
                return;
            }
        }
        log::warn!("recording hit its time limit — stopping");
        stop(st2).await;
    });
    Ok(())
}

pub fn switch_mode(st: &Shared, mode: Mode) {
    let mut g = st.session.lock();
    if let Some(s) = g.as_mut() {
        if s.mode != mode {
            s.mode = mode;
            if mode == Mode::Assistant && s.selection.is_none() {
                s.selection = platform::copy_selection();
            }
            st.state(Phase::Listening, mode, None);
            drop(g);
        }
    }
}

pub fn cancel(st: &Shared) {
    let mut g = st.session.lock();
    let mode = g.as_ref().map(|s| s.mode).unwrap_or(Mode::Dictation);
    if let Some(s) = g.take() {
        let _ = s.recorder.stop();
    }
    // always reset the island, even if there was nothing to cancel
    st.state(Phase::Idle, mode, None);
}

pub async fn stop(st: Shared) {
    let taken = st.session.lock().take();
    let Some(sess) = taken else {
        // nothing recording (e.g. start was cancelled) → make sure the island isn't left spinning
        if st.meeting.lock().is_none() {
            st.state(Phase::Idle, Mode::Dictation, None);
        }
        return;
    };
    let mode = sess.mode;
    if sess.started.elapsed().as_millis() < MIN_HOLD_MS {
        let _ = sess.recorder.stop();
        st.state(Phase::Idle, mode, None);
        return;
    }
    if let Err(e) = finish(&st, sess).await {
        log::warn!("session failed: {e:#}");
        st.finish(Phase::Error, mode, Some(e.to_string()));
    }
}

/// Background transcriber for a dictation: commits each sentence at a natural pause, so on release
/// only the last few seconds still need transcribing.
async fn stream_while_talking(st: Shared, started: Instant, buf: std::sync::Arc<crate::state::StreamBuf>) {
    use crate::livetx::{Segmenter, SLICE_MS};
    use std::sync::atomic::Ordering;
    let mut seg = Segmenter::default();
    let mut context = String::new();
    loop {
        tokio::time::sleep(std::time::Duration::from_millis(SLICE_MS)).await;
        if buf.stop.load(Ordering::SeqCst) {
            break;
        }
        let slice = {
            let g = st.session.lock();
            match g.as_ref() {
                Some(s) if s.started == started => s.recorder.take_samples(),
                _ => break,
            }
        };
        let ready = dictation::on_slice(&mut seg, &mut buf.pending.lock(), &slice);
        if let Some(audio_now) = ready {
            let secs = audio_now.len() as f32 / audio::TARGET_RATE as f32;
            if let Ok(t) = transcribe_with_prompt(&st, audio_now, &context).await {
                if dictation::keep_chunk(&t, secs) {
                    context = text::truncate_chars(&t, 200);
                    buf.committed.lock().push(t.trim().to_string());
                }
            }
        }
    }
}

async fn finish(st: &Shared, sess: ActiveSession) -> Result<()> {
    let ActiveSession { mode, recorder, front, selection, started, screen, stream, stream_task, .. } = sess;
    let duration_ms = started.elapsed().as_millis() as u64;
    let released = Instant::now();
    // the notch flips to "transcribing" the instant the key is released — before we wait on the
    // background decoder or stop the mic — so release always feels immediate
    st.state(Phase::Transcribing, mode, None);
    // the microphone closes the moment the key is up: the background transcriber can no longer
    // take samples (the session is gone), so what the recorder holds is the tail, whatever it does
    if let Some(buf) = &stream {
        buf.stop.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    let tail = tokio::task::spawn_blocking(move || recorder.stop()).await?;
    // let the background transcriber finish the sentence it's on, then take what's left
    if let Some(t) = stream_task {
        let _ = t.await;
    }
    let mut samples = stream.as_ref().map(|b| std::mem::take(&mut *b.pending.lock())).unwrap_or_default();
    samples.extend(tail);
    let committed: Vec<String> = stream.as_ref().map(|b| b.committed.lock().clone()).unwrap_or_default();
    // require real speech; a silent hold must never paste a hallucinated sentence
    let tail_voiced = audio::voiced_ms(&samples);
    if committed.is_empty() && tail_voiced < dictation::MIN_TAIL_VOICED_MS {
        match silent_hold(duration_ms, audio::is_digital_silence(&samples)) {
            SilentHold::Ignore => {
                // ctrl held a moment for a shortcut (or ctrl-click) and let go: not a dictation
                log::info!("short silent hold ({duration_ms} ms): nothing to transcribe");
                st.state(Phase::Idle, mode, None);
                return Ok(());
            }
            SilentHold::MicSilent => {
                let dev = audio::last_device_name();
                return Err(if dev.is_empty() {
                    anyhow!("The microphone sent only silence. Choose a working one in System Settings → Sound → Input.")
                } else {
                    anyhow!("{dev} sends no sound. Choose another microphone in System Settings → Sound → Input.")
                });
            }
            SilentHold::NoSpeech => return Err(anyhow!("I didn't hear anything. Check the microphone in System Settings → Sound.")),
        }
    }
    st.state(Phase::Transcribing, mode, None);
    let t0 = Instant::now();
    let secs = samples.len() as f32 / audio::TARGET_RATE as f32;
    let tail = if tail_voiced >= dictation::MIN_TAIL_VOICED_MS {
        let ctx = committed.last().map(|c| text::truncate_chars(c, 200)).unwrap_or_default();
        tokio::time::timeout(std::time::Duration::from_secs(60), transcribe_with_prompt(st, samples, &ctx))
            .await
            .map_err(|_| anyhow!("Transcription took too long. Try a smaller speech model in Settings → Voice."))??
    } else {
        String::new()
    };
    let raw = match dictation::final_transcript(committed, tail, secs) {
        Ok(raw) => raw,
        Err(dictation::Empty::Hallucination) => return Err(anyhow!("Didn't catch that. Try speaking a bit longer.")),
        Err(dictation::Empty::Degenerate) => {
            return Err(anyhow!("The speech model got stuck repeating itself. Try again, or pick a different speech model in Settings → Voice."))
        }
    };
    st.emit(ev::TRANSCRIPT, TranscriptEvent { text: raw.clone(), is_final: false });

    match mode {
        Mode::Dictation if keep_in_flo(SETUP_CAPTURE.load(std::sync::atomic::Ordering::SeqCst), platform::frontmost_app().pid, std::process::id()) => {
            // setup's try-out: the words land in Flo's own box via the event; nothing is pasted
            let final_text = cleanup(st, &raw, "Flo").await;
            st.emit(ev::TRANSCRIPT, TranscriptEvent { text: final_text, is_final: true });
            st.finish(Phase::Done, mode, None);
        }
        Mode::Dictation | Mode::Meeting => {
            let final_text = cleanup(st, &raw, &front.name).await;
            platform::activate_app(front.pid);
            let ft = final_text.clone();
            tokio::task::spawn_blocking(move || platform::paste_text(&ft)).await??;
            save(st, mode, &front.name, &raw, &final_text, duration_ms, t0.elapsed().as_millis() as u64);
            crate::corrections::track(st.clone(), final_text.clone(), front.name.clone());
            st.emit(ev::TRANSCRIPT, TranscriptEvent { text: final_text, is_final: true });
            st.finish(Phase::Done, mode, None);
        }
        Mode::Assistant => {
            st.state(Phase::Thinking, mode, None);
            let stt_ms = t0.elapsed().as_millis();
            let t_screen = Instant::now();
            // read while the user spoke; a read still going (a slow OCR) may not hold the answer long
            let screen_text = match screen {
                Some(h) => tokio::time::timeout(SCREEN_WAIT, h).await.ok().and_then(|r| r.ok()).flatten(),
                None => None,
            };
            // a misheard name on screen is fixed before the assistant reads the request
            let raw = crate::learning::correct(&raw, &crate::learning::prepare(st, &front.name).terms).0;
            crate::learning::on_assistant_query(st, &raw, &front.name);
            let heard_ms = released.elapsed().as_millis();
            // where the time before the AI went (never the words): closing the mic and the
            // background decoder, the speech model on what was left, the screen read still running
            log::info!(
                "assistant: heard in {heard_ms} ms (mic + queued speech {} ms, speech model {stt_ms} ms, waited {} ms for the screen)",
                (heard_ms).saturating_sub(stt_ms + t_screen.elapsed().as_millis()),
                t_screen.elapsed().as_millis()
            );
            let mut resp = assistant::run(st, &raw, selection, &front, screen_text).await?;
            // the number that matters to the user: key up → answer on screen (never the words)
            log::info!("assistant: key release → answer {} ms (speech + screen {heard_ms} ms)", released.elapsed().as_millis());
            save(st, mode, &front.name, &raw, &resp.reply, duration_ms, t0.elapsed().as_millis() as u64);
            assistant::log_exchange(st, &mut resp, "notch");
            st.emit(ev::ASSISTANT, resp);
            st.finish(Phase::Done, mode, None);
        }
    }
    Ok(())
}

/// The longest a dictation waits for the AI polish before the locally cleaned text is pasted:
/// 1.5 s for a sentence, up to 2.5 s for a paragraph (longer text takes the model longer to write).
pub fn cleanup_budget(words: usize) -> std::time::Duration {
    std::time::Duration::from_millis((900 + 40 * words as u64).clamp(1500, 2500))
}

/// Open the connection the session's AI request will use (see `Egress::prewarm`): the assistant
/// always asks the AI; a dictation only when AI cleanup is on. Local models need no warm-up.
fn prewarm_llm(st: &Shared, mode: Mode, s: &Settings) {
    let (purpose, cloud_allowed) = match mode {
        Mode::Assistant => (Purpose::Assistant, s.assistant_cloud_allowed),
        Mode::Dictation if s.cleanup_enabled => (Purpose::Cleanup, cfg::is_cloud_llm(&s.llm_provider)),
        _ => return,
    };
    let Some(url) = llm::warm_url(&LlmConfig::from_settings(s)) else { return };
    let st = st.clone();
    tauri::async_runtime::spawn(async move {
        st.egress.prewarm(&url, purpose, cloud_allowed).await;
    });
}

/// Longest wait, after the key is released, for the screen read that started when it went down.
const SCREEN_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);

#[derive(Debug, PartialEq)]
enum SilentHold {
    /// too short to have been a dictation: go back to idle quietly
    Ignore,
    /// the input device delivered zeros
    MicSilent,
    /// a real recording with sound but no speech
    NoSpeech,
}

/// What a hold without any speech was. Holding ⌃ briefly for a shortcut, then letting go, used to
/// end in an "I didn't hear anything" error every time.
fn silent_hold(duration_ms: u64, digital_silence: bool) -> SilentHold {
    if digital_silence && duration_ms >= 1_000 {
        SilentHold::MicSilent
    } else if duration_ms < 1_500 {
        SilentHold::Ignore
    } else {
        SilentHold::NoSpeech
    }
}

fn save(st: &Shared, mode: Mode, app: &str, raw: &str, final_text: &str, duration_ms: u64, latency_ms: u64) {
    let d = Dictation {
        id: crate::db::new_id(),
        created_at: chrono::Local::now().to_rfc3339(),
        app: if app.is_empty() { "Unknown".into() } else { app.into() },
        mode,
        raw_text: raw.into(),
        final_text: final_text.into(),
        words: text::word_count(if mode == Mode::Assistant { raw } else { final_text }),
        duration_ms,
        latency_ms,
    };
    if let Err(e) = st.db.insert_dictation(&d) {
        log::error!("save dictation: {e}");
    }
}

/// STT with the configured provider. Personal dictionary words are passed as a prompt hint.
/// Same, with extra context (e.g. the previous sentence in a meeting) for better continuity.
/// Dictation, the assistant and hands-free mode: Hindi / Hinglish speech is typed the way Settings →
/// Voice → "Hindi when you dictate" says (Hinglish in Roman letters by default), never as the
/// speech model's English translation.
pub async fn transcribe_with_prompt(st: &Shared, samples: Vec<f32>, context: &str) -> Result<String> {
    let hindi = stt::HindiScript::from_setting(&st.settings().dictation_hindi);
    transcribe_in(st, samples, context, None, hindi).await
}

/// `lang_override` forces a language ("hi"/"gu"/…) instead of the user's setting (meetings lock it).
/// Hindi stays in Devanagari: meeting notes write it their own way (`meetpipe::render_hindi`).
pub async fn transcribe_lang(st: &Shared, samples: Vec<f32>, context: &str, lang_override: Option<String>) -> Result<String> {
    transcribe_in(st, samples, context, lang_override, stt::HindiScript::Devanagari).await
}

async fn transcribe_in(st: &Shared, samples: Vec<f32>, context: &str, lang_override: Option<String>, hindi: stt::HindiScript) -> Result<String> {
    let s = st.settings();
    // learned words bias the speech model; newest first and bounded (Whisper keeps ~224 prompt tokens)
    let vocab: Vec<String> = st.db.list_dictionary_recent().unwrap_or_default().into_iter().map(|d| d.replacement.unwrap_or(d.word)).collect();
    let prompt = dictation::stt_prompt(&vocab, context);
    if s.stt_provider == "local" {
        let path = stt::model_path(&st.models_dir, &s.stt_model).ok_or_else(|| anyhow!("Unknown speech model {}", s.stt_model))?;
        let w = st.whisper.clone();
        *w.auto_langs.lock() = stt::allowed_languages(&s.auto_languages);
        let lang = lang_override.clone().unwrap_or_else(|| s.language.clone());
        tokio::task::spawn_blocking(move || w.dictate_as(&path, &samples, &lang, &prompt, hindi).map(|h| h.text)).await?
    } else {
        // cloud STT bills per second of audio → drop leading/trailing silence
        let samples = audio::trim_silence(&samples);
        let key = crate::secrets::get_api_key_async(&s.stt_provider)
            .await?
            .ok_or_else(|| anyhow!("No API key for {}. Add it in Settings → AI.", s.stt_provider))?;
        let lang = lang_override.unwrap_or_else(|| s.language.clone());
        let text = stt::transcribe_cloud(&st.egress, &s.stt_provider, &s.stt_model, &key, &samples, &lang, &prompt).await?;
        // Gujarati in Gujarati script, whatever script the engine wrote it in
        let text = stt::cloud_script(&text, &lang, &stt::allowed_languages(&s.auto_languages));
        // and Hindi in Roman letters when that's how the user wants it typed
        Ok(dictation::cloud_hindi(&text, &lang, hindi))
    }
}

/// Clean a dictation for `app` with what Flo learned: misheard screen / dictionary terms corrected
/// first (local, a few ms), screen terms and the app's style as hints for the AI cleanup, then the
/// app's one local style rule (learning.rs).
async fn cleanup(st: &Shared, raw: &str, app: &str) -> String {
    let learned = crate::learning::prepare(st, app);
    let t0 = Instant::now();
    let (fixed, fixes) = crate::learning::correct(raw, &learned.terms);
    if !fixes.is_empty() {
        log::info!("learning: {} screen/dictionary fixes in {} µs ({} terms)", fixes.len(), t0.elapsed().as_micros(), learned.terms.len());
    }
    crate::learning::note_fixes(&fixes);
    let out = cleanup_text(st, &fixed, app, &learned).await;
    // the AI may respell a term it didn't know: put the screen spelling back
    let out = crate::learning::correct(&out, &learned.terms).0;
    match &learned.style {
        Some(style) => crate::learning::apply_style_local(&out, style),
        None => out,
    }
}

async fn cleanup_text(st: &Shared, raw: &str, app: &str, learned: &crate::learning::Prepared) -> String {
    let s = st.settings();
    let entries = st.db.list_dictionary_recent().unwrap_or_default();
    let dict: Vec<(String, String)> = entries.iter().filter_map(|d| d.replacement.clone().map(|r| (d.word.clone(), r))).collect();
    let vocab: Vec<String> = entries.iter().map(|d| d.replacement.clone().unwrap_or_else(|| d.word.clone())).collect();
    // the user's fixes are applied last, after any cleanup, so nothing can undo them
    let final_pass = |t: String| text::apply_dictionary(&t, &dict);
    let base = text::apply_dictionary(&text::tidy_transcript(raw), &dict);
    let cfg = LlmConfig::from_settings(&s);
    // "Translate to English": the accurate Hinglish transcript, translated by the AI
    if dictation::wants_translation(&s.dictation_hindi, &base) {
        if !cfg.is_configured() {
            st.toast("info", "Translating Hindi into English needs an AI model (Settings → AI). Typed what you said instead.");
            return dictation::local_cleanup(raw, &dict);
        }
        let system = prompts::translate_dictation_system(app, &vocab);
        let req = ChatRequest {
            system: &system,
            user: &base,
            image_b64: None,
            json: false,
            purpose: Purpose::Cleanup,
            cloud_allowed: cfg::is_cloud_llm(&s.llm_provider),
            max_tokens: (text::word_count(&base) * 3 + 40).min(2000),
        };
        return match tokio::time::timeout(std::time::Duration::from_millis(5000), llm::chat(&st.egress, &cfg, req)).await {
            Ok(Ok(out)) if !out.trim().is_empty() => final_pass(text::strip_ai_dashes(&text::strip_llm_wrapping(&out))),
            other => {
                let why = match other {
                    Ok(Err(e)) => e.to_string(),
                    Err(_) => "it took too long".into(),
                    Ok(Ok(_)) => "the AI returned nothing".into(),
                };
                log::warn!("dictation translation failed: {why}");
                st.toast("info", format!("Couldn't translate into English ({why}). Typed what you said instead."));
                dictation::local_cleanup(raw, &dict)
            }
        };
    }
    // free local pass unless the transcript actually needs the LLM (fillers, corrections, long text)
    // (a short clip whose only flaws are fillers and repeats is fixed by the local rules: no wait)
    if !s.cleanup_enabled || !cfg.is_configured() || text::local_cleanup_suffices(&base) {
        return dictation::local_cleanup(raw, &dict);
    }
    let mut system = prompts::cleanup_system_with(app, &vocab, &dict, &learned.hints, learned.style_hint.as_deref());
    // short personal style notes ride along; long ones would cost tokens on every dictation
    let sp = s.system_prompt.trim();
    if !sp.is_empty() && sp.len() <= 300 {
        system.push_str(&format!(" Style: {sp}"));
    }
    let req = ChatRequest {
        system: &system,
        user: &base,
        image_b64: None,
        json: false,
        purpose: Purpose::Cleanup,
        cloud_allowed: cfg::is_cloud_llm(&s.llm_provider),
        // output ≈ input length; ~1.4 tokens/word + headroom
        max_tokens: (text::word_count(&base) * 2 + 40).min(2000),
    };
    // speed: AI polish gets 1.5-2.5 s depending on the clip's length; past that the locally
    // cleaned text is pasted right away (dropping the wait also drops the request)
    let words = text::word_count(&base);
    let budget = cleanup_budget(words as usize);
    let t_ai = Instant::now();
    let polished = tokio::time::timeout(budget, llm::chat(&st.egress, &cfg, req)).await;
    match &polished {
        Ok(Ok(_)) => log::info!("cleanup: AI polish added {} ms ({words} words)", t_ai.elapsed().as_millis()),
        Ok(Err(_)) => {}
        Err(_) => log::info!("cleanup: AI polish not ready in {} ms ({words} words): pasted the local cleanup", budget.as_millis()),
    }
    match polished {
        Ok(Ok(out)) => {
            let out = final_pass(text::strip_ai_dashes(&text::strip_llm_wrapping(&out)));
            // guard against the model answering instead of cleaning
            let (a, b) = (text::word_count(&base) as f32, text::word_count(&out) as f32);
            if out.is_empty() || b > a * 1.8 + 8.0 {
                final_pass(text::basic_cleanup(&base))
            } else {
                out
            }
        }
        Ok(Err(e)) => {
            log::warn!("cleanup LLM failed: {e}");
            st.toast("info", format!("AI cleanup skipped: {e}"));
            final_pass(text::basic_cleanup(&base))
        }
        Err(_) => final_pass(text::basic_cleanup(&base)),
    }
}

#[cfg(test)]
mod tests {
    use super::keep_in_flo;

    #[test]
    fn setup_capture_keeps_text_in_flo_only_when_flo_is_in_front() {
        let me = 4242;
        assert!(keep_in_flo(true, me as i32, me));
        // another app in front: paste there as usual
        assert!(!keep_in_flo(true, 999, me));
        // setup not asking: never swallow a dictation
        assert!(!keep_in_flo(false, me as i32, me));
        // unknown front app
        assert!(!keep_in_flo(true, 0, me));
        assert!(!keep_in_flo(true, -1, me));
    }

    #[test]
    fn setup_capture_flag_toggles() {
        use std::sync::atomic::Ordering;
        super::set_setup_capture(true);
        assert!(super::SETUP_CAPTURE.load(Ordering::SeqCst));
        super::set_setup_capture(false);
        assert!(!super::SETUP_CAPTURE.load(Ordering::SeqCst));
    }
}

#[cfg(test)]
mod silent_hold_tests {
    use super::*;

    #[test]
    fn a_short_dictation_waits_less_for_the_ai_than_a_long_one() {
        assert_eq!(cleanup_budget(4).as_millis(), 1500);
        assert_eq!(cleanup_budget(15).as_millis(), 1500);
        assert_eq!(cleanup_budget(30).as_millis(), 2100);
        assert_eq!(cleanup_budget(41).as_millis(), 2500);
        assert_eq!(cleanup_budget(400).as_millis(), 2500, "never longer than before");
    }

    #[test]
    fn short_silent_holds_are_ignored_not_errors() {
        assert_eq!(silent_hold(400, false), SilentHold::Ignore);
        assert_eq!(silent_hold(1_200, false), SilentHold::Ignore);
        assert_eq!(silent_hold(600, true), SilentHold::Ignore);
        assert_eq!(silent_hold(3_000, false), SilentHold::NoSpeech);
        assert_eq!(silent_hold(1_200, true), SilentHold::MicSilent);
    }
}
