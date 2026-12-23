// @vitest-environment node
import { createHash, generateKeyPairSync, sign } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { caskFor, releaseAssets, trustedCommentMatchesFile, verifyMinisignArchive } from '../scripts/release-body.mjs';
import { TARGETS, githubArtifactUrl } from '../scripts/release-lib.mjs';

const repository = 'acme/opennavo';
const version = '0.3.0';

function assetsDir() {
  const dir = mkdtempSync(join(tmpdir(), 'opennavo-release-assets-'));
  for (const [target, spec] of Object.entries(TARGETS)) {
    const file = spec.file(version);
    writeFileSync(join(dir, file), `${target}-content`);
    if (target !== 'dmg-universal') writeFileSync(join(dir, `${file}.sig`), `signature-${target}\n`);
  }
  return dir;
}

describe('Minisign verification of released updater archives', () => {
  const payload = Buffer.from('signed updater archive bytes');
  const { publicKey, privateKey } = generateKeyPairSync('ed25519');
  const publicDer = publicKey.export({ type: 'spki', format: 'der' });
  const keyId = Buffer.from([1, 2, 3, 4, 5, 6, 7, 8]);
  const pubkey = Buffer.from(
    'untrusted comment: minisign public key: test\n' +
      Buffer.concat([Buffer.from('Ed'), keyId, publicDer.subarray(-32)]).toString('base64') +
      '\n'
  ).toString('base64');

  function signatureFor(comment) {
    const digest = createHash('blake2b512').update(payload).digest();
    const primary = sign(null, digest, privateKey);
    const sigBin = Buffer.concat([Buffer.from('ED'), keyId, primary]);
    const trusted = comment;
    const global = sign(null, Buffer.concat([primary, Buffer.from(trusted)]), privateKey);
    return Buffer.from(
      [
        'untrusted comment: signature from test key',
        sigBin.toString('base64'),
        'trusted comment: ' + trusted,
        global.toString('base64')
      ].join('\n') + '\n'
    ).toString('base64');
  }

  it('accepts the canonical Tauri archive name for both updater targets only', () => {
    expect(trustedCommentMatchesFile('timestamp:1\tfile:OpenNavo.app.tar.gz', 'OpenNavo_aarch64.app.tar.gz')).toBe(
      true
    );
    expect(trustedCommentMatchesFile('timestamp:1\tfile:OpenNavo.app.tar.gz', 'OpenNavo_x64.app.tar.gz')).toBe(true);
    expect(trustedCommentMatchesFile('timestamp:1\tfile:OpenNavo_x64.app.tar.gz', 'OpenNavo_aarch64.app.tar.gz')).toBe(
      false
    );
    expect(trustedCommentMatchesFile('timestamp:1', 'OpenNavo_aarch64.app.tar.gz')).toBe(false);
  });

  it('verifies real Tauri signatures and rejects wrong file labels or bytes', () => {
    const canonical = signatureFor('timestamp:1798042473\tfile:OpenNavo.app.tar.gz\tversion:0.1.46');
    expect(() => verifyMinisignArchive(pubkey, canonical, payload, 'OpenNavo_aarch64.app.tar.gz')).not.toThrow();
    expect(() => verifyMinisignArchive(pubkey, canonical, payload, 'OpenNavo_x64.app.tar.gz')).not.toThrow();
    expect(() => verifyMinisignArchive(pubkey, canonical, Buffer.from('tampered'), 'OpenNavo_x64.app.tar.gz')).toThrow(
      'archive signature mismatch'
    );
    const archSpecific = signatureFor('timestamp:1\tfile:OpenNavo_x64.app.tar.gz\tversion:0.1.46');
    expect(() => verifyMinisignArchive(pubkey, archSpecific, payload, 'OpenNavo_aarch64.app.tar.gz')).toThrow(
      'trusted comment file mismatch'
    );
  });
});

describe('Registration body from released assets', () => {
  it('Describes each target from the downloaded files with GitHub URLs', () => {
    const dir = assetsDir();
    try {
      const rows = releaseAssets(dir, repository, version);
      expect(rows.map(row => row.target).sort()).toEqual(Object.keys(TARGETS).sort());
      for (const row of rows) {
        const file = TARGETS[row.target].file(version);
        expect(row.url).toBe(githubArtifactUrl(repository, version, file));
        expect(row.bytes).toBe(Buffer.byteLength(`${row.target}-content`));
        expect(row.sha256).toBe(createHash('sha256').update(`${row.target}-content`).digest('hex'));
        if (row.target === 'dmg-universal') expect(row.signature).toBeNull();
        else expect(row.signature).toBe(`signature-${row.target}`);
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it('Refuses an unsigned updater archive', () => {
    const dir = assetsDir();
    try {
      rmSync(join(dir, 'OpenNavo_aarch64.app.tar.gz.sig'));
      expect(() => releaseAssets(dir, repository, version)).toThrow('ENOENT');
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it('Renders the cask from the body without re-reading a manifest', () => {
    const dir = assetsDir();
    try {
      const rows = releaseAssets(dir, repository, version);
      const dmg = rows.find(row => row.target === 'dmg-universal');
      const template = readFileSync(new URL('../packaging/homebrew/opennavo.rb.tmpl', import.meta.url), 'utf8');
      const cask = caskFor({ version, artifacts: rows }, template, { repository, homepage: 'https://example.test/' });
      expect(cask).toContain(`version "${version}"`);
      expect(cask).toContain(`sha256 "${dmg.sha256}"`);
      expect(cask).toContain(`desktop-v#{version}/OpenNavo_#{version}_universal.dmg`);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
