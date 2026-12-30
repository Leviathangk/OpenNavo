import { createError } from 'h3';
import { labelPath } from '../../shared/utils/backgroundLabels';
import { randomUUID } from 'node:crypto';
import type { PublicComponents, SiteSettings } from '@opennavo/api';
import { BRAND, LOCALES, VERSION_PAGE_MIN_NOTES } from '@opennavo/shared';
import {
  packageSitemapBucket,
  packageSitemapName,
  packageSitemaps,
  SITEMAP_BUCKET_COUNT,
  sitemapBucketIndex,
  VERSIONS_SITEMAP_PILOT_TOKENS,
  type PackageSitemapGroup
} from '../../shared/utils/sitemapBuckets';
import { MAX_CACHE_ENTRY_BYTES, PAGE_CACHE_TTL_SECONDS } from '../utils/boundedCache';
import { BACKGROUND_PAGE_SIZE, indexPageNoindex } from '../../app/utils/backgroundItems';
import { BROWSE_PAGE_SIZE, MIN_INDEXABLE_BROWSE_ITEMS } from '../../app/utils/browse';
import {
  formatSitemapLastmod,
  localizedEntries,
  openLocaleEntries,
  pageLocaleEntries,
  staticSitemapLocale
} from '../utils/sitemapEntries';
import { createStaleCache, type StaleCache } from '../utils/staleCache';

type SitemapEntry = PublicComponents['schemas']['SitemapEntry'];
type SitemapLocale = PublicComponents['schemas']['SitemapLocale'];
type BackgroundItem = PublicComponents['schemas']['BackgroundItem'];
type Locale = PublicComponents['schemas']['Locale'];
type LocalizedEntry = ReturnType<typeof localizedEntries>[number];

interface CategoryNode {
  slug: string;
  hiddenByDefault: boolean;
  /** Apps the category page lists by default; older APIs omit it. */
  packageCount?: number;
  children: CategoryNode[];
}

const PAGE_SIZE = 500;
/**
 * Stored snapshot chunks stay well below the cache's entry limit, which silently drops anything larger:
 * a page of records whose slimmed form is still bigger is split further (slimRecord, chunkRecords).
 */
const CHUNK_BYTES = Math.floor(MAX_CACHE_ENTRY_BYTES * 0.75);
/** XML sitemaps may contain at most 50,000 URLs. This is also the memory guard for dynamic groups. */
export const SITEMAP_URL_LIMIT = 50_000;
/** Refuse a catalog snapshot before a hostile or corrupted API response can fill the Node heap. */
export const MAX_SNAPSHOT_RECORDS = 100_000;
/** Leave room for every open locale while building label/path maps. */
const MAX_BACKGROUND_LABELS = SITEMAP_URL_LIMIT;
/**
 * Sitemaps may trail the catalog by up to half an hour (IndexNow announces changes as they happen): a
 * catalog snapshot, and the index's list of populated buckets, are used as they are for this long
 * and then served stale while one rebuild per process runs behind the response. A rebuild reads every
 * page of per-language decisions from the API, so it stays rare.
 */
export const SNAPSHOT_FRESH_MS = 30 * 60_000;
/** After a failed background rebuild, the stale snapshot keeps answering this long before a retry. */
export const SNAPSHOT_RETRY_MS = 30_000;
/** Snapshots stay readable as long as the cache storage keeps anything, so stale ones answer at once. */
const SNAPSHOT_TTL_SECONDS = PAGE_CACHE_TTL_SECONDS;

/** The approved pilot tokens the API serves; the shared copy answers before the API does or without the field. */
function pilotTokenSet(settings: SiteSettings): ReadonlySet<string> {
  return new Set(settings.pages.versionsSitemapPilot ?? VERSIONS_SITEMAP_PILOT_TOKENS);
}

/** Versions buckets that hold approved pilot URLs while the global versions sitemap is off. */
function pilotBucketSet(settings: SiteSettings): ReadonlySet<string> {
  return new Set([...pilotTokenSet(settings)].map(token => packageSitemapName('versions', token)));
}

/**
 * Whether the API applies the pilot in its page decisions. The public settings carry the pilot list only
 * after the API does; an older API reports the pilot's pages as not listed, so the web keeps its legacy
 * release-note fallback for page 1 until the API catches up.
 */
function pilotDecisions(settings: SiteSettings): boolean {
  return settings.pages.versionsSitemapPilot !== undefined;
}

/**
 * Cache identity of the page-decision contract: the settings revision plus whether the API applies the
 * pilot. A snapshot built under one contract is never read under the other, so an API upgrade rebuilds
 * instead of serving the old pilot verdict from a snapshot for up to half an hour.
 */
function policyKey(settings: SiteSettings): string {
  return `${settings.revision}:${pilotDecisions(settings) ? 'pilot' : 'legacy'}`;
}

/**
 * The English versions page 1 the pilot lists for one app. Paginated ?page=2+ URLs are omitted from
 * XML sitemaps so search engines follow pagination links rather than crawling stale query pages.
 */
function pilotPages(record: SitemapRecord, decisions: boolean): (number | undefined)[] {
  const source = record.locales?.find(entry => entry.locale === 'en-US');
  if (!source) return [];
  const firstListed =
    decisions && source.pages ? isListed(source.pages, 'versions') : (record.notesCount ?? 0) >= VERSION_PAGE_MIN_NOTES;
  return firstListed ? [undefined] : [];
}

