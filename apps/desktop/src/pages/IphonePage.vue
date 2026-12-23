<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import { useI18n } from 'vue-i18n';
import { OnButton, OnCard, OnChip, OnEmpty, OnIcon, OnMenu, OnPageHeader, OnProgressMeter, OnTabs } from '@opennavo/ui';
import type { OnMenuItem, OnTabItem } from '@opennavo/ui';
import type { IphoneMessageExportFormat, IphoneMessageSource, IphonePhotoExportMode } from '@/ipc/bindings';
import { useToasts } from '@/composables/useToasts';
import { usePackageState } from '@/composables/usePackageState';
import { useIphoneStore } from '@/stores/iphone';
import { usePermissionsStore } from '@/stores/permissions';
import { useSettingsStore } from '@/stores/settings';
import { pickFolder, pickSavePath } from '@/utils/files';
import { formatIphoneError } from '@/utils/iphoneErrors';
import { isTauri } from '@tauri-apps/api/core';
import IphoneOverviewTab from '@/components/iphone/IphoneOverviewTab.vue';
import IphoneCleanupTab from '@/components/iphone/IphoneCleanupTab.vue';
import IphoneBackupsTab from '@/components/iphone/IphoneBackupsTab.vue';
import IphonePhotosTab from '@/components/iphone/IphonePhotosTab.vue';
import IphoneMessagesTab from '@/components/iphone/IphoneMessagesTab.vue';
import IphoneAppsTab from '@/components/iphone/IphoneAppsTab.vue';
import IphoneDevDrawer from '@/components/iphone/IphoneDevDrawer.vue';

type IphoneTab = 'overview' | 'cleanup' | 'backups' | 'photos' | 'messages' | 'apps';
const VALID_TABS: readonly IphoneTab[] = ['overview', 'cleanup', 'backups', 'photos', 'messages', 'apps'];

const { t, te } = useI18n();
const route = useRoute();
const router = useRouter();
const store = useIphoneStore();
const permissions = usePermissionsStore();
const settings = useSettingsStore();
const toasts = useToasts();
const { errorText } = usePackageState();

function iphoneErrorText(err: unknown): string {
  return formatIphoneError(err, t, te, errorText);
}

const busy = ref(false);
const devDrawerOpen = ref(false);
const usbTipOpen = ref(false);
const usbTipRef = ref<HTMLElement | null>(null);

watch([() => store.activeDevice?.udid, () => store.mode], () => {
  usbTipOpen.value = false;
});

function onDocumentPointerDown(event: MouseEvent) {
  if (!usbTipOpen.value) return;
  const root = usbTipRef.value;
  if (root && event.target instanceof Node && !root.contains(event.target)) {
    usbTipOpen.value = false;
  }
}

function onDocumentKeyDown(event: KeyboardEvent) {
  if (usbTipOpen.value && event.key === 'Escape') {
    usbTipOpen.value = false;
  }
}

const activeTab = computed<IphoneTab>({
  get() {
    const raw = String(route.params.tab ?? 'overview') as IphoneTab;
    return VALID_TABS.includes(raw) ? raw : 'overview';
  },
  set(value) {
    void router.replace(`/iphone/${value}`);
  }
});

const tabs = computed<OnTabItem<IphoneTab>[]>(() => {
  const isOffline = store.mode === 'offline';
  return [
    { value: 'overview', label: t('iphone.tabs.overview'), disabled: isOffline },
    { value: 'cleanup', label: t('iphone.tabs.cleanup'), disabled: isOffline },
    { value: 'backups', label: t('iphone.tabs.backups'), count: store.snapshots.length || undefined },
    { value: 'photos', label: t('iphone.tabs.photos'), disabled: isOffline },
    { value: 'messages', label: t('iphone.tabs.messages') },
    { value: 'apps', label: t('iphone.tabs.apps'), disabled: isOffline }
  ];
});

