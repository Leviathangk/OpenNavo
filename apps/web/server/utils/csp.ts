import { createHash } from 'node:crypto';
import { themeBootScript } from '@opennavo/ui/theme-boot-script';
import { THEME_STORAGE_KEY } from '../../shared/utils/theme';

export const EXPECTED_THEME_BOOT_SCRIPT = themeBootScript(THEME_STORAGE_KEY);

export function sha256ScriptHash(content: string): string {
  return `'sha256-${createHash('sha256').update(content, 'utf8').digest('base64')}'`;
}

export const THEME_BOOT_SCRIPT_HASH = sha256ScriptHash(EXPECTED_THEME_BOOT_SCRIPT);

const SCRIPT_TAG_RE = /<script\b([^>]*)>([\s\S]*?)<\/script>/gi;
const NUXT_BOOTSTRAP_PREFIXES = [
  /^window\.__NUXT__=/,
  /^window\.__NUXT_SITE_CONFIG__=/,
  /^import p from "\/_nuxt\/[A-Za-z0-9._/-]+";window\.__NUXT__=/
];
const NUXT_IMPORTMAP_RE = /^\{"imports":\{"#entry":"\/_nuxt\/[A-Za-z0-9._/-]+\.js"\}\}$/;
const SITE_CONFIG_SCRIPT_RE = /^<script>(window\.__NUXT_SITE_CONFIG__=[\s\S]*)<\/script>$/;

function scriptType(attrs: string): string | null {
  if (/\bsrc\s*=/i.test(attrs)) return null;
  const typeMatch = /\btype\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/i.exec(attrs);
  if (!typeMatch) return '';
  return (typeMatch[1] ?? typeMatch[2] ?? typeMatch[3] ?? '').trim().toLowerCase();
}

function isJavaScriptInlineScript(type: string | null): boolean {
  return type === '' || type === 'module' || type === 'text/javascript' || type === 'application/javascript';
}

function isThemeBootScript(attrs: string, content: string): boolean {
  if (content === EXPECTED_THEME_BOOT_SCRIPT) return true;
  if (!/\bdata-opennavo-theme(?:\s*=|\s|$)/i.test(attrs)) return false;
  // Unhead may minify the head script at SSR; accept the marked tag only when it still carries the
  // theme preference recovery logic and no markup/closing script injection.
  return (
    content.length > 0 &&
    content.length <= 512 &&
    content.startsWith('var t=') &&
    content.includes(THEME_STORAGE_KEY) &&
    content.includes('document.documentElement.dataset.theme') &&
    !content.toLowerCase().includes('</script')
  );
}

function isNuxtImportMap(type: string | null, content: string): boolean {
  const trimmed = content.trim();
  return (
    type === 'importmap' &&
    trimmed.length > 0 &&
    trimmed.length <= 4096 &&
    !trimmed.toLowerCase().includes('</script') &&
    NUXT_IMPORTMAP_RE.test(trimmed)
  );
}

/**
 * Collect SHA-256 CSP hashes strictly for known framework-owned inline scripts:
 * 1) the static themeBootScript (marked in app.head, possibly minified by Unhead) and Nuxt's
 *    generated import map in html.head,
 * 2) nuxt-site-config's standalone script chunk in html.body, and
 * 3) Nuxt's runtime config/site config/payload bootstrap scripts in html.bodyAppend.
 * Rendered catalog/article content inside html.body is NEVER inspected or hashed.
 */
export function collectAllowedInlineScriptHashes(html: {
  head?: string[];
  body?: string[];
  bodyAppend?: string[];
}): string[] {
  const hashes = new Set<string>([THEME_BOOT_SCRIPT_HASH]);
  for (const part of html.head ?? []) {
    for (const match of part.matchAll(SCRIPT_TAG_RE)) {
      const attrs = match[1] ?? '';
      const content = match[2] ?? '';
      const type = scriptType(attrs);
      if (isJavaScriptInlineScript(type) && isThemeBootScript(attrs, content)) {
        hashes.add(sha256ScriptHash(content));
      } else if (isNuxtImportMap(type, content)) {
        hashes.add(sha256ScriptHash(content));
      }
    }
  }
  // nuxt-site-config appends its own standalone script chunk to html.body; match only that exact
  // whole chunk so rendered catalog/article markup is never inspected or hashed.
  for (const part of html.body ?? []) {
    const match = SITE_CONFIG_SCRIPT_RE.exec(part.trim());
    if (match && !match[1]!.toLowerCase().includes('</script')) {
      hashes.add(sha256ScriptHash(match[1]!));
    }
  }
  for (const part of html.bodyAppend ?? []) {
    for (const match of part.matchAll(SCRIPT_TAG_RE)) {
      const attrs = match[1] ?? '';
      const content = match[2] ?? '';
      if (
        isJavaScriptInlineScript(scriptType(attrs)) &&
        content.length > 0 &&
        !content.toLowerCase().includes('</script') &&
        NUXT_BOOTSTRAP_PREFIXES.some(pattern => pattern.test(content))
      ) {
        hashes.add(sha256ScriptHash(content));
      }
    }
  }
  return [...hashes].sort();
}

export function normalizeOrigin(urlValue: string | undefined): string {
  if (!urlValue) return '';
  try {
    const parsed = new URL(urlValue);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return '';
    return parsed.origin;
  } catch {
    return '';
  }
}

/** Strict web Content-Security-Policy using script hashes instead of 'unsafe-inline'. */
export function buildWebCsp(scriptHashes: string[], publicApiOrigin?: string): string {
  const hashes = scriptHashes.length ? scriptHashes : [THEME_BOOT_SCRIPT_HASH];
  const origin = normalizeOrigin(publicApiOrigin);
  const connectSources = [
    "'self'",
    ...(origin ? [origin] : []),
    'https://*.google-analytics.com',
    'https://*.analytics.google.com',
    'https://*.googletagmanager.com',
    'https://in.pvuv.ai'
  ].join(' ');
  const scriptSources = ["'self'", ...hashes, 'https://*.googletagmanager.com', 'https://www.pvuv.ai'].join(' ');
  return [
    "default-src 'self'",
    `script-src ${scriptSources}`,
    "style-src 'self' 'unsafe-inline'",
    "img-src 'self' data: https:",
    `connect-src ${connectSources}`,
    "font-src 'self' data:",
    "object-src 'none'",
    "base-uri 'self'",
    "frame-ancestors 'none'"
  ].join('; ');
}