// Dynamic sitemap groups (WP3) are injected through @nuxtjs/sitemap's sitemap:input hook rather than
// HTTP sources: the module turns a failed source into a shorter 200 response, which crawlers read
// as removed URLs. An API error here fails the request instead, so crawlers retry later.
export default defineNitroPlugin(nitroApp => {
  nitroApp.hooks.hook('sitemap:index-resolved', async ctx => {
    // Non-chunked groups are listed even when empty. Filter the rendered index,
    // without mutating its cached entries, so newly published content can reappear.
    // Let API failures propagate when nothing is cached yet: an outage must not look like removed
    // content. The article check is one small request and follows publishing at once; the
    // populated buckets come from the cached catalog (populatedPackageSitemaps).
    const [{ articles, authors }, populated, open, settings] = await Promise.all([
      articleSitemap(),
      populatedPackageSitemaps(),
      openLocales(),
      getSiteSettings()
    ]);
    // The label list takes hundreds of API pages to load after a restart, so the index reads it without waiting
    // and leaves the group out until it is known.
    const backgroundItems = backgroundItemEntries.peek();
    const pilotBuckets = pilotBucketSet(settings);
    const articleLastmod = articles.reduce<string | undefined>(
      (latest, item) => item.locales.reduce((acc, entry) => latestLastmod(acc, entry.lastmod), latest),
      undefined
    );
    const authorLastmod = authors.reduce<string | undefined>(
      (latest, author) => latestLastmod(latest, author.lastmod),
      undefined
    );
    ctx.sitemaps = ctx.sitemaps
      .filter(({ _sitemapName: sitemapName }) => {
        if (sitemapName && Object.hasOwn(packageSitemaps, sitemapName)) {
          // A cached catalog may still contain a bucket whose source was just switched off.
          if (sitemapName.startsWith('fonts-') && !settings.pages.fontsSitemap) return false;
          if (sitemapName.startsWith('versions-') && !settings.pages.versionsSitemap && !pilotBuckets.has(sitemapName))
            return false;
          return populated.has(sitemapName);
        }
        if (sitemapName === 'articles') return articles.length > 0;
        if (sitemapName === 'authors') return authors.length > 0;
        // An empty urlset in the index reads as a broken sitemap to Search Console.
        if (sitemapName === 'background-items') return Boolean(backgroundItems?.length);
        // A language closed for indexing has no static pages left in its sitemap.
        const locale = staticSitemapLocale(sitemapName);
        if (locale) return open.includes(locale);
        return true;
      })
      .map(entry => {
        const { _sitemapName: name } = entry;
        const lastmod =
          name && Object.hasOwn(packageSitemaps, name)
            ? populated.get(name)
            : name === 'articles'
              ? articleLastmod
              : name === 'authors'
                ? authorLastmod
                : undefined;
        // Replace inherited module dates with content-derived dates from the same snapshot, without
        // mutating the module cache. Undated groups (static, categories, collections, browse, background-items)
        // stay undated.
        const copy = { ...entry };
        if (lastmod) copy.lastmod = lastmod;
        else delete copy.lastmod;
        return copy;
      });
  });
  // L1: the module builds the static group from the app's pages in every site language and splits it into one
  // sitemap per language (en-static, zh-Hans-static, …). Only the languages open for indexing (site settings,
  // pages.openLocales) stay in them, and the background items list only where it is indexable.
  nitroApp.hooks.hook('sitemap:resolved', async ctx => {
    if (ctx.sitemapName !== 'static' && !staticSitemapLocale(ctx.sitemapName)) return;
    const [open, listed] = await Promise.all([openLocales(), backgroundListLocales()]);
    ctx.urls = pageLocaleEntries(openLocaleEntries(ctx.urls, open), '/background-items', listed);
  });
  nitroApp.hooks.hook('sitemap:input', async ctx => {
    if (Object.hasOwn(packageSitemaps, ctx.sitemapName)) {
      const group = ctx.sitemapName.split('-')[0] as PackageSitemapGroup;
      const settings = await getSiteSettings();
      const pilotOnly =
        group === 'versions' && !settings.pages.versionsSitemap && pilotBucketSet(settings).has(ctx.sitemapName);
      if (group === 'fonts' && !settings.pages.fontsSitemap)
        throw createError({ statusCode: 410, statusMessage: 'Sitemap gone' });
      if (group === 'versions' && !settings.pages.versionsSitemap && !pilotOnly)
        throw createError({ statusCode: 410, statusMessage: 'Sitemap gone' });
      const pilot = pilotTokenSet(settings);
      const policy = policyKey(settings);
      const bucketIndex = sitemapBucketIndex(ctx.sitemapName);
      const records = (
        group === 'versions'
          ? (
              await Promise.all([
                cachedPackages('apps', policy, bucketIndex),
                settings.pages.fontsSitemap
                  ? cachedPackages('fonts', policy, bucketIndex)
                  : Promise.resolve([] as SitemapRecord[])
              ])
            ).flat()
          : await cachedPackages(group, policy, bucketIndex)
      ).filter(record => !pilotOnly || pilot.has(record.token));
      const page = group === 'versions' ? 'versions' : 'overview';
      const urls = records
        .filter(record => packageSitemapName(group, record.token) === ctx.sitemapName)
        .flatMap(record =>
          page === 'versions'
            ? pilotOnly
              ? pilotVersionEntries(record, ctx.sitemapName, pilotDecisions(settings))
              : packageEntries(record, `/apps/${record.token}/versions`, ctx.sitemapName, page)
            : [
                ...packageEntries(record, `/apps/${record.token}`, ctx.sitemapName, page),
                // X2 intent pages sit beside their app, only in languages whose decision lists them.
                ...packageEntries(record, `/apps/${record.token}/alternatives`, ctx.sitemapName, 'alternatives'),
                ...packageEntries(record, `/apps/${record.token}/uninstall`, ctx.sitemapName, 'uninstall'),
                ...packageEntries(record, `/apps/${record.token}/troubleshooting`, ctx.sitemapName, 'troubleshooting')
              ]
        );
      // Never silently truncate a bucket if the catalog outgrows this partition.
      assertSitemapUrlLimit(ctx.sitemapName, urls.length);
      ctx.urls.push(...urls);
      return;
    }
    const load = GROUPS[ctx.sitemapName];
    if (load) {
      const urls = await load();
      assertSitemapUrlLimit(ctx.sitemapName, urls.length);
      ctx.urls.push(...urls);
    }
  });
});

