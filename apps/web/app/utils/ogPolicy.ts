import type { SiteLocale } from '@opennavo/shared';
import { queryNoindex } from '~~/shared/utils/routeQuery';

export type PackageOgTab = 'overview' | 'versions' | 'dependencies' | 'details' | 'troubleshooting';

interface PageRobotsLike {
  robots?: string | null;
}

interface PackageIndexingLike {
  pages?: Partial<Record<PackageOgTab, PageRobotsLike | undefined>> | null;
}

/** True when a robots directive explicitly opts the page out of search indexing. */
export function isNoindexRobots(robots: string | null | undefined): boolean {
  return typeof robots === 'string' && /(?:^|[,\s])noindex(?:[,\s]|$)/i.test(robots);
}

/**
 * Dynamic Satori OG images are expensive to render and live in a bounded Redis pool. Skip them on
 * tabs that are always noindex (/details, /dependencies) and on pages the API marks noindex
 * (closed locales, unindexed fonts, hidden/unavailable packages) so image-cache stays focused on
 * indexable pages. When the backend omits `indexing`, keep rendering on overview/versions/troubleshooting.
 */
export function shouldRenderPackageOgImage(
  tab: PackageOgTab,
  indexing: PackageIndexingLike | null | undefined
): boolean {
  if (tab === 'details' || tab === 'dependencies') return false;
  const pages = indexing?.pages;
  if (!pages) return true;
  if (tab === 'versions') return !isNoindexRobots(pages.overview?.robots);
  return !isNoindexRobots((pages[tab] ?? pages.overview)?.robots);
}

/**
 * Skip dynamic Satori OG images on pages that are themselves noindex: closed locales, sorted/filtered
 * or paginated-noindex query variants (ROUTE_QUERY.noindexIf), sparse browse leaves, empty lists,
 * and background-item index pages with no verified descriptions.
 */
export function shouldRenderRouteOgImage(options: {
  path: string;
  fullPath: string;
  locale: SiteLocale;
  openLocales: readonly SiteLocale[];
  noindex?: boolean;
}): boolean {
  if (options.noindex) return false;
  if (!options.openLocales.includes(options.locale)) return false;
  const query = new URL(options.fullPath, 'https://contract.invalid').searchParams;
  return !queryNoindex(options.path, query);
}
