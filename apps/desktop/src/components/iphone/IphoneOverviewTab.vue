<script setup lang="ts">
import { computed } from 'vue';
import { useI18n } from 'vue-i18n';
import { formatBytes, formatDate, formatRelativeTime } from '@opennavo/shared';
import { OnButton, OnCard, OnChip, OnIcon, OnStackBar } from '@opennavo/ui';
import type { OnChipTone, OnStackItem } from '@opennavo/ui';
import type { IphoneOverview, IphonePostureState } from '@/ipc/bindings';
import { useAppLocale } from '@/composables/useAppLocale';

const props = defineProps<{
  overview: IphoneOverview;
  busy?: boolean;
}>();

const emit = defineEmits<{
  navigate: [tab: 'cleanup' | 'backups' | 'photos' | 'messages' | 'apps'];
  startBackup: [];
  recordBattery: [];
}>();

const { t } = useI18n();
const { appLocale } = useAppLocale();

const fmtBytes = (bytes: number) => formatBytes(bytes, { locale: appLocale.value });

const usedBytes = computed<number | null>(() => {
  const cap = props.overview.device.capacityBytes;
  const avail = props.overview.device.availableBytes;
  if (cap == null || avail == null) return null;
  return Math.max(0, cap - avail);
});

const batteryLevel = computed<number | null>(
  () => props.overview.battery?.currentPercent ?? props.overview.device.batteryPercent ?? null
);

const isCharging = computed<boolean>(() =>
  Boolean(props.overview.battery?.isCharging ?? props.overview.device.isCharging)
);

const latestRecordedPoint = computed(
  () => props.overview.batteryHistory[props.overview.batteryHistory.length - 1] ?? null
);

const storageItems = computed<OnStackItem[]>(() =>
  props.overview.storage.map(item => ({
    key: item.key,
    label: t(`iphone.overview.storageKeys.${item.key}`),
    value: item.bytes,
    display: fmtBytes(item.bytes)
  }))
);

const batteryChart = computed(() => {
  const pts = props.overview.batteryHistory.filter(p => p.healthPercent !== null);
  const width = 360;
  const height = 112;
  const padX = 16;
  const padY = 14;
  if (!pts.length) return { polyline: '', dots: [] as { x: number; y: number; label: string }[] };
  const percents = pts.map(p => p.healthPercent ?? 100);
  const minVal = Math.min(80, ...percents);
  const maxVal = Math.max(100, ...percents);
  const span = Math.max(1, maxVal - minVal);
  const stepX = pts.length > 1 ? (width - padX * 2) / (pts.length - 1) : 0;
  const dots = pts.map((p, idx) => {
    const pct = p.healthPercent ?? 100;
    const x = pts.length > 1 ? padX + idx * stepX : width / 2;
    const y = padY + ((maxVal - pct) / span) * (height - padY * 2);
    return {
      x: Math.round(x * 10) / 10,
      y: Math.round(y * 10) / 10,
      label: t('iphone.overview.batteryPointTooltip', {
        percent: pct.toFixed(1),
        cycles: p.cycleCount,
        date: formatDate(p.recordedAt * 1000, { locale: appLocale.value })
      })
    };
  });
  return {
    polyline: dots.map(d => `${d.x},${d.y}`).join(' '),
    dots
  };
});

function postureTone(id: string, state: IphonePostureState, count: number): OnChipTone {
  if (id === 'developer_mode' && count > 0) return 'warning';
  if (state === 'ok') return 'success';
  if (state === 'warn') return 'warning';
  if (state === 'unknown') return 'neutral';
  return 'info';
}

function postureBadge(id: string, state: IphonePostureState, count: number): string {
  if (state === 'unknown') return t('iphone.overview.posture.notProbed');
  if (id === 'developer_mode' && count > 0) return t('iphone.overview.posture.enabled');
  if (id === 'stix2_indicators' && state === 'info') return t('iphone.overview.posture.stix2Neutral');
  if (state === 'ok') return t('iphone.overview.posture.noneFound');
  if (state === 'warn') return t('iphone.overview.posture.matchedCount', { count });
  return t('iphone.overview.posture.offOrNeutral');
}
</script>

