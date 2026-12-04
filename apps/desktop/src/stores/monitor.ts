import { computed, ref } from 'vue';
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
  SystemInfo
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

/** Later entries win at equal timestamps, so a delayed snapshot cannot replace a live reading. */
const mergeReadings = <T extends { at: number }>(older: T[], newer: T[]): T[] =>
  [...new Map([...older, ...newer].map(entry => [entry.at, entry])).values()].sort((a, b) => a.at - b.at);
const trendBucket = (at: number) => Math.floor(at / TREND_STEP_MS) * TREND_STEP_MS;
/** Rust returns averages at bucket starts; live readings replace only their own five-second bucket. */
function mergeTrend(...groups: MonitorTrendPoint[][]) {
  const entries = groups
    .flat()
    .map(point => (point.at === trendBucket(point.at) ? point : { ...point, at: trendBucket(point.at) }));
  const merged = mergeReadings([], entries).slice(-TREND_POINTS);
  const end = merged.at(-1)?.at ?? 0;
  return merged.filter(point => point.at > end - TREND_POINTS * TREND_STEP_MS);
}

const mean = (values: readonly number[]) =>
  values.length ? values.reduce((sum, value) => sum + value, 0) / values.length : null;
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
  temperature: sample.sensors?.length ? Math.max(...sample.sensors.map(reading => reading.celsius)) : null,
  fanRpm: mean((sample.fans ?? []).map(fan => fan.rpm)),
  battery: sample.battery?.percent ?? null
});

export const useMonitorStore = defineStore('monitor', () => {
  const settings = useSettingsStore();

  const system = ref<SystemInfo | null>(null);
  const available = ref<MonitorModule[]>([]);
  const history = ref<MonitorSample[]>([]);
  const views = ref<Partial<Record<MonitorView, MonitorModule[]>>>({});
  const helper = ref<FanHelperStatus | null>(null);
  const residentStatus = ref<MonitorResidentStatus | null>(null);
  /** Latest fan change pushed by Rust, including automatic hand-backs to the system and why. */
  const fanChange = ref<FanChange | null>(null);
  /** Fan states from a command or fan:changed, newer than the last sample until a newer one arrives. */
  const fanOverride = ref<FanState[] | null>(null);
  /** When fanOverride arrived; a sample captured before it still carries the previous fan state. */
  let fanOverrideAt = 0;
  /** Null until a detail switches to the hour view. */
  const trend = ref<MonitorTrendPoint[] | null>(null);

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

  function applySample(next: MonitorSampleEvent) {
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

  let trendGeneration = 0;
  async function loadTrend() {
    const generation = ++trendGeneration;
    // Capture live points even while the first history request is still loading.
    trend.value ??= [];
    const before = new Map(trend.value.map(point => [trendBucket(point.at), point]));
    const snapshot = await unwrap(commands.monitorTrend());
    if (generation !== trendGeneration) return;
    const live = trend.value.filter(point => before.get(trendBucket(point.at)) !== point);
    // Server averages replace earlier provisional values, but not live changes made during this request.
    trend.value = mergeTrend(trend.value, snapshot, live);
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
  function changeHelper(operation: () => Promise<FanHelperStatus>): Promise<FanHelperStatus> {
    // Preserve a different action from another view instead of reporting the pending action as its result.
    if (helperMutation) return helperMutation.then(() => changeHelper(operation));
    helperRevision++;
    helperMutation = operation()
      .then(result => {
        helper.value = result;
        return result;
      })
      .finally(() => {
        helperMutation = null;
      });
    return helperMutation;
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
    applyFans(confirmedFans(await unwrap(commands.fanSetMode(fanId, mode)), fanId, mode));
  }
  async function setFanSpeed(fanId: number | null, rpm: number) {
    // A speed write also enters manual mode; the accepted rpm is the clamped target the helper reports back.
    applyFans(confirmedFans(await unwrap(commands.fanSetSpeed(fanId, rpm)), fanId, 'manual', rpm));
    // Rust keeps the speed in settings (fanLastManual) for "restore" after a relaunch; there is no settings event.
    // The menu bar popover has no settings access and never loads them.
    if (settings.value) await settings.load().catch(() => undefined);
  }
  async function restoreLastFans() {
    const states = await unwrap(commands.fanRestoreLast());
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
