import { computed, ref, shallowRef } from 'vue';
import { defineStore } from 'pinia';
import type {
  FanChange,
  FanHelperStatus,
  FanMode,
  FanState,
  MenuBarItemSetting,
  MonitorMenuBar,
  MonitorModule,
  MonitorResidentStatus,
  MonitorSample,
  MonitorSampleEvent,
  MonitorTrendPoint,
  MonitorView,
  NetworkConnection,
  SystemInfo,
  TrendProcessSummary
} from '@/ipc/bindings';
import { IpcError, commands, unwrap } from '@/ipc/client';
import type { AppSettings } from '@/ipc/client';
import { i18n } from '@/i18n';
import { useToasts } from '@/composables/useToasts';
import { useSettingsStore } from './settings';
import { usePermissionGateStore } from './permissionGate';

/**
 * Computer monitoring (monitor proposal §11–§16): one sampler in Rust and three outlets here — the page,
 * a module's detail sheet and the menu bar popover. Each outlet subscribes while it is visible.
 */
/** A module shown on its own: a card, a menu bar item, a settings row. */
export type DisplayModule = Exclude<keyof MonitorMenuBar, 'combined'>;
/** Display order of cards, menu bar items and settings rows (§12). Fans are part of sensors, as in Stats. */
export const MODULES: readonly DisplayModule[] = ['cpu', 'gpu', 'memory', 'disk', 'network', 'battery', 'sensors'];
/** What Rust samples for a module: sensors show the temperatures and the fans. */
const sampled = (module: MonitorModule): MonitorModule[] => (module === 'sensors' ? ['sensors', 'fans'] : [module]);
/** Raw samples kept in memory; the minute chart maps them to 60 one-second slots. */
export const HISTORY = 60;
/** The detail's long chart (M3): one point per 5 seconds over the last hour, kept in memory by Rust. */
export const TREND_STEP_MS = 5000;
export const TREND_POINTS = 720;
const HIDDEN_ITEM: MenuBarItemSetting = { enabled: false, style: 'text' };
/** Fan errors that mean the helper's state may have changed (disabled, removed, replaced, or partially uninstalled). */
export const FAN_HELPER_STATE_ERRORS = new Set([
  'E_FAN_HELPER_NOT_ENABLED',
  'E_FAN_HELPER_UNAVAILABLE',
  'E_FAN_HELPER_UNSIGNED',
  'E_FAN_UNAUTHORIZED'
]);

/** Later entries win at equal timestamps, so a delayed snapshot cannot replace a live reading. */
const mergeReadings = <T extends { at: number }>(older: T[], newer: T[]): T[] => {
  if (newer.length === 0) return older;
  // O(1) monotonic fast path for live 1Hz samples.
  if (newer.length === 1) {
    const item = newer[0]!;
    if (older.length === 0) return [item];
    const lastAt = older[older.length - 1]!.at;
    if (item.at > lastAt) return [...older, item];
    if (item.at === lastAt) return [...older.slice(0, -1), item];
  }
  return [...new Map([...older, ...newer].map(entry => [entry.at, entry])).values()].sort((a, b) => a.at - b.at);
};
const trendBucket = (at: number) => Math.floor(at / TREND_STEP_MS) * TREND_STEP_MS;
/** Rust returns averages at bucket starts; live readings replace only their own five-second bucket. */
function mergeTrend(...groups: MonitorTrendPoint[][]) {
  // Fast path when appending/replacing a single live bucket onto an already-normalized trend array.
  if (groups.length === 2 && groups[1]!.length === 1) {
    const prev = groups[0]!;
    const raw = groups[1]![0]!;
    const bucket = trendBucket(raw.at);
    const pt = raw.at === bucket ? raw : { ...raw, at: bucket };
    if (prev.length === 0) return [pt];
    const lastAt = prev[prev.length - 1]!.at;
    if (bucket === lastAt) return [...prev.slice(0, -1), pt];
    if (bucket > lastAt) {
      const cutoff = bucket - TREND_POINTS * TREND_STEP_MS;
      let start = Math.max(0, prev.length - (TREND_POINTS - 1));
      while (start < prev.length && prev[start]!.at <= cutoff) start++;
      return [...prev.slice(start), pt];
    }
  }
  const entries = groups
    .flat()
    .map(point => (point.at === trendBucket(point.at) ? point : { ...point, at: trendBucket(point.at) }));
  const merged = mergeReadings([], entries).slice(-TREND_POINTS);
  const end = merged.at(-1)?.at ?? 0;
  return merged.filter(point => point.at > end - TREND_POINTS * TREND_STEP_MS);
}

