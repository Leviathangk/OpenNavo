<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import { formatBytes, formatDate } from '@opennavo/shared';
import {
  OnAppIcon,
  OnButton,
  OnCard,
  OnChip,
  OnConfirm,
  OnEmpty,
  OnIcon,
  OnSearchField,
  OnSegmented
} from '@opennavo/ui';
import type { IphoneAppItem, IphoneIpaPreflight, IphoneRingtoneBuildResult, IphoneSandboxFile } from '@/ipc/bindings';
import { useAppLocale } from '@/composables/useAppLocale';
import { useLocalAppsStore } from '@/stores';
import { pickFileByExtensions } from '@/utils/files';
import { localizedCacheHint, resolveIphoneAppIconSrc } from '@/utils/iphoneDisplay';

const props = defineProps<{
  deviceUdid?: string | null;
  apps: IphoneAppItem[];
  appsError?: string | null;
  sandboxFiles: IphoneSandboxFile[];
  sandboxLoading?: boolean;
  sandboxError?: string | null;
  selectedSandboxBundle?: string | null;
  lastIpaPreflight: IphoneIpaPreflight | null;
  lastRingtone: IphoneRingtoneBuildResult | null;
  busy?: boolean;
}>();

const emit = defineEmits<{
  uninstallApp: [bundleId: string, udid?: string];
  selectSandboxApp: [bundleId: string, udid?: string];
  preflightIpa: [ipaPath: string];
  buildRingtone: [sourcePath: string, name: string, durationSecs: number];
  openBackupExplorer: [domainQuery: string];
}>();

const { t, te } = useI18n();
const { appLocale } = useAppLocale();
const localApps = useLocalAppsStore();
const fmtBytes = (bytes: number) => formatBytes(bytes, { locale: appLocale.value });

type SubTab = 'apps' | 'files' | 'ringtone';
type AppSortKey = 'size' | 'name';

const subTab = ref<SubTab>('apps');
const appQuery = ref('');
const appSort = ref<AppSortKey>('size');

const subTabOptions = computed(() => [
  { value: 'apps' as const, label: t('iphone.apps.subTabs.apps') },
  { value: 'files' as const, label: t('iphone.apps.subTabs.files') },
  { value: 'ringtone' as const, label: t('iphone.apps.subTabs.ringtone') }
]);

const sortOptions = computed(() => [
  { value: 'size' as const, label: t('iphone.apps.sortBySize') },
  { value: 'name' as const, label: t('iphone.apps.sortByName') }
]);

function appIconSrc(app: IphoneAppItem): string | null {
  return resolveIphoneAppIconSrc(app.bundleId, app.iconPath, localApps.findByBundleId);
}

function appCacheHint(app: IphoneAppItem): string | null {
  return localizedCacheHint(app.bundleId, app.inAppCacheHint, t, te);
}

const maxAppTotalBytes = computed(() =>
  props.apps.reduce((max, app) => Math.max(max, app.dataBytes + app.binaryBytes), 1)
);

const filteredApps = computed(() => {
  const q = appQuery.value.trim().toLowerCase();
  const list = q
    ? props.apps.filter(a => a.name.toLowerCase().includes(q) || a.bundleId.toLowerCase().includes(q))
    : [...props.apps];
  if (appSort.value === 'name') {
    list.sort((a, b) => a.name.localeCompare(b.name, appLocale.value));
  } else {
    list.sort((a, b) => b.dataBytes + b.binaryBytes - (a.dataBytes + a.binaryBytes));
  }
  return list;
});

// Careful uninstall confirmation bound to the exact target device UDID.
const uninstallTarget = ref<{ app: IphoneAppItem; udid: string | undefined } | null>(null);
const uninstallOpen = computed({
  get: () => uninstallTarget.value !== null,
  set: value => {
    if (!value) uninstallTarget.value = null;
  }
});

function confirmUninstall() {
  if (!uninstallTarget.value) return;
  const { app, udid } = uninstallTarget.value;
  uninstallTarget.value = null;
  emit('uninstallApp', app.bundleId, udid);
}

// File sharing apps
const sharedApps = computed(() => props.apps.filter(a => a.fileSharing));
const selectedBundleId = ref<string>(props.selectedSandboxBundle || sharedApps.value[0]?.bundleId || '');

watch(
  () => props.deviceUdid,
  () => {
    uninstallTarget.value = null;
    selectedBundleId.value = '';
    appQuery.value = '';
  }
);

