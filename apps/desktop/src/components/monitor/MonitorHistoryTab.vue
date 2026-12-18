<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import { OnAppIcon, OnChip, OnSegmented } from '@opennavo/ui';
import type { MonitorTrendPoint, TrendProcessSummary } from '@/ipc/bindings';
import { cachedFileSrc, localAppIcon, useLocalAppsStore } from '@/stores/localApps';
import { useMonitorStore } from '@/stores/monitor';
import { drawCanvasSpark, prepareMonotoneCurve, replayMonotoneCurve, setupHiDpiCanvas } from './canvasChart';
import { NONE, useMonitorFormat } from './meta';
import {
  heatClass,
  heatTier,
  hexAlpha,
  METRIC_COLOR_VARS,
  resolveCssColor,
  subscribeMonitorTheme
} from './monitorTheme';

export type HistoryRange = '5m' | '15m' | '1h';
export type HistoryMode = 'moment' | 'range';
export type HistoryOverlay = 'temp' | 'fan' | 'none';
type HistoryMetricKey = 'cpu' | 'memory' | 'disk' | 'network' | 'gpu' | 'battery';

const props = defineProps<{
  mode: HistoryMode;
}>();

const { t } = useI18n();
const store = useMonitorStore();
const localApps = useLocalAppsStore();
const f = useMonitorFormat();

function iconSrc(proc: TrendProcessSummary) {
  return cachedFileSrc(proc.iconPath) ?? (proc.bundleId ? localAppIcon(localApps.findByBundleId(proc.bundleId)) : null);
}

const metric = ref<HistoryMetricKey>('cpu');
const overlay = ref<HistoryOverlay>('temp');
const range = ref<HistoryRange>('15m');
const cursorIndex = ref<number>(0);
/** Wall-clock time of a pinned cursor; null while the cursor follows the live edge. */
const pinnedAt = ref<number | null>(null);
const dragging = ref(false);
const hoverInfo = ref<{ x: number; pt: MonitorTrendPoint } | null>(null);

const mainCanvasRef = ref<HTMLCanvasElement | null>(null);
const minimapCanvasRef = ref<HTMLCanvasElement | null>(null);
const stageRef = ref<HTMLElement | null>(null);

const GB = 1e9;
const MB = 1e6;

const SLOT_MS = 5_000;
const RANGE_SLOTS: Record<HistoryRange, number> = { '5m': 60, '15m': 180, '1h': 720 };
const RANGE_WINDOW_MS = 30_000;

let resizeObserver: ResizeObserver | null = null;
let unsubscribeTheme: (() => void) | null = null;
let drawRafId: number | null = null;
let mainW = 0;
let mainH = 0;
let minimapW = 0;
let minimapH = 0;
let stageW = 0;
let stageLeft = 0;
let hasStageRect = false;

function scheduleDraw() {
  if (drawRafId != null) return;
  if (typeof requestAnimationFrame === 'undefined') {
    drawAll();
    return;
  }
  drawRafId = requestAnimationFrame(() => {
    drawRafId = null;
    drawAll();
  });
}

function refreshStageRect() {
  const stage = stageRef.value;
  if (!stage) return;
  const r = stage.getBoundingClientRect();
  stageW = r.width;
  stageLeft = r.left;
  hasStageRect = r.width > 0;
}

onMounted(() => {
  void store.loadTrend().catch(() => undefined);
  window.addEventListener('mouseup', onMouseUp);
  unsubscribeTheme = subscribeMonitorTheme(scheduleDraw);
  if (typeof ResizeObserver !== 'undefined') {
    resizeObserver = new ResizeObserver(entries => {
      for (const entry of entries) {
        if (entry.target === mainCanvasRef.value) {
          mainW = entry.contentRect.width;
          mainH = entry.contentRect.height;
        } else if (entry.target === minimapCanvasRef.value) {
          minimapW = entry.contentRect.width;
          minimapH = entry.contentRect.height;
        } else if (entry.target === stageRef.value) {
          stageW = entry.contentRect.width;
          hasStageRect = false;
        }
      }
      scheduleDraw();
    });
    if (mainCanvasRef.value) resizeObserver.observe(mainCanvasRef.value);
    if (minimapCanvasRef.value) resizeObserver.observe(minimapCanvasRef.value);
    if (stageRef.value) resizeObserver.observe(stageRef.value);
  }
});
onBeforeUnmount(() => {
  if (drawRafId != null) {
    cancelAnimationFrame(drawRafId);
    drawRafId = null;
  }
  window.removeEventListener('mouseup', onMouseUp);
  resizeObserver?.disconnect();
  resizeObserver = null;
  unsubscribeTheme?.();
  unsubscribeTheme = null;
});

