// Build the admin registration payload from the verified GitHub release assets.
// publish-desktop.yml uses this after downloading desktop-v<version> assets: CI runners
// cannot reach api.opennavo.com (Bot Fight Mode), so the payload is sent to the deploy
// receiver, which registers it from inside production.
// Usage: node apps/desktop/scripts/release-body.mjs --dir release-assets --version 0.3.0 \
//   --notes-dir apps/desktop/release-notes --out release-body.json [--cask-out Casks/opennavo.rb]
import { createHash, createPublicKey, verify } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { parseArgs } from 'node:util';
import { githubArtifactUrl, TARGETS, channelOf, describeFile, releaseBody, renderCask } from './release-lib.mjs';
import { loadReleaseNotes } from './release-notes.mjs';

const ED25519_SPKI_PREFIX = Buffer.from('302a300506032b6570032100', 'hex');
const TAURI_SIGNED_UPDATER_ARCHIVE = 'OpenNavo.app.tar.gz';
const UPDATER_ARCHIVES = new Set(['OpenNavo_aarch64.app.tar.gz', 'OpenNavo_x64.app.tar.gz']);

/** Tauri signs the bundle's OpenNavo.app.tar.gz before the release renames it per architecture. */
export function trustedCommentMatchesFile(trustedComment, expectedFile) {
  const files = trustedComment
    .split(/\s+/)
    .map(token => (token.startsWith('file:') ? token.slice('file:'.length) : null))
    .filter(Boolean);
  if (!files.length) return false;
  return files.every(
    name => name === expectedFile || (name === TAURI_SIGNED_UPDATER_ARCHIVE && UPDATER_ARCHIVES.has(expectedFile))
  );
}

function decodeMinisignText(raw) {
  const trimmed = String(raw ?? '').trim();
  if (!trimmed) throw new Error('empty minisign block');
  return trimmed.includes('\n') ? trimmed : Buffer.from(trimmed, 'base64').toString('utf8');
}

/** Cryptographically verify a Tauri minisign signature over downloaded archive bytes. */
export function verifyMinisignArchive(pubkeyRaw, sigRaw, archiveBytes, expectedFile) {
  const pubLines = decodeMinisignText(pubkeyRaw)
    .replaceAll('\r\n', '\n')
    .split('\n')
    .map(line => line.trim())
    .filter(Boolean);
  if (pubLines.length !== 2 || !pubLines[0].startsWith('untrusted comment:')) {
    throw new Error('invalid minisign public key');
  }
  const pubBin = Buffer.from(pubLines[1], 'base64');
  if (pubBin.length !== 42 || pubBin[0] !== 0x45 || pubBin[1] !== 0x64) {
    throw new Error('invalid minisign public key payload');
  }
  const pubKeyId = pubBin.subarray(2, 10);
  const publicKey = createPublicKey({
    key: Buffer.concat([ED25519_SPKI_PREFIX, pubBin.subarray(10, 42)]),
    format: 'der',
    type: 'spki'
  });

  const sigLines = decodeMinisignText(sigRaw)
    .replaceAll('\r\n', '\n')
    .split('\n')
    .map(line => line.trim())
    .filter(Boolean);
  if (
    sigLines.length !== 4 ||
    !sigLines[0].startsWith('untrusted comment:') ||
    !sigLines[2].startsWith('trusted comment:')
  ) {
    throw new Error(`invalid minisign signature for ${expectedFile}`);
  }
  const sigBin = Buffer.from(sigLines[1], 'base64');
  const globalSig = Buffer.from(sigLines[3], 'base64');
  if (sigBin.length !== 74 || globalSig.length !== 64) {
    throw new Error(`invalid minisign signature payload for ${expectedFile}`);
  }
  const alg = sigBin.subarray(0, 2).toString('ascii');
  if (alg !== 'Ed' && alg !== 'ED') {
    throw new Error(`unsupported minisign algorithm for ${expectedFile}`);
  }
  if (!sigBin.subarray(2, 10).equals(pubKeyId)) {
    throw new Error(`minisign key id mismatch for ${expectedFile}`);
  }
  const primarySig = sigBin.subarray(10, 74);
  const trustedComment = sigLines[2].slice('trusted comment:'.length).replace(/^ /, '');
  const globalMessage = Buffer.concat([primarySig, Buffer.from(trustedComment, 'utf8')]);
  if (!verify(null, globalMessage, publicKey, globalSig)) {
    throw new Error(`minisign global signature invalid for ${expectedFile}`);
  }
  const payloadMessage = alg === 'ED' ? createHash('blake2b512').update(archiveBytes).digest() : archiveBytes;
  if (!verify(null, payloadMessage, publicKey, primarySig)) {
    throw new Error(`minisign archive signature mismatch for ${expectedFile}`);
  }
  if (!trustedCommentMatchesFile(trustedComment, expectedFile)) {
    throw new Error(`minisign trusted comment file mismatch for ${expectedFile}`);
  }
}