watch(
  () => props.selectedSandboxBundle,
  bundle => {
    if (bundle && sharedApps.value.some(a => a.bundleId === bundle)) {
      selectedBundleId.value = bundle;
    }
  }
);

watch(
  [subTab, sharedApps],
  ([tab, list]) => {
    if (props.selectedSandboxBundle && list.some(a => a.bundleId === props.selectedSandboxBundle)) {
      selectedBundleId.value = props.selectedSandboxBundle;
    } else if (!list.some(a => a.bundleId === selectedBundleId.value)) {
      selectedBundleId.value = list[0]?.bundleId ?? '';
    }
    if (tab !== 'files') return;
    const target = selectedBundleId.value || list[0]?.bundleId || '';
    if (target && target !== props.selectedSandboxBundle) {
      emit('selectSandboxApp', target, props.deviceUdid ?? undefined);
    }
  },
  { immediate: true }
);

function pickSandboxApp(bundleId: string) {
  selectedBundleId.value = bundleId;
  emit('selectSandboxApp', bundleId, props.deviceUdid ?? undefined);
}

// IPA preflight
const ipaPath = ref('~/Downloads/OpenNavo-Beta.ipa');

async function chooseIpaFile() {
  const picked = await pickFileByExtensions('IPA', ['ipa'], '~/Downloads/OpenNavo-Beta.ipa');
  if (picked) ipaPath.value = picked;
}

// Experimental ringtone studio
const ringtoneSource = ref('~/Music/Morning-Chime.m4a');
const ringtoneName = ref('Morning Chime');
const ringtoneDuration = ref(28);
const waveformBars = [24, 42, 68, 52, 86, 94, 62, 74, 88, 56, 44, 78, 92, 64, 50, 38, 72, 82, 58, 40, 30, 48, 66, 36];

async function chooseAudioFile() {
  const picked = await pickFileByExtensions(
    'Audio',
    ['mp3', 'm4a', 'wav', 'aac', 'flac', 'aiff'],
    '~/Music/Morning-Chime.m4a'
  );
  if (picked) {
    ringtoneSource.value = picked;
    const base = picked
      .split('/')
      .pop()
      ?.replace(/\.[^.]+$/, '');
    if (base) ringtoneName.value = base;
  }
}
</script>

