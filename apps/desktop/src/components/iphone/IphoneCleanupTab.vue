<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import { formatBytes } from '@opennavo/shared';
import { OnAppIcon, OnButton, OnCard, OnCheckbox, OnChip, OnConfirm, OnIcon, OnModal } from '@opennavo/ui';
import type { OnChipTone } from '@opennavo/ui';
import type {
  IphoneAppItem,
  IphoneCleanupCategory,
  IphoneCleanupPlan,
  IphoneCleanupResult,
  IphoneCleanupRisk
} from '@/ipc/bindings';
import { useAppLocale } from '@/composables/useAppLocale';
import { useLocalAppsStore } from '@/stores';
import {
  compactDiagnosticPath,
  formatCleanupUnavailableReason,
  groupCleanupLogItems,
  localizedCacheHint,
  resolveIphoneAppIconSrc
} from '@/utils/iphoneDisplay';

const props = defineProps<{
  plan: IphoneCleanupPlan;
  apps?: IphoneAppItem[];
  lastResult: IphoneCleanupResult | null;
  scanning?: boolean;
  busy?: boolean;
}>();

const emit = defineEmits<{
  rescan: [];
  execute: [categoryIds: string[], udid: string];
  startEncryptedBackup: [];
  openPhotos: [];
}>();

const { t, te } = useI18n();
const { appLocale } = useAppLocale();
const localApps = useLocalAppsStore();
const fmtBytes = (bytes: number) => formatBytes(bytes, { locale: appLocale.value });

// Audited invariant: ONLY `logs` (defaultChecked === true && kind !== 'guide') starts checked.
const selected = ref<Set<string>>(new Set());
// Default-collapsed accordion cards matching OpenNavo's macOS CleanupCategoryCard so all 4
// categories + System Data remain scannable on first load without a 50-row `.ips` wall.
const expanded = ref<Set<string>>(new Set());
const showRawLogs = ref(false);
const boundaryOpen = ref(false);
const confirmOpen = ref(false);
const sysDataOpen = ref(false);

function resetToRecommended(plan: IphoneCleanupPlan) {
  const next = new Set<string>();
  for (const cat of plan.categories) {
    if (cat.defaultChecked && cat.kind !== 'guide' && cat.unavailableReason == null && cat.sizeBytes > 0) {
      next.add(cat.id);
    }
  }
  selected.value = next;
}

watch(
  () => props.plan,
  plan => resetToRecommended(plan),
  { immediate: true }
);

// Reset dialogs and expand state whenever the target device changes so confirmations never cross devices.
watch(
  () => props.plan.udid,
  () => {
    confirmOpen.value = false;
    sysDataOpen.value = false;
    boundaryOpen.value = false;
    expanded.value = new Set();
    showRawLogs.value = false;
  }
);

function toggleCategory(cat: IphoneCleanupCategory, checked: boolean) {
  if (cat.kind === 'guide' || cat.unavailableReason != null || cat.sizeBytes === 0) return;
  const next = new Set(selected.value);
  if (checked) next.add(cat.id);
  else next.delete(cat.id);
  selected.value = next;
}

function toggleExpanded(id: string) {
  const next = new Set(expanded.value);
  if (next.has(id)) next.delete(id);
  else next.add(id);
  expanded.value = next;
}

function clearSelection() {
  selected.value = new Set();
}

const appsByBundle = computed(() => {
  const map = new Map<string, IphoneAppItem>();
  for (const app of props.apps ?? []) {
    map.set(app.bundleId, app);
  }
  return map;
});

const selectedCategories = computed(() => props.plan.categories.filter(c => selected.value.has(c.id)));
const selectedDirectBytes = computed(() =>
  selectedCategories.value.filter(c => c.kind === 'release').reduce((s, c) => s + c.sizeBytes, 0)
);
const selectedArchiveBytes = computed(() =>
  selectedCategories.value.filter(c => c.kind === 'archive').reduce((s, c) => s + c.sizeBytes, 0)
);
const selectedTotalBytes = computed(() => selectedDirectBytes.value + selectedArchiveBytes.value);
const hasSandboxSelected = computed(() => selected.value.has('sandbox'));
const archiveOnlySelection = computed(
  () => selectedCategories.value.length > 0 && selectedDirectBytes.value === 0 && selectedArchiveBytes.value > 0
);

