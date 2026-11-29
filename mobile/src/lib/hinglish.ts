// Hinglish: Hindi written the way people type it in chats ("mujhe kal meeting mein jana hai"), from
// what a Hindi recognizer hears (Devanagari). The bubble's twin is modules/flo-bubble FloRoman.kt:
// both are checked against modules/flo-bubble/hinglish-cases.json, and __tests__/hinglish.test.ts
// checks the two word lists are the same. Change one, change the other.
//
// Three steps per Devanagari word: everyday words with their usual chat spelling, English words the
// recognizer writes in Devanagari ("मीटिंग" → "meeting"), then letter-by-letter transliteration with
// Hindi's silent-"a" rule ("करना" → "karna"). Text that is not Devanagari passes through untouched.

/** Keys are normalized: no nukta, chandrabindu written as anusvara. */
export const HINGLISH_WORDS =
  "है=hai हैं=hain में=mein मैं=main नहीं=nahi हां=haan क्या=kya क्यों=kyun क्यूं=kyun और=aur यह=yeh वह=woh " +
  "ये=ye वो=wo कि=ki तो=to भी=bhi ही=hi हूं=hoon मुझे=mujhe आप=aap आज=aaj आना=aana आया=aaya आए=aaye आओ=aao " +
  "आई=aayi गया=gaya गई=gayi गए=gaye किया=kiya लिए=liye इसलिए=isliye चाहिए=chahiye दीजिए=dijiye कीजिए=kijiye " +
  "बताइए=bataiye पहले=pehle बहुत=bahut अच्छा=accha अच्छी=acchi अच्छे=acche ठीक=theek कैसे=kaise कैसा=kaisa " +
  "कैसी=kaisi कहां=kahan यहां=yahan वहां=wahan वाला=wala वाली=wali वाले=wale रहा=raha रही=rahi रहे=rahe " +
  "कहा=kaha कुछ=kuch एक=ek तीन=teen चार=char पांच=paanch मां=maa भाई=bhai बहन=behen प्यार=pyaar शाम=shaam " +
  "सुबह=subah अभी=abhi कभी=kabhi सभी=sabhi फिर=phir क्योंकि=kyunki हम=hum उसका=uska उनका=unka अपना=apna " +
  "जी=ji नमस्ते=namaste धन्यवाद=dhanyavaad शुक्रिया=shukriya कृपया=kripya जरूर=zaroor ज्यादा=zyada " +
  "थोडा=thoda थोडी=thodi पानी=pani चाय=chai वक्त=waqt वजह=wajah बच्चे=bacche बच्चा=baccha मालूम=maloom " +
  "चलिए=chaliye होंगे=honge करूंगा=karunga करूंगी=karungi जाऊंगा=jaunga जाऊंगी=jaungi आऊंगा=aaunga " +
  "आऊंगी=aaungi हुआ=hua हुई=hui हुए=hue कहना=kehna रहना=rehna बहुत=bahut उन्हें=unhe इन्हें=inhe " +
  "तुम्हें=tumhe हमें=hume उन्होंने=unhone मैंने=maine तुमने=tumne हमने=humne कौन=kaun सा=sa जैसे=jaise " +
  "वैसे=waise ऐसे=aise ऐसा=aisa दोनों=dono लोगों=logon बातें=baatein पैसे=paise पैसा=paisa बजे=baje कल=kal " +
  "घर=ghar रात=raat दिन=din काम=kaam नाम=naam बात=baat साथ=saath बाद=baad लोग=log समय=samay कब=kab जब=jab " +
  "तब=tab अब=ab सब=sab मेरा=mera मेरी=meri मेरे=mere तुम=tum करो=karo करना=karna जाना=jana आपके=aapke " +
  "आपका=aapka आपकी=aapki मुझको=mujhko हमारा=hamara";

