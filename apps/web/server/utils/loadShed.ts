import { monitorEventLoopDelay } from 'node:perf_hooks';
import { getHeader, send, setHeaders, setResponseStatus, type H3Event } from 'h3';
import { agentLabel, type AgentLabel } from './crawlerMetrics';
import { isPagePath } from './canonicalUrl';

export const LOAD_SHED_DEFAULTS = {
  enabled: true,
  imageInFlight: 2,
  lowInFlight: 8,
  mediumInFlight: 16,
  extremeInFlight: 64,
  lowLagMs: 50,
  mediumLagMs: 200,
  extremeLagMs: 1000,
  // Each AI training crawler's request budget: 6 a minute matches robots.txt's Crawl-delay: 10.
  crawlerPerMinute: 6,
  crawlerBurst: 12
};
export type LoadShedConfig = typeof LOAD_SHED_DEFAULTS;
export type LoadShedTier = 'low' | 'medium' | 'protected';
export type LoadShedLevel = 'normal' | 'mild' | 'heavy' | 'extreme';
/** Why a request was refused: a load level, the image render limit, OG crawler gating, or a crawler's spent budget. */
export type LoadShedReason = Exclude<LoadShedLevel, 'normal'> | 'image_capacity' | 'budget' | 'og_crawler';

// Exhaustive mapping: new crawler labels require an explicit priority decision.
const TIERS: Record<AgentLabel, LoadShedTier> = {
  browser: 'protected',
  self_test: 'protected',
  indexnow_probe: 'low',
  googlebot: 'protected',
  bingbot: 'protected',
  bing_preview: 'protected',
  applebot: 'protected',
  duckduckbot: 'protected',
  yandexbot: 'protected',
  baiduspider: 'protected',
  chatgpt_user: 'protected',
  amzn_user: 'protected',
  claude_user: 'protected',
  perplexity_user: 'protected',
  mistral_user: 'protected',
  meta_externalfetcher: 'protected',
  duckassistbot: 'protected',
  meta_preview: 'protected',
  link_preview: 'protected',
  perplexitybot: 'medium',
  oai_searchbot: 'medium',
  amzn_searchbot: 'medium',
  claude_searchbot: 'medium',
  meta_webindexer: 'medium',
  mistral_index: 'medium',
  google_other: 'medium',
  gptbot: 'low',
  claudebot: 'low',
  ccbot: 'low',
  bytespider: 'low',
  meta_externalagent: 'low',
  mistral_training: 'low',
  amazonbot: 'low',
  seo_tool: 'low',
  other_bot: 'low',
  unknown: 'low'
};

export const loadShedTier = (agent: AgentLabel): LoadShedTier => TIERS[agent];

/**
 * Dynamic Satori OG images (/_og/*) are CPU- and heap-heavy and are only needed by real browsers,
 * search engines, link preview fetchers and Google inspection tools. Bulk web/image scrapers
 * (ExaSearchBot-Images / other_bot, Meta-WebIndexer, SEO tools, AI training crawlers) are turned
 * away before og-visibility API lookups, image-cache Redis hits or Satori renders.
 */
export const ogImageAllowed = (agent: AgentLabel): boolean =>
  loadShedTier(agent) === 'protected' || agent === 'google_other';

/**
 * AI training crawlers, held to a request budget whatever the load. SEO tools, unknown bots (our own
 * OpenSEO audits arrive as DataForSeoBot), AI search crawlers, the IndexNow probe and protected agents
 * never are.
 */
const BUDGETED_AGENTS: ReadonlySet<AgentLabel> = new Set([
  'gptbot',
  'claudebot',
  'ccbot',
  'bytespider',
  'meta_externalagent',
  'mistral_training',
  'amazonbot'
]);

/** The labels above are finite today; retain a hard ceiling if a future label is passed at runtime. */
const MAX_LOAD_SHED_SERIES = 1024;

export const crawlerBudgeted = (agent: AgentLabel): boolean => BUDGETED_AGENTS.has(agent);

export function loadShedConfig(input: Record<string, unknown> = {}): LoadShedConfig {
  const config = { ...LOAD_SHED_DEFAULTS };
  config.enabled = input.enabled !== false && input.enabled !== 'false';
  for (const key of [
    'imageInFlight',
    'lowInFlight',
    'mediumInFlight',
    'extremeInFlight',
    'lowLagMs',
    'mediumLagMs',
    'extremeLagMs',
    'crawlerPerMinute',
    'crawlerBurst'
  ] as const) {
    const value = Number(input[key]);
    if (Number.isFinite(value) && value >= 1) config[key] = Math.floor(value);
  }
  // A bad override must never make protected traffic shed before lower priorities.
  config.mediumInFlight = Math.max(config.mediumInFlight, config.lowInFlight);
  config.extremeInFlight = Math.max(config.extremeInFlight, config.mediumInFlight);
  config.mediumLagMs = Math.max(config.mediumLagMs, config.lowLagMs);
  config.extremeLagMs = Math.max(config.extremeLagMs, config.mediumLagMs);
  return config;
}

