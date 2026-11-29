import React, { useRef, useState } from 'react';
import {
  KeyboardAvoidingView,
  Platform,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  TextInput,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { ApiError } from '../api/client';
import { DEFAULT_SERVER, isValidCode, normalizeCode, normalizeServerUrl, type PairKey, type PairTarget } from '../lib/pairing';
import { IconButton, PrimaryButton } from '../ui/Buttons';
import { GlassCard } from '../ui/Glass';
import { Icon } from '../ui/Icons';
import { absFill, colors, fonts, radius, type, themed } from '../ui/theme';

export function EnterCodeScreen({
  onBack,
  onPair,
  initialServer,
  initialCode,
  initialKey,
}: {
  onBack: () => void;
  onPair: (t: PairTarget) => Promise<void>;
  initialServer?: string;
  initialCode?: string;
  /** the pairing key of a flo-pair:// link that opened this screen (kept only for that exact server + code) */
  initialKey?: PairKey;
}) {
  const insets = useSafeAreaInsets();
  const [server, setServer] = useState(initialServer || DEFAULT_SERVER);
  const [advanced, setAdvanced] = useState(!!initialServer && normalizeServerUrl(initialServer) !== DEFAULT_SERVER);
  const [code, setCode] = useState(normalizeCode(initialCode ?? '').slice(0, 6));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [codeFocused, setCodeFocused] = useState(false);
  const codeRef = useRef<React.ComponentRef<typeof TextInput>>(null);

  const serverUrl = normalizeServerUrl(server);
  const canSubmit = !!serverUrl && isValidCode(code) && !busy;

  async function submit() {
    if (!serverUrl) return setError('That server address looks wrong. Leave it as flo.hellonaman.com unless you run your own.');
    if (!isValidCode(code)) return setError('The code is 6 digits. It is shown under the QR code on your computer.');
    setBusy(true);
    setError(null);
    try {
      const target: PairTarget = { server: serverUrl, code: normalizeCode(code) };
      // a key belongs to one code on one server: typing anything else pairs without it
      if (initialKey && initialServer && normalizeServerUrl(initialServer) === serverUrl && normalizeCode(initialCode ?? '') === target.code) target.key = initialKey;
      await onPair(target);
    } catch (e) {
      if (e instanceof ApiError && e.status === 0) {
        setError(
          serverUrl === DEFAULT_SERVER
            ? "Couldn't reach Flo. Check your internet connection and try again."
            : `Couldn't reach ${serverUrl}. Check the address under Advanced, or switch back to flo.hellonaman.com.`,
        );
      } else if (e instanceof ApiError && (e.status === 400 || e.status === 401 || e.status === 404)) {
        setError('That code is wrong or has expired. Make a new one on your computer (codes last 5 minutes).');
      } else {
        setError(e instanceof Error ? e.message : 'Pairing failed.');
      }
    } finally {
      setBusy(false);
    }
  }

  const digits = code.padEnd(6, ' ').split('');
  const activeIndex = Math.min(code.length, 5);

  return (
    <KeyboardAvoidingView style={{ flex: 1 }} behavior={Platform.OS === 'ios' ? 'padding' : undefined}>
      <ScrollView
        keyboardShouldPersistTaps="handled"
        contentContainerStyle={[styles.root, { paddingTop: insets.top + 10, paddingBottom: insets.bottom + 24 }]}
      >
        <View style={styles.header}>
          <IconButton label="Back" onPress={onBack}>
            <Icon name="back" color={colors.ink} />
          </IconButton>
        </View>

        <Text style={[type.micro, { marginTop: 22 }]}>Pair manually</Text>
        <Text style={[type.display, { marginTop: 8 }]}>Enter your code</Text>
        <Text style={[type.body, { marginTop: 10 }]}>
          Find the 6-digit code under the QR on your computer. It expires after 5 minutes.
        </Text>

        <Text style={styles.label}>Pairing code</Text>
        <Pressable onPress={() => codeRef.current?.focus()} style={styles.codeRow}>
          {digits.map((d, i) => {
            const active = codeFocused && i === activeIndex;
            return (
              <React.Fragment key={i}>
                {i === 3 && <View style={styles.dash} />}
                <View style={[styles.cell, d.trim() && styles.cellFilled, active && styles.cellActive]}>
                  <Text style={styles.cellText}>{d.trim()}</Text>
                </View>
              </React.Fragment>
            );
          })}
          <TextInput
            ref={codeRef}
            testID="code-input"
            value={code}
            onChangeText={(t) => setCode(normalizeCode(t).slice(0, 6))}
            onFocus={() => setCodeFocused(true)}
            onBlur={() => setCodeFocused(false)}
            keyboardType="number-pad"
            maxLength={7}
            textContentType="oneTimeCode"
            autoComplete="one-time-code"
            style={styles.hiddenInput}
            caretHidden
          />
        </Pressable>


        <Pressable
          testID="advanced"
          accessibilityRole="button"
          accessibilityState={{ expanded: advanced }}
          onPress={() => setAdvanced((v) => !v)}
          style={styles.advanced}
        >
          <Icon name="server" size={15} color={colors.inkMuted} />
          <Text style={type.small}>Advanced: custom server</Text>
          <Icon name={advanced ? 'close' : 'chevron'} size={14} color={colors.inkMuted} />
        </Pressable>
        {advanced && (
          <>
            <GlassCard radius={radius.md} style={styles.inputCard}>
              <Icon name="server" size={18} color={colors.inkMuted} />
              <TextInput
                testID="server-input"
                value={server}
                onChangeText={setServer}
                placeholder="flo.hellonaman.com"
                placeholderTextColor={colors.inkFaint}
                autoCapitalize="none"
                autoCorrect={false}
                keyboardType="url"
                style={styles.input}
              />
              {!!serverUrl && <Icon name="check" size={18} color={colors.green} />}
            </GlassCard>
            {!!serverUrl && <Text style={styles.resolved}>Will connect to {serverUrl}</Text>}
          </>
        )}

        {!!error && (
          <View style={styles.error}>
            <Text style={styles.errorText}>{error}</Text>
          </View>
        )}

        <View style={{ flex: 1, minHeight: 28 }} />
        <PrimaryButton testID="pair" label="Pair" loading={busy} disabled={!canSubmit} onPress={submit} />
      </ScrollView>
    </KeyboardAvoidingView>
  );
}

const styles = themed(() => StyleSheet.create({
  root: { flexGrow: 1, paddingHorizontal: 24 },
  header: { flexDirection: 'row' },
  label: { ...type.micro, marginTop: 28, marginBottom: 10 },
  inputCard: { flexDirection: 'row', alignItems: 'center', gap: 12, paddingHorizontal: 16, height: 56 },
  input: {
    flex: 1,
    fontFamily: fonts.medium,
    fontSize: 16,
    color: colors.ink,
    height: '100%',
    ...(Platform.OS === 'web' ? ({ outlineStyle: 'none' } as object) : {}),
  },
  resolved: { ...type.small, marginTop: 8, color: colors.inkFaint },
  advanced: { flexDirection: 'row', alignItems: 'center', gap: 8, marginTop: 22, marginBottom: 10, alignSelf: 'flex-start' },
  codeRow: { flexDirection: 'row', alignItems: 'center', gap: 8 },
  cell: {
    flex: 1,
    height: 62,
    borderRadius: 18,
    backgroundColor: colors.glass,
    borderWidth: 1,
    borderColor: colors.glassBorder,
    alignItems: 'center',
    justifyContent: 'center',
  },
  cellFilled: { backgroundColor: colors.glassStrong, borderColor: colors.sky },
  cellActive: { borderColor: colors.sky, borderWidth: 1.5 },
  cellText: { fontFamily: fonts.semibold, fontSize: 26, color: colors.ink },
  dash: { width: 10, height: 2, borderRadius: 1, backgroundColor: colors.inkFaint },
  hiddenInput: { ...absFill, opacity: 0.011, color: 'transparent', fontSize: 1 },
  error: {
    marginTop: 18,
    padding: 14,
    borderRadius: 16,
    backgroundColor: colors.errorBg,
    borderWidth: 1,
    borderColor: colors.errorBorder,
  },
  errorText: { ...type.small, color: colors.errorText },
}));
