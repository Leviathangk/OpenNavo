import { buildWebCsp, collectAllowedInlineScriptHashes, THEME_BOOT_SCRIPT_HASH } from '../utils/csp';

// Emit a hash-based Content-Security-Policy (without script-src 'unsafe-inline') directly on rendered
// HTML responses so Nitro's SWR cache stores the exact script hashes alongside the HTML body, and
// Caddy's ?Content-Security-Policy defers to this tighter policy.
export default defineNitroPlugin(nitroApp => {
  if (import.meta.dev) return;

  nitroApp.hooks.hook('render:html', (html, { event }) => {
    event.context.cspScriptHashes = collectAllowedInlineScriptHashes({
      head: html.head,
      body: html.body,
      bodyAppend: html.bodyAppend
    });
  });

  nitroApp.hooks.hook('render:response', (response, { event }) => {
    const headers = response.headers ?? {};
    const contentType = String(headers['content-type'] ?? headers['Content-Type'] ?? '');
    if (!contentType.includes('text/html')) return;
    const hashes = (event.context.cspScriptHashes as string[] | undefined) ?? [THEME_BOOT_SCRIPT_HASH];
    const apiBase = String(useRuntimeConfig(event).public.apiBase ?? '');
    response.headers = {
      ...headers,
      'content-security-policy': buildWebCsp(hashes, apiBase)
    };
  });
});