export function loadShedPath(url: string): boolean {
  const path = url.split('?', 1)[0] ?? '/';
  if (
    path.startsWith('/_nuxt/') ||
    path.startsWith('/api/') ||
    path.startsWith('/__sitemap__/') ||
    path.startsWith('/_sitemap/') ||
    /^\/(?:sitemap[^/]*\.xml(?:\.gz)?|robots\.txt|llms(?:-full)?\.txt|healthz?|readyz?|livez|metrics)\/?$/.test(path)
  )
    return false;
  if (
    path.startsWith('/__nuxt_island/') ||
    path.startsWith('/_og/') ||
    path.endsWith('/_payload.json') ||
    path.endsWith('.xml')
  )
    return true;
  // Include dotted package tokens and unknown extensionless pages (Nuxt renders their 404 too).
  return isPagePath(path) || !/\.[^/]+$/.test(path) || /\.html?$/.test(path);
}

export function loadShedLevel(inFlight: number, lagMs: number, config: LoadShedConfig): LoadShedLevel {
  if (inFlight >= config.extremeInFlight || lagMs >= config.extremeLagMs) return 'extreme';
  if (inFlight >= config.mediumInFlight || lagMs >= config.mediumLagMs) return 'heavy';
  if (inFlight >= config.lowInFlight || lagMs >= config.lowLagMs) return 'mild';
  return 'normal';
}

export function shouldShed(tier: LoadShedTier, level: LoadShedLevel): boolean {
  return level === 'extreme' || (level === 'heavy' && tier !== 'protected') || (level === 'mild' && tier === 'low');
}

export class LoadShedState {
  inFlight = 0;
  imageInFlight = 0;
  private readonly imageAdmissions = new WeakSet<object>();
  lagMs = 0;
  private readonly counts = new Map<string, number>();
  // Token buckets per crawler label, counted in this process only: production runs one web container,
  // briefly two during a rolling deploy, when a crawler may get up to twice its budget.
  private readonly budgets = new Map<AgentLabel, { tokens: number; at: number }>();
  private stopMonitor?: () => void;

  constructor(private readonly now: () => number = () => performance.now()) {}

  start() {
    if (this.stopMonitor) return;
    const histogram = monitorEventLoopDelay({ resolution: 20 });
    histogram.enable();
    let lastSample = performance.now();
    const timer = setInterval(() => {
      const now = performance.now();
      // A 500ms mean tolerates isolated 100ms SSR renders at the normal 2–3 requests/s.
      // Timer lateness also catches a stall before the histogram's own timer gets a turn.
      this.lagMs = Math.max(Number.isFinite(histogram.mean) ? histogram.mean / 1e6 : 0, now - lastSample - 500);
      lastSample = now;
      histogram.reset();
    }, 500);
    timer.unref();
    this.stopMonitor = () => {
      clearInterval(timer);
      histogram.disable();
    };
  }

  stop() {
    this.stopMonitor?.();
    this.stopMonitor = undefined;
    this.lagMs = 0;
  }

  track(event: H3Event) {
    const { req, res } = event.node;
    this.inFlight += 1;
    const image = event.path.startsWith('/_og/');
    const admission = { request: req };
    if (image) {
      this.imageInFlight += 1;
      this.imageAdmissions.add(admission);
      // Nitro localFetch forwards only _platform into the child event context.
      // Keep this process-local capability out of HTTP headers.
      event.context.ogAdmission = admission;
      // eslint-disable-next-line no-underscore-dangle -- Nitro’s server-only context forwarding API.
      event.context._platform = { ...event.context._platform, ogAdmission: admission };
    }
    let released = false;
    const release = () => {
      if (released) return;
      released = true;
      this.inFlight -= 1;
      if (image) {
        this.imageInFlight -= 1;
        this.imageAdmissions.delete(admission);
      }
      res.removeListener('finish', release);
      res.removeListener('close', release);
      res.removeListener('error', release);
      req.removeListener('aborted', release);
      req.removeListener('error', release);
    };
    res.once('finish', release);
    res.once('close', release);
    res.once('error', release);
    req.once('aborted', release);
    req.once('error', release);
    // Nitro localFetch uses a mock response; afterResponse provides its completion fallback.
    event.context.releaseLoadShed = release;
    if (req.aborted || res.destroyed || res.writableEnded) release();
  }

  admittedImageChild(event: H3Event): boolean {
    const admission = event.context.ogAdmission;
    if (
      !event.path.startsWith('/__nuxt_island/') ||
      !admission ||
      !this.imageAdmissions.has(admission) ||
      admission.request === event.node.req
    )
      return false;
    // The child's afterResponse must not release the still-running parent image request.
    event.context.releaseLoadShed = undefined;
    return true;
  }

