import { describe, expect, it } from 'vitest';
import { createStorage } from 'unstorage';
import memoryDriver from 'unstorage/drivers/memory';
import { boundedCache, MAX_CACHE_ENTRY_BYTES, NOINDEX_PAGE_CACHE_TTL_SECONDS } from '../server/utils/boundedCache';

describe('bounded serialized page cache', () => {
  it('caps page/image TTL even when a caller requests two days or disables expiry', async () => {
    const calls: { key: string; ttl: unknown }[] = [];
    const inner = memoryDriver();
    const write = inner.setItem!;
    inner.setItem = (key, value, opts) => {
      calls.push({ key, ttl: opts?.ttl });
      return write(key, value, opts);
    };
    const storage = createStorage({ driver: boundedCache(inner) });
    await storage.setItem('nitro:routes:page', { body: 'test' }, { ttl: 172800 });
    await storage.setItem('nitro:routes:page2', { body: 'test' }, { ttl: 0 });
    await storage.setItem('nuxt-og-image:image', 'test', { ttl: 172800 });
    await storage.setItem('short', 'test', { ttl: 60 });
    // Pages keep a day, longer than the six-hour app page rule, so a stale copy can answer while it refreshes.
    expect(calls.map(call => call.ttl)).toEqual([86400, 86400, 21600, 60]);
  });
  it('measures UTF-8 bytes and removes a previously cached entry when it grows too large', async () => {
    const storage = createStorage({ driver: boundedCache(memoryDriver()) });
    await storage.setItem('page', 'small');
    expect(await storage.getItem('page')).toBe('small');
    await storage.setItem('page', '中'.repeat(Math.ceil(MAX_CACHE_ENTRY_BYTES / 3)));
    expect(await storage.getItem('page')).toBeNull();
    await storage.setItem('normal', { total: 6 });
    expect(await storage.getItem('normal')).toEqual({ total: 6 });
  });
  it('caps Redis TTL for noindex route cache entries so they do not evict indexable pages', async () => {
    const calls: { key: string; ttl: unknown }[] = [];
    const inner = memoryDriver();
    const write = inner.setItem!;
    inner.setItem = (key, value, opts) => {
      calls.push({ key, ttl: opts?.ttl });
      return write(key, value, opts);
    };
    const storage = createStorage({ driver: boundedCache(inner) });
    await storage.setItem(
      'nitro:routes:_:esappsfont.abc.json',
      {
        mtime: Date.now(),
        value: {
          headers: { 'x-robots-tag': 'noindex, follow', 'cache-control': 's-maxage=21600, stale-while-revalidate=300' },
          body: '<html/>'
        }
      },
      { ttl: 86400 }
    );
    await storage.setItem(
      'nitro:routes:_:appsvlc.def.json',
      {
        mtime: Date.now(),
        value: {
          headers: { 'x-robots-tag': 'index, follow', 'cache-control': 's-maxage=21600, stale-while-revalidate=300' },
          body: '<html/>'
        }
      },
      { ttl: 86400 }
    );
    expect(calls.map(call => call.ttl)).toEqual([NOINDEX_PAGE_CACHE_TTL_SECONDS, 21900]);
  });
});