/** The three artifact rows as they appear in a release body, computed from the downloaded files. */
export function releaseAssets(dir, repository, version, options = {}) {
  const pubkey = options.pubkey ?? '';
  return Object.entries(TARGETS).map(([target, spec]) => {
    const file = spec.file(version);
    const fullPath = join(dir, file);
    const actual = describeFile(fullPath);
    if (actual.bytes <= 0) throw new Error(`empty artifact: ${file}`);
    let signature = null;
    if (target !== 'dmg-universal') {
      signature = readFileSync(join(dir, `${file}.sig`), 'utf8').trim();
      if (!signature) throw new Error(`missing signature: ${file}`);
      if (pubkey) {
        verifyMinisignArchive(pubkey, signature, readFileSync(fullPath), file);
      }
    }
    return {
      target,
      url: githubArtifactUrl(repository, version, file),
      signature,
      bytes: actual.bytes,
      sha256: actual.sha256
    };
  });
}

export function caskFor(body, template, { repository, homepage }) {
  const dmg = body.artifacts.find(item => item.target === 'dmg-universal');
  if (!dmg) throw new Error('release body has no universal DMG');
  return renderCask(template, {
    version: body.version,
    sha256: dmg.sha256,
    downloadUrl: dmg.url,
    repository,
    homepage
  });
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  const { values } = parseArgs({
    options: {
      dir: { type: 'string', default: 'release-assets' },
      version: { type: 'string' },
      repository: { type: 'string', default: process.env.GITHUB_REPOSITORY ?? 'opennavo/OpenNavo' },
      'notes-dir': { type: 'string', default: 'apps/desktop/release-notes' },
      homepage: { type: 'string', default: 'https://opennavo.com/' },
      out: { type: 'string', default: 'release-body.json' },
      'cask-out': { type: 'string' },
      'pubkey-config': { type: 'string' }
    }
  });
  const version = values.version ?? '';
  const repository = values.repository;
  const pubkey = values['pubkey-config']
    ? String(JSON.parse(readFileSync(resolve(values['pubkey-config']), 'utf8'))?.plugins?.updater?.pubkey ?? '').trim()
    : '';
  const artifacts = releaseAssets(resolve(values.dir), repository, version, { pubkey });
  const notes = loadReleaseNotes(values['notes-dir'], version);
  const body = releaseBody({ version, channel: channelOf(version), artifacts, notes });
  const out = resolve(values.out);
  mkdirSync(dirname(out), { recursive: true });
  writeFileSync(out, JSON.stringify(body));
  if (values['cask-out']) {
    const template = readFileSync(
      fileURLToPath(new URL('../packaging/homebrew/opennavo.rb.tmpl', import.meta.url)),
      'utf8'
    );
    const cask = caskFor(body, template, { repository, homepage: values.homepage });
    const caskOut = resolve(values['cask-out']);
    mkdirSync(dirname(caskOut), { recursive: true });
    writeFileSync(caskOut, cask);
  }
  console.log(`wrote ${out} for ${version}`);
}
