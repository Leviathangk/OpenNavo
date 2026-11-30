import { readFileSync } from 'node:fs';
import { flushPromises, mount } from '@vue/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { OnKeyValueList, OnVersionEntry } from '@opennavo/ui';
import type { ReleaseEntry } from '@opennavo/api';
import {
  EXTERNAL_LINK_REJECTED,
  EXTERNAL_PROTOCOLS,
  externalLinkRejectionCount,
  isAllowedExternalUrl,
  isPublicHttpUrl,
  openExternal,
  startExternalLinks
} from '@/utils/external';

const { isTauri, openUrl } = vi.hoisted(() => ({ isTauri: vi.fn(), openUrl: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ isTauri }));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl }));

const homepage = 'https://code.visualstudio.com/';
const sourceUrl = 'https://code.visualstudio.com/updates/v1_95';
const entry: ReleaseEntry = {
  id: 1,
  version: '1.95.0',
  title: null,
  publishedAt: null,
  brewCommittedAt: null,
  source: 'webpage',
  sourceUrl,
  isLatest: true,
  isPrerelease: false,
  hasNotes: false,
  summary: null,
  sections: [],
  bodyMarkdown: null,
  translation: { status: 'none' }
};

let stop = () => {};
const unmounts: (() => void)[] = [];
beforeEach(() => {
  isTauri.mockReturnValue(true);
  openUrl.mockResolvedValue(undefined);
});
afterEach(() => {
  stop();
  unmounts.splice(0).forEach(unmount => unmount());
  document.body.innerHTML = '';
  vi.clearAllMocks();
});

function mountLinks(onOpenSource?: (event: MouseEvent) => void) {
  const facts = mount(OnKeyValueList, {
    props: { items: [{ key: 'homepage', label: 'Homepage', value: 'Visual Studio Code', href: homepage }] },
    attachTo: document.body
  });
  const version = mount(OnVersionEntry, { props: { entry, onOpenSource }, attachTo: document.body });
  unmounts.push(
    () => facts.unmount(),
    () => version.unmount()
  );
  return { facts, version };
}

function preventedByApp(element: Element, event: MouseEvent) {
  let prevented = false;
  document.addEventListener(
    event.type,
    value => {
      prevented = value.defaultPrevented;
      // Cancel after the app listener has run, so jsdom does not attempt navigation.
      value.preventDefault();
    },
    { once: true }
  );
  element.dispatchEvent(event);
  return prevented;
}

