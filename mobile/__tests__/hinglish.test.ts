import cases from '../modules/flo-bubble/hinglish-cases.json';
import { cleanDictation } from '../src/lib/cleanup';
import { HINGLISH_ENGLISH, HINGLISH_WORDS, hinglish, hinglishCase } from '../src/lib/hinglish';

declare const __dirname: string;
// eslint-disable-next-line @typescript-eslint/no-require-imports
const fs = require('fs') as { readFileSync(path: string, encoding: 'utf8'): string };

describe('hinglish (shared cases with FloRoman.kt)', () => {
  it.each(cases.cases as [string, string][])('%s → %s', (input, out) => {
    expect(hinglish(input)).toBe(out);
  });

  // found on the emulator: Google's en-IN recognizer typed "Namaste main cal subah ... a rahe hain"
  it.each(cases.settle as [string, string][])('heard by an English recognizer: %s → %s', (input, out) => {
    expect(hinglishCase(input)).toBe(out);
  });

  it('leaves text without Devanagari untouched', () => {
    expect(hinglish('Kal milte hain, ok?')).toBe('Kal milte hain, ok?');
  });

  it('is what a Hinglish dictation is typed as: English letters, a capital, a full stop', () => {
    const o = { lang: 'hi-IN', punctuation: true, words: [], romanize: true };
    expect(cleanDictation('मुझे कल मीटिंग में जाना है और रिपोर्ट भेजनी है', o)).toBe('Mujhe kal meeting mein jana hai aur report bhejni hai.');
    // Hindi itself stays in Devanagari
    expect(cleanDictation('मुझे कल जाना है', { ...o, romanize: false })).toBe('मुझे कल जाना है');
  });

  // the bubble (Kotlin) and the app (TypeScript) must know the same words
  it('has the same word lists as FloRoman.kt', () => {
    const kt = fs.readFileSync(`${__dirname}/../modules/flo-bubble/android/src/main/java/expo/modules/flobubble/FloRoman.kt`, 'utf8');
    const block = (name: string) => {
      const body = kt.slice(kt.indexOf(`// ${name}-BEGIN`), kt.indexOf(`// ${name}-END`));
      return [...body.matchAll(/"((?:[^"\\]|\\.)*)"/g)]
        .map((m) => m[1])
        .join('')
        .replace(/\\u00a0/g, ' ');
    };
    expect(block('WORDS')).toBe(HINGLISH_WORDS);
    expect(block('ENGLISH')).toBe(HINGLISH_ENGLISH);
  });
});
