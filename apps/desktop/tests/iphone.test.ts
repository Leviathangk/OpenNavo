import { flushPromises, mount } from '@vue/test-utils';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { createRouter, createMemoryHistory } from 'vue-router';
import { i18n } from '@/i18n';
import IphonePage from '@/pages/IphonePage.vue';
import IphoneSettings from '@/components/settings/IphoneSettings.vue';
import { startLocalState, useIphoneStore, usePermissionsStore, useSettingsStore } from '@/stores';
import { commands } from '@/ipc/client';
import { useToasts } from '@/composables/useToasts';
import { mockMatchMedia, setup } from './helpers';

beforeAll(() => {
  mockMatchMedia(() => true);
});

afterEach(() => {
  document.body.innerHTML = '';
  useToasts().clear();
  vi.restoreAllMocks();
});

async function mountIphonePage(path = '/iphone/overview', mock = '') {
  window.history.replaceState(null, '', mock ? `/?mock=${mock}` : '/');
  const ctx = await setup('/discover', { brew: true, tickMs: 5 });
  const router = createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/iphone/:tab?', name: 'iphone', component: IphonePage, meta: { nav: 'iphone' } },
      { path: '/settings/:section?', name: 'settings', component: IphoneSettings, meta: { nav: 'settings' } }
    ]
  });
  await router.push(path);
  await router.isReady();
  await startLocalState();
  const store = useIphoneStore();
  await store.refreshDevices();
  const wrapper = mount(IphonePage, {
    attachTo: document.body,
    global: { plugins: [ctx.pinia, router, i18n] }
  });
  await flushPromises();
  return { wrapper, store, router, pinia: ctx.pinia };
}

