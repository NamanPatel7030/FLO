#!/usr/bin/env python3
"""Make the dictation / assistant accuracy clips (macOS `say`, 16 kHz mono WAV) and a manifest.

    python3 scripts/dictation-bench-clips.py /tmp/flo-dictation-clips
    cd src-tauri && FLO_DICT_MANIFEST=/tmp/flo-dictation-clips/manifest.json \
      cargo test --release --lib dictation_bench -- --ignored --nocapture

Indian English (Rishi; the en_IN Siri voices Aman and Tara change speed and garble words from run to run, so they are left out), US English (Samantha), Hindi (Lekha), Hinglish (Romanized
Hindi read by Rishi, and Devanagari Hinglish read by Lekha) and short assistant commands. The
harness (src-tauri/src/dictation_bench.rs) turns each clip into the scenarios a real microphone
produces (quiet, silence around it, first syllable cut by a late start, background noise) and
runs them through the same pipeline as the Flo key.

"alt" is a second accepted spelling: Hinglish may come out in Roman letters (Hinglish setting)
or in Devanagari (Auto, which writes Hindi speech in Hindi script, as meetings do).
"""
import json, os, subprocess, sys

# (name, voice, lang, kind, text, alt)
clips = [
 ("in_en1", "Rishi", "en", "dictation", "Send the updated deck to Rahul by Friday evening.", None),
 ("in_en2", "Rishi", "en", "dictation", "Can you draft a reply to Priya saying the invoice is attached?", None),
 ("in_en3", "Rishi", "en", "dictation", "Please book a table for four at the Taj on Saturday night.", None),
 ("in_en4", "Rishi", "en", "dictation", "I think the new build is really fast and the notch looks great.", None),
 ("in_en5", "Rishi", "en", "dictation", "The quarterly numbers look good, but we need to cut the marketing budget by ten percent.", None),
 ("in_en6", "Rishi", "en", "dictation", "Hey team, quick update. The release is on track for Thursday. Let me know if anything breaks before then.", None),
 ("us_en1", "Samantha", "en", "dictation", "Please review the pull request before lunch and leave comments on the authentication changes.", None),
 ("us_en2", "Samantha", "en", "dictation", "Okay, mark the invoice task as done and open Slack.", None),
 ("hi1", "Lekha", "hi", "dictation", "कल सुबह दस बजे मीटिंग है, सबको याद दिला देना।", None),
 ("hi2", "Lekha", "hi", "dictation", "मुझे राहुल को इनवॉइस भेजना है।", None),
 ("hi3", "Lekha", "hi", "dictation", "आज का काम पूरा हो गया, अब घर जा रहा हूँ।", None),
 ("hi4", "Lekha", "hi", "dictation", "क्या तुम शाम को बाज़ार से दूध और सब्ज़ी ले आओगे?", None),
 ("hien_r1", "Rishi", "hi-en", "dictation", "Kal ki meeting cancel kar do, client ne reschedule kiya hai.", "कल की मीटिंग कैंसल कर दो, क्लाइंट ने रीशेड्यूल किया है।"),
 ("hien_r2", "Rishi", "hi-en", "dictation", "Main paanch minute mein call karta hoon, tum deck ready rakho.", "मैं पांच मिनट में कॉल करता हूँ, तुम डेक रेडी रखो।"),
 ("hien_l1", "Lekha", "hi-en", "dictation", "Priya ko bolo ki presentation kal tak bhej de.", "प्रिया को बोलो कि प्रेजेंटेशन कल तक भेज दे।"),
 ("cmd1", "Rishi", "en", "assistant", "Add a to-do to call Priya tomorrow.", None),
 ("cmd2", "Samantha", "en", "assistant", "What's on my calendar?", None),
 ("cmd3", "Rishi", "en", "assistant", "Remind me to pay the electricity bill on Monday.", None),
 ("cmd4", "Rishi", "en", "assistant", "Send a message to Rahul saying I'm running late.", None),
 ("cmd5", "Rishi", "en", "assistant", "What's on my calendar today?", None),
 ("cmd6", "Lekha", "hi", "assistant", "कल सुबह नौ बजे मुझे याद दिलाना।", None),
 # real-style dictation: numbers, money, times, emails, names, punctuation (FLO_DICT_ONLY=d_ for these)
 ("d_in_en1", "Rishi", "en", "dictation", "Hi Ankit, the invoice for 45,000 rupees is due on March 15th. Please confirm by tomorrow.", "Hi Ankit, the invoice for forty five thousand rupees is due on March fifteenth. Please confirm by tomorrow."),
 ("d_in_en2", "Rishi", "en", "dictation", "My email is priya.sharma@gmail.com, and my phone number is 98765 43210.", None),
 ("d_in_en3", "Rishi", "en", "dictation", "We shipped version 2.4 on Monday, and the crash rate dropped from 3% to 0.5%.", None),
 ("d_in_en4", "Rishi", "en", "dictation", "Can we move the stand-up to 10:30? Also, Sneha from Bengaluru is joining the call.", None),
 ("d_in_en5", "Rishi", "en", "dictation", "Thanks for the update. I'll review the Figma designs tonight and share feedback on Slack.", None),
 ("d_us_en1", "Samantha", "en", "dictation", "Let's meet at 3 p.m. on Thursday. I'll send the agenda, the budget spreadsheet, and the Q3 roadmap.", None),
 ("d_hi1", "Lekha", "hi", "dictation", "मेरी फ्लाइट शाम सात बजे की है, मैं एयरपोर्ट से सीधे ऑफिस आऊँगा।", None),
 ("d_hi2", "Lekha", "hi", "dictation", "कृपया इस महीने की रिपोर्ट शुक्रवार तक भेज दीजिए।", None),
 ("d_hi3", "Lekha", "hi", "dictation", "आज बारिश बहुत तेज़ है, इसलिए मैं घर से काम करूँगा।", None),
 ("d_hien1", "Rishi", "hi-en", "dictation", "Bhai, aaj ka standup thoda late karte hain, mujhe ek client call hai.", "भाई, आज का स्टैंडअप थोड़ा लेट करते हैं, मुझे एक क्लाइंट कॉल है।"),
 ("d_hien2", "Lekha", "hi-en", "dictation", "Kal subah tak deck final kar dena, aur Rahul ko email bhi kar dena.", "कल सुबह तक डेक फाइनल कर देना, और राहुल को ईमेल भी कर देना।"),
 # Hinglish the way people dictate it (Rishi reading Roman letters): must come out as Hinglish, never translated
 ("hien_r3", "Rishi", "hi-en", "dictation", "Kal meeting mein deck bhej dena.", None),
 ("hien_r4", "Rishi", "hi-en", "dictation", "Yaar, mujhe lagta hai ki humein yeh feature next week tak ship karna chahiye.", None),
 ("hien_r5", "Rishi", "hi-en", "dictation", "Aaj shaam ko main thoda busy hoon, kal baat karte hain.", None),
 ("hien_r6", "Rishi", "hi-en", "assistant", "Kal subah Priya ko call karna yaad dila dena.", None),
]