const allPoints = computed<MonitorTrendPoint[]>(() => store.trend ?? []);
const slotCount = computed(() => RANGE_SLOTS[range.value]);
const endAt = computed(() => allPoints.value[allPoints.value.length - 1]?.at ?? 0);

/** Fixed 5-second slot timeline; sleep or unsampled gaps stay `null` so time scale and curves never distort. */
const windowSlots = computed<(MonitorTrendPoint | null)[]>(() => {
  const pts = allPoints.value;
  const count = slotCount.value;
  if (!pts.length) return [];
  const end = pts[pts.length - 1]!.at;
  const slots = Array.from<MonitorTrendPoint | null>({ length: count }).fill(null);
  for (const pt of pts) {
    const offset = Math.round((end - pt.at) / SLOT_MS);
    if (offset >= 0 && offset < count) {
      slots[count - 1 - offset] = pt;
    }
  }
  return slots;
});

function slotTime(idx: number): number {
  return endAt.value - (slotCount.value - 1 - idx) * SLOT_MS;
}

/** The newest slot follows live data; an earlier one is pinned to its wall-clock time so new points never shift it. */
function setCursor(idx: number) {
  const slots = windowSlots.value;
  if (!slots.length) {
    cursorIndex.value = 0;
    pinnedAt.value = null;
    return;
  }
  cursorIndex.value = idx;
  pinnedAt.value = idx >= slots.length - 1 ? null : (slots[idx]?.at ?? slotTime(idx));
}

const maxFanAxis = computed(() => {
  const fromHardware = (store.fans ?? []).map(fan => fan.maxRpm);
  const fromTrend = windowSlots.value.map(p => p?.fanRpm ?? 0);
  const top = Math.max(5800, ...fromHardware, ...fromTrend);
  return Math.ceil(top / 100) * 100;
});

watch(
  [windowSlots, range],
  ([slots], [, prevRange]) => {
    if (!slots.length) {
      cursorIndex.value = 0;
      pinnedAt.value = null;
    } else if (prevRange !== range.value) {
      // A new range is a new view: start live at the newest slot.
      pinnedAt.value = null;
      cursorIndex.value = slots.length - 1;
    } else if (pinnedAt.value == null) {
      cursorIndex.value = slots.length - 1;
    } else {
      // Re-derive the index from the pinned timestamp as the window slides, so the moment never drifts.
      const idx = slots.length - 1 - Math.round((endAt.value - pinnedAt.value) / SLOT_MS);
      cursorIndex.value = Math.max(0, Math.min(slots.length - 1, idx));
    }
    scheduleDraw();
  },
  { immediate: true }
);

const currentPoint = computed<MonitorTrendPoint | null>(() => windowSlots.value[cursorIndex.value] ?? null);
const currentAt = computed<number>(() => currentPoint.value?.at ?? (endAt.value ? slotTime(cursorIndex.value) : 0));
const isLiveCursor = computed(() => windowSlots.value.length > 0 && cursorIndex.value >= windowSlots.value.length - 1);

const metricOptions = computed(() => {
  const avail = new Set(store.modules);
  const defs: {
    key: HistoryMetricKey;
    label: string;
    colorVar: string;
    pick: (p: MonitorTrendPoint) => number | null;
    fmt: (v: number | null) => string;
    axisLabel: (v: number) => string;
    fixedMax?: number;
  }[] = [
    {
      key: 'cpu',
      label: t('monitor.modules.cpu'),
      colorVar: METRIC_COLOR_VARS.cpu,
      pick: p => p.cpu,
      fmt: v => f.percent(v),
      axisLabel: v => `${Math.round(v * 100)}%`,
      fixedMax: 1
    },
    {
      key: 'memory',
      label: t('monitor.modules.memory'),
      colorVar: METRIC_COLOR_VARS.memory,
      pick: p => p.memory,
      fmt: v => (v != null && store.system?.memoryBytes ? f.bytes(v * store.system.memoryBytes) : f.percent(v)),
      axisLabel: v => `${Math.round(v * 100)}%`,
      fixedMax: 1
    },
    {
      key: 'disk',
      label: t('monitor.modules.disk'),
      colorVar: METRIC_COLOR_VARS.disk,
      pick: p => (p.diskRead == null && p.diskWrite == null ? null : (p.diskRead ?? 0) + (p.diskWrite ?? 0)),
      fmt: v => f.speed(v),
      axisLabel: v => f.speed(v)
    },
    {
      key: 'network',
      label: t('monitor.modules.network'),
      colorVar: METRIC_COLOR_VARS.network,
      pick: p => (p.netDown == null && p.netUp == null ? null : (p.netDown ?? 0) + (p.netUp ?? 0)),
      fmt: v => f.speed(v),
      axisLabel: v => f.speed(v)
    },
    {
      key: 'gpu',
      label: t('monitor.modules.gpu'),
      colorVar: METRIC_COLOR_VARS.gpu,
      pick: p => p.gpu,
      fmt: v => f.percent(v),
      axisLabel: v => `${Math.round(v * 100)}%`,
      fixedMax: 1
    },
    {
      key: 'battery',
      label: t('monitor.modules.battery'),
      colorVar: METRIC_COLOR_VARS.battery,
      pick: p => p.battery,
      fmt: v => f.percent(v),
      axisLabel: v => `${Math.round(v * 100)}%`,
      fixedMax: 1
    }
  ];
  return defs.filter(d => avail.has(d.key));
});