describe('iPhone Manager', () => {
  it('renders overview metrics, records battery reading, shows neutral STIX2 badge, and flags USB 2.0 slow cables', async () => {
    const { wrapper, store } = await mountIphonePage('/iphone/overview', 'iphone-usb2');
    expect(wrapper.text()).toContain('iPhone 16 Pro');
    expect(wrapper.text()).toContain('95.8%');
    expect(wrapper.text()).toContain('USB 2.0');
    expect(wrapper.text()).toContain('未匹配 · 不代表绝对安全');

    const beforePoints = store.overview!.batteryHistory.length;
    const recordBtn = wrapper.findAll('button').find(b => b.text().includes('记录今日读数'));
    expect(recordBtn).toBeDefined();
    await recordBtn!.trigger('click');
    await flushPromises();
    expect(store.overview!.batteryHistory.length).toBe(beforePoints + 1);
    wrapper.unmount();
  });

  it('enforces audited cleanup safety invariants: only logs default-checked, bloated apps have no checkbox, and System Data wizard opens', async () => {
    const { wrapper, store } = await mountIphonePage('/iphone/cleanup');
    expect(wrapper.text()).toContain('已检测到开启 iCloud 照片');
    expect(wrapper.text()).toContain('系统崩溃与诊断日志');
    expect(wrapper.text()).toContain('缓存膨胀应用（只读指引）');

    const checkboxes = wrapper.findAll('input[type="checkbox"]');
    // Only 3 categories have checkboxes (logs, sandbox, media); bloated guide must have NO checkbox.
    expect(checkboxes).toHaveLength(3);
    expect((checkboxes[0]!.element as HTMLInputElement).checked).toBe(true);
    expect((checkboxes[1]!.element as HTMLInputElement).checked).toBe(false);
    expect((checkboxes[2]!.element as HTMLInputElement).checked).toBe(false);

    // Open System Data high-risk 5-step wizard
    const wizardBtn = wrapper.findAll('button').find(b => b.text().includes('查看 5 步安全向导'));
    expect(wizardBtn).toBeDefined();
    await wizardBtn!.trigger('click');
    await flushPromises();
    expect(document.body.textContent).toContain('缩减“系统数据”高风险 5 步向导');
    expect(document.body.textContent).toContain('需在 iPhone 上手动操作');

    // Execute default-checked logs archive directly through store & verify it reports archivedBytes (not device releasedBytes)
    const res = await store.runCleanup(['logs']);
    expect(res?.releasedBytes).toBe(0);
    expect(res?.archivedBytes).toBeGreaterThan(0);
    expect(store.protocolLog.length).toBeGreaterThan(0);
    wrapper.unmount();
  });

  it('explores encrypted backups, verifies integrity (SHA-1), and extracts a domain read-only', async () => {
    const { wrapper, store } = await mountIphonePage('/iphone/backups');
    expect(wrapper.text()).toContain('Samsung_T7');
    expect(wrapper.text()).toContain('HomeDomain');

    const verifyBtn = wrapper.findAll('button').find(b => b.text().includes('完整性校验'));
    expect(verifyBtn).toBeDefined();
    await verifyBtn!.trigger('click');
    await flushPromises();
    expect(store.lastVerify?.ok).toBe(true);
    expect(store.lastVerify?.level).toBe('digest_verified');

    const extractBtn = wrapper.findAll('button').find(b => b.text().includes('只读提取'));
    expect(extractBtn).toBeDefined();
    await extractBtn!.trigger('click');
    await flushPromises();
    expect(store.protocolLog.some(ev => ev.op === 'backup_extract')).toBe(true);
    wrapper.unmount();
  });

  it('guards 0KB iCloud-only photos from selection and archives new photos incrementally', async () => {
    const { wrapper, store } = await mountIphonePage('/iphone/photos');
    expect(wrapper.text()).toContain('已开启 iCloud 照片');
    expect(wrapper.text()).toContain('0 KB（仅云端）');

    const disabledBoxes = wrapper.findAll('input[type="checkbox"]:disabled');
    expect(disabledBoxes.length).toBeGreaterThanOrEqual(1);

    const archiveBtn = wrapper.findAll('button').find(b => b.text().includes('一键增量归档全部新项'));
    expect(archiveBtn).toBeDefined();
    await archiveBtn!.trigger('click');
    await flushPromises();
    expect(store.lastPhotoExport?.exportedCount).toBeGreaterThan(0);
    expect(store.lastPhotoExport?.skippedIcloudOnly).toBe(1);
    wrapper.unmount();
  });

  it('marks messages as read-only backup snapshot data and opens honest PDF preview modal', async () => {
    const { wrapper, store } = await mountIphonePage('/iphone/messages');
    expect(wrapper.text()).toContain('本地备份快照');
    expect(wrapper.text()).toContain('Alice Lin');

    const pdfBtn = wrapper.findAll('button').find(b => b.text().includes('气泡 PDF'));
    expect(pdfBtn).toBeDefined();
    await pdfBtn!.trigger('click');
    await flushPromises();
    expect(document.body.textContent).toContain('不构成司法鉴定背书');

    const confirmPdf = [...document.body.querySelectorAll('button')].find(b =>
      b.textContent?.includes('生成 PDF 文件')
    );
    expect(confirmPdf).toBeDefined();
    confirmPdf!.click();
    await flushPromises();
    expect(store.lastMessageExport?.format).toBe('pdf');
    wrapper.unmount();
  });

  it('guards app uninstall with no-reinstall warning, runs .ipa preflight, and builds experimental ringtone', async () => {
    const { wrapper, store } = await mountIphonePage('/iphone/apps');
    expect(wrapper.text()).toContain('Mac 端无法直接重新安装 App Store 应用');

    const preflightBtn = wrapper.findAll('button').find(b => b.text().includes('预检签名'));
    expect(preflightBtn).toBeDefined();
    await preflightBtn!.trigger('click');
    await flushPromises();
    expect(store.lastIpaPreflight?.valid).toBe(true);

    // Trigger careful uninstall modal
    const uninstallBtn = wrapper.findAll('button').find(b => b.text().trim() === '卸载');
    expect(uninstallBtn).toBeDefined();
    await uninstallBtn!.trigger('click');
    await flushPromises();
    expect(document.body.textContent).toContain('无法从 Mac 直接重装');

    // Close modal and switch to experimental Ringtone Studio
    const cancelBtn = [...document.body.querySelectorAll('button')].find(b => b.textContent?.trim() === '取消');
    cancelBtn?.click();
    await flushPromises();

    const ringtoneTab = wrapper.findAll('button').find(b => b.text().includes('铃声工坊'));
    expect(ringtoneTab).toBeDefined();
    await ringtoneTab!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('实验性功能');

    const buildBtn = wrapper.findAll('button').find(b => b.text().includes('生成 .m4r 铃声'));
    expect(buildBtn).toBeDefined();
    await buildBtn!.trigger('click');
    await flushPromises();
    expect(store.lastRingtone?.fallbackReason).toBeTruthy();
    expect(wrapper.text()).toContain('库乐队');
    wrapper.unmount();
  });

  it('opens developer diagnostics drawer on demand and handles trust & offline states', async () => {
    const { wrapper, store } = await mountIphonePage('/iphone/overview');
    const drawerBtn = wrapper.find('button[aria-label="开发者诊断与协议日志"]');
    expect(drawerBtn.exists()).toBe(true);
    await drawerBtn.trigger('click');
    await flushPromises();
    expect(document.body.textContent).toContain('本地工具与协议诊断日志');
    expect(document.body.textContent).toContain('WebKit Remote Inspector');

    await store.addPortForward('Local API', 8088, 8080);
    expect(store.portForwards.some(p => p.localPort === 8088)).toBe(true);
    wrapper.unmount();

    // Trust state
    const trust = await mountIphonePage('/iphone/overview', 'iphone-trust');
    expect(trust.wrapper.text()).toContain('请');
    expect(trust.wrapper.text()).toContain('信任这台 Mac');
    trust.wrapper.unmount();

    // Offline backup state
    const offline = await mountIphonePage('/iphone/backups', 'iphone-offline');
    expect(offline.store.mode).toBe('offline');
    expect(offline.wrapper.text()).toContain('当前处于离线备份模式');
    offline.wrapper.unmount();
  });

  it('persists iPhone settings toggles cleanly', async () => {
    window.history.replaceState(null, '', '/');
    const ctx = await setup('/settings/iphone', { brew: true, tickMs: 5 });
    await startLocalState();
    const settings = useSettingsStore();
    expect(settings.value?.iphoneBackupEncrypted).toBe(true);

    const wrapper = mount(IphoneSettings, {
      attachTo: document.body,
      global: { plugins: [ctx.pinia, ctx.router, i18n] }
    });
    await flushPromises();

    const switches = wrapper.findAll('[role="switch"]');
    expect(switches).toHaveLength(1);
    await switches[0]!.trigger('click');
    await flushPromises();
    expect(settings.value?.iphoneBackupEncrypted).toBe(false);
    wrapper.unmount();

    // Backups tab must honor `settings.iphoneBackupEncrypted === false` on initialization.
    const backups = await mountIphonePage('/iphone/backups');
    const backupsSettings = useSettingsStore();
    await backupsSettings.update('iphoneBackupEncrypted', false);
    await flushPromises();
    expect(backups.wrapper.text()).toContain('未加密备份');
    backups.wrapper.unmount();
  });

  it('handles locked encrypted snapshots gracefully without breaking device load and unlocks from Messages tab', async () => {
    const { wrapper, store } = await mountIphonePage('/iphone/messages', 'iphone-locked');
    expect(store.error).toBeNull();
    expect(store.activeDevice?.name).toBe('iPhone 16 Pro');
    expect(store.isSnapshotLocked(store.activeSnapshot!.id)).toBe(true);
    expect(wrapper.text()).toContain('已加密');

    const passInput = wrapper.find('input[type="password"]');
    expect(passInput.exists()).toBe(true);
    await passInput.setValue('my-backup-pass');
    await wrapper.find('form').trigger('submit');
    await flushPromises();

    expect(store.isSnapshotLocked(store.activeSnapshot!.id)).toBe(false);
    expect(store.getSnapshotPasscode(store.activeSnapshot!.id)).toBe('my-backup-pass');
    expect(wrapper.text()).toContain('Alice Lin');
    wrapper.unmount();
  });

  it('validates integer port bounds in Developer Diagnostics drawer before submitting', async () => {
    const { wrapper, store } = await mountIphonePage('/iphone/overview');
    const drawerBtn = wrapper.find('button[aria-label="开发者诊断与协议日志"]');
    await drawerBtn.trigger('click');
    await flushPromises();

    const beforeCount = store.portForwards.length;
    const labelInput = document.body.querySelector<HTMLInputElement>('input[placeholder*="WebKit"]');
    const numberInputs = document.body.querySelectorAll<HTMLInputElement>('input[type="number"]');
    expect(labelInput).not.toBeNull();
    expect(numberInputs.length).toBe(2);

    // Invalid out-of-range port (>65535) must keep Add button disabled
    labelInput!.value = 'Bad Port';
    labelInput!.dispatchEvent(new Event('input'));
    numberInputs[0]!.value = '70000';
    numberInputs[0]!.dispatchEvent(new Event('input'));
    await flushPromises();

    const addBtn = [...document.body.querySelectorAll('button')].find(b => b.textContent?.includes('添加端口映射'));
    expect(addBtn?.disabled).toBe(true);
    expect(store.portForwards.length).toBe(beforeCount);
    wrapper.unmount();
  });

  it('prevents cross-snapshot message bleed and clears passcode when switching to a locked snapshot', async () => {
    const { wrapper, store, router } = await mountIphonePage('/iphone/backups');
    // Initially unlocked snapshot A has messages loaded (`Alice Lin`).
    expect(store.activeSnapshot?.id).toBe('on:iphone16-latest');
    expect(store.messages?.snapshotId).toBe('on:iphone16-latest');

    // Type a passcode while viewing snapshot A, then click locked snapshot B (`on:iphone16-ios183`).
    const passInput = wrapper.find('input[type="password"]');
    await passInput.setValue('pass-for-a');
    const snapBBtn = wrapper.findAll('button').find(b => b.text().includes('18.3.1'));
    expect(snapBBtn).toBeDefined();
    await snapBBtn!.trigger('click');
    await flushPromises();

    // Switching to locked snapshot B must NOT pop a danger toast, must clear passcode input, and must clear stale messages!
    expect(useToasts().items.value.some(item => item.tone === 'danger')).toBe(false);
    expect((wrapper.find('input[type="password"]').element as HTMLInputElement).value).toBe('');
    expect(store.messages).toBeNull();
    expect(store.isSnapshotLocked('on:iphone16-ios183')).toBe(true);

    // Navigate to Messages tab -> must show Unlock prompt, NEVER snapshot A's Alice Lin messages!
    await router.push('/iphone/messages');
    await flushPromises();
    expect(wrapper.text()).toContain('已加密');
    expect(wrapper.text()).not.toContain('Alice Lin');
    wrapper.unmount();
  });

  it('shows warning banner and errors when cleanup or photo export reports partial failures', async () => {
    const { wrapper, store } = await mountIphonePage('/iphone/cleanup');
    store.lastCleanupResult = {
      releasedBytes: 0,
      archivedBytes: 0,
      recoveryPath: '/tmp/recovery',
      archivePath: '/tmp/photos',
      deleteChecklistPath: null,
      clearedIds: [],
      errors: ['tool_missing:idevicecrashreport']
    };
    await flushPromises();
    expect(wrapper.text()).toContain('tool_missing:idevicecrashreport');
    expect(wrapper.find('.bg-status-warning-subtle').exists()).toBe(true);

    store.lastPhotoExport = {
      exportedCount: 2,
      skippedExisting: 0,
      skippedIcloudOnly: 1,
      failedCount: 1,
      exportedBytes: 1024,
      destDir: '/tmp/photos',
      checklistPath: null,
      failedFiles: ['IMG_BAD.MOV']
    };
    wrapper.unmount();

    const photos = await mountIphonePage('/iphone/photos');
    photos.store.lastPhotoExport = {
      exportedCount: 2,
      skippedExisting: 0,
      skippedIcloudOnly: 1,
      failedCount: 1,
      exportedBytes: 1024,
      destDir: '/tmp/photos',
      checklistPath: null,
      failedFiles: ['IMG_BAD.MOV']
    };
    await flushPromises();
    expect(photos.wrapper.text()).toContain('IMG_BAD.MOV');
    photos.wrapper.unmount();
  });

  it('renders honest unprobed states for null device facts, unknown security posture, and unavailable cleanup categories', async () => {
    const { wrapper, store } = await mountIphonePage('/iphone/overview');
    store.overview = {
      ...store.overview!,
      device: {
        ...store.overview!.device,
        capacityBytes: null,
        availableBytes: null,
        systemDataBytes: null,
        batteryPercent: null,
        isCharging: null,
        wifiSyncEnabled: null,
        icloudPhotosEnabled: null
      },
      storage: [],
      posture: [
        { id: 'mdm_profiles', state: 'unknown', count: 0, backupAt: null, detail: null },
        { id: 'root_certs', state: 'unknown', count: 0, backupAt: null, detail: null }
      ]
    };
    await flushPromises();
    expect(wrapper.text()).toContain('未探测');
    expect(wrapper.text()).not.toContain('未发现异常项');
    wrapper.unmount();

    const cleanup = await mountIphonePage('/iphone/cleanup');
    cleanup.store.cleanupPlan = {
      ...cleanup.store.cleanupPlan!,
      icloudPhotosEnabled: null,
      systemDataBytes: null,
      categories: cleanup.store.cleanupPlan!.categories.map(c =>
        c.id === 'logs'
          ? {
              ...c,
              sizeBytes: 0,
              defaultChecked: false,
              unavailableReason: 'tool_missing:idevicecrashreport',
              items: []
            }
          : c
      )
    };
    await flushPromises();
    expect(cleanup.wrapper.text()).toContain('暂不可用');
    expect(cleanup.wrapper.text()).toContain('tool_missing:idevicecrashreport');
    expect(cleanup.wrapper.text()).toContain('暂未探测到 iCloud 照片开关状态');
    const logsBox = cleanup.wrapper.findAll('input[type="checkbox"]')[0]!;
    expect((logsBox.element as HTMLInputElement).disabled).toBe(true);
    cleanup.wrapper.unmount();
  });

  it('debounces backup domain search input and flushes immediately when cleared', async () => {
    vi.useFakeTimers();
    try {
      const { wrapper, store } = await mountIphonePage('/iphone/backups');
      const loadSpy = vi.spyOn(store, 'loadBackupDomains').mockResolvedValue();

      const searchInput = wrapper.find('input[type="search"]');
      expect(searchInput.exists()).toBe(true);

      await searchInput.setValue('w');
      await searchInput.setValue('wh');
      await searchInput.setValue('whatsapp');
      expect(loadSpy).not.toHaveBeenCalled();

      vi.advanceTimersByTime(300);
      await flushPromises();
      expect(loadSpy).toHaveBeenCalledTimes(1);
      expect(loadSpy).toHaveBeenLastCalledWith('on:iphone16-latest', 'whatsapp', undefined);

      // Clearing search input must flush immediately without waiting for debounce
      await searchInput.setValue('');
      await flushPromises();
      expect(loadSpy).toHaveBeenCalledTimes(2);
      expect(loadSpy).toHaveBeenLastCalledWith('on:iphone16-latest', '', undefined);
      wrapper.unmount();
    } finally {
      vi.useRealTimers();
    }
  });

  it('keeps startup/overview device refresh shallow (no deep crash-log probe) and triggers deep scan on Cleanup tab or before execution', async () => {
    const scanSpy = vi.spyOn(commands, 'iphoneCleanupScan');
    const { wrapper, store, router } = await mountIphonePage('/iphone/overview');

    // Startup + overview mount MUST only perform shallow scan (`deep === false`) and keep sidebar bytes at 0.
    expect(scanSpy.mock.calls.length).toBeGreaterThanOrEqual(1);
    expect(scanSpy.mock.calls.every(([, deep]) => deep === false)).toBe(true);
    expect(store.cleanupDeepScanned).toBe(false);
    expect(store.directReclaimableBytes).toBe(0);
    const shallowLogs = store.cleanupPlan?.categories.find(c => c.id === 'logs');
    expect(shallowLogs?.unavailableReason).toBe('crash_logs_not_scanned');
    expect(shallowLogs?.defaultChecked).toBe(false);

    // Sandbox category is honestly marked unavailable until destructive helper exists.
    const sandbox = store.cleanupPlan?.categories.find(c => c.id === 'sandbox');
    expect(sandbox?.unavailableReason).toBe('sandbox_cleanup_requires_file_sharing_helper');
    expect(sandbox?.defaultChecked).toBe(false);

    // Navigating to Cleanup tab triggers a deep scan (`deep === true`).
    await router.push('/iphone/cleanup');
    await flushPromises();
    expect(scanSpy.mock.calls.some(([, deep]) => deep === true)).toBe(true);
    expect(store.cleanupDeepScanned).toBe(true);

    // Running logs cleanup shows archived-only banner copy (never "0 B 已直接释放").
    await store.runCleanup(['logs']);
    await flushPromises();
    expect(wrapper.text()).toContain('本次已安全复制/归档至 Mac');
    expect(wrapper.text()).not.toContain('本次已直接释放设备空间');

    // Running with 0 released and 0 archived shows nothing-changed copy (never "0 B 已直接释放").
    store.lastCleanupResult = {
      releasedBytes: 0,
      archivedBytes: 0,
      recoveryPath: '/tmp/recovery',
      archivePath: '/tmp/photos',
      deleteChecklistPath: null,
      clearedIds: [],
      errors: ['tool_missing:idevicecrashreport']
    };
    await flushPromises();
    expect(wrapper.text()).toContain('本次未释放设备空间，也未归档新文件。');
    expect(wrapper.text()).not.toContain('本次已直接释放设备空间');
    wrapper.unmount();
  });

  it('redirects cold-start async offline mode to Backups, exposes FDA on empty state, and prevents stale device race & failed-verify green badges', async () => {
    // 1) Cold-start with only offline backups starting on `/iphone/overview` must redirect to `/iphone/backups`
    window.history.replaceState(null, '', '/?mock=iphone-offline');
    const ctx = await setup('/discover', { brew: true, tickMs: 5 });
    const router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/iphone/:tab?', name: 'iphone', component: IphonePage, meta: { nav: 'iphone' } },
        { path: '/settings/:section?', name: 'settings', component: IphoneSettings, meta: { nav: 'settings' } }
      ]
    });
    await router.push('/iphone/overview');
    await router.isReady();
    const wrapper = mount(IphonePage, {
      attachTo: document.body,
      global: { plugins: [ctx.pinia, router, i18n] }
    });
    await flushPromises();
    expect(router.currentRoute.value.fullPath).toBe('/iphone/backups');
    expect(wrapper.text()).toContain('当前处于离线备份模式');

    // 2) Failed / partial-unverifiable verification (`ok: false`) must NOT set `verifiedAt` and must use warning styling
    const store = useIphoneStore();
    const snap = store.snapshots[0]!;
    snap.verifiedAt = 1_700_000_000;
    vi.spyOn(commands, 'iphoneBackupVerify').mockResolvedValueOnce({
      status: 'ok',
      data: {
        snapshotId: snap.id,
        checkedFiles: 10,
        digestVerifiedFiles: 0,
        sizeOnlyFiles: 2,
        unverifiableFiles: 8,
        missingFiles: 0,
        corruptedFiles: 0,
        level: 'partial_unverifiable',
        ok: false,
        verifiedAt: 1_700_000_999
      }
    });
    await store.verifySnapshot(snap.id);
    await flushPromises();
    expect(snap.verifiedAt).toBeNull();
    expect(wrapper.find('.bg-status-warning-subtle').exists()).toBe(true);
    expect(wrapper.text()).toContain('无法确认完整无损');
    wrapper.unmount();

    // 3) Empty state without FDA exposes the Finder Full Disk Access button
    const empty = await mountIphonePage('/iphone/overview', 'iphone-empty');
    usePermissionsStore().apply({
      appManagement: 'granted',
      appManagementSwitch: 'granted',
      fullDiskAccess: 'denied',
      relaunchRequired: false,
      relaunchIneffective: false,
      appManagementPending: false,
      fullDiskAccessPending: false
    });
    await flushPromises();
    expect(empty.wrapper.text()).toContain('前往授权');
    empty.wrapper.unmount();

    // 4) Switching device discards an older slow device load response and resets open uninstall modal
    const devPage = await mountIphonePage('/iphone/apps');
    const uninstallBtn = devPage.wrapper.findAll('button').find(b => b.text().trim() === '卸载');
    expect(uninstallBtn).toBeDefined();
    await uninstallBtn!.trigger('click');
    await flushPromises();
    expect(document.body.textContent).toContain('确认卸载');

    const deviceA = devPage.store.devices[0]!;
    const deviceB = devPage.store.devices[1]!;
    const origOverview = commands.iphoneOverview.bind(commands);
    let resolveSlowA!: (val: Awaited<ReturnType<typeof commands.iphoneOverview>>) => void;
    const slowOverviewA = new Promise<Awaited<ReturnType<typeof commands.iphoneOverview>>>(resolve => {
      resolveSlowA = resolve;
    });
    const overviewSpy = vi.spyOn(commands, 'iphoneOverview').mockImplementation(udid => {
      if (udid === deviceA.udid) return slowOverviewA;
      return origOverview(udid);
    });

    const slowLoadA = devPage.store.selectDevice(deviceA.udid);
    await devPage.store.selectDevice(deviceB.udid);
    await flushPromises();
    expect(devPage.store.activeDevice?.udid).toBe(deviceB.udid);
    expect(devPage.store.overview?.device.udid).toBe(deviceB.udid);
    expect(document.body.textContent).not.toContain('确认卸载');

    // Now resolve the stale slow response for device A and ensure it does NOT clobber device B.
    resolveSlowA(await origOverview(deviceA.udid));
    await slowLoadA;
    await flushPromises();
    expect(devPage.store.overview?.device.udid).toBe(deviceB.udid);
    overviewSpy.mockRestore();
    devPage.wrapper.unmount();
  });

  it('reloads Photos on same-device header refresh, handles photo errors with retry, and applies Settings root updates across route unmount', async () => {
    const { wrapper, store, router, pinia } = await mountIphonePage('/iphone/photos');
    expect(store.photos).not.toBeNull();
    expect(wrapper.text()).toContain('IMG_4912.HEIC');

    // Same-device header refresh clears `store.photos`, then watch must immediately re-fetch Photos instead of staying in Loading.
    const photosSpy = vi.spyOn(commands, 'iphonePhotosList');
    const refreshBtn = wrapper.findAll('button').find(b => b.text().trim() === '刷新');
    expect(refreshBtn).toBeDefined();
    await refreshBtn!.trigger('click');
    await flushPromises();
    expect(photosSpy).toHaveBeenCalledTimes(1);
    expect(store.photos).not.toBeNull();
    expect(wrapper.text()).toContain('IMG_4912.HEIC');

    // Photo listing error surfaces Retry UI instead of infinite loading, and Retry recovers.
    photosSpy.mockResolvedValueOnce({
      status: 'error',
      error: { code: 'E_NOT_FOUND', message: 'tool_missing:afcclient_or_ifuse', detail: null }
    });
    await store.loadPhotos();
    await flushPromises();
    expect(wrapper.text()).toContain('无法读取设备照片');
    const retryBtn = wrapper.findAll('button').find(b => b.text().includes('重试读取'));
    expect(retryBtn).toBeDefined();
    await retryBtn!.trigger('click');
    await flushPromises();
    expect(store.photos).not.toBeNull();
    expect(wrapper.text()).toContain('IMG_4912.HEIC');

    // Navigate away (unmount IphonePage), change backup/photo roots in Settings, then return: remount must refresh!
    wrapper.unmount();
    const settings = useSettingsStore();
    await settings.update('iphoneBackupRoot', '/Volumes/NewDrive/iOS-Backups');
    await settings.update('iphonePhotoExportDir', '/Volumes/NewDrive/iOS-Photos');
    const snapsSpy = vi.spyOn(commands, 'iphoneBackupSnapshots');
    photosSpy.mockClear();
    const remounted = mount(IphonePage, {
      attachTo: document.body,
      global: { plugins: [pinia, router, i18n] }
    });
    await flushPromises();
    expect(snapsSpy).toHaveBeenCalled();
    expect(photosSpy).toHaveBeenCalled();
    remounted.unmount();
  });

  it('preserves selected Messages thread across overview refresh, clears stale items on thread load error, and disables Record Today when battery is null', async () => {
    const { wrapper, store } = await mountIphonePage('/iphone/messages');
    const imsgThreads = store.messages!.threads.filter(th => th.source === 'imessage');
    expect(imsgThreads.length).toBeGreaterThanOrEqual(2);
    const second = imsgThreads[1]!;

    // Click the 2nd conversation thread.
    const secondBtn = wrapper.findAll('button').find(b => b.text().includes(second.title));
    expect(secondBtn).toBeDefined();
    await secondBtn!.trigger('click');
    await flushPromises();
    expect(store.activeThreadKey?.threadId).toBe(second.id);
    expect(store.activeThreadItemsKey?.threadId).toBe(second.id);

    // Refreshing messages overview for the same snapshot must preserve the 2nd thread (NOT overwrite with threads[0]).
    await store.loadMessagesOverview(store.activeSnapshot!.id);
    await flushPromises();
    expect(store.activeThreadKey?.threadId).toBe(second.id);
    expect(store.activeThreadItemsKey?.threadId).toBe(second.id);

    // Failed thread switch must clear previous thread items immediately and show an error banner instead of stale messages.
    const first = imsgThreads[0]!;
    vi.spyOn(commands, 'iphoneMessagesThread').mockResolvedValueOnce({
      status: 'error',
      error: { code: 'E_IPHONE_PROTOCOL', message: 'sms_wal_unreadable', detail: null }
    });
    const firstBtn = wrapper.findAll('button').find(b => b.text().includes(first.title));
    await firstBtn!.trigger('click');
    await flushPromises();
    expect(store.activeThreadItems).toHaveLength(0);
    expect(wrapper.text()).toContain('加载会话消息失败');
    wrapper.unmount();

    // When `overview.battery` is null, the "Record today" button must be disabled and explain telemetry is unavailable.
    const ovPage = await mountIphonePage('/iphone/overview');
    ovPage.store.overview = { ...ovPage.store.overview!, battery: null };
    await flushPromises();
    const recordBtn = ovPage.wrapper.findAll('button').find(b => b.text().includes('记录今日读数'));
    expect(recordBtn).toBeDefined();
    expect((recordBtn!.element as HTMLButtonElement).disabled).toBe(true);
    expect(ovPage.wrapper.text()).toContain('暂不可记录');
    ovPage.wrapper.unmount();
  });

  it('displays per-source Messages errors without hiding readable sources, targets the completed snapshot in startBackup, and uses honest generic Video labels', async () => {
    // 1) Messages source error (e.g. missing/unreadable WAL) renders error card instead of 0 records,
    //    while other readable sources (Notes) remain accessible.
    const msgPage = await mountIphonePage('/iphone/messages');
    const existingOv = msgPage.store.messages!;
    msgPage.store.messages = {
      ...existingOv,
      counts: { ...existingOv.counts, imessage: 0 },
      sourceErrors: { imessage: 'E_NOT_FOUND: backup_hashed_file_missing' },
      threads: existingOv.threads.filter(th => th.source !== 'imessage')
    };
    await flushPromises();
    expect(msgPage.wrapper.text()).toContain('读取失败');
    expect(msgPage.wrapper.text()).toContain('E_NOT_FOUND: backup_hashed_file_missing');
    const notesBtn = msgPage.wrapper.findAll('button').find(b => b.text().includes('备忘录'));
    expect(notesBtn).toBeDefined();
    await notesBtn!.trigger('click');
    await flushPromises();
    expect(msgPage.wrapper.text()).toContain(existingOv.notes[0]!.title);
    msgPage.wrapper.unmount();

    // 2) `startBackup` selects the snapshot matching returned backupPath + UDID (NOT blindly snapshots[0])
    //    and skips switching if user switched context mid-backup.
    const bkpPage = await mountIphonePage('/iphone/backups');
    const targetUdid = bkpPage.store.activeDevice!.udid;
    const otherUdid = bkpPage.store.devices[1]!.udid;
    const targetPath = '/Volumes/Samsung_T7/OpenNavo-iOS-Backups/00008140-TARGET';
    const otherSnap = {
      ...bkpPage.store.snapshots[0]!,
      id: 'on:other-newer',
      udid: otherUdid,
      deviceName: 'Other iPhone',
      backupPath: '/Volumes/Samsung_T7/OpenNavo-iOS-Backups/OTHER-NEWER',
      createdAt: Math.floor(Date.now() / 1000) + 100,
      locked: false
    };
    const completedSnap = {
      ...bkpPage.store.snapshots[0]!,
      id: 'on:target-completed',
      udid: targetUdid,
      backupPath: targetPath,
      createdAt: Math.floor(Date.now() / 1000),
      locked: false
    };
    vi.spyOn(commands, 'iphoneBackupStart').mockResolvedValueOnce({ status: 'ok', data: targetPath });
    vi.spyOn(commands, 'iphoneBackupSnapshots').mockResolvedValueOnce({
      status: 'ok',
      data: [otherSnap, completedSnap]
    });
    await bkpPage.store.startBackup(false, true);
    await flushPromises();
    expect(bkpPage.store.selectedSnapshotId).toBe('on:target-completed');

    // If user switches to offline/another snapshot while backup runs, startBackup must NOT hijack selection!
    let resolveBackup!: (val: { status: 'ok'; data: string }) => void;
    const pendingBackup = new Promise<{ status: 'ok'; data: string }>(r => {
      resolveBackup = r;
    });
    vi.spyOn(commands, 'iphoneBackupStart').mockReturnValueOnce(pendingBackup);
    vi.spyOn(commands, 'iphoneBackupSnapshots').mockResolvedValueOnce({
      status: 'ok',
      data: [otherSnap, completedSnap]
    });
    const backupPromise = bkpPage.store.startBackup(false, true);
    await bkpPage.store.enterOfflineBackup('on:other-newer');
    resolveBackup({ status: 'ok', data: targetPath });
    await backupPromise;
    await flushPromises();
    expect(bkpPage.store.mode).toBe('offline');
    expect(bkpPage.store.selectedSnapshotId).toBe('on:other-newer');
    bkpPage.wrapper.unmount();

    // 3) Photos tab renders honest generic "视频" filter & kind labels (never claiming unprobed 4K/ProRes).
    const photosPage = await mountIphonePage('/iphone/photos');
    expect(photosPage.wrapper.text()).toContain('视频');
    expect(photosPage.wrapper.text()).not.toContain('4K 大视频');
    expect(photosPage.wrapper.text()).not.toContain('4K 视频');
    photosPage.wrapper.unmount();
  });

  it('handles passcode_locked, disconnected, and failed device load without infinite loading or Homebrew error copy', async () => {
    const { wrapper, store } = await mountIphonePage('/iphone/overview');

    // 1) passcode_locked device renders dedicated unlock card instead of stuck loading
    store.devices = [{ ...store.devices[0]!, state: 'passcode_locked' }];
    store.overview = null;
    await flushPromises();
    expect(wrapper.text()).toContain('请先解锁');
    expect(wrapper.text()).not.toContain('正在读取设备信息');

    // 2) disconnected device renders dedicated disconnected card instead of stuck loading
    store.devices = [{ ...store.devices[0]!, state: 'disconnected' }];
    await flushPromises();
    expect(wrapper.text()).toContain('已断开连接');
    expect(wrapper.text()).not.toContain('正在读取设备信息');

    // 3) Connected device whose loadDeviceData fails with E_NOT_FOUND (`tool_missing:...`) must:
    //    - surface top-level error banner even when snapshots are non-empty,
    //    - format iPhone-specific error text (NEVER Homebrew "在 Homebrew 中找不到这个包"),
    //    - render retry card instead of infinite "正在读取设备信息…".
    store.devices = [{ ...store.devices[0]!, state: 'connected' }];
    vi.spyOn(commands, 'iphoneOverview').mockResolvedValueOnce({
      status: 'error',
      error: { code: 'E_NOT_FOUND', message: 'tool_missing:ideviceinfo', detail: null }
    });
    await store.refreshDevices();
    await flushPromises();
    expect(store.loading).toBe(false);
    expect(store.overview).toBeNull();
    expect(wrapper.text()).toContain('未能加载设备信息');
    expect(wrapper.text()).toContain('缺少本机依赖工具（ideviceinfo）');
    expect(wrapper.text()).not.toContain('Homebrew');
    expect(wrapper.text()).not.toContain('正在读取设备信息');
    wrapper.unmount();
  });

  it('guards refreshDevices against concurrent races, preserves unlocked snapshot state across refresh, and displays sandbox errors', async () => {
    // 1) Unlocked encrypted snapshot must stay unlocked (`snap.locked === false`) after `refreshDevices()`
    const locked = await mountIphonePage('/iphone/backups', 'iphone-locked');
    const snapId = locked.store.activeSnapshot!.id;
    expect(locked.store.isSnapshotLocked(snapId)).toBe(true);
    await locked.store.unlockSnapshot(snapId, 'my-backup-pass');
    expect(locked.store.isSnapshotLocked(snapId)).toBe(false);

    // Backend returns `locked: true` on disk again; refreshDevices must normalize it to `false` using in-memory passcode.
    await locked.store.refreshDevices();
    await flushPromises();
    expect(locked.store.snapshots.find(s => s.id === snapId)?.locked).toBe(false);
    expect(locked.store.isSnapshotLocked(snapId)).toBe(false);

    // 2) Concurrent `refreshDevices()` race: entering offline mode invalidates an older slow refresh.
    const origDevices = commands.iphoneDevices.bind(commands);
    let resolveSlowRefresh!: (val: Awaited<ReturnType<typeof commands.iphoneDevices>>) => void;
    const slowDevicesPromise = new Promise<Awaited<ReturnType<typeof commands.iphoneDevices>>>(r => {
      resolveSlowRefresh = r;
    });
    const devSpy = vi.spyOn(commands, 'iphoneDevices').mockReturnValueOnce(slowDevicesPromise);
    const slowRefresh = locked.store.refreshDevices();
    await locked.store.enterOfflineBackup(snapId);
    expect(locked.store.mode).toBe('offline');
    resolveSlowRefresh(await origDevices());
    await slowRefresh;
    await flushPromises();
    expect(locked.store.mode).toBe('offline');
    devSpy.mockRestore();
    locked.wrapper.unmount();

    // 3) Sandbox listing failure surfaces error state instead of "该应用共享目录为空"
    const appsPage = await mountIphonePage('/iphone/apps');
    const sandboxSpy = vi.spyOn(commands, 'iphoneSandboxList').mockResolvedValueOnce({
      status: 'error',
      error: { code: 'E_NOT_FOUND', message: 'tool_missing:afcclient_or_ifuse', detail: null }
    });
    const filesTab = appsPage.wrapper.findAll('button').find(b => b.text().includes('文件共享'));
    expect(filesTab).toBeDefined();
    await filesTab!.trigger('click');
    await flushPromises();
    expect(sandboxSpy).toHaveBeenCalledTimes(1);
    expect(appsPage.wrapper.text()).toContain('无法读取共享文件夹');
    expect(appsPage.wrapper.text()).toContain('缺少本机依赖工具（afcclient_or_ifuse）');
    expect(appsPage.wrapper.text()).not.toContain('该应用共享目录为空');
    sandboxSpy.mockRestore();

    // 4) Uninstalling the last File Sharing app clears `sandboxBundleId` and `sandboxFiles` cleanly
    await appsPage.store.loadSandbox('com.firecore.infuse', appsPage.store.activeDevice!.udid, { force: true });
    expect(appsPage.store.sandboxBundleId).toBe('com.firecore.infuse');
    expect(appsPage.store.sandboxFiles.length).toBeGreaterThan(0);
    const sharedBundles = appsPage.store.apps.filter(a => a.fileSharing).map(a => a.bundleId);
    for (const bid of sharedBundles) {
      await appsPage.store.uninstallApp(bid, appsPage.store.activeDevice!.udid);
    }
    await flushPromises();
    expect(appsPage.store.sandboxBundleId).toBeNull();
    expect(appsPage.store.sandboxFiles).toHaveLength(0);
    expect(appsPage.wrapper.text()).toContain('该应用共享目录为空');
    appsPage.wrapper.unmount();

    // 5) Overview posture renders "已开启" (NEVER "未开启 / 正常") when developer_mode has count > 0,
    //    renders posture item details, and never fabricates 0.0 °C when battery temperature is absent.
    const devModePage = await mountIphonePage('/iphone/overview');
    devModePage.store.overview = {
      ...devModePage.store.overview!,
      battery: devModePage.store.overview!.battery
        ? { ...devModePage.store.overview!.battery, powerWatts: 4.2, temperatureC: null, currentPercent: 89 }
        : null,
      posture: devModePage.store.overview!.posture.map(item =>
        item.id === 'developer_mode'
          ? { ...item, state: 'info', count: 1 }
          : item.id === 'mdm_profiles'
            ? { ...item, state: 'warn', count: 1, detail: 'OarChat Dev CA' }
            : item
      )
    };
    await flushPromises();
    expect(devModePage.wrapper.text()).toContain('已开启');
    expect(devModePage.wrapper.text()).not.toContain('未开启 / 正常');
    expect(devModePage.wrapper.text()).toContain('OarChat Dev CA');
    expect(devModePage.wrapper.text()).not.toContain('0.0 °C');
    expect(devModePage.wrapper.text()).toContain('当前电量 89%');
    devModePage.wrapper.unmount();
  });

  it('renders real iPhone app icons, localized cache hints, search/sort, and human-readable backup domains', async () => {
    const { wrapper } = await mountIphonePage('/iphone/apps');
    // Apps with iconPath render real <img> icons while apps without iconPath fall back to letter tiles.
    const imgs = wrapper.findAll('img');
    expect(imgs.length).toBeGreaterThanOrEqual(3);
    expect(wrapper.text()).toContain('微信 → 我 → 设置 → 通用 → 存储空间 → 清理缓存');

    // Search filters apps by name or bundle ID.
    const search = wrapper.find('input[type="search"]');
    expect(search.exists()).toBe(true);
    await search.setValue('WeChat');
    await flushPromises();
    expect(wrapper.text()).toContain('WeChat');
    expect(wrapper.text()).not.toContain('Goodnotes 6');
    wrapper.unmount();

    // Backups tab shows readable Chinese domain names + icons while retaining raw HomeDomain subtitle.
    const bkp = await mountIphonePage('/iphone/backups');
    expect(bkp.wrapper.text()).toContain('相机胶卷 · 照片与视频');
    expect(bkp.wrapper.text()).toContain('短信、通话与系统主目录');
    expect(bkp.wrapper.text()).toContain('HomeDomain');
    expect(bkp.wrapper.findAll('img').length).toBeGreaterThanOrEqual(1);
    bkp.wrapper.unmount();
  });

  it('loads real photo thumbnails lazily, paginates large libraries, and opens click-to-preview lightbox', async () => {
    const thumbSpy = vi.spyOn(commands, 'iphonePhotoThumbnails');
    const { wrapper, store } = await mountIphonePage('/iphone/photos');
    expect(thumbSpy).toHaveBeenCalled();

    // Real <img> thumbnails render for non-cloud items (mock returns SVG data URLs).
    const cardImgs = wrapper.findAll('img');
    expect(cardImgs.length).toBeGreaterThanOrEqual(4);

    // Clicking a photo preview button opens the lightbox modal and calls iphonePhotoPreview.
    const previewSpy = vi.spyOn(commands, 'iphonePhotoPreview');
    const previewBtn = wrapper.find('button[aria-label*="IMG_4912.HEIC"]');
    expect(previewBtn.exists()).toBe(true);
    await previewBtn.trigger('click');
    await flushPromises();
    expect(previewSpy).toHaveBeenCalled();
    expect(document.body.textContent).toContain('单独归档此项');

    // Stepping to the previous item (IMG_4915_ProRes.MOV) renders a real <video> player.
    const prevBtn = [...document.body.querySelectorAll('button')].find(b => b.textContent?.includes('上一项'));
    expect(prevBtn).toBeDefined();
    prevBtn!.click();
    await flushPromises();
    expect(document.body.querySelector('video')).not.toBeNull();

    const closeBtn = [...document.body.querySelectorAll('button')].find(b => b.textContent?.trim() === '关闭');
    closeBtn?.click();
    await flushPromises();

    // Large library pagination: 60 items initially shows 48 and offers "加载更多（还有 12 项）".
    const manyItems = Array.from({ length: 60 }, (_, idx) => ({
      id: `bulk:${idx}`,
      remotePath: `/DCIM/100APPLE/IMG_${2000 + idx}.PNG`,
      filename: `IMG_${2000 + idx}.PNG`,
      kind: 'screenshot' as const,
      sizeBytes: 256_000,
      capturedAt: 1_734_500_000 - idx * 60,
      archived: false,
      icloudOnly: false,
      hasEditPair: false,
      width: 1179,
      height: 2556
    }));
    store.photos = {
      ...store.photos!,
      totalCount: 60,
      unarchivedCount: 60,
      unarchivedBytes: 60 * 256_000,
      items: manyItems
    };
    await flushPromises();
    expect(wrapper.text()).toContain('加载更多（还有 12 项）');
    const loadMoreBtn = wrapper.findAll('button').find(b => b.text().includes('加载更多'));
    expect(loadMoreBtn).toBeDefined();
    await loadMoreBtn!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('IMG_2059.PNG');
    wrapper.unmount();
  });

  it('collapses cleanup categories by default, groups raw .ips crash logs by process, and shows iOS boundary modal', async () => {
    const { wrapper, store } = await mountIphonePage('/iphone/cleanup');
    store.cleanupPlan = {
      ...store.cleanupPlan!,
      categories: store.cleanupPlan!.categories.map(cat =>
        cat.id === 'logs'
          ? {
              ...cat,
              sizeBytes: 6 * 1_000_000,
              items: [
                {
                  id: 'l1',
                  name: 'stacks-2026-12-09-204107.ips',
                  path: '/DiagnosticReports/stacks-2026-12-09-204107.ips',
                  sizeBytes: 2_000_000,
                  hint: null
                },
                {
                  id: 'l2',
                  name: 'stacks-2026-12-15-172956.ips',
                  path: '/DiagnosticReports/stacks-2026-12-15-172956.ips',
                  sizeBytes: 1_500_000,
                  hint: null
                },
                {
                  id: 'l3',
                  name: 'NanoMusic-2026-12-04-132702.ips',
                  path: '/DiagnosticReports/ProxiedDevice-c4c2b5c19ca127c0f3db10a15a91378e5adc759d/NanoMusic-2026-12-04-132702.ips',
                  sizeBytes: 1_000_000,
                  hint: null
                },
                {
                  id: 'l4',
                  name: 'NanoMusic-2026-12-05-132702.ips',
                  path: '/DiagnosticReports/ProxiedDevice-c4c2b5c19ca127c0f3db10a15a91378e5adc759d/NanoMusic-2026-12-05-132702.ips',
                  sizeBytes: 800_000,
                  hint: null
                },
                {
                  id: 'l5',
                  name: 'jetsam-2026-12-01-101010.ips',
                  path: '/DiagnosticReports/jetsam-2026-12-01-101010.ips',
                  sizeBytes: 400_000,
                  hint: null
                },
                {
                  id: 'l6',
                  name: 'jetsam-2026-12-02-101010.ips',
                  path: '/DiagnosticReports/jetsam-2026-12-02-101010.ips',
                  sizeBytes: 300_000,
                  hint: null
                }
              ]
            }
          : cat
      )
    };
    await flushPromises();

    // Collapsed by default: raw .ips filenames are hidden until expanded.
    expect(wrapper.text()).not.toContain('stacks-2026-12-09-204107.ips');
    expect(wrapper.text()).not.toContain('idevicecrashreport -k ->');

    // Expand logs category -> grouped by process name, strips 40-char ProxiedDevice UUID.
    const logsToggle = wrapper.findAll('button[aria-expanded]').find(b => b.text().includes('系统崩溃与诊断日志'));
    expect(logsToggle).toBeDefined();
    await logsToggle!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('stacks（2 份日志）');
    expect(wrapper.text()).toContain('/Apple Watch/');

    // Open iOS Limits modal from integrated summary footer.
    const limitsBtn = wrapper.findAll('button').find(b => b.text().includes('了解 iOS 限制'));
    expect(limitsBtn).toBeDefined();
    await limitsBtn!.trigger('click');
    await flushPromises();
    expect(document.body.textContent).toContain('iOS 清理能力边界说明');
    wrapper.unmount();
  });

  it('drains remaining photo thumbnail chunks after mid-flight Load More, retries on img error, and closes USB 2.0 popover on Escape/outside click/device switch', async () => {
    // 1) Mid-flight Load More must never abandon unfetched chunks, and img @error retries once.
    const origThumb = commands.iphonePhotoThumbnails.bind(commands);
    const { wrapper, store } = await mountIphonePage('/iphone/photos');
    const fetchedPaths = new Set<string>();
    let releaseFirstChunk!: () => void;
    let firstChunkHeld = false;
    const thumbSpy = vi.spyOn(commands, 'iphonePhotoThumbnails').mockImplementation(async (udid, items) => {
      if (!firstChunkHeld && items.some(i => i.remotePath.includes('IMG_30'))) {
        firstChunkHeld = true;
        await new Promise<void>(resolve => {
          releaseFirstChunk = resolve;
        });
      }
      for (const item of items) fetchedPaths.add(item.remotePath);
      return origThumb(udid, items);
    });

    const bulk60 = Array.from({ length: 60 }, (_, idx) => ({
      id: `race:${idx}`,
      remotePath: `/DCIM/100APPLE/IMG_30${String(idx).padStart(2, '0')}.PNG`,
      filename: `IMG_30${String(idx).padStart(2, '0')}.PNG`,
      kind: 'screenshot' as const,
      sizeBytes: 128_000,
      capturedAt: 1_734_500_000 - idx * 60,
      archived: false,
      icloudOnly: false,
      hasEditPair: false,
      width: 1179,
      height: 2556
    }));
    store.photos = {
      ...store.photos!,
      totalCount: 60,
      unarchivedCount: 60,
      unarchivedBytes: 60 * 128_000,
      items: bulk60
    };
    await flushPromises();
    expect(firstChunkHeld).toBe(true);

    // Click Load More while chunk 0 is still awaiting IPC.
    const loadMoreBtn = wrapper.findAll('button').find(b => b.text().includes('加载更多'));
    expect(loadMoreBtn).toBeDefined();
    await loadMoreBtn!.trigger('click');
    releaseFirstChunk();
    await flushPromises();

    // Every single item across all 5 chunks (60 items) must have been fetched with zero dropped chunks.
    expect(fetchedPaths.size).toBe(60);

    // Firing @error on a loaded thumbnail triggers a retry fetch for that path.
    const callsBeforeRetry = thumbSpy.mock.calls.length;
    const firstImg = wrapper.find('img');
    expect(firstImg.exists()).toBe(true);
    await firstImg.trigger('error');
    await flushPromises();
    expect(thumbSpy.mock.calls.length).toBeGreaterThan(callsBeforeRetry);
    thumbSpy.mockRestore();
    wrapper.unmount();

    // 2) USB 2.0 slow-cable popover closes on Escape, outside pointerdown, and device switch.
    const usbPage = await mountIphonePage('/iphone/overview', 'iphone-usb2');
    const pill = usbPage.wrapper.findAll('button').find(b => b.text().includes('USB 2.0 慢速线'));
    expect(pill).toBeDefined();
    await pill!.trigger('click');
    await flushPromises();
    expect(usbPage.wrapper.text()).toContain('建议更换高速数据线');

    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    await flushPromises();
    expect(usbPage.wrapper.text()).not.toContain('建议更换高速数据线');

    await pill!.trigger('click');
    await flushPromises();
    expect(usbPage.wrapper.text()).toContain('建议更换高速数据线');

    document.body.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
    await flushPromises();
    expect(usbPage.wrapper.text()).not.toContain('建议更换高速数据线');

    await pill!.trigger('click');
    await flushPromises();
    expect(usbPage.wrapper.text()).toContain('建议更换高速数据线');
    await usbPage.store.selectDevice(usbPage.store.devices[1]!.udid);
    await flushPromises();
    expect(usbPage.wrapper.text()).not.toContain('建议更换高速数据线');
    usbPage.wrapper.unmount();

    // 3) Transient IPC failure on iphonePhotoThumbnails schedules a single delayed retry and recovers.
    vi.useFakeTimers();
    try {
      const origThumbRetry = commands.iphonePhotoThumbnails.bind(commands);
      const retrySpy = vi
        .spyOn(commands, 'iphonePhotoThumbnails')
        .mockResolvedValueOnce({
          status: 'error',
          error: { code: 'E_IPHONE_PROTOCOL', message: 'transient_usb_reset', detail: null }
        })
        .mockImplementation((udid, items) => origThumbRetry(udid, items));
      const retryPage = await mountIphonePage('/iphone/photos');
      expect(retrySpy).toHaveBeenCalledTimes(1);
      expect(retryPage.wrapper.findAll('img')).toHaveLength(0);

      await vi.advanceTimersByTimeAsync(1300);
      await flushPromises();
      expect(retrySpy).toHaveBeenCalledTimes(2);
      expect(retryPage.wrapper.findAll('img').length).toBeGreaterThanOrEqual(4);
      retrySpy.mockRestore();
      retryPage.wrapper.unmount();
    } finally {
      vi.useRealTimers();
    }

    // 4) Video lightbox failure surfaces error even when a static 480px thumbnail exists,
    //    preview_image_too_large maps to its dedicated copy, and partial 8s-budget batches resume.
    const origThumbPartial = commands.iphonePhotoThumbnails.bind(commands);
    const partialSpy = vi.spyOn(commands, 'iphonePhotoThumbnails').mockImplementation(async (udid, items) => {
      // Simulate backend 8s budget returning only the first 2 items of each requested batch.
      const res = await origThumbPartial(udid, items.slice(0, 2));
      return res;
    });
    const partialPage = await mountIphonePage('/iphone/photos');
    // All 5 non-cloud items in mock summary must still finish loading across 3 partial passes!
    expect(partialSpy.mock.calls.length).toBeGreaterThanOrEqual(3);
    expect(partialPage.wrapper.findAll('img')).toHaveLength(5);
    partialSpy.mockRestore();

    // Clicking a video with an already-loaded thumbnail when video stream fetch fails must show error banner.
    const previewErrSpy = vi
      .spyOn(commands, 'iphonePhotoPreview')
      .mockResolvedValueOnce({
        status: 'error',
        error: { code: 'E_IPHONE_PROTOCOL', message: 'photo_preview_fetch_failed', detail: null }
      })
      .mockResolvedValueOnce({
        status: 'error',
        error: { code: 'E_INVALID_ARG', message: 'preview_image_too_large', detail: null }
      });
    const videoCardBtn = partialPage.wrapper.find('button[aria-label*="IMG_4915_ProRes.MOV"]');
    expect(videoCardBtn.exists()).toBe(true);
    await videoCardBtn.trigger('click');
    await flushPromises();
    expect(document.body.textContent).toContain('无法加载该视频的播放流');

    const nextBtn = [...document.body.querySelectorAll('button')].find(b => b.textContent?.includes('下一项'));
    expect(nextBtn).toBeDefined();
    nextBtn!.click();
    await flushPromises();
    expect(document.body.textContent).toContain('该图片体积超过 80 MB');
    previewErrSpy.mockRestore();
    partialPage.wrapper.unmount();
  });

  it('shows dedicated photo-scanning copy, deduplicates deep cleanup scans without looping on failure, and loads sandbox lazily', async () => {
    // 1) Photos tab loading must NOT display generic "正在读取设备信息…"; it shows photo-scanning copy.
    let resolvePhotos!: (val: Awaited<ReturnType<typeof commands.iphonePhotosList>>) => void;
    const origPhotos = commands.iphonePhotosList.bind(commands);
    const photosSpy = vi.spyOn(commands, 'iphonePhotosList').mockImplementationOnce(
      () =>
        new Promise(resolve => {
          resolvePhotos = resolve;
        })
    );
    const sandboxSpy = vi.spyOn(commands, 'iphoneSandboxList');
    const { wrapper, store, router } = await mountIphonePage('/iphone/overview');
    // Startup/overview load must NOT eagerly trigger house_arrest sandbox listing before visiting File Sharing.
    expect(sandboxSpy).not.toHaveBeenCalled();

    await router.push('/iphone/photos');
    await flushPromises();
    expect(store.loading).toBe(false);
    expect(store.photosLoading).toBe(true);
    expect(wrapper.text()).toContain('正在扫描设备照片与视频…');
    expect(wrapper.text()).not.toContain('正在读取设备信息…');
    // Calling loadPhotos again while already in-flight for the same device must be deduplicated.
    await store.loadPhotos(store.activeDevice!.udid);
    expect(photosSpy).toHaveBeenCalledTimes(1);

    resolvePhotos(await origPhotos(store.activeDevice!.udid));
    await flushPromises();
    expect(store.photosLoading).toBe(false);
    expect(wrapper.text()).toContain('IMG_4912.HEIC');

    // 2) Cleanup tab deduplicates deep scan, does not loop on error, and allows explicit Rescan retry.
    const origScan = commands.iphoneCleanupScan.bind(commands);
    let resolveDeep!: (val: Awaited<ReturnType<typeof commands.iphoneCleanupScan>>) => void;
    const deepSpy = vi.spyOn(commands, 'iphoneCleanupScan').mockImplementation((udid, deep) => {
      if (!deep) return origScan(udid, deep);
      return new Promise(resolve => {
        resolveDeep = resolve;
      });
    });
    await router.push('/iphone/cleanup');
    await flushPromises();
    expect(store.cleanupScanning).toBe(true);
    expect(deepSpy).toHaveBeenCalledTimes(1);
    // Navigating away and back while still scanning must NOT spawn a second concurrent deep scan.
    await router.push('/iphone/overview');
    await flushPromises();
    await router.push('/iphone/cleanup');
    await flushPromises();
    expect(deepSpy).toHaveBeenCalledTimes(1);

    // Fail the deep scan -> must stop cleanly without infinite watcher retry loop.
    resolveDeep({
      status: 'error',
      error: { code: 'E_IPHONE_PROTOCOL', message: 'afc_stream_closed', detail: null }
    });
    await flushPromises();
    expect(store.cleanupScanning).toBe(false);
    expect(store.cleanupDeepAttempted).toBe(true);
    expect(deepSpy).toHaveBeenCalledTimes(1);

    // Explicit "重新扫描" button click retries with force.
    deepSpy.mockImplementation((udid, deep) => origScan(udid, deep));
    const rescanBtn = wrapper.findAll('button').find(b => b.text().includes('重新扫描'));
    expect(rescanBtn).toBeDefined();
    await rescanBtn!.trigger('click');
    await flushPromises();
    expect(deepSpy).toHaveBeenCalledTimes(2);
    expect(store.cleanupDeepScanned).toBe(true);

    // 3) Apps -> File Sharing loads sandbox lazily and shows loading state instead of "目录为空".
    let resolveSandbox!: (val: Awaited<ReturnType<typeof commands.iphoneSandboxList>>) => void;
    const origSandbox = commands.iphoneSandboxList.bind(commands);
    sandboxSpy.mockImplementationOnce(
      () =>
        new Promise(resolve => {
          resolveSandbox = resolve;
        })
    );
    await router.push('/iphone/apps');
    await flushPromises();
    expect(sandboxSpy).not.toHaveBeenCalled();

    const filesTab = wrapper.findAll('button').find(b => b.text().includes('文件共享'));
    expect(filesTab).toBeDefined();
    await filesTab!.trigger('click');
    await flushPromises();
    expect(sandboxSpy).toHaveBeenCalledTimes(1);
    expect(store.sandboxLoading).toBe(true);
    expect(wrapper.text()).toContain('正在读取共享文件夹…');
    expect(wrapper.text()).not.toContain('该应用共享目录为空');

    resolveSandbox(await origSandbox(store.activeDevice!.udid, store.sandboxBundleId!, 'Documents'));
    await flushPromises();
    expect(store.sandboxLoading).toBe(false);
    expect(store.sandboxFiles.length).toBeGreaterThan(0);
    wrapper.unmount();
  });

  it('disables cleanup execution while scanning, awaits in-flight deep scan, and forces post-cleanup plan refresh', async () => {
    const { wrapper, store, router } = await mountIphonePage('/iphone/overview');
    const udid = store.activeDevice!.udid;
    const origScan = commands.iphoneCleanupScan.bind(commands);
    const origExec = commands.iphoneCleanupExecute.bind(commands);

    let resolveFirstDeep!: (val: Awaited<ReturnType<typeof commands.iphoneCleanupScan>>) => void;
    const scanCalls: Array<{ udid: string; deep: boolean }> = [];
    const order: string[] = [];

    const scanSpy = vi.spyOn(commands, 'iphoneCleanupScan').mockImplementation((u, deep) => {
      scanCalls.push({ udid: u, deep });
      if (deep && scanCalls.filter(c => c.deep).length === 1) {
        order.push('deep-scan-1-start');
        return new Promise(resolve => {
          resolveFirstDeep = resolve;
        });
      }
      order.push(`deep-scan-${scanCalls.filter(c => c.deep).length}`);
      return origScan(u, deep);
    });
    const execSpy = vi.spyOn(commands, 'iphoneCleanupExecute').mockImplementation((u, ids) => {
      order.push('execute');
      return origExec(u, ids);
    });

    // Opening Cleanup triggers an automatic deep scan; Execute button in the action dock must be disabled during scan.
    await router.push('/iphone/cleanup');
    await flushPromises();
    expect(store.cleanupScanning).toBe(true);
    const executeBtn = wrapper.find('[role="region"] button');
    expect(executeBtn.exists()).toBe(true);
    expect((executeBtn.element as HTMLButtonElement).disabled).toBe(true);

    // Calling runCleanup while deep scan 1 is still in flight must wait for it before executing,
    // then force a fresh post-cleanup deep scan afterwards.
    const cleanupPromise = store.runCleanup(['logs'], udid);
    await flushPromises();
    expect(execSpy).not.toHaveBeenCalled();

    const firstPlanRes = await origScan(udid, true);
    order.push('deep-scan-1-end');
    resolveFirstDeep(firstPlanRes);
    await cleanupPromise;
    await flushPromises();

    expect(order).toEqual(['deep-scan-1-start', 'deep-scan-1-end', 'execute', 'deep-scan-2']);
    expect(scanCalls.filter(c => c.deep)).toHaveLength(2);
    expect(store.cleanupScanning).toBe(false);
    expect(store.cleanupDeepScanned).toBe(true);

    scanSpy.mockRestore();
    execSpy.mockRestore();
    wrapper.unmount();
  });

  it('clears stale cleanupDeepInFlight on refreshDevices so Cleanup starts a fresh deep scan instead of reusing the cancelled promise', async () => {
    const { wrapper, store, router } = await mountIphonePage('/iphone/overview');
    const udid = store.activeDevice!.udid;
    const origScan = commands.iphoneCleanupScan.bind(commands);

    let deepCount = 0;
    let resolveFirstDeep!: (val: Awaited<ReturnType<typeof commands.iphoneCleanupScan>>) => void;
    let resolveSecondDeep!: (val: Awaited<ReturnType<typeof commands.iphoneCleanupScan>>) => void;

    const scanSpy = vi.spyOn(commands, 'iphoneCleanupScan').mockImplementation((u, deep) => {
      if (deep) {
        deepCount += 1;
        if (deepCount === 1) {
          return new Promise(resolve => {
            resolveFirstDeep = resolve;
          });
        }
        if (deepCount === 2) {
          return new Promise(resolve => {
            resolveSecondDeep = resolve;
          });
        }
      }
      return origScan(u, deep);
    });

    // Enter Cleanup -> starts deep scan #1 (held pending).
    await router.push('/iphone/cleanup');
    await flushPromises();
    expect(deepCount).toBe(1);
    expect(store.cleanupScanning).toBe(true);

    // Refresh devices on the same UDID while deep scan #1 is still in flight.
    // loadDeviceData resets deepScanned & clears cleanupDeepInFlight, so Cleanup triggers deep scan #2.
    await store.refreshDevices();
    await flushPromises();
    expect(deepCount).toBe(2);
    expect(store.cleanupScanning).toBe(true);

    // Stale deep scan #1 resolves after refresh -> must be ignored and must not end deep scan #2.
    const freshPlan = await origScan(udid, true);
    resolveFirstDeep(freshPlan);
    await flushPromises();
    expect(store.cleanupScanning).toBe(true);
    expect(store.cleanupDeepScanned).toBe(false);

    // Deep scan #2 resolves -> completes cleanly and marks cleanupDeepScanned = true.
    resolveSecondDeep(freshPlan);
    await flushPromises();
    expect(store.cleanupScanning).toBe(false);
    expect(store.cleanupDeepScanned).toBe(true);

    scanSpy.mockRestore();
    wrapper.unmount();
  });
});