function assertSitemapUrlLimit(name: string, count: number): void {
  if (count > SITEMAP_URL_LIMIT) throw new Error(`Sitemap ${name} exceeds the ${SITEMAP_URL_LIMIT}-URL limit`);
}

function apiBase() {
  const config = useRuntimeConfig();
  return (config.apiBaseInternal || config.public.apiBase).replace(/\/$/, '');
}

type PackageGroup = 'apps' | 'fonts';

/** What a sitemap reads of one language: whether each page is listed, and the dates (slimRecord). */
interface ListedLocale {
  locale: Locale;
  lastmod: string | null;
  pageLastmod?: Record<string, string>;
  pages?: Partial<Record<SitemapPage, { inSitemap?: boolean }>>;
  /** Later versions pages whose own notes meet the sitemap threshold; page 1 is pages.versions. */
  versionsPages?: number[];
}
/** A catalog record as snapshots store it: the API's record without decision details sitemaps never read. */
interface SitemapRecord {
  kind: SitemapEntry['kind'];
  token: string;
  notesCount?: number;
  locales?: ListedLocale[];
}
interface PackageSnapshot {
  keys: string[];
  /** Per-bucket chunk indices into `keys` so individual bucket renders read only their slice. */
  buckets?: number[][];
  /** Until then the snapshot is fresh; afterwards it still answers while a rebuild runs. */
  expires: number;
}

function latestLastmod(current: string | undefined, candidate: string | null | undefined): string | undefined {
  const formatted = formatSitemapLastmod(candidate);
  if (!formatted) return current;
  return !current || formatted > current ? formatted : current;
}

/** Populated buckets and their newest listed content date are cached to avoid reading the catalog per index request. */
let populatedPackageSitemapsPolicy: string | undefined;
let populatedPackageSitemapsCache: StaleCache<Map<string, string | undefined>> | undefined;
const populatedPackageSitemapsCaches = new Set<StaleCache<Map<string, string | undefined>>>();

async function populatedPackageSitemaps(): Promise<Map<string, string | undefined>> {
  const settings = await getSiteSettings();
  const policy = policyKey(settings);
  if (!populatedPackageSitemapsCache || populatedPackageSitemapsPolicy !== policy) {
    const previous = populatedPackageSitemapsCache;
    populatedPackageSitemapsPolicy = policy;
    populatedPackageSitemapsCache = createStaleCache(
      async () => {
        const [apps, fonts] = await Promise.all([
          cachedPackages('apps', policy),
          settings.pages.fontsSitemap ? cachedPackages('fonts', policy) : Promise.resolve([] as SitemapRecord[])
        ]);
        const buckets = new Map<string, string | undefined>();
        const add = (group: PackageSitemapGroup, record: SitemapRecord, page: SitemapPage) => {
          const entries = listedLocales(record, page);
          if (entries?.length === 0) return;
          const name = packageSitemapName(group, record.token);
          let maxDate = buckets.get(name);
          for (const entry of entries ?? []) {
            const value = entry.pageLastmod?.[page] ?? (page === 'versions' ? undefined : entry.lastmod);
            maxDate = latestLastmod(maxDate, value);
          }
          buckets.set(name, maxDate);
        };
        for (const record of apps) {
          add('apps', record, 'overview');
          add('apps', record, 'alternatives');
          add('apps', record, 'uninstall');
          add('apps', record, 'troubleshooting');
        }
        for (const record of fonts) add('fonts', record, 'overview');
        if (settings.pages.versionsSitemap)
          for (const record of [...apps, ...fonts]) add('versions', record, 'versions');
        // The approved pilot pages are listed even while the global versions sitemap is off. Decisions
        // name the pages; the shared token list and release-note floor cover an older API.
        else {
          const pilot = pilotTokenSet(settings);
          const decisions = pilotDecisions(settings);
          for (const record of apps) {
            if (!pilot.has(record.token) || !pilotPages(record, decisions).length) continue;
            const name = packageSitemapName('versions', record.token);
            const source = record.locales?.find(entry => entry.locale === 'en-US');
            buckets.set(name, latestLastmod(buckets.get(name), source?.pageLastmod?.versions));
          }
        }
        return buckets;
      },
      {
        freshMs: SNAPSHOT_FRESH_MS,
        retryMs: SNAPSHOT_RETRY_MS,
        onError: error => console.error('[opennavo] sitemap index refresh failed', error)
      }
    );
    populatedPackageSitemapsCaches.add(populatedPackageSitemapsCache);
    if (previous) {
      void previous.idle().then(() => populatedPackageSitemapsCaches.delete(previous));
    }
  }
  return populatedPackageSitemapsCache();
}

