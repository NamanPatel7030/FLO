package expo.modules.flobubble

/**
 * Hinglish: Hindi written the way people type it in chats ("mujhe kal meeting mein jana hai"). Used
 * when the language setting is Hinglish, on whatever the recognizer returns: Devanagari words are
 * written in English letters ([hinglish]), and everyday Hindi words an English recognizer capitalised
 * mid-sentence go back to small letters ([settle]).
 *
 * Three steps per Devanagari word: a list of everyday words with their usual chat spelling, a list of
 * English words the recognizer writes in Devanagari ("मीटिंग" → "meeting"), then letter-by-letter
 * transliteration with Hindi's silent-"a" rule ("करना" → "karna", not "karana"). Text that is not
 * Devanagari passes through untouched.
 *
 * Pure Kotlin (no Android calls). The app's src/lib/hinglish.ts is its twin; both are checked against
 * modules/flo-bubble/hinglish-cases.json, and __tests__/hinglish.test.ts checks the two word lists
 * are the same. Change one, change the other.
 */
internal object FloRoman {
  // WORDS-BEGIN (keys are normalized: no nukta, chandrabindu written as anusvara)
  private const val WORDS =
    "है=hai हैं=hain में=mein मैं=main नहीं=nahi हां=haan क्या=kya क्यों=kyun क्यूं=kyun और=aur यह=yeh वह=woh ये=ye वो=wo " +
      "कि=ki तो=to भी=bhi ही=hi हूं=hoon मुझे=mujhe आप=aap आज=aaj आना=aana आया=aaya आए=aaye आओ=aao आई=aayi गया=gaya " +
      "गई=gayi गए=gaye किया=kiya लिए=liye इसलिए=isliye चाहिए=chahiye दीजिए=dijiye कीजिए=kijiye बताइए=bataiye पहले=pehle " +
      "बहुत=bahut अच्छा=accha अच्छी=acchi अच्छे=acche ठीक=theek कैसे=kaise कैसा=kaisa कैसी=kaisi कहां=kahan यहां=yahan " +
      "वहां=wahan वाला=wala वाली=wali वाले=wale रहा=raha रही=rahi रहे=rahe कहा=kaha कुछ=kuch एक=ek तीन=teen चार=char " +
      "पांच=paanch मां=maa भाई=bhai बहन=behen प्यार=pyaar शाम=shaam सुबह=subah अभी=abhi कभी=kabhi सभी=sabhi फिर=phir " +
      "क्योंकि=kyunki हम=hum उसका=uska उनका=unka अपना=apna जी=ji नमस्ते=namaste धन्यवाद=dhanyavaad शुक्रिया=shukriya " +
      "कृपया=kripya जरूर=zaroor ज्यादा=zyada थोडा=thoda थोडी=thodi पानी=pani चाय=chai वक्त=waqt वजह=wajah बच्चे=bacche " +
      "बच्चा=baccha मालूम=maloom चलिए=chaliye होंगे=honge करूंगा=karunga करूंगी=karungi जाऊंगा=jaunga जाऊंगी=jaungi " +
      "आऊंगा=aaunga आऊंगी=aaungi हुआ=hua हुई=hui हुए=hue कहना=kehna रहना=rehna बहुत=bahut उन्हें=unhe इन्हें=inhe तुम्हें=tumhe " +
      "हमें=hume उन्होंने=unhone मैंने=maine तुमने=tumne हमने=humne कौन=kaun सा=sa जैसे=jaise वैसे=waise ऐसे=aise ऐसा=aisa " +
      "दोनों=dono लोगों=logon बातें=baatein पैसे=paise पैसा=paisa बजे=baje कल=kal घर=ghar रात=raat दिन=din काम=kaam " +
      "नाम=naam बात=baat साथ=saath बाद=baad लोग=log समय=samay कब=kab जब=jab तब=tab अब=ab सब=sab मेरा=mera मेरी=meri " +
      "मेरे=mere तुम=tum करो=karo करना=karna जाना=jana आपके=aapke आपका=aapka आपकी=aapki मुझको=mujhko हमारा=hamara"
  // WORDS-END

