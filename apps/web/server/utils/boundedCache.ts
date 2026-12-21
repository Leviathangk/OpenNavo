import { promisify } from 'node:util';
import { gzip, gunzip } from 'node:zlib';
import type { Driver } from 'unstorage';
import { restoreSiteStylesInCacheValue, stripSiteStylesFromCacheValue } from './siteStyles';

// Storage ceiling for cached pages. Version history stays fresh for six hours and stale for eighteen
// (21600 + 64800). App overview pages advertise only five minutes of stale (#237); this retention is
// not that shared-cache window. Releases need no flush: each build caches under its own namespace
// (cache-storage.ts), and allkeys-lru evicts the old one.
export const PAGE_CACHE_TTL_SECONDS = 86400;
/** Short ceiling for noindex SSR pages (closed locales, unindexed fonts, supporting tabs) so they do not evict indexable pages or API keys. */
export const NOINDEX_PAGE_CACHE_TTL_SECONDS = 300;
export const IMAGE_CACHE_TTL_SECONDS = 6 * 3600;
export const MAX_CACHE_ENTRY_BYTES = 512 * 1024;

const compress = promisify(gzip);
const decompress = promisify(gunzip);
const GZIP_PREFIX = 'gz1:';
const compressible = (key: string) => key.startsWith('nitro:routes:') || key.startsWith('nitro:handlers:');
const REDIS_SCAN_COUNT = 512;
const REDIS_UNLINK_BATCH = 256;

interface RedisScanClient {
  scan: (
    cursor: string | number,
    matchToken: 'MATCH',
    pattern: string,
    countToken: 'COUNT',
    count: number
  ) => Promise<[string | number, string[]]>;
  unlink: (...keys: string[]) => Promise<number>;
}

export interface PurgableDriver extends Driver {
  purgeMatching?: (
    base: string,
    matches: (key: string) => boolean,
    hintPrefixes?: ReadonlySet<string>
  ) => Promise<number>;
}

function isRedisScanClient(value: unknown): value is RedisScanClient {
  if (!value || typeof value !== 'object') return false;
  const candidate = value as Partial<RedisScanClient>;
  return typeof candidate.scan === 'function' && typeof candidate.unlink === 'function';
}

// Nitro 2.x uses staleMaxAge for headers, but does not stop SWR reads at that age.
// Enforce explicit response lifetimes here for both Redis and the memory fallback.
function parseRouteCacheHeaders(
  key: string,
  value: unknown
): { mtime?: number; headers?: Record<string, unknown> } | undefined {
  if (!compressible(key) || typeof value !== 'string') return;
  if (!value.includes('"headers"')) return;
  try {
    const entry = JSON.parse(value) as {
      mtime?: number;
      value?: { headers?: Record<string, unknown> };
    } | null;
    if (!entry?.value?.headers || typeof entry.value.headers !== 'object') return;
    return { mtime: entry.mtime, headers: entry.value.headers };
  } catch {
    return;
  }
}

function responseDeadline(key: string, value: unknown): number | undefined {
  if (!compressible(key) || typeof value !== 'string') return;
  if (!value.includes('s-maxage=') || !value.includes('stale-while-revalidate=') || !value.includes('"mtime"')) {
    return;
  }
  const parsed = parseRouteCacheHeaders(key, value);
  const control = parsed?.headers?.['cache-control'];
  if (typeof control !== 'string' || typeof parsed?.mtime !== 'number' || !Number.isFinite(parsed.mtime)) return;
  const fresh = /(?:^|,)\s*s-maxage=(\d+)\s*(?=,|$)/i.exec(control);
  const stale = /(?:^|,)\s*stale-while-revalidate=(\d+)\s*(?=,|$)/i.exec(control);
  if (!fresh || !stale) return;
  const deadline = parsed.mtime + (Number(fresh[1]) + Number(stale[1])) * 1000;
  return Number.isFinite(deadline) ? deadline : undefined;
}

function isNoindexCachedRoute(key: string, value: unknown): boolean {
  if (!compressible(key) || typeof value !== 'string' || !/noindex/i.test(value)) return false;
  const headers = parseRouteCacheHeaders(key, value)?.headers;
  if (!headers) return false;
  for (const [name, headerValue] of Object.entries(headers)) {
    if (name.toLowerCase() !== 'x-robots-tag') continue;
    const text = Array.isArray(headerValue) ? headerValue.join(',') : String(headerValue ?? '');
    if (/(?:^|[,\s])noindex(?:[,\s]|$)/i.test(text)) return true;
  }
  return false;
}