// Coalesce reads and rebuilds, including callers that observed missing chunks. Each server has
// its own in-flight maps; shared Redis snapshots remain immutable.
type PackageCacheKey = `${PackageGroup}:${string}`;
type PackageReadKey = `${PackageCacheKey}:${number | 'all'}`;
const packageReads = new Map<PackageReadKey, Promise<SitemapRecord[]>>();
const packageRebuilds = new Map<PackageCacheKey, Promise<SitemapRecord[]>>();
const rebuildFailedAt = new Map<PackageCacheKey, number>();
const inFlightManifests = new Map<string, Promise<PackageSnapshot | null>>();
const inFlightChunks = new Map<string, Promise<SitemapRecord[] | null>>();
// Full records belong only to active requests/rebuilds. Storage owns the snapshots, so an idle
// process retains no assembled catalog and a refresh cannot pin the previous catalog in a local cache.

/** Settles once no snapshot or index refresh is running (tests). */
export async function sitemapSourcesIdle(): Promise<void> {
  await Promise.all([
    ...[...populatedPackageSitemapsCaches].map(cache => cache.idle()),
    backgroundItemEntries.idle(),
    backgroundListLocales.idle()
  ]);
  while (packageRebuilds.size) await Promise.allSettled(packageRebuilds.values());
}

function manifestKey(group: PackageGroup, policy: string) {
  // The key names the page-decision contract: a settings revision forces a fresh catalog read, and the
  // pilot flag separates snapshots an old API filled with its own pilot verdict from the ones the new
  // API decides. v5 retires snapshots built before paginated versions?page=N URLs were removed.
  return `sitemap-package-manifest-v5-${PAGE_SIZE}:${policy}:${group}`;
}

function cachedPackages(group: PackageGroup, policy: string, bucketIndex?: number): Promise<SitemapRecord[]> {
  const cacheKey: PackageCacheKey = `${group}:${policy}`;
  const fullInFlight = packageRebuilds.get(cacheKey) ?? packageReads.get(`${cacheKey}:all`);
  if (fullInFlight) return fullInFlight;
  const readKey: PackageReadKey = `${cacheKey}:${bucketIndex ?? 'all'}`;
  const pending = packageReads.get(readKey);
  if (pending) return pending;
  const read = readPackages(group, policy, bucketIndex).finally(() => packageReads.delete(readKey));
  packageReads.set(readKey, read);
  return read;
}

async function readPackages(group: PackageGroup, policy: string, bucketIndex?: number): Promise<SitemapRecord[]> {
  // A live rebuild reads every catalog page. Do not amplify a Redis outage with that work.
  // Missing/evicted snapshots still use the existing live rebuild below.
  const snapshot = await retrySnapshotRead(() => readSnapshot(group, policy, bucketIndex), group);
  // Without a complete snapshot the request waits for the catalog and fails if the API does.
  if (!snapshot) return rebuildPackages(group, policy);
  if (snapshot.expires <= Date.now()) refreshPackages(group, policy);
  return snapshot.records;
}

async function retrySnapshotRead<T>(read: () => Promise<T>, group: PackageGroup): Promise<T> {
  try {
    return await read();
  } catch {
    try {
      const value = await read();
      console.warn(`[opennavo] sitemap ${group} snapshot read recovered after retry`);
      return value;
    } catch {
      // Do not log storage errors verbatim: driver errors can contain connection details.
      console.warn(`[opennavo] sitemap ${group} snapshot read failed after retry; returning 503`);
      throw createError({ statusCode: 503, statusMessage: 'Sitemap temporarily unavailable' });
    }
  }
}

function readManifestOnce(storage: ReturnType<typeof useStorage>, key: string): Promise<PackageSnapshot | null> {
  const pending = inFlightManifests.get(key);
  if (pending) return pending;
  const work = storage.getItem<PackageSnapshot>(key).finally(() => inFlightManifests.delete(key));
  inFlightManifests.set(key, work);
  return work;
}

function readChunkOnce(storage: ReturnType<typeof useStorage>, key: string): Promise<SitemapRecord[] | null> {
  const pending = inFlightChunks.get(key);
  if (pending) return pending;
  const work = storage.getItem<SitemapRecord[]>(key).finally(() => inFlightChunks.delete(key));
  inFlightChunks.set(key, work);
  return work;
}