  // ENGLISH-BEGIN (English words as a Hindi recognizer writes them)
  private const val ENGLISH =
    "मीटिंग=meeting ऑफिस=office फोन=phone कॉल=call मैसेज=message ईमेल=email मेल=mail टाइम=time प्लीज=please सॉरी=sorry " +
      "थैंक्स=thanks थैंक=thank यू=you ओके=ok हेलो=hello हैलो=hello हाय=hi बाय=bye प्रॉब्लम=problem प्लान=plan " +
      "प्रोजेक्ट=project रिपोर्ट=report फाइल=file लिंक=link वीडियो=video फोटो=photo ऑनलाइन=online पेमेंट=payment बैंक=bank " +
      "अकाउंट=account नंबर=number एड्रेस=address लोकेशन=location शेयर=share सेंड=send चेक=check कन्फर्म=confirm " +
      "कैंसल=cancel बुक=book टिकट=ticket फ्लाइट=flight ट्रेन=train बस=bus कार=car होटल=hotel रूम=room स्कूल=school " +
      "कॉलेज=college क्लास=class टीचर=teacher डॉक्टर=doctor हॉस्पिटल=hospital मार्केट=market शॉपिंग=shopping ऑर्डर=order " +
      "डिलीवरी=delivery पार्टी=party फ्रेंड=friend फ्रेंड्स=friends फैमिली=family सर=sir मैडम=madam मैम=ma'am टीम=team " +
      "मैनेजर=manager क्लाइंट=client डेडलाइन=deadline अपडेट=update स्टेटस=status इशू=issue फिक्स=fix टेस्ट=test कोड=code " +
      "ऐप=app डाउनलोड=download अपलोड=upload इंटरनेट=internet वाईफाई=wifi लैपटॉप=laptop कंप्यूटर=computer मोबाइल=mobile " +
      "स्क्रीन=screen बैटरी=battery चार्ज=charge पासवर्ड=password लॉगिन=login सिस्टम=system सर्विस=service कस्टमर=customer " +
      "प्राइस=price डिस्काउंट=discount ऑफर=offer फ्री=free बिजी=busy लेट=late रेडी=ready श्योर=sure एक्चुअली=actually " +
      "बेसिकली=basically गुड=good मॉर्निंग=morning नाइट=night इवनिंग=evening टुडे=today टुमारो=tomorrow वीकेंड=weekend " +
      "वीक=week मंथ=month मिनट=minute मंडे=Monday ट्यूजडे=Tuesday वेडनेसडे=Wednesday थर्सडे=Thursday फ्राइडे=Friday " +
      "सैटरडे=Saturday संडे=Sunday डॉक्यूमेंट=document प्रेजेंटेशन=presentation इंटरव्यू=interview जॉब=job सैलरी=salary " +
      "बॉस=boss ब्रेक=break लंच=lunch डिनर=dinner कॉफी=coffee जिम=gym मूवी=movie गेम=game न्यूज=news ग्रुप=group चैट=chat " +
      "रिप्लाई=reply वेट=wait स्टार्ट=start स्टॉप=stop ट्राई=try हेल्प=help थैंक्यू=thank you"
  // ENGLISH-END

  private fun table(s: String): Map<String, String> =
    s.split(' ').filter { it.contains('=') }.associate { it.substringBefore('=') to it.substringAfter('=').replace(' ', ' ') }

  private val LEXICON: Map<String, String> = table(WORDS) + table(ENGLISH)

  /** Everyday Hindi words in chat spelling (small letters only), for [settle]. */
  private val EVERYDAY: Set<String> = table(WORDS).values.filter { it == it.lowercase() }.toSet()
  private val CAPITALISED = Regex("(?<![\\p{L}\\p{M}])\\p{Lu}\\p{Ll}+(?![\\p{L}\\p{M}])")

  /**
   * An English recognizer hearing Hinglish capitalises Hindi words at random ("main cal Subah 10 Baje
   * aaunga"). Everyday Hindi words go back to small letters; the start of a sentence gets its capital
   * again from the normal cleanup, and names are left alone (they aren't in the list).
   */
  fun settle(text: String): String =
    respell(CAPITALISED.replace(text) { m -> if (m.value.lowercase() in EVERYDAY) m.value.lowercase() else m.value })

  private val RESPELL_ANY = Regex("\\b(?:cal|a)\\b", RegexOption.IGNORE_CASE)
  private val LATIN_WORD = Regex("[A-Za-z]+")
  private val RAH = setOf("raha", "rahe", "rahi")

