<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import { cachedFileSrc, localAppIcon, useLocalAppsStore } from '@/stores/localApps';
import { OnAppIcon, OnButton, OnChip, OnConfirm, OnIcon } from '@opennavo/ui';
import type { ProcessInfo, ProcessKind } from '@/ipc/bindings';
import { usePackageState } from '@/composables/usePackageState';
import { useToasts } from '@/composables/useToasts';
import type { DisplayModule } from '@/stores/monitor';
import { useMonitorStore } from '@/stores/monitor';
import MonitorCanvasChart from './MonitorCanvasChart.vue';
import { NONE, useMonitorFormat } from './meta';
import { heatClass, heatTier } from './monitorTheme';

export type ProcessViewMode = 'app' | 'tree' | 'flat';
export type ProcessSortKey = 'name' | 'pid' | 'cpu' | 'memory' | 'diskRead' | 'diskWrite' | 'network';

const props = withDefaults(
  defineProps<{
    viewMode: ProcessViewMode;
    hideSystem: boolean;
    inspectorOpen: boolean;
    search: string;
    sortKey: ProcessSortKey;
    sortDir: 'asc' | 'desc';
    selectedPid: number | null;
    paused?: boolean;
    waiting?: boolean;
  }>(),
  { paused: false, waiting: true }
);

const emit = defineEmits<{
  'update:sortKey': [key: ProcessSortKey];
  'update:sortDir': [dir: 'asc' | 'desc'];
  'update:selectedPid': [pid: number | null];
  'update:inspectorOpen': [open: boolean];
  selectDevice: [module: DisplayModule];
  jumpConnections: [jump: { query: string; pids: number[] }];
}>();

const { t, locale } = useI18n();
const store = useMonitorStore();
const localApps = useLocalAppsStore();
const toasts = useToasts();
const f = useMonitorFormat();
const { errorText } = usePackageState();

const GB = 1e9;
const MB = 1e6;

const expandedGroups = ref<Record<ProcessKind, boolean>>({
  app: true,
  background: true,
  system: false
});
const expandedApps = ref<Record<string, boolean>>({});
const hoverFrozen = ref(false);
let frozenOrderPids: number[] | null = null;

const quitting = ref<ProcessInfo | null>(null);
const quitBusy = ref(false);
/** PIDs quit from this table; hidden until a fresh sample arrives (paused lists would otherwise keep the row). */
const exitedPids = ref<number[]>([]);
const exitedSet = computed(() => new Set(exitedPids.value));
watch(
  () => store.sample?.at,
  () => {
    if (exitedPids.value.length) exitedPids.value = [];
  }
);

const ctxMenu = ref<{ x: number; y: number; proc: ProcessInfo } | null>(null);

const cores = computed(() => store.system?.logicalCores ?? 0);
const rawProcesses = computed(() => (store.sample?.processes ?? []).filter(p => !exitedSet.value.has(p.pid)));
const groupedProcesses = computed(() =>
  (store.sample?.processGroups ?? rawProcesses.value).filter(p => !exitedSet.value.has(p.pid))
);

const totalProcessCount = computed(() => store.sample?.processCount || rawProcesses.value.length);

const netTotalOf = (p: ProcessInfo) =>
  p.netDownBytesPerSec == null && p.netUpBytesPerSec == null
    ? null
    : (p.netDownBytesPerSec ?? 0) + (p.netUpBytesPerSec ?? 0);

function sortValue(p: ProcessInfo, key: ProcessSortKey): number | string {
  switch (key) {
    case 'name':
      return p.name;
    case 'pid':
      return p.pid;
    case 'cpu':
      return p.cpu;
    case 'memory':
      return p.memoryBytes;
    case 'diskRead':
      return p.diskReadBytesPerSec ?? -1;
    case 'diskWrite':
      return p.diskWriteBytesPerSec ?? -1;
    case 'network':
      return netTotalOf(p) ?? -1;
  }
}

function compareProc(a: ProcessInfo, b: ProcessInfo): number {
  const k = props.sortKey;
  let d = 0;
  if (k === 'name') {
    d = a.name.localeCompare(b.name);
  } else {
    d = (sortValue(a, k) as number) - (sortValue(b, k) as number);
  }
  if (d === 0) d = a.pid - b.pid;
  return props.sortDir === 'asc' ? d : -d;
}

function toggleSort(key: ProcessSortKey) {
  frozenOrderPids = null;
  if (props.sortKey === key) {
    emit('update:sortDir', props.sortDir === 'desc' ? 'asc' : 'desc');
  } else {
    emit('update:sortKey', key);
    emit('update:sortDir', key === 'name' ? 'asc' : 'desc');
  }
}

const query = computed(() => props.search.trim().toLowerCase());

/** Local/remote ports held by each process, so the shared placeholder's port search works on this tab too. */
const portsByPid = computed(() => {
  const ports = new Map<number, string>();
  for (const conn of store.connections) {
    const text = `${conn.localPort} ${conn.remotePort ?? ''}`;
    ports.set(conn.pid, `${ports.get(conn.pid) ?? ''} ${text}`);
  }
  return ports;
});

function matchesQuery(p: ProcessInfo, q: string): boolean {
  if (!q) return true;
  return (
    p.name.toLowerCase().includes(q) ||
    String(p.pid).includes(q) ||
    (p.bundleId ?? '').toLowerCase().includes(q) ||
    (p.executablePath ?? '').toLowerCase().includes(q) ||
    (portsByPid.value.get(p.pid) ?? '').includes(q)
  );
}

const EMPTY_PROCESSES: readonly ProcessInfo[] = [];

/** Single O(N) grouping pass over raw processes so multi-process app expansion never scans all processes per row. */
const rawByGroupKey = computed(() => {
  const map = new Map<string, ProcessInfo[]>();
  for (const p of rawProcesses.value) {
    const key = p.groupKey;
    if (!key) continue;
    const bucket = map.get(key);
    if (bucket) bucket.push(p);
    else map.set(key, [p]);
  }
  return map;
});

const membersByLeaderPid = computed(() => {
  void props.sortKey;
  void props.sortDir;
  const byKey = rawByGroupKey.value;
  const map = new Map<number, ProcessInfo[]>();
  for (const group of groupedProcesses.value) {
    if (group.count <= 1 || !group.groupKey) continue;
    const all = byKey.get(group.groupKey);
    if (!all || all.length <= 1) continue;
    const children: ProcessInfo[] = [];
    for (const p of all) {
      if (p.pid !== group.pid) children.push(p);
    }
    if (children.length > 1) children.sort(compareProc);
    if (children.length > 0) map.set(group.pid, children);
  }
  return map;
});

/** Child member processes for a merged app group, matched via `groupKey` in O(1). */
function membersOf(group: ProcessInfo): readonly ProcessInfo[] {
  if (group.count <= 1 || !group.groupKey) return EMPTY_PROCESSES;
  return membersByLeaderPid.value.get(group.pid) ?? EMPTY_PROCESSES;
}

function orderList(items: ProcessInfo[]): ProcessInfo[] {
  const list = [...items];
  if ((hoverFrozen.value || props.paused) && frozenOrderPids) {
    const rank = new Map(frozenOrderPids.map((pid, idx) => [pid, idx]));
    list.sort((a, b) => (rank.get(a.pid) ?? 999999) - (rank.get(b.pid) ?? 999999));
    return list;
  }
  list.sort(compareProc);
  frozenOrderPids = list.map(p => p.pid);
  return list;
}

interface GroupSection {
  kind: ProcessKind;
  title: string;
  dot: string;
  rowClass: string;
  items: ProcessInfo[];
  sumCpu: number;
  sumMem: number;
  sumDiskR: number | null;
  sumDiskW: number | null;
  sumNet: number | null;
}

const appSections = computed<GroupSection[]>(() => {
  if (props.viewMode !== 'app') return [];
  const q = query.value;
  const filtered = groupedProcesses.value.filter(p => {
    if (props.hideSystem && p.kind === 'system' && !q) return false;
    if (!q) return true;
    return matchesQuery(p, q) || membersOf(p).some(child => matchesQuery(child, q));
  });
  const ordered = orderList(filtered);
  const defs: { kind: ProcessKind; title: string; dot: string; rowClass: string }[] = [
    { kind: 'app', title: t('monitor.table.groupApps'), dot: 'var(--on-m-cpu)', rowClass: 'on-mon-group-app' },
    { kind: 'background', title: t('monitor.table.groupBg'), dot: 'var(--on-m-gpu)', rowClass: 'on-mon-group-bg' },
    ...(!props.hideSystem || q
      ? [
          {
            kind: 'system' as const,
            title: t('monitor.table.groupSys'),
            dot: 'var(--on-text-tertiary)',
            rowClass: 'on-mon-group-sys'
          }
        ]
      : [])
  ];
  const sumOpt = (items: ProcessInfo[], pick: (p: ProcessInfo) => number | null) =>
    items.some(p => pick(p) != null) ? items.reduce((s, p) => s + (pick(p) ?? 0), 0) : null;

  return defs
    .map(def => {
      const items = ordered.filter(p => p.kind === def.kind);
      return {
        ...def,
        items,
        sumCpu: items.reduce((s, p) => s + p.cpu, 0),
        sumMem: items.reduce((s, p) => s + p.memoryBytes, 0),
        sumDiskR: sumOpt(items, p => p.diskReadBytesPerSec),
        sumDiskW: sumOpt(items, p => p.diskWriteBytesPerSec),
        sumNet: sumOpt(items, netTotalOf)
      };
    })
    .filter(section => section.items.length > 0);
});