async function readSnapshot(group: PackageGroup, policy: string, bucketIndex?: number) {
  const storage = useStorage('cache');
  // A rebuild that publishes between reading the manifest and its chunks reclaims those chunks:
  // read the manifest once more before treating the snapshot as lost (evicted).
  let seen: string | undefined;
  for (let attempt = 0; attempt < 2; attempt += 1) {
    const manifest = await readManifestOnce(storage, manifestKey(group, policy));
    if (!manifest || manifest.keys.join() === seen) return undefined;
    const hasBucketMap =
      bucketIndex !== undefined && Array.isArray(manifest.buckets) && manifest.buckets.length === SITEMAP_BUCKET_COUNT;
    const mappedIndices = hasBucketMap
      ? manifest.buckets![bucketIndex]!.filter(
          index => Number.isInteger(index) && index >= 0 && index < manifest.keys.length
        )
      : undefined;
    const readIndices =
      mappedIndices === undefined
        ? manifest.keys.map((_, index) => index)
        : mappedIndices.length > 0
          ? mappedIndices
          : manifest.keys.length > 0
            ? [0]
            : [];
    const readSet = new Set(readIndices);
    // Read sequentially so only one chunk is live beside the assembled snapshot.
    const records: SitemapRecord[] = [];
    let complete = true;
    for (const index of readIndices) {
      const chunk = await readChunkOnce(storage, manifest.keys[index]!);
      if (!chunk) {
        complete = false;
        break;
      }
      if (records.length + chunk.length > MAX_SNAPSHOT_RECORDS)
        throw new Error(`Sitemap ${group} snapshot exceeds the ${MAX_SNAPSHOT_RECORDS}-record limit`);
      records.push(...chunk);
    }
    if (complete && readSet.size < manifest.keys.length) {
      for (let index = 0; index < manifest.keys.length; index += 1) {
        if (readSet.has(index)) continue;
        if (!(await storage.hasItem(manifest.keys[index]!))) {
          complete = false;
          break;
        }
      }
    }
    if (complete) return { records, expires: manifest.expires };
    seen = manifest.keys.join();
  }
  return undefined;
}

function rebuildPackages(group: PackageGroup, policy: string): Promise<SitemapRecord[]> {
  const cacheKey: PackageCacheKey = `${group}:${policy}`;
  const pending = packageRebuilds.get(cacheKey);
  if (pending) return pending;
  const rebuild = writeSnapshot(group, policy).finally(() => packageRebuilds.delete(cacheKey));
  packageRebuilds.set(cacheKey, rebuild);
  return rebuild;
}

/** Rebuilds a stale snapshot behind the response; a failure keeps the stale one for a while. */
function refreshPackages(group: PackageGroup, policy: string) {
  const cacheKey: PackageCacheKey = `${group}:${policy}`;
  const failedAt = rebuildFailedAt.get(cacheKey);
  if (packageRebuilds.has(cacheKey) || (failedAt !== undefined && Date.now() - failedAt < SNAPSHOT_RETRY_MS)) return;
  rebuildPackages(group, policy).then(
    () => rebuildFailedAt.delete(cacheKey),
    error => {
      rebuildFailedAt.set(cacheKey, Date.now());
      console.error(`[opennavo] sitemap ${group} snapshot refresh failed`, error);
    }
  );
}

async function writeSnapshot(group: PackageGroup, policy: string): Promise<SitemapRecord[]> {
  const storage = useStorage('cache');
  const version = randomUUID();
  const keys: string[] = [];
  const byBucket: SitemapRecord[][] = Array.from({ length: SITEMAP_BUCKET_COUNT }, () => []);
  let totalRecords = 0;
  let records: SitemapRecord[] = [];
  let previous: PackageSnapshot | null;
  try {
    // Slim one API page at a time, then order records by deterministic bucket hash so each
    // sub-sitemap bucket reads only its own chunk slice instead of deserializing the full catalog.
    await loadPackagePages(group, async page => {
      if (totalRecords + page.length > MAX_SNAPSHOT_RECORDS)
        throw new Error(`Sitemap ${group} snapshot exceeds the ${MAX_SNAPSHOT_RECORDS}-record limit`);
      for (const record of page) {
        byBucket[packageSitemapBucket(record.token)]!.push(record);
      }
      totalRecords += page.length;
    });
    records = byBucket.flat();
    const buckets: number[][] = Array.from({ length: SITEMAP_BUCKET_COUNT }, () => []);
    const slices: SitemapRecord[][] = [];
    if (records.length === 0) {
      slices.push([]);
    } else {
      for (let offset = 0; offset < records.length; offset += PAGE_SIZE) {
        slices.push(records.slice(offset, offset + PAGE_SIZE));
      }
    }
    for (const slice of slices) {
      for (const page of chunkRecords(slice)) {
        const chunkIndex = keys.length;
        const key = `sitemap-package-snapshots-v2:${group}:${version}:${chunkIndex}`;
        await storage.setItem(key, page, { ttl: SNAPSHOT_TTL_SECONDS });
        if (!(await storage.hasItem(key))) {
          throw new Error('Sitemap snapshot chunk was not stored');
        }
        keys.push(key);
        const present = new Set<number>();
        for (const record of page) {
          present.add(packageSitemapBucket(record.token));
        }
        for (const bucketIndex of present) {
          buckets[bucketIndex]!.push(chunkIndex);
        }
      }
    }
    // Read the manifest being replaced right before replacing it, so a snapshot another server
    // published in the meantime is reclaimed as well.
    previous = await storage.getItem<PackageSnapshot>(manifestKey(group, policy));
    await storage.setItem(
      manifestKey(group, policy),
      { keys, buckets, expires: Date.now() + SNAPSHOT_FRESH_MS },
      { ttl: SNAPSHOT_TTL_SECONDS }
    );
  } catch (error) {
    await Promise.all(keys.map(key => storage.removeItem(key)));
    throw error;
  }
  // Explicit reclamation is required: the default memory driver ignores TTL.
  // Readers racing this cleanup move on to the new manifest (readSnapshot).
  if (previous) await Promise.all(previous.keys.map(key => storage.removeItem(key)));
  return records;
}