  /**
   * Hindi words an English recognizer spells as the English word they sound like: "kal" comes back as
   * "cal" ("main cal subah aaunga") and "aa rahe" as "a rahe". Only next to a Hindi word, so English
   * sentences are never touched. (Twin of respell in src/lib/hinglish.ts.)
   */
  private fun respell(text: String): String {
    if (!RESPELL_ANY.containsMatchIn(text)) return text
    val words = LATIN_WORD.findAll(text).toList()
    val out = StringBuilder(text)
    // only spaces between two words make them neighbours
    fun gap(a: MatchResult, b: MatchResult) = text.substring(a.range.last + 1, b.range.first).let { it.isNotEmpty() && it.all { c -> c == ' ' } }
    for (i in words.indices.reversed()) {
      val m = words[i]
      val w = m.value
      // the word [steps] away (negative: before), as long as only spaces lie between
      fun near(steps: Int): String? {
        val dir = if (steps < 0) -1 else 1
        var j = i
        while (j != i + steps) {
          val a = words.getOrNull(minOf(j, j + dir)) ?: return null
          val b = words.getOrNull(maxOf(j, j + dir)) ?: return null
          if (!gap(a, b)) return null
          j += dir
        }
        return words[j].value.lowercase()
      }
      val fixed = when {
        w.equals("cal", ignoreCase = true) && intArrayOf(-2, -1, 1, 2).any { near(it) in EVERYDAY } -> (if (w[0] == 'C') "K" else "k") + "al"
        w.equals("a", ignoreCase = true) && near(1) in RAH -> if (w == "A") "Aa" else "aa"
        else -> null
      }
      if (fixed != null) out.replace(m.range.first, m.range.last + 1, fixed)
    }
    return out.toString()
  }

  private val CONS: Map<Char, String> = mapOf(
    'क' to "k", 'ख' to "kh", 'ग' to "g", 'घ' to "gh", 'ङ' to "n", 'च' to "ch", 'छ' to "chh", 'ज' to "j", 'झ' to "jh", 'ञ' to "n",
    'ट' to "t", 'ठ' to "th", 'ड' to "d", 'ढ' to "dh", 'ण' to "n", 'त' to "t", 'थ' to "th", 'द' to "d", 'ध' to "dh", 'न' to "n",
    'प' to "p", 'फ' to "ph", 'ब' to "b", 'भ' to "bh", 'म' to "m", 'य' to "y", 'र' to "r", 'ल' to "l", 'ळ' to "l", 'व' to "v",
    'श' to "sh", 'ष' to "sh", 'स' to "s", 'ह' to "h",
    // precomposed nukta letters (U+0958..U+095F)
    '\u0958' to "q", '\u0959' to "kh", '\u095A' to "g", '\u095B' to "z", '\u095C' to "d", '\u095D' to "dh", '\u095E' to "f", '\u095F' to "y",
  )
  /** consonant + nukta (U+093C) */
  private val NUKTA: Map<Char, String> = mapOf('क' to "q", 'ख' to "kh", 'ग' to "g", 'ज' to "z", 'ड' to "d", 'ढ' to "dh", 'फ' to "f")
  private val VOWELS: Map<Char, String> = mapOf(
    'अ' to "a", 'आ' to "A", 'इ' to "i", 'ई' to "I", 'उ' to "u", 'ऊ' to "U", 'ऋ' to "ri", 'ए' to "e", 'ऐ' to "ai", 'ओ' to "o",
    'औ' to "au", 'ऑ' to "o", 'ऍ' to "e",
  )
  private val MATRAS: Map<Char, String> = mapOf(
    'ा' to "A", 'ि' to "i", 'ी' to "I", 'ु' to "u", 'ू' to "U", 'ृ' to "ri", 'े' to "e", 'ै' to "ai", 'ो' to "o", 'ौ' to "au",
    'ॉ' to "o", 'ॅ' to "e",
  )
  private const val VIRAMA = '्'
  private const val NUKTA_SIGN = '़'
  private const val ANUSVARA = 'ं'
  private const val CHANDRABINDU = 'ँ'
  private const val VISARGA = 'ः'
  private const val LABIALS = "पफबभम"

  private fun devanagari(c: Char) = c in 'ऀ'..'ॿ'

  /** One consonant (maybe none) with its vowel. [vowel]: "" after a virama, "a" + [inherent] for the silent-able one. */
  private class Syl(val cons: String, val first: Char?, var vowel: String, val inherent: Boolean, val halant: Boolean) {
    var nasal = false
    var tail = ""
    val live: Boolean get() = vowel.isNotEmpty()
  }

