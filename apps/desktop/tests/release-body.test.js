// @vitest-environment node
import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { caskFor, releaseAssets } from '../scripts/release-body.mjs';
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
