<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import { formatBytes, formatDate } from '@opennavo/shared';
import { OnButton, OnCard, OnCheckbox, OnChip, OnEmpty, OnIcon, OnModal, OnSegmented } from '@opennavo/ui';
import type {
  IphonePhotoArchiveSummary,
  IphonePhotoExportMode,
  IphonePhotoExportResult,
  IphonePhotoItem
} from '@/ipc/bindings';
import { commands } from '@/ipc/client';
import { useAppLocale } from '@/composables/useAppLocale';
import { resolveIphoneMediaSrc } from '@/utils/iphoneDisplay';

const props = defineProps<{
  deviceUdid?: string | null;
  summary: IphonePhotoArchiveSummary;
  lastExport: IphonePhotoExportResult | null;
  busy?: boolean;
}>();

const emit = defineEmits<{
  exportSelected: [photoIds: string[], mode: IphonePhotoExportMode, udid?: string];
}>();

const { t } = useI18n();
const { appLocale } = useAppLocale();
const fmtBytes = (bytes: number) => formatBytes(bytes, { locale: appLocale.value });

const PAGE_SIZE = 48;
const THUMB_CHUNK_SIZE = 12;
const THUMB_RETRY_DELAY_MS = 1200;
const MAX_PARTIAL_BATCH_RETRIES = 3;

type FilterKey = 'all' | 'unarchived' | 'video' | 'pro_raw' | 'live_photo' | 'icloud_only';
const filter = ref<FilterKey>('all');
const exportMode = ref<IphonePhotoExportMode>('keep_originals');
const selected = ref<Set<string>>(new Set());
const visibleLimit = ref(PAGE_SIZE);
const previewItem = ref<IphonePhotoItem | null>(null);
const previewUrl = ref<string | null>(null);
const previewMediaKind = ref<'image' | 'video' | null>(null);
const previewLoading = ref(false);
const previewError = ref<string | null>(null);
let previewGen = 0;

// Lazy real thumbnails keyed by remotePath; populated in small batches only for visible items.
const thumbUrls = ref<Record<string, string>>({});
const thumbLoading = ref<Set<string>>(new Set());
// Items whose thumbnail fetch completed for the current summary (cancelled/in-flight items are never marked).
const thumbSettled = new Set<string>();
const thumbInFlight = new Set<string>();
const thumbDeferred = new Set<string>();
const thumbChunkRetried = new Set<string>();
const thumbPartialAttempts = new Map<string, number>();
const thumbRetried = new Set<string>();
let thumbRetryTimer: ReturnType<typeof setTimeout> | null = null;
let thumbSessionGen = 0;
let thumbDrainRunning = false;
let unmounted = false;

function clearThumbRetryTimer() {
  if (thumbRetryTimer) {
    clearTimeout(thumbRetryTimer);
    thumbRetryTimer = null;
  }
}

onBeforeUnmount(() => {
  unmounted = true;
  clearThumbRetryTimer();
  thumbSessionGen += 1;
  thumbDrainRunning = false;
  previewGen += 1;
});

watch(
  () => props.deviceUdid,
  () => {
    clearThumbRetryTimer();
    thumbSessionGen += 1;
    thumbDrainRunning = false;
    previewGen += 1;
    selected.value = new Set();
    visibleLimit.value = PAGE_SIZE;
    previewItem.value = null;
    previewUrl.value = null;
    previewMediaKind.value = null;
    previewLoading.value = false;
    previewError.value = null;
    thumbUrls.value = {};
    thumbLoading.value = new Set();
    thumbSettled.clear();
    thumbInFlight.clear();
    thumbDeferred.clear();
    thumbChunkRetried.clear();
    thumbPartialAttempts.clear();
    thumbRetried.clear();
  }
);

watch(
  () => props.summary,
  () => {
    clearThumbRetryTimer();
    for (const key of thumbSettled) {
      if (!thumbUrls.value[key]) thumbSettled.delete(key);
    }
    thumbDeferred.clear();
    thumbChunkRetried.clear();
    thumbPartialAttempts.clear();
    thumbRetried.clear();
    void drainThumbnailQueue();
  }
);

