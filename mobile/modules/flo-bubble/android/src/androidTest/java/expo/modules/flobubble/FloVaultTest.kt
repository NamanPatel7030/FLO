package expo.modules.flobubble

import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith

/**
 * On a device or emulator (the Android Keystore doesn't exist in a plain JVM test):
 * `./gradlew :flo-bubble:connectedDebugAndroidTest`.
 *
 * The paired device token must never sit in the bubble's preferences file in plain text.
 */
@RunWith(AndroidJUnit4::class)
class FloVaultTest {
  private val ctx get() = InstrumentationRegistry.getInstrumentation().targetContext

  @Before
  fun clear() {
    Prefs.sp(ctx).edit().clear().commit()
    Prefs.setSession(ctx, null, null)
  }

  @Test
  fun sealsAndOpens() {
    val sealed = FloVault.seal("device-token-123")
    assertNotNull(sealed)
    assertNotEquals("device-token-123", sealed)
    assertFalse(sealed!!.contains("device-token"))
    assertEquals("device-token-123", FloVault.open(sealed))
    // a fresh IV every time
    assertNotEquals(sealed, FloVault.seal("device-token-123"))
  }

  @Test
  fun refusesWhatItDidNotSeal() {
    assertNull(FloVault.open("not base64 at all"))
    val sealed = FloVault.seal("device-token-123")!!
    val tampered = sealed.dropLast(4) + (if (sealed.endsWith("AAAA")) "BBBB" else "AAAA")
    assertNull(FloVault.open(tampered))
  }

  @Test
  fun theTokenIsNotStoredInPlainText() {
    Prefs.setSession(ctx, "https://flo.example/", "device-token-123")
    assertEquals("https://flo.example", Prefs.server(ctx))
    assertEquals("device-token-123", Prefs.token(ctx))
    val stored = Prefs.sp(ctx).all
    assertFalse("plain token on disk", stored.values.any { it.toString().contains("device-token-123") })
    assertNull(stored["token"])

    Prefs.setSession(ctx, null, null)
    assertNull(Prefs.token(ctx))
    assertNull(Prefs.server(ctx))
  }

  @Test
  fun aTokenFromAnOlderBuildMovesIntoTheVault() {
    // 0.8.0 kept it as plain text under "token"
    Prefs.sp(ctx).edit().putString("server", "https://flo.example").putString("token", "old-plain-token").commit()
    assertEquals("old-plain-token", Prefs.token(ctx))
    val stored = Prefs.sp(ctx).all
    assertNull(stored["token"])
    assertFalse(stored.values.any { it.toString().contains("old-plain-token") })
    assertEquals("old-plain-token", Prefs.token(ctx))
  }
}