const meanFans = (fans: readonly FanState[] | null | undefined) => {
  if (!fans?.length) return null;
  let sum = 0;
  for (let i = 0; i < fans.length; i++) sum += fans[i]!.rpm;
  return sum / fans.length;
};
const maxSensorCelsius = (sensors: MonitorSample['sensors']) => {
  if (!sensors?.length) return null;
  let max = -Infinity;
  for (let i = 0; i < sensors.length; i++) {
    const c = sensors[i]!.celsius;
    if (c > max) max = c;
  }
  return max;
};
const topProcessesFromSample = (sample: MonitorSample): TrendProcessSummary[] => {
  const source = sample.processGroups?.length ? sample.processGroups : (sample.processes ?? []);
  if (!source.length) return [];
  const compareProc = (a: (typeof source)[number], b: (typeof source)[number]) =>
    b.cpu - a.cpu || b.memoryBytes - a.memoryBytes || a.pid - b.pid;
  // O(P) bounded top-10 insertion instead of cloning and O(P log P) sorting hundreds of processes every second.
  const top: (typeof source)[number][] = [];
  for (let i = 0; i < source.length; i++) {
    const candidate = source[i]!;
    if (top.length === 10 && compareProc(candidate, top[9]!) >= 0) continue;
    let pos = top.length;
    while (pos > 0 && compareProc(candidate, top[pos - 1]!) < 0) pos--;
    if (top.length < 10) top.splice(pos, 0, candidate);
    else {
      top.pop();
      top.splice(pos, 0, candidate);
    }
  }
  return top.map(p => ({
    pid: p.pid,
    name: p.name,
    bundleId: p.bundleId,
    kind: p.kind,
    count: p.count,
    cpu: p.cpu,
    memoryBytes: p.memoryBytes,
    diskBytesPerSec:
      p.diskReadBytesPerSec == null && p.diskWriteBytesPerSec == null
        ? null
        : (p.diskReadBytesPerSec ?? 0) + (p.diskWriteBytesPerSec ?? 0),
    netBytesPerSec:
      p.netDownBytesPerSec == null && p.netUpBytesPerSec == null
        ? null
        : (p.netDownBytesPerSec ?? 0) + (p.netUpBytesPerSec ?? 0)
  }));
};
/** A trend point from a live sample, so an open hour chart keeps moving between loads. */
const trendPoint = (sample: MonitorSample): MonitorTrendPoint => ({
  at: trendBucket(sample.at),
  cpu: sample.cpu.usage,
  gpu: sample.gpu?.usage ?? null,
  memory: sample.memory.totalBytes ? sample.memory.usedBytes / sample.memory.totalBytes : null,
  diskRead: sample.disk.readBytesPerSec,
  diskWrite: sample.disk.writeBytesPerSec,
  netDown: sample.network.downBytesPerSec,
  netUp: sample.network.upBytesPerSec,
  temperature: maxSensorCelsius(sample.sensors),
  fanRpm: meanFans(sample.fans),
  battery: sample.battery?.percent ?? null,
  topProcesses: topProcessesFromSample(sample)
});

