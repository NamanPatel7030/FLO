package expo.modules.flobubble

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.media.AudioFormat
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.speech.RecognitionListener
import android.speech.RecognizerIntent
import android.speech.SpeechRecognizer
import androidx.core.content.ContextCompat
import java.io.File

/**
 * DEBUG BUILDS ONLY (this file lives in src/debug; release builds compile src/release/FloDebug.kt,
 * which does nothing). Lets a test script drive the bubble's speech pipeline on an emulator that has
 * no microphone. Everything is one broadcast:
 *
 *     B="adb shell am broadcast -a com.flo.companion.DEBUG_BUBBLE -p com.flo.companion"
 *
 * 1. A scripted recognizer (bubble states, live caption, cleanup, typing into the field, Ask):
 *
 *     $B --ez fake true          # then tap the bubble
 *     $B --es partial "hello wor"
 *     $B --es final "hello world"
 *     $B --ei error 7
 *     $B --ez silent true        # the scripted recognizer never answers (tests the watchdogs)
 *
 * 2. The phone's real recognizers, fed a recording instead of the microphone (Android 13+):
 *    16 kHz mono 16-bit raw PCM in the app's files directory.
 *
 *     adb shell "run-as com.flo.companion sh -c 'cat > files/clip.pcm'" < clip.pcm
 *     $B --es audio clip.pcm     # "" to go back to the microphone; then tap the bubble
 *     $B --es only on-device     # try just this recognizer ("" for all): on-device, default, or a package
 */
internal object FloDebug {
  const val ACTION = "com.flo.companion.DEBUG_BUBBLE"
  private val main = Handler(Looper.getMainLooper())
  private var fake = false
  private var silent = false
  private var audio: String? = null
  private var only: String? = null
  private var receiver: BroadcastReceiver? = null
  private var service: FloBubbleService? = null

  fun install(s: FloBubbleService) {
    service = s
    val r = object : BroadcastReceiver() {
      override fun onReceive(c: Context, i: Intent) = handle(i)
    }
    ContextCompat.registerReceiver(s, r, IntentFilter(ACTION), ContextCompat.RECEIVER_EXPORTED)
    receiver = r
  }

  fun uninstall(s: FloBubbleService) {
    receiver?.let { runCatching { s.unregisterReceiver(it) } }
    receiver = null
    if (service === s) service = null
  }

  /** While faking: one stand-in candidate, so the real recognizers are never opened. */
  fun candidates(real: List<FloEars.Candidate>): List<FloEars.Candidate> = when {
    fake -> listOf(FloEars.Candidate(null, false))
    only != null -> real.filter { it.key == only }
    else -> real
  }

  fun ear(listener: RecognitionListener): Ear? = if (fake) FakeEar(listener) else null

  /** Feed the recognizer a recording instead of the microphone. */
  fun intent(c: Context, i: Intent): Intent {
    val name = audio ?: return i
    if (Build.VERSION.SDK_INT < 33) return i
    val f = File(c.filesDir, name)
    if (!f.exists()) return i
    i.putExtra(RecognizerIntent.EXTRA_AUDIO_SOURCE, ParcelFileDescriptor.open(f, ParcelFileDescriptor.MODE_READ_ONLY))
    i.putExtra(RecognizerIntent.EXTRA_AUDIO_SOURCE_ENCODING, AudioFormat.ENCODING_PCM_16BIT)
    i.putExtra(RecognizerIntent.EXTRA_AUDIO_SOURCE_SAMPLING_RATE, 16000)
    i.putExtra(RecognizerIntent.EXTRA_AUDIO_SOURCE_CHANNEL_COUNT, 1)
    return i
  }

  private fun results(text: String) = Bundle().apply { putStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION, arrayListOf(text)) }

  private fun handle(i: Intent) {
    if (i.hasExtra("fake")) fake = i.getBooleanExtra("fake", false)
    if (i.hasExtra("silent")) silent = i.getBooleanExtra("silent", false)
    i.getStringExtra("audio")?.let { audio = it.ifBlank { null } }
    i.getStringExtra("only")?.let { only = it.ifBlank { null } }
    val l = service?.debugHearing() ?: return
    i.getStringExtra("partial")?.let { l.onPartialResults(results(it)) }
    i.getStringExtra("final")?.let { l.onResults(results(it)) }
    if (i.hasExtra("error")) l.onError(i.getIntExtra("error", SpeechRecognizer.ERROR_NO_MATCH))
    if (i.hasExtra("rms")) l.onRmsChanged(i.getFloatExtra("rms", 0f))
  }

  private class FakeEar(private val l: RecognitionListener) : Ear {
    override val onDevice = false
    override val name = "debug-fake"
    override fun start(intent: Intent): Boolean {
      if (!silent) main.post { l.onReadyForSpeech(Bundle()) }
      return true
    }
    override fun stop() {}
    override fun close() {}
  }
}