/** English words as a Hindi recognizer writes them. */
export const HINGLISH_ENGLISH =
  "मीटिंग=meeting ऑफिस=office फोन=phone कॉल=call मैसेज=message ईमेल=email मेल=mail टाइम=time प्लीज=please " +
  "सॉरी=sorry थैंक्स=thanks थैंक=thank यू=you ओके=ok हेलो=hello हैलो=hello हाय=hi बाय=bye प्रॉब्लम=problem " +
  "प्लान=plan प्रोजेक्ट=project रिपोर्ट=report फाइल=file लिंक=link वीडियो=video फोटो=photo ऑनलाइन=online " +
  "पेमेंट=payment बैंक=bank अकाउंट=account नंबर=number एड्रेस=address लोकेशन=location शेयर=share सेंड=send " +
  "चेक=check कन्फर्म=confirm कैंसल=cancel बुक=book टिकट=ticket फ्लाइट=flight ट्रेन=train बस=bus कार=car " +
  "होटल=hotel रूम=room स्कूल=school कॉलेज=college क्लास=class टीचर=teacher डॉक्टर=doctor हॉस्पिटल=hospital " +
  "मार्केट=market शॉपिंग=shopping ऑर्डर=order डिलीवरी=delivery पार्टी=party फ्रेंड=friend फ्रेंड्स=friends " +
  "फैमिली=family सर=sir मैडम=madam मैम=ma'am टीम=team मैनेजर=manager क्लाइंट=client डेडलाइन=deadline " +
  "अपडेट=update स्टेटस=status इशू=issue फिक्स=fix टेस्ट=test कोड=code ऐप=app डाउनलोड=download अपलोड=upload " +
  "इंटरनेट=internet वाईफाई=wifi लैपटॉप=laptop कंप्यूटर=computer मोबाइल=mobile स्क्रीन=screen बैटरी=battery " +
  "चार्ज=charge पासवर्ड=password लॉगिन=login सिस्टम=system सर्विस=service कस्टमर=customer प्राइस=price " +
  "डिस्काउंट=discount ऑफर=offer फ्री=free बिजी=busy लेट=late रेडी=ready श्योर=sure एक्चुअली=actually " +
  "बेसिकली=basically गुड=good मॉर्निंग=morning नाइट=night इवनिंग=evening टुडे=today टुमारो=tomorrow " +
  "वीकेंड=weekend वीक=week मंथ=month मिनट=minute मंडे=Monday ट्यूजडे=Tuesday वेडनेसडे=Wednesday " +
  "थर्सडे=Thursday फ्राइडे=Friday सैटरडे=Saturday संडे=Sunday डॉक्यूमेंट=document प्रेजेंटेशन=presentation " +
  "इंटरव्यू=interview जॉब=job सैलरी=salary बॉस=boss ब्रेक=break लंच=lunch डिनर=dinner कॉफी=coffee जिम=gym " +
  "मूवी=movie गेम=game न्यूज=news ग्रुप=group चैट=chat रिप्लाई=reply वेट=wait स्टार्ट=start स्टॉप=stop " +
  "ट्राई=try हेल्प=help थैंक्यू=thank\u00a0you";

function table(s: string): Map<string, string> {
  const m = new Map<string, string>();
  for (const pair of s.split(' ')) {
    const at = pair.indexOf('=');
    if (at > 0) m.set(pair.slice(0, at), pair.slice(at + 1).replace(/ /g, ' '));
  }
  return m;
}

const LEXICON = new Map([...table(HINGLISH_WORDS), ...table(HINGLISH_ENGLISH)]);

/** Everyday Hindi words in chat spelling (small letters only), for hinglishCase. */
const EVERYDAY = new Set([...table(HINGLISH_WORDS).values()].filter((v) => v === v.toLowerCase()));

/**
 * An English recognizer hearing Hinglish capitalises Hindi words at random ("main cal Subah 10 Baje
 * aaunga"). Everyday Hindi words go back to small letters; the start of a sentence gets its capital
 * again from the normal cleanup, and names are left alone (they aren't in the list).
 */
export function hinglishCase(text: string): string {
  const settled = text.replace(/(?<![\p{L}\p{M}])\p{Lu}\p{Ll}+(?![\p{L}\p{M}])/gu, (w) => (EVERYDAY.has(w.toLowerCase()) ? w.toLowerCase() : w));
  return respell(settled);
}