/** Streams API pages as slimmed records; callers decide how to partition and persist them. */
async function loadPackagePages(
  group: 'apps' | 'fonts',
  onPage: (page: SitemapRecord[]) => Promise<void>
): Promise<void> {
  // Rows can be fewer than the page size (the API filters by index policy); total counts candidates.
  for (let current = 1; ; current += 1) {
    const page = await $fetch<{ data: { total: number; records: SitemapEntry[] } }>(`${apiBase()}/sitemap/packages`, {
      query: { current, size: PAGE_SIZE, group }
    });
    // Link apps share /apps with casks (store/security plan §4); command-line tools have no web page, and
    // OpenNavo's own entry answers a 301 to /download (middleware/package-canonical.ts).
    const records = page.data.records.filter(
      record => (record.kind === 'cask' || record.kind === 'link') && record.token !== BRAND.caskToken
    );
    await onPage(records.map(slimRecord));
    if (current * PAGE_SIZE >= page.data.total) return;
  }
}

/**
 * The record without what sitemaps never read. Each language keeps its dates and, per page, only
 * whether it is listed: overview and versions keep an explicit verdict (a missing one means listed),
 * intent pages only a positive one (a missing one means not listed). Language entries and their
 * order are kept, so listedLocales answers exactly as it would for the full record.
 */
export function slimRecord(record: SitemapEntry): SitemapRecord {
  return {
    kind: record.kind,
    token: record.token,
    ...(record.notesCount === undefined ? {} : { notesCount: record.notesCount }),
    ...(record.locales ? { locales: record.locales.map(slimLocale) } : {})
  };
}

function slimLocale(entry: SitemapLocale): ListedLocale {
  const decided = entry.pages;
  // A language without decisions (an older record) keeps every page date, as listedLocales may still list them.
  const listed = decided ? SITEMAP_PAGES.filter(page => isListed(decided, page)) : SITEMAP_PAGES;
  const pageLastmod = Object.entries(entry.pageLastmod ?? {}).filter(([key]) => listed.includes(key as SitemapPage));
  return {
    locale: entry.locale,
    lastmod: entry.lastmod,
    ...(pageLastmod.length ? { pageLastmod: Object.fromEntries(pageLastmod) } : {}),
    ...(decided
      ? {
          pages: Object.fromEntries(
            SITEMAP_PAGES.flatMap(page =>
              INTENT_PAGES.has(page)
                ? listed.includes(page)
                  ? [[page, { inSitemap: true }]]
                  : []
                : [[page, { inSitemap: listed.includes(page) }]]
            )
          )
        }
      : {})
  };
}

/** Splits records into consecutive chunks that each serialize to at most `limit` bytes. */
export function chunkRecords(records: SitemapRecord[], limit = CHUNK_BYTES): SitemapRecord[][] {
  const chunks: SitemapRecord[][] = [];
  let chunk: SitemapRecord[] = [];
  let bytes = 2;
  for (const record of records) {
    const size = Buffer.byteLength(JSON.stringify(record), 'utf8') + 1;
    if (size + 2 > limit) throw new Error(`Sitemap record ${record.token} alone exceeds the snapshot chunk limit`);
    if (chunk.length && bytes + size > limit) {
      chunks.push(chunk);
      chunk = [];
      bytes = 2;
    }
    chunk.push(record);
    bytes += size;
  }
  // An empty page still takes one chunk, as it did before chunks were split by size.
  chunks.push(chunk);
  return chunks;
}

type SitemapPage = 'overview' | 'versions' | 'alternatives' | 'uninstall' | 'troubleshooting';
const SITEMAP_PAGES: readonly SitemapPage[] = ['overview', 'versions', 'alternatives', 'uninstall', 'troubleshooting'];
/**
 * Intent pages (X2) and the troubleshooting page (F7) exist only where a decision opens them; without one
 * there is no page to list.
 */
const INTENT_PAGES: ReadonlySet<SitemapPage> = new Set(['alternatives', 'uninstall', 'troubleshooting']);

/**
 * The languages a sitemap lists one page in: those whose decision says so (S5: `pages.<page>.inSitemap`).
 * Records without decisions keep their published languages, and versions pages then need enough release
 * notes. Undefined means an older record without languages: every language.
 */
function listedLocales<T extends ListedLocale>(record: { locales?: T[]; notesCount?: number }, page: SitemapPage) {
  if (INTENT_PAGES.has(page)) return record.locales?.filter(entry => entry.pages && isListed(entry.pages, page)) ?? [];
  const decided = record.locales?.some(entry => entry.pages);
  if (page === 'versions' && !decided && (record.notesCount ?? 0) < VERSION_PAGE_MIN_NOTES) return [];
  return record.locales?.filter(entry => !entry.pages || isListed(entry.pages, page));
}

