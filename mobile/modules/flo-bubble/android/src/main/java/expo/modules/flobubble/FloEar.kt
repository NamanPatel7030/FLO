package expo.modules.flobubble

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.SystemClock
import android.speech.RecognitionListener
import android.speech.RecognitionService
import android.speech.SpeechRecognizer

/**
 * One open recognizer, behind an interface so the service doesn't care which one it is (and so debug
 * builds can swap in a scripted one, see FloDebug).
 */
internal interface Ear {
  /** Audio stays on the phone. */
  val onDevice: Boolean
  /** For diagnostics: "on-device", "default" or the service's package. */
  val name: String
  fun start(intent: Intent): Boolean
  /** Stop hearing; the final result still arrives. */
  fun stop()
  /** Cancel and let go of the microphone. */
  fun close()
}

private class SystemEar(private val r: SpeechRecognizer, override val onDevice: Boolean, override val name: String) : Ear {
  override fun start(intent: Intent): Boolean = runCatching { r.startListening(intent) }.isSuccess
  override fun stop() { runCatching { r.stopListening() } }
  override fun close() {
    runCatching { r.cancel() }
    runCatching { r.destroy() }
  }
}

/**
 * Which recognizer to use, in order. Phones ship several speech services and the "default" one is
 * often not the best (or not set at all: createSpeechRecognizer then fails with ERROR_CLIENT):
 *
 * - Online: Google's recognizer first (the Google app on older phones, "Speech Recognition & Synthesis
 *   from Google" on newer ones). It recognises Hindi, Gujarati and Indian English without a language
 *   pack to download and is the most accurate for mixed Hindi/English; a phone maker's own default
 *   often isn't. Then the phone's default, then any other service, then on-device as a last resort.
 * - Offline, or "Always on-device": the on-device recognizer first, then the rest asked to stay offline.
 *
 * A recognizer that refused to work (no permission, no such language, not answering) is skipped for a
 * while, so the next dictation starts on one that works.
 */
internal object FloEars {
  const val GOOGLE_APP = "com.google.android.googlequicksearchbox"
  const val GOOGLE_SPEECH = "com.google.android.tts"
  private const val SKIP_MS = 10 * 60_000L

  /** [component] null = the phone's default recognizer. */
  class Candidate(val component: ComponentName?, val onDevice: Boolean) {
    val key: String get() = if (onDevice) "on-device" else component?.packageName ?: "default"
  }

  private val skipUntil = HashMap<String, Long>()

  /** [lang]: the language it failed on (a recognizer without Hindi is still fine for English). */
  @Synchronized fun markBad(c: Candidate, lang: String?) { skipUntil["${c.key}|$lang"] = SystemClock.elapsedRealtime() + SKIP_MS }

  @Synchronized private fun bad(now: Long, lang: String?): Set<String> {
    skipUntil.entries.removeAll { it.value <= now }
    return skipUntil.keys.filter { it.substringAfter('|') == lang.toString() }.map { it.substringBefore('|') }.toSet()
  }

  @Synchronized fun forgetBad() = skipUntil.clear()

  fun onDeviceAvailable(c: Context): Boolean =
    Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && runCatching { SpeechRecognizer.isOnDeviceRecognitionAvailable(c) }.getOrDefault(false)

  /** Packages on this phone that offer speech recognition. */
  fun services(c: Context): List<ComponentName> = runCatching {
    @Suppress("DEPRECATION")
    c.packageManager.queryIntentServices(Intent(RecognitionService.SERVICE_INTERFACE), 0)
      .mapNotNull { it.serviceInfo?.let { s -> ComponentName(s.packageName, s.name) } }
  }.getOrDefault(emptyList())

  /**
   * The order to try (pure, unit-tested). [packages]: recognition services found, [onDevice]: the
   * phone has an on-device recognizer, [preferDevice]: offline or "Always on-device", [bad]: keys that
   * failed recently. Returns keys: a package name, "default" or "on-device". Never empty unless the
   * phone has no recognizer at all: recently failed ones go last instead of being dropped.
   */
  fun order(packages: List<String>, onDevice: Boolean, preferDevice: Boolean, hasDefault: Boolean, bad: Set<String>): List<String> {
    val out = ArrayList<String>()
    fun add(k: String) { if (k !in out) out.add(k) }
    if (preferDevice && onDevice) add("on-device")
    if (GOOGLE_APP in packages) add(GOOGLE_APP)
    if (GOOGLE_SPEECH in packages) add(GOOGLE_SPEECH)
    if (hasDefault) add("default")
    packages.forEach(::add)
    if (onDevice) add("on-device")
    return out.filter { it !in bad } + out.filter { it in bad }
  }

  fun candidates(c: Context, cfg: BubbleConfig, offline: Boolean): List<Candidate> {
    val found = services(c)
    val keys = order(
      found.map { it.packageName }.distinct(),
      onDeviceAvailable(c),
      offline || cfg.engine == "device",
      runCatching { SpeechRecognizer.isRecognitionAvailable(c) }.getOrDefault(false),
      bad(SystemClock.elapsedRealtime(), cfg.langTag),
    )
    return keys.map { k ->
      when (k) {
        "on-device" -> Candidate(null, true)
        "default" -> Candidate(null, false)
        else -> Candidate(found.first { it.packageName == k }, false)
      }
    }
  }

  /** Open [cand] with [listener] attached, or null when the phone can't create it. Main thread only. */
  fun open(c: Context, cand: Candidate, listener: RecognitionListener): Ear? {
    val r = runCatching {
      when {
        cand.onDevice -> if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) SpeechRecognizer.createOnDeviceSpeechRecognizer(c) else null
        cand.component != null -> SpeechRecognizer.createSpeechRecognizer(c, cand.component)
        else -> SpeechRecognizer.createSpeechRecognizer(c)
      }
    }.getOrNull() ?: return null
    r.setRecognitionListener(listener)
    return SystemEar(r, cand.onDevice, cand.key)
  }

  /** This recognizer can't do the job at all (as opposed to "heard nothing"): try another one. */
  fun unusable(error: Int): Boolean =
    error == SpeechRecognizer.ERROR_CLIENT || error == SpeechRecognizer.ERROR_INSUFFICIENT_PERMISSIONS ||
      error == SpeechRecognizer.ERROR_SERVER_DISCONNECTED || error == SpeechRecognizer.ERROR_LANGUAGE_NOT_SUPPORTED ||
      error == SpeechRecognizer.ERROR_LANGUAGE_UNAVAILABLE || error == ERROR_CANNOT_CHECK_SUPPORT
  private const val ERROR_CANNOT_CHECK_SUPPORT = 14
}