/**
 * Hindi words an English recognizer spells as the English word they sound like: "kal" comes back as
 * "cal" ("main cal subah aaunga") and "aa rahe" as "a rahe". Only next to a Hindi word, so English
 * sentences are never touched ("cal": a Hindi word within two words, with only spaces between).
 */
function respell(text: string): string {
  if (!/\b(?:cal|a)\b/i.test(text)) return text;
  const hindi = (w: string | undefined) => !!w && EVERYDAY.has(w.toLowerCase());
  // words and the gaps between them, alternating (a gap first, possibly empty)
  const parts = text.split(/([A-Za-z]+)/);
  for (let i = 1; i < parts.length; i += 2) {
    const w = parts[i];
    // the word [steps] away (negative: before), as long as only spaces lie between
    const near = (steps: number) => {
      const dir = steps < 0 ? -1 : 1;
      for (let j = i; j !== i + 2 * steps; j += 2 * dir) if (!/^ +$/.test(parts[j + dir] ?? '')) return undefined;
      return parts[i + 2 * steps];
    };
    if (/^cal$/i.test(w) && [-2, -1, 1, 2].some((d) => hindi(near(d)))) parts[i] = (w[0] === 'C' ? 'K' : 'k') + 'al';
    else if (/^a$/i.test(w) && /^(?:raha|rahe|rahi)$/i.test(near(1) ?? '')) parts[i] = w === 'A' ? 'Aa' : 'aa';
  }
  return parts.join('');
}

const CONS: Record<string, string> = {
  क: 'k', ख: 'kh', ग: 'g', घ: 'gh', ङ: 'n', च: 'ch', छ: 'chh', ज: 'j', झ: 'jh', ञ: 'n',
  ट: 't', ठ: 'th', ड: 'd', ढ: 'dh', ण: 'n', त: 't', थ: 'th', द: 'd', ध: 'dh', न: 'n',
  प: 'p', फ: 'ph', ब: 'b', भ: 'bh', म: 'm', य: 'y', र: 'r', ल: 'l', ळ: 'l', व: 'v',
  श: 'sh', ष: 'sh', स: 's', ह: 'h',
  // precomposed nukta letters (U+0958..U+095F)
  'क़': 'q', 'ख़': 'kh', 'ग़': 'g', 'ज़': 'z', 'ड़': 'd', 'ढ़': 'dh', 'फ़': 'f', 'य़': 'y',
};
/** consonant + nukta (U+093C) */
const NUKTA: Record<string, string> = { क: 'q', ख: 'kh', ग: 'g', ज: 'z', ड: 'd', ढ: 'dh', फ: 'f' };
const VOWELS: Record<string, string> = { अ: 'a', आ: 'A', इ: 'i', ई: 'I', उ: 'u', ऊ: 'U', ऋ: 'ri', ए: 'e', ऐ: 'ai', ओ: 'o', औ: 'au', ऑ: 'o', ऍ: 'e' };
const MATRAS: Record<string, string> = {
  'ा': 'A', 'ि': 'i', 'ी': 'I', 'ु': 'u', 'ू': 'U', 'ृ': 'ri',
  'े': 'e', 'ै': 'ai', 'ो': 'o', 'ौ': 'au', 'ॉ': 'o', 'ॅ': 'e',
};
const VIRAMA = '्';
const NUKTA_SIGN = '़';
const ANUSVARA = 'ं';
const CHANDRABINDU = 'ँ';
const VISARGA = 'ः';
const LABIALS = 'पफबभम';
const PRECOMPOSED: Record<string, string> = { 'क़': 'क', 'ख़': 'ख', 'ग़': 'ग', 'ज़': 'ज', 'ड़': 'ड', 'ढ़': 'ढ', 'फ़': 'फ' };

interface Syl {
  cons: string;
  first: string | null;
  vowel: string;
  inherent: boolean;
  halant: boolean;
  nasal: boolean;
  tail: string;
}

const normalize = (w: string) =>
  [...w]
    .filter((c) => c !== NUKTA_SIGN)
    .map((c) => (c === CHANDRABINDU ? ANUSVARA : (PRECOMPOSED[c] ?? c)))
    .join('');