interface TreeRow {
  proc: ProcessInfo;
  depth: number;
}

const treeRows = computed<TreeRow[]>(() => {
  if (props.viewMode !== 'tree') return [];
  const q = query.value;
  const filtered = rawProcesses.value.filter(p => {
    if (props.hideSystem && p.kind === 'system' && !q) return false;
    return matchesQuery(p, q);
  });
  const ordered = orderList(filtered);
  const byPid = new Set(ordered.map(p => p.pid));
  const childrenMap = new Map<number, ProcessInfo[]>();
  const roots: ProcessInfo[] = [];

  for (const p of ordered) {
    const parentPid = p.ppid ?? 0;
    if (parentPid > 1 && parentPid !== p.pid && byPid.has(parentPid)) {
      const siblings = childrenMap.get(parentPid) ?? [];
      siblings.push(p);
      childrenMap.set(parentPid, siblings);
    } else {
      roots.push(p);
    }
  }

  const out: TreeRow[] = [];
  const visited = new Set<number>();
  const walk = (proc: ProcessInfo, depth: number) => {
    if (visited.has(proc.pid)) return;
    visited.add(proc.pid);
    out.push({ proc, depth });
    const kids = childrenMap.get(proc.pid) ?? [];
    for (const kid of kids) walk(kid, Math.min(2, depth + 1));
  };
  for (const root of roots) walk(root, 0);
  for (const p of ordered) walk(p, 0);
  return out;
});

const flatRows = computed<ProcessInfo[]>(() => {
  if (props.viewMode !== 'flat') return [];
  const q = query.value;
  const filtered = rawProcesses.value.filter(p => {
    if (props.hideSystem && p.kind === 'system' && !q) return false;
    return matchesQuery(p, q);
  });
  return orderList(filtered);
});

type VisibleProcessRow =
  | { kind: 'section'; key: string; section: GroupSection; expanded: boolean }
  | { kind: 'app-proc'; key: string; proc: ProcessInfo; hasMembers: boolean; expanded: boolean }
  | { kind: 'app-child'; key: string; proc: ProcessInfo }
  | { kind: 'tree-proc'; key: string; proc: ProcessInfo; depth: number }
  | { kind: 'flat-proc'; key: string; proc: ProcessInfo };

function processRowMemo(row: VisibleProcessRow): unknown[] {
  if (row.kind === 'section') {
    return [
      row.kind,
      row.expanded,
      row.section.title,
      row.section.items.length,
      row.section.sumCpu,
      row.section.sumMem,
      row.section.sumDiskR,
      row.section.sumDiskW,
      row.section.sumNet,
      locale.value
    ];
  }
  const p = row.proc;
  const sel = props.selectedPid === p.pid;
  if (row.kind === 'app-proc') {
    return [
      row.kind,
      p.name,
      p.cpu,
      p.memoryBytes,
      p.diskReadBytesPerSec,
      p.diskWriteBytesPerSec,
      p.netDownBytesPerSec,
      p.netUpBytesPerSec,
      p.count,
      p.kind,
      p.isSelf,
      p.iconPath,
      iconSrc(p),
      p.bundleId,
      p.quittable,
      p.executablePath,
      row.hasMembers,
      row.expanded,
      sel,
      cores.value,
      locale.value
    ];
  }
  if (row.kind === 'tree-proc') {
    return [
      row.kind,
      p.name,
      p.cpu,
      p.memoryBytes,
      p.diskReadBytesPerSec,
      p.diskWriteBytesPerSec,
      p.netDownBytesPerSec,
      p.netUpBytesPerSec,
      p.kind,
      p.isSelf,
      p.iconPath,
      iconSrc(p),
      p.bundleId,
      p.quittable,
      p.executablePath,
      row.depth,
      sel,
      cores.value,
      locale.value
    ];
  }
  return [
    row.kind,
    p.name,
    p.cpu,
    p.memoryBytes,
    p.diskReadBytesPerSec,
    p.diskWriteBytesPerSec,
    p.netDownBytesPerSec,
    p.netUpBytesPerSec,
    p.kind,
    p.isSelf,
    p.iconPath,
    iconSrc(p),
    p.bundleId,
    p.quittable,
    p.executablePath,
    sel,
    cores.value,
    locale.value
  ];
}

const VIRTUAL_ROW_THRESHOLD = 80;
const VIRTUAL_ROW_HEIGHT = 33;
const VIRTUAL_OVERSCAN = 12;

const scrollContainerRef = ref<HTMLElement | null>(null);
const scrollTop = ref(0);
const viewportHeight = ref(0);
let scrollResizeObserver: ResizeObserver | null = null;

function onTableScroll(event: Event) {
  scrollTop.value = (event.currentTarget as HTMLElement).scrollTop;
}

const visibleRows = computed<VisibleProcessRow[]>(() => {
  if (props.viewMode === 'app') {
    const q = query.value;
    const out: VisibleProcessRow[] = [];
    for (const section of appSections.value) {
      const secExpanded = Boolean(expandedGroups.value[section.kind] || q);
      out.push({ kind: 'section', key: `sec:${section.kind}`, section, expanded: secExpanded });
      if (!secExpanded) continue;
      for (const proc of section.items) {
        const members = membersOf(proc);
        const hasMembers = members.length > 0;
        const expanded = hasMembers && isAppExpanded(proc);
        out.push({ kind: 'app-proc', key: `ap:${proc.pid}`, proc, hasMembers, expanded });
        if (expanded) {
          for (const child of members) {
            out.push({ kind: 'app-child', key: `ac:${child.pid}`, proc: child });
          }
        }
      }
    }
    return out;
  }
  if (props.viewMode === 'tree') {
    return treeRows.value.map(row => ({
      kind: 'tree-proc' as const,
      key: `tp:${row.proc.pid}`,
      proc: row.proc,
      depth: row.depth
    }));
  }
  return flatRows.value.map(proc => ({
    kind: 'flat-proc' as const,
    key: `fp:${proc.pid}`,
    proc
  }));
});

const hasAnyRows = computed(() => visibleRows.value.length > 0);

const virtualWindow = computed(() => {
  const rows = visibleRows.value;
  const total = rows.length;
  if (total <= VIRTUAL_ROW_THRESHOLD) {
    return { rows, topPad: 0, bottomPad: 0 };
  }
  const vh = viewportHeight.value > 0 ? viewportHeight.value : 640;
  const maxScrollTop = Math.max(0, total * VIRTUAL_ROW_HEIGHT - vh);
  const effectiveScrollTop = Math.min(scrollTop.value, maxScrollTop);
  const start = Math.max(0, Math.floor(effectiveScrollTop / VIRTUAL_ROW_HEIGHT) - VIRTUAL_OVERSCAN);
  const count = Math.ceil(vh / VIRTUAL_ROW_HEIGHT) + VIRTUAL_OVERSCAN * 2;
  const end = Math.min(total, start + count);
  return {
    rows: rows.slice(start, end),
    topPad: start * VIRTUAL_ROW_HEIGHT,
    bottomPad: Math.max(0, (total - end) * VIRTUAL_ROW_HEIGHT)
  };
});

const headerTotals = computed(() => {
  const s = store.sample;
  if (!s) return { cpu: NONE, mem: NONE, diskR: NONE, diskW: NONE, net: NONE };
  const memRatio = s.memory.totalBytes > 0 ? s.memory.usedBytes / s.memory.totalBytes : null;
  return {
    cpu: f.percent(s.cpu.usage),
    mem: f.percent(memRatio),
    diskR: f.speed(s.disk.readBytesPerSec),
    diskW: f.speed(s.disk.writeBytesPerSec),
    net: f.speed(s.network.downBytesPerSec + s.network.upBytesPerSec)
  };
});

