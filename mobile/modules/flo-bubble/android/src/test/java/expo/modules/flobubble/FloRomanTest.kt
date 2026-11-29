package expo.modules.flobubble

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Test
import java.io.File

/** FloRoman against the shared cases (modules/flo-bubble/hinglish-cases.json), the same ones jest runs on hinglish.ts. */
class FloRomanTest {
  @Test
  fun cases() {
    val f = listOf(File("../hinglish-cases.json"), File("modules/flo-bubble/hinglish-cases.json")).first { it.exists() }
    val a = JSONObject(f.readText()).getJSONArray("cases")
    for (i in 0 until a.length()) {
      val c = a.getJSONArray(i)
      assertEquals("hinglish(${c.getString(0)})", c.getString(1), FloRoman.hinglish(c.getString(0)))
    }
  }

  /** "cal" for "kal", random capitals: what an English recognizer makes of Hinglish (shared with jest). */
  @Test
  fun settleCases() {
    val f = listOf(File("../hinglish-cases.json"), File("modules/flo-bubble/hinglish-cases.json")).first { it.exists() }
    val a = JSONObject(f.readText()).getJSONArray("settle")
    for (i in 0 until a.length()) {
      val c = a.getJSONArray(i)
      assertEquals("settle(${c.getString(0)})", c.getString(1), FloRoman.settle(c.getString(0)))
    }
  }

  @Test
  fun dictationIsTypedInEnglishLetters() {
    assertEquals(
      "Mujhe kal meeting mein jana hai aur report bhejni hai.",
      FloCleanup.clean("मुझे कल मीटिंग में जाना है और रिपोर्ट भेजनी है", "hi-IN", true, emptyList(), romanize = true),
    )
    // Hindi itself stays in Devanagari
    assertEquals("मुझे कल जाना है", FloCleanup.clean("मुझे कल जाना है", "hi-IN", true, emptyList()))
  }
}
