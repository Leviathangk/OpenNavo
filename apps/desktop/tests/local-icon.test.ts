import { disposePinia } from 'pinia';
import { flushPromises, mount } from '@vue/test-utils';
import { defineComponent, h } from 'vue';
import { expect, it, vi } from 'vitest';
import { commands, unwrap } from '@/ipc/client';
import type { CategoryReport, MonitorTrendPoint, NetworkConnection } from '@/ipc/bindings';
import CleanupCategoryCard from '@/components/cleanup/CleanupCategoryCard.vue';
import MonitorConnectionsTab from '@/components/monitor/MonitorConnectionsTab.vue';
import MonitorHistoryTab from '@/components/monitor/MonitorHistoryTab.vue';
import DependencyRow from '@/components/package/DependencyRow.vue';
import TrayMonitorPage from '@/pages/TrayMonitorPage.vue';
import { usePackageIdentity } from '@/composables/usePackageIdentity';
import { useLocalAppsStore } from '@/stores/localApps';
import { useMonitorStore } from '@/stores/monitor';
import { useNamesStore } from '@/stores/names';
import { setup } from './helpers';
import { i18n } from '@/i18n';

vi.mock('@tauri-apps/api/core', async importOriginal => ({
  ...(await importOriginal<typeof import('@tauri-apps/api/core')>()),
  isTauri: () => true,
  convertFileSrc: (path: string) => `asset://${path}`
}));

it('Installed apps prefer normalized native icons and keep catalog names; catalog icons remain a fallback', async () => {
  const context = await setup('/installed');
  try {
    const sample = (await unwrap(commands.localAppsList()))[0]!;
    useNamesStore().entries['cask/visual-studio-code'] = {
      name: 'Visual Studio Code',
      sourceLocale: 'en-US',
      displayName: {},
      iconUrl: 'https://cdn.test/catalog-icon.png',
      accentColor: null
    };
    let identity!: ReturnType<typeof usePackageIdentity>;
    const wrapper = mount(
      defineComponent({
        setup() {
          identity = usePackageIdentity();
          return () => h('div');
        }
      }),
      { global: { plugins: [context.pinia, i18n] } }
    );
    const app = {
      ...sample,
      cask: 'visual-studio-code',
      catalogToken: 'visual-studio-code',
      iconPath: '/icons/native-normalized-v1.png'
    };
    expect(identity.localApp(app).icon.src).toBe('asset:///icons/native-normalized-v1.png');
    expect(identity.localApp(app).name).toBe('Visual Studio Code');
    expect(identity.localApp({ ...app, iconPath: null }).icon.src).toBe('https://cdn.test/catalog-icon.png');
    expect(identity.localApp({ ...sample, cask: null, catalogToken: null, iconPath: null }).icon.src).toBeNull();

    // Cask identity falls back to local extracted app icon when catalog iconUrl is missing.
    useLocalAppsStore().items = [
      {
        ...sample,
        cask: 'joplin',
        catalogToken: 'joplin',
        iconPath: '/icons/joplin-normalized-v1.png'
      }
    ];
    expect(identity.icon('cask', 'joplin', 'Joplin').src).toBe('asset:///icons/joplin-normalized-v1.png');
    wrapper.unmount();
  } finally {
    disposePinia(context.pinia);
  }
});