  /** Takes one request from the crawler's bucket, which refills at perMinute up to burst. */
  spend(agent: AgentLabel, perMinute: number, burst: number): boolean {
    const now = this.now();
    const bucket = this.budgets.get(agent) ?? { tokens: burst, at: now };
    bucket.tokens = Math.min(burst, bucket.tokens + ((now - bucket.at) / 60_000) * perMinute);
    bucket.at = now;
    this.budgets.set(agent, bucket);
    // Fractions add up inexactly (0.9 + 0.1 < 1), so a request exactly on schedule still gets its token.
    if (bucket.tokens < 1 - 1e-9) return false;
    bucket.tokens = Math.max(0, bucket.tokens - 1);
    return true;
  }

  reject(agent: AgentLabel, level: LoadShedReason) {
    const key = `${agent}\u0000${loadShedTier(agent)}\u0000${level}`;
    if (!this.counts.has(key) && this.counts.size >= MAX_LOAD_SHED_SERIES) return;
    this.counts.set(key, (this.counts.get(key) ?? 0) + 1);
  }

  render(): string {
    const lines = [
      '# HELP opennavo_web_in_flight Admitted in-flight origin page/render requests.',
      '# TYPE opennavo_web_in_flight gauge',
      `opennavo_web_in_flight ${this.inFlight}`,
      '# HELP opennavo_web_image_in_flight Admitted image requests including cache lookups.',
      '# TYPE opennavo_web_image_in_flight gauge',
      `opennavo_web_image_in_flight ${this.imageInFlight}`,
      '# HELP opennavo_web_event_loop_delay_seconds Recent event-loop delay used for load shedding.',
      '# TYPE opennavo_web_event_loop_delay_seconds gauge',
      `opennavo_web_event_loop_delay_seconds ${this.lagMs / 1000}`,
      '# HELP opennavo_web_load_shed_total Origin requests refused temporarily to preserve SSR capacity.',
      '# TYPE opennavo_web_load_shed_total counter'
    ];
    for (const [key, value] of [...this.counts].sort(([a], [b]) => a.localeCompare(b))) {
      const [agent, tier, level] = key.split('\u0000');
      lines.push(`opennavo_web_load_shed_total{agent="${agent}",tier="${tier}",level="${level}"} ${value}`);
    }
    return `${lines.join('\n')}\n`;
  }
}

export const loadShedState = new LoadShedState();

/** Refuses a request for now: never cached anywhere, with a jittered retry a minute or more away. */
function refuse(event: H3Event, status: 429 | 503, reason: LoadShedReason, message: string, retryAfter?: number) {
  event.context.loadShed = true;
  setResponseStatus(event, status);
  setHeaders(event, {
    'retry-after': retryAfter ?? 60 + Math.floor(Math.random() * 121),
    'cache-control': 'no-store',
    'cdn-cache-control': 'no-store',
    'cloudflare-cdn-cache-control': 'no-store',
    'content-type': 'text/plain; charset=utf-8',
    // The worker's IndexNow probe tells load shedding from a broken page only by this header:
    // such a refusal is retried later and never counted as a failure.
    'x-opennavo-load-shed': reason
  });
  // End immediately: H3 still calls afterResponse (metrics), but skips beforeResponse hooks,
  // including the generic error hook that would replace Retry-After with 5 seconds.
  return send(event, message);
}

export function shedRequest(event: H3Event, config: LoadShedConfig, state = loadShedState): Promise<void> | undefined {
  if (!config.enabled || !loadShedPath(event.path)) return;
  if (state.admittedImageChild(event)) return;
  state.start();
  const agent = agentLabel(getHeader(event, 'user-agent'));
  const isOgImage = event.path.startsWith('/_og/');
  const level =
    isOgImage && state.imageInFlight >= config.imageInFlight
      ? 'image_capacity'
      : loadShedLevel(state.inFlight, state.lagMs, config);
  if (level === 'image_capacity' || (level !== 'normal' && shouldShed(loadShedTier(agent), level))) {
    state.reject(agent, level);
    return refuse(event, 503, level, 'Service temporarily unavailable. Please retry later.\n');
  }
  if (isOgImage && !ogImageAllowed(agent)) {
    state.reject(agent, 'og_crawler');
    return refuse(event, 429, 'og_crawler', 'Share images are reserved for browsers and link previews.\n', 3600);
  }
  // Only requests the origin would serve spend budget, so a shed request costs the crawler nothing.
  if (crawlerBudgeted(agent) && !state.spend(agent, config.crawlerPerMinute, config.crawlerBurst)) {
    state.reject(agent, 'budget');
    return refuse(event, 429, 'budget', 'Too many requests. Please slow down and retry later.\n');
  }
  state.track(event);
}
