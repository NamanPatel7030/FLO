#!/bin/bash
# Drives the voice bubble on a running emulator (or phone) with a DEBUG build, and checks that what
# was "said" ends up typed in another app's text field. No microphone needed: debug builds can script
# the recognizer or feed it a recording (modules/flo-bubble/android/src/debug/.../FloDebug.kt).
#
#   cd android && ./gradlew assembleDebug          # after "debuggableVariants = []" in app/build.gradle,
#                                                   # so the debug APK carries its own JS bundle
#   adb install -r app/build/outputs/apk/debug/app-debug.apk
#   Open Flo, pair it, and turn the bubble on in Settings > Voice bubble (once).
#   ../scripts/emulator-smoke.sh [clip.pcm]
#
# With a clip (16 kHz mono 16-bit raw PCM, Android 13+) the phone's real recognizers transcribe it:
#   say -v Samantha -o c.aiff "send the report by Friday" && afconvert -f WAVE -d LEI16@16000 -c 1 c.aiff c.wav
#   (head -c 16000 /dev/zero; tail -c +45 c.wav; head -c 48000 /dev/zero) > clip.pcm
#
# Do not run `uiautomator dump` while testing the bubble: UiAutomation switches every accessibility
# service off while it is connected, the bubble included.
set -euo pipefail
PKG=com.flo.companion
B="adb shell am broadcast -a $PKG.DEBUG_BUBBLE -p $PKG"
say() { printf '%s\n' "$*"; }
fail() { say "FAIL: $*"; exit 1; }

adb shell pm list packages | grep -q "$PKG" || fail "Flo is not installed"
adb shell settings get secure enabled_accessibility_services | grep -q "$PKG/expo.modules.flobubble.FloBubbleService" \
  || fail "turn the bubble on first (Flo, Settings, Voice bubble)"
adb shell "run-as $PKG true" 2>/dev/null || fail "this needs a debug build (run-as)"
adb shell setprop log.tag.FloBubble DEBUG
adb logcat -c

# a screen with plain text fields: the system "new contact" form (opened afresh, so that tapping its
# field is a new focus event even when an earlier run left the form open)
adb shell am force-stop com.google.android.contacts 2>/dev/null || true
adb shell input keyevent 3
sleep 1
adb shell am start -a android.intent.action.INSERT -t vnd.android.cursor.dir/contact >/dev/null
sleep 5
size=$(adb shell wm size | tail -1 | sed 's/.*: //')
W=${size%x*}; H=${size#*x}
adb shell input tap $((W / 2)) $((H * 42 / 100))   # the first text field
sleep 3
adb logcat -d -s FloBubble | grep -q "show: ok" || fail "the bubble did not appear beside the text field"
say "ok  bubble appeared"

history() { adb shell "run-as $PKG cat shared_prefs/flo_bubble.xml" | grep -o 'name="history">[^<]*' | head -c 600; }
before=$(history | md5 2>/dev/null || history | md5sum)

if [ $# -ge 1 ]; then
  adb shell "run-as $PKG sh -c 'cat > files/smoke.pcm'" < "$1"
  $B --ez fake false --es audio smoke.pcm >/dev/null
else
  $B --ez fake true >/dev/null
fi

# the bubble rests on the right edge, just above the keyboard or the field
# ("frame=[-21,753][184,958]" on Android 14+, "mFrame=[..][..]" before; it may hang over the edge: negative x)
bounds=$(adb shell dumpsys window windows | grep -A20 "ty=ACCESSIBILITY_OVERLAY" | grep -m1 -oE "[ m][fF]rame=\[-?[0-9]+,-?[0-9]+\]\[-?[0-9]+,-?[0-9]+\]" || true)
[ -n "$bounds" ] || fail "no bubble window"
nums=($(echo "$bounds" | grep -oE "\-?[0-9]+"))
adb shell input tap $(((nums[0] + nums[2]) / 2)) $(((nums[1] + nums[3]) / 2))
sleep 2
adb logcat -d -s FloBubble | grep -q "ready" || fail "tapping the bubble did not start listening"
say "ok  listening"

if [ $# -ge 1 ]; then
  sleep 10
else
  adb shell "am broadcast -a $PKG.DEBUG_BUBBLE -p $PKG --es partial 'um so the plan'" >/dev/null
  adb shell "am broadcast -a $PKG.DEBUG_BUBBLE -p $PKG --es final 'um so the the plan is ready comma send it today'" >/dev/null
  sleep 3
fi
adb logcat -d -s FloBubble | grep -q "insert typed=true" || fail "nothing was typed into the field"
after=$(history | md5 2>/dev/null || history | md5sum)
[ "$before" != "$after" ] || fail "the dictation is not in the bubble's Recent list"
say "ok  typed into the field: $(history | sed 's/^[^{]*{&quot;kind&quot;:&quot;[a-z]*&quot;,&quot;text&quot;:&quot;//; s/&quot;.*//' | head -c 200)"
$B --ez fake false --es audio "''" >/dev/null 2>&1 || true
say "PASS"