watch(filter, () => {
  visibleLimit.value = PAGE_SIZE;
});

const filterOptions: FilterKey[] = ['all', 'unarchived', 'video', 'pro_raw', 'live_photo', 'icloud_only'];

const modeOptions = computed(() => [
  { value: 'keep_originals' as const, label: t('iphone.photos.modes.keepOriginals') },
  { value: 'convert_jpg' as const, label: t('iphone.photos.modes.convertJpg') }
]);

const filterCounts = computed<Record<FilterKey, number>>(() => {
  const counts: Record<FilterKey, number> = {
    all: props.summary.items.length,
    unarchived: 0,
    video: 0,
    pro_raw: 0,
    live_photo: 0,
    icloud_only: 0
  };
  for (const item of props.summary.items) {
    if (!item.archived && !item.icloudOnly) counts.unarchived += 1;
    if (item.icloudOnly) counts.icloud_only += 1;
    if (item.kind === 'video') counts.video += 1;
    else if (item.kind === 'pro_raw') counts.pro_raw += 1;
    else if (item.kind === 'live_photo') counts.live_photo += 1;
  }
  return counts;
});

const filteredItems = computed(() =>
  props.summary.items.filter(item => {
    if (filter.value === 'unarchived') return !item.archived && !item.icloudOnly;
    if (filter.value === 'icloud_only') return item.icloudOnly;
    if (filter.value === 'video' || filter.value === 'pro_raw' || filter.value === 'live_photo') {
      return item.kind === filter.value;
    }
    return true;
  })
);

const visibleItems = computed(() => filteredItems.value.slice(0, visibleLimit.value));
const remainingCount = computed(() => Math.max(0, filteredItems.value.length - visibleItems.value.length));

async function drainThumbnailQueue() {
  if (thumbDrainRunning || unmounted) return;
  const udid = props.deviceUdid;
  if (!udid) return;
  const session = thumbSessionGen;
  const isSessionActive = () => !unmounted && session === thumbSessionGen && props.deviceUdid === udid;
  thumbDrainRunning = true;

  const scheduleChunkRetry = (chunk: readonly IphonePhotoItem[]) => {
    let needsRetry = false;
    for (const item of chunk) {
      if (!thumbChunkRetried.has(item.remotePath)) {
        thumbChunkRetried.add(item.remotePath);
        thumbDeferred.add(item.remotePath);
        needsRetry = true;
      } else {
        thumbSettled.add(item.remotePath);
      }
    }
    if (needsRetry && !thumbRetryTimer) {
      thumbRetryTimer = setTimeout(() => {
        thumbRetryTimer = null;
        if (isSessionActive()) {
          thumbDeferred.clear();
          void drainThumbnailQueue();
        }
      }, THUMB_RETRY_DELAY_MS);
    }
  };

  try {
    while (isSessionActive()) {
      const chunk = visibleItems.value
        .filter(
          item =>
            !item.icloudOnly &&
            item.sizeBytes > 0 &&
            !thumbUrls.value[item.remotePath] &&
            !thumbSettled.has(item.remotePath) &&
            !thumbDeferred.has(item.remotePath) &&
            !thumbInFlight.has(item.remotePath)
        )
        .slice(0, THUMB_CHUNK_SIZE);
      if (!chunk.length) break;

      const loadingNext = new Set(thumbLoading.value);
      for (const item of chunk) {
        thumbInFlight.add(item.remotePath);
        loadingNext.add(item.remotePath);
      }
      thumbLoading.value = loadingNext;

      try {
        const res = await commands.iphonePhotoThumbnails(
          udid,
          chunk.map(item => ({
            remotePath: item.remotePath,
            filename: item.filename,
            kind: item.kind,
            sizeBytes: item.sizeBytes,
            capturedAt: item.capturedAt
          }))
        );
        if (!isSessionActive()) return;
        if (res.status === 'ok') {
          const updates: Record<string, string> = {};
          let returnedCount = 0;
          for (const [remotePath, localPath] of Object.entries(res.data)) {
            const url = resolveIphoneMediaSrc(localPath);
            if (url) {
              updates[remotePath] = url;
              returnedCount += 1;
            }
          }
          if (returnedCount > 0) {
            thumbUrls.value = { ...thumbUrls.value, ...updates };
          }
          // When the backend's 8s batch budget expires mid-chunk, it returns partial results.
          // Keep unreturned items queued whenever forward progress was made (`returnedCount > 0`),
          // up to `MAX_PARTIAL_BATCH_RETRIES`; once a pass returns 0 items, settle immediately.
          for (const item of chunk) {
            const path = item.remotePath;
            if (updates[path]) {
              thumbSettled.add(path);
              thumbPartialAttempts.delete(path);
              continue;
            }
            const attempts = thumbPartialAttempts.get(path) ?? 0;
            if (returnedCount > 0 && attempts < MAX_PARTIAL_BATCH_RETRIES) {
              thumbPartialAttempts.set(path, attempts + 1);
            } else {
              thumbSettled.add(path);
            }
          }
        } else {
          scheduleChunkRetry(chunk);
        }
      } catch {
        if (!isSessionActive()) return;
        scheduleChunkRetry(chunk);
      } finally {
        if (session === thumbSessionGen) {
          for (const item of chunk) thumbInFlight.delete(item.remotePath);
          if (!unmounted) {
            const after = new Set(thumbLoading.value);
            for (const item of chunk) after.delete(item.remotePath);
            thumbLoading.value = after;
          }
        }
      }
    }
  } finally {
    if (session === thumbSessionGen) {
      thumbDrainRunning = false;
    }
  }
}