it('MonitorConnectionsTab renders real icons in flat and grouped views and falls back for CLI binaries', async () => {
  const context = await setup('/monitor');
  try {
    const sample = (await unwrap(commands.localAppsList()))[0]!;
    useLocalAppsStore().items = [
      {
        ...sample,
        bundleId: 'com.tencent.xinWeChat',
        iconPath: '/icons/wechat-local-normalized-v1.png'
      }
    ];
    const store = useMonitorStore();
    const conns: NetworkConnection[] = [
      {
        pid: 1588,
        processName: 'Joplin',
        bundleId: 'net.cozic.joplin-desktop',
        iconPath: '/icons/joplin-normalized-v1.png',
        kind: 'app',
        protocol: 'tcp',
        ipv6: true,
        localAddr: '::1',
        localPort: 2658,
        remoteAddr: null,
        remotePort: null,
        state: 'listen'
      },
      {
        pid: 1971,
        processName: '微信',
        bundleId: 'com.tencent.xinWeChat',
        iconPath: null,
        kind: 'app',
        protocol: 'tcp',
        ipv6: false,
        localAddr: '0.0.0.0',
        localPort: 8011,
        remoteAddr: null,
        remotePort: null,
        state: 'listen'
      },
      {
        pid: 863,
        processName: 'redis-server',
        bundleId: null,
        iconPath: null,
        kind: 'background',
        protocol: 'tcp',
        ipv6: false,
        localAddr: '127.0.0.1',
        localPort: 6379,
        remoteAddr: null,
        remotePort: null,
        state: 'listen'
      }
    ];
    store.connections = conns;

    const wrapper = mount(MonitorConnectionsTab, {
      props: { viewMode: 'flat', search: '', hideSystem: false, paused: true },
      global: { plugins: [context.pinia, i18n] }
    });
    await flushPromises();

    const flatImgs = wrapper.findAll('tbody img').map(el => el.attributes('src'));
    expect(flatImgs).toEqual([
      'asset:///icons/joplin-normalized-v1.png',
      'asset:///icons/wechat-local-normalized-v1.png'
    ]);

    await wrapper.setProps({ viewMode: 'app' });
    await flushPromises();
    const groupedImgs = wrapper.findAll('tbody img').map(el => el.attributes('src'));
    expect(groupedImgs).toEqual([
      'asset:///icons/joplin-normalized-v1.png',
      'asset:///icons/joplin-normalized-v1.png',
      'asset:///icons/wechat-local-normalized-v1.png',
      'asset:///icons/wechat-local-normalized-v1.png'
    ]);
    wrapper.unmount();
  } finally {
    disposePinia(context.pinia);
  }
});

it('MonitorHistoryTab renders process icons in both moment and range modes', async () => {
  const context = await setup('/monitor');
  try {
    const store = useMonitorStore();
    const now = Math.floor(Date.now() / 5000) * 5000;
    const points: MonitorTrendPoint[] = [
      {
        at: now - 5000,
        cpu: 0.25,
        gpu: 0.1,
        memory: 0.5,
        diskRead: 0,
        diskWrite: 0,
        netDown: 0,
        netUp: 0,
        temperature: 50,
        fanRpm: 1500,
        battery: 0.8,
        topProcesses: [
          {
            pid: 1588,
            name: 'Joplin',
            bundleId: 'net.cozic.joplin-desktop',
            iconPath: null,
            kind: 'app',
            count: 2,
            cpu: 0.12,
            memoryBytes: 300_000_000,
            diskBytesPerSec: 0,
            netBytesPerSec: 0
          }
        ]
      },
      {
        at: now,
        cpu: 0.3,
        gpu: 0.1,
        memory: 0.5,
        diskRead: 0,
        diskWrite: 0,
        netDown: 0,
        netUp: 0,
        temperature: 52,
        fanRpm: 1600,
        battery: 0.8,
        topProcesses: [
          {
            pid: 1588,
            name: 'Joplin',
            bundleId: 'net.cozic.joplin-desktop',
            iconPath: '/icons/joplin-normalized-v1.png',
            kind: 'app',
            count: 2,
            cpu: 0.18,
            memoryBytes: 320_000_000,
            diskBytesPerSec: 0,
            netBytesPerSec: 0
          }
        ]
      }
    ];
    vi.spyOn(store, 'loadTrend').mockImplementation(async () => {
      store.trend = points;
    });
    store.trend = points;

    const wrapper = mount(MonitorHistoryTab, {
      props: { mode: 'moment' },
      global: { plugins: [context.pinia, i18n] }
    });
    await flushPromises();
    expect(wrapper.find('tbody img').attributes('src')).toBe('asset:///icons/joplin-normalized-v1.png');

    await wrapper.setProps({ mode: 'range' });
    await flushPromises();
    expect(wrapper.find('tbody img').attributes('src')).toBe('asset:///icons/joplin-normalized-v1.png');
    wrapper.unmount();
  } finally {
    disposePinia(context.pinia);
  }
});