const deviceMenuItems = computed<OnMenuItem[]>(() => {
  const items: OnMenuItem[] = [];
  for (const dev of store.devices) {
    items.push({
      key: `dev:${dev.udid}`,
      label: `${dev.name} (${t(`iphone.connection.${dev.connection}`)})`,
      icon: dev.connection === 'wifi' ? 'lucide:wifi' : 'lucide:usb',
      checked: store.mode === 'device' && store.activeDevice?.udid === dev.udid
    });
  }
  if (store.snapshots.length) {
    items.push({
      key: 'mode:offline',
      label: t('iphone.header.offlineBackupMode'),
      icon: 'lucide:hard-drive',
      separator: items.length > 0,
      checked: store.mode === 'offline'
    });
  }
  items.push({
    key: 'nav:settings',
    label: t('iphone.header.openSettings'),
    icon: 'lucide:sliders-horizontal',
    separator: true
  });
  return items;
});

const headerDeviceLabel = computed(() => {
  if (store.mode === 'offline') return t('iphone.header.offlineBadge');
  return store.activeDevice ? store.activeDevice.name : t('iphone.header.noDevice');
});

const subtitleText = computed(() => {
  if (store.mode === 'offline') {
    return t('iphone.header.offlineSubtitle', {
      device: store.offlineSnapshot?.deviceName ?? t('iphone.header.offlineBadge')
    });
  }
  if (!store.activeDevice) return t('iphone.header.emptySubtitle');
  return t('iphone.header.deviceSubtitle', {
    model: store.activeDevice.modelName,
    ios: store.activeDevice.iosVersion,
    connection: t(`iphone.connection.${store.activeDevice.connection}`)
  });
});

function showFailure(err: unknown) {
  toasts.push({ tone: 'danger', title: t('errors.actionFailed'), description: iphoneErrorText(err) });
}

async function runBusy<T>(fn: () => Promise<T>): Promise<T | undefined> {
  busy.value = true;
  try {
    return await fn();
  } catch (err) {
    showFailure(err);
    return undefined;
  } finally {
    busy.value = false;
  }
}

async function onDeviceMenuSelect(key: string) {
  if (key.startsWith('dev:')) {
    await runBusy(() => store.selectDevice(key.slice(4)));
  } else if (key === 'mode:offline') {
    await runBusy(() => store.enterOfflineBackup());
    if (!['backups', 'messages'].includes(activeTab.value)) activeTab.value = 'backups';
  } else if (key === 'nav:settings') {
    await router.push('/settings/iphone');
  }
}

async function onRecordBattery() {
  const reading = store.overview?.battery;
  if (!reading) {
    toasts.push({ tone: 'warning', title: t('iphone.overview.batteryRecordUnavailable') });
    return;
  }
  const pt = await runBusy(() => store.recordBattery(reading));
  if (pt) toasts.push({ tone: 'success', title: t('iphone.toasts.batteryRecorded') });
}

async function onStartBackup(full: boolean, encrypted: boolean) {
  const path = await runBusy(() => store.startBackup(full, encrypted));
  if (path) {
    toasts.push({
      tone: 'success',
      title: encrypted ? t('iphone.toasts.backupCompleted') : t('iphone.toasts.unencryptedBackupCompleted'),
      description: path
    });
  }
}

async function onExecuteCleanup(categoryIds: string[], targetUdid?: string) {
  const res = await runBusy(() => store.runCleanup(categoryIds, targetUdid));
  if (!res) return;
  if (res.errors.length > 0) {
    toasts.push({
      tone: 'warning',
      title: t('iphone.toasts.cleanupPartial'),
      description: res.errors.join(' · ')
    });
  } else {
    toasts.push({ tone: 'success', title: t('iphone.toasts.cleanupCompleted') });
  }
}

