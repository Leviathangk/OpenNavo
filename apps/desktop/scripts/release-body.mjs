// Build the admin registration payload from the verified GitHub release assets.
// publish-desktop.yml uses this after downloading desktop-v<version> assets: CI runners
// cannot reach api.opennavo.com (Bot Fight Mode), so the payload is sent to the deploy
// receiver, which registers it from inside production.
// Usage: node apps/desktop/scripts/release-body.mjs --dir release-assets --version 0.3.0 \
//   --notes-dir apps/desktop/release-notes --out release-body.json [--cask-out Casks/opennavo.rb]
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { parseArgs } from 'node:util';
import { githubArtifactUrl, TARGETS, channelOf, describeFile, releaseBody, renderCask } from './release-lib.mjs';
import { loadReleaseNotes } from './release-notes.mjs';

/** The three artifact rows as they appear in a release body, computed from the downloaded files. */
export function releaseAssets(dir, repository, version) {
  return Object.entries(TARGETS).map(([target, spec]) => {
    const file = spec.file(version);
    const actual = describeFile(join(dir, file));
    if (actual.bytes <= 0) throw new Error(`empty artifact: ${file}`);
    let signature = null;
    if (target !== 'dmg-universal') {
      signature = readFileSync(join(dir, `${file}.sig`), 'utf8').trim();
      if (!signature) throw new Error(`missing signature: ${file}`);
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
      'cask-out': { type: 'string' }
    }
  });
  const version = values.version ?? '';
  const repository = values.repository;
  const artifacts = releaseAssets(resolve(values.dir), repository, version);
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
