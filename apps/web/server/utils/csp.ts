import { createHash } from 'node:crypto';
import { themeBootScript } from '@opennavo/ui/theme-boot-script';
import { THEME_STORAGE_KEY } from '../../shared/utils/theme';

export const EXPECTED_THEME_BOOT_SCRIPT = themeBootScript(THEME_STORAGE_KEY);

export function sha256ScriptHash(content: string): string {
  return `'sha256-${createHash('sha256').update(content, 'utf8').digest('base64')}'`;
}

export const THEME_BOOT_SCRIPT_HASH = sha256ScriptHash(EXPECTED_THEME_BOOT_SCRIPT);

const SCRIPT_TAG_RE = /<script\b([^>]*)>([\s\S]*?)<\/script>/gi;
const NUXT_BOOTSTRAP_PREFIXES = [/^window\.__NUXT__=/, /^import p from "\/_nuxt\/[A-Za-z0-9._/-]+";window\.__NUXT__=/];

function isExecutableInlineScript(attrs: string): boolean {
  if (/\bsrc\s*=/i.test(attrs)) return false;
  const typeMatch = /\btype\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/i.exec(attrs);
  if (!typeMatch) return true;
  const mediaType = (typeMatch[1] ?? typeMatch[2] ?? typeMatch[3] ?? '').trim().toLowerCase();
  return (
    mediaType === '' ||
    mediaType === 'module' ||
    mediaType === 'text/javascript' ||
    mediaType === 'application/javascript'
  );
}

/**
 * Collect SHA-256 CSP hashes strictly for known framework-owned inline bootstrap scripts:
 * 1) the exact static themeBootScript in html.head, and
 * 2) Nuxt's runtime config/payload bootstrap scripts in html.bodyAppend.
 * User/catalog content inside html.body is NEVER inspected or hashed.
 */
export function collectAllowedInlineScriptHashes(html: { head?: string[]; bodyAppend?: string[] }): string[] {
  const hashes = new Set<string>([THEME_BOOT_SCRIPT_HASH]);
  for (const part of html.head ?? []) {
    for (const match of part.matchAll(SCRIPT_TAG_RE)) {
      const attrs = match[1] ?? '';
      const content = match[2] ?? '';
      if (isExecutableInlineScript(attrs) && content === EXPECTED_THEME_BOOT_SCRIPT) {
        hashes.add(sha256ScriptHash(content));
      }
    }
  }
  for (const part of html.bodyAppend ?? []) {
    for (const match of part.matchAll(SCRIPT_TAG_RE)) {
      const attrs = match[1] ?? '';
      const content = match[2] ?? '';
      if (
        isExecutableInlineScript(attrs) &&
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