<template>
  <div class="flex flex-col gap-14px">
    <div class="flex flex-wrap items-center justify-between gap-10px">
      <OnSegmented v-model="subTab" size="sm" :options="subTabOptions" :aria-label="t('iphone.tabs.apps')" />
      <OnChip v-if="subTab === 'ringtone'" size="sm" tone="warning">
        {{ t('iphone.apps.ringtone.experimentalBadge') }}
      </OnChip>
    </div>

    <!-- Sub-tab 1: Installed Apps + .ipa preflight -->
    <template v-if="subTab === 'apps'">
      <div
        class="flex items-start gap-10px rounded-default border border-solid border-line-subtle bg-surface-card-alt px-14px py-9px text-12px leading-[1.5] text-ink-secondary"
      >
        <OnIcon name="info" :size="14" class="mt-2px shrink-0 text-status-info" />
        <span>{{ t('iphone.apps.noReinstallNotice') }}</span>
      </div>

      <!-- Search + Sort toolbar -->
      <div v-if="apps.length" class="flex flex-wrap items-center justify-between gap-10px">
        <div class="min-w-220px flex-1 max-w-360px">
          <OnSearchField v-model="appQuery" :placeholder="t('iphone.apps.searchPlaceholder')" />
        </div>
        <div class="flex items-center gap-10px">
          <span class="text-12px tabular-nums text-ink-tertiary">
            {{ t('iphone.apps.appCount', { count: filteredApps.length }) }}
          </span>
          <OnSegmented v-model="appSort" size="sm" :options="sortOptions" :aria-label="t('iphone.apps.sortLabel')" />
        </div>
      </div>

      <OnCard padding="none">
        <ul v-if="filteredApps.length" class="m-0 list-none p-0">
          <li
            v-for="app in filteredApps"
            :key="app.bundleId"
            class="flex flex-wrap items-center justify-between gap-12px border-b border-b-solid border-line-subtle px-18px py-12px last:border-b-0"
          >
            <div class="flex min-w-0 flex-1 items-start gap-12px">
              <OnAppIcon
                kind="mas"
                :token="app.bundleId"
                :name="app.name"
                :src="appIconSrc(app)"
                :size="32"
                class="mt-1px shrink-0 overflow-hidden rounded-app-icon"
              />
              <div class="min-w-0 flex-1">
                <div class="flex flex-wrap items-center gap-8px">
                  <span class="truncate text-13.5px font-600 text-ink-primary">{{ app.name }}</span>
                  <span class="font-mono text-11.5px text-ink-tertiary">{{ app.version }}</span>
                  <OnChip v-if="app.fileSharing" size="sm" tone="info">
                    {{ t('iphone.apps.fileSharingBadge') }}
                  </OnChip>
                </div>
                <div class="mt-2px truncate font-mono text-11.5px text-ink-tertiary">{{ app.bundleId }}</div>
                <div class="mt-5px h-4px max-w-280px overflow-hidden rounded-full bg-surface-chip">
                  <div
                    class="h-full rounded-full bg-brand-coral/80"
                    :style="{
                      width: `${Math.max(4, Math.round(((app.dataBytes + app.binaryBytes) / maxAppTotalBytes) * 100))}%`
                    }"
                  ></div>
                </div>
                <div v-if="appCacheHint(app)" class="mt-4px text-11.5px text-ink-secondary">
                  {{ t('iphone.apps.cacheHint', { hint: appCacheHint(app) }) }}
                </div>
              </div>
            </div>

            <div class="flex shrink-0 flex-wrap items-center gap-12px">
              <div class="text-right tabular-nums">
                <div class="text-13px font-600 text-ink-primary">{{ fmtBytes(app.dataBytes) }}</div>
                <div class="text-11.5px text-ink-tertiary">
                  {{ t('iphone.apps.binarySize', { size: fmtBytes(app.binaryBytes) }) }}
                </div>
              </div>
              <OnButton variant="secondary" size="xs" @click="emit('openBackupExplorer', app.bundleId)">
                {{ t('iphone.apps.exportBackupData') }}
              </OnButton>
              <OnButton
                variant="ghost"
                size="xs"
                icon="trash-2"
                :disabled="busy"
                @click="uninstallTarget = { app, udid: props.deviceUdid ?? undefined }"
              >
                {{ t('iphone.apps.uninstall') }}
              </OnButton>
            </div>
          </li>
        </ul>
        <OnEmpty v-else-if="apps.length" icon="lucide:search" :title="t('iphone.apps.noSearchMatch')" />
        <OnEmpty
          v-else
          icon="lucide:package"
          :title="t('iphone.apps.emptyApps')"
          :description="appsError ?? undefined"
        />
      </OnCard>

      <!-- Signed .ipa Preflight Card -->
      <OnCard>
        <div class="flex flex-wrap items-center justify-between gap-10px">
          <div class="min-w-0 flex-1">
            <h3 class="m-0 text-14px font-600 text-ink-primary">{{ t('iphone.apps.ipa.title') }}</h3>
            <p class="m-0 mt-2px text-12px text-ink-tertiary">{{ t('iphone.apps.ipa.subtitle') }}</p>
          </div>
          <div class="flex flex-wrap items-center gap-6px">
            <input
              v-model="ipaPath"
              type="text"
              :placeholder="t('iphone.apps.ipa.pathPlaceholder')"
              :aria-label="t('iphone.apps.ipa.pathPlaceholder')"
              class="h-30px w-220px rounded-small border border-solid border-line-default bg-surface-control px-8px font-mono text-12px text-ink-primary outline-none focus-visible:shadow-focus-ring"
            />
            <OnButton variant="ghost" size="sm" icon="folder" @click="chooseIpaFile">
              {{ t('iphone.apps.chooseFile') }}
            </OnButton>
            <OnButton
              variant="secondary"
              size="sm"
              icon="shield-check"
              :disabled="busy || !ipaPath.trim()"
              @click="emit('preflightIpa', ipaPath.trim())"
            >
              {{ t('iphone.apps.ipa.preflightAction') }}
            </OnButton>
          </div>
        </div>

        <div
          v-if="lastIpaPreflight"
          class="mt-12px flex flex-wrap items-center justify-between gap-10px rounded-default border border-solid border-line-subtle bg-surface-card-alt px-12px py-10px text-12px"
        >
          <div>
            <div class="font-600 text-ink-primary">
              {{ lastIpaPreflight.appName }} · {{ lastIpaPreflight.version }} ({{ lastIpaPreflight.bundleId }})
            </div>
            <div class="mt-2px text-ink-secondary">
              {{
                t('iphone.apps.ipa.signerLine', {
                  signer: lastIpaPreflight.signerName ?? t('iphone.apps.ipa.unsigned'),
                  size: fmtBytes(lastIpaPreflight.sizeBytes)
                })
              }}
            </div>
            <div v-if="lastIpaPreflight.warnings.length" class="mt-4px font-mono text-11.5px text-status-warning">
              {{ lastIpaPreflight.warnings.join(' · ') }}
            </div>
          </div>
          <OnChip size="sm" :tone="lastIpaPreflight.valid ? 'info' : 'warning'">
            {{ lastIpaPreflight.valid ? t('iphone.apps.ipa.valid') : t('iphone.apps.ipa.invalid') }}
          </OnChip>
        </div>
      </OnCard>
    </template>

    <!-- Sub-tab 2: File Sharing -->
    <template v-else-if="subTab === 'files'">
      <div class="grid grid-cols-[240px_minmax(0,1fr)] gap-14px max-[900px]:grid-cols-1">
        <OnCard padding="none">
          <div class="border-b border-b-solid border-line-subtle px-14px py-10px text-12px font-600 text-ink-tertiary">
            {{ t('iphone.apps.files.appsHeader') }}
          </div>
          <div v-if="sharedApps.length" class="flex flex-col">
            <button
              v-for="app in sharedApps"
              :key="app.bundleId"
              type="button"
              class="flex w-full cursor-pointer items-center justify-between gap-8px border-0 border-b border-b-solid border-line-subtle bg-transparent px-14px py-10px text-left text-13px last:border-b-0 outline-none focus-visible:shadow-focus-ring"
              :class="
                selectedBundleId === app.bundleId
                  ? 'bg-component-item-active font-600 text-ink-primary'
                  : 'text-ink-secondary hover:bg-surface-card-alt'
              "
              @click="pickSandboxApp(app.bundleId)"
            >
              <span class="flex min-w-0 items-center gap-8px">
                <OnAppIcon
                  kind="mas"
                  :token="app.bundleId"
                  :name="app.name"
                  :src="appIconSrc(app)"
                  :size="24"
                  class="shrink-0 overflow-hidden rounded-app-icon"
                />
                <span class="truncate">{{ app.name }}</span>
              </span>
              <span class="shrink-0 text-11.5px tabular-nums text-ink-tertiary">{{ fmtBytes(app.dataBytes) }}</span>
            </button>
          </div>
          <OnEmpty v-else icon="lucide:folder" :title="t('iphone.apps.files.noSharedApps')" />
        </OnCard>

        <OnCard padding="none">
          <div class="border-b border-b-solid border-line-subtle px-16px py-12px text-13.5px font-600 text-ink-primary">
            {{ t('iphone.apps.files.containerHeader') }}
          </div>
          <div v-if="sandboxLoading" class="flex items-center justify-center py-36px">
            <OnChip tone="neutral">{{ t('iphone.apps.files.loading') }}</OnChip>
          </div>
          <ul v-else-if="sandboxFiles.length" class="m-0 list-none p-0">
            <li
              v-for="file in sandboxFiles"
              :key="file.relativePath"
              class="flex flex-wrap items-center justify-between gap-10px border-b border-b-solid border-line-subtle px-16px py-10px text-12.5px last:border-b-0"
            >
              <div class="flex min-w-0 flex-1 items-center gap-8px">
                <OnIcon :name="file.isDir ? 'folder' : 'file'" :size="15" class="shrink-0 text-ink-tertiary" />
                <div class="min-w-0">
                  <div class="truncate font-mono text-ink-primary">{{ file.name }}</div>
                  <div class="truncate font-mono text-11px text-ink-tertiary">{{ file.relativePath }}</div>
                </div>
              </div>
              <div class="flex shrink-0 items-center gap-12px text-12px tabular-nums text-ink-secondary">
                <span>{{ fmtBytes(file.sizeBytes) }}</span>
                <span v-if="file.modifiedAt != null" class="text-ink-tertiary">
                  {{ formatDate(file.modifiedAt * 1000, { locale: appLocale }) }}
                </span>
              </div>
            </li>
          </ul>
          <OnEmpty
            v-else-if="sandboxError"
            icon="lucide:triangle-alert"
            :title="t('iphone.apps.files.loadFailedTitle')"
            :description="sandboxError"
          />
          <OnEmpty v-else icon="lucide:folder" :title="t('iphone.apps.files.emptyContainer')" />
        </OnCard>
      </div>
    </template>

    <!-- Sub-tab 3: Experimental Ringtone (.m4r) Studio -->
    <template v-else>
      <div
        class="flex items-start gap-10px rounded-default border border-solid border-line-subtle bg-status-warning-subtle px-14px py-10px text-12.5px leading-[1.5] text-ink-primary"
        role="status"
      >
        <OnIcon name="triangle-alert" :size="15" class="mt-2px shrink-0 text-status-warning" />
        <span>{{ t('iphone.apps.ringtone.experimentalDisclaimer') }}</span>
      </div>

      <OnCard>
        <div class="grid grid-cols-2 gap-14px max-[760px]:grid-cols-1">
          <div class="flex flex-col gap-10px">
            <label class="flex flex-col gap-4px text-12px text-ink-secondary">
              <span>{{ t('iphone.apps.ringtone.sourceLabel') }}</span>
              <div class="flex items-center gap-6px">
                <input
                  v-model="ringtoneSource"
                  type="text"
                  class="h-32px min-w-0 flex-1 rounded-small border border-solid border-line-default bg-surface-control px-10px font-mono text-12.5px text-ink-primary outline-none focus-visible:shadow-focus-ring"
                />
                <OnButton variant="secondary" size="sm" icon="folder" @click="chooseAudioFile">
                  {{ t('iphone.apps.chooseFile') }}
                </OnButton>
              </div>
            </label>
            <label class="flex flex-col gap-4px text-12px text-ink-secondary">
              <span>{{ t('iphone.apps.ringtone.nameLabel') }}</span>
              <input
                v-model="ringtoneName"
                type="text"
                class="h-32px rounded-small border border-solid border-line-default bg-surface-control px-10px text-12.5px text-ink-primary outline-none focus-visible:shadow-focus-ring"
              />
            </label>
            <label class="flex flex-col gap-4px text-12px text-ink-secondary">
              <span>{{ t('iphone.apps.ringtone.durationLabel', { seconds: ringtoneDuration }) }}</span>
              <input
                v-model.number="ringtoneDuration"
                type="range"
                min="5"
                max="30"
                step="1"
                class="w-full accent-[var(--on-brand-coral)]"
              />
            </label>
            <div class="pt-4px">
              <OnButton
                variant="primary"
                size="sm"
                icon="file-audio"
                :loading="busy"
                :disabled="busy || !ringtoneName.trim() || !ringtoneSource.trim()"
                @click="emit('buildRingtone', ringtoneSource.trim(), ringtoneName.trim(), ringtoneDuration)"
              >
                {{ t('iphone.apps.ringtone.buildAction') }}
              </OnButton>
            </div>
          </div>

          <div
            class="flex flex-col justify-between rounded-default border border-solid border-line-subtle bg-surface-inset p-16px"
          >
            <div class="flex items-center justify-between text-12px text-ink-tertiary">
              <span>{{ t('iphone.apps.ringtone.waveformLabel') }}</span>
              <span class="tabular-nums">{{ t('iphone.apps.ringtone.maxDuration') }}</span>
            </div>
            <div class="my-16px flex h-76px items-end justify-between gap-4px" aria-hidden="true">
              <span
                v-for="(bar, idx) in waveformBars"
                :key="idx"
                class="flex-1 rounded-full transition-colors"
                :class="
                  idx < Math.round((ringtoneDuration / 30) * waveformBars.length) ? 'bg-brand-coral' : 'bg-surface-chip'
                "
                :style="{ height: `${bar}%` }"
              ></span>
            </div>
            <div class="text-11.5px text-ink-tertiary">
              {{ t('iphone.apps.ringtone.afconvertNote') }}
            </div>
          </div>
        </div>

        <div
          v-if="lastRingtone"
          class="mt-14px rounded-default border border-solid border-line-subtle bg-surface-card-alt p-12px text-12.5px"
          role="status"
        >
          <div class="font-600 text-ink-primary">
            {{ t('iphone.apps.ringtone.resultTitle', { name: lastRingtone.name }) }}
          </div>
          <div class="mt-4px truncate font-mono text-11.5px text-ink-secondary">{{ lastRingtone.m4rPath }}</div>
          <div v-if="lastRingtone.fallbackReason" class="mt-6px text-12px text-ink-secondary">
            {{ t('iphone.apps.ringtone.garagebandFallback') }}
          </div>
        </div>
      </OnCard>
    </template>

    <!-- Careful App Uninstall Confirmation -->
    <OnConfirm
      v-model:open="uninstallOpen"
      tone="danger"
      :title="t('iphone.apps.uninstallConfirm.title', { name: uninstallTarget?.app.name ?? '' })"
      :description="t('iphone.apps.uninstallConfirm.body')"
      :confirm-label="t('iphone.apps.uninstallConfirm.confirm')"
      :loading="busy"
      @confirm="confirmUninstall"
    />
  </div>
</template>