/** One Devanagari word in chat spelling. */
export function hinglishWord(w: string): string {
  const known = LEXICON.get(normalize(w));
  if (known !== undefined) return known;
  const units: Syl[] = [];
  let i = 0;
  while (i < w.length) {
    const c = w[i];
    const v = VOWELS[c];
    if (v !== undefined) {
      units.push({ cons: '', first: null, vowel: v, inherent: false, halant: false, nasal: false, tail: '' });
      i++;
      continue;
    }
    let cons = CONS[c];
    if (cons !== undefined) {
      i++;
      if (w[i] === NUKTA_SIGN) {
        cons = NUKTA[c] ?? cons;
        i++;
      }
      if (w[i] === VIRAMA) {
        units.push({ cons, first: c, vowel: '', inherent: false, halant: true, nasal: false, tail: '' });
        i++;
      } else if (i < w.length && MATRAS[w[i]] !== undefined) {
        units.push({ cons, first: c, vowel: MATRAS[w[i]], inherent: false, halant: false, nasal: false, tail: '' });
        i++;
      } else {
        units.push({ cons, first: c, vowel: 'a', inherent: true, halant: false, nasal: false, tail: '' });
      }
      continue;
    }
    const lastUnit = units[units.length - 1];
    if (lastUnit && (c === ANUSVARA || c === CHANDRABINDU)) lastUnit.nasal = true;
    else if (lastUnit && c === VISARGA) lastUnit.tail += 'h';
    i++;
  }
  if (units.length === 0) return '';

  // the silent "a": at the end of a word, and between two sounded syllables (right to left)
  const last = units.length - 1;
  for (let k = last; k >= 0; k--) {
    const u = units[k];
    if (!u.inherent || u.nasal) continue;
    if (k === last) {
      const afterConjunct = k > 0 && units[k - 1].halant;
      if (units.length > 1 && !(afterConjunct && u.first !== null && 'यरव'.includes(u.first))) u.vowel = '';
    } else if (k > 0 && units[k + 1].vowel !== '' && units[k - 1].vowel !== '') {
      u.vowel = '';
    }
  }

  const liveCount = units.filter((u) => u.vowel !== '').length;
  let out = '';
  units.forEach((u, k) => {
    const final = k === last;
    let cons = u.cons;
    // ज्ञ → gy, च्छ → chh
    if (u.halant && k < last) {
      const next = units[k + 1];
      if (u.first === 'ज' && next.first === 'ञ') cons = 'g';
      if (u.first === 'च' && next.first === 'छ') cons = '';
    }
    if (k > 0 && u.first === 'ञ' && units[k - 1].halant && units[k - 1].first === 'ज') cons = 'y';
    out += cons;
    let v = u.vowel;
    if (v === 'A') v = u.nasal && final ? 'a' : k === 0 && u.cons === '' ? 'aa' : liveCount === 1 && !final ? 'aa' : 'a';
    else if (v === 'I') v = final ? 'i' : 'ee';
    else if (v === 'U') v = final && !u.nasal ? 'u' : 'oo';
    else if (v === 'e') v = final && u.nasal ? 'ei' : 'e';
    out += v;
    if (u.nasal) {
      const next = units[k + 1]?.first;
      out += next && LABIALS.includes(next) ? 'm' : 'n';
    }
    out += u.tail;
  });
  return out;
}

/** A run of Devanagari: words, digits and dandas. */
function run(s: string): string {
  let out = '';
  let word = '';
  const flush = () => {
    if (word) out += hinglishWord(word);
    word = '';
  };
  for (const c of s) {
    if (c >= '०' && c <= '९') {
      flush();
      out += String(c.charCodeAt(0) - 0x0966);
    } else if (c === '।' || c === '॥') {
      flush();
      out += '.';
    } else if (c === 'ॐ') {
      flush();
      out += 'Om';
    } else if (c !== 'ऽ') word += c;
  }
  flush();
  return out;
}

/** Every Devanagari word in [text] in chat spelling; everything else as it was. */
export function hinglish(text: string): string {
  return text.replace(/[ऀ-ॿ]+/g, run);
}