/** One language's verdict for a page: intent pages need a positive one, other pages are listed unless told not. */
function isListed(pages: NonNullable<ListedLocale['pages']>, page: SitemapPage) {
  return INTENT_PAGES.has(page) ? pages[page]?.inSitemap === true : (pages[page]?.inSitemap ?? true);
}

/** One page in every language listedLocales gives, with the page's own content date (T5: `pageLastmod`). */
function packageEntries(
  record: { locales?: ListedLocale[]; notesCount?: number },
  path: string,
  sitemap: string,
  page: SitemapPage = 'overview'
) {
  const entries = listedLocales(record, page);
  const locales = entries?.map(entry => entry.locale) ?? LOCALES;
  const lastmods = new Map(
    entries?.map(entry => [
      entry.locale,
      entry.pageLastmod?.[page] ?? (page === 'versions' ? undefined : entry.lastmod)
    ])
  );
  return localizedEntries(path, sitemap, locales, locale => lastmods.get(locale));
}

/**
 * The versions pilot stays source-language only with no sitemap alternates: only the approved
 * source-language URLs are listed. Pages come from pilotPages, the same list the index reads: the
 * server's decision while the API applies the pilot, and the legacy release-note floor before it does.
 * Localized versions pages are indexed when their own notes qualify and advertise themselves through
 * the page's hreflang, not through these entries.
 */
function pilotVersionEntries(record: SitemapRecord, sitemap: string, decisions: boolean) {
  const source = record.locales?.find(entry => entry.locale === 'en-US');
  if (!source) return [];
  const pageNumbers = pilotPages(record, decisions);
  return pageNumbers.flatMap(pageNumber => {
    const path = `/apps/${record.token}/versions${pageNumber ? `?page=${pageNumber}` : ''}`;
    const lastmod = pageNumber ? source.pageLastmod?.[`versions:${pageNumber}`] : source.pageLastmod?.versions;
    const [entry] = localizedEntries(path, sitemap, ['en-US'], () => lastmod);
    if (!entry) return [];
    // No alternates: the pilot lists one URL per app, not the localized pages.
    const { alternatives: _alternatives, ...plain } = entry;
    return [plain];
  });
}

type ArticleSitemap = PublicComponents['schemas']['ArticleSitemap'];

async function articleSitemap(): Promise<ArticleSitemap> {
  return (await $fetch<{ data: ArticleSitemap }>(`${apiBase()}/sitemap/articles`)).data;
}

/** Settings without the list (an older API) leave the app languages open, as localizedEntries does. */
async function openLocales(): Promise<readonly Locale[]> {
  return (await getSiteSettings()).pages.openLocales ?? LOCALES;
}

function flatten(nodes: CategoryNode[]): CategoryNode[] {
  const result: CategoryNode[] = [];
  const pending = [...nodes].reverse();
  while (pending.length) {
    const node = pending.pop()!;
    if (result.length >= SITEMAP_URL_LIMIT) throw new Error(`Categories exceed the ${SITEMAP_URL_LIMIT}-node limit`);
    result.push(node);
    for (const child of [...node.children].reverse()) pending.push(child);
  }
  return result;
}

function appendSitemapUrls(target: LocalizedEntry[], entries: readonly LocalizedEntry[], name: string): void {
  assertSitemapUrlLimit(name, target.length + entries.length);
  target.push(...entries);
}

/**
 * F1: the label pages the API marks indexable in each open language. The index also reads this list to leave the
 * group out while it is empty, so it is kept like the package snapshot: fresh for SNAPSHOT_FRESH_MS, then served
 * stale while one refresh runs.
 */
const backgroundItemEntries = createStaleCache(
  async (): Promise<ReturnType<typeof localizedEntries>> => {
    const labels = new Map<string, Locale[]>();
    let localizedCount = 0;
    for (const locale of await openLocales())
      for (let current = 1; ; current += 1) {
        const page = await $fetch<{ data: { total: number; records: BackgroundItem[] } }>(
          `${apiBase()}/background-items`,
          { query: { locale, current, size: 100 } }
        );
        for (const item of page.data.records.filter(record => record.indexable)) {
          let locales = labels.get(item.label);
          if (!locales) {
            if (labels.size >= MAX_BACKGROUND_LABELS)
              throw new Error(`Background sitemap exceeds the ${MAX_BACKGROUND_LABELS}-label limit`);
            locales = [];
            labels.set(item.label, locales);
          }
          if (!locales.includes(locale)) {
            locales.push(locale);
            localizedCount += 1;
            if (localizedCount > SITEMAP_URL_LIMIT)
              throw new Error(`Background sitemap exceeds the ${SITEMAP_URL_LIMIT}-URL limit`);
          }
        }
        if (page.data.records.length < 100 || current * 100 >= page.data.total) break;
      }
    // No lastmod, like categories and browse: the content's checkedAt dates a verification, not a change,
    // so every re-check would move it.
    return [...labels].flatMap(([label, locales]) => localizedEntries(labelPath(label), 'background-items', locales));
  },
  {
    freshMs: SNAPSHOT_FRESH_MS,
    retryMs: SNAPSHOT_RETRY_MS,
    onError: error => console.error('[opennavo] background-items sitemap refresh failed', error)
  }
);

/**
 * Languages whose background items list is indexable: a label on its first page has a verified description (the
 * page's own rule, indexPageNoindex), so the static sitemaps list the page only there. One API page per language.
 */
