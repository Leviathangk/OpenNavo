<script setup lang="ts">
import '@/components/monitor/monitor.css';
import { computed, onBeforeUnmount, onMounted, ref, useTemplateRef, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import { useRoute } from 'vue-router';
import { OnAppIcon, OnButton, OnIcon, OnSegmented } from '@opennavo/ui';
import { IpcError, commands, events, unwrap } from '@/ipc/client';
import type { MonitorModule } from '@/ipc/bindings';
import MonitorCanvasChart from '@/components/monitor/MonitorCanvasChart.vue';
import MonitorModuleBody from '@/components/monitor/MonitorModuleBody.vue';
import MonitorProcesses from '@/components/monitor/MonitorProcesses.vue';
import { MODULE_ICONS, NONE, useMonitorFormat } from '@/components/monitor/meta';
import { METRIC_COLOR_VARS } from '@/components/monitor/monitorTheme';
import { useTrayWindowSize } from '@/composables/useTrayWindowSize';
import { cachedFileSrc } from '@/stores/localApps';
import { MODULES, useMonitorStore } from '@/stores/monitor';
import type { DisplayModule } from '@/stores/monitor';

// The shared menu bar popover (§12 + Argus v2): supports single-module detail (including in-place FanControl)
// and a 2x2 Overview mode with live Canvas sparklines + Top 3 processes.
const content = useTemplateRef<HTMLDivElement>('content');
useTrayWindowSize(content);

const { t, te } = useI18n();
const route = useRoute();
const store = useMonitorStore();
const f = useMonitorFormat();
const fromQuery = () =>
  typeof route.query.module === 'string' && (MODULES as readonly string[]).includes(route.query.module)
    ? (route.query.module as DisplayModule)
    : null;
const module = ref<DisplayModule>(fromQuery() ?? 'cpu');
const popoverMode = ref<'detail' | 'overview'>('detail');
const tabs = ref<DisplayModule[]>([]);
const combined = ref(false);
const opening = ref(false);
const openError = ref<string | null>(null);
let stop: (() => void) | undefined;
let disposed = false;

const normalize = (value: MonitorModule): DisplayModule => (value === 'fans' ? 'sensors' : value);
const canShow = (value: DisplayModule) => (MODULES as readonly string[]).includes(value);

const OVERVIEW_MODULES: readonly DisplayModule[] = ['cpu', 'memory', 'gpu', 'network'];

function subscribe() {
  if (disposed || document.visibilityState === 'hidden') return;
  const wanted: DisplayModule[] =
    popoverMode.value === 'overview'
      ? OVERVIEW_MODULES.filter(m => !store.modules.length || store.modules.includes(m))
      : [module.value];
  void store.subscribe('popover', wanted.length ? wanted : [module.value]).catch(() => undefined);
}
function onVisibility() {
  if (document.visibilityState === 'hidden') void store.unsubscribe('popover');
  else subscribe();
}

onMounted(async () => {
  stop = await events.monitorPopover.listen(event => {
    const modules = [...new Set(event.payload.modules.map(normalize).filter(canShow))];
    const selected = normalize(event.payload.selected);
    combined.value = event.payload.combined;
    tabs.value = modules;
    module.value = modules.includes(selected) ? selected : (modules[0] ?? 'cpu');
    popoverMode.value = 'detail';
    if (module.value === 'sensors') void store.loadHelper().catch(() => undefined);
  });
  if (disposed) {
    stop();
    return;
  }
  document.addEventListener('visibilitychange', onVisibility);
  subscribe();
});
watch([module, popoverMode], subscribe);
watch(fromQuery, next => {
  if (next) module.value = next;
});
onBeforeUnmount(() => {
  disposed = true;
  stop?.();
  document.removeEventListener('visibilitychange', onVisibility);
  void store.unsubscribe('popover');
});

async function openInMain(target: 'detail' | 'settings', mod: DisplayModule = module.value) {
  if (opening.value) return;
  opening.value = true;
  openError.value = null;
  try {
    await unwrap(commands.monitorOpenInMain(target, target === 'detail' ? mod : null));
  } catch (cause) {
    const key = cause instanceof IpcError ? `errors.${cause.code}` : null;
    openError.value = key && te(key) ? t(key) : cause instanceof Error ? cause.message : String(cause);
  } finally {
    opening.value = false;
  }
}

function selectModule(next: DisplayModule) {
  module.value = next;
  popoverMode.value = 'detail';
}

const modeOptions = computed(() => [
  { value: 'detail' as const, label: t('monitor.popover.modeDetail') },
  { value: 'overview' as const, label: t('monitor.popover.modeOverview') }
]);

const overviewTiles = computed(() => {
  const s = store.sample;
  const third: DisplayModule = store.modules.includes('gpu') ? 'gpu' : 'disk';
  const list: DisplayModule[] = ['cpu', 'memory', third, 'network'];
  return list.map(mod => {
    const colorVar = METRIC_COLOR_VARS[mod];
    const label = t(`monitor.modules.${mod}`);
    if (!s) {
      return { module: mod, label, colorVar, value: NONE, meta: '', series: [] as (number | null)[], max: 1 };
    }
    if (mod === 'cpu') {
      return {
        module: mod,
        label,
        colorVar,
        value: f.percent(s.cpu.usage),
        meta: s.cpu.powerWatts != null ? f.watts(s.cpu.powerWatts) : '',
        series: store.series(e => e.cpu.usage).slice(-30),
        max: 1
      };
    }
    if (mod === 'memory') {
      const pct = s.memory.totalBytes > 0 ? s.memory.usedBytes / s.memory.totalBytes : 0;
      return {
        module: mod,
        label,
        colorVar,
        value: f.percent(pct),
        meta: `${f.bytes(s.memory.usedBytes)}`,
        series: store.series(e => (e.memory.totalBytes > 0 ? e.memory.usedBytes / e.memory.totalBytes : 0)).slice(-30),
        max: 1
      };
    }
    if (mod === 'gpu') {
      return {
        module: mod,
        label,
        colorVar,
        value: f.percent(s.gpu?.usage),
        meta: s.gpu?.powerWatts != null ? f.watts(s.gpu.powerWatts) : '',
        series: store.series(e => e.gpu?.usage).slice(-30),
        max: 1
      };
    }
    if (mod === 'disk') {
      return {
        module: mod,
        label,
        colorVar,
        value: f.speed(s.disk.readBytesPerSec + s.disk.writeBytesPerSec),
        meta: '',
        series: store.series(e => e.disk.readBytesPerSec + e.disk.writeBytesPerSec).slice(-30),
        max: undefined
      };
    }
    return {
      module: mod,
      label,
      colorVar,
      value: `↓ ${f.speed(s.network.downBytesPerSec)}`,
      meta: `↑ ${f.speed(s.network.upBytesPerSec)}`,
      series: store.series(e => e.network.downBytesPerSec).slice(-30),
      max: undefined
    };
  });
});

const top3Processes = computed(() =>
  [...(store.sample?.processGroups ?? store.sample?.processes ?? [])].sort((a, b) => b.cpu - a.cpu).slice(0, 3)
);
</script>

<template>
  <div ref="content" class="w-352px max-w-full bg-transparent p-6px">
    <section
      class="monitor-panel flex flex-col gap-10px rounded-panel border border-solid border-line-default p-14px text-ink-primary"
      data-testid="monitor-popover"
    >
      <header class="flex items-center gap-8px">
        <span
          class="grid h-22px w-22px shrink-0 place-items-center rounded-[6px] border border-solid border-line-subtle bg-surface-card-alt text-ink-secondary"
        >
          <OnIcon :name="popoverMode === 'overview' ? 'activity' : MODULE_ICONS[module]" :size="14" />
        </span>
        <b class="truncate text-14px font-600">
          {{ popoverMode === 'overview' ? t('monitor.title') : t(`monitor.modules.${module}`) }}
        </b>
        <span class="ml-auto shrink-0">
          <OnSegmented
            v-model="popoverMode"
            :options="modeOptions"
            size="sm"
            :aria-label="t('monitor.popover.modeLabel')"
            data-testid="monitor-popover-mode"
          />
        </span>
      </header>

      <!-- 2x2 Argus Overview Mode -->
      <template v-if="popoverMode === 'overview'">
        <div class="grid grid-cols-2 gap-8px" data-testid="monitor-popover-overview">
          <button
            v-for="tile in overviewTiles"
            :key="tile.module"
            type="button"
            :data-module="tile.module"
            class="flex cursor-pointer flex-col rounded-default border border-solid border-line-subtle bg-surface-card-alt px-10px pb-6px pt-9px text-left transition-colors hover:border-line-strong"
            @click="openInMain('detail', tile.module)"
          >
            <div class="flex items-center justify-between text-11px text-ink-tertiary">
              <span class="font-600" :style="{ color: `var(${tile.colorVar})` }">● {{ tile.label }}</span>
              <span class="truncate tabular-nums">{{ tile.meta }}</span>
            </div>
            <div class="my-3px truncate text-18px font-650 tabular-nums text-ink-primary">{{ tile.value }}</div>
            <MonitorCanvasChart
              :values="tile.series"
              :color="tile.colorVar"
              :max="tile.max"
              :height="26"
              :line-width="1.4"
              :animate="false"
            />
          </button>
        </div>

        <div v-if="top3Processes.length" class="flex flex-col gap-5px">
          <div class="flex items-center justify-between text-11px text-ink-tertiary">
            <span>{{ t('monitor.popover.topBusy') }}</span>
            <span>{{ t('monitor.modules.cpu') }}</span>
          </div>
          <div v-for="proc in top3Processes" :key="proc.pid" class="flex items-center gap-8px text-12px">
            <OnAppIcon
              kind="cask"
              :token="proc.bundleId ?? proc.name"
              :name="proc.name"
              :src="cachedFileSrc(proc.iconPath)"
              :size="20"
            />
            <span class="min-w-0 flex-1 truncate text-ink-primary">{{ proc.name }}</span>
            <b class="tabular-nums text-ink-primary">{{ f.percent(proc.cpu) }}</b>
          </div>
        </div>
      </template>

      <!-- Single-Module Detail Mode (preserves full FanControl & per-module UX) -->
      <template v-else>
        <div
          v-if="combined && tabs.length > 1"
          class="flex flex-wrap gap-2px"
          role="group"
          :aria-label="t('monitor.title')"
          data-testid="monitor-popover-tabs"
        >
          <button
            v-for="tab in tabs"
            :key="tab"
            type="button"
            class="grid h-24px w-24px place-items-center rounded-[6px] border border-solid outline-none transition-colors duration-fast ease-standard focus-visible:shadow-focus-ring"
            :class="
              tab === module
                ? 'border-line-strong bg-component-segment-active text-ink-primary'
                : 'border-transparent bg-transparent text-ink-tertiary hover:text-ink-primary'
            "
            :aria-label="t(`monitor.modules.${tab}`)"
            :aria-pressed="tab === module"
            :title="t(`monitor.modules.${tab}`)"
            :data-module="tab"
            data-testid="monitor-popover-tab"
            @click="selectModule(tab)"
          >
            <OnIcon :name="MODULE_ICONS[tab]" :size="14" />
          </button>
        </div>
        <MonitorModuleBody :module="module" variant="popover" />
        <MonitorProcesses v-if="module === 'cpu'" sort="cpu" :limit="3" compact />
        <MonitorProcesses v-else-if="module === 'memory'" sort="memory" :limit="3" compact />
        <MonitorProcesses v-else-if="module === 'network'" sort="network" :limit="3" compact />
      </template>

      <p
        v-if="openError"
        role="alert"
        data-testid="monitor-open-error"
        class="m-0 rounded-default bg-status-danger-subtle px-12px py-10px text-12.5px leading-[1.55] text-status-danger"
      >
        {{ t('errors.actionFailed') }}<span v-if="openError"> · {{ openError }}</span>
      </p>
      <footer class="flex gap-8px border-t border-t-solid border-line-subtle pt-10px">
        <OnButton variant="primary" size="sm" class="flex-1" :loading="opening" @click="openInMain('detail')">{{
          t('monitor.popover.open')
        }}</OnButton>
        <OnButton
          variant="secondary"
          size="sm"
          icon="sliders-horizontal"
          :aria-label="t('monitor.popover.settings')"
          :disabled="opening"
          @click="openInMain('settings')"
        />
      </footer>
    </section>
  </div>
</template>

<style>
.monitor-panel {
  background-color: var(--on-surface-card);
}

html[data-opennavo-window='tray-monitor'] {
  background: transparent;
  color-scheme: normal;
}

html[data-opennavo-window='tray-monitor'] body {
  overflow: hidden;
  background: transparent;
}
</style>
