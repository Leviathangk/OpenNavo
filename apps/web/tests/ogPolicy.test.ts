import { describe, expect, it } from 'vitest';
import { isNoindexRobots, shouldRenderPackageOgImage, shouldRenderRouteOgImage } from '../app/utils/ogPolicy';

const OPEN_LOCALES = ['en-US', 'zh-CN', 'ja-JP', 'es-ES', 'pt-BR', 'ru-RU'] as const;

describe('OG image rendering policy', () => {
  it('detects noindex directives accurately', () => {
    expect(isNoindexRobots('noindex, follow')).toBe(true);
    expect(isNoindexRobots('NOINDEX')).toBe(true);
    expect(isNoindexRobots('index, follow, max-image-preview:large')).toBe(false);
    expect(isNoindexRobots(undefined)).toBe(false);
    expect(isNoindexRobots(null)).toBe(false);
  });

  it('always skips dynamic OG images on details and dependencies tabs', () => {
    const indexable = {
      pages: {
        overview: { robots: 'index, follow' },
        versions: { robots: 'index, follow' },
        details: { robots: 'noindex, follow' },
        dependencies: { robots: 'noindex, follow' }
      }
    };
    expect(shouldRenderPackageOgImage('details', indexable)).toBe(false);
    expect(shouldRenderPackageOgImage('dependencies', indexable)).toBe(false);
    expect(shouldRenderPackageOgImage('details', undefined)).toBe(false);
    expect(shouldRenderPackageOgImage('dependencies', undefined)).toBe(false);
  });

  it('skips dynamic OG images for noindex overview pages (fonts, closed locales, hidden apps)', () => {
    const noindexApp = {
      pages: {
        overview: { robots: 'noindex, follow' },
        versions: { robots: 'noindex, follow' },
        troubleshooting: { robots: 'noindex, follow' }
      }
    };
    expect(shouldRenderPackageOgImage('overview', noindexApp)).toBe(false);
    expect(shouldRenderPackageOgImage('versions', noindexApp)).toBe(false);
    expect(shouldRenderPackageOgImage('troubleshooting', noindexApp)).toBe(false);
  });

  it('keeps dynamic OG images for indexable overview, versions and troubleshooting pages', () => {
    const indexableApp = {
      pages: {
        overview: { robots: 'index, follow, max-image-preview:large' },
        versions: { robots: 'noindex, follow' },
        troubleshooting: { robots: 'index, follow' }
      }
    };
    expect(shouldRenderPackageOgImage('overview', indexableApp)).toBe(true);
    expect(shouldRenderPackageOgImage('versions', indexableApp)).toBe(true);
    expect(shouldRenderPackageOgImage('troubleshooting', indexableApp)).toBe(true);
    // Older API omitting indexing still renders on overview/versions.
    expect(shouldRenderPackageOgImage('overview', undefined)).toBe(true);
    expect(shouldRenderPackageOgImage('versions', undefined)).toBe(true);
  });

  it('skips route OG images on closed locales, noindex query variants and explicit noindex states', () => {
    expect(
      shouldRenderRouteOgImage({
        path: '/categories/utilities',
        fullPath: '/categories/utilities',
        locale: 'en-US',
        openLocales: OPEN_LOCALES
      })
    ).toBe(true);
    expect(
      shouldRenderRouteOgImage({
        path: '/zh/rankings',
        fullPath: '/zh/rankings',
        locale: 'zh-CN',
        openLocales: OPEN_LOCALES
      })
    ).toBe(true);
    expect(
      shouldRenderRouteOgImage({
        path: '/it/categories/utilities',
        fullPath: '/it/categories/utilities',
        locale: 'it-IT',
        openLocales: OPEN_LOCALES
      })
    ).toBe(false);
    expect(
      shouldRenderRouteOgImage({
        path: '/zh-hant/apps',
        fullPath: '/zh-hant/apps',
        locale: 'zh-Hant',
        openLocales: OPEN_LOCALES
      })
    ).toBe(false);
    expect(
      shouldRenderRouteOgImage({
        path: '/categories/utilities',
        fullPath: '/categories/utilities?sort=name',
        locale: 'en-US',
        openLocales: OPEN_LOCALES
      })
    ).toBe(false);
    expect(
      shouldRenderRouteOgImage({
        path: '/recent',
        fullPath: '/recent?page=2',
        locale: 'en-US',
        openLocales: OPEN_LOCALES
      })
    ).toBe(false);
    expect(
      shouldRenderRouteOgImage({
        path: '/background-items',
        fullPath: '/background-items?q=adobe',
        locale: 'en-US',
        openLocales: OPEN_LOCALES
      })
    ).toBe(false);
    expect(
      shouldRenderRouteOgImage({
        path: '/browse/x',
        fullPath: '/browse/x',
        locale: 'en-US',
        openLocales: OPEN_LOCALES,
        noindex: true
      })
    ).toBe(false);
  });
});