const backgroundListLocales = createStaleCache(
  async (): Promise<Locale[]> => {
    const open = await openLocales();
    const pages = await Promise.all(
      open.map(locale =>
        $fetch<{ data: { records: BackgroundItem[] } }>(`${apiBase()}/background-items`, {
          query: { locale, current: 1, size: BACKGROUND_PAGE_SIZE }
        })
      )
    );
    return open.filter((_, index) => !indexPageNoindex(pages[index]!.data.records, ''));
  },
  {
    freshMs: SNAPSHOT_FRESH_MS,
    retryMs: SNAPSHOT_RETRY_MS,
    onError: error => console.error('[opennavo] background items list check failed', error)
  }
);

const GROUPS: Record<string, () => Promise<ReturnType<typeof localizedEntries>>> = {
  // Lists and other pages that are not about one app or article use the languages open for indexing (L1).
  categories: async () => {
    const [tree, open] = await Promise.all([
      $fetch<{ data: CategoryNode[] }>(`${apiBase()}/categories`),
      openLocales()
    ]);
    const urls: LocalizedEntry[] = [];
    for (const node of flatten(tree.data)) {
      if (node.hiddenByDefault || (node.packageCount ?? 1) <= 0) continue;
      // An empty category is a noindex list (S4), so it stays out of the sitemap too.
      appendSitemapUrls(urls, localizedEntries(`/categories/${node.slug}`, 'categories', open), 'categories');
    }
    return urls;
  },
  // Articles in the languages whose text is ready, and the list once there is something to list.
  articles: async () => {
    const { articles } = await articleSitemap();
    if (!articles.length) return [];
    const newest = articles
      .flatMap(item => item.locales.map(entry => entry.lastmod ?? ''))
      .sort()
      .at(-1);
    const urls: LocalizedEntry[] = [];
    appendSitemapUrls(
      urls,
      localizedEntries('/articles', 'articles', await openLocales(), () => newest),
      'articles'
    );
    for (const item of articles)
      appendSitemapUrls(urls, packageEntries(item, `/articles/${item.slug}`, 'articles'), 'articles');
    return urls;
  },
  // T1: canonical page 1 of every indexable A–Z leaf in each language open for indexing. Paginated
  // ?page=2+ pages stay crawlable via pagination links with noindex, follow and stay out of browse.xml.
  // A leaf with fewer than MIN_INDEXABLE_BROWSE_ITEMS names is noindex in BrowseLeaf, so it stays out here too.
  browse: async () => {
    const languages = new Map<string, Locale[]>();
    const includeFonts = (await getSiteSettings()).pages.fontsSitemap;
    const kinds: ('apps' | 'fonts')[] = includeFonts ? ['apps', 'fonts'] : ['apps'];
    let localizedCount = 0;
    for (const locale of await openLocales())
      for (const kind of kinds) {
        const root = await $fetch<{ data: { buckets: { key: string; count: number; pages: number }[] } }>(
          `${apiBase()}/browse`,
          { query: { kind, locale } }
        );
        for (const bucket of root.data.buckets) {
          const itemsOnPage = Math.min(BROWSE_PAGE_SIZE, bucket.count);
          if (itemsOnPage < MIN_INDEXABLE_BROWSE_ITEMS) continue;
          const path = kind === 'fonts' ? `/browse/fonts/${bucket.key}` : `/browse/${bucket.key}`;
          let locales = languages.get(path);
          if (!locales) {
            locales = [];
            languages.set(path, locales);
          }
          if (!locales.includes(locale)) {
            locales.push(locale);
            localizedCount += 1;
            if (localizedCount > SITEMAP_URL_LIMIT)
              throw new Error(`Browse sitemap exceeds the ${SITEMAP_URL_LIMIT}-URL limit`);
          }
        }
      }
    const urls: LocalizedEntry[] = [];
    for (const [path, locales] of languages)
      appendSitemapUrls(urls, localizedEntries(path, 'browse', locales), 'browse');
    return urls;
  },
  // F1: the label pages the API marks indexable in each open language (backgroundItemEntries).
  'background-items': () => backgroundItemEntries(),
  authors: async () => {
    const [{ authors }, open] = await Promise.all([articleSitemap(), openLocales()]);
    const urls: LocalizedEntry[] = [];
    for (const author of authors)
      appendSitemapUrls(
        urls,
        localizedEntries(`/authors/${author.slug}`, 'authors', open, () => author.lastmod),
        'authors'
      );
    return urls;
  },
  collections: async () => {
    const open = await openLocales();
    const urls: LocalizedEntry[] = [];
    for (let current = 1; ; current += 1) {
      const page = await $fetch<{
        data: { total: number; records: { slug: string; updatedAt: string; itemCount: number }[] };
      }>(`${apiBase()}/collections`, { query: { current, size: 100 } });
      // An empty collection is a noindex page (S4), so it stays out of the sitemap too.
      for (const item of page.data.records) {
        if (item.itemCount <= 0) continue;
        appendSitemapUrls(
          urls,
          localizedEntries(`/collections/${item.slug}`, 'collections', open, () => item.updatedAt),
          'collections'
        );
      }
      if (page.data.records.length < 100 || current * 100 >= page.data.total) return urls;
    }
  }
};