watch(
  [() => props.deviceUdid, visibleItems],
  () => {
    void drainThumbnailQueue();
  },
  { immediate: true }
);

function onThumbError(remotePath: string) {
  if (thumbUrls.value[remotePath]) {
    thumbUrls.value = Object.fromEntries(Object.entries(thumbUrls.value).filter(([key]) => key !== remotePath));
  }
  if (!thumbRetried.has(remotePath)) {
    thumbRetried.add(remotePath);
    thumbSettled.delete(remotePath);
    void drainThumbnailQueue();
  }
}

function toggleItem(item: IphonePhotoItem, checked: boolean) {
  if (item.icloudOnly) return;
  const next = new Set(selected.value);
  if (checked) next.add(item.id);
  else next.delete(item.id);
  selected.value = next;
}

function selectAllUnarchived() {
  selected.value = new Set(props.summary.items.filter(p => !p.archived && !p.icloudOnly).map(p => p.id));
}

function clearSelection() {
  selected.value = new Set();
}

const selectedItems = computed(() => props.summary.items.filter(p => selected.value.has(p.id) && !p.icloudOnly));
const selectedBytes = computed(() => selectedItems.value.reduce((s, p) => s + p.sizeBytes, 0));

function runExport() {
  const ids = selectedItems.value.map(p => p.id);
  emit('exportSelected', ids, exportMode.value, props.deviceUdid ?? undefined);
  selected.value = new Set();
}

function exportSingle(item: IphonePhotoItem) {
  if (item.icloudOnly) return;
  closePreview();
  emit('exportSelected', [item.id], exportMode.value, props.deviceUdid ?? undefined);
}

const previewIndex = computed(() =>
  previewItem.value ? visibleItems.value.findIndex(item => item.id === previewItem.value?.id) : -1
);

function closePreview() {
  previewGen += 1;
  previewItem.value = null;
  previewUrl.value = null;
  previewMediaKind.value = null;
  previewLoading.value = false;
  previewError.value = null;
}

