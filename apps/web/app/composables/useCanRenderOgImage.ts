import { LOCALES } from '@opennavo/shared';
import { shouldRenderRouteOgImage } from '~/utils/ogPolicy';

/**
 * Whether the current route should emit a dynamic Satori OG image. Skips closed locales,
 * noindex query variants (sort/filter/search/recent page 2+), and page-specific noindex states
 * so Satori renders and Redis image-cache stay focused on indexable pages.
 */
export function useCanRenderOgImage(noindex = false): boolean {
  const { locale } = useI18n();
  const route = useRoute();
  const settings = useSiteSettings();
  const openLocales = settings.value?.pages.openLocales ?? [...LOCALES];
  return shouldRenderRouteOgImage({
    path: route.path,
    fullPath: route.fullPath,
    locale: toAppLocale(locale.value),
    openLocales,
    noindex
  });
}