const activeMeta = computed(() => metricOptions.value.find(m => m.key === metric.value) ?? metricOptions.value[0]!);

/** Automatically detect up to 3 notable peaks spaced apart in the visible window for one-click jump. */
const detectedPeaks = computed(() => {
  const slots = windowSlots.value;
  const meta = activeMeta.value;
  if (!slots.length || !meta) return [];
  const scored = slots
    .map((p, idx) => ({ idx, at: p?.at ?? 0, val: p ? (meta.pick(p) ?? -1) : -1 }))
    .filter(item => item.val > 0 && item.at > 0 && item.idx < slots.length - 1)
    .sort((a, b) => b.val - a.val);
  const minGap = Math.max(3, Math.floor(slots.length / 8));
  const picked: typeof scored = [];
  for (const item of scored) {
    if (picked.every(other => Math.abs(other.idx - item.idx) >= minGap)) {
      picked.push(item);
      if (picked.length === 3) break;
    }
  }
  return picked.sort((a, b) => a.idx - b.idx);
});

function formatTime(at: number, withSeconds = true) {
  try {
    return new Date(at).toLocaleTimeString(undefined, {
      hour: '2-digit',
      minute: '2-digit',
      ...(withSeconds ? { second: '2-digit' } : {})
    });
  } catch {
    return '';
  }
}

function cycleOverlay() {
  const order: HistoryOverlay[] = ['temp', 'fan', 'none'];
  overlay.value = order[(order.indexOf(overlay.value) + 1) % order.length]!;
}

const overlayLabel = computed(() => {
  const pt = currentPoint.value;
  if (overlay.value === 'temp') {
    return t('monitor.history.overlayTemp', { value: f.celsius(pt?.temperature) });
  }
  if (overlay.value === 'fan') {
    return t('monitor.history.overlayFan', { value: f.rpm(pt?.fanRpm) });
  }
  return t('monitor.history.overlayOff');
});

const rangeOptions = computed(() => [
  { value: '5m' as const, label: t('monitor.history.range5m') },
  { value: '15m' as const, label: t('monitor.history.range15m') },
  { value: '1h' as const, label: t('monitor.history.range1h') }
]);

/** Processes snapshot at the cursor (single moment) or averaged over the timestamp window (`±30s` around cursor). */
const snapshotProcesses = computed<TrendProcessSummary[]>(() => {
  const slots = windowSlots.value;
  if (!slots.length) return [];
  if (props.mode === 'moment') {
    return slots[cursorIndex.value]?.topProcesses ?? [];
  }
  const centerAt = currentAt.value;
  const slice = allPoints.value.filter(pt => Math.abs(pt.at - centerAt) <= RANGE_WINDOW_MS);
  if (!slice.length) return [];
  const map = new Map<
    string,
    {
      base: TrendProcessSummary;
      cpuSum: number;
      memSum: number;
      diskSum: number;
      diskCnt: number;
      netSum: number;
      netCnt: number;
      hits: number;
    }
  >();
  for (const pt of slice) {
    for (const proc of pt.topProcesses ?? []) {
      const key = proc.bundleId ?? proc.name;
      const acc = map.get(key) ?? {
        base: proc,
        cpuSum: 0,
        memSum: 0,
        diskSum: 0,
        diskCnt: 0,
        netSum: 0,
        netCnt: 0,
        hits: 0
      };
      if (!acc.base.iconPath && proc.iconPath) {
        acc.base = { ...acc.base, iconPath: proc.iconPath };
      }
      acc.cpuSum += proc.cpu;
      acc.memSum += proc.memoryBytes;
      if (proc.diskBytesPerSec != null) {
        acc.diskSum += proc.diskBytesPerSec;
        acc.diskCnt += 1;
      }
      if (proc.netBytesPerSec != null) {
        acc.netSum += proc.netBytesPerSec;
        acc.netCnt += 1;
      }
      acc.hits += 1;
      map.set(key, acc);
    }
  }
  return [...map.values()]
    .map(acc => ({
      ...acc.base,
      cpu: acc.cpuSum / Math.max(1, slice.length),
      memoryBytes: Math.round(acc.memSum / Math.max(1, acc.hits)),
      diskBytesPerSec: acc.diskCnt ? acc.diskSum / acc.diskCnt : null,
      netBytesPerSec: acc.netCnt ? acc.netSum / acc.netCnt : null
    }))
    .sort((a, b) => b.cpu - a.cpu || b.memoryBytes - a.memoryBytes)
    .slice(0, 10);
});