const selectedProc = computed<ProcessInfo | null>(() => {
  if (props.selectedPid == null) return null;
  if (props.viewMode !== 'app') {
    return (
      rawProcesses.value.find(p => p.pid === props.selectedPid) ??
      groupedProcesses.value.find(p => p.pid === props.selectedPid) ??
      null
    );
  }
  return (
    groupedProcesses.value.find(p => p.pid === props.selectedPid) ??
    rawProcesses.value.find(p => p.pid === props.selectedPid) ??
    null
  );
});

/** Derive 40-sample per-process CPU & memory history from the in-memory ring buffer in a single pass. */
const selectedProcSeries = computed(() => {
  const proc = selectedProc.value;
  if (!proc) return { cpu: [] as (number | null)[], mem: [] as (number | null)[] };
  const hist = store.history;
  const start = Math.max(0, hist.length - 40);
  const len = hist.length - start;
  const useGroup = proc.count > 1;
  const match = (list: ProcessInfo[] | null | undefined) =>
    useGroup
      ? (list?.find(p => p.pid === proc.pid || (proc.groupKey && p.groupKey === proc.groupKey)) ?? null)
      : (list?.find(p => p.pid === proc.pid) ?? null);
  const cpu: (number | null)[] = [];
  const mem: (number | null)[] = [];
  for (let i = 0; i < len; i += 1) {
    const sample = hist[start + i]!;
    const hit = useGroup ? (match(sample.processGroups) ?? match(sample.processes)) : match(sample.processes);
    cpu.push(hit ? hit.cpu : null);
    mem.push(hit ? hit.memoryBytes : null);
  }
  return { cpu, mem };
});

const selectedProcConnsCount = computed(() => {
  const proc = selectedProc.value;
  if (!proc) return 0;
  if (proc.count <= 1) {
    return store.connections.filter(c => c.pid === proc.pid).length;
  }
  const pids = new Set<number>([proc.pid, ...membersOf(proc).map(m => m.pid)]);
  return store.connections.filter(c => pids.has(c.pid)).length;
});

/** Jump with the same population the inspector counted: a single exact PID, or every app-group member PID. */
function connectionJump(proc: ProcessInfo): { query: string; pids: number[] } {
  if (proc.count <= 1) return { query: String(proc.pid), pids: [proc.pid] };
  return { query: proc.name, pids: [proc.pid, ...membersOf(proc).map(m => m.pid)] };
}

const hottestTemp = computed(() => {
  const sensors = store.sample?.sensors ?? [];
  return sensors.length ? Math.max(...sensors.map(s => s.celsius)) : null;
});

const primaryDisk = computed(() => store.sample?.disk.devices?.[0] ?? null);
const primaryVolume = computed(() => {
  const vols = store.sample?.disk.volumes ?? [];
  return vols.find(v => v.mountPoint === '/') ?? vols.find(v => v.internal) ?? vols[0] ?? null;
});

function iconSrc(p: ProcessInfo) {
  return cachedFileSrc(p.iconPath) ?? (p.bundleId ? localAppIcon(localApps.findByBundleId(p.bundleId)) : null);
}

function cpuTooltip(p: ProcessInfo) {
  if (!cores.value) return f.percent(p.cpu);
  const coresEq = f.decimal(p.cpu * cores.value, 1);
  const act = f.percent(p.cpu * cores.value);
  return t('monitor.table.cpuTooltip', {
    share: f.percent(p.cpu),
    cores: coresEq,
    activity: act
  });
}

function coresText(p: ProcessInfo) {
  if (!cores.value || p.cpu * cores.value < 0.5) return '';
  return t('monitor.processes.cores', { value: f.decimal(p.cpu * cores.value, 1) });
}

function fmtSpeedOrDash(bps: number | null | undefined) {
  if (bps == null) return NONE;
  if (bps < 10) return '0';
  return f.speed(bps);
}

function selectRow(p: ProcessInfo) {
  if (props.selectedPid === p.pid) {
    emit('update:selectedPid', null);
  } else {
    emit('update:selectedPid', p.pid);
    if (!props.inspectorOpen) emit('update:inspectorOpen', true);
  }
}

function toggleGroup(kind: ProcessKind) {
  expandedGroups.value = { ...expandedGroups.value, [kind]: !expandedGroups.value[kind] };
}

function appExpandKey(p: ProcessInfo) {
  return p.groupKey ?? `pid:${p.pid}`;
}

function isAppExpanded(p: ProcessInfo) {
  return Boolean(expandedApps.value[appExpandKey(p)] || query.value);
}

function toggleAppExpand(p: ProcessInfo) {
  const key = appExpandKey(p);
  expandedApps.value = { ...expandedApps.value, [key]: !expandedApps.value[key] };
}

function openContextMenu(event: MouseEvent, proc: ProcessInfo) {
  event.preventDefault();
  ctxMenu.value = {
    x: Math.min(event.clientX, window.innerWidth - 210),
    y: Math.min(event.clientY, window.innerHeight - 200),
    proc
  };
}

function closeContextMenu() {
  ctxMenu.value = null;
}

async function copyPid(pid: number) {
  try {
    await navigator.clipboard.writeText(String(pid));
    toasts.push({ tone: 'info', title: t('monitor.table.copiedPid', { pid }) });
  } catch {
    // Clipboard may be unavailable in restricted contexts.
  }
}

async function copyMachineSpecs() {
  const sys = store.system;
  if (!sys) return;
  const lines = [
    `${sys.modelName} (${sys.modelId})`,
    `${sys.chip} · ${sys.logicalCores} cores`,
    `${f.bytes(sys.memoryBytes)} · macOS ${sys.osVersion}`
  ];
  try {
    await navigator.clipboard.writeText(lines.join('\n'));
    toasts.push({ tone: 'success', title: t('monitor.inspector.specsCopied') });
  } catch {
    // Ignore clipboard error in headless test environments.
  }
}

async function revealProc(proc: ProcessInfo) {
  try {
    await store.revealProcess(proc.pid);
  } catch (error) {
    toasts.push({ tone: 'danger', title: t('errors.actionFailed'), description: errorText(error) });
  }
}

async function confirmQuit() {
  const entry = quitting.value;
  if (!entry) return;
  quitBusy.value = true;
  try {
    if (!(await store.quitApp(entry.pid))) return;
    toasts.push({ tone: 'success', title: t('monitor.processes.quitDone', { name: entry.name }) });
    // Hide the row now; while paused no new sample will arrive to drop it.
    exitedPids.value = [...exitedPids.value, entry.pid];
    if (props.selectedPid === entry.pid) emit('update:selectedPid', null);
    quitting.value = null;
  } catch (error) {
    toasts.push({ tone: 'danger', title: t('errors.actionFailed'), description: errorText(error) });
    quitting.value = null;
  } finally {
    quitBusy.value = false;
  }
}

function formatStarted(ts: number | null | undefined) {
  if (!ts) return NONE;
  try {
    return new Date(ts).toLocaleString(undefined, {
      month: 'short',
      day: 'numeric',
      hour: '2-digit',
      minute: '2-digit'
    });
  } catch {
    return NONE;
  }
}

function onWindowKeydown(event: KeyboardEvent) {
  if (event.key === 'Escape') closeContextMenu();
}

onMounted(() => {
  window.addEventListener('click', closeContextMenu);
  window.addEventListener('keydown', onWindowKeydown);
  const scroller = scrollContainerRef.value;
  if (scroller) {
    scroller.addEventListener('scroll', onTableScroll, { passive: true });
    if (typeof ResizeObserver !== 'undefined') {
      scrollResizeObserver = new ResizeObserver(entries => {
        viewportHeight.value = entries[0]?.contentRect.height ?? 0;
      });
      scrollResizeObserver.observe(scroller);
    }
  }
});
onBeforeUnmount(() => {
  window.removeEventListener('click', closeContextMenu);
  window.removeEventListener('keydown', onWindowKeydown);
  scrollContainerRef.value?.removeEventListener('scroll', onTableScroll);
  scrollResizeObserver?.disconnect();
  scrollResizeObserver = null;
});

watch(
  () => props.selectedPid,
  pid => {
    if (pid == null) return;
    const raw = rawProcesses.value.find(p => p.pid === pid);
    if (!raw) return;
    if (!expandedGroups.value[raw.kind]) {
      expandedGroups.value = { ...expandedGroups.value, [raw.kind]: true };
    }
    if (props.viewMode === 'app' && raw.groupKey) {
      const parentGroup = groupedProcesses.value.find(g => g.groupKey === raw.groupKey && g.count > 1 && g.pid !== pid);
      if (parentGroup) {
        const key = appExpandKey(parentGroup);
        if (!expandedApps.value[key]) {
          expandedApps.value = { ...expandedApps.value, [key]: true };
        }
      }
    }
  },
  { immediate: true }
);

watch(
  () => [props.viewMode, props.hideSystem, props.search],
  () => {
    frozenOrderPids = null;
  }
);
</script>

