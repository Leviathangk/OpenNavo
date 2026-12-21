import { unwrap } from '@opennavo/api';
import { utcDay } from '@opennavo/shared';
import { withVariantNames } from '~/utils/seoTitles';

/**
 * Apps and collections per Discover group (T1): the server renders exactly this many in every group, and
 * the API returns no more, so the HTML and the payload hold the same set on every screen.
 */
export const HOME_SECTION_SIZE = 12;

/** Homepage data: Discover and rail share a cache key and one SSR request. */
export function useHome() {
  const { locale } = useI18n();
  const api = useApi();
  // Anchor the UTC day to the server render timestamp carried in payload (plugins/dates.ts) so
  // cached HTML hydrated across UTC midnight matches its __NUXT_DATA__ entry without hydration
  // mismatches or post-hydration refetches; client navigations after onNuxtReady use the live clock.
  const renderedAt = useState<number | null>('onv:rendered-at', () => null);
  const day = utcDay(new Date(renderedAt.value ?? Date.now()));
  return useAsyncData(
    () => `home:${locale.value}:${day}`,
    () => unwrap(api.GET('/home', { params: { query: { sectionSize: HOME_SECTION_SIZE } } })),
    { transform: withVariantNames }
  );
}

/** Weekly popular apps (top four over 30 days) are supplementary: null on failure hides the section without affecting the homepage. */
export function useWeeklyTop() {
  const { locale } = useI18n();
  const api = useApi();
  return useAsyncData(
    () => `home:weekly:${locale.value}`,
    () =>
      unwrap(
        api.GET('/rankings', { params: { query: { kind: 'cask', includeFonts: true, period: '30d', size: 4 } } })
      ).catch(() => null),
    { transform: withVariantNames }
  );
}
