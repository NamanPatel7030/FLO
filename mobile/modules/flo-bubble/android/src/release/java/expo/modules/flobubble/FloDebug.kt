package expo.modules.flobubble

import android.content.Context
import android.content.Intent
import android.speech.RecognitionListener

/**
 * Release builds: nothing. The scripted recognizer and the "recording instead of the microphone" hook
 * used for emulator tests live in src/debug/FloDebug.kt and are never compiled into a release APK.
 */
@Suppress("UNUSED_PARAMETER")
internal object FloDebug {
  fun install(s: FloBubbleService) {}
  fun uninstall(s: FloBubbleService) {}
  fun candidates(real: List<FloEars.Candidate>): List<FloEars.Candidate> = real
  fun ear(listener: RecognitionListener): Ear? = null
  fun intent(c: Context, i: Intent): Intent = i
}
