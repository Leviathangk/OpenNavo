import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import { isTrustedProxy } from '../server/utils/client-ip';
import {
  buildWebCsp,
  collectAllowedInlineScriptHashes,
  EXPECTED_THEME_BOOT_SCRIPT,
  sha256ScriptHash,
  THEME_BOOT_SCRIPT_HASH
} from '../server/utils/csp';
import { metricsAuthorized } from '../server/utils/internalMetricsAuth';

describe('Web strict CSP and Caddyfile policy', () => {
  it('hashes only the theme boot script, Nuxt import map and Nuxt bootstrap scripts, never injected scripts', () => {
    const nuxtConfigScript = 'window.__NUXT__={};window.__NUXT__.config={"public":{"apiBase":"https://api.example"}}';
    const nuxtSiteConfig = 'window.__NUXT_SITE_CONFIG__=(function(){return {}})()';
    const importMap = '{"imports":{"#entry":"/_nuxt/entry-abc_123.js"}}';
    const minifiedTheme =
      'var t=`dark`;try{var s=localStorage.getItem(`onv:theme`);(s===`light`||s===`dark`||s===`system`)&&(t=s)}catch{}t===`system`?delete document.documentElement.dataset.theme:document.documentElement.dataset.theme=t;';
    const hashes = collectAllowedInlineScriptHashes({
      head: [
        `<script data-opennavo-theme="true">${minifiedTheme}</script>`,
        `<script type="importmap">${importMap}</script>`,
        '<script>alert("injected-head")</script>',
        '<script type="application/ld+json">{"@context":"https://schema.org"}</script>'
      ],
      body: [
        `<script>${nuxtSiteConfig}</script>`,
        '<script>alert("injected-rendered-body")</script><p>catalog text</p>'
      ],
      bodyAppend: [
        '<script type="application/json" id="__NUXT_DATA__">[]</script>',
        `<script>${nuxtConfigScript}</script>`,
        '<script>alert("injected-body-append")</script>'
      ]
    });

    expect(hashes).toContain(THEME_BOOT_SCRIPT_HASH);
    expect(hashes).toContain(sha256ScriptHash(minifiedTheme));
    expect(hashes).toContain(sha256ScriptHash(importMap));
    expect(hashes).toContain(sha256ScriptHash(nuxtSiteConfig));
    expect(hashes).toContain(sha256ScriptHash(nuxtConfigScript));
    expect(hashes).toHaveLength(5);

    const exact = collectAllowedInlineScriptHashes({
      head: [`<script>${EXPECTED_THEME_BOOT_SCRIPT}</script>`],
      body: [],
      bodyAppend: []
    });
    expect(exact).toEqual([THEME_BOOT_SCRIPT_HASH]);

    const csp = buildWebCsp(hashes, 'https://api.opennavo.com/api/v1');
    const scriptSrc = csp.split(';').find(part => part.trim().startsWith('script-src')) ?? '';
    expect(scriptSrc).not.toContain("'unsafe-inline'");
    expect(scriptSrc).toContain(THEME_BOOT_SCRIPT_HASH);
    expect(scriptSrc).toContain(sha256ScriptHash(minifiedTheme));
    expect(scriptSrc).toContain(sha256ScriptHash(importMap));
    expect(scriptSrc).toContain('https://*.googletagmanager.com');
    expect(scriptSrc).toContain('https://www.pvuv.ai');
    expect(csp).toContain('connect-src');
    expect(csp).toContain('https://api.opennavo.com');
    expect(csp).toContain('https://in.pvuv.ai');
  });

  it('keeps ops/caddy/Caddyfile free of script-src unsafe-inline and synchronized with themeBootScript hash', () => {
    const caddyfile = readFileSync(resolve(import.meta.dirname, '../../../ops/caddy/Caddyfile'), 'utf8');
    const cspLines = caddyfile
      .split('\n')
      .map(line => line.trim())
      .filter(line => line.includes('Content-Security-Policy'));
    expect(cspLines.length).toBeGreaterThanOrEqual(2);
    for (const line of cspLines) {
      const match = /script-src\s+([^;"]+)/.exec(line);
      expect(match, line).not.toBeNull();
      expect(match?.[1]).not.toContain("'unsafe-inline'");
    }
    expect(caddyfile).toContain(THEME_BOOT_SCRIPT_HASH);
  });
});

describe('Web internal /metrics access control and trusted proxy hardening', () => {
  it('blocks unauthenticated non-loopback peers while allowing loopback, Bearer, and explicit allowlist IP', () => {
    const secret = 'x'.repeat(32);
    expect(
      metricsAuthorized('172.30.80.2', undefined, { internalSecret: secret, metricsAllowlist: '172.30.83.2' })
    ).toBe(false);
    expect(
      metricsAuthorized('172.30.83.2', undefined, { internalSecret: secret, metricsAllowlist: '172.30.83.2' })
    ).toBe(true);
    expect(
      metricsAuthorized('::ffff:172.30.83.2', undefined, { internalSecret: secret, metricsAllowlist: '172.30.83.2' })
    ).toBe(true);
    expect(metricsAuthorized('127.0.0.1', undefined, { internalSecret: secret })).toBe(true);
    expect(metricsAuthorized('::1', undefined, { internalSecret: secret })).toBe(true);
    expect(metricsAuthorized('172.30.80.2', `Bearer ${secret}`, { internalSecret: secret })).toBe(true);
    expect(metricsAuthorized('172.30.80.2', 'Bearer wrong', { internalSecret: secret })).toBe(false);
    // Dedicated NUXT_METRICS_SECRET fails closed even on loopback.
    expect(metricsAuthorized('127.0.0.1', undefined, { internalSecret: secret, metricsSecret: 'm'.repeat(32) })).toBe(
      false
    );
    expect(
      metricsAuthorized('127.0.0.1', `Bearer ${'m'.repeat(32)}`, {
        internalSecret: secret,
        metricsSecret: 'm'.repeat(32)
      })
    ).toBe(true);
  });

  it('rejects wildcard and unspecified addresses in trusted proxy allowlists', () => {
    expect(isTrustedProxy('0.0.0.0', '0.0.0.0')).toBe(false);
    expect(isTrustedProxy('::', '::')).toBe(false);
    expect(isTrustedProxy('172.30.80.2', '0.0.0.0/0')).toBe(false);
    expect(isTrustedProxy('172.30.80.2', '172.30.80.2')).toBe(true);
  });
});
