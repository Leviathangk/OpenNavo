<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import { formatBytes, formatDate } from '@opennavo/shared';
import { OnButton, OnCard, OnCheckbox, OnChip, OnIcon, OnSegmented } from '@opennavo/ui';
import type {
  IphonePhotoArchiveSummary,
  IphonePhotoExportMode,
  IphonePhotoExportResult,
  IphonePhotoItem
} from '@/ipc/bindings';
import { useAppLocale } from '@/composables/useAppLocale';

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

type FilterKey = 'all' | 'unarchived' | 'video' | 'pro_raw' | 'live_photo' | 'icloud_only';
const filter = ref<FilterKey>('all');
const exportMode = ref<IphonePhotoExportMode>('keep_originals');
const selected = ref<Set<string>>(new Set());

watch(
  () => props.deviceUdid,
  () => {
    selected.value = new Set();
  }
);

const filterOptions: FilterKey[] = ['all', 'unarchived', 'video', 'pro_raw', 'live_photo', 'icloud_only'];

const modeOptions = computed(() => [
  { value: 'keep_originals' as const, label: t('iphone.photos.modes.keepOriginals') },
  { value: 'convert_jpg' as const, label: t('iphone.photos.modes.convertJpg') }
]);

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

const selectedItems = computed(() => props.summary.items.filter(p => selected.value.has(p.id) && !p.icloudOnly));
const selectedBytes = computed(() => selectedItems.value.reduce((s, p) => s + p.sizeBytes, 0));

function runExport() {
  const ids = selectedItems.value.map(p => p.id);
  emit('exportSelected', ids, exportMode.value, props.deviceUdid ?? undefined);
  selected.value = new Set();
}

function itemIcon(item: IphonePhotoItem): string {
  if (item.icloudOnly) return 'cloud';
  if (item.kind === 'video') return 'film';
  return 'image';
}
</script>

<template>
  <div class="flex flex-col gap-14px">
    <!-- Top incremental archive summary -->
    <OnCard>
      <div class="flex flex-wrap items-center justify-between gap-14px">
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
          <OnButton variant="secondary" size="sm" @click="selectAllUnarchived">
            {{ t('iphone.photos.selectAllUnarchived') }}
          </OnButton>
        </div>
      </div>
    </OnCard>

    <!-- iCloud Photos read-only / archive-only notice -->
    <div
      v-if="summary.icloudPhotosEnabled === true"
      class="flex items-start gap-10px rounded-default border border-solid border-line-subtle bg-status-warning-subtle px-14px py-10px text-12.5px leading-[1.5] text-ink-primary"
      role="status"
    >
      <OnIcon name="triangle-alert" :size="15" class="mt-2px shrink-0 text-status-warning" />
      <span>{{ t('iphone.photos.icloudGuard') }}</span>
    </div>
    <div
      v-else-if="summary.icloudPhotosEnabled === null"
      class="flex items-start gap-10px rounded-default border border-solid border-line-subtle bg-status-info-subtle px-14px py-10px text-12px leading-[1.5] text-ink-primary"
      role="status"
    >
      <OnIcon name="info" :size="15" class="mt-2px shrink-0 text-status-info" />
      <span>{{ t('iphone.cleanup.icloudUnknownBanner') }}</span>
    </div>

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
        </OnButton>
      </div>
      <OnSegmented
        v-model="exportMode"
        size="sm"
        :options="modeOptions"
        :aria-label="t('iphone.photos.exportModeLabel')"
      />
    </div>

    <!-- Media grid -->
    <div class="grid grid-cols-3 gap-12px max-[960px]:grid-cols-2 max-[640px]:grid-cols-1">
      <OnCard v-for="item in filteredItems" :key="item.id" padding="none">
        <div
          class="flex h-108px flex-col justify-between border-b border-b-solid border-line-subtle bg-surface-inset p-12px"
        >
          <div class="flex items-center justify-between gap-6px">
            <OnCheckbox
              :model-value="selected.has(item.id)"
              :disabled="item.icloudOnly"
              :aria-label="item.filename"
              :title="item.icloudOnly ? t('iphone.photos.icloudOnlyTooltip') : undefined"
              @update:model-value="checked => toggleItem(item, checked)"
            />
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
          <div class="flex items-center justify-center">
            <OnIcon :name="itemIcon(item)" :size="28" class="text-ink-tertiary" />
          </div>
          <div class="flex items-center justify-between text-11px tabular-nums text-ink-tertiary">
            <span>{{ t(`iphone.photos.kinds.${item.kind}`) }}</span>
            <span v-if="item.width && item.height">{{ item.width }}×{{ item.height }}</span>
          </div>
        </div>
        <div class="p-12px">
          <div class="truncate font-mono text-12.5px font-500 text-ink-primary" :title="item.remotePath">
            {{ item.filename }}
          </div>
          <div class="mt-4px flex items-center justify-between text-11.5px tabular-nums text-ink-tertiary">
            <span>{{ item.icloudOnly ? t('iphone.photos.zeroKbGuard') : fmtBytes(item.sizeBytes) }}</span>
            <span>{{ formatDate(item.capturedAt * 1000, { locale: appLocale }) }}</span>
          </div>
        </div>
      </OnCard>
    </div>

    <!-- Sticky archive action bar -->
    <div class="sticky bottom-12px z-sticky mt-4px">
      <div
        class="flex flex-wrap items-center gap-12px rounded-big border border-solid border-line-default bg-component-toast-bg py-10px pl-16px pr-10px shadow-toast backdrop-blur-8px"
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
  </div>
</template>