async function decode(key: string, value: Awaited<ReturnType<Driver['getItem']>>) {
  if (!compressible(key)) return value;
  let embeddedDeadline: number | undefined;
  let rawBytesChecked = false;
  if (typeof value === 'string' && value.startsWith(GZIP_PREFIX)) {
    let encodedOffset = GZIP_PREFIX.length;
    if (value.charCodeAt(encodedOffset) === 64 /* '@' */) {
      const colon = value.indexOf(':', encodedOffset + 1);
      if (colon > encodedOffset + 1) {
        const parsed = Number(value.slice(encodedOffset + 1, colon));
        if (Number.isInteger(parsed) && parsed >= 0) {
          if (parsed > 0 && Date.now() >= parsed) return null;
          embeddedDeadline = parsed;
          encodedOffset = colon + 1;
        }
      }
    }
    try {
      const buffer = await decompress(Buffer.from(value.slice(encodedOffset), 'base64'), {
        maxOutputLength: MAX_CACHE_ENTRY_BYTES
      });
      value = buffer.toString('utf8');
      rawBytesChecked = true;
    } catch {
      // A damaged/oversized compressed value is a miss; Nitro can repopulate the same key.
      return null;
    }
  }
  if (typeof value === 'string') {
    const restored = restoreSiteStylesInCacheValue(value);
    if (restored === null) return null;
    if ((!rawBytesChecked || restored !== value) && Buffer.byteLength(restored, 'utf8') > MAX_CACHE_ENTRY_BYTES) {
      return null;
    }
    value = restored;
  }
  if (embeddedDeadline !== undefined) {
    return embeddedDeadline > 0 && Date.now() >= embeddedDeadline ? null : value;
  }
  const deadline = responseDeadline(key, value);
  return deadline !== undefined && Date.now() >= deadline ? null : value;
}

// Bound actual Redis retention, including callers that supply their own TTL.
export function boundedCache(driver: Driver, namespace = ''): PurgableDriver {
  // Nitro releases render deduplication before its background storage write finishes. Register each
  // mutation before gzip can yield, so reads and purges also account for writes still being compressed.
  const pending = new Map<string, Promise<void>>();
  const mutate = (key: string, operation: () => void | Promise<void>) => {
    const result = (pending.get(key) ?? Promise.resolve()).then(operation);
    // Return write errors to the caller without poisoning later reads, purges or queued mutations.
    const settled = result.then(
      () => undefined,
      () => undefined
    );
    pending.set(key, settled);
    void settled.then(() => {
      if (pending.get(key) === settled) pending.delete(key);
    });
    return result;
  };
  return {
    ...driver,
    async hasItem(key, options) {
      await pending.get(key);
      return driver.hasItem(key, options);
    },
    async getItem(key, options) {
      await pending.get(key);
      return decode(namespace + key, await driver.getItem(key, options));
    },
    // Redis exposes MGET; it must decode the same way as individual reads.
    getItems: driver.getItems
      ? async (items, options) => {
          await Promise.all(items.map(({ key }) => pending.get(key)));
          return Promise.all(
            (await driver.getItems!(items, options)).map(async ({ key, value }) => ({
              key,
              value: await decode(namespace + key, value)
            }))
          );
        }
      : undefined,
    async getKeys(base = '', options) {
      await Promise.all([...pending].filter(([key]) => key.startsWith(base)).map(([, settled]) => settled));
      return driver.getKeys(base, options);
    },
    // Let unstorage dispatch batch writes through the bounded/compressed setItem below.
    setItems: undefined,
    setItem(key, value, options) {
      return mutate(key, async () => {
        if (Buffer.byteLength(value, 'utf8') > MAX_CACHE_ENTRY_BYTES) {
          await driver.removeItem?.(key, options);
          return;
        }
        const deadline = responseDeadline(namespace + key, value);
        if (deadline !== undefined && Date.now() >= deadline) {
          await driver.removeItem?.(key, options);
          return;
        }
        const ceiling = (namespace + key).startsWith('nuxt-og-image:')
          ? IMAGE_CACHE_TTL_SECONDS
          : isNoindexCachedRoute(namespace + key, value)
            ? NOINDEX_PAGE_CACHE_TTL_SECONDS
            : PAGE_CACHE_TTL_SECONDS;
        const requested = options?.ttl;
        const requestedTtl =
          typeof requested === 'number' && Number.isFinite(requested) && requested > 0
            ? Math.max(1, Math.min(Math.floor(requested), ceiling))
            : ceiling;
        const ttl =
          deadline === undefined ? requestedTtl : Math.min(requestedTtl, Math.ceil((deadline - Date.now()) / 1000));
        // Async zlib runs in the worker pool, not on the SSR thread. Deduplicate the shared
        // inlined site stylesheet before gzipping so every page does not store its own 100 KiB copy.
        let stored = value;
        if (compressible(key)) {
          const compact = stripSiteStylesFromCacheValue(value);
          const encoded = `${GZIP_PREFIX}@${deadline ?? 0}:${(await compress(compact, { level: 6 })).toString('base64')}`;
          if (Buffer.byteLength(encoded) < Buffer.byteLength(value)) stored = encoded;
        }
        await driver.setItem?.(key, stored, { ...options, ttl });
      });
    },
    removeItem(key, options) {
      // A purge (or oversized replacement above) must finish after older writes, never before them.
      return mutate(key, () => driver.removeItem?.(key, options));
    },
    async purgeMatching(base = '', matches, hintPrefixes) {
      const prefix = base ? `${base}:` : '';
      await Promise.all(
        [...pending]
          .filter(([key]) => (!prefix || key === base || key.startsWith(prefix)) && matches(key))
          .map(([, settled]) => settled)
      );
      const client = driver.getInstance?.();
      if (isRedisScanClient(client)) {
        const rawBase = ((driver.options as { base?: string } | undefined)?.base ?? '').replace(/:+$/, '');
        const redisPrefix = rawBase ? `${rawBase}:` : '';
        const singleHint = hintPrefixes?.size === 1 ? [...hintPrefixes][0]?.replace(/[*?[\]\\]/g, '') : undefined;
        const pattern = `${redisPrefix}${prefix}${singleHint ?? ''}*`;
        let cursor = '0';
        let removed = 0;
        do {
          const [nextCursor, rawKeys] = await client.scan(cursor, 'MATCH', pattern, 'COUNT', REDIS_SCAN_COUNT);
          cursor = String(nextCursor);
          const matchingRawKeys: string[] = [];
          for (const rawKey of rawKeys) {
            const relKey = redisPrefix && rawKey.startsWith(redisPrefix) ? rawKey.slice(redisPrefix.length) : rawKey;
            if ((prefix && relKey !== base && !relKey.startsWith(prefix)) || !matches(relKey)) continue;
            const inflight = pending.get(relKey);
            if (inflight) await inflight;
            matchingRawKeys.push(rawKey);
          }
          for (let offset = 0; offset < matchingRawKeys.length; offset += REDIS_UNLINK_BATCH) {
            const chunk = matchingRawKeys.slice(offset, offset + REDIS_UNLINK_BATCH);
            removed += await client.unlink(...chunk);
          }
        } while (cursor !== '0');
        return removed;
      }
      const keys = (await driver.getKeys(base, {})).filter(
        key => (!prefix || key === base || key.startsWith(prefix)) && matches(key)
      );
      await Promise.all(keys.map(key => mutate(key, () => driver.removeItem?.(key, {}))));
      return keys.length;
    }
  };
}

