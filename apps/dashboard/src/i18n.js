import ko from './locales/ko.json';
import ja from './locales/ja.json';
import zh from './locales/zh-CN.json';

export const locales = {
  ko: '한국어',
  'zh-CN': '简体中文',
  ja: '日本語',
  en: 'English'
};

const messages = {
  ko,
  'zh-CN': zh,
  ja,
  en: {
    account_unavailable: 'Account settings are temporarily unavailable. Try again shortly.',
    invalid_origin: 'Invalid request origin.',
    sign_in_required: 'Sign in to VMOtter.',
    invalid_password_length: 'Use at least {min} characters and at most {max} bytes.',
    password_unchanged: 'Choose a password different from your current password.',
    password_rate_limited: 'Wait a moment before trying again.',
    incorrect_current_password: 'The current password is incorrect.'
  }
};

const preferenceKey = 'vmotter.locale';

export function initialLocale() {
  try {
    const saved = localStorage.getItem(preferenceKey);
    if (Object.hasOwn(locales, saved)) return saved;
  } catch {}
  for (const language of navigator.languages) {
    const primary = language.toLowerCase().split('-')[0];
    if (primary === 'zh') return 'zh-CN';
    if (Object.hasOwn(locales, primary)) return primary;
  }
  return 'en';
}

export function rememberLocale(locale) {
  try {
    localStorage.setItem(preferenceKey, locale);
  } catch {}
}

export function translate(locale, message, values = {}) {
  const catalog = messages[locale];
  const text = Object.hasOwn(catalog, message) ? catalog[message]
    : Object.hasOwn(messages.en, message) ? messages.en[message] : message;
  return text.replace(/\{(\w+)\}/g, (placeholder, key) => values[key] ?? placeholder);
}
