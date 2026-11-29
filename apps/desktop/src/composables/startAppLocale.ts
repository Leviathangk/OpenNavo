import { i18n, loadLocale } from '@/i18n';
import { commands, events, unwrap } from '@/ipc/client';
import type { Ref } from 'vue';
import type { DesktopLocale as Locale } from '@opennavo/shared';

/** Both windows read only the effective language; tray does not read full settings. */
export async function startAppLocale(
  current: Ref<Locale> = i18n.global.locale,
  root = document.documentElement,
  loadMessages: (locale: Locale) => Promise<void> = loadLocale
) {
  let latest = 0;
  let active = current.value;
  const apply = async (locale: Locale) => {
    const request = ++latest;
    try {
      await loadMessages(locale);
    } catch (error) {
      console.error(`The ${locale} messages could not be loaded`, error);
      // Keep the last locale whose messages loaded. During startup this leaves the i18n
      // fallback (en-US) active instead of claiming a locale vue-i18n cannot render.
      if (request === latest) root.lang = active;
      return;
    }
    // A newer locale event won while this chunk was loading; it now owns the active locale.
    if (request !== latest) return;
    active = locale;
    current.value = locale;
    root.lang = locale;
  };
  await apply(await unwrap(commands.localeGet()).catch(() => 'en-US' as const));
  let received = false;
  const stop = await events.localeChanged.listen(event => {
    received = true;
    void apply(event.payload.locale);
  });
  // Language can change between initial read and subscription; reread without overwriting newer events.
  const reread = await unwrap(commands.localeGet()).catch(() => null);
  if (reread && !received) await apply(reread);
  return stop;
}