describe('External URL policy', () => {
  it.each([
    'https://example.com/',
    'http://example.com/plain',
    'https://8.8.8.8/',
    'http://[2606:4700:4700::1111]/',
    'https://example.com./'
  ])('allows public web URL %s', url => {
    expect(isPublicHttpUrl(url)).toBe(true);
    expect(isAllowedExternalUrl(url)).toBe(true);
  });

  it.each([
    'http://localhost/',
    'http://localhost./',
    'http://api.localhost/',
    'http://127.0.0.1/',
    'http://127.1.2.3/',
    'http://0.0.0.0/',
    'http://10.0.0.1/',
    'http://172.16.0.1/',
    'http://172.31.255.255/',
    'http://192.168.1.1/',
    'http://169.254.169.254/',
    'http://[::1]/',
    'http://[::]/',
    'http://[fc00::1]/',
    'http://[fd12:3456::1]/',
    'http://[fe80::1]/',
    'http://[::ffff:127.0.0.1]/',
    'http://[::ffff:192.168.0.1]/',
    'http://127.0.0.1./',
    'http://10.0.0.1../',
    'http:///path',
    'http://.',
    'http://2130706433/',
    'http://0177.0.0.1/',
    'http://printer.local/',
    'http://svc.internal/',
    'https://user:pass@example.com/',
    'https://user@example.com/',
    'https://:pass@example.com/',
    'mailto:hello@example.test',
    'javascript:alert(1)',
    'file:///etc/passwd',
    'not a url'
  ])('rejects %s', url => {
    expect(isPublicHttpUrl(url)).toBe(false);
    expect(isAllowedExternalUrl(url)).toBe(false);
  });

  it('allows system-settings links only for callers that opt in', () => {
    const settings = 'x-apple.systempreferences:com.apple.preference.security';
    expect(isAllowedExternalUrl(settings)).toBe(false);
    expect(isAllowedExternalUrl(settings, false, true)).toBe(true);
    expect(isAllowedExternalUrl('x-apple.systempreferences:', false, true)).toBe(false);
    expect(isPublicHttpUrl(settings)).toBe(false);
  });

  it('rejects a system-settings URL coming from page or catalog content', async () => {
    // The same scheme that a security panel may open by construction is content everywhere else.
    await expect(
      openExternal('x-apple.systempreferences:com.apple.preference.security', { allowLocal: true })
    ).rejects.toThrow('external_url_rejected');
    await expect(openExternal('x-apple.systempreferences:com.apple.Network-Settings.extension')).rejects.toThrow(
      'external_url_rejected'
    );
    expect(openUrl).not.toHaveBeenCalled();
  });

  it('allows loopback only for trusted local development links', () => {
    expect(isAllowedExternalUrl('http://localhost:3000/')).toBe(false);
    expect(isAllowedExternalUrl('http://localhost:3000/', true)).toBe(true);
    expect(isAllowedExternalUrl('http://127.0.0.1:3000/', true)).toBe(true);
    expect(isAllowedExternalUrl('http://192.168.1.1/', true)).toBe(false);
    expect(isAllowedExternalUrl('http://printer.local/', true)).toBe(false);
    expect(isPublicHttpUrl('http://localhost:3000/')).toBe(false);
  });

  it('refuses to hand a rejected URL to the opener and counts it', async () => {
    const rejected: string[] = [];
    const listener = (event: Event) => rejected.push((event as CustomEvent<{ url: string }>).detail.url);
    window.addEventListener(EXTERNAL_LINK_REJECTED, listener);
    const before = externalLinkRejectionCount();
    await expect(openExternal('http://127.0.0.1:8080/admin')).rejects.toThrow('external_url_rejected');
    await expect(openExternal('https://user:pass@example.com/')).rejects.toThrow('external_url_rejected');
    window.removeEventListener(EXTERNAL_LINK_REJECTED, listener);
    expect(openUrl).not.toHaveBeenCalled();
    expect(externalLinkRejectionCount()).toBe(before + 2);
    expect(rejected).toEqual(['http://127.0.0.1:8080/admin', 'https://user:pass@example.com/']);
  });

  it('blocks and reports delegated clicks on private hosts', () => {
    stop = startExternalLinks();
    const before = externalLinkRejectionCount();
    const link = document.createElement('a');
    link.href = 'http://192.168.1.10/router';
    link.target = '_blank';
    document.body.append(link);
    const click = new MouseEvent('click', { bubbles: true, cancelable: true, button: 0 });
    expect(preventedByApp(link, click)).toBe(true);
    expect(openUrl).not.toHaveBeenCalled();
    expect(externalLinkRejectionCount()).toBe(before + 1);
  });
});