async function onVerifySnapshot(snapshotId: string, passcode?: string) {
  const res = await runBusy(() => store.verifySnapshot(snapshotId, passcode));
  if (res) {
    const passed = res.ok && res.level === 'digest_verified';
    toasts.push({
      tone: passed ? 'success' : 'warning',
      title: passed
        ? t('iphone.toasts.verifyPassed')
        : res.level === 'partial_unverifiable'
          ? t('iphone.toasts.verifyUnverifiable')
          : t('iphone.toasts.verifyIssues')
    });
  }
}

async function onExtractDomain(snapshotId: string, domain: string, passcode?: string) {
  const snap = store.snapshots.find(s => s.id === snapshotId);
  const safeDomain = domain.replace(/[^\p{L}\p{N}._-]+/gu, '_') || 'domain';
  let baseDir: string | null = null;
  if (isTauri()) {
    baseDir = await pickFolder();
    if (!baseDir) return;
  } else {
    baseDir = settings.value?.iphoneBackupRoot ?? snap?.repoPath ?? '~/Desktop';
  }
  const stamp = new Date().toISOString().replace(/[:.]/g, '-').slice(0, 19);
  const nonce = Math.random().toString(36).slice(2, 6);
  const destDir = `${baseDir.replace(/\/+$/, '')}/extracted/${safeDomain}-${stamp}-${nonce}`;
  const count = await runBusy(() => store.extractDomain(snapshotId, domain, destDir, passcode));
  if (count !== undefined) {
    toasts.push({
      tone: 'success',
      title: t('iphone.toasts.domainExtracted', { count }),
      description: destDir
    });
  }
}

async function onExportPhotos(photoIds: string[], mode: IphonePhotoExportMode, targetUdid?: string) {
  const res = await runBusy(() => store.exportPhotos(photoIds, mode, undefined, targetUdid));
  if (!res) return;
  if (res.failedCount > 0) {
    toasts.push({
      tone: 'warning',
      title: t('iphone.toasts.photosPartial', { exported: res.exportedCount, failed: res.failedCount }),
      description: res.failedFiles.slice(0, 3).join(', ') || res.destDir
    });
  } else {
    toasts.push({
      tone: 'success',
      title: t('iphone.toasts.photosArchived', { count: res.exportedCount }),
      description: res.destDir
    });
  }
}

async function onExportMessages(
  source: IphoneMessageSource,
  threadId: string,
  title: string,
  format: IphoneMessageExportFormat,
  includeSourceHeader: boolean
) {
  const snapId = store.activeSnapshot?.id;
  if (!snapId) return;
  const safeName =
    title
      .replace(/[^\p{L}\p{N}_-]+/gu, '_')
      .replace(/^_+|_+$/g, '')
      .slice(0, 64) || 'thread';
  const stamp = new Date().toISOString().replace(/[:.]/g, '-').slice(0, 19);
  const defaultFilename = `${safeName}-${stamp}.${format}`;
  let outputPath: string | null = `~/Desktop/${defaultFilename}`;
  if (isTauri()) {
    outputPath = await pickSavePath(defaultFilename, [format]);
    if (!outputPath) return;
  }
  const res = await runBusy(() =>
    store.exportMessages(
      snapId,
      source,
      threadId,
      title,
      format,
      outputPath,
      includeSourceHeader,
      store.getSnapshotPasscode(snapId)
    )
  );
  if (res) toasts.push({ tone: 'success', title: t('iphone.toasts.messagesExported'), description: res.outputPath });
}

async function onUnlockActiveSnapshot(passcode: string) {
  const snapId = store.activeSnapshot?.id;
  if (!snapId) return;
  await runBusy(() => store.unlockSnapshot(snapId, passcode));
}

async function onUninstallApp(bundleId: string, targetUdid?: string) {
  const ok = await runBusy(() => store.uninstallApp(bundleId, targetUdid));
  if (ok) toasts.push({ tone: 'success', title: t('iphone.toasts.appUninstalled') });
}

async function onPreflightIpa(ipaPath: string) {
  await runBusy(() => store.preflightIpa(ipaPath));
}

