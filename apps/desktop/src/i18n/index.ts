import { createI18n } from 'vue-i18n';
import { DEFAULT_LOCALE, pluralRules } from '@opennavo/shared';
import type { DesktopLocale as Locale } from '@opennavo/shared';
import enUS from './en-US';
import type zhCN from './zh-CN';

export type MessageSchema = typeof zhCN;

// Only the fallback ships with the entry; loadLocale fills the remaining records before use.
const initialMessages = { 'en-US': enUS } as unknown as Record<Locale, MessageSchema>;

// Main and tray windows read the effective locale before mounting, then listen for locale:changed.
export const i18n = createI18n<[MessageSchema], Locale, false>({
  legacy: false,
  pluralRules,
  locale: DEFAULT_LOCALE,
  fallbackLocale: DEFAULT_LOCALE,
  messages: initialMessages
});

type LazyLocale = Exclude<Locale, 'en-US'>;
type LocaleModule = { default: MessageSchema };

/**
 * Every window creates its own webview, so eagerly importing all ten translations made each
 * confirmation and popover parse roughly 1.5 MB of JavaScript before it could paint. Keep the
 * fallback language in the entry and fetch the selected language as its own chunk instead.
 */
const lazyMessages: Record<LazyLocale, () => Promise<LocaleModule>> = {
  'zh-CN': () => import('./zh-CN'),
  'ja-JP': () => import('./ja-JP.json'),
  'es-ES': () => import('./es-ES.json'),
  'pt-BR': () => import('./pt-BR.json'),
  'ru-RU': () => import('./ru-RU.json'),
  'de-DE': () => import('./de-DE.json'),
  'fr-FR': () => import('./fr-FR.json'),
  'it-IT': () => import('./it-IT.json'),
  'zh-Hant': () => import('./zh-Hant.json')
};

const loaded = new Set<Locale>([DEFAULT_LOCALE]);
const loading = new Map<Locale, Promise<void>>();

/** Load a locale's messages once; callers await this before making it the active locale. */
export function loadLocale(locale: Locale): Promise<void> {
  if (loaded.has(locale)) return Promise.resolve();
  if (locale === 'en-US') return Promise.resolve();
  const inFlight = loading.get(locale);
  if (inFlight) return inFlight;
  const pending = lazyMessages[locale]()
    .then(module => {
      i18n.global.setLocaleMessage(locale, module.default);
      loaded.add(locale);
    })
    .finally(() => loading.delete(locale));
  loading.set(locale, pending);
  return pending;
}
