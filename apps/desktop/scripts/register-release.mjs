// Register draft desktop releases (03 §13.3): merge target manifests written by release-artifacts.mjs,
// then POST to {ADMIN_API_BASE}/desktop-releases with a short-lived OIDC JWT (preferred) or legacy CI_RELEASE_TOKEN.
// latest.json is generated only after an administrator publishes the release.
// Environment: ADMIN_API_BASE (e.g. https://admin.opennavo.example/admin-api),
// plus CI_OIDC_TOKEN or GitHub Actions OIDC (ACTIONS_ID_TOKEN_REQUEST_URL/TOKEN + optional CI_OIDC_AUDIENCE),
// or legacy CI_RELEASE_TOKEN.
import { readFileSync, readdirSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { parseArgs } from 'node:util';
import { loadReleaseNotes } from './release-notes.mjs';
import { TARGETS, releaseBody } from './release-lib.mjs';

async function resolveAuthToken(adminApiBase) {
  const explicitOidc = process.env.CI_OIDC_TOKEN?.trim();
  if (explicitOidc) return explicitOidc;

  const requestUrl = process.env.ACTIONS_ID_TOKEN_REQUEST_URL?.trim();
  const requestToken = process.env.ACTIONS_ID_TOKEN_REQUEST_TOKEN?.trim();
  if (requestUrl && requestToken) {
    const parsed = new URL(requestUrl);
    if (parsed.protocol !== 'https:') {
      throw new Error('ACTIONS_ID_TOKEN_REQUEST_URL must use https');
    }
    const audience = process.env.CI_OIDC_AUDIENCE?.trim() || new URL(adminApiBase).origin;
    parsed.searchParams.set('audience', audience);
    const oidcResponse = await fetch(parsed, {
      headers: {
        Authorization: `Bearer ${requestToken}`,
        Accept: 'application/json; api-version=2.0'
      },
      redirect: 'error',
      signal: AbortSignal.timeout(15_000)
    });
    const payload = await oidcResponse.json().catch(() => null);
    if (!oidcResponse.ok || typeof payload?.value !== 'string' || payload.value.split('.').length !== 3) {
      throw new Error(`failed to obtain GitHub Actions OIDC token (HTTP ${oidcResponse.status})`);
    }
    return payload.value;
  }

  return process.env.CI_RELEASE_TOKEN?.trim() ?? '';
}

const { values } = parseArgs({
  options: {
    dir: { type: 'string', default: 'release-artifacts' },
    version: { type: 'string' },
    channel: { type: 'string', default: 'stable' },
    'notes-en': { type: 'string' },
    'notes-dir': { type: 'string' }
  }
});
if (values['notes-dir'] && values['notes-en'] !== undefined) {
  throw new Error('Use --notes-dir or inline --notes-en, not both');
}
const notes = values['notes-dir'] ? loadReleaseNotes(values['notes-dir'], values.version ?? '') : {};
const base = process.env.ADMIN_API_BASE?.trim();
if (!base) throw new Error('ADMIN_API_BASE is required');
const token = await resolveAuthToken(base);
if (!token) throw new Error('CI_OIDC_TOKEN, GitHub Actions OIDC, or CI_RELEASE_TOKEN is required');

const dir = resolve(values.dir);
const artifacts = readdirSync(dir)
  .filter(name => name.endsWith('.json') && name.replace(/\.json$/, '') in TARGETS)
  .map(name => JSON.parse(readFileSync(join(dir, name), 'utf8')));
const body = releaseBody({
  version: values.version ?? '',
  channel: values.channel,
  artifacts,
  notes: values['notes-dir'] ? notes : undefined,
  notesEn: values['notes-en']
});

const response = await fetch(`${base.replace(/\/+$/, '')}/desktop-releases`, {
  method: 'POST',
  headers: {
    'Content-Type': 'application/json',
    Authorization: `Bearer ${token}`
  },
  body: JSON.stringify(body),
  redirect: 'error',
  signal: AbortSignal.timeout(180_000)
});
// Admin API business errors use HTTP 200 plus a business code (04 §3).
const envelope = await response.json().catch(() => null);
if (!response.ok || envelope?.code !== '0000') {
  throw new Error(`register failed: HTTP ${response.status} ${envelope?.code ?? ''}`);
}
console.log(`draft desktop release ${body.version} (${body.channel}) registered as #${envelope.data?.id}`);
