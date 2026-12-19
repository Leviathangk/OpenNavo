<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import { formatBytes, formatDate, formatRelativeTime } from '@opennavo/shared';
import { OnAppIcon, OnButton, OnCard, OnChip, OnEmpty, OnIcon, OnSearchField } from '@opennavo/ui';
import type {
  IphoneAppItem,
  IphoneBackupDomainEntry,
  IphoneBackupRepo,
  IphoneBackupSnapshot,
  IphoneBackupVerifyResult
} from '@/ipc/bindings';
import { useAppLocale } from '@/composables/useAppLocale';
import { useLocalAppsStore } from '@/stores';
import { formatBackupDomain, resolveIphoneAppIconSrc } from '@/utils/iphoneDisplay';

const props = defineProps<{
  repos: IphoneBackupRepo[];
  snapshots: IphoneBackupSnapshot[];
  selectedSnapshotId: string | null;
  domains: IphoneBackupDomainEntry[];
  apps?: IphoneAppItem[];
  lastVerify: IphoneBackupVerifyResult | null;
  locked?: boolean;
  defaultEncrypted?: boolean;
  canStartBackup: boolean;
  fullDiskAccessGranted: boolean;
  busy?: boolean;
}>();

const emit = defineEmits<{
  selectSnapshot: [snapshotId: string];
  unlockSnapshot: [snapshotId: string, passcode: string];
  searchDomains: [query: string, passcode?: string];
  startBackup: [full: boolean, encrypted: boolean];
  verifySnapshot: [snapshotId: string, passcode?: string];
  extractDomain: [snapshotId: string, domain: string, passcode?: string];
  requestFda: [];
}>();

const { t, te } = useI18n();
const { appLocale } = useAppLocale();
const localApps = useLocalAppsStore();
const fmtBytes = (bytes: number) => formatBytes(bytes, { locale: appLocale.value });

const searchQuery = ref('');
const passcode = ref('');
const encryptedBackup = ref(props.defaultEncrypted ?? true);
let searchDebounceTimer: ReturnType<typeof setTimeout> | null = null;

watch(
  () => props.defaultEncrypted,
  value => {
    if (value !== undefined) encryptedBackup.value = value;
  }
);

const primaryRepo = computed(() => props.repos.find(r => r.isDefault) ?? props.repos[0] ?? null);
const activeSnapshot = computed(
  () => props.snapshots.find(s => s.id === props.selectedSnapshotId) ?? props.snapshots[0] ?? null
);

const appsByBundle = computed(() => {
  const map = new Map<string, IphoneAppItem>();
  for (const app of props.apps ?? []) {
    map.set(app.bundleId, app);
  }
  return map;
});

const domainRows = computed(() =>
  props.domains.map(entry => {
    const formatted = formatBackupDomain(entry.domain, entry.kind, props.apps ?? [], t, te);
    const matchedApp = formatted.bundleId ? appsByBundle.value.get(formatted.bundleId) : undefined;
    const iconSrc = formatted.bundleId
      ? resolveIphoneAppIconSrc(formatted.bundleId, matchedApp?.iconPath, localApps.findByBundleId)
      : null;
    return { entry, ...formatted, iconSrc };
  })
);

function clearSearchTimer() {
  if (searchDebounceTimer) {
    clearTimeout(searchDebounceTimer);
    searchDebounceTimer = null;
  }
}

watch(
  () => props.selectedSnapshotId,
  () => {
    clearSearchTimer();
    searchQuery.value = '';
    passcode.value = '';
  }
);

onBeforeUnmount(clearSearchTimer);

function onSearch(value: string) {
  searchQuery.value = value;
  clearSearchTimer();
  if (!value.trim()) {
    emit('searchDomains', '', passcode.value || undefined);
    return;
  }
  searchDebounceTimer = setTimeout(() => {
    searchDebounceTimer = null;
    emit('searchDomains', searchQuery.value, passcode.value || undefined);
  }, 280);
}

function onSelect(snapshotId: string) {
  passcode.value = '';
  emit('selectSnapshot', snapshotId);
}

function onUnlock() {
  if (!activeSnapshot.value || !passcode.value) return;
  emit('unlockSnapshot', activeSnapshot.value.id, passcode.value);
}
</script>