export const useMonitorStore = defineStore('monitor', () => {
  const settings = useSettingsStore();

  const system = shallowRef<SystemInfo | null>(null);
  const available = shallowRef<MonitorModule[]>([]);
  const history = shallowRef<MonitorSample[]>([]);
  const views = shallowRef<Partial<Record<MonitorView, MonitorModule[]>>>({});
  const helper = shallowRef<FanHelperStatus | null>(null);
  const residentStatus = shallowRef<MonitorResidentStatus | null>(null);
  /** Latest fan change pushed by Rust, including automatic hand-backs to the system and why. */
  const fanChange = shallowRef<FanChange | null>(null);
  /** Fan states from a command or fan:changed, newer than the last sample until a newer one arrives. */
  const fanOverride = shallowRef<FanState[] | null>(null);
  /** When fanOverride arrived; a sample captured before it still carries the previous fan state. */
  let fanOverrideAt = 0;
  /** Null until a detail switches to the hour view. */
  const trend = shallowRef<MonitorTrendPoint[] | null>(null);
  /** Own-user TCP/UDP sockets and listening ports (loaded on demand for the Connections tab & inspector). */
  const connections = shallowRef<NetworkConnection[]>([]);
  const connectionsLoading = ref(false);
  /** When paused by the user, incoming samples buffer without updating the displayed snapshot until resumed. */
  const paused = ref(false);
  let bufferedSamples: MonitorSampleEvent[] = [];

  const sample = computed(() => history.value.at(-1) ?? null);
  const modules = computed(() =>
    MODULES.filter(module => sampled(module).some(part => available.value.includes(part)))
  );
  const fans = computed(() => fanOverride.value ?? sample.value?.fans ?? null);
  const menuBar = computed(() => settings.value?.monitorMenuBar ?? null);
  const item = (module: DisplayModule) => menuBar.value?.[module] ?? HIDDEN_ITEM;
  const menuBarCombined = computed(() => menuBar.value?.combined ?? false);
  const menuBarEnabledCount = computed(() => MODULES.filter(module => item(module).enabled).length);
  /** What macOS will show: one combined item, or one item per enabled module. */
  const menuBarCount = computed(() =>
    menuBarCombined.value ? Number(menuBarEnabledCount.value > 0) : menuBarEnabledCount.value
  );
  /** One slot per second in the last minute; slower sampling and sleep leave gaps. */
  function series(pick: (sample: MonitorSample) => number | null | undefined) {
    const end = sample.value?.at ?? 0;
    const slots: (number | null)[] = Array.from({ length: HISTORY }, () => null);
    for (const entry of history.value) {
      const index = HISTORY - 1 - Math.floor((end - entry.at) / 1000);
      if (index >= 0 && index < HISTORY) slots[index] = pick(entry) ?? null;
    }
    return slots;
  }

  const generations: Partial<Record<MonitorView, number>> = {};
  let availabilityRevision = 0;
  async function subscribe(view: MonitorView, wanted: MonitorModule[]) {
    const generation = (generations[view] ?? 0) + 1;
    generations[view] = generation;
    const revision = availabilityRevision;
    const before = new Map(history.value.map(entry => [entry.at, entry]));
    views.value = { ...views.value, [view]: wanted };
    const snapshot = await unwrap(commands.monitorSubscribe(view, [...new Set(wanted.flatMap(sampled))]));
    if (generations[view] !== generation) return;
    system.value = snapshot.system;
    if (availabilityRevision === revision) available.value = snapshot.available;
    // A paused page keeps its frozen snapshot; queue the newer shared readings until the user resumes.
    if (paused.value && history.value.length) {
      bufferedSamples.push(...snapshot.history);
      if (bufferedSamples.length > HISTORY) bufferedSamples.splice(0, bufferedSamples.length - HISTORY);
      return;
    }
    // Refresh cached entries, retaining only readings received while the snapshot was in flight.
    const live = history.value.filter(entry => before.get(entry.at) !== entry);
    history.value = mergeReadings(mergeReadings(history.value, snapshot.history), live).slice(-HISTORY);
  }

  /** Which modules this Mac has, for screens that show no samples (settings): a module-less subscription, released at once. */
  async function loadAvailable() {
    if (available.value.length || views.value.page) return;
    const request = subscribe('page', []);
    const generation = generations.page;
    try {
      await request;
    } finally {
      // A page opened while this request was pending owns a newer subscription.
      if (generations.page === generation) await unsubscribe('page');
    }
  }

  async function unsubscribe(view: MonitorView) {
    if (!(view in views.value)) return;
    generations[view] = (generations[view] ?? 0) + 1;
    const next = { ...views.value };
    delete next[view];
    views.value = next;
    await unwrap(commands.monitorUnsubscribe(view)).catch(() => undefined);
  }

  function commitSample(next: MonitorSampleEvent) {
    if (next.available != null) {
      availabilityRevision++;
      available.value = next.available;
    }
    history.value = mergeReadings(history.value, [next]).slice(-HISTORY);
    // A sample captured before the latest command or fan:changed can reach the window after its reply.
    // It describes the previous mode, so only a newer reading may take over from the override.
    if (next.at > fanOverrideAt) fanOverride.value = null;
    if (trend.value) trend.value = mergeTrend(trend.value, [trendPoint(next)]);
  }

  function applySample(next: MonitorSampleEvent) {
    if (paused.value) {
      bufferedSamples.push(next);
      if (bufferedSamples.length > HISTORY) bufferedSamples.shift();
      return;
    }
    commitSample(next);
  }

  let trendGeneration = 0;
  let trendStale = false;
  function setPaused(next: boolean) {
    if (paused.value === next) return;
    paused.value = next;
    if (next) return;
    const pending = bufferedSamples;
    bufferedSamples = [];
    // With every outlet closed the buffer belongs to a page that is gone; do not replay it.
    if (Object.keys(views.value).length) for (const entry of pending) commitSample(entry);
    // A detail or the history tab may have fetched a newer trend while frozen; catch the live view up now.
    if (trendStale && Object.keys(views.value).length) {
      trendStale = false;
      void loadTrend().catch(() => undefined);
    }
  }

  async function loadTrend() {
    const generation = ++trendGeneration;
    // A paused chart is a frozen snapshot; keep it still and refetch once the user resumes.
    const frozen = paused.value && trend.value != null && trend.value.length > 0;
    // Capture live points even while the first history request is still loading.
    trend.value ??= [];
    const before = new Map(trend.value.map(point => [trendBucket(point.at), point]));
    const snapshot = await unwrap(commands.monitorTrend());
    if (generation !== trendGeneration) return;
    if (frozen) {
      trendStale = true;
      return;
    }
    const live = trend.value.filter(point => before.get(trendBucket(point.at)) !== point);
    // Server averages replace earlier provisional values, but not live changes made during this request.
    trend.value = mergeTrend(trend.value, snapshot, live);
    // Sample events buffered while paused cover only a minute; refetch once resumed to close the gap.
    if (paused.value) trendStale = true;
  }
  /** One slot per 5 seconds over the last hour, oldest first; null where nothing was sampled (paused, asleep). */
  function trendSeries(pick: (point: MonitorTrendPoint) => number | null) {
    const points = trend.value ?? [];
    const end = sample.value?.at ?? points.at(-1)?.at ?? 0;
    const slots: (number | null)[] = Array.from({ length: TREND_POINTS }, () => null);
    for (const point of points) {
      const index = TREND_POINTS - 1 - Math.floor((end - point.at) / TREND_STEP_MS);
      if (index >= 0 && index < TREND_POINTS) slots[index] = pick(point);
    }
    return slots;
  }

  function applyFans(states: FanState[]) {
    fanOverride.value = states;
    fanOverrideAt = Date.now();
  }

  function applyFanChange(change: FanChange) {
    fanChange.value = change;
    applyFans(change.fans);
  }

  async function setMenuBar(module: DisplayModule, patch: Partial<MenuBarItemSetting>) {
    if (!menuBar.value) return false;
    // Styles can be selected in a teleported menu after permissions change. Only a pure disable is exempt.
    const disabling = patch.enabled === false && patch.style === undefined;
    if (!disabling && !(await usePermissionGateStore().require({ feature: 'monitor' }))) return false;
    await settings.update('monitorMenuBar', current => ({
      ...current,
      [module]: { ...current[module], ...patch }
    }));
    // With this off, closing the window quits OpenNavo and every item goes with it (§12): offer to keep it running.
    // Without the menu bar icon there is nothing to keep, and closing the window quits regardless.
    if (patch.enabled && settings.value?.showInMenuBar && settings.value?.keepInMenuBarOnClose === false)
      offerKeepInMenuBar();
    return true;
  }

  async function setMenuBarCombined(enabled: boolean) {
    if (!menuBar.value) return false;
    if (enabled && !(await usePermissionGateStore().require({ feature: 'monitor' }))) return false;
    await settings.update('monitorMenuBar', current => ({ ...current, combined: enabled }));
    return true;
  }

  async function setMonitorSetting<K extends 'monitorIntervalMs' | 'monitorAlerts' | 'monitorResident'>(
    key: K,
    entry: AppSettings[K]
  ) {
    if (
      key !== 'monitorResident' &&
      entry !== false &&
      !(await usePermissionGateStore().require({ feature: 'monitor' }))
    )
      return;
    await settings.update(key, entry);
    if (key === 'monitorResident') await loadResidentStatus();
  }

  async function loadResidentStatus() {
    residentStatus.value = await unwrap(commands.monitorResidentStatus());
    return residentStatus.value;
  }

  async function registerResident() {
    residentStatus.value = await unwrap(commands.monitorResidentRegister());
    return residentStatus.value;
  }

  async function dismissResidentIntro() {
    await settings.update('monitorResidentIntro', true);
    if (residentStatus.value) residentStatus.value = { ...residentStatus.value, noticePending: false };
  }

  function offerKeepInMenuBar() {
    const { t } = i18n.global;
    useToasts().pushAction(
      {
        id: 'monitor-keep-in-menu-bar',
        tone: 'info',
        title: t('monitor.menuBar.keepTitle'),
        description: t('monitor.menuBar.keepBody'),
        actionLabel: t('monitor.menuBar.keepAction')
      },
      () => void settings.update('keepInMenuBarOnClose', true).catch(() => undefined)
    );
  }

  const dismissIntro = () => settings.update('monitorMenuBarIntro', true);
  /** Which menu bar items Rust has created; visible is null where macOS gives no answer (notch, menu bar permission). */
  const menuBarStatus = () => unwrap(commands.monitorMenuBarStatus());
  async function quitApp(pid: number) {
    if (!(await usePermissionGateStore().require({ feature: 'monitor' }))) return false;
    await unwrap(commands.monitorQuitApp(pid));
    return true;
  }
  const openActivityMonitor = () => unwrap(commands.monitorOpenActivityMonitor());
  const openMenuBarSettings = () => unwrap(commands.monitorOpenMenuBarSettings());
  async function revealProcess(pid: number) {
    if (!(await usePermissionGateStore().require({ feature: 'monitor' }))) return false;
    await unwrap(commands.monitorRevealProcess(pid));
    return true;
  }
  let connectionsRequest: Promise<NetworkConnection[]> | null = null;
  function loadConnections(): Promise<NetworkConnection[]> {
    if (connectionsRequest) return connectionsRequest;
    const isInitial = connections.value.length === 0;
    if (isInitial) connectionsLoading.value = true;
    const promise = unwrap(commands.monitorConnections())
      .then(result => {
        connections.value = result;
        return result;
      })
      .finally(() => {
        if (isInitial) connectionsLoading.value = false;
        if (connectionsRequest === promise) connectionsRequest = null;
      });
    connectionsRequest = promise;
    return promise;
  }

  let helperRevision = 0;
  let helperRequest: { revision: number; promise: Promise<FanHelperStatus> } | null = null;
  let helperMutation: Promise<FanHelperStatus> | null = null;
  function loadHelper(): Promise<FanHelperStatus> {
    // Settings and the fan sheet may both poll. Never queue more probes behind a slow XPC exchange.
    if (helperMutation) return helperMutation;
    if (helperRequest?.revision === helperRevision) return helperRequest.promise;
    const revision = helperRevision;
    const promise = unwrap(commands.fanHelperStatus())
      .then(result => {
        // A probe started before install/uninstall must not overwrite the newer result.
        if (revision === helperRevision) helper.value = result;
        return result;
      })
      .finally(() => {
        if (helperRequest?.promise === promise) helperRequest = null;
      });
    helperRequest = { revision, promise };
    return promise;
  }
  function refreshHelperOnError(error: unknown) {
    if (error instanceof IpcError && FAN_HELPER_STATE_ERRORS.has(error.code)) {
      void loadHelper().catch(() => undefined);
    }
  }
  function changeHelper(operation: () => Promise<FanHelperStatus>): Promise<FanHelperStatus> {
    // Keep helperMutation pointing to the queue tail synchronously so concurrent probes and mutations preserve FIFO
    // order even while a previous mutation is rejecting.
    const previous = helperMutation;
    const run = async () => {
      if (previous) await previous.catch(() => undefined);
      helperRevision++;
      const result = await operation();
      helper.value = result;
      return result;
    };
    let failed: unknown;
    let hasError = false;
    const next = run()
      .catch(error => {
        failed = error;
        hasError = true;
        throw error;
      })
      .finally(() => {
        if (helperMutation === next) {
          helperMutation = null;
          if (hasError) refreshHelperOnError(failed);
        }
      });
    helperMutation = next;
    return next;
  }
  async function withFanControl<T>(operation: () => Promise<T>): Promise<T> {
    try {
      return await operation();
    } catch (error) {
      refreshHelperOnError(error);
      throw error;
    }
  }
  const installHelper = () => changeHelper(() => unwrap(commands.fanHelperInstall()));
  /** Opens Login Items & Extensions, where macOS asks the user to allow the helper (requires_approval). */
  const openApproval = () => unwrap(commands.fanHelperOpenApproval());
  async function uninstallHelper() {
    await changeHelper(async () => {
      await unwrap(commands.fanHelperUninstall());
      return unwrap(commands.fanHelperStatus());
    });
  }
  /** A helper that is installed but not answering (status error) is registered again from scratch. */
  async function reinstallHelper() {
    return changeHelper(async () => {
      await unwrap(commands.fanHelperUninstall());
      return unwrap(commands.fanHelperInstall());
    });
  }
  /** The target the helper writes for a request: the rpm clamped to that fan's range, as Rust does it. */
  function fanTarget(fan: FanState, rpm: number) {
    return Math.min(Math.max(rpm, Math.max(fan.minRpm, 1)), fan.maxRpm);
  }
  /** A still-running helper from an older build can report success with the state before the command. Never show that
   * reply as this command's result: the next sample would look like a switch back seconds later. A speed write needs
   * its own check — a fan that was already manual would otherwise pass with the previous target. */
  function confirmedFans(
    states: FanState[],
    fanId: number | null,
    mode: FanMode,
    rpm: number | null = null
  ): FanState[] {
    const targets = fanId == null ? states : states.filter(fan => fan.id === fanId);
    const stale = targets.some(fan => fan.mode !== mode || (rpm != null && fan.targetRpm !== fanTarget(fan, rpm)));
    if (!targets.length || stale) {
      throw new IpcError({
        code: 'E_FAN_WRITE_FAILED',
        message: rpm == null ? 'fan_mode' : 'fan_speed',
        detail: null
      });
    }
    return states;
  }
  async function setFanMode(fanId: number | null, mode: FanMode) {
    applyFans(confirmedFans(await withFanControl(() => unwrap(commands.fanSetMode(fanId, mode))), fanId, mode));
  }
  async function setFanSpeed(fanId: number | null, rpm: number) {
    // A speed write also enters manual mode; the accepted rpm is the clamped target the helper reports back.
    applyFans(
      confirmedFans(await withFanControl(() => unwrap(commands.fanSetSpeed(fanId, rpm))), fanId, 'manual', rpm)
    );
    // Rust keeps the speed in settings (fanLastManual) for "restore" after a relaunch; there is no settings event.
    // The menu bar popover has no settings access and never loads them.
    if (settings.value) await settings.load().catch(() => undefined);
  }
  async function restoreLastFans() {
    const states = await withFanControl(() => unwrap(commands.fanRestoreLast()));
    const saved = Object.entries(settings.value?.fanLastManual ?? {});
    // Each restored fan must report the target saved for it, not the speed it ran at before.
    if (
      saved.some(([id, rpm]) => {
        const fan = states.find(state => state.id === Number(id));
        return !fan || fan.mode !== 'manual' || fan.targetRpm !== rpm;
      })
    ) {
      throw new IpcError({ code: 'E_FAN_WRITE_FAILED', message: 'fan_speed', detail: null });
    }
    applyFans(states);
  }

  return {
    system,
    available,
    history,
    trend,
    connections,
    connectionsLoading,
    paused,
    setPaused,
    views,
    helper,
    residentStatus,
    fanChange,
    sample,
    modules,
    fans,
    menuBar,
    menuBarCombined,
    menuBarCount,
    item,
    series,
    subscribe,
    unsubscribe,
    loadAvailable,
    applySample,
    applyFanChange,
    loadTrend,
    trendSeries,
    setMenuBar,
    setMenuBarCombined,
    setMonitorSetting,
    loadResidentStatus,
    registerResident,
    dismissResidentIntro,
    dismissIntro,
    menuBarStatus,
    quitApp,
    revealProcess,
    loadConnections,
    openActivityMonitor,
    openMenuBarSettings,
    loadHelper,
    installHelper,
    reinstallHelper,
    openApproval,
    uninstallHelper,
    setFanMode,
    setFanSpeed,
    restoreLastFans
  };
});