<template>
  <div class="flex flex-col gap-16px">
    <!-- 3-metric top strip -->
    <div class="grid grid-cols-3 gap-12px max-[900px]:grid-cols-1">
      <OnCard>
        <div class="flex items-start justify-between gap-8px">
          <div class="text-12px text-ink-tertiary">{{ t('iphone.overview.storageCardTitle') }}</div>
          <OnIcon name="hard-drive" :size="15" class="text-ink-tertiary" />
        </div>
        <div class="mt-8px flex items-baseline gap-6px">
          <span class="text-24px font-600 leading-none tabular-nums text-ink-primary">
            {{
              overview.device.availableBytes != null
                ? fmtBytes(overview.device.availableBytes)
                : t('iphone.common.notProbed')
            }}
          </span>
          <span v-if="overview.device.availableBytes != null" class="text-12px text-ink-tertiary">
            {{ t('iphone.overview.availableSuffix') }}
          </span>
        </div>
        <div class="mt-6px text-12px text-ink-secondary tabular-nums">
          {{
            usedBytes != null && overview.device.capacityBytes != null
              ? t('iphone.overview.usedOfTotal', {
                  used: fmtBytes(usedBytes),
                  total: fmtBytes(overview.device.capacityBytes)
                })
              : t('iphone.overview.storageNotProbed')
          }}
        </div>
        <div
          class="mt-12px flex items-center justify-between gap-8px border-t border-t-solid border-line-subtle pt-10px"
        >
          <span class="text-12px text-ink-tertiary tabular-nums">
            {{ t('iphone.overview.directReclaimable', { size: fmtBytes(overview.device.directReclaimableBytes) }) }}
          </span>
          <OnButton variant="ghost" size="xs" @click="emit('navigate', 'cleanup')">
            {{ t('iphone.overview.openCleanup') }}
          </OnButton>
        </div>
      </OnCard>

      <OnCard>
        <div class="flex items-start justify-between gap-8px">
          <div class="text-12px text-ink-tertiary">{{ t('iphone.overview.batteryCardTitle') }}</div>
          <OnIcon
            :name="isCharging ? 'battery-charging' : 'battery'"
            :size="15"
            :class="isCharging ? 'text-status-success' : 'text-ink-tertiary'"
          />
        </div>
        <div class="mt-8px flex items-baseline gap-8px">
          <span class="text-24px font-600 leading-none tabular-nums text-ink-primary">
            {{
              overview.battery?.healthPercent != null
                ? t('iphone.common.percentValue', { value: overview.battery.healthPercent.toFixed(1) })
                : '—'
            }}
          </span>
          <OnChip v-if="overview.battery" size="sm" tone="neutral">
            {{ t('iphone.overview.batteryCycles', { count: overview.battery.cycleCount }) }}
          </OnChip>
        </div>
        <div class="mt-6px text-12px text-ink-secondary tabular-nums">
          {{
            overview.battery
              ? t('iphone.overview.batteryMah', {
                  nominal: overview.battery.nominalMah,
                  design: overview.battery.designMah
                })
              : t('iphone.overview.batteryUnavailable')
          }}
        </div>
        <div
          class="mt-12px flex items-center justify-between gap-8px border-t border-t-solid border-line-subtle pt-10px"
        >
          <span class="text-12px text-ink-tertiary tabular-nums">
            {{
              overview.battery?.powerWatts != null && overview.battery?.temperatureC != null
                ? t('iphone.overview.batteryPowerTemp', {
                    watts: overview.battery.powerWatts.toFixed(1),
                    temp: overview.battery.temperatureC.toFixed(1)
                  })
                : batteryLevel != null
                  ? t('iphone.overview.batteryLevelOnly', { level: batteryLevel })
                  : t('iphone.common.notProbed')
            }}
          </span>
          <OnChip v-if="batteryLevel != null" size="sm" :tone="isCharging ? 'success' : 'neutral'">
            {{ isCharging ? t('iphone.overview.batteryCharging') : t('iphone.overview.batteryOnBattery') }}
          </OnChip>
        </div>
      </OnCard>

      <OnCard>
        <div class="flex items-start justify-between gap-8px">
          <div class="text-12px text-ink-tertiary">{{ t('iphone.overview.backupCardTitle') }}</div>
          <OnChip size="sm" :tone="overview.backupRepoOnline ? 'success' : 'warning'" dot>
            {{ overview.backupRepoOnline ? t('iphone.overview.repoOnline') : t('iphone.overview.repoOffline') }}
          </OnChip>
        </div>
        <div class="mt-8px text-20px font-600 leading-tight text-ink-primary">
          {{
            overview.device.lastBackupAt
              ? formatRelativeTime(overview.device.lastBackupAt * 1000, { locale: appLocale })
              : t('iphone.overview.neverBackedUp')
          }}
        </div>
        <div class="mt-6px truncate font-mono text-11.5px text-ink-tertiary" :title="overview.backupRepoPath">
          {{ overview.backupRepoPath }}
        </div>
        <div
          class="mt-12px flex items-center justify-between gap-8px border-t border-t-solid border-line-subtle pt-10px"
        >
          <span class="text-12px text-ink-tertiary tabular-nums">
            {{ t('iphone.overview.repoFree', { size: fmtBytes(overview.backupRepoFreeBytes) }) }}
          </span>
          <OnButton variant="secondary" size="xs" :disabled="busy" @click="emit('startBackup')">
            {{ t('iphone.overview.backupNow') }}
          </OnButton>
        </div>
      </OnCard>
    </div>

    <!-- Storage breakdown + Battery history (single source of truth for recording readings) -->
    <div class="grid grid-cols-2 gap-16px max-[960px]:grid-cols-1">
      <OnCard>
        <div class="mb-12px flex items-center justify-between gap-8px">
          <div>
            <h2 class="m-0 text-14px font-600 text-ink-primary">{{ t('iphone.overview.storageBreakdownTitle') }}</h2>
            <p class="m-0 mt-2px text-12px text-ink-tertiary">{{ t('iphone.overview.storageBreakdownHint') }}</p>
          </div>
          <OnChip v-if="overview.device.systemDataBytes != null" size="sm" tone="neutral">
            {{ t('iphone.overview.systemDataChip', { size: fmtBytes(overview.device.systemDataBytes) }) }}
          </OnChip>
        </div>
        <OnStackBar
          v-if="storageItems.length"
          :items="storageItems"
          :caption="t('iphone.overview.storageBreakdownTitle')"
          :format="fmtBytes"
        />
        <div
          v-else
          class="rounded-default border border-solid border-line-subtle bg-surface-inset px-12px py-14px text-12px text-ink-tertiary"
        >
          {{ t('iphone.overview.storageNotProbed') }}
        </div>
        <div
          class="mt-14px flex items-center justify-between gap-10px rounded-default bg-surface-card-alt px-12px py-10px"
        >
          <span class="text-12px leading-[1.45] text-ink-secondary">
            {{ t('iphone.overview.systemDataHonestNote') }}
          </span>
          <OnButton variant="ghost" size="xs" @click="emit('navigate', 'cleanup')">
            {{ t('iphone.overview.viewDetails') }}
          </OnButton>
        </div>
      </OnCard>

      <OnCard>
        <div class="mb-12px flex items-center justify-between gap-8px">
          <div>
            <h2 class="m-0 text-14px font-600 text-ink-primary">{{ t('iphone.overview.batteryTrendTitle') }}</h2>
            <p class="m-0 mt-2px text-12px text-ink-tertiary">
              {{ t('iphone.overview.batteryTrendPoints', { count: overview.batteryHistory.length }) }}
            </p>
          </div>
          <OnButton
            variant="secondary"
            size="xs"
            icon="plus"
            :disabled="busy || !overview.battery"
            :title="!overview.battery ? t('iphone.overview.batteryRecordUnavailable') : undefined"
            @click="emit('recordBattery')"
          >
            {{ t('iphone.overview.recordToday') }}
          </OnButton>
        </div>

        <div class="rounded-default border border-solid border-line-subtle bg-surface-inset p-12px">
          <svg
            viewBox="0 0 360 112"
            class="h-112px w-full overflow-visible"
            role="img"
            :aria-label="t('iphone.overview.batteryTrendTitle')"
          >
            <line x1="16" y1="20" x2="344" y2="20" class="stroke-line-subtle" stroke-dasharray="3 3" />
            <line x1="16" y1="56" x2="344" y2="56" class="stroke-line-subtle" stroke-dasharray="3 3" />
            <line x1="16" y1="92" x2="344" y2="92" class="stroke-line-subtle" stroke-dasharray="3 3" />
            <polyline
              v-if="batteryChart.polyline"
              :points="batteryChart.polyline"
              fill="none"
              class="stroke-brand-coral"
              stroke-width="2"
              stroke-linecap="round"
              stroke-linejoin="round"
            />
            <g v-for="(dot, index) in batteryChart.dots" :key="index">
              <circle :cx="dot.x" :cy="dot.y" r="4" class="fill-brand-coral">
                <title>{{ dot.label }}</title>
              </circle>
            </g>
          </svg>
        </div>

        <div class="mt-10px flex flex-wrap items-center justify-between gap-8px text-12px text-ink-tertiary">
          <span>{{
            t('iphone.overview.batteryChipModel', { chip: overview.device.chip, ios: overview.device.iosVersion })
          }}</span>
          <span v-if="!overview.battery">{{ t('iphone.overview.batteryRecordUnavailable') }}</span>
          <span v-else-if="latestRecordedPoint">
            {{
              t('iphone.overview.batteryLastRecorded', {
                time: formatRelativeTime(latestRecordedPoint.recordedAt * 1000, { locale: appLocale })
              })
            }}
          </span>
        </div>
      </OnCard>
    </div>

    <!-- Read-only security posture -->
    <OnCard padding="none">
      <div
        class="flex flex-wrap items-center justify-between gap-10px border-b border-b-solid border-line-subtle px-18px py-14px"
      >
        <div>
          <h2 class="m-0 text-14px font-600 text-ink-primary">{{ t('iphone.overview.posture.title') }}</h2>
          <p class="m-0 mt-2px text-12px text-ink-tertiary">{{ t('iphone.overview.posture.subtitle') }}</p>
        </div>
        <OnChip size="sm" tone="neutral" icon="shield-check">
          {{ t('iphone.overview.posture.readOnlyBadge') }}
        </OnChip>
      </div>
      <ul class="m-0 list-none p-0">
        <li
          v-for="item in overview.posture"
          :key="item.id"
          class="flex flex-wrap items-center justify-between gap-10px border-b border-b-solid border-line-subtle px-18px py-12px last:border-b-0"
        >
          <div class="min-w-0 flex-1">
            <div class="text-13px font-500 text-ink-primary">
              {{ t(`iphone.overview.posture.items.${item.id}.title`) }}
            </div>
            <div class="mt-2px text-12px text-ink-tertiary">
              {{ t(`iphone.overview.posture.items.${item.id}.hint`) }}
              <template v-if="item.backupAt">
                ·
                {{
                  t('iphone.overview.posture.basedOnBackup', {
                    time: formatRelativeTime(item.backupAt * 1000, { locale: appLocale })
                  })
                }}
              </template>
            </div>
            <div v-if="item.detail" class="mt-3px truncate text-11.5px text-ink-secondary" :title="item.detail">
              {{ item.detail }}
            </div>
          </div>
          <OnChip size="sm" :tone="postureTone(item.id, item.state, item.count)" dot>
            {{ postureBadge(item.id, item.state, item.count) }}
          </OnChip>
        </li>
      </ul>
      <div class="bg-surface-card-alt px-18px py-10px text-12px text-ink-tertiary">
        {{ t('iphone.overview.posture.footerNote') }}
      </div>
    </OnCard>
  </div>
</template>