<template>
  <div class="flex flex-col gap-16px">
    <!-- External SSD repo summary & backup trigger bar -->
    <OnCard>
      <div class="flex flex-wrap items-center justify-between gap-14px">
        <div class="min-w-0 flex-1">
          <div class="flex flex-wrap items-center gap-8px">
            <OnIcon name="hard-drive" :size="16" class="text-ink-secondary" />
            <span class="text-14px font-600 text-ink-primary">
              {{ primaryRepo ? primaryRepo.label : t('iphone.backups.defaultRepo') }}
            </span>
            <OnChip v-if="primaryRepo" size="sm" :tone="primaryRepo.online ? 'success' : 'warning'" dot>
              {{ primaryRepo.online ? t('iphone.overview.repoOnline') : t('iphone.overview.repoOffline') }}
            </OnChip>
            <OnChip size="sm" :tone="encryptedBackup ? 'info' : 'neutral'" icon="lock">
              {{ encryptedBackup ? t('iphone.backups.encryptedOn') : t('iphone.backups.encryptedOff') }}
            </OnChip>
          </div>
          <div
            v-if="primaryRepo"
            class="mt-4px truncate font-mono text-12px text-ink-tertiary"
            :title="primaryRepo.path"
          >
            {{ primaryRepo.path }} ·
            {{
              t('iphone.backups.repoSpace', {
                free: fmtBytes(primaryRepo.freeBytes),
                total: fmtBytes(primaryRepo.totalBytes)
              })
            }}
          </div>
        </div>

        <div class="flex flex-wrap items-center gap-8px">
          <OnButton variant="ghost" size="sm" icon="lock" @click="encryptedBackup = !encryptedBackup">
            {{ encryptedBackup ? t('iphone.backups.toggleEncryptOn') : t('iphone.backups.toggleEncryptOff') }}
          </OnButton>
          <OnButton
            variant="secondary"
            size="sm"
            :disabled="!canStartBackup || busy || (primaryRepo ? !primaryRepo.online : false)"
            @click="emit('startBackup', true, encryptedBackup)"
          >
            {{ t('iphone.backups.fullBackup') }}
          </OnButton>
          <OnButton
            variant="primary"
            size="sm"
            icon="hard-drive"
            :loading="busy"
            :disabled="!canStartBackup || busy || (primaryRepo ? !primaryRepo.online : false)"
            @click="emit('startBackup', false, encryptedBackup)"
          >
            {{ t('iphone.backups.incrementalBackup') }}
          </OnButton>
        </div>
      </div>

      <div
        v-if="primaryRepo && !primaryRepo.online"
        class="mt-12px flex items-center gap-8px rounded-default bg-status-warning-subtle px-12px py-8px text-12px text-ink-primary"
        role="status"
      >
        <OnIcon name="triangle-alert" :size="14" class="shrink-0 text-status-warning" />
        <span>{{ t('iphone.backups.mountGuardWarning', { path: primaryRepo.path }) }}</span>
      </div>

      <div
        v-if="!fullDiskAccessGranted"
        class="mt-12px flex flex-wrap items-center justify-between gap-10px rounded-default bg-surface-card-alt px-12px py-8px text-12px text-ink-secondary"
      >
        <span>{{ t('iphone.backups.finderFdaHint') }}</span>
        <OnButton variant="secondary" size="xs" icon="lock" @click="emit('requestFda')">
          {{ t('iphone.backups.enableFda') }}
        </OnButton>
      </div>
    </OnCard>

    <!-- Master-detail snapshots + Backup Domain Explorer -->
    <div v-if="snapshots.length" class="grid grid-cols-[290px_minmax(0,1fr)] gap-16px max-[960px]:grid-cols-1">
      <!-- Left: Snapshot list -->
      <div class="flex flex-col gap-8px">
        <div class="px-2px text-12px font-600 text-ink-tertiary">
          {{ t('iphone.backups.snapshotsHeader', { count: snapshots.length }) }}
        </div>
        <button
          v-for="snap in snapshots"
          :key="snap.id"
          type="button"
          class="w-full cursor-pointer rounded-big border border-solid p-14px text-left transition-colors duration-fast ease-standard outline-none focus-visible:shadow-focus-ring"
          :class="
            activeSnapshot?.id === snap.id
              ? 'border-brand-coral bg-surface-card'
              : 'border-line-subtle bg-surface-card hover:border-line-strong'
          "
          @click="onSelect(snap.id)"
        >
          <div class="flex items-center justify-between gap-8px">
            <span class="truncate text-13.5px font-600 text-ink-primary">{{ snap.deviceName }}</span>
            <OnChip size="sm" :tone="snap.source === 'opennavo' ? 'info' : 'neutral'">
              {{ t(`iphone.backups.source.${snap.source}`) }}
            </OnChip>
          </div>
          <div class="mt-4px flex flex-wrap items-center gap-6px text-12px text-ink-secondary tabular-nums">
            <span>{{ t('iphone.common.iosVersion', { version: snap.iosVersion }) }}</span>
            <span>·</span>
            <span>{{ fmtBytes(snap.sizeBytes) }}</span>
          </div>
          <div class="mt-6px flex flex-wrap items-center justify-between gap-6px text-11.5px text-ink-tertiary">
            <span>{{ formatDate(snap.createdAt * 1000, { locale: appLocale }) }}</span>
            <div class="flex items-center gap-6px">
              <OnChip v-if="snap.encrypted" size="sm" tone="neutral" icon="lock">
                {{ snap.locked ? t('iphone.backups.locked') : t('iphone.backups.unlocked') }}
              </OnChip>
              <OnChip v-if="snap.verifiedAt" size="sm" tone="success">
                {{ t('iphone.backups.verified') }}
              </OnChip>
            </div>
          </div>
        </button>
      </div>

      <!-- Right: Backup Domain Explorer -->
      <OnCard padding="none">
        <div
          class="flex flex-wrap items-center justify-between gap-10px border-b border-b-solid border-line-subtle px-18px py-14px"
        >
          <div class="min-w-0 flex-1">
            <div class="text-14px font-600 text-ink-primary">
              {{
                activeSnapshot
                  ? t('iphone.backups.explorerTitle', { device: activeSnapshot.deviceName })
                  : t('iphone.backups.explorerFallback')
              }}
            </div>
            <div v-if="activeSnapshot" class="mt-2px truncate font-mono text-11.5px text-ink-tertiary">
              {{ activeSnapshot.backupPath }}
            </div>
          </div>
          <div class="flex flex-wrap items-center gap-8px">
            <OnButton
              v-if="activeSnapshot"
              variant="secondary"
              size="sm"
              icon="shield-check"
              :disabled="busy"
              @click="emit('verifySnapshot', activeSnapshot.id, passcode || undefined)"
            >
              {{ t('iphone.backups.verifySha256') }}
            </OnButton>
          </div>
        </div>

        <div
          class="flex flex-wrap items-center gap-10px border-b border-b-solid border-line-subtle bg-surface-card-alt px-18px py-10px"
        >
          <div class="min-w-200px flex-1">
            <OnSearchField
              :model-value="searchQuery"
              :placeholder="t('iphone.backups.searchPlaceholder')"
              @update:model-value="onSearch"
            />
          </div>
          <div v-if="activeSnapshot?.encrypted" class="flex items-center gap-6px">
            <input
              v-model="passcode"
              type="password"
              :placeholder="t('iphone.backups.passcodePlaceholder')"
              :aria-label="t('iphone.backups.passcodePlaceholder')"
              class="h-32px w-190px rounded-small border border-solid border-line-default bg-surface-control px-10px text-12.5px text-ink-primary outline-none focus-visible:shadow-focus-ring"
              @keydown.enter.prevent="onUnlock"
            />
            <OnButton
              v-if="locked || activeSnapshot.locked"
              variant="secondary"
              size="sm"
              icon="lock"
              :disabled="!passcode || busy"
              @click="onUnlock"
            >
              {{ t('iphone.backups.unlockAction') }}
            </OnButton>
          </div>
        </div>

        <div
          v-if="lastVerify && activeSnapshot && lastVerify.snapshotId === activeSnapshot.id"
          class="flex flex-wrap items-center gap-8px border-b border-b-solid border-line-subtle px-18px py-8px text-12px text-ink-primary"
          :class="
            lastVerify.ok && lastVerify.level === 'digest_verified'
              ? 'bg-status-success-subtle'
              : 'bg-status-warning-subtle'
          "
          role="status"
        >
          <OnIcon
            :name="lastVerify.ok && lastVerify.level === 'digest_verified' ? 'circle-check' : 'triangle-alert'"
            :size="14"
            :class="
              lastVerify.ok && lastVerify.level === 'digest_verified' ? 'text-status-success' : 'text-status-warning'
            "
          />
          <span>
            {{
              lastVerify.level === 'partial_unverifiable'
                ? t('iphone.backups.verifySummaryPartial', {
                    checked: lastVerify.checkedFiles,
                    digest: lastVerify.digestVerifiedFiles,
                    sizeOnly: lastVerify.sizeOnlyFiles,
                    unverifiable: lastVerify.unverifiableFiles,
                    time: formatRelativeTime(lastVerify.verifiedAt * 1000, { locale: appLocale })
                  })
                : t('iphone.backups.verifySummary', {
                    checked: lastVerify.checkedFiles,
                    missing: lastVerify.missingFiles,
                    corrupted: lastVerify.corruptedFiles,
                    time: formatRelativeTime(lastVerify.verifiedAt * 1000, { locale: appLocale })
                  })
            }}
          </span>
        </div>

        <ul v-if="domainRows.length" class="m-0 list-none p-0">
          <li
            v-for="row in domainRows"
            :key="row.entry.domain"
            class="flex flex-wrap items-center justify-between gap-12px border-b border-b-solid border-line-subtle px-18px py-12px last:border-b-0"
          >
            <div class="flex min-w-0 flex-1 items-start gap-10px">
              <OnAppIcon
                v-if="row.bundleId"
                kind="mas"
                :token="row.bundleId"
                :name="row.title"
                :src="row.iconSrc"
                :size="28"
                class="mt-1px shrink-0 overflow-hidden rounded-app-icon"
              />
              <div
                v-else
                class="mt-1px grid h-28px w-28px shrink-0 place-items-center rounded-app-icon bg-surface-chip text-ink-secondary"
              >
                <OnIcon :name="row.icon" :size="15" />
              </div>

              <div class="min-w-0 flex-1">
                <div class="flex flex-wrap items-center gap-8px">
                  <span class="truncate text-13.5px font-600 text-ink-primary">{{ row.title }}</span>
                  <OnChip size="sm" tone="neutral">{{ row.kindLabel }}</OnChip>
                </div>
                <div class="mt-2px truncate font-mono text-11px text-ink-tertiary" :title="row.entry.domain">
                  {{ row.entry.domain }}
                </div>
                <div
                  v-if="row.entry.samplePaths.length"
                  class="mt-3px truncate font-mono text-11px text-ink-tertiary/80"
                >
                  {{ row.entry.samplePaths.join(' · ') }}
                </div>
              </div>
            </div>
            <div class="flex shrink-0 items-center gap-12px">
              <div class="text-right tabular-nums">
                <div class="text-13px font-500 text-ink-primary">{{ fmtBytes(row.entry.sizeBytes) }}</div>
                <div class="text-11.5px text-ink-tertiary">
                  {{ t('iphone.backups.fileCount', { count: row.entry.itemCount }) }}
                </div>
              </div>
              <OnButton
                v-if="activeSnapshot"
                variant="secondary"
                size="xs"
                icon="download"
                :disabled="busy"
                @click="emit('extractDomain', activeSnapshot.id, row.entry.domain, passcode || undefined)"
              >
                {{ t('iphone.backups.extract') }}
              </OnButton>
            </div>
          </li>
        </ul>
        <OnEmpty
          v-else
          icon="lucide:folder"
          :title="
            locked || activeSnapshot?.locked
              ? t('iphone.backups.lockedDomainsTitle')
              : t('iphone.backups.noDomainsTitle')
          "
          :description="
            locked || activeSnapshot?.locked ? t('iphone.backups.lockedDomainsBody') : t('iphone.backups.noDomainsBody')
          "
        />
      </OnCard>
    </div>

    <OnCard v-else>
      <OnEmpty
        icon="lucide:hard-drive"
        :title="t('iphone.backups.emptyTitle')"
        :description="t('iphone.backups.emptyBody')"
      />
    </OnCard>
  </div>
</template>
