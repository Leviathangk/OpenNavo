import { beforeAll } from 'vitest';
import { DESKTOP_LOCALES } from '@opennavo/shared/locales';
import { loadLocale } from '@/i18n';

// Production fetches only the active language. Tests frequently switch all ten in one file, so
// load them once up front instead of making every case await its own chunk.
beforeAll(async () => {
  await Promise.all(DESKTOP_LOCALES.map(loadLocale));
});