export interface PurgeableStorageLike {
  getKeys: (base?: string) => Promise<string[]>;
  removeItem: (key: string) => Promise<void>;
  getMount?: (key: string) => { driver: Driver; base: string };
}

function normalizeCacheKeyPart(value = ''): string {
  return value.replace(/[/\\]/g, ':').replace(/:+/g, ':').replace(/^:|:$/g, '');
}

function normalizeCacheBasePrefix(value = ''): string {
  const clean = normalizeCacheKeyPart(value);
  return clean ? `${clean}:` : '';
}

export async function purgeBoundedStorage(
  storage: PurgeableStorageLike,
  options: {
    base?: string;
    mount?: string;
    matches: (key: string) => boolean;
    hintPrefixes?: ReadonlySet<string>;
  }
): Promise<number> {
  const base = normalizeCacheKeyPart(options.base);
  let candidateDriver: PurgableDriver | undefined;
  let effectiveBase = base;
  let storagePrefix = '';
  let mountedBase = '';

  if (typeof storage.getMount === 'function') {
    storagePrefix = options.mount ? normalizeCacheBasePrefix(options.mount) : '';
    const targetPrefix = normalizeCacheBasePrefix(`${storagePrefix}${base}`);
    const lookupKey = targetPrefix || storagePrefix;
    const mounted = storage.getMount(lookupKey);
    mountedBase = normalizeCacheBasePrefix(mounted.base);
    if (!mountedBase || targetPrefix.startsWith(mountedBase)) {
      effectiveBase = targetPrefix.slice(mountedBase.length).replace(/:+$/g, '');
      candidateDriver = mounted.driver as PurgableDriver;
    }
  }

  if (candidateDriver?.purgeMatching) {
    const needsRemap = mountedBase !== storagePrefix;
    const effectiveMatches = needsRemap
      ? (driverKey: string) => {
          const fullKey = `${mountedBase}${driverKey}`;
          const scopedKey =
            storagePrefix && fullKey.startsWith(storagePrefix) ? fullKey.slice(storagePrefix.length) : fullKey;
          return options.matches(scopedKey);
        }
      : options.matches;
    return candidateDriver.purgeMatching(effectiveBase, effectiveMatches, options.hintPrefixes);
  }
  const keys = base ? await storage.getKeys(base) : await storage.getKeys();
  const targets = keys.filter(options.matches);
  await Promise.all(targets.map(key => storage.removeItem(key)));
  return targets.length;
}