async function onBuildRingtone(sourcePath: string, name: string, durationSecs: number) {
  const res = await runBusy(() => store.buildRingtone(sourcePath, name, durationSecs));
  if (res) toasts.push({ tone: 'success', title: t('iphone.toasts.ringtoneBuilt'), description: res.m4rPath });
}

async function onRequestFda() {
  await permissions.guide('full_disk_access').catch(showFailure);
}

// Automatically redirect off device-only tabs whenever async refresh transitions into offline mode.
watch(
  () => store.mode,
  nextMode => {
    if (nextMode === 'offline' && !['backups', 'messages'].includes(activeTab.value)) {
      activeTab.value = 'backups';
    }
  },
  { immediate: true }
);

// Trigger deep cleanup scan or lazy photo enumeration ONLY when visiting the relevant tab,
// including after same-device header refresh clears `store.photos` or `store.cleanupDeepScanned`.
watch(
  [
    activeTab,
    () => store.mode,
    () => store.activeDevice?.udid,
    () => store.activeDevice?.state,
    () => store.loading,
    () => store.photos,
    () => store.photosError,
    () => store.cleanupDeepScanned,
    () => store.cleanupDeepAttempted,
    () => store.cleanupScanning
  ],
  ([tab, mode, udid, state, isLoading, currentPhotos, currentPhotosErr, deepScanned, deepAttempted, scanning]) => {
    if (mode !== 'device' || !udid || state !== 'connected' || isLoading) return;
    if (tab === 'cleanup' && !deepScanned && !deepAttempted && !scanning) {
      void store.rescanCleanup(true, udid).catch(showFailure);
    } else if (tab === 'photos' && !currentPhotos && !store.photosLoading && !currentPhotosErr) {
      void store.loadPhotos(udid);
    }
  },
  { immediate: true }
);

// Reload backup repositories, snapshots, and photos when backup/photo roots change in Settings.
watch(
  [() => settings.value?.iphoneBackupRoot, () => settings.value?.iphonePhotoExportDir],
  ([nextBackup, nextPhoto]) => {
    if (!store.loading && store.hasRootSettingsChanged(nextBackup ?? null, nextPhoto ?? null)) {
      void store.refreshDevices();
    }
  }
);

onMounted(() => {
  document.addEventListener('pointerdown', onDocumentPointerDown);
  document.addEventListener('keydown', onDocumentKeyDown);
  const rootsChanged = store.hasRootSettingsChanged(
    settings.value?.iphoneBackupRoot ?? null,
    settings.value?.iphonePhotoExportDir ?? null
  );
  if ((!store.devices.length && !store.snapshots.length && !store.loading) || (rootsChanged && !store.loading)) {
    void store.refreshDevices();
  }
});

onBeforeUnmount(() => {
  document.removeEventListener('pointerdown', onDocumentPointerDown);
  document.removeEventListener('keydown', onDocumentKeyDown);
});
</script>