it('TrayMonitorPage 2x2 overview renders process icons from iconPath', async () => {
  const context = await setup('/tray-monitor?module=cpu');
  try {
    const wrapper = mount(TrayMonitorPage, {
      global: { plugins: [context.pinia, context.router, i18n] }
    });
    const store = useMonitorStore();
    await vi.waitFor(() => expect(store.sample).not.toBeNull());
    const radios = wrapper.findAll('[data-testid="monitor-popover-mode"] [role="radio"]');
    await radios[1]!.trigger('click');
    await vi.waitFor(() => expect(wrapper.find('[data-testid="monitor-popover-overview"]').exists()).toBe(true));
    await flushPromises();
    const current = store.sample!;
    store.applySample({
      ...current,
      at: current.at + 1000,
      processGroups: [
        {
          pid: 1204,
          ppid: 1,
          name: 'Google Chrome',
          bundleId: 'com.google.Chrome',
          iconPath: '/icons/chrome-normalized-v1.png',
          executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
          startedAt: null,
          groupKey: 'app:/Applications/Google Chrome.app',
          cpu: 0.25,
          memoryBytes: 800_000_000,
          diskReadBytesPerSec: null,
          diskWriteBytesPerSec: null,
          netDownBytesPerSec: null,
          netUpBytesPerSec: null,
          kind: 'app',
          quittable: true,
          count: 3,
          isSelf: false
        }
      ],
      available: null
    });
    await flushPromises();
    expect(wrapper.find('img').attributes('src')).toBe('asset:///icons/chrome-normalized-v1.png');
    wrapper.unmount();
  } finally {
    disposePinia(context.pinia);
  }
});

it('DependencyRow and CleanupCategoryCard resolve real icons for casks and bundleId-matched apps', async () => {
  const context = await setup('/installed');
  try {
    const sample = (await unwrap(commands.localAppsList()))[0]!;
    useLocalAppsStore().items = [
      {
        ...sample,
        id: 'app-wechat',
        bundleId: 'com.tencent.xinWeChat',
        cask: 'wechat',
        catalogToken: 'wechat',
        iconPath: '/icons/wechat-normalized-v1.png'
      }
    ];

    const depWrapper = mount(DependencyRow, {
      props: {
        node: {
          kind: 'cask',
          token: 'wechat',
          name: 'WeChat',
          version: '4.0',
          summary: 'Messaging',
          type: 'cask',
          children: []
        }
      },
      global: { plugins: [context.pinia, context.router, i18n] }
    });
    expect(depWrapper.find('img').attributes('src')).toBe('asset:///icons/wechat-normalized-v1.png');
    depWrapper.unmount();

    const category: CategoryReport = {
      key: 'app_caches',
      risk: 'rebuildable',
      bytes: 1024,
      complete: true,
      history: null,
      skipped: [],
      groups: [
        {
          id: 'grp-wechat',
          title: 'WeChat',
          subtitle: null,
          appId: null,
          bundleId: 'com.tencent.xinWeChat',
          items: [
            {
              id: 'item-1',
              path: '/Users/test/Library/Caches/com.tencent.xinWeChat',
              kind: 'dir',
              command: null,
              sizeBytes: 1024,
              sizeComplete: true,
              keptOpenFiles: 0,
              keptOpenBytes: 0,
              modifiedAt: null,
              reason: 'cache_dir',
              restore: 'auto',
              selected: true,
              deleteMode: 'trash',
              needsAdmin: false,
              note: null
            }
          ]
        }
      ]
    };
    const cleanupWrapper = mount(CleanupCategoryCard, {
      props: { category },
      global: { plugins: [context.pinia, i18n] }
    });
    await cleanupWrapper.find('button[aria-expanded]').trigger('click');
    await flushPromises();
    expect(cleanupWrapper.find('img').attributes('src')).toBe('asset:///icons/wechat-normalized-v1.png');
    cleanupWrapper.unmount();
  } finally {
    disposePinia(context.pinia);
  }
});