# Hindi and Hinglish clips in Roman letters: what Flo types for them by default (Hinglish),
# scored with the meeting harness's spelling folds (`hinglish::wer` / `cer`).
roman = {
    "hi1": "Kal subah das baje meeting hai, sabko yaad dila dena.",
    "hi2": "Mujhe Rahul ko invoice bhejna hai.",
    "hi3": "Aaj ka kaam poora ho gaya, ab ghar ja raha hoon.",
    "hi4": "Kya tum shaam ko bazaar se doodh aur sabzi le aaoge?",
    "cmd6": "Kal subah nau baje mujhe yaad dilana.",
    "d_hi1": "Meri flight shaam saat baje ki hai, main airport se seedhe office aaunga.",
    "d_hi2": "Kripya is mahine ki report shukravar tak bhej dijiye.",
    "d_hi3": "Aaj baarish bahut tez hai, isliye main ghar se kaam karunga.",
}

RATE = "165"

# Hinglish read by Lekha is spoken from Devanagari, everything else from its own text
spoken = {
    "hien_l1": "प्रिया को बोलो कि प्रेजेंटेशन कल तक भेज दे।",
    "d_hien2": "कल सुबह तक डेक फाइनल कर देना, और राहुल को ईमेल भी कर देना।",
    # said the way a person dictates it
    "d_in_en2": "My email is priya dot sharma at gmail dot com, and my phone number is 98765 43210.",
    "d_in_en3": "We shipped version 2 point 4 on Monday, and the crash rate dropped from 3 percent to 0 point 5 percent.",
    "d_in_en4": "Can we move the stand-up to ten thirty? Also, Sneha from Bengaluru is joining the call.",
}
# No Gujarati voice ships with macOS `say`, so Gujarati is not in this synthetic set.