  /** Every Devanagari word in [text] in chat spelling; everything else as it was. */
  fun hinglish(text: String): String {
    if (text.none(::devanagari)) return text
    val out = StringBuilder()
    var i = 0
    while (i < text.length) {
      val c = text[i]
      if (!devanagari(c)) { out.append(c); i++; continue }
      var j = i
      while (j < text.length && devanagari(text[j])) j++
      out.append(run(text.substring(i, j)))
      i = j
    }
    return out.toString()
  }

  /** A run of Devanagari: words, digits and dandas. */
  private fun run(s: String): String {
    val out = StringBuilder()
    val word = StringBuilder()
    fun flush() {
      if (word.isNotEmpty()) { out.append(word(word.toString())); word.setLength(0) }
    }
    for (c in s) {
      when {
        c in '०'..'९' -> { flush(); out.append('0' + (c - '०')) }
        c == '।' || c == '॥' -> { flush(); out.append('.') }
        c == 'ॐ' -> { flush(); out.append("Om") }
        c == 'ऽ' -> {}
        else -> word.append(c)
      }
    }
    flush()
    return out.toString()
  }

  private fun normalize(w: String): String =
    w.replace(NUKTA_SIGN.toString(), "").replace(CHANDRABINDU, ANUSVARA)
      .replace('\u0958', 'क').replace('\u0959', 'ख').replace('\u095A', 'ग').replace('\u095B', 'ज').replace('\u095C', 'ड').replace('\u095D', 'ढ').replace('\u095E', 'फ')

  fun word(w: String): String {
    LEXICON[normalize(w)]?.let { return it }
    val units = ArrayList<Syl>()
    var i = 0
    while (i < w.length) {
      val c = w[i]
      val v = VOWELS[c]
      if (v != null) { units.add(Syl("", null, v, inherent = false, halant = false)); i++; continue }
      var cons = CONS[c]
      if (cons != null) {
        i++
        if (i < w.length && w[i] == NUKTA_SIGN) { cons = NUKTA[c] ?: cons; i++ }
        when {
          i < w.length && w[i] == VIRAMA -> { units.add(Syl(cons, c, "", inherent = false, halant = true)); i++ }
          i < w.length && MATRAS[w[i]] != null -> { units.add(Syl(cons, c, MATRAS.getValue(w[i]), inherent = false, halant = false)); i++ }
          else -> units.add(Syl(cons, c, "a", inherent = true, halant = false))
        }
        continue
      }
      when (c) {
        ANUSVARA, CHANDRABINDU -> units.lastOrNull()?.nasal = true
        VISARGA -> units.lastOrNull()?.let { it.tail += "h" }
      }
      i++
    }
    if (units.isEmpty()) return ""

    // the silent "a": at the end of a word, and between two sounded syllables (right to left)
    val last = units.size - 1
    for (k in last downTo 0) {
      val u = units[k]
      if (!u.inherent || u.nasal) continue
      if (k == last) {
        val afterConjunct = k > 0 && units[k - 1].halant
        if (units.size > 1 && !(afterConjunct && u.first != null && u.first in "यरव")) u.vowel = ""
      } else if (k > 0 && units[k + 1].live && units[k - 1].live) {
        u.vowel = ""
      }
    }

    val liveCount = units.count { it.live }
    val sb = StringBuilder()
    for ((k, u) in units.withIndex()) {
      val final = k == last
      var cons = u.cons
      // ज्ञ → gy, च्छ → chh
      if (u.halant && k < last) {
        val next = units[k + 1]
        if (u.first == 'ज' && next.first == 'ञ') cons = "g"
        if (u.first == 'च' && next.first == 'छ') cons = ""
      }
      if (k > 0 && u.first == 'ञ' && units[k - 1].halant && units[k - 1].first == 'ज') cons = "y"
      sb.append(cons)
      val v = when (u.vowel) {
        "A" -> when {
          u.nasal && final -> "a"
          k == 0 && u.cons.isEmpty() -> "aa"
          liveCount == 1 && !final -> "aa"
          else -> "a"
        }
        "I" -> if (final) "i" else "ee"
        "U" -> if (final && !u.nasal) "u" else "oo"
        "e" -> if (final && u.nasal) "ei" else "e"
        else -> u.vowel
      }
      sb.append(v)
      if (u.nasal) {
        val next = units.getOrNull(k + 1)?.first
        sb.append(if (next != null && next in LABIALS) "m" else "n")
      }
      sb.append(u.tail)
    }
    return sb.toString()
  }
}