<template>
  <div class="flex min-w-0 flex-col pb-24px">
    <OnPageHeader :title="t('iphone.title')">
      <div class="mt-6px flex flex-wrap items-center gap-8px text-13.5px text-ink-secondary">
        <span>{{ subtitleText }}</span>
        <!-- Compact USB 2.0 slow-cable pill with on-demand detail popover (replaces full-width yellow banner) -->
        <span
          v-if="store.mode === 'device' && store.activeDevice?.usbSpeed === 'usb2_slow'"
          ref="usbTipRef"
          class="relative inline-flex"
        >
          <button
            type="button"
            class="inline-flex cursor-pointer items-center gap-5px rounded-full border border-solid border-status-warning-border bg-status-warning-subtle px-9px py-2px text-11.5px font-500 text-status-warning transition-opacity duration-fast hover:opacity-85 outline-none focus-visible:shadow-focus-ring"
            :aria-expanded="usbTipOpen"
            @click="usbTipOpen = !usbTipOpen"
          >
            <OnIcon name="usb" :size="12" />
            <span>{{ t('iphone.banners.usb2Pill') }}</span>
          </button>
          <div
            v-if="usbTipOpen"
            role="status"
            class="absolute left-0 top-[calc(100%+8px)] z-popover w-320px rounded-panel border border-solid border-line-default bg-surface-popover p-12px text-12px leading-[1.55] text-ink-secondary shadow-popover"
          >
            <p class="m-0 text-ink-primary">
              {{ t('iphone.banners.usb2Slow', { model: store.activeDevice.modelName }) }}
            </p>
            <div class="mt-8px flex justify-end">
              <OnButton variant="secondary" size="xs" @click="usbTipOpen = false">
                {{ t('iphone.common.close') }}
              </OnButton>
            </div>
          </div>
        </span>
      </div>

      <template #actions>
        <OnMenu :label="t('iphone.header.switchDevice')" :items="deviceMenuItems" @select="onDeviceMenuSelect">
          <template #trigger="{ attrs }">
            <OnButton v-bind="attrs" variant="secondary" size="sm" icon="smartphone">
              {{ headerDeviceLabel }}
            </OnButton>
          </template>
        </OnMenu>

        <OnButton
          variant="ghost"
          size="sm"
          icon="refresh-cw"
          :loading="store.loading"
          :aria-label="t('iphone.header.refresh')"
          @click="store.refreshDevices()"
        >
          {{ t('iphone.header.refresh') }}
        </OnButton>

        <OnButton
          variant="ghost"
          size="sm"
          icon="square-terminal"
          icon-only
          :title="t('iphone.devDrawer.title')"
          :aria-label="t('iphone.devDrawer.title')"
          @click="devDrawerOpen = true"
        />
      </template>
    </OnPageHeader>

    <!-- Active IPC progress strip -->
    <div
      v-if="store.progress"
      class="mb-12px flex flex-col gap-6px rounded-default border border-solid border-line-subtle bg-surface-card px-14px py-10px"
    >
      <div class="flex items-center justify-between gap-8px text-12px">
        <span class="truncate font-500 text-ink-primary">{{ store.progress.detail }}</span>
        <span class="truncate font-mono text-11.5px text-ink-tertiary">{{ store.progress.protocolCmd }}</span>
      </div>
      <OnProgressMeter :value="store.progress.percent" :label="store.progress.detail" />
    </div>

    <!-- Top-level error banner (visible in all modes, never hidden behind non-empty devices/snapshots) -->
    <div
      v-if="store.error"
      class="mb-14px flex flex-wrap items-center justify-between gap-10px rounded-default border border-solid border-line-subtle bg-status-warning-subtle px-14px py-10px text-12.5px text-ink-primary"
      role="alert"
    >
      <div class="flex min-w-0 flex-1 items-start gap-8px">
        <OnIcon name="triangle-alert" :size="15" class="mt-2px shrink-0 text-status-warning" />
        <span class="min-w-0 break-words">{{ iphoneErrorText(store.error) }}</span>
      </div>
      <OnButton
        variant="secondary"
        size="xs"
        icon="refresh-cw"
        :loading="store.loading"
        @click="store.refreshDevices()"
      >
        {{ t('iphone.header.refresh') }}
      </OnButton>
    </div>

    <!-- Offline backup mode strip -->
    <div
      v-if="store.mode === 'offline'"
      class="mb-14px flex flex-wrap items-center justify-between gap-10px rounded-default border border-solid border-line-subtle bg-status-info-subtle px-14px py-10px text-12.5px text-ink-primary"
      role="status"
    >
      <div class="flex items-center gap-8px">
        <OnIcon name="hard-drive" :size="15" class="text-status-info" />
        <span>{{ t('iphone.banners.offlineMode') }}</span>
      </div>
      <OnButton
        v-if="store.devices.length"
        variant="secondary"
        size="xs"
        @click="runBusy(() => store.selectDevice(store.devices[0]!.udid))"
      >
        {{ t('iphone.banners.returnToDevice') }}
      </OnButton>
    </div>

    <!-- Needs Trust state -->
    <OnCard v-if="store.mode === 'device' && store.activeDevice?.state === 'needs_trust'">
      <OnEmpty
        icon="lucide:lock"
        :title="t('iphone.trust.title', { device: store.activeDevice.name })"
        :description="t('iphone.trust.description')"
      >
        <template #actions>
          <OnButton variant="primary" icon="refresh-cw" @click="store.refreshDevices()">
            {{ t('iphone.trust.retry') }}
          </OnButton>
          <OnButton
            v-if="store.snapshots.length"
            variant="secondary"
            icon="hard-drive"
            @click="
              store.enterOfflineBackup();
              activeTab = 'backups';
            "
          >
            {{ t('iphone.header.offlineBackupMode') }}
          </OnButton>
        </template>
      </OnEmpty>
    </OnCard>

    <!-- Passcode Locked state -->
    <OnCard v-else-if="store.mode === 'device' && store.activeDevice?.state === 'passcode_locked'">
      <OnEmpty
        icon="lucide:key-round"
        :title="t('iphone.passcodeLocked.title', { device: store.activeDevice.name })"
        :description="t('iphone.passcodeLocked.description')"
      >
        <template #actions>
          <OnButton variant="primary" icon="refresh-cw" :loading="store.loading" @click="store.refreshDevices()">
            {{ t('iphone.header.refresh') }}
          </OnButton>
          <OnButton
            v-if="store.snapshots.length"
            variant="secondary"
            icon="hard-drive"
            @click="
              store.enterOfflineBackup();
              activeTab = 'backups';
            "
          >
            {{ t('iphone.header.offlineBackupMode') }}
          </OnButton>
        </template>
      </OnEmpty>
    </OnCard>

    <!-- Disconnected device state -->
    <OnCard v-else-if="store.mode === 'device' && store.activeDevice?.state === 'disconnected'">
      <OnEmpty
        icon="lucide:unplug"
        :title="t('iphone.disconnected.title', { device: store.activeDevice.name })"
        :description="t('iphone.disconnected.description')"
      >
        <template #actions>
          <OnButton variant="primary" icon="refresh-cw" :loading="store.loading" @click="store.refreshDevices()">
            {{ t('iphone.header.refresh') }}
          </OnButton>
          <OnButton
            v-if="store.snapshots.length"
            variant="secondary"
            icon="hard-drive"
            @click="
              store.enterOfflineBackup();
              activeTab = 'backups';
            "
          >
            {{ t('iphone.header.offlineBackupMode') }}
          </OnButton>
        </template>
      </OnEmpty>
    </OnCard>

    <!-- Completely empty state (no device and no snapshots) -->
    <OnCard v-else-if="!store.devices.length && !store.snapshots.length">
      <OnEmpty icon="lucide:smartphone" :title="t('iphone.empty.title')" :description="t('iphone.empty.description')">
        <template #actions>
          <OnButton variant="primary" icon="refresh-cw" :loading="store.loading" @click="store.refreshDevices()">
            {{ t('iphone.header.refresh') }}
          </OnButton>
          <OnButton
            v-if="permissions.fullDiskAccess !== 'granted'"
            variant="secondary"
            icon="lock"
            @click="onRequestFda"
          >
            {{ t('iphone.backups.enableFda') }}
          </OnButton>
          <OnButton variant="secondary" icon="sliders-horizontal" @click="router.push('/settings/iphone')">
            {{ t('iphone.header.openSettings') }}
          </OnButton>
        </template>
      </OnEmpty>
      <div
        v-if="permissions.fullDiskAccess !== 'granted'"
        class="mt-12px rounded-default bg-surface-card-alt px-14px py-10px text-center text-12px text-ink-secondary"
      >
        {{ t('iphone.backups.finderFdaHint') }}
      </div>
    </OnCard>

    <!-- Main 6-tab single-column workspace -->
    <template v-else>
      <div class="mb-18px">
        <OnTabs v-model="activeTab" :items="tabs" :aria-label="t('iphone.title')" />
      </div>

      <IphoneOverviewTab
        v-if="activeTab === 'overview' && store.overview"
        :overview="store.overview"
        :busy="busy"
        @navigate="tab => (activeTab = tab)"
        @record-battery="onRecordBattery"
        @start-backup="onStartBackup(false, settings.value?.iphoneBackupEncrypted ?? true)"
      />

      <IphoneCleanupTab
        v-else-if="activeTab === 'cleanup' && store.cleanupPlan"
        :plan="store.cleanupPlan"
        :apps="store.apps"
        :last-result="store.lastCleanupResult"
        :scanning="store.cleanupScanning"
        :busy="busy"
        @rescan="void store.rescanCleanup(true, undefined, { force: true }).catch(showFailure)"
        @execute="onExecuteCleanup"
        @start-encrypted-backup="onStartBackup(true, true)"
        @open-photos="activeTab = 'photos'"
      />

      <IphoneBackupsTab
        v-else-if="activeTab === 'backups'"
        :repos="store.repos"
        :snapshots="store.snapshots"
        :selected-snapshot-id="store.selectedSnapshotId"
        :domains="store.domains"
        :apps="store.apps"
        :last-verify="store.lastVerify"
        :locked="store.activeSnapshot ? store.isSnapshotLocked(store.activeSnapshot.id) : false"
        :default-encrypted="settings.value?.iphoneBackupEncrypted ?? true"
        :can-start-backup="store.mode === 'device' && store.activeDevice?.state === 'connected'"
        :full-disk-access-granted="permissions.fullDiskAccess === 'granted'"
        :busy="busy"
        @select-snapshot="id => runBusy(() => store.selectSnapshot(id))"
        @unlock-snapshot="(id, code) => runBusy(() => store.unlockSnapshot(id, code))"
        @search-domains="
          (q, code) => {
            if (store.selectedSnapshotId)
              void runBusy(() =>
                store.loadBackupDomains(
                  store.selectedSnapshotId!,
                  q,
                  code ?? store.getSnapshotPasscode(store.selectedSnapshotId!)
                )
              );
          }
        "
        @start-backup="onStartBackup"
        @verify-snapshot="onVerifySnapshot"
        @extract-domain="onExtractDomain"
        @request-fda="onRequestFda"
      />

      <IphonePhotosTab
        v-else-if="activeTab === 'photos' && store.photos"
        :device-udid="store.activeDevice?.udid ?? null"
        :summary="store.photos"
        :last-export="store.lastPhotoExport"
        :busy="busy"
        @export-selected="onExportPhotos"
      />

      <OnCard v-else-if="activeTab === 'photos' && store.photosError">
        <OnEmpty
          icon="lucide:triangle-alert"
          :title="t('iphone.photos.loadFailedTitle')"
          :description="iphoneErrorText(store.photosError)"
        >
          <template #actions>
            <OnButton
              variant="primary"
              icon="refresh-cw"
              :loading="store.photosLoading"
              @click="store.activeDevice && store.loadPhotos(store.activeDevice.udid)"
            >
              {{ t('iphone.photos.retryLoad') }}
            </OnButton>
          </template>
        </OnEmpty>
      </OnCard>

      <IphoneMessagesTab
        v-else-if="activeTab === 'messages'"
        :overview="store.messages"
        :thread-items="store.activeThreadItems"
        :selected-thread="store.activeThreadKey"
        :loaded-thread-key="store.activeThreadItemsKey"
        :thread-error="store.activeThreadError ? iphoneErrorText(store.activeThreadError) : null"
        :last-export="store.lastMessageExport"
        :locked="store.activeSnapshot ? store.isSnapshotLocked(store.activeSnapshot.id) : false"
        :snapshot-id="store.activeSnapshot?.id ?? null"
        :snapshot-name="store.activeSnapshot?.deviceName"
        :can-backup-refresh="store.mode === 'device' && store.activeDevice?.state === 'connected'"
        :busy="busy"
        @unlock-snapshot="onUnlockActiveSnapshot"
        @select-thread="
          (src, tid) => {
            if (store.activeSnapshot)
              void runBusy(() =>
                store.loadThread(
                  store.activeSnapshot!.id,
                  src,
                  tid,
                  store.getSnapshotPasscode(store.activeSnapshot!.id)
                )
              );
          }
        "
        @export-thread="onExportMessages"
        @backup-and-refresh="onStartBackup(false, settings.value?.iphoneBackupEncrypted ?? true)"
      />

      <IphoneAppsTab
        v-else-if="activeTab === 'apps'"
        :device-udid="store.activeDevice?.udid ?? null"
        :apps="store.apps"
        :apps-error="store.appsError ? iphoneErrorText(store.appsError) : null"
        :sandbox-files="store.sandboxFiles"
        :sandbox-loading="store.sandboxLoading"
        :sandbox-error="store.sandboxError ? iphoneErrorText(store.sandboxError) : null"
        :selected-sandbox-bundle="store.sandboxBundleId"
        :last-ipa-preflight="store.lastIpaPreflight"
        :last-ringtone="store.lastRingtone"
        :busy="busy"
        @uninstall-app="onUninstallApp"
        @select-sandbox-app="(bundleId, udid) => store.loadSandbox(bundleId, udid, { force: true })"
        @preflight-ipa="onPreflightIpa"
        @build-ringtone="onBuildRingtone"
        @open-backup-explorer="
          query => {
            activeTab = 'backups';
            if (store.selectedSnapshotId)
              void runBusy(() =>
                store.loadBackupDomains(
                  store.selectedSnapshotId!,
                  query,
                  store.getSnapshotPasscode(store.selectedSnapshotId!)
                )
              );
          }
        "
      />

      <div
        v-else-if="store.loading || (activeTab === 'photos' && store.photosLoading)"
        class="flex items-center justify-center py-40px"
      >
        <OnChip tone="neutral">
          {{
            activeTab === 'photos' && store.photosLoading && !store.loading
              ? t('iphone.photos.loadingList')
              : t('iphone.common.loading')
          }}
        </OnChip>
      </div>

      <OnCard v-else>
        <OnEmpty
          icon="lucide:triangle-alert"
          :title="t('iphone.common.loadFailedTitle')"
          :description="store.error ? iphoneErrorText(store.error) : t('iphone.common.loadFailedDescription')"
        >
          <template #actions>
            <OnButton variant="primary" icon="refresh-cw" :loading="store.loading" @click="store.refreshDevices()">
              {{ t('iphone.header.refresh') }}
            </OnButton>
            <OnButton
              v-if="store.snapshots.length"
              variant="secondary"
              icon="hard-drive"
              @click="
                store.enterOfflineBackup();
                activeTab = 'backups';
              "
            >
              {{ t('iphone.header.offlineBackupMode') }}
            </OnButton>
          </template>
        </OnEmpty>
      </OnCard>
    </template>

    <!-- Slide-over Developer Diagnostics Drawer (only via header button) -->
    <IphoneDevDrawer
      v-model:open="devDrawerOpen"
      :protocol-log="store.protocolLog"
      :syslogs="store.syslogs"
      :port-forwards="store.portForwards"
      :can-forward="store.mode === 'device' && store.activeDevice?.state === 'connected'"
      @clear-syslog="runBusy(() => store.clearSyslog())"
      @add-port-forward="(label, lp, dp) => runBusy(() => store.addPortForward(label, lp, dp))"
      @remove-port-forward="id => runBusy(() => store.removePortForward(id))"
    />
  </div>
</template>