function isNotScannedReason(reason: string | null): boolean {
  return reason === 'crash_logs_not_scanned' || reason === 'media_not_scanned';
}

function riskTone(risk: IphoneCleanupRisk): OnChipTone {
  if (risk === 'safe_direct') return 'success';
  if (risk === 'undoable') return 'warning';
  if (risk === 'archive_only') return 'info';
  return 'neutral';
}

function categoryIcon(id: string): string {
  if (id === 'logs') return 'file-text';
  if (id === 'sandbox') return 'folder';
  if (id === 'media') return 'image';
  return 'package';
}

function maxCategoryItemBytes(cat: IphoneCleanupCategory): number {
  return cat.items.reduce((max, item) => Math.max(max, item.sizeBytes), 1);
}

function bloatedAppIcon(bundleId: string): string | null {
  const app = appsByBundle.value.get(bundleId);
  return resolveIphoneAppIconSrc(bundleId, app?.iconPath, localApps.findByBundleId);
}

function bloatedHint(bundleId: string, fallbackHint: string | null): string | null {
  return localizedCacheHint(bundleId, fallbackHint, t, te);
}

function logDisplay(cat: IphoneCleanupCategory) {
  return groupCleanupLogItems(cat.items, t);
}

function confirmRun() {
  if (props.busy || props.scanning) return;
  const ids = [...selected.value];
  const targetUdid = props.plan.udid;
  confirmOpen.value = false;
  if (ids.length) emit('execute', ids, targetUdid);
}
</script>