describe('Shared UI external links in the desktop app', () => {
  it('installs delegated handling during desktop startup', () => {
    const source = readFileSync('src/main.ts', 'utf8');
    const cleanups = source.indexOf('const navigationCleanups');
    expect(cleanups).toBeGreaterThan(-1);
    expect(source.slice(cleanups, source.indexOf('];', cleanups))).toContain('startExternalLinks()');
    expect(cleanups).toBeLessThan(source.indexOf("app.mount('#app')"));
    expect(source).toContain('for (const cleanup of navigationCleanups) cleanup()');
  });

  it.each([
    ['click', 0, {}],
    ['click', 0, { metaKey: true }],
    ['click', 0, { ctrlKey: true }],
    ['auxclick', 1, {}]
  ] as const)(
    'opens homepage and release-source links via the opener for %s button %s %j',
    async (type, button, keys) => {
      const { facts, version } = mountLinks();
      stop = startExternalLinks();
      for (const [element, href] of [
        [facts.get('a span').element, homepage],
        [version.get('a').element, sourceUrl]
      ] as const) {
        const click = new MouseEvent(type, { bubbles: true, cancelable: true, button, ...keys });
        element.dispatchEvent(click);
        expect(click.defaultPrevented).toBe(true);
        await flushPromises();
        expect(openUrl).toHaveBeenLastCalledWith(href);
      }
      expect(openUrl).toHaveBeenCalledTimes(2);
    }
  );

  it('opens http links through the scoped opener', async () => {
    stop = startExternalLinks();
    const link = document.createElement('a');
    link.href = 'http://example.test/plain';
    link.target = '_blank';
    document.body.append(link);
    const click = new MouseEvent('click', { bubbles: true, cancelable: true, button: 0 });
    expect(preventedByApp(link, click)).toBe(true);
    await flushPromises();
    expect(openUrl).toHaveBeenCalledExactlyOnceWith('http://example.test/plain');
  });

  it('opener capability matches the delegated scheme filter', () => {
    type CapabilityPermission = { identifier: string; allow?: { url: string }[] };
    const capability = JSON.parse(readFileSync('src-tauri/capabilities/main.json', 'utf8')) as {
      permissions: (string | CapabilityPermission)[];
    };
    const opener = capability.permissions.find(
      (permission): permission is CapabilityPermission & { allow: { url: string }[] } =>
        typeof permission !== 'string' && permission.identifier === 'opener:allow-open-url'
    );
    expect(opener).toBeDefined();
    const schemes = new Set((opener?.allow ?? []).map(item => item.url.slice(0, item.url.indexOf(':') + 1)));
    expect([...schemes].sort()).toEqual([...EXTERNAL_PROTOCOLS].sort());
  });

  it('the main window can open user attachments from scoped locations', () => {
    type CapabilityPermission = { identifier: string; allow?: { url?: string; path?: string }[] };
    const capability = (file: string) =>
      JSON.parse(readFileSync(`src-tauri/capabilities/${file}`, 'utf8')) as {
        permissions: (string | CapabilityPermission)[];
      };
    const opener = (file: string, identifier: string) =>
      capability(file).permissions.find(
        (permission): permission is CapabilityPermission =>
          typeof permission !== 'string' && permission.identifier === identifier
      );

    expect(opener('main.json', 'opener:allow-open-path')?.allow).toEqual(
      expect.arrayContaining([{ path: '$HOME/**' }, { path: '$TEMP/**' }])
    );
  });

  it('respects an existing source-link handler without opening the URL twice', async () => {
    const { version } = mountLinks(event => {
      event.preventDefault();
      void openUrl((event.currentTarget as HTMLAnchorElement).href);
    });
    stop = startExternalLinks();
    await version.get('a').trigger('click');
    await flushPromises();
    expect(openUrl).toHaveBeenCalledExactlyOnceWith(sourceUrl);
  });

  it('leaves shared-component links as ordinary anchors in browser mode', () => {
    isTauri.mockReturnValue(false);
    const { facts, version } = mountLinks();
    stop = startExternalLinks();
    for (const wrapper of [facts, version]) {
      const link = wrapper.get('a');
      expect(link.attributes('target')).toBe('_blank');
      const click = new MouseEvent('click', { bubbles: true, cancelable: true });
      expect(preventedByApp(link.element, click)).toBe(false);
    }
    expect(openUrl).not.toHaveBeenCalled();
  });

  it('ignores internal navigation, unsupported schemes and right clicks, and removes its listeners', async () => {
    stop = startExternalLinks();
    const link = document.createElement('a');
    document.body.append(link);
    for (const [href, target, button] of [
      ['https://tauri.localhost/#/discover', '_self', 0],
      ['mailto:hello@example.test', '_blank', 0],
      [homepage, '_blank', 2]
    ] as const) {
      link.href = href;
      link.target = target;
      const click = new MouseEvent(button === 2 ? 'auxclick' : 'click', {
        bubbles: true,
        cancelable: true,
        button
      });
      expect(preventedByApp(link, click)).toBe(false);
    }
    stop();
    link.href = homepage;
    link.target = '_blank';
    for (const [type, button] of [
      ['click', 0],
      ['auxclick', 1]
    ] as const) {
      const click = new MouseEvent(type, { bubbles: true, cancelable: true, button });
      expect(preventedByApp(link, click)).toBe(false);
    }
    await flushPromises();
    expect(openUrl).not.toHaveBeenCalled();
  });
});