const PAD_L = 52;
const PAD_R = 48;
const PAD_T = 16;
const PAD_B = 24;

function splitRuns(coords: readonly { x: number; y: number | null }[], maxGapSlots = 1) {
  const runs: { x: number; y: number }[][] = [];
  let current: { x: number; y: number }[] = [];
  let gap = 0;
  for (const coord of coords) {
    if (coord.y == null) {
      gap += 1;
      if (gap > maxGapSlots && current.length) {
        runs.push(current);
        current = [];
      }
      continue;
    }
    gap = 0;
    current.push({ x: coord.x, y: coord.y });
  }
  if (current.length) runs.push(current);
  return runs;
}

function drawAll() {
  const slots = windowSlots.value;
  const meta = activeMeta.value;
  const canvas = mainCanvasRef.value;
  if (!canvas || !meta || !slots.length) return;
  const box = setupHiDpiCanvas(canvas, mainW || undefined, mainH || undefined);
  if (!box) return;
  const { ctx, w, h } = box;
  ctx.clearRect(0, 0, w, h);

  const pColor = resolveCssColor(meta.colorVar, canvas);
  const oColor = resolveCssColor(METRIC_COLOR_VARS.temp, canvas);
  const gridColor = resolveCssColor('--on-chart-grid', canvas) || 'rgba(128,128,128,0.12)';
  const textTertiary = resolveCssColor('--on-text-tertiary', canvas) || '#8F8F8F';
  const textPrimary = resolveCssColor('--on-text-primary', canvas) || '#EDEDED';
  const surfaceCard = resolveCssColor('--on-surface-card', canvas) || '#1A1A1A';
  const brandCoral = resolveCssColor('--on-brand-coral', canvas) || '#FF7356';

  const cw = Math.max(1, w - PAD_L - PAD_R);
  const ch = Math.max(1, h - PAD_T - PAD_B);
  const values = slots.map(p => (p ? meta.pick(p) : null));
  let peakVal = 1;
  if (meta.fixedMax == null) {
    for (let i = 0; i < values.length; i += 1) {
      const v = values[i];
      if (v != null && v > peakVal) peakVal = v;
    }
  }
  const maxVal = meta.fixedMax ?? peakVal * 1.15;
  const fanCeiling = maxFanAxis.value;

  // Grid + Left/Right Y Axis Labels
  ctx.font = '10.5px ui-monospace, SFMono-Regular, Menlo, monospace';
  ctx.strokeStyle = gridColor;
  ctx.lineWidth = 1;
  for (let i = 0; i <= 4; i += 1) {
    const y = Math.round(PAD_T + (ch / 4) * i) + 0.5;
    ctx.beginPath();
    ctx.moveTo(PAD_L, y);
    ctx.lineTo(w - PAD_R, y);
    ctx.stroke();

    const lv = maxVal * (1 - i / 4);
    ctx.fillStyle = textTertiary;
    ctx.textAlign = 'right';
    ctx.fillText(meta.axisLabel(lv), PAD_L - 6, y + 3);

    if (overlay.value !== 'none') {
      ctx.fillStyle = oColor;
      ctx.textAlign = 'left';
      const rv = overlay.value === 'temp' ? `${Math.round(100 - i * 15)}°C` : `${Math.round(fanCeiling * (1 - i / 4))}`;
      ctx.fillText(rv, w - PAD_R + 6, y + 3);
    }
  }

  // X Axis Time Labels (linear in wall-clock time across fixed 5s slots)
  ctx.fillStyle = textTertiary;
  ctx.textAlign = 'center';
  const ticks = Math.min(5, Math.max(1, slots.length - 1));
  for (let i = 0; i <= ticks; i += 1) {
    const idx = Math.round((i / ticks) * (slots.length - 1));
    const x = PAD_L + (idx / Math.max(1, slots.length - 1)) * cw;
    ctx.fillText(formatTime(slotTime(idx), false), x, h - 7);
  }

  // Primary series — segmented across unsampled / sleep gaps
  const coords = slots.map((p, idx) => {
    const val = p ? meta.pick(p) : null;
    return {
      x: PAD_L + (idx / Math.max(1, slots.length - 1)) * cw,
      y: val == null ? null : PAD_T + (1 - Math.min(Math.max(val, 0), maxVal) / maxVal) * ch
    };
  });
  const primaryRuns = splitRuns(coords, 1);
  for (const run of primaryRuns) {
    if (run.length >= 2) {
      const segments = prepareMonotoneCurve(run);
      ctx.save();
      ctx.beginPath();
      replayMonotoneCurve(ctx, run, segments);
      ctx.lineTo(run[run.length - 1]!.x, PAD_T + ch);
      ctx.lineTo(run[0]!.x, PAD_T + ch);
      ctx.closePath();
      const grad = ctx.createLinearGradient(0, PAD_T, 0, PAD_T + ch);
      grad.addColorStop(0, hexAlpha(pColor, 0.25));
      grad.addColorStop(1, hexAlpha(pColor, 0.01));
      ctx.fillStyle = grad;
      ctx.fill();
      ctx.restore();

      ctx.save();
      ctx.beginPath();
      replayMonotoneCurve(ctx, run, segments);
      ctx.strokeStyle = pColor;
      ctx.lineWidth = 1.8;
      ctx.stroke();
      ctx.restore();
    } else if (run.length === 1) {
      ctx.save();
      ctx.fillStyle = pColor;
      ctx.beginPath();
      ctx.arc(run[0]!.x, run[0]!.y, 2.2, 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();
    }
  }

  // Right-axis overlay (Temperature 40..100°C or Fan 0..maxFanAxis RPM) — segmented across gaps
  if (overlay.value !== 'none') {
    const oCoords = slots.map((p, idx) => {
      const raw = p ? (overlay.value === 'temp' ? p.temperature : p.fanRpm) : null;
      const x = PAD_L + (idx / Math.max(1, slots.length - 1)) * cw;
      if (raw == null) return { x, y: null };
      const ratio =
        overlay.value === 'temp'
          ? Math.max(0, Math.min(1, (raw - 40) / 60))
          : Math.max(0, Math.min(1, raw / fanCeiling));
      return {
        x,
        y: PAD_T + (1 - ratio) * ch
      };
    });
    for (const run of splitRuns(oCoords, 1)) {
      if (run.length >= 2) {
        const segments = prepareMonotoneCurve(run);
        ctx.save();
        ctx.beginPath();
        replayMonotoneCurve(ctx, run, segments);
        ctx.strokeStyle = oColor;
        ctx.lineWidth = 1.45;
        ctx.stroke();
        ctx.restore();
      } else if (run.length === 1) {
        ctx.save();
        ctx.fillStyle = oColor;
        ctx.beginPath();
        ctx.arc(run[0]!.x, run[0]!.y, 2, 0, Math.PI * 2);
        ctx.fill();
        ctx.restore();
      }
    }
  }

  // Peak markers
  for (const peak of detectedPeaks.value) {
    const c = coords[peak.idx];
    if (c && c.y != null) {
      ctx.save();
      ctx.fillStyle = brandCoral;
      ctx.beginPath();
      ctx.arc(c.x, c.y, 3.5, 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();
    }
  }

  // Cursor line & range highlight (±30s = ±6 slots)
  const cp = coords[cursorIndex.value];
  if (cp) {
    ctx.save();
    if (props.mode === 'range') {
      const halfSpan = Math.round(RANGE_WINDOW_MS / SLOT_MS);
      const startIdx = Math.max(0, cursorIndex.value - halfSpan);
      const endIdx = Math.min(slots.length - 1, cursorIndex.value + halfSpan);
      const x1 = coords[startIdx]!.x;
      const x2 = coords[endIdx]!.x;
      ctx.fillStyle = hexAlpha(pColor, 0.14);
      ctx.fillRect(x1, PAD_T, Math.max(2, x2 - x1), ch);
    }
    ctx.strokeStyle = textPrimary;
    ctx.lineWidth = 1.2;
    ctx.setLineDash([4, 3]);
    ctx.beginPath();
    ctx.moveTo(cp.x, PAD_T);
    ctx.lineTo(cp.x, PAD_T + ch);
    ctx.stroke();
    ctx.setLineDash([]);
    if (cp.y != null) {
      ctx.fillStyle = pColor;
      ctx.beginPath();
      ctx.arc(cp.x, cp.y, 4.5, 0, Math.PI * 2);
      ctx.fill();
      ctx.strokeStyle = surfaceCard;
      ctx.lineWidth = 2;
      ctx.stroke();
    }
    ctx.restore();
  }

  if (minimapCanvasRef.value) {
    drawCanvasSpark(minimapCanvasRef.value, values, {
      color: meta.colorVar,
      max: maxVal,
      lineWidth: 1.2,
      padT: 2,
      padB: 2,
      phase: 0,
      maxBridgedGap: 1,
      width: minimapW || undefined,
      height: minimapH || undefined
    });
  }
}

watch([metric, overlay, range, cursorIndex, () => props.mode], () => {
  scheduleDraw();
});

function measureStageForPointer(clientX: number): { idx: number; rawX: number; width: number } {
  const n = windowSlots.value.length;
  if (!hasStageRect) refreshStageRect();
  const width = stageW;
  const rawX = clientX - stageLeft;
  if (!stageRef.value || n <= 1) return { idx: 0, rawX, width };
  const ratio = Math.max(0, Math.min(1, (rawX - PAD_L) / Math.max(1, width - PAD_L - PAD_R)));
  return { idx: Math.round(ratio * (n - 1)), rawX, width };
}

function onStageMouseDown(event: MouseEvent) {
  refreshStageRect();
  dragging.value = true;
  setCursor(measureStageForPointer(event.clientX).idx);
}

function onStageMouseMove(event: MouseEvent) {
  const { idx, rawX, width } = measureStageForPointer(event.clientX);
  if (dragging.value) setCursor(idx);
  const pt = windowSlots.value[idx];
  if (pt && stageRef.value) {
    const x = rawX + 180 > width ? Math.max(10, rawX - 172) : Math.max(10, rawX + 12);
    hoverInfo.value = { x, pt };
  } else {
    hoverInfo.value = null;
  }
}

function onMouseUp() {
  dragging.value = false;
}

function onMinimapClick(event: MouseEvent) {
  const target = event.currentTarget as HTMLElement;
  const r = target.getBoundingClientRect();
  const n = windowSlots.value.length;
  if (n <= 1) return;
  const ratio = Math.max(0, Math.min(1, (event.clientX - r.left) / Math.max(1, r.width)));
  setCursor(Math.round(ratio * (n - 1)));
}
</script>

<template>
  <div class="flex min-h-0 flex-1 flex-col gap-10px" data-testid="monitor-history">
    <!-- Metric Selector Strip -->
    <div class="flex shrink-0 flex-wrap items-center gap-6px">
      <button
        v-for="m in metricOptions"
        :key="m.key"
        type="button"
        class="inline-flex h-30px cursor-pointer items-center gap-7px rounded-[8px] border border-solid px-11px text-12px transition-colors focus-visible:shadow-focus-ring focus-visible:outline-none"
        :class="
          metric === m.key
            ? 'bg-surface-raised font-600 text-ink-primary'
            : 'border-line-subtle bg-surface-card text-ink-secondary hover:border-line-default hover:text-ink-primary'
        "
        :style="metric === m.key ? { borderColor: `var(${m.colorVar})` } : undefined"
        @click="metric = m.key"
      >
        <i class="block h-7px w-7px rounded-full" :style="{ background: `var(${m.colorVar})` }" />
        <span>{{ m.label }}</span>
        <span class="font-600 tabular-nums text-ink-primary">
          {{ currentPoint ? m.fmt(m.pick(currentPoint)) : NONE }}
        </span>
      </button>
    </div>

    <!-- Dual-Axis Interactive Chart Card -->
    <section
      class="flex shrink-0 flex-col gap-8px rounded-panel border border-solid border-line-subtle bg-surface-card px-14px py-12px"
    >
      <div class="flex flex-wrap items-center justify-between gap-10px">
        <div class="flex items-center gap-10px text-12.5px">
          <strong v-if="activeMeta" class="inline-flex items-center gap-6px text-ink-primary">
            <i class="block h-7px w-7px rounded-full" :style="{ background: `var(${activeMeta.colorVar})` }" />
            {{ activeMeta.label }}
            <span class="tabular-nums" :style="{ color: `var(${activeMeta.colorVar})` }">
              {{ currentPoint ? activeMeta.fmt(activeMeta.pick(currentPoint)) : NONE }}
            </span>
          </strong>
          <button
            type="button"
            class="inline-flex cursor-pointer items-center gap-6px rounded-full border border-dashed px-9px py-2px text-11.5px text-ink-primary"
            style="border-color: var(--on-m-temp); background: rgba(255, 115, 86, 0.08)"
            @click="cycleOverlay"
          >
            {{ t('monitor.history.rightAxisPrefix') }}: <b>{{ overlayLabel }}</b>
          </button>
        </div>

        <div class="flex flex-wrap items-center gap-6px">
          <span v-if="detectedPeaks.length" class="text-11px text-ink-tertiary"
            >{{ t('monitor.history.jumpPeak') }}:</span
          >
          <button
            v-for="peak in detectedPeaks"
            :key="peak.idx"
            type="button"
            class="inline-flex h-24px cursor-pointer items-center gap-5px rounded-[6px] border border-solid px-8px text-11px tabular-nums transition-colors"
            :class="
              cursorIndex === peak.idx
                ? 'border-brand-coral bg-accent-coral-subtle text-ink-primary'
                : 'border-line-subtle bg-surface-card-alt text-ink-secondary hover:border-brand-coral hover:text-ink-primary'
            "
            @click="setCursor(peak.idx)"
          >
            {{ formatTime(peak.at, false) }} ({{ activeMeta?.fmt(peak.val) }})
          </button>
          <button
            type="button"
            class="inline-flex h-24px cursor-pointer items-center gap-5px rounded-[6px] border border-solid px-8px text-11px transition-colors"
            :class="
              isLiveCursor
                ? 'border-brand-coral bg-accent-coral-subtle text-ink-primary'
                : 'border-line-subtle bg-surface-card-alt text-ink-secondary hover:border-brand-coral hover:text-ink-primary'
            "
            @click="setCursor(Math.max(0, windowSlots.length - 1))"
          >
            {{ t('monitor.history.liveNow') }}
          </button>
        </div>
      </div>

      <div
        ref="stageRef"
        class="relative h-200px cursor-crosshair overflow-hidden rounded-default border border-solid border-line-subtle bg-surface-inset"
        @mouseenter="refreshStageRect"
        @mousedown="onStageMouseDown"
        @mousemove="onStageMouseMove"
        @mouseleave="hoverInfo = null"
      >
        <canvas ref="mainCanvasRef" class="block h-full w-full" />
        <div
          v-if="hoverInfo && activeMeta"
          class="pointer-events-none absolute top-10px z-10 whitespace-nowrap rounded-[7px] border border-solid border-line-default bg-surface-popover px-8px py-5px text-11.5px shadow-popover"
          :style="{ left: `${hoverInfo.x}px` }"
        >
          <div class="text-10.5px text-ink-tertiary">
            {{ formatTime(hoverInfo.pt.at) }} · {{ t('monitor.history.clickToPin') }}
          </div>
          <div>
            {{ activeMeta.label }}:
            <b class="tabular-nums text-ink-primary">{{ activeMeta.fmt(activeMeta.pick(hoverInfo.pt)) }}</b>
          </div>
          <div v-if="hoverInfo.pt.temperature != null || hoverInfo.pt.fanRpm != null">
            <template v-if="hoverInfo.pt.temperature != null">
              {{ f.celsius(hoverInfo.pt.temperature) }}
            </template>
            <template v-if="hoverInfo.pt.fanRpm != null"> · {{ f.rpm(hoverInfo.pt.fanRpm) }}</template>
          </div>
        </div>
      </div>

      <!-- Minimap & Range Selector -->
      <div class="grid grid-cols-[auto_1fr_auto] items-center gap-10px">
        <OnSegmented v-model="range" :options="rangeOptions" size="sm" :aria-label="t('monitor.detail.rangeLabel')" />
        <div
          class="relative h-28px cursor-pointer overflow-hidden rounded-[6px] border border-solid bg-surface-inset"
          style="border-color: var(--on-m-cpu)"
          :title="t('monitor.history.minimapHint')"
          @click="onMinimapClick"
        >
          <canvas ref="minimapCanvasRef" class="block h-full w-full" />
        </div>
        <span class="font-mono text-11px tabular-nums text-ink-tertiary">
          <template v-if="currentAt">
            {{ formatTime(currentAt) }}
            ({{ isLiveCursor ? t('monitor.history.liveTag') : t('monitor.history.rewindTag') }})
          </template>
          <template v-else>{{ t('monitor.waiting') }}</template>
        </span>
      </div>
    </section>

    <!-- Snapshot Busiest Processes Card -->
    <section
      class="flex min-h-0 flex-1 flex-col overflow-hidden rounded-panel border border-solid border-line-subtle bg-surface-card"
    >
      <header
        class="flex shrink-0 items-center justify-between gap-10px border-b border-b-solid border-line-subtle px-14px py-9px"
      >
        <div class="flex items-center gap-10px">
          <strong class="text-13px text-ink-primary">
            {{ mode === 'range' ? t('monitor.history.rangeTopProcs') : t('monitor.history.momentTopProcs') }}
            <template v-if="currentAt"> · {{ formatTime(currentAt) }}</template>
          </strong>
          <OnChip v-if="currentPoint" tone="info">
            {{ t('monitor.modules.cpu') }} {{ f.percent(currentPoint.cpu) }}
            <template v-if="currentPoint.temperature != null"> · {{ f.celsius(currentPoint.temperature) }}</template>
          </OnChip>
        </div>
        <span class="hidden text-11.5px text-ink-tertiary lg:inline">{{ t('monitor.history.localHint') }}</span>
      </header>

      <div class="min-h-0 flex-1 overflow-auto">
        <table class="w-full table-fixed border-collapse">
          <colgroup>
            <col style="width: 38%" />
            <col style="width: 14%" />
            <col style="width: 16%" />
            <col style="width: 16%" />
            <col style="width: 16%" />
          </colgroup>
          <thead class="sticky top-0 z-10 border-b border-b-solid border-line-subtle bg-surface-card">
            <tr>
              <th class="py-7px pl-14px pr-10px text-left text-11px font-500 text-ink-tertiary">
                {{ t('monitor.table.colName') }}
              </th>
              <th class="px-10px py-7px text-right text-11px font-500 text-ink-tertiary">
                {{ t('monitor.modules.cpu') }}
              </th>
              <th class="px-10px py-7px text-right text-11px font-500 text-ink-tertiary">
                {{ t('monitor.modules.memory') }}
              </th>
              <th class="px-10px py-7px text-right text-11px font-500 text-ink-tertiary">
                {{ t('monitor.modules.disk') }}
              </th>
              <th class="px-10px py-7px text-right text-11px font-500 text-ink-tertiary">
                {{ t('monitor.modules.network') }}
              </th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="proc in snapshotProcesses" :key="`${proc.pid}-${proc.name}`" class="on-mon-proc-row text-12.5px">
              <td class="h-34px overflow-hidden text-ellipsis whitespace-nowrap pl-14px pr-10px">
                <div class="flex min-w-0 items-center gap-8px">
                  <OnAppIcon
                    kind="cask"
                    :token="proc.bundleId ?? proc.name"
                    :name="proc.name"
                    :src="iconSrc(proc)"
                    :size="20"
                  />
                  <span class="truncate font-500 text-ink-primary">{{ proc.name }}</span>
                  <span
                    v-if="proc.count > 1"
                    class="shrink-0 rounded-[5px] bg-surface-chip px-5px text-10.5px leading-16px tabular-nums text-ink-secondary"
                  >
                    ×{{ proc.count }}
                  </span>
                </div>
              </td>
              <td
                class="h-34px px-10px text-right font-500 tabular-nums text-ink-primary"
                :class="heatClass(heatTier(proc.cpu, 0.06, 0.15, 0.3, 0.5))"
              >
                {{ f.percent(proc.cpu) }}
              </td>
              <td
                class="h-34px px-10px text-right tabular-nums text-ink-secondary"
                :class="heatClass(heatTier(proc.memoryBytes, 1.2 * GB, 2.4 * GB, 3.8 * GB, 5 * GB))"
              >
                {{ f.bytes(proc.memoryBytes) }}
              </td>
              <td
                class="h-34px px-10px text-right tabular-nums text-ink-secondary"
                :class="heatClass(heatTier(proc.diskBytesPerSec, 4 * MB, 15 * MB, 35 * MB, 60 * MB))"
              >
                {{ proc.diskBytesPerSec != null ? f.speed(proc.diskBytesPerSec) : NONE }}
              </td>
              <td
                class="h-34px px-10px text-right tabular-nums text-ink-secondary"
                :class="heatClass(heatTier(proc.netBytesPerSec, 2 * MB, 8 * MB, 20 * MB, 40 * MB))"
              >
                {{ proc.netBytesPerSec != null ? f.speed(proc.netBytesPerSec) : NONE }}
              </td>
            </tr>
            <tr v-if="!snapshotProcesses.length">
              <td colspan="5" class="px-16px py-24px text-center text-12px text-ink-tertiary">
                {{ t('monitor.history.noProcessSnapshot') }}
              </td>
            </tr>
          </tbody>
        </table>
      </div>
    </section>
  </div>
</template>