<template>
  <div class="flex flex-col gap-12px">
    <!-- Compact top summary card with integrated iCloud & iOS boundary status strip -->
    <section class="overflow-hidden rounded-big border border-solid border-line-subtle bg-surface-card">
      <div class="flex flex-wrap items-center gap-20px py-16px pl-20px pr-18px">
        <div class="shrink-0">
          <div class="mb-6px text-12px text-ink-tertiary">{{ t('iphone.cleanup.summary.directTitle') }}</div>
          <div
            class="whitespace-nowrap text-28px font-600 leading-none tracking-[-0.02em] tabular-nums text-ink-primary"
          >
            {{ fmtBytes(plan.directReclaimableBytes) }}
          </div>
          <div class="mt-6px text-12px text-ink-tertiary">
            {{ t('iphone.cleanup.summary.excludesNote') }}
          </div>
        </div>

        <span class="hidden w-1px self-stretch bg-line-subtle sm:block" aria-hidden="true"></span>

        <div class="min-w-0 flex-1">
          <div class="mb-6px text-12px text-ink-tertiary">
            {{ t('iphone.cleanup.summary.selectedTitle', { count: selectedCategories.length }) }}
          </div>
          <div
            class="whitespace-nowrap text-20px font-600 leading-none tracking-[-0.01em] tabular-nums text-ink-primary"
          >
            {{ fmtBytes(selectedTotalBytes) }}
          </div>
          <div class="mt-6px text-12px leading-[1.45] text-ink-tertiary tabular-nums">
            {{
              t('iphone.cleanup.summary.breakdown', {
                direct: fmtBytes(selectedDirectBytes),
                archive: fmtBytes(selectedArchiveBytes)
              })
            }}
          </div>
        </div>

        <div class="flex shrink-0 flex-wrap items-center gap-6px">
          <OnButton variant="ghost" size="sm" @click="resetToRecommended(plan)">
            {{ t('iphone.cleanup.summary.recommendedOnly') }}
          </OnButton>
          <OnButton variant="ghost" size="sm" @click="clearSelection">
            {{ t('iphone.cleanup.summary.clearSelection') }}
          </OnButton>
          <OnButton
            variant="secondary"
            size="sm"
            icon="refresh-cw"
            :loading="scanning"
            :disabled="busy || scanning"
            @click="emit('rescan')"
          >
            {{ t('iphone.cleanup.summary.rescan') }}
          </OnButton>
        </div>
      </div>

      <!-- Integrated single-line status footer (replaces stacked warning + boundary banners) -->
      <div
        class="flex flex-wrap items-center justify-between gap-10px border-t border-t-solid border-line-subtle bg-surface-card-alt px-20px py-10px text-12px"
        role="status"
      >
        <div class="flex min-w-0 flex-1 items-center gap-8px text-ink-secondary">
          <OnIcon
            :name="plan.icloudPhotosEnabled === true ? 'triangle-alert' : 'info'"
            :size="14"
            class="shrink-0"
            :class="plan.icloudPhotosEnabled === true ? 'text-status-warning' : 'text-status-info'"
          />
          <span class="min-w-0">
            <template v-if="plan.icloudPhotosEnabled === true">
              <strong class="font-600 text-ink-primary">{{ t('iphone.cleanup.icloudBanner.title') }}</strong>
              <span class="mx-4px text-ink-tertiary">·</span>
              <span>{{ t('iphone.cleanup.icloudInlineNote') }}</span>
            </template>
            <template v-else-if="plan.icloudPhotosEnabled === null">
              {{ t('iphone.cleanup.icloudUnknownBanner') }}
            </template>
            <template v-else>
              {{ t('iphone.cleanup.boundaryShort') }}
            </template>
          </span>
        </div>
        <OnButton variant="ghost" size="xs" icon="info" @click="boundaryOpen = true">
          {{ t('iphone.cleanup.boundaryTrigger') }}
        </OnButton>
      </div>
    </section>

    <!-- Last execution result banner -->
    <div
      v-if="lastResult"
      class="flex flex-wrap items-center justify-between gap-10px rounded-default border border-solid border-line-subtle px-14px py-12px text-12.5px text-ink-primary"
      :class="lastResult.errors.length ? 'bg-status-warning-subtle' : 'bg-status-success-subtle'"
      role="status"
    >
      <div class="flex min-w-0 flex-1 items-start gap-8px">
        <OnIcon
          :name="lastResult.errors.length ? 'triangle-alert' : 'circle-check'"
          :size="16"
          class="mt-2px shrink-0"
          :class="lastResult.errors.length ? 'text-status-warning' : 'text-status-success'"
        />
        <div class="min-w-0 flex-1">
          <div class="font-600">
            {{
              lastResult.releasedBytes > 0
                ? t('iphone.cleanup.resultBanner.summary', {
                    released: fmtBytes(lastResult.releasedBytes),
                    archived: fmtBytes(lastResult.archivedBytes)
                  })
                : lastResult.archivedBytes > 0
                  ? t('iphone.cleanup.resultBanner.archivedOnly', {
                      archived: fmtBytes(lastResult.archivedBytes)
                    })
                  : t('iphone.cleanup.resultBanner.nothingChanged')
            }}
          </div>
          <div
            v-if="lastResult.deleteChecklistPath || lastResult.recoveryPath"
            class="mt-2px truncate font-mono text-11.5px text-ink-secondary"
            :title="lastResult.deleteChecklistPath || lastResult.recoveryPath || undefined"
          >
            {{
              lastResult.deleteChecklistPath
                ? t('iphone.cleanup.resultBanner.withChecklist', { path: lastResult.deleteChecklistPath })
                : t('iphone.cleanup.resultBanner.recoveryPath', { path: lastResult.recoveryPath })
            }}
          </div>
          <div v-if="lastResult.errors.length" class="mt-6px text-12px text-ink-primary">
            <div class="font-500">
              {{ t('iphone.cleanup.resultBanner.errorsHeading', { count: lastResult.errors.length }) }}
            </div>
            <ul class="m-0 mt-2px list-disc pl-16px font-mono text-11.5px text-ink-secondary">
              <li v-for="(errMsg, idx) in lastResult.errors" :key="idx">{{ errMsg }}</li>
            </ul>
          </div>
        </div>
      </div>
    </div>

    <!-- 4 audited cleanup accordion cards (exact checkbox order preserved: logs, sandbox, media; guide has none) -->
    <div class="flex flex-col gap-10px">
      <OnCard v-for="cat in plan.categories" :key="cat.id" padding="none">
        <div
          class="flex items-start gap-12px px-18px py-14px transition-colors duration-fast"
          :class="cat.unavailableReason ? 'opacity-90' : ''"
        >
          <div v-if="cat.kind !== 'guide'" class="pt-3px">
            <OnCheckbox
              :model-value="selected.has(cat.id)"
              :disabled="cat.unavailableReason != null || cat.sizeBytes === 0"
              :aria-label="t(`iphone.cleanup.categories.${cat.id}.title`)"
              @update:model-value="checked => toggleCategory(cat, checked)"
            />
          </div>
          <div
            v-else
            class="mt-1px grid h-20px w-20px shrink-0 place-items-center rounded-small bg-surface-chip text-ink-tertiary"
          >
            <OnIcon :name="categoryIcon(cat.id)" :size="13" />
          </div>

          <button
            type="button"
            class="flex min-w-0 flex-1 cursor-pointer items-start justify-between gap-14px border-0 bg-transparent p-0 text-left outline-none focus-visible:shadow-focus-ring"
            :aria-expanded="expanded.has(cat.id)"
            @click="toggleExpanded(cat.id)"
          >
            <div class="min-w-0 flex-1">
              <div class="flex flex-wrap items-center gap-8px">
                <span class="text-14px font-600 text-ink-primary">
                  {{ t(`iphone.cleanup.categories.${cat.id}.title`) }}
                </span>
                <OnChip size="sm" :tone="riskTone(cat.risk)">
                  {{ t(`iphone.cleanup.risks.${cat.risk}`) }}
                </OnChip>
                <OnChip
                  v-if="cat.unavailableReason"
                  size="sm"
                  :tone="isNotScannedReason(cat.unavailableReason) ? 'neutral' : 'warning'"
                >
                  {{
                    isNotScannedReason(cat.unavailableReason)
                      ? t('iphone.cleanup.notScannedBadge')
                      : t('iphone.cleanup.unavailableBadge')
                  }}
                </OnChip>
                <span v-else-if="cat.items.length > 0" class="text-12px tabular-nums text-ink-tertiary">
                  {{ t('iphone.cleanup.itemCount', { count: cat.items.length }) }}
                </span>
                <OnChip v-if="cat.id === 'sandbox'" size="sm" tone="outline" icon="undo-2">
                  {{ t('iphone.cleanup.undo30Days') }}
                </OnChip>
              </div>
              <p class="m-0 mt-4px text-12.5px leading-[1.45] text-ink-secondary">
                {{ t(`iphone.cleanup.categories.${cat.id}.description`) }}
              </p>
              <div
                v-if="cat.unavailableReason"
                class="mt-4px text-11.5px text-ink-tertiary"
                :class="!isNotScannedReason(cat.unavailableReason) ? 'text-status-warning' : ''"
              >
                {{ formatCleanupUnavailableReason(cat.unavailableReason, t) }}
              </div>
            </div>

            <div class="flex shrink-0 items-center gap-12px pt-1px">
              <div class="text-right">
                <div class="text-15px font-600 tabular-nums text-ink-primary">
                  {{ cat.unavailableReason ? t('iphone.common.notProbed') : fmtBytes(cat.sizeBytes) }}
                </div>
                <div class="mt-2px text-11.5px text-ink-tertiary">
                  {{
                    cat.kind === 'release'
                      ? t('iphone.cleanup.kindLabels.release')
                      : cat.kind === 'archive'
                        ? t('iphone.cleanup.kindLabels.archive')
                        : t('iphone.cleanup.kindLabels.guide')
                  }}
                </div>
              </div>
              <OnIcon
                name="chevron-right"
                :size="15"
                class="shrink-0 text-ink-tertiary transition-transform duration-fast"
                :class="expanded.has(cat.id) ? 'rotate-90' : ''"
              />
            </div>
          </button>
        </div>

        <!-- Collapsible details body -->
        <div v-if="expanded.has(cat.id)" class="border-t border-t-solid border-line-subtle bg-surface-card-alt">
          <!-- Logs: grouped by process name by default with toggle for raw .ips items -->
          <template v-if="cat.id === 'logs' && cat.items.length">
            <div
              v-if="logDisplay(cat).isAggregated"
              class="flex flex-wrap items-center justify-between gap-8px border-b border-b-solid border-line-subtle px-18px py-8px text-12px text-ink-tertiary"
            >
              <span>{{
                t('iphone.cleanup.logGroupedHint', { groups: logDisplay(cat).grouped.length, total: cat.items.length })
              }}</span>
              <OnButton variant="ghost" size="xs" @click="showRawLogs = !showRawLogs">
                {{
                  showRawLogs
                    ? t('iphone.cleanup.collapseRawLogs')
                    : t('iphone.cleanup.expandRawLogs', { count: cat.items.length })
                }}
              </OnButton>
            </div>
            <ul class="m-0 max-h-300px list-none overflow-y-auto p-0">
              <template v-if="logDisplay(cat).isAggregated && !showRawLogs">
                <li
                  v-for="row in logDisplay(cat).grouped"
                  :key="row.id"
                  class="flex items-center justify-between gap-12px border-b border-b-solid border-line-subtle px-18px py-10px text-12.5px last:border-b-0"
                >
                  <div class="min-w-0 flex-1">
                    <div class="truncate font-500 text-ink-primary">{{ row.name }}</div>
                    <div class="mt-2px truncate font-mono text-11px text-ink-tertiary">{{ row.sub }}</div>
                  </div>
                  <span class="shrink-0 font-500 tabular-nums text-ink-secondary">{{ fmtBytes(row.sizeBytes) }}</span>
                </li>
              </template>
              <template v-else>
                <li
                  v-for="item in cat.items"
                  :key="item.id"
                  class="flex items-center justify-between gap-12px border-b border-b-solid border-line-subtle px-18px py-9px text-12px last:border-b-0"
                >
                  <div class="min-w-0 flex-1">
                    <div class="truncate font-500 text-ink-primary">{{ item.name }}</div>
                    <div class="mt-2px truncate font-mono text-11px text-ink-tertiary">
                      {{ compactDiagnosticPath(item.path) }}
                    </div>
                  </div>
                  <span class="shrink-0 font-500 tabular-nums text-ink-secondary">{{ fmtBytes(item.sizeBytes) }}</span>
                </li>
              </template>
            </ul>
          </template>

          <!-- Bloated apps read-only guide: real iPhone app icon + localized cache hint + usage bar -->
          <ul v-else-if="cat.id === 'bloated' && cat.items.length" class="m-0 list-none p-0">
            <li
              v-for="item in cat.items"
              :key="item.id"
              class="flex flex-wrap items-center gap-12px border-b border-b-solid border-line-subtle px-18px py-10px text-12.5px last:border-b-0"
            >
              <OnAppIcon
                kind="mas"
                :token="item.path"
                :name="item.name"
                :src="bloatedAppIcon(item.path)"
                :size="28"
                class="shrink-0 overflow-hidden rounded-app-icon"
              />
              <div class="min-w-0 flex-1">
                <div class="flex items-center justify-between gap-10px">
                  <span class="truncate font-500 text-ink-primary">{{ item.name }}</span>
                  <span class="shrink-0 font-600 tabular-nums text-ink-primary">{{ fmtBytes(item.sizeBytes) }}</span>
                </div>
                <div class="mt-4px h-4px w-full overflow-hidden rounded-full bg-surface-chip">
                  <div
                    class="h-full rounded-full bg-brand-coral"
                    :style="{
                      width: `${Math.max(8, Math.round((item.sizeBytes / maxCategoryItemBytes(cat)) * 100))}%`
                    }"
                  ></div>
                </div>
                <div class="mt-4px truncate text-11.5px text-ink-secondary">
                  {{
                    bloatedHint(item.path, item.hint)
                      ? t('iphone.cleanup.inAppPath', { path: bloatedHint(item.path, item.hint) })
                      : item.path
                  }}
                </div>
              </div>
            </li>
          </ul>

          <!-- Media / Sandbox items -->
          <template v-else-if="cat.items.length">
            <div
              v-if="cat.id === 'media'"
              class="flex items-center justify-between gap-8px border-b border-b-solid border-line-subtle px-18px py-8px text-12px text-ink-tertiary"
            >
              <span>{{ t('iphone.cleanup.mediaTopHint', { count: cat.items.length }) }}</span>
              <OnButton variant="secondary" size="xs" icon="image" @click="emit('openPhotos')">
                {{ t('iphone.cleanup.openPhotosButton') }}
              </OnButton>
            </div>
            <ul class="m-0 max-h-280px list-none overflow-y-auto p-0">
              <li
                v-for="item in cat.items.slice(0, 30)"
                :key="item.id"
                class="flex flex-wrap items-center justify-between gap-10px border-b border-b-solid border-line-subtle px-18px py-10px text-12.5px last:border-b-0"
              >
                <div class="min-w-0 flex-1">
                  <div class="truncate font-500 text-ink-primary">{{ item.name }}</div>
                  <div class="mt-2px truncate font-mono text-11px text-ink-tertiary">{{ item.path }}</div>
                </div>
                <span class="shrink-0 font-500 tabular-nums text-ink-secondary">{{ fmtBytes(item.sizeBytes) }}</span>
              </li>
            </ul>
          </template>

          <div v-else class="px-18px py-10px text-12px text-ink-tertiary">
            {{
              cat.unavailableReason
                ? formatCleanupUnavailableReason(cat.unavailableReason, t)
                : t('iphone.cleanup.categoryEmpty')
            }}
          </div>
        </div>
      </OnCard>
    </div>

    <!-- High-risk experimental System Data card (excluded from reclaimable totals) -->
    <OnCard class="mt-2px">
      <div class="flex flex-wrap items-start justify-between gap-12px">
        <div class="min-w-0 flex-1">
          <div class="flex flex-wrap items-center gap-8px">
            <h3 class="m-0 text-14px font-600 text-ink-primary">
              {{
                plan.systemDataBytes != null
                  ? t('iphone.cleanup.systemData.title', { size: fmtBytes(plan.systemDataBytes) })
                  : t('iphone.cleanup.systemData.titleUnknown')
              }}
            </h3>
            <OnChip size="sm" tone="warning">{{ t('iphone.cleanup.systemData.highRiskBadge') }}</OnChip>
            <OnChip size="sm" tone="neutral">{{ t('iphone.cleanup.systemData.excludedBadge') }}</OnChip>
          </div>
          <p class="m-0 mt-6px text-12.5px leading-[1.5] text-ink-secondary">
            {{ t('iphone.cleanup.systemData.description') }}
          </p>
        </div>
        <OnButton variant="secondary" size="sm" icon="wrench" @click="sysDataOpen = true">
          {{ t('iphone.cleanup.systemData.openWizard') }}
        </OnButton>
      </div>
    </OnCard>

    <!-- Sticky action dock with opaque bottom fade so scrolling content never peeks underneath -->
    <div class="iphone-dock-wrap pointer-events-none sticky bottom-0 z-sticky mt-4px pb-12px pt-18px">
      <div
        class="pointer-events-auto flex flex-wrap items-center gap-12px rounded-big border border-solid border-line-default bg-component-toast-bg py-10px pl-16px pr-10px shadow-toast backdrop-blur-8px"
        role="region"
        :aria-label="t('iphone.tabs.cleanup')"
      >
        <span class="min-w-0 flex-1">
          <span class="block text-13px font-600 text-ink-primary tabular-nums">
            {{
              t('iphone.cleanup.footer.selected', {
                count: selectedCategories.length,
                size: fmtBytes(selectedTotalBytes)
              })
            }}
          </span>
          <span class="block truncate text-12px text-ink-tertiary">
            {{
              selectedCategories.length
                ? t('iphone.cleanup.footer.note', {
                    direct: fmtBytes(selectedDirectBytes),
                    archive: fmtBytes(selectedArchiveBytes)
                  })
                : t('iphone.cleanup.footer.nothing')
            }}
          </span>
        </span>
        <OnButton
          :variant="hasSandboxSelected ? 'danger' : 'primary'"
          :icon="archiveOnlySelection ? 'download' : 'eraser'"
          :loading="busy"
          :disabled="!selectedCategories.length || busy || scanning"
          @click="confirmOpen = true"
        >
          {{
            archiveOnlySelection
              ? t('iphone.cleanup.footer.executeArchive', { size: fmtBytes(selectedTotalBytes) })
              : t('iphone.cleanup.footer.execute', { size: fmtBytes(selectedTotalBytes) })
          }}
        </OnButton>
      </div>
    </div>

    <!-- Execution confirmation dialog -->
    <OnConfirm
      v-model:open="confirmOpen"
      :tone="hasSandboxSelected ? 'danger' : 'primary'"
      :title="t('iphone.cleanup.confirm.title')"
      :description="
        hasSandboxSelected
          ? t('iphone.cleanup.confirm.bodyWithSandbox', { recoveryDir: plan.recoveryDir })
          : t('iphone.cleanup.confirm.bodySafe')
      "
      :confirm-label="t('iphone.cleanup.confirm.confirmButton')"
      :loading="busy"
      @confirm="confirmRun"
    />

    <!-- iOS sandbox capability boundary & iCloud explanation modal -->
    <OnModal v-model:open="boundaryOpen" size="md" :title="t('iphone.cleanup.boundaryModalTitle')">
      <div class="flex flex-col gap-12px text-13px leading-[1.6] text-ink-secondary">
        <p class="m-0">{{ t('iphone.cleanup.boundaryNotice') }}</p>
        <div
          v-if="plan.icloudPhotosEnabled === true"
          class="rounded-default border border-solid border-line-subtle bg-status-warning-subtle p-12px text-12.5px text-ink-primary"
        >
          <div class="font-600">{{ t('iphone.cleanup.icloudBanner.title') }}</div>
          <div class="mt-4px text-ink-secondary">{{ t('iphone.cleanup.icloudBanner.body') }}</div>
        </div>
        <div
          v-else-if="plan.icloudPhotosEnabled === null"
          class="rounded-default border border-solid border-line-subtle bg-status-info-subtle p-12px text-12.5px text-ink-primary"
        >
          {{ t('iphone.cleanup.icloudUnknownBanner') }}
        </div>
      </div>
      <template #footer>
        <OnButton variant="primary" @click="boundaryOpen = false">{{ t('iphone.common.close') }}</OnButton>
      </template>
    </OnModal>

    <!-- 5-step high-risk experimental System Data wizard modal -->
    <OnModal
      v-model:open="sysDataOpen"
      size="lg"
      :title="t('iphone.cleanup.systemData.wizardTitle')"
      :description="t('iphone.cleanup.systemData.wizardDisclaimer')"
    >
      <ol class="m-0 flex list-none flex-col gap-10px p-0">
        <li
          v-for="step in [1, 2, 3, 4, 5]"
          :key="step"
          class="flex items-start gap-12px rounded-default border border-solid border-line-subtle bg-surface-card-alt p-12px"
        >
          <span
            class="grid h-22px w-22px shrink-0 place-items-center rounded-full bg-surface-chip text-12px font-600 tabular-nums text-ink-primary"
          >
            {{ step }}
          </span>
          <div class="min-w-0 flex-1">
            <div class="flex flex-wrap items-center gap-8px">
              <span class="text-13px font-600 text-ink-primary">
                {{ t(`iphone.cleanup.systemData.steps.s${step}.title`) }}
              </span>
              <OnChip v-if="step === 2 || step === 3" size="sm" tone="warning">
                {{ t('iphone.cleanup.systemData.phoneSideStep') }}
              </OnChip>
            </div>
            <p class="m-0 mt-4px text-12px leading-[1.5] text-ink-secondary">
              {{ t(`iphone.cleanup.systemData.steps.s${step}.body`) }}
            </p>
          </div>
        </li>
      </ol>
      <template #footer>
        <OnButton variant="ghost" @click="sysDataOpen = false">{{ t('iphone.common.close') }}</OnButton>
        <OnButton
          variant="primary"
          icon="hard-drive"
          @click="
            sysDataOpen = false;
            emit('startEncryptedBackup');
          "
        >
          {{ t('iphone.cleanup.systemData.startStep1') }}
        </OnButton>
      </template>
    </OnModal>
  </div>
</template>

<style scoped>
.iphone-dock-wrap {
  background: linear-gradient(
    to top,
    var(--on-surface-base) 64%,
    color-mix(in srgb, var(--on-surface-base) 88%, transparent) 84%,
    transparent
  );
}
</style>
