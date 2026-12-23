import { createServer, type IncomingMessage } from 'node:http';
import { getHeapStatistics } from 'node:v8';
import { invalidatePackageLookupCache } from '../../shared/utils/packageLookupCache';
import { purgeBoundedStorage } from '../utils/boundedCache';
import { RequestCounter, countResponse } from '../utils/crawlerMetrics';
import { InFlightCounter, localReadinessStatus, readCgroupMemoryLimit } from '../utils/internalHealth';
import { metricsAuthorized } from '../utils/internalMetricsAuth';
import { loadShedState } from '../utils/loadShed';
import { renderMemoryMetrics } from '../utils/memoryMetrics';
import { clearOgImageCache } from '../utils/ogCache';
import { invalidatePackageOgVisibility } from '../utils/ogVisibility';
import {
  authorized,
  cacheBuildIdentity,
  PAGE_CACHE_BASE,
  pageCacheMatcher,
  pageCachePrefixes
} from '../utils/pageCache';
import { createPageProbe, ProbeBusyError } from '../utils/pageProbe';
import { reloadSiteSettings } from '../utils/siteSettings';
import { clearSitemapStorage } from '../utils/sitemapStorage';

const MAX_BODY_BYTES = 1024 * 1024;
const MAX_PATHS = 10000;

function readJSON(request: IncomingMessage): Promise<unknown> {
  return new Promise((resolve, reject) => {
    let size = 0;
    const chunks: Buffer[] = [];
    request.on('data', (chunk: Buffer) => {
      size += chunk.length;
      if (size > MAX_BODY_BYTES) {
        reject(new Error('body too large'));
        request.destroy();
      } else chunks.push(chunk);
    });
    request.on('end', () => {
      try {
        resolve(JSON.parse(Buffer.concat(chunks).toString('utf8')));
      } catch (error) {
        reject(error);
      }
    });
    request.on('error', reject);
  });
}