async function openPreview(item: IphonePhotoItem) {
  const gen = ++previewGen;
  previewItem.value = item;
  previewUrl.value = null;
  previewMediaKind.value = null;
  previewError.value = null;
  if (item.icloudOnly || item.sizeBytes <= 0 || !props.deviceUdid) {
    previewLoading.value = false;
    return;
  }
  previewLoading.value = true;
  try {
    const res = await commands.iphonePhotoPreview(props.deviceUdid, {
      remotePath: item.remotePath,
      filename: item.filename,
      kind: item.kind,
      sizeBytes: item.sizeBytes,
      capturedAt: item.capturedAt
    });
    if (unmounted || gen !== previewGen) return;
    if (res.status === 'ok') {
      const resolved = resolveIphoneMediaSrc(res.data.localPath);
      if (resolved) {
        previewMediaKind.value = res.data.mediaKind === 'video' ? 'video' : 'image';
        previewUrl.value = resolved;
      } else if (item.kind === 'video') {
        previewError.value = t('iphone.photos.previewVideoUnavailable');
      }
    } else if (res.error.message === 'preview_video_too_large') {
      previewError.value = t('iphone.photos.previewVideoTooLarge');
    } else if (res.error.message === 'preview_image_too_large') {
      previewError.value = t('iphone.photos.previewImageTooLarge');
    } else if (item.kind === 'video') {
      previewError.value = t('iphone.photos.previewVideoUnavailable');
    } else if (!thumbUrls.value[item.remotePath]) {
      previewError.value = t('iphone.photos.previewUnavailable');
    }
  } catch {
    if (unmounted || gen !== previewGen) return;
    if (item.kind === 'video') {
      previewError.value = t('iphone.photos.previewVideoUnavailable');
    } else if (!thumbUrls.value[item.remotePath]) {
      previewError.value = t('iphone.photos.previewUnavailable');
    }
  } finally {
    if (!unmounted && gen === previewGen) {
      previewLoading.value = false;
    }
  }
}

function stepPreview(delta: number) {
  const idx = previewIndex.value;
  if (idx < 0) return;
  const next = visibleItems.value[idx + delta];
  if (next) void openPreview(next);
}

function itemIcon(item: IphonePhotoItem): string {
  if (item.icloudOnly) return 'cloud';
  if (item.kind === 'video') return 'film';
  return 'image';
}

function placeholderTintClass(item: IphonePhotoItem): string {
  if (item.icloudOnly) return 'iphone-thumb-cloud';
  if (item.kind === 'video') return 'iphone-thumb-video';
  if (item.kind === 'pro_raw') return 'iphone-thumb-raw';
  if (item.kind === 'live_photo') return 'iphone-thumb-live';
  return 'bg-surface-inset';
}
</script>