# The harder set (`… <out> hard` → hard.json): fast and slow speakers, a British voice, names and
# numbers, Hindi with English words in the middle of a sentence (read by the Hindi voice, the way
# people in Indian offices talk), a switch of language between sentences, one-breath replies and
# 30-60 s dictations. (name, voice, lang, kind, text, words per minute)
hard = [
 ("x_en_fast", "Rishi", "en", "dictation", "Let's push the deployment to tomorrow morning and tell the QA team to rerun the regression suite.", 215),
 ("x_en_slow", "Samantha", "en", "dictation", "I need three things from you: the signed contract, the updated pricing sheet, and the onboarding checklist.", 125),
 ("x_en_uk", "Daniel", "en", "dictation", "Could you schedule a thirty minute call with the design team on Wednesday afternoon?", 175),
 ("x_en_tech", "Rishi", "en", "dictation", "The API returns an error when the user ID is missing, so add a null check before the database query.", 180),
 ("x_en_names", "Rishi", "en", "dictation", "Loop in Aditya, Meera and Karthik on the email thread about the Hyderabad office.", 165),
 ("x_en_money", "Samantha", "en", "dictation", "The total comes to twelve hundred dollars, and the delivery is expected in the second week of June.", 165),
 ("x_en_short1", "Samantha", "en", "assistant", "Yes, send it.", 165),
 ("x_en_short2", "Rishi", "en", "assistant", "Open my inbox.", 165),
 ("x_hi_fast", "Lekha", "hi", "dictation", "मुझे लगता है कि हमें यह काम अगले हफ्ते तक खत्म कर लेना चाहिए।", 205),
 ("x_hi_q", "Lekha", "hi", "dictation", "आप कल कितने बजे ऑफिस पहुँचेंगे? मुझे आपसे कुछ ज़रूरी बात करनी है।", 165),
 ("x_hi_slow", "Lekha", "hi", "dictation", "बैंक का काम आज नहीं हो पाया, कल फिर से जाना पड़ेगा।", 135),
 ("x_hi_short", "Lekha", "hi", "assistant", "हाँ, ठीक है।", 165),
 ("x_cs1", "Lekha", "hi-en", "dictation", "Maine client ko proposal bhej diya hai, ab hum unke feedback ka wait kar rahe hain.", 165),
 ("x_cs2", "Lekha", "hi-en", "dictation", "Server down hai, isliye deployment kal subah karenge.", 165),
 ("x_cs3", "Rishi", "hi-en", "dictation", "Design review ke baad hum pricing page update karenge, theek hai?", 165),
 ("x_cs4", "Lekha", "hi-en", "dictation", "Meeting khatm ho gayi hai. Please send me the notes by evening.", 165),
 ("x_cs5", "Lekha", "hi-en", "dictation", "Theek hai, I will call you back in ten minutes, abhi main drive kar raha hoon.", 165),
 ("x_cs6", "Lekha", "hi-en", "dictation", "Is sprint mein humne login bug fix kiya aur dashboard ka naya design release kiya.", 185),
 ("x_long_en", "Rishi", "en", "dictation", "Hi everyone, here is a quick summary of today's planning meeting. We agreed to ship the new onboarding flow by the end of the month. The design team will share final mockups on Tuesday. Engineering needs two more days to finish the payment integration. Marketing wants a short demo video before the launch. Please add your open questions to the shared document, and we will go through them on Friday morning.", 170),
 ("x_long_hi", "Lekha", "hi", "dictation", "आज की मीटिंग में हमने तीन बातों पर चर्चा की। पहली बात यह है कि नया ऐप अगले महीने लॉन्च होगा। दूसरी बात यह है कि टीम को दो नए लोग चाहिए। तीसरी बात यह है कि बजट की मंज़ूरी अभी बाकी है। कृपया सब लोग शुक्रवार तक अपनी रिपोर्ट भेज दें।", 165),
 ("x_long_cs", "Lekha", "hi-en", "dictation", "Aaj ke standup mein teen updates hain. Backend team ne payment API complete kar di hai. Frontend par abhi checkout page ka kaam chal raha hai. Testing kal se shuru hogi, aur release Friday ko plan hai. Agar koi blocker hai to mujhe Slack par message kar dena.", 165),
]