<template>
  <div class="flex min-h-0 flex-1 gap-10px" data-testid="monitor-processes">
    <!-- Left: Multi-Column Heat-Map Process Table -->
    <div
      class="flex min-w-0 flex-1 flex-col overflow-hidden rounded-panel border border-solid border-line-subtle bg-surface-card"
    >
      <div
        ref="scrollContainerRef"
        class="min-h-0 flex-1 overflow-auto"
        @mouseenter="hoverFrozen = true"
        @mouseleave="hoverFrozen = false"
      >
        <table class="w-full table-fixed border-collapse">
          <colgroup>
            <col style="width: 35%" />
            <col style="width: 8%" />
            <col style="width: 10.5%" />
            <col style="width: 11.5%" />
            <col style="width: 12%" />
            <col style="width: 11.5%" />
            <col style="width: 11.5%" />
          </colgroup>
          <thead class="sticky top-0 z-10 border-b border-b-solid border-line-subtle bg-surface-card">
            <tr>
              <th
                class="cursor-pointer select-none py-7px pl-14px pr-10px text-left align-bottom font-500 text-ink-tertiary transition-colors hover:bg-surface-card-alt hover:text-ink-primary"
                @click="toggleSort('name')"
              >
                <span class="block whitespace-nowrap text-12.5px font-600 leading-[1.25] tabular-nums text-ink-primary">
                  {{
                    t(
                      'monitor.table.processCountHeader',
                      { count: f.count(totalProcessCount) },
                      { plural: totalProcessCount }
                    )
                  }}
                </span>
                <span class="inline-flex items-center gap-3px text-11px text-ink-tertiary">
                  {{ t('monitor.table.colName') }}
                  <span v-if="sortKey === 'name'" class="text-10px text-brand-coral">{{
                    sortDir === 'asc' ? '▲' : '▼'
                  }}</span>
                </span>
              </th>
              <th
                class="cursor-pointer select-none px-10px py-7px text-right align-bottom font-500 text-ink-tertiary transition-colors hover:bg-surface-card-alt hover:text-ink-primary"
                @click="toggleSort('pid')"
              >
                <span class="block text-12.5px leading-[1.25]">&nbsp;</span>
                <span class="inline-flex items-center gap-3px text-11px text-ink-tertiary">
                  {{ t('monitor.table.colPid') }}
                  <span v-if="sortKey === 'pid'" class="text-10px text-brand-coral">{{
                    sortDir === 'asc' ? '▲' : '▼'
                  }}</span>
                </span>
              </th>
              <th
                class="cursor-pointer select-none px-10px py-7px text-right align-bottom font-500 text-ink-tertiary transition-colors hover:bg-surface-card-alt hover:text-ink-primary"
                @click="toggleSort('cpu')"
              >
                <span
                  class="block whitespace-nowrap text-12.5px font-600 leading-[1.25] tabular-nums text-ink-primary"
                  >{{ headerTotals.cpu }}</span
                >
                <span class="inline-flex items-center gap-3px text-11px text-ink-tertiary">
                  {{ t('monitor.modules.cpu') }}
                  <span v-if="sortKey === 'cpu'" class="text-10px text-brand-coral">{{
                    sortDir === 'asc' ? '▲' : '▼'
                  }}</span>
                </span>
              </th>
              <th
                class="cursor-pointer select-none px-10px py-7px text-right align-bottom font-500 text-ink-tertiary transition-colors hover:bg-surface-card-alt hover:text-ink-primary"
                @click="toggleSort('memory')"
              >
                <span
                  class="block whitespace-nowrap text-12.5px font-600 leading-[1.25] tabular-nums text-ink-primary"
                  >{{ headerTotals.mem }}</span
                >
                <span class="inline-flex items-center gap-3px text-11px text-ink-tertiary">
                  {{ t('monitor.modules.memory') }}
                  <span v-if="sortKey === 'memory'" class="text-10px text-brand-coral">{{
                    sortDir === 'asc' ? '▲' : '▼'
                  }}</span>
                </span>
              </th>
              <th
                class="cursor-pointer select-none px-10px py-7px text-right align-bottom font-500 text-ink-tertiary transition-colors hover:bg-surface-card-alt hover:text-ink-primary"
                @click="toggleSort('diskRead')"
              >
                <span
                  class="block whitespace-nowrap text-12.5px font-600 leading-[1.25] tabular-nums text-ink-primary"
                  >{{ headerTotals.diskR }}</span
                >
                <span class="inline-flex items-center gap-3px text-11px text-ink-tertiary">
                  {{ t('monitor.table.colDiskRead') }}
                  <span v-if="sortKey === 'diskRead'" class="text-10px text-brand-coral">{{
                    sortDir === 'asc' ? '▲' : '▼'
                  }}</span>
                </span>
              </th>
              <th
                class="cursor-pointer select-none px-10px py-7px text-right align-bottom font-500 text-ink-tertiary transition-colors hover:bg-surface-card-alt hover:text-ink-primary"
                @click="toggleSort('diskWrite')"
              >
                <span
                  class="block whitespace-nowrap text-12.5px font-600 leading-[1.25] tabular-nums text-ink-primary"
                  >{{ headerTotals.diskW }}</span
                >
                <span class="inline-flex items-center gap-3px text-11px text-ink-tertiary">
                  {{ t('monitor.table.colDiskWrite') }}
                  <span v-if="sortKey === 'diskWrite'" class="text-10px text-brand-coral">{{
                    sortDir === 'asc' ? '▲' : '▼'
                  }}</span>
                </span>
              </th>
              <th
                class="cursor-pointer select-none px-10px py-7px text-right align-bottom font-500 text-ink-tertiary transition-colors hover:bg-surface-card-alt hover:text-ink-primary"
                @click="toggleSort('network')"
              >
                <span
                  class="block whitespace-nowrap text-12.5px font-600 leading-[1.25] tabular-nums text-ink-primary"
                  >{{ headerTotals.net }}</span
                >
                <span class="inline-flex items-center gap-3px text-11px text-ink-tertiary">
                  {{ t('monitor.modules.network') }}
                  <span v-if="sortKey === 'network'" class="text-10px text-brand-coral">{{
                    sortDir === 'asc' ? '▲' : '▼'
                  }}</span>
                </span>
              </th>
            </tr>
          </thead>

          <tbody>
            <tr v-if="virtualWindow.topPad > 0" aria-hidden="true">
              <td colspan="7" class="border-0 p-0" :style="{ height: `${virtualWindow.topPad}px` }" />
            </tr>

            <tr
              v-for="row in virtualWindow.rows"
              :key="row.key"
              v-memo="processRowMemo(row)"
              :class="
                row.kind === 'section'
                  ? [
                      'cursor-pointer border-b border-b-solid border-line-subtle text-12px font-600 text-ink-secondary',
                      row.section.rowClass
                    ]
                  : [
                      row.kind === 'app-child'
                        ? 'on-mon-proc-row cursor-pointer text-12px transition-colors'
                        : 'on-mon-proc-row cursor-pointer text-12.5px transition-colors',
                      { 'on-mon-selected': selectedPid === row.proc.pid }
                    ]
              "
              :data-pid="row.kind === 'section' ? undefined : row.proc.pid"
              @click="row.kind === 'section' ? toggleGroup(row.section.kind) : selectRow(row.proc)"
              @contextmenu="row.kind === 'section' ? undefined : openContextMenu($event, row.proc)"
            >
              <!-- App Grouped Section Header -->
              <template v-if="row.kind === 'section'">
                <td class="h-31px pl-12px pr-10px">
                  <div class="flex items-center gap-7px">
                    <span class="w-12px text-center text-11px">{{ row.expanded ? '▾' : '▸' }}</span>
                    <i class="block h-7px w-7px shrink-0 rounded-[2px]" :style="{ background: row.section.dot }" />
                    <span class="truncate">{{ row.section.title }}</span>
                    <span
                      class="rounded-full bg-surface-raised px-6px text-10.5px leading-16px tabular-nums text-ink-secondary"
                    >
                      {{ row.section.items.length }}
                    </span>
                  </div>
                </td>
                <td class="h-31px px-10px" />
                <td class="h-31px px-10px text-right tabular-nums">{{ f.percent(row.section.sumCpu) }}</td>
                <td class="h-31px px-10px text-right tabular-nums">{{ f.bytes(row.section.sumMem) }}</td>
                <td class="h-31px px-10px text-right tabular-nums">{{ fmtSpeedOrDash(row.section.sumDiskR) }}</td>
                <td class="h-31px px-10px text-right tabular-nums">{{ fmtSpeedOrDash(row.section.sumDiskW) }}</td>
                <td class="h-31px px-10px text-right tabular-nums">{{ fmtSpeedOrDash(row.section.sumNet) }}</td>
              </template>

              <!-- App Grouped Primary Process Row -->
              <template v-else-if="row.kind === 'app-proc'">
                <td class="h-34px overflow-hidden text-ellipsis whitespace-nowrap pl-12px pr-10px">
                  <div class="flex min-w-0 items-center gap-7px">
                    <button
                      v-if="row.hasMembers"
                      type="button"
                      class="inline-flex h-16px w-16px shrink-0 cursor-pointer items-center justify-center rounded-[4px] border-none bg-transparent p-0 text-11px text-ink-tertiary hover:bg-surface-raised hover:text-ink-primary"
                      :aria-label="t('monitor.table.toggleChildren')"
                      @click.stop="toggleAppExpand(row.proc)"
                    >
                      {{ row.expanded ? '▾' : '▸' }}
                    </button>
                    <span v-else class="w-16px shrink-0" />
                    <OnAppIcon
                      kind="cask"
                      :token="row.proc.bundleId ?? row.proc.name"
                      :name="row.proc.name"
                      :src="iconSrc(row.proc)"
                      :size="20"
                    />
                    <span class="truncate font-500 text-ink-primary">{{ row.proc.name }}</span>
                    <span
                      v-if="row.proc.count > 1"
                      class="shrink-0 rounded-[5px] bg-surface-chip px-5px text-10.5px leading-16px tabular-nums text-ink-secondary"
                    >
                      ×{{ row.proc.count }}
                    </span>
                    <span
                      v-if="row.proc.isSelf"
                      class="shrink-0 rounded-[4px] bg-accent-coral-subtle px-5px text-10px leading-16px text-ink-accent"
                    >
                      {{ t('monitor.processes.self') }}
                    </span>
                    <span
                      v-else-if="row.proc.kind === 'system'"
                      class="shrink-0 rounded-[4px] bg-surface-chip px-5px text-10px leading-16px text-ink-tertiary"
                    >
                      {{ t('monitor.processes.system') }}
                    </span>
                  </div>
                </td>
                <td class="h-34px px-10px text-right font-mono text-11.5px tabular-nums text-ink-tertiary">
                  {{ row.proc.count > 1 ? '' : row.proc.pid }}
                </td>
                <td
                  class="h-34px whitespace-nowrap px-10px text-right tabular-nums"
                  :class="[
                    row.proc.cpu >= 0.005 ? 'font-500 text-ink-primary' : 'text-ink-secondary',
                    heatClass(heatTier(row.proc.cpu, 0.04, 0.08, 0.18, 0.35))
                  ]"
                >
                  <span :title="cpuTooltip(row.proc)">
                    {{ f.percent(row.proc.cpu)
                    }}<span v-if="coresText(row.proc)" class="ml-4px text-10.5px font-400 text-ink-tertiary">{{
                      coresText(row.proc)
                    }}</span>
                  </span>
                </td>
                <td
                  class="h-34px px-10px text-right tabular-nums"
                  :class="[
                    row.proc.memoryBytes >= 0.5 * GB ? 'font-500 text-ink-primary' : 'text-ink-secondary',
                    heatClass(heatTier(row.proc.memoryBytes, 1 * GB, 2 * GB, 3.5 * GB, 5.5 * GB))
                  ]"
                >
                  {{ f.bytes(row.proc.memoryBytes) }}
                </td>
                <td
                  class="h-34px px-10px text-right tabular-nums"
                  :class="[
                    (row.proc.diskReadBytesPerSec ?? 0) >= MB ? 'font-500 text-ink-primary' : 'text-ink-secondary',
                    heatClass(heatTier(row.proc.diskReadBytesPerSec, 2 * MB, 6 * MB, 15 * MB, 30 * MB))
                  ]"
                >
                  {{ fmtSpeedOrDash(row.proc.diskReadBytesPerSec) }}
                </td>
                <td
                  class="h-34px px-10px text-right tabular-nums"
                  :class="[
                    (row.proc.diskWriteBytesPerSec ?? 0) >= MB ? 'font-500 text-ink-primary' : 'text-ink-secondary',
                    heatClass(heatTier(row.proc.diskWriteBytesPerSec, 1.5 * MB, 4 * MB, 12 * MB, 25 * MB))
                  ]"
                >
                  {{ fmtSpeedOrDash(row.proc.diskWriteBytesPerSec) }}
                </td>
                <td
                  class="h-34px px-10px text-right tabular-nums"
                  :class="[
                    (netTotalOf(row.proc) ?? 0) >= 0.5 * MB ? 'font-500 text-ink-primary' : 'text-ink-secondary',
                    heatClass(heatTier(netTotalOf(row.proc), 2 * MB, 6 * MB, 12 * MB, 24 * MB))
                  ]"
                >
                  {{ fmtSpeedOrDash(netTotalOf(row.proc)) }}
                </td>
              </template>

              <!-- Expanded App Helper Child Row -->
              <template v-else-if="row.kind === 'app-child'">
                <td class="h-32px overflow-hidden text-ellipsis whitespace-nowrap pl-36px pr-10px">
                  <div class="flex min-w-0 items-center gap-6px">
                    <span class="text-11px text-ink-tertiary">↳</span>
                    <span class="truncate text-ink-secondary">{{ row.proc.name }}</span>
                  </div>
                </td>
                <td class="h-32px px-10px text-right font-mono text-11px tabular-nums text-ink-tertiary">
                  {{ row.proc.pid }}
                </td>
                <td
                  class="h-32px px-10px text-right tabular-nums text-ink-secondary"
                  :class="heatClass(heatTier(row.proc.cpu, 0.04, 0.08, 0.18, 0.35))"
                  :title="cpuTooltip(row.proc)"
                >
                  <span :title="cpuTooltip(row.proc)">{{ f.percent(row.proc.cpu) }}</span>
                </td>
                <td
                  class="h-32px px-10px text-right tabular-nums text-ink-secondary"
                  :class="heatClass(heatTier(row.proc.memoryBytes, 1 * GB, 2 * GB, 3.5 * GB, 5.5 * GB))"
                >
                  {{ f.bytes(row.proc.memoryBytes) }}
                </td>
                <td class="h-32px px-10px text-right tabular-nums text-ink-secondary">
                  {{ fmtSpeedOrDash(row.proc.diskReadBytesPerSec) }}
                </td>
                <td class="h-32px px-10px text-right tabular-nums text-ink-secondary">
                  {{ fmtSpeedOrDash(row.proc.diskWriteBytesPerSec) }}
                </td>
                <td class="h-32px px-10px text-right tabular-nums text-ink-secondary">
                  {{ fmtSpeedOrDash(netTotalOf(row.proc)) }}
                </td>
              </template>

              <!-- Process Tree Row -->
              <template v-else-if="row.kind === 'tree-proc'">
                <td
                  class="h-34px overflow-hidden text-ellipsis whitespace-nowrap pr-10px"
                  :style="{ paddingLeft: `${12 + row.depth * 20}px` }"
                >
                  <div class="flex min-w-0 items-center gap-7px">
                    <span v-if="row.depth > 0" class="text-11px text-ink-tertiary">↳</span>
                    <OnAppIcon
                      kind="cask"
                      :token="row.proc.bundleId ?? row.proc.name"
                      :name="row.proc.name"
                      :src="iconSrc(row.proc)"
                      :size="20"
                    />
                    <span class="truncate font-500 text-ink-primary">{{ row.proc.name }}</span>
                    <span
                      v-if="row.proc.isSelf"
                      class="shrink-0 rounded-[4px] bg-accent-coral-subtle px-5px text-10px leading-16px text-ink-accent"
                    >
                      {{ t('monitor.processes.self') }}
                    </span>
                  </div>
                </td>
                <td class="h-34px px-10px text-right font-mono text-11.5px tabular-nums text-ink-tertiary">
                  {{ row.proc.pid }}
                </td>
                <td
                  class="h-34px px-10px text-right tabular-nums"
                  :class="[
                    row.proc.cpu >= 0.005 ? 'font-500 text-ink-primary' : 'text-ink-secondary',
                    heatClass(heatTier(row.proc.cpu, 0.04, 0.08, 0.18, 0.35))
                  ]"
                  :title="cpuTooltip(row.proc)"
                >
                  <span :title="cpuTooltip(row.proc)">{{ f.percent(row.proc.cpu) }}</span>
                </td>
                <td
                  class="h-34px px-10px text-right tabular-nums"
                  :class="[
                    row.proc.memoryBytes >= 0.5 * GB ? 'font-500 text-ink-primary' : 'text-ink-secondary',
                    heatClass(heatTier(row.proc.memoryBytes, 1 * GB, 2 * GB, 3.5 * GB, 5.5 * GB))
                  ]"
                >
                  {{ f.bytes(row.proc.memoryBytes) }}
                </td>
                <td
                  class="h-34px px-10px text-right tabular-nums"
                  :class="heatClass(heatTier(row.proc.diskReadBytesPerSec, 2 * MB, 6 * MB, 15 * MB, 30 * MB))"
                >
                  {{ fmtSpeedOrDash(row.proc.diskReadBytesPerSec) }}
                </td>
                <td
                  class="h-34px px-10px text-right tabular-nums"
                  :class="heatClass(heatTier(row.proc.diskWriteBytesPerSec, 1.5 * MB, 4 * MB, 12 * MB, 25 * MB))"
                >
                  {{ fmtSpeedOrDash(row.proc.diskWriteBytesPerSec) }}
                </td>
                <td
                  class="h-34px px-10px text-right tabular-nums"
                  :class="heatClass(heatTier(netTotalOf(row.proc), 2 * MB, 6 * MB, 12 * MB, 24 * MB))"
                >
                  {{ fmtSpeedOrDash(netTotalOf(row.proc)) }}
                </td>
              </template>

              <!-- Flat List Row -->
              <template v-else>
                <td class="h-34px overflow-hidden text-ellipsis whitespace-nowrap pl-12px pr-10px">
                  <div class="flex min-w-0 items-center gap-8px">
                    <OnAppIcon
                      kind="cask"
                      :token="row.proc.bundleId ?? row.proc.name"
                      :name="row.proc.name"
                      :src="iconSrc(row.proc)"
                      :size="20"
                    />
                    <span class="truncate font-500 text-ink-primary">{{ row.proc.name }}</span>
                    <span
                      v-if="row.proc.isSelf"
                      class="shrink-0 rounded-[4px] bg-accent-coral-subtle px-5px text-10px leading-16px text-ink-accent"
                    >
                      {{ t('monitor.processes.self') }}
                    </span>
                    <span
                      v-else-if="row.proc.kind === 'system'"
                      class="shrink-0 rounded-[4px] bg-surface-chip px-5px text-10px leading-16px text-ink-tertiary"
                    >
                      {{ t('monitor.processes.system') }}
                    </span>
                  </div>
                </td>
                <td class="h-34px px-10px text-right font-mono text-11.5px tabular-nums text-ink-tertiary">
                  {{ row.proc.pid }}
                </td>
                <td
                  class="h-34px px-10px text-right tabular-nums"
                  :class="[
                    row.proc.cpu >= 0.005 ? 'font-500 text-ink-primary' : 'text-ink-secondary',
                    heatClass(heatTier(row.proc.cpu, 0.04, 0.08, 0.18, 0.35))
                  ]"
                  :title="cpuTooltip(row.proc)"
                >
                  <span :title="cpuTooltip(row.proc)">{{ f.percent(row.proc.cpu) }}</span>
                </td>
                <td
                  class="h-34px px-10px text-right tabular-nums"
                  :class="[
                    row.proc.memoryBytes >= 0.5 * GB ? 'font-500 text-ink-primary' : 'text-ink-secondary',
                    heatClass(heatTier(row.proc.memoryBytes, 1 * GB, 2 * GB, 3.5 * GB, 5.5 * GB))
                  ]"
                >
                  {{ f.bytes(row.proc.memoryBytes) }}
                </td>
                <td
                  class="h-34px px-10px text-right tabular-nums"
                  :class="heatClass(heatTier(row.proc.diskReadBytesPerSec, 2 * MB, 6 * MB, 15 * MB, 30 * MB))"
                >
                  {{ fmtSpeedOrDash(row.proc.diskReadBytesPerSec) }}
                </td>
                <td
                  class="h-34px px-10px text-right tabular-nums"
                  :class="heatClass(heatTier(row.proc.diskWriteBytesPerSec, 1.5 * MB, 4 * MB, 12 * MB, 25 * MB))"
                >
                  {{ fmtSpeedOrDash(row.proc.diskWriteBytesPerSec) }}
                </td>
                <td
                  class="h-34px px-10px text-right tabular-nums"
                  :class="heatClass(heatTier(netTotalOf(row.proc), 2 * MB, 6 * MB, 12 * MB, 24 * MB))"
                >
                  {{ fmtSpeedOrDash(netTotalOf(row.proc)) }}
                </td>
              </template>
            </tr>

            <tr v-if="virtualWindow.bottomPad > 0" aria-hidden="true">
              <td colspan="7" class="border-0 p-0" :style="{ height: `${virtualWindow.bottomPad}px` }" />
            </tr>

            <tr v-if="!hasAnyRows">
              <td colspan="7" class="px-16px py-28px text-center text-12.5px text-ink-tertiary">
                {{
                  query
                    ? t('monitor.table.noMatches', { query: search })
                    : waiting && !rawProcesses.length
                      ? t('monitor.waiting')
                      : NONE
                }}
              </td>
            </tr>
          </tbody>
        </table>
      </div>

      <!-- Table Footer Bar -->
      <div
        class="flex shrink-0 items-center justify-between gap-10px border-t border-t-solid border-line-subtle bg-surface-card-alt px-14px py-5px text-11.5px text-ink-tertiary"
      >
        <span class="truncate">
          <template v-if="cores">{{ t('monitor.processes.scaleCpu', { percent: f.percent(1 / cores) }) }}</template>
          <template v-if="cores"> · </template>
          {{ t('monitor.table.scaleHint') }}
        </span>
        <span
          class="inline-flex shrink-0 items-center gap-5px transition-opacity duration-150"
          :class="hoverFrozen ? 'opacity-100' : 'opacity-0'"
          style="color: var(--on-m-cpu)"
          data-testid="monitor-freeze-badge"
        >
          ● {{ t('monitor.table.hoverFrozen') }}
        </span>
      </div>
    </div>

    <!-- Right: Collapsible Inspector Panel (304px) -->
    <aside
      v-if="inspectorOpen"
      class="flex w-304px shrink-0 flex-col overflow-hidden rounded-panel border border-solid border-line-subtle bg-surface-card"
      data-testid="monitor-inspector"
    >
      <!-- Mode A: Machine Hardware Summary & Status (when no process is selected) -->
      <template v-if="!selectedProc">
        <header
          class="flex shrink-0 items-center justify-between gap-8px border-b border-b-solid border-line-subtle px-14px py-12px"
        >
          <div class="flex min-w-0 items-center gap-8px text-13.5px font-600 text-ink-primary">
            <OnIcon name="cpu" :size="15" class="text-ink-secondary" />
            <span class="truncate">{{ t('monitor.inspector.machineTitle') }}</span>
          </div>
          <button
            type="button"
            class="inline-flex h-24px w-24px cursor-pointer items-center justify-center rounded-[6px] border-none bg-transparent text-ink-tertiary transition-colors hover:bg-surface-raised hover:text-ink-primary"
            :title="t('monitor.inspector.copySpecs')"
            :aria-label="t('monitor.inspector.copySpecs')"
            @click="copyMachineSpecs"
          >
            <OnIcon name="copy" :size="13" />
          </button>
        </header>

        <div class="flex min-h-0 flex-1 flex-col gap-9px overflow-y-auto px-14px py-12px">
          <div
            class="rounded-[9px] border border-solid border-line-subtle bg-surface-card-alt px-11px py-9px text-11.5px leading-[1.55] text-ink-tertiary"
          >
            <b class="mb-2px block text-ink-secondary">{{ t('monitor.inspector.tipsTitle') }}</b>
            {{ t('monitor.inspector.tipsBody') }}
          </div>

          <button
            v-if="store.modules.includes('cpu')"
            type="button"
            class="flex w-full cursor-pointer items-start gap-10px rounded-[9px] border border-solid border-transparent bg-surface-card-alt px-10px py-9px text-left transition-colors hover:border-line-default hover:bg-surface-raised"
            @click="emit('selectDevice', 'cpu')"
          >
            <span
              class="grid h-30px w-30px shrink-0 place-items-center rounded-[8px]"
              style="background: rgba(56, 189, 248, 0.14); color: var(--on-m-cpu)"
            >
              <OnIcon name="cpu" :size="15" />
            </span>
            <span class="min-w-0 flex-1">
              <span class="block text-11px text-ink-tertiary">{{ t('monitor.inspector.processor') }}</span>
              <span class="mt-1px block truncate text-12.5px font-600 text-ink-primary">{{
                store.system?.chip ?? NONE
              }}</span>
              <span class="mt-2px block text-11px tabular-nums text-ink-tertiary">
                <template v-if="store.system?.performanceCores != null">
                  {{
                    t('monitor.cpu.cores', {
                      p: store.system.performanceCores,
                      e: store.system.efficiencyCores ?? 0
                    })
                  }}
                </template>
                <template v-else-if="store.system">
                  {{ store.system.logicalCores }} {{ t('monitor.cpu.coresLabel') }}
                </template>
                <template v-if="store.sample?.cpu.powerWatts != null">
                  · {{ f.watts(store.sample.cpu.powerWatts) }}
                </template>
              </span>
            </span>
          </button>

          <button
            v-if="store.modules.includes('gpu')"
            type="button"
            class="flex w-full cursor-pointer items-start gap-10px rounded-[9px] border border-solid border-transparent bg-surface-card-alt px-10px py-9px text-left transition-colors hover:border-line-default hover:bg-surface-raised"
            @click="emit('selectDevice', 'gpu')"
          >
            <span
              class="grid h-30px w-30px shrink-0 place-items-center rounded-[8px]"
              style="background: rgba(244, 107, 138, 0.14); color: var(--on-m-gpu)"
            >
              <OnIcon name="gpu" :size="15" />
            </span>
            <span class="min-w-0 flex-1">
              <span class="block text-11px text-ink-tertiary">{{ t('monitor.modules.gpu') }}</span>
              <span class="mt-1px block truncate text-12.5px font-600 text-ink-primary">
                {{
                  store.system?.gpuCores
                    ? t('monitor.gpu.cores', { chip: store.system.chip, count: store.system.gpuCores })
                    : (store.system?.chip ?? NONE)
                }}
              </span>
              <span class="mt-2px block text-11px tabular-nums text-ink-tertiary">
                {{ f.percent(store.sample?.gpu?.usage) }}
                <template v-if="store.sample?.gpu?.powerWatts != null">
                  · {{ f.watts(store.sample.gpu.powerWatts) }}
                </template>
              </span>
            </span>
          </button>

          <button
            v-if="store.modules.includes('memory')"
            type="button"
            class="flex w-full cursor-pointer items-start gap-10px rounded-[9px] border border-solid border-transparent bg-surface-card-alt px-10px py-9px text-left transition-colors hover:border-line-default hover:bg-surface-raised"
            @click="emit('selectDevice', 'memory')"
          >
            <span
              class="grid h-30px w-30px shrink-0 place-items-center rounded-[8px]"
              style="background: rgba(157, 141, 248, 0.14); color: var(--on-m-mem)"
            >
              <OnIcon name="memory-stick" :size="15" />
            </span>
            <span class="min-w-0 flex-1">
              <span class="block text-11px text-ink-tertiary">{{ t('monitor.modules.memory') }}</span>
              <span class="mt-1px block truncate text-12.5px font-600 text-ink-primary">
                {{ f.bytes(store.system?.memoryBytes) }}
              </span>
              <span v-if="store.sample" class="mt-2px block text-11px tabular-nums text-ink-tertiary">
                {{
                  t('monitor.memory.summary', {
                    used: f.bytes(store.sample.memory.usedBytes),
                    total: f.bytes(store.sample.memory.totalBytes),
                    pressure: t(`monitor.memory.pressure.${store.sample.memory.pressure}`)
                  })
                }}
              </span>
            </span>
          </button>

          <button
            v-if="store.modules.includes('disk')"
            type="button"
            class="flex w-full cursor-pointer items-start gap-10px rounded-[9px] border border-solid border-transparent bg-surface-card-alt px-10px py-9px text-left transition-colors hover:border-line-default hover:bg-surface-raised"
            @click="emit('selectDevice', 'disk')"
          >
            <span
              class="grid h-30px w-30px shrink-0 place-items-center rounded-[8px]"
              style="background: rgba(245, 166, 35, 0.14); color: var(--on-m-disk)"
            >
              <OnIcon name="hard-drive" :size="15" />
            </span>
            <span class="min-w-0 flex-1">
              <span class="block text-11px text-ink-tertiary">
                {{ t('monitor.modules.disk') }}
                <template v-if="primaryDisk"> · {{ t(`monitor.disk.smart.${primaryDisk.smart}`) }} </template>
              </span>
              <span class="mt-1px block truncate text-12.5px font-600 text-ink-primary">
                {{ primaryDisk?.name ?? primaryVolume?.name ?? NONE }}
              </span>
              <span v-if="primaryVolume" class="mt-2px block text-11px tabular-nums text-ink-tertiary">
                {{
                  t('monitor.disk.volumeFree', {
                    kind: primaryVolume.internal ? t('monitor.disk.internal') : t('monitor.disk.external'),
                    free: f.bytes(primaryVolume.freeBytes),
                    total: f.bytes(primaryVolume.totalBytes)
                  })
                }}
              </span>
            </span>
          </button>

          <button
            v-if="store.modules.includes('battery') && store.sample?.battery"
            type="button"
            class="flex w-full cursor-pointer items-start gap-10px rounded-[9px] border border-solid border-transparent bg-surface-card-alt px-10px py-9px text-left transition-colors hover:border-line-default hover:bg-surface-raised"
            @click="emit('selectDevice', 'battery')"
          >
            <span
              class="grid h-30px w-30px shrink-0 place-items-center rounded-[8px]"
              style="background: rgba(163, 230, 53, 0.14); color: var(--on-m-bat)"
            >
              <OnIcon name="battery" :size="15" />
            </span>
            <span class="min-w-0 flex-1">
              <span class="block text-11px text-ink-tertiary">{{ t('monitor.modules.battery') }}</span>
              <span class="mt-1px block truncate text-12.5px font-600 tabular-nums text-ink-primary">
                {{ f.percent(store.sample.battery.percent) }}
              </span>
              <span class="mt-2px block text-11px tabular-nums text-ink-tertiary">
                <template v-if="store.sample.battery.healthPercent != null">
                  {{ t('monitor.battery.health') }} {{ f.percent(store.sample.battery.healthPercent) }}
                </template>
                <template v-if="store.sample.battery.cycleCount != null">
                  · {{ store.sample.battery.cycleCount }} {{ t('monitor.battery.cycles') }}
                </template>
              </span>
            </span>
          </button>

          <button
            v-if="store.modules.includes('sensors')"
            type="button"
            class="flex w-full cursor-pointer items-start gap-10px rounded-[9px] border border-solid border-transparent bg-surface-card-alt px-10px py-9px text-left transition-colors hover:border-line-default hover:bg-surface-raised"
            @click="emit('selectDevice', 'sensors')"
          >
            <span
              class="grid h-30px w-30px shrink-0 place-items-center rounded-[8px]"
              style="background: rgba(255, 115, 86, 0.14); color: var(--on-m-temp)"
            >
              <OnIcon name="thermometer" :size="15" />
            </span>
            <span class="min-w-0 flex-1">
              <span class="block text-11px text-ink-tertiary">{{ t('monitor.inspector.thermalAndFans') }}</span>
              <span class="mt-1px block truncate text-12.5px font-600 tabular-nums text-ink-primary">
                {{ hottestTemp != null ? f.celsius(hottestTemp) : NONE }}
                <template v-if="store.fans?.length">
                  · {{ t(store.fans.some(fan => fan.mode === 'manual') ? 'monitor.fans.manual' : 'monitor.fans.auto') }}
                </template>
              </span>
              <span v-if="store.fans?.length" class="mt-2px block text-11px tabular-nums text-ink-tertiary">
                {{ store.fans.map(fan => f.rpm(fan.rpm)).join(' · ') }}
              </span>
            </span>
          </button>
        </div>
      </template>

      <!-- Mode B: Selected Process Inspector -->
      <template v-else>
        <header
          class="flex shrink-0 items-center justify-between gap-8px border-b border-b-solid border-line-subtle px-14px py-12px"
        >
          <div class="flex min-w-0 items-center gap-8px text-13.5px font-600 text-ink-primary">
            <OnAppIcon
              kind="cask"
              :token="selectedProc.bundleId ?? selectedProc.name"
              :name="selectedProc.name"
              :src="iconSrc(selectedProc)"
              :size="24"
            />
            <span class="truncate">{{ selectedProc.name }}</span>
          </div>
          <button
            type="button"
            class="inline-flex h-24px w-24px cursor-pointer items-center justify-center rounded-[6px] border-none bg-transparent text-ink-tertiary transition-colors hover:bg-surface-raised hover:text-ink-primary"
            :title="t('monitor.inspector.backToMachine')"
            :aria-label="t('monitor.inspector.backToMachine')"
            @click="emit('update:selectedPid', null)"
          >
            <OnIcon name="x" :size="14" />
          </button>
        </header>

        <div class="flex min-h-0 flex-1 flex-col gap-10px overflow-y-auto px-14px py-12px">
          <div class="flex flex-wrap items-center gap-6px">
            <OnChip tone="info">{{ t('monitor.table.colPid') }} {{ selectedProc.pid }}</OnChip>
            <OnChip tone="neutral">
              {{
                selectedProc.kind === 'app'
                  ? t('monitor.inspector.kindApp')
                  : selectedProc.kind === 'background'
                    ? t('monitor.processes.background')
                    : t('monitor.processes.system')
              }}
            </OnChip>
            <OnChip v-if="selectedProc.count > 1" tone="neutral">
              {{ t('monitor.inspector.memberCount', { count: selectedProc.count }, { plural: selectedProc.count }) }}
            </OnChip>
            <OnChip v-if="selectedProc.isSelf" tone="warning">{{ t('monitor.processes.self') }}</OnChip>
          </div>

          <div class="rounded-[9px] border border-solid border-line-subtle bg-surface-card-alt px-10px py-9px">
            <div class="mb-4px flex items-center justify-between text-11.5px">
              <span class="text-ink-tertiary">{{ t('monitor.inspector.cpuTrend') }}</span>
              <b class="tabular-nums" style="color: var(--on-m-cpu)">
                {{ f.percent(selectedProc.cpu) }}
                <small v-if="cores && selectedProc.cpu * cores >= 0.05" class="font-400 text-ink-tertiary">
                  ({{ t('monitor.processes.cores', { value: f.decimal(selectedProc.cpu * cores, 1) }) }})
                </small>
              </b>
            </div>
            <MonitorCanvasChart :values="selectedProcSeries.cpu" color="--on-m-cpu" :height="44" :animate="false" />
          </div>

          <div class="rounded-[9px] border border-solid border-line-subtle bg-surface-card-alt px-10px py-9px">
            <div class="mb-4px flex items-center justify-between text-11.5px">
              <span class="text-ink-tertiary">{{ t('monitor.inspector.memTrend') }}</span>
              <b class="tabular-nums" style="color: var(--on-m-mem)">{{ f.bytes(selectedProc.memoryBytes) }}</b>
            </div>
            <MonitorCanvasChart :values="selectedProcSeries.mem" color="--on-m-mem" :height="36" :animate="false" />
          </div>

          <dl
            class="m-0 grid grid-cols-[auto_1fr] gap-x-12px gap-y-6px rounded-[9px] border border-solid border-line-subtle bg-surface-card-alt p-10px text-12px"
          >
            <dt class="text-ink-tertiary">{{ t('monitor.inspector.activityScale') }}</dt>
            <dd class="m-0 text-right tabular-nums text-ink-primary">
              {{ cores ? f.percent(selectedProc.cpu * cores) : NONE }}
            </dd>

            <dt class="text-ink-tertiary">{{ t('monitor.inspector.diskIo') }}</dt>
            <dd class="m-0 text-right tabular-nums text-ink-primary">
              {{ fmtSpeedOrDash(selectedProc.diskReadBytesPerSec) }} /
              {{ fmtSpeedOrDash(selectedProc.diskWriteBytesPerSec) }}
            </dd>

            <dt class="text-ink-tertiary">{{ t('monitor.modules.network') }}</dt>
            <dd class="m-0 text-right tabular-nums text-ink-primary">
              {{ fmtSpeedOrDash(netTotalOf(selectedProc)) }}
            </dd>

            <dt class="text-ink-tertiary">{{ t('monitor.inspector.connections') }}</dt>
            <dd class="m-0 text-right tabular-nums text-ink-primary">
              <button
                v-if="selectedProcConnsCount > 0"
                type="button"
                class="cursor-pointer border-none bg-transparent p-0 text-12px font-500 text-ink-accent hover:underline"
                @click="emit('jumpConnections', connectionJump(selectedProc))"
              >
                {{
                  t(
                    'monitor.inspector.connectionCountLink',
                    { count: selectedProcConnsCount },
                    { plural: selectedProcConnsCount }
                  )
                }}
              </button>
              <span v-else>{{ NONE }}</span>
            </dd>

            <dt class="text-ink-tertiary">{{ t('monitor.inspector.bundleId') }}</dt>
            <dd class="m-0 truncate text-right font-mono text-11px text-ink-primary">
              {{ selectedProc.bundleId ?? NONE }}
            </dd>

            <dt class="text-ink-tertiary">{{ t('monitor.inspector.startedAt') }}</dt>
            <dd class="m-0 text-right tabular-nums text-ink-primary">
              {{ formatStarted(selectedProc.startedAt) }}
            </dd>
          </dl>

          <div
            v-if="selectedProc.executablePath"
            class="break-all rounded-[9px] border border-solid border-line-subtle bg-surface-card-alt px-11px py-9px text-11.5px leading-[1.5]"
          >
            <b class="mb-3px block text-ink-secondary">{{ t('monitor.inspector.executablePath') }}</b>
            <span class="font-mono text-11px text-ink-tertiary">{{ selectedProc.executablePath }}</span>
          </div>
        </div>

        <footer class="flex shrink-0 gap-6px border-t border-t-solid border-line-subtle px-14px py-10px">
          <OnButton
            variant="secondary"
            size="sm"
            class="flex-1"
            :disabled="!selectedProc.executablePath"
            @click="revealProc(selectedProc)"
          >
            {{ t('monitor.inspector.revealInFinder') }}
          </OnButton>
          <OnButton
            variant="secondary"
            size="sm"
            class="flex-1"
            :disabled="!selectedProc.quittable"
            :class="selectedProc.quittable ? '!text-status-danger !border-status-danger-border' : ''"
            @click="quitting = selectedProc"
          >
            {{
              selectedProc.isSelf
                ? t('monitor.inspector.cannotQuitSelf')
                : selectedProc.quittable
                  ? t('monitor.processes.quit')
                  : t('monitor.inspector.guiAppsOnly')
            }}
          </OnButton>
        </footer>
      </template>
    </aside>

    <!-- Right-click Context Menu -->
    <div
      v-if="ctxMenu"
      class="fixed z-popover min-w-196px rounded-default border border-solid border-line-default bg-surface-popover p-5px shadow-popover"
      :style="{ left: `${ctxMenu.x}px`, top: `${ctxMenu.y}px` }"
      role="menu"
      @click.stop
    >
      <button
        type="button"
        role="menuitem"
        class="flex w-full cursor-pointer items-center justify-between rounded-[6px] border-none bg-transparent px-10px py-7px text-left text-12.5px text-ink-primary hover:bg-surface-raised"
        @click="
          emit('update:selectedPid', ctxMenu.proc.pid);
          emit('update:inspectorOpen', true);
          closeContextMenu();
        "
      >
        {{ t('monitor.contextMenu.inspect') }}
      </button>
      <button
        type="button"
        role="menuitem"
        class="flex w-full cursor-pointer items-center justify-between rounded-[6px] border-none bg-transparent px-10px py-7px text-left text-12.5px text-ink-primary hover:bg-surface-raised"
        @click="
          emit('jumpConnections', connectionJump(ctxMenu.proc));
          closeContextMenu();
        "
      >
        {{ t('monitor.contextMenu.viewConnections') }}
      </button>
      <button
        type="button"
        role="menuitem"
        :disabled="!ctxMenu.proc.executablePath"
        class="flex w-full cursor-pointer items-center justify-between rounded-[6px] border-none bg-transparent px-10px py-7px text-left text-12.5px text-ink-primary hover:bg-surface-raised disabled:cursor-not-allowed disabled:opacity-40"
        @click="
          revealProc(ctxMenu.proc);
          closeContextMenu();
        "
      >
        {{ t('monitor.inspector.revealInFinder') }}
      </button>
      <button
        type="button"
        role="menuitem"
        class="flex w-full cursor-pointer items-center justify-between rounded-[6px] border-none bg-transparent px-10px py-7px text-left text-12.5px text-ink-primary hover:bg-surface-raised"
        @click="
          copyPid(ctxMenu.proc.pid);
          closeContextMenu();
        "
      >
        {{ t('monitor.contextMenu.copyPid', { pid: ctxMenu.proc.pid }) }}
      </button>
      <div class="my-4px mx-6px h-1px bg-line-subtle" />
      <button
        type="button"
        role="menuitem"
        :disabled="!ctxMenu.proc.quittable"
        class="flex w-full cursor-pointer items-center justify-between rounded-[6px] border-none bg-transparent px-10px py-7px text-left text-12.5px text-status-danger hover:bg-surface-raised disabled:cursor-not-allowed disabled:opacity-40"
        @click="
          quitting = ctxMenu.proc;
          closeContextMenu();
        "
      >
        {{ t('monitor.processes.quit') }}
      </button>
    </div>

    <OnConfirm
      :open="Boolean(quitting)"
      :title="t('monitor.processes.quitTitle', { name: quitting?.name ?? '' })"
      :description="t('monitor.processes.quitBody', { name: quitting?.name ?? '' })"
      :confirm-label="t('monitor.processes.quit')"
      :loading="quitBusy"
      @update:open="value => (value ? undefined : (quitting = null))"
      @confirm="confirmQuit"
    />
  </div>
</template>