// Internal port (NUXT_METRICS_PORT), reachable only inside the Docker network; Caddy never proxies
// it. GET /metrics serves crawler/memory counters only to loopback, authenticated internal callers,
// or explicitly allowlisted scraper IPs (Prometheus); POST /cache/invalidate, /cache/probe and
// GET /cache/build require Bearer NUXT_INTERNAL_SECRET (empty fails closed).
export default defineNitroPlugin(nitroApp => {
  nitroApp.hooks.hook('close', () => loadShedState.stop());
  nitroApp.hooks.hook('afterResponse', event => {
    event.context.releaseLoadShed?.();
    event.context.releaseInternalHTTP?.();
  });
  const config = useRuntimeConfig();
  const probePages = createPageProbe(config.probeConcurrency, config.probeMaxRetryAfterSeconds);
  const port = Number(config.metricsPort);
  if (import.meta.dev || !Number.isInteger(port) || port <= 0) return;
  const activeHTTP = new InFlightCounter();
  nitroApp.hooks.hook('request', event => {
    const response = event.node.res;
    const release = activeHTTP.acquire();
    const finish = () => {
      release();
      response.removeListener('close', close);
    };
    const close = () => {
      release();
      response.removeListener('finish', finish);
    };
    event.context.releaseInternalHTTP = () => {
      release();
      response.removeListener('finish', finish);
      response.removeListener('close', close);
    };
    response.once('finish', finish);
    response.once('close', close);
  });
  const counter = new RequestCounter();
  nitroApp.hooks.hook('afterResponse', event => {
    countResponse(counter, event);
  });
  const server = createServer(async (request, response) => {
    const reply = (status: number, body?: unknown) => {
      response.writeHead(status, {
        'Cache-Control': 'no-store',
        'Content-Type': body === undefined ? 'text/plain' : 'application/json'
      });
      response.end(body === undefined ? '' : JSON.stringify(body));
    };
    if (request.method === 'GET' && request.url === '/healthz') return reply(200);
    if (request.method === 'GET' && request.url === '/readyz') {
      const memory = process.memoryUsage();
      const heap = getHeapStatistics();
      return reply(
        localReadinessStatus({
          rss: memory.rss,
          heapUsed: memory.heapUsed,
          heapLimit: heap.heap_size_limit,
          lagMs: loadShedState.lagMs,
          cgroupLimit: readCgroupMemoryLimit()
        })
      );
    }
    if (request.method === 'GET' && request.url === '/metrics') {
      if (
        !metricsAuthorized(request.socket.remoteAddress, request.headers.authorization, {
          internalSecret: String(config.internalSecret ?? ''),
          metricsSecret: String(config.metricsSecret ?? ''),
          metricsAllowlist: String(config.metricsAllowlist ?? '')
        })
      ) {
        return reply(401);
      }
      response.writeHead(200, { 'Content-Type': 'text/plain; version=0.0.4; charset=utf-8' });
      response.end(
        counter.render() +
          loadShedState.render() +
          `opennavo_web_http_in_flight ${activeHTTP.value}\n` +
          renderMemoryMetrics()
      );
      return;
    }
    if (request.method === 'GET' && request.url === '/cache/build') {
      if (!authorized(request.headers.authorization, String(config.internalSecret ?? ''))) return reply(401);
      return reply(200, { build: cacheBuildIdentity(config).build });
    }
    if (request.method === 'POST' && request.url === '/cache/invalidate') {
      if (!authorized(request.headers.authorization, String(config.internalSecret ?? ''))) return reply(401);
      try {
        const body = (await readJSON(request)) as { paths?: unknown; settings?: unknown; og?: unknown };
        const paths = Array.isArray(body.paths)
          ? body.paths.filter((path): path is string => typeof path === 'string')
          : [];
        if (!paths.length || paths.length > MAX_PATHS) return reply(400);
        // S6: a settings change reloads the process copy first, so the pages rebuilt after this purge
        // render with the new settings; the API keeps its notification until settingsCleared is true.
        const settings = body.settings === true;
        const settingsCleared = settings ? await reloadSiteSettings() : undefined;
        if (settings && !settingsCleared) return reply(503, { removed: 0, settingsCleared: false });
        if (settings) await clearSitemapStorage();
        const og = body.og === true;
        invalidatePackageOgVisibility(paths, og);
        invalidatePackageLookupCache(paths);
        // Batch-scan and batch-unlink matching route keys without loading the full Redis keyspace.
        const storage = useStorage('cache');
        const removed = await purgeBoundedStorage(storage, {
          base: PAGE_CACHE_BASE,
          mount: 'cache:',
          matches: pageCacheMatcher(paths),
          hintPrefixes: pageCachePrefixes(paths)
        });
        // Share images are immutable for a month; the URL-change feed asks for their origin cache
        // to be dropped too when a visibility change can have made an old signed image private.
        const ogRemoved = await clearOgImageCache(useStorage('cache:nuxt-og-image'), paths, og);
        const result: Record<string, unknown> = { removed };
        if (settings) result.settingsCleared = true;
        if (og) result.ogRemoved = ogRemoved;
        return reply(200, result);
      } catch {
        return reply(400);
      }
    }
    // Renders a few changed pages in-process before IndexNow is told about them: it confirms the
    // public state (200, 301 or 410 rather than 5xx) and warms the page cache.
    if (request.method === 'POST' && request.url === '/cache/probe') {
      if (!authorized(request.headers.authorization, String(config.internalSecret ?? ''))) return reply(401);
      try {
        const body = (await readJSON(request)) as { paths?: unknown };
        const paths = Array.isArray(body.paths)
          ? body.paths.filter(
              (path): path is string => typeof path === 'string' && path.startsWith('/') && !path.startsWith('//')
            )
          : [];
        if (!paths.length || paths.length > 10) return reply(400);
        const result = await probePages(paths, (path, signal) =>
          nitroApp.localFetch(path, {
            headers: { accept: 'text/html', 'user-agent': 'OpenNavo-Probe/1.0' },
            redirect: 'manual',
            signal
          })
        );
        return reply(200, result);
      } catch (error) {
        if (error instanceof ProbeBusyError) {
          response.setHeader('Retry-After', '5');
          return reply(503, { temporaryFailure: true });
        }
        return reply(400);
      }
    }
    reply(404);
  });
  server.on('error', error => console.error('[opennavo] internal server failed', error));
  const internalHost = String(config.internalHost || '127.0.0.1').trim() || '127.0.0.1';
  server.listen(port, internalHost);
  nitroApp.hooks.hook('close', () => new Promise<void>(resolve => server.close(() => resolve())));
});
