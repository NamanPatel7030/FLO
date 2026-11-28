package expo.modules.flobubble

import org.junit.Assert.assertEquals
import org.junit.Test

/** Which speech recognizer the bubble tries first (FloEars.order). */
class FloEarsTest {
  private val google = FloEars.GOOGLE_APP
  private val speech = FloEars.GOOGLE_SPEECH

  @Test
  fun onlinePrefersGooglesRecognizersThenTheDefault() {
    assertEquals(
      listOf(google, speech, "default", "com.samsung.bixby", "on-device"),
      FloEars.order(listOf("com.samsung.bixby", speech, google), onDevice = true, preferDevice = false, hasDefault = true, bad = emptySet()),
    )
  }

  @Test
  fun offlineOrAlwaysOnDeviceStartsOnTheDevice() {
    assertEquals(
      listOf("on-device", google, "default"),
      FloEars.order(listOf(google), onDevice = true, preferDevice = true, hasDefault = true, bad = emptySet()),
    )
    // no on-device recognizer on this phone: the rest, asked to stay offline
    assertEquals(listOf(google, "default"), FloEars.order(listOf(google), onDevice = false, preferDevice = true, hasDefault = true, bad = emptySet()))
  }

  @Test
  fun aPhoneWithNoDefaultRecognizerStillGetsOne() {
    // the emulator (and some phones) have no default voice recognition service set
    assertEquals(listOf(speech), FloEars.order(listOf(speech), onDevice = false, preferDevice = false, hasDefault = false, bad = emptySet()))
    assertEquals(emptyList<String>(), FloEars.order(emptyList(), onDevice = false, preferDevice = false, hasDefault = false, bad = emptySet()))
  }

  @Test
  fun aRecognizerThatJustFailedGoesLastButIsNotDropped() {
    assertEquals(
      listOf("default", "on-device", google),
      FloEars.order(listOf(google), onDevice = true, preferDevice = false, hasDefault = true, bad = setOf(google)),
    )
    assertEquals(listOf(google), FloEars.order(listOf(google), onDevice = false, preferDevice = false, hasDefault = false, bad = setOf(google)))
  }
}
