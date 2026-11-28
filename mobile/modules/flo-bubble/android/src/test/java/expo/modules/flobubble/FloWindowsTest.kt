package expo.modules.flobubble

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * 0.8.0 never showed the bubble on a real system: the bubble's own overlay window sends a
 * "window changed" event with Flo's package, which the service read as "Flo's app was opened" and so
 * hid the bubble as it appeared. Found on an Android 16 emulator; these are the cases from its log.
 */
class FloWindowsTest {
  private val flo = "com.flo.companion"

  @Test
  fun theBubblesOwnWindowIsNotFloBeingOpened() {
    // the bubble appears over Contacts: the event's class is the overlay's root view
    assertTrue(FloWindows.isOverlayEvent(flo, "android.widget.FrameLayout", "com.google.android.contacts"))
    // the caption (a TextView window) over Chrome
    assertTrue(FloWindows.isOverlayEvent(flo, "android.widget.TextView", "com.android.chrome"))
    // nothing known about the window in front
    assertTrue(FloWindows.isOverlayEvent(flo, "android.widget.FrameLayout", null))
  }

  @Test
  fun floItselfComingToTheFrontStillHidesTheBubble() {
    assertFalse(FloWindows.isOverlayEvent(flo, "com.flo.companion.MainActivity", "com.flo.companion"))
    // the activity's event can arrive before the system reports Flo as the window in front
    assertFalse(FloWindows.isOverlayEvent(flo, "com.flo.companion.MainActivity", "com.google.android.contacts"))
    // a dialog inside Flo's app
    assertFalse(FloWindows.isOverlayEvent(flo, "android.app.Dialog", "com.flo.companion"))
  }
}
