package expo.modules.flobubble

import android.util.Log

/**
 * Diagnostics for the bubble, off unless someone asks for them on that phone:
 *
 *     adb shell setprop log.tag.FloBubble DEBUG
 *     adb logcat -s FloBubble
 *
 * Privacy: lines say what happened (an event type, a package name, a state, an error code, a length),
 * never what was said, typed or on the screen. Keep it that way: no transcript, field text or screen
 * text may ever be passed to [d].
 */
internal object FloLog {
  const val TAG = "FloBubble"

  val on: Boolean get() = Log.isLoggable(TAG, Log.DEBUG)

  /** [msg] is only built when logging is on. */
  inline fun d(msg: () -> String) {
    if (on) Log.d(TAG, msg())
  }

  fun w(msg: String, e: Throwable? = null) {
    if (on) Log.w(TAG, msg, e)
  }
}