<template>
  <div class="flex flex-col gap-14px">
    <!-- Top incremental archive summary with integrated iCloud status strip -->
    <section class="overflow-hidden rounded-big border border-solid border-line-subtle bg-surface-card">
      <div class="flex flex-wrap items-center justify-between gap-14px px-18px py-14px">
        <div class="min-w-0 flex-1">
          <div class="flex flex-wrap items-center gap-8px">
            <span class="text-14px font-600 text-ink-primary">{{ t('iphone.photos.archiveSummaryTitle') }}</span>
            <OnChip size="sm" tone="info">
              {{
                t('iphone.photos.unarchivedBadge', {
                  count: summary.unarchivedCount,
                  size: fmtBytes(summary.unarchivedBytes)
                })
              }}
            </OnChip>
            <OnChip v-if="summary.icloudOnlyCount > 0" size="sm" tone="warning" icon="cloud">
              {{ t('iphone.photos.icloudOnlySkipped', { count: summary.icloudOnlyCount }) }}
            </OnChip>
          </div>
          <div class="mt-4px truncate font-mono text-12px text-ink-tertiary" :title="summary.destDir">
            {{ t('iphone.photos.destLayout', { dir: summary.destDir }) }}
          </div>
        </div>
        <div class="flex flex-wrap items-center gap-8px">
          <OnButton v-if="selectedItems.length" variant="ghost" size="sm" @click="clearSelection">
            {{ t('iphone.cleanup.summary.clearSelection') }}
          </OnButton>
          <OnButton variant="secondary" size="sm" @click="selectAllUnarchived">
            {{ t('iphone.photos.selectAllUnarchived') }}
          </OnButton>
        </div>
      </div>

      <!-- Integrated iCloud status notice (no stacked standalone banner) -->
      <div
        v-if="summary.icloudPhotosEnabled === true"
        class="flex items-start gap-8px border-t border-t-solid border-line-subtle bg-status-warning-subtle px-18px py-9px text-12px leading-[1.5] text-ink-primary"
        role="status"
      >
        <OnIcon name="triangle-alert" :size="14" class="mt-2px shrink-0 text-status-warning" />
        <span>{{ t('iphone.photos.icloudGuard') }}</span>
      </div>
      <div
        v-else-if="summary.icloudPhotosEnabled === null"
        class="flex items-start gap-8px border-t border-t-solid border-line-subtle bg-surface-card-alt px-18px py-9px text-12px leading-[1.5] text-ink-secondary"
        role="status"
      >
        <OnIcon name="info" :size="14" class="mt-2px shrink-0 text-status-info" />
        <span>{{ t('iphone.cleanup.icloudUnknownBanner') }}</span>
      </div>
    </section>

    <!-- Last export confirmation -->
    <div
      v-if="lastExport"
      class="flex flex-wrap items-start gap-8px rounded-default border border-solid border-line-subtle px-14px py-10px text-12.5px text-ink-primary"
      :class="lastExport.failedCount > 0 ? 'bg-status-warning-subtle' : 'bg-status-success-subtle'"
      role="status"
    >
      <OnIcon
        :name="lastExport.failedCount > 0 ? 'triangle-alert' : 'circle-check'"
        :size="15"
        class="mt-2px shrink-0"
        :class="lastExport.failedCount > 0 ? 'text-status-warning' : 'text-status-success'"
      />
      <div class="min-w-0 flex-1">
        <div>
          {{
            t('iphone.photos.lastExportSummary', {
              exported: lastExport.exportedCount,
              size: fmtBytes(lastExport.exportedBytes),
              skippedCloud: lastExport.skippedIcloudOnly
            })
          }}
        </div>
        <div v-if="lastExport.failedCount > 0" class="mt-4px text-12px text-ink-secondary">
          {{
            t('iphone.photos.failedSummary', {
              count: lastExport.failedCount,
              files: lastExport.failedFiles.slice(0, 3).join(', ')
            })
          }}
        </div>
        <div v-if="lastExport.checklistPath" class="mt-2px font-mono text-11.5px text-ink-secondary">
          {{ lastExport.checklistPath }}
        </div>
      </div>
    </div>

    <!-- Filter chips & export mode segmented -->
    <div class="flex flex-wrap items-center justify-between gap-10px">
      <div class="flex flex-wrap items-center gap-6px">
        <OnButton
          v-for="key in filterOptions"
          :key="key"
          size="xs"
          :variant="filter === key ? 'primary' : 'secondary'"
          @click="filter = key"
        >
          {{ t(`iphone.photos.filters.${key}`) }}
          <span v-if="filterCounts[key] > 0" class="ml-4px opacity-75 tabular-nums">({{ filterCounts[key] }})</span>
        </OnButton>
      </div>
      <OnSegmented
        v-model="exportMode"
        size="sm"
        :options="modeOptions"
        :aria-label="t('iphone.photos.exportModeLabel')"
      />
    </div>

    <!-- Paginated Media Grid with Real Lazy Thumbnails -->
    <div
      v-if="visibleItems.length"
      class="grid grid-cols-4 gap-12px max-[1120px]:grid-cols-3 max-[760px]:grid-cols-2 max-[520px]:grid-cols-1"
    >
      <OnCard
        v-for="item in visibleItems"
        :key="item.id"
        padding="none"
        class="group overflow-hidden transition-colors duration-fast"
        :class="selected.has(item.id) ? 'border-brand-coral' : ''"
      >
        <div
          class="relative h-148px overflow-hidden border-b border-b-solid border-line-subtle"
          :class="placeholderTintClass(item)"
        >
          <!-- Clickable preview layer -->
          <button
            type="button"
            class="block h-full w-full cursor-pointer border-0 bg-transparent p-0 outline-none focus-visible:shadow-focus-ring"
            :aria-label="t('iphone.photos.previewAction', { name: item.filename })"
            @click="openPreview(item)"
          >
            <img
              v-if="thumbUrls[item.remotePath]"
              :src="thumbUrls[item.remotePath]"
              :alt="item.filename"
              loading="lazy"
              class="h-full w-full object-cover transition-transform duration-200 group-hover:scale-[1.03]"
              @error="onThumbError(item.remotePath)"
            />
            <div v-else class="flex h-full w-full flex-col items-center justify-center gap-6px">
              <OnIcon
                :name="itemIcon(item)"
                :size="28"
                class="text-ink-tertiary"
                :class="thumbLoading.has(item.remotePath) ? 'animate-pulse' : ''"
              />
              <span v-if="thumbLoading.has(item.remotePath)" class="text-11px text-ink-tertiary">
                {{ t('iphone.photos.loadingThumb') }}
              </span>
            </div>
            <span
              v-if="item.kind === 'video' && thumbUrls[item.remotePath]"
              class="pointer-events-none absolute left-1/2 top-1/2 grid h-36px w-36px -translate-x-1/2 -translate-y-1/2 place-items-center rounded-full bg-black/55 text-white backdrop-blur-4px"
            >
              <OnIcon name="film" :size="17" />
            </span>
          </button>

          <!-- Top overlay: selection checkbox & status badge -->
          <div
            class="pointer-events-none absolute inset-x-0 top-0 flex items-center justify-between gap-6px p-10px"
            :class="thumbUrls[item.remotePath] ? 'iphone-thumb-scrim-top' : ''"
          >
            <div class="pointer-events-auto rounded-small bg-surface-card/75 p-2px backdrop-blur-4px">
              <OnCheckbox
                :model-value="selected.has(item.id)"
                :disabled="item.icloudOnly"
                :aria-label="item.filename"
                :title="item.icloudOnly ? t('iphone.photos.icloudOnlyTooltip') : undefined"
                @update:model-value="checked => toggleItem(item, checked)"
              />
            </div>
            <OnChip size="sm" :tone="item.icloudOnly ? 'warning' : item.archived ? 'success' : 'neutral'">
              {{
                item.icloudOnly
                  ? t('iphone.photos.status.icloudOnly')
                  : item.archived
                    ? t('iphone.photos.status.archived')
                    : t('iphone.photos.status.unarchived')
              }}
            </OnChip>
          </div>

          <!-- Bottom overlay: media kind & dimensions -->
          <div
            class="pointer-events-none absolute inset-x-0 bottom-0 flex items-center justify-between px-10px py-7px text-11px tabular-nums"
            :class="thumbUrls[item.remotePath] ? 'iphone-thumb-scrim-bottom text-white/90' : 'text-ink-tertiary'"
          >
            <span class="flex items-center gap-4px font-500">
              <OnIcon v-if="item.kind === 'video'" name="film" :size="12" />
              {{ t(`iphone.photos.kinds.${item.kind}`) }}
            </span>
            <span v-if="item.width && item.height">{{ item.width }}×{{ item.height }}</span>
          </div>
        </div>

        <div class="p-11px">
          <div class="truncate font-mono text-12px font-500 text-ink-primary" :title="item.remotePath">
            {{ item.filename }}
          </div>
          <div class="mt-4px flex items-center justify-between text-11.5px tabular-nums text-ink-tertiary">
            <span>{{ item.icloudOnly ? t('iphone.photos.zeroKbGuard') : fmtBytes(item.sizeBytes) }}</span>
            <span>{{ formatDate(item.capturedAt * 1000, { locale: appLocale }) }}</span>
          </div>
        </div>
      </OnCard>
    </div>

    <OnCard v-else>
      <OnEmpty icon="lucide:image" :title="t('iphone.photos.emptyFilterTitle')" />
    </OnCard>

    <!-- Load more pagination control for large libraries -->
    <div v-if="remainingCount > 0" class="flex justify-center pt-4px">
      <OnButton variant="secondary" size="sm" @click="visibleLimit += PAGE_SIZE">
        {{ t('iphone.photos.loadMore', { remaining: remainingCount }) }}
      </OnButton>
    </div>

    <!-- Sticky archive dock with opaque bottom fade so scrolling rows never bleed underneath -->
    <div class="iphone-dock-wrap pointer-events-none sticky bottom-0 z-sticky mt-4px pb-12px pt-18px">
      <div
        class="pointer-events-auto flex flex-wrap items-center gap-12px rounded-big border border-solid border-line-default bg-component-toast-bg py-10px pl-16px pr-10px shadow-toast backdrop-blur-8px"
        role="region"
        :aria-label="t('iphone.tabs.photos')"
      >
        <span class="min-w-0 flex-1">
          <span class="block text-13px font-600 text-ink-primary tabular-nums">
            {{
              selectedItems.length
                ? t('iphone.photos.footer.selected', { count: selectedItems.length, size: fmtBytes(selectedBytes) })
                : t('iphone.photos.footer.allUnarchived', {
                    count: summary.unarchivedCount,
                    size: fmtBytes(summary.unarchivedBytes)
                  })
            }}
          </span>
          <span class="block truncate text-12px text-ink-tertiary">
            {{ t('iphone.photos.footer.archiveOnlyHint') }}
          </span>
        </span>
        <OnButton
          variant="primary"
          icon="download"
          :loading="busy"
          :disabled="busy || (!selectedItems.length && !summary.unarchivedCount)"
          @click="runExport"
        >
          {{
            selectedItems.length ? t('iphone.photos.footer.archiveSelected') : t('iphone.photos.footer.archiveAllNew')
          }}
        </OnButton>
      </div>
    </div>

    <!-- Photo / Video Preview Lightbox (HD image + native HTML5 video player) -->
    <OnModal
      :open="previewItem !== null"
      size="lg"
      :title="previewItem?.filename ?? ''"
      :description="previewItem?.remotePath ?? ''"
      @update:open="
        open => {
          if (!open) closePreview();
        }
      "
    >
      <template v-if="previewItem">
        <div
          class="relative flex max-h-460px min-h-260px items-center justify-center overflow-hidden rounded-default border border-solid border-line-subtle bg-surface-inset"
        >
          <video
            v-if="previewMediaKind === 'video' && previewUrl"
            :key="previewUrl"
            :src="previewUrl"
            controls
            autoplay
            playsinline
            class="max-h-460px w-full bg-black"
          />
          <img
            v-else-if="previewUrl || thumbUrls[previewItem.remotePath]"
            :src="previewUrl || thumbUrls[previewItem.remotePath]"
            :alt="previewItem.filename"
            class="max-h-460px w-auto max-w-full object-contain"
          />
          <div v-else class="flex flex-col items-center gap-8px p-24px text-center text-12.5px text-ink-tertiary">
            <OnIcon :name="itemIcon(previewItem)" :size="36" :class="previewLoading ? 'animate-pulse' : ''" />
            <span>
              {{
                previewItem.icloudOnly
                  ? t('iphone.photos.icloudOnlyTooltip')
                  : previewLoading
                    ? t('iphone.photos.loadingPreview')
                    : (previewError ?? t('iphone.photos.previewUnavailable'))
              }}
            </span>
          </div>

          <div
            v-if="previewLoading && (previewUrl || thumbUrls[previewItem.remotePath])"
            class="absolute bottom-10px right-10px flex items-center gap-6px rounded-full bg-black/65 px-10px py-4px text-11.5px text-white backdrop-blur-4px"
          >
            <OnIcon name="loader-circle" :size="13" class="animate-spin" />
            <span>{{ t('iphone.photos.loadingPreview') }}</span>
          </div>
        </div>

        <div
          v-if="previewError && (previewUrl || thumbUrls[previewItem.remotePath])"
          class="mt-10px flex items-center gap-8px rounded-default bg-status-warning-subtle px-12px py-8px text-12px text-ink-primary"
          role="status"
        >
          <OnIcon name="triangle-alert" :size="14" class="shrink-0 text-status-warning" />
          <span>{{ previewError }}</span>
        </div>

        <div class="mt-12px flex flex-wrap items-center gap-10px text-12px text-ink-secondary tabular-nums">
          <OnChip size="sm" tone="neutral">{{ t(`iphone.photos.kinds.${previewItem.kind}`) }}</OnChip>
          <span>{{ previewItem.icloudOnly ? t('iphone.photos.zeroKbGuard') : fmtBytes(previewItem.sizeBytes) }}</span>
          <span>·</span>
          <span>{{ formatDate(previewItem.capturedAt * 1000, { locale: appLocale }) }}</span>
          <template v-if="previewItem.width && previewItem.height">
            <span>·</span>
            <span>{{ previewItem.width }}×{{ previewItem.height }}</span>
          </template>
        </div>
      </template>

      <template #footer>
        <div class="flex w-full flex-wrap items-center justify-between gap-8px">
          <div class="flex items-center gap-6px">
            <OnButton
              variant="secondary"
              size="sm"
              icon="chevron-left"
              :disabled="previewIndex <= 0"
              @click="stepPreview(-1)"
            >
              {{ t('iphone.photos.prevItem') }}
            </OnButton>
            <OnButton
              variant="secondary"
              size="sm"
              icon="chevron-right"
              :disabled="previewIndex < 0 || previewIndex >= visibleItems.length - 1"
              @click="stepPreview(1)"
            >
              {{ t('iphone.photos.nextItem') }}
            </OnButton>
          </div>
          <div class="flex items-center gap-8px">
            <OnButton variant="ghost" @click="closePreview">{{ t('iphone.common.close') }}</OnButton>
            <OnButton
              v-if="previewItem && !previewItem.icloudOnly && !previewItem.archived"
              variant="primary"
              icon="download"
              :disabled="busy"
              @click="exportSingle(previewItem)"
            >
              {{ t('iphone.photos.archiveSingle') }}
            </OnButton>
          </div>
        </div>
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

.iphone-thumb-scrim-top {
  background: linear-gradient(to bottom, rgba(0, 0, 0, 0.45), transparent);
}

.iphone-thumb-scrim-bottom {
  background: linear-gradient(to top, rgba(0, 0, 0, 0.62), transparent);
}

.iphone-thumb-video {
  background: linear-gradient(
    145deg,
    color-mix(in srgb, var(--on-status-info) 12%, var(--on-surface-inset)),
    var(--on-surface-inset)
  );
}

.iphone-thumb-raw {
  background: linear-gradient(
    145deg,
    color-mix(in srgb, var(--on-brand-coral) 12%, var(--on-surface-inset)),
    var(--on-surface-inset)
  );
}

.iphone-thumb-live {
  background: linear-gradient(
    145deg,
    color-mix(in srgb, var(--on-status-success) 10%, var(--on-surface-inset)),
    var(--on-surface-inset)
  );
}

.iphone-thumb-cloud {
  background: linear-gradient(
    145deg,
    color-mix(in srgb, var(--on-status-warning) 10%, var(--on-surface-inset)),
    var(--on-surface-inset)
  );
}
</style>