hard_roman = {
    "x_hi_fast": "Mujhe lagta hai ki humein yeh kaam agle hafte tak khatm kar lena chahiye.",
    "x_hi_q": "Aap kal kitne baje office pahunchenge? Mujhe aapse kuch zaroori baat karni hai.",
    "x_hi_slow": "Bank ka kaam aaj nahin ho paya, kal phir se jaana padega.",
    "x_hi_short": "Haan, theek hai.",
    "x_long_hi": "Aaj ki meeting mein humne teen baaton par charcha ki. Pehli baat yeh hai ki naya app agle mahine launch hoga. Doosri baat yeh hai ki team ko do naye log chahiye. Teesri baat yeh hai ki budget ki manzoori abhi baaki hai. Kripya sab log shukravar tak apni report bhej dein.",
}

# what the Hindi voice is given to read for the code-switched clips
hard_spoken = {
    "x_cs1": "मैंने क्लाइंट को प्रपोज़ल भेज दिया है, अब हम उनके फीडबैक का वेट कर रहे हैं।",
    "x_cs2": "सर्वर डाउन है, इसलिए डिप्लॉयमेंट कल सुबह करेंगे।",
    "x_cs4": "मीटिंग खत्म हो गई है। Please send me the notes by evening.",
    "x_cs5": "ठीक है, I will call you back in ten minutes, अभी मैं ड्राइव कर रहा हूँ।",
    "x_cs6": "इस स्प्रिंट में हमने लॉगिन बग फिक्स किया और डैशबोर्ड का नया डिज़ाइन रिलीज़ किया।",
    "x_long_cs": "आज के स्टैंडअप में तीन अपडेट्स हैं। बैकएंड टीम ने पेमेंट ए पी आई कम्प्लीट कर दी है। फ्रंटएंड पर अभी चेकआउट पेज का काम चल रहा है। टेस्टिंग कल से शुरू होगी, और रिलीज़ फ्राइडे को प्लान है। अगर कोई ब्लॉकर है तो मुझे स्लैक पर मैसेज कर देना।",
}


def render(out, name, voice, text, rate=RATE):
    aiff, wav = os.path.join(out, name + ".aiff"), os.path.join(out, name + ".wav")
    # -r: words per minute. The en_IN Siri voices default to ~300 wpm, twice a real speaker.
    subprocess.run(["say", "-v", voice, "-r", str(rate), "-o", aiff, text], check=True)
    subprocess.run(["afconvert", "-f", "WAVE", "-d", "LEI16@16000", "-c", "1", aiff, wav], check=True)
    os.remove(aiff)
    return wav


def main():
    out = sys.argv[1] if len(sys.argv) > 1 else "/tmp/flo-dictation-clips"
    os.makedirs(out, exist_ok=True)
    man = []
    if len(sys.argv) > 2 and sys.argv[2] == "hard":
        for name, voice, lang, kind, text, rate in hard:
            wav = render(out, name, voice, hard_spoken.get(name, text), rate)
            man.append({"name": name, "voice": voice, "lang": lang, "kind": kind, "text": text, "alt": None, "wav": wav,
                        "roman": hard_roman.get(name, text if lang == "hi-en" else None)})
        with open(os.path.join(out, "hard.json"), "w") as f:
            json.dump(man, f, ensure_ascii=False, indent=1)
        print(f"{len(man)} hard clips in {out}")
        return
    for name, voice, lang, kind, text, alt in clips:
        wav = render(out, name, voice, spoken.get(name, text))
        man.append({"name": name, "voice": voice, "lang": lang, "kind": kind, "text": text, "alt": alt, "wav": wav,
                    "roman": roman.get(name, text if lang == "hi-en" else None)})
    with open(os.path.join(out, "manifest.json"), "w") as f:
        json.dump(man, f, ensure_ascii=False, indent=1)
    print(f"{len(man)} clips in {out}")


if __name__ == "__main__":
    main()
