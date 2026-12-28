import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import type { Pinia } from 'pinia';
import type { Router } from 'vue-router';
import { defineComponent, nextTick } from 'vue';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import MenuBarWidget from '@/components/monitor/MenuBarWidget.vue';
import MenuBarCombinedWidget from '@/components/monitor/MenuBarCombinedWidget.vue';
import FanControl from '@/components/monitor/FanControl.vue';
import MonitorNotifier from '@/components/monitor/MonitorNotifier.vue';
import MonitorPerformanceTab from '@/components/monitor/MonitorPerformanceTab.vue';
import MonitorCanvasChart from '@/components/monitor/MonitorCanvasChart.vue';
import { resolveCssColor } from '@/components/monitor/monitorTheme';
import MonitorSpark from '@/components/monitor/MonitorSpark.vue';
import { useMonitorNames } from '@/components/monitor/meta';
import { useHelperApproval } from '@/components/monitor/useHelperApproval';
import MonitorSettings from '@/components/settings/MonitorSettings.vue';
import MonitorProcesses from '@/components/monitor/MonitorProcesses.vue';
import MonitorPage from '@/pages/MonitorPage.vue';
import TrayMonitorPage from '@/pages/TrayMonitorPage.vue';
import { i18n } from '@/i18n';
import type { FanState, MonitorModule, MonitorSample, MonitorTrendPoint, SensorReading } from '@/ipc/bindings';
import { commands, events } from '@/ipc/client';
import { startLocalState, usePermissionGateStore, usePermissionsStore, useSettingsStore } from '@/stores';
import { HISTORY, MODULES, TREND_POINTS, useMonitorStore } from '@/stores/monitor';
import { useToasts } from '@/composables/useToasts';
import { mockMatchMedia, setup, stub } from './helpers';

// Computer monitoring (monitor proposal §11–§16): cards and details, health, processes, the menu bar and fan control.
const find = (root: ParentNode, selector: string, label: string) =>
  [...root.querySelectorAll<HTMLElement>(selector)].find(node => node.textContent?.trim() === label);
async function click(node: HTMLElement | undefined) {
  expect(node).toBeDefined();
  node!.click();
  await flushPromises();
}
const fanControl = () => document.querySelector<HTMLElement>('[data-testid="fan-control"]');
/** Tests mount no toast region; read the queue. */
const toasts = () => useToasts().items.value;
const toastTitles = () => toasts().map(toast => toast.title);

async function context(path = '/monitor', mock = '') {
  window.history.replaceState(null, '', mock ? `/?mock=${mock}` : '/');
  const result = await setup(path, { brew: true, tickMs: 5 });
  await startLocalState();
  return result;
}
const mountWith = (component: object, { pinia, router }: { pinia: Pinia; router: Router }) =>
  mount(component, { global: { plugins: [pinia, router, i18n] }, attachTo: document.body });
/** The page subscribes on mount; wait for the first live sample. */
async function page(ctx: { pinia: Pinia; router: Router }) {
  const wrapper = mountWith(MonitorPage, ctx);
  // Processes come only with live samples for a visible outlet, not with the seeded history.
  await vi.waitFor(() => expect(useMonitorStore().sample?.processes?.length).toBeGreaterThan(0));
  await flushPromises();
  return wrapper;
}

enableAutoUnmount(afterEach);
beforeAll(() => {
  mockMatchMedia(() => true);
});
afterEach(() => {
  document.body.innerHTML = '';
  useToasts().clear();
  vi.restoreAllMocks();
  localStorage.removeItem(VIEW_KEY);
});
const VIEW_KEY = 'opennavo.monitor.processView';

/** Seed realistic data without leaving the mock sampler running during delayed-response tests. */
async function fixedStore() {
  await context();
  const store = useMonitorStore();
  await store.subscribe('page', ['cpu']);
  await store.unsubscribe('page');
  return store;
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((done, fail) => {
    resolve = done;
    reject = fail;
  });
  return { promise, resolve, reject };
}

describe('Monitor concurrency and time regressions', () => {
  it.each(['different modules', 'same module'] as const)('Preserves queued menu bar edits to %s', async kind => {
    await context();
    const store = useMonitorStore();
    const settings = useSettingsStore();
    const original = commands.settingsSet;
    const gate = deferred<void>();
    const save = vi.spyOn(commands, 'settingsSet').mockImplementationOnce(async next => {
      await gate.promise;
      return original(next);
    });
    const first = store.setMenuBar('cpu', { enabled: false });
    const second =
      kind === 'different modules'
        ? store.setMenuBar('gpu', { enabled: true })
        : store.setMenuBar('cpu', { style: 'line' });
    const third = settings.update('monitorIntervalMs', 1000);
    await flushPromises();
    expect(save).toHaveBeenCalledTimes(1);
    gate.resolve();
    await Promise.all([first, second, third]);
    expect(settings.value?.monitorMenuBar.cpu.enabled).toBe(false);
    if (kind === 'different modules') expect(settings.value?.monitorMenuBar.gpu.enabled).toBe(true);
    else expect(settings.value?.monitorMenuBar.cpu.style).toBe('line');
    expect(settings.value?.monitorIntervalMs).toBe(1000);
    expect(await commands.settingsGet()).toEqual({ status: 'ok', data: settings.value });
  });

  it('Does not retain a failed menu bar edit in the next queued edit', async () => {
    await context();
    const store = useMonitorStore();
    const gate = deferred<Awaited<ReturnType<typeof commands.settingsSet>>>();
    vi.spyOn(commands, 'settingsSet').mockImplementationOnce(() => gate.promise);
    const failed = expect(store.setMenuBar('cpu', { enabled: false })).rejects.toThrow('save failed');
    const second = store.setMenuBar('cpu', { style: 'line' });
    gate.reject(new Error('save failed'));
    await failed;
    await second;
    expect(store.item('cpu')).toEqual({ enabled: true, style: 'line' });
  });

  it('Merges a delayed full snapshot with live samples and keeps live fields at duplicate timestamps', async () => {
    const store = await fixedStore();
    const history = store.history.slice();
    history[HISTORY - 2] = { ...history[HISTORY - 2]!, cpu: { ...history[HISTORY - 2]!.cpu, usage: 0.42 } };
    const last = history.at(-1)!;
    const gate = deferred<Awaited<ReturnType<typeof commands.monitorSubscribe>>>();
    vi.spyOn(commands, 'monitorSubscribe').mockImplementationOnce(() => gate.promise);
    const pending = store.subscribe('detail', ['cpu']);
    const updated = { ...last, cpu: { ...last.cpu, usage: 0.87 } };
    store.applySample(updated);
    const latest = { ...last, at: last.at + 1000 };
    store.applySample(latest);
    gate.resolve({ status: 'ok', data: { system: store.system!, available: store.available, history } });
    await pending;
    expect(store.sample).toEqual(latest);
    expect(store.history).toHaveLength(HISTORY);
    expect(new Set(store.history.map(entry => entry.at)).size).toBe(HISTORY);
    expect(store.history.find(entry => entry.at === last.at)?.cpu.usage).toBe(0.87);
    expect(store.history.find(entry => entry.at === history[HISTORY - 2]!.at)?.cpu.usage).toBe(0.42);
    expect(store.history.map(entry => entry.at)).toEqual([...history.slice(1).map(entry => entry.at), latest.at]);
  });

  it.each([1000, 2000, 5000])('Places %d ms samples into one-minute slots with sleep gaps', async interval => {
    const store = await fixedStore();
    const base = store.sample!;
    store.history = Array.from({ length: HISTORY }, (_, index) => ({
      ...base,
      at: base.at - (HISTORY - 1 - index) * interval,
      cpu: { ...base.cpu, usage: index / 100 }
    }));
    const slots = store.series(entry => entry.cpu.usage);
    expect(slots).toHaveLength(HISTORY);
    expect(slots.filter(value => value != null)).toHaveLength(60000 / interval);
    expect(slots.at(-1)).toBe(0.59);
    if (interval > 1000) expect(slots.at(-2)).toBeNull();
    store.history = [{ ...base, at: base.at - 120000 }, base];
    expect(store.series(entry => entry.cpu.usage)).toEqual([
      ...Array.from({ length: HISTORY - 1 }, () => null),
      base.cpu.usage
    ]);
    expect(store.series(() => undefined)).toEqual(Array.from({ length: HISTORY }, () => null));
  });

  it.each([false, true])('Preserves live trend points during a delayed load (already loaded: %s)', async loaded => {
    const store = await fixedStore();
    const points = await commands.monitorTrend();
    if (points.status !== 'ok') throw new Error('missing fixture');
    const first = { ...points.data.at(-1)!, at: Math.floor(store.sample!.at / 5000) * 5000 };
    if (loaded) store.trend = [first];
    const gate = deferred<Awaited<ReturnType<typeof commands.monitorTrend>>>();
    vi.spyOn(commands, 'monitorTrend').mockImplementationOnce(() => gate.promise);
    const pending = store.loadTrend();
    const latest = { ...store.sample!, at: first.at + 5000, cpu: { ...store.sample!.cpu, usage: 0.83 } };
    store.applySample(latest);
    gate.resolve({ status: 'ok', data: [first] });
    await pending;
    expect(store.trend?.map(point => point.at)).toEqual([first.at, latest.at]);
    expect(store.trend?.at(-1)?.cpu).toBe(0.83);
  });

  it('Ignores an older trend request and trims merged points to the last hour', async () => {
    const store = await fixedStore();
    const fixture = await commands.monitorTrend();
    if (fixture.status !== 'ok') throw new Error('missing fixture');
    const base: MonitorTrendPoint = { ...fixture.data.at(-1)!, at: Math.floor(store.sample!.at / 5000) * 5000 };
    const first = deferred<Awaited<ReturnType<typeof commands.monitorTrend>>>();
    const second = deferred<Awaited<ReturnType<typeof commands.monitorTrend>>>();
    vi.spyOn(commands, 'monitorTrend')
      .mockImplementationOnce(() => first.promise)
      .mockImplementationOnce(() => second.promise);
    const older = store.loadTrend();
    const newer = store.loadTrend();
    const points = Array.from({ length: TREND_POINTS + 1 }, (_, index) => ({
      ...base,
      at: base.at - (TREND_POINTS - index) * 5000,
      cpu: 0.72
    }));
    second.resolve({ status: 'ok', data: points });
    await newer;
    first.resolve({ status: 'ok', data: [{ ...base, cpu: 0.11 }] });
    await older;
    expect(store.trend).toHaveLength(TREND_POINTS);
    expect(store.trend?.at(0)?.at).toBe(points[1]!.at);
    expect(store.trend?.at(-1)?.cpu).toBe(0.72);
  });

  it('Reloads a full hour of offset live points into 720 server buckets without shortening the history', async () => {
    const store = await fixedStore();
    const fixture = await commands.monitorTrend();
    if (fixture.status !== 'ok') throw new Error('missing fixture');
    const end = Math.floor(store.sample!.at / 5000) * 5000;
    const points = Array.from({ length: TREND_POINTS }, (_, index) => ({
      ...fixture.data.at(-1)!,
      at: end - (TREND_POINTS - 1 - index) * 5000,
      cpu: 0.4
    }));
    store.trend = points.map(point => ({ ...point, at: point.at + 1500, cpu: 0.9 }));
    vi.spyOn(commands, 'monitorTrend').mockResolvedValueOnce({ status: 'ok', data: points });
    await store.loadTrend();
    expect(store.trend).toEqual(points);
    expect(store.trendSeries(point => point.cpu)).toEqual(Array.from({ length: TREND_POINTS }, () => 0.4));
  });

  it('Keeps only changes received during a trend request and merges live readings within the same five-second bucket', async () => {
    const store = await fixedStore();
    const fixture = await commands.monitorTrend();
    if (fixture.status !== 'ok') throw new Error('missing fixture');
    const at = Math.floor(store.sample!.at / 5000) * 5000;
    const first = { ...fixture.data.at(-1)!, at, cpu: 0.1 };
    store.trend = [{ ...first, at: at - 5000 }, first];
    const gate = deferred<Awaited<ReturnType<typeof commands.monitorTrend>>>();
    vi.spyOn(commands, 'monitorTrend').mockImplementationOnce(() => gate.promise);
    const pending = store.loadTrend();
    store.applySample({ ...store.sample!, at: at + 1500, cpu: { ...store.sample!.cpu, usage: 0.7 } });
    store.applySample({ ...store.sample!, at: at + 5500, cpu: { ...store.sample!.cpu, usage: 0.8 } });
    gate.resolve({
      status: 'ok',
      data: [
        { ...first, at: at - 5000, cpu: 0.4 },
        { ...first, cpu: 0.3 }
      ]
    });
    await pending;
    expect(store.trend?.map(point => [point.at, point.cpu])).toEqual([
      [at - 5000, 0.4],
      [at, 0.7],
      [at + 5000, 0.8]
    ]);
  });

  it('Updates availability atomically with samples, accepts empty lists and tolerates old events', async () => {
    const store = await fixedStore();
    const base = store.sample!;
    const apply = (available?: MonitorModule[] | null) => events.monitorSample.emit({ ...base, available });
    await apply(['cpu']);
    expect(store.modules).toEqual(['cpu']);
    await apply(['cpu', 'gpu', 'fans']);
    expect(store.modules).toEqual(['cpu', 'gpu', 'sensors']);
    await apply();
    await apply(null);
    expect(store.modules).toEqual(['cpu', 'gpu', 'sensors']);
    const gate = deferred<Awaited<ReturnType<typeof commands.monitorSubscribe>>>();
    vi.spyOn(commands, 'monitorSubscribe').mockImplementationOnce(() => gate.promise);
    const pending = store.subscribe('detail', ['cpu']);
    await apply([]);
    gate.resolve({ status: 'ok', data: { system: store.system!, available: ['cpu'], history: [base] } });
    await pending;
    expect(store.available).toEqual([]);
    expect(store.modules).toEqual([]);
  });

  it('Releases a popover listener that finishes registering after unmount', async () => {
    const ctx = await context('/monitor?module=cpu');
    const gate = deferred<() => void>();
    const stop = vi.fn();
    vi.spyOn(events.monitorPopover, 'listen').mockImplementationOnce(() => gate.promise);
    const subscribe = vi.spyOn(useMonitorStore(), 'subscribe');
    const listener = vi.spyOn(document, 'addEventListener');
    const wrapper = mountWith(TrayMonitorPage, ctx);
    wrapper.unmount();
    listener.mockClear();
    gate.resolve(stop);
    await flushPromises();
    expect(stop).toHaveBeenCalledOnce();
    expect(subscribe).not.toHaveBeenCalled();
    expect(listener.mock.calls.some(([name]) => name === 'visibilitychange')).toBe(false);
  });

  it('Advances page and CPU detail uptime when samples arrive without reloading system info', async () => {
    const ctx = await context('/monitor?detail=cpu');
    const store = useMonitorStore();
    await store.subscribe('page', ['cpu']);
    await store.unsubscribe('page');
    const now = Date.now();
    store.system = { ...store.system!, bootedAt: now - 60000 };
    store.history = [{ ...store.sample!, at: now }];
    vi.spyOn(store, 'subscribe').mockResolvedValue();
    const wrapper = mountWith(MonitorPage, ctx);
    await flushPromises();
    const uptime = () =>
      [...document.querySelectorAll('[data-testid="monitor-detail"] dt')].find(node => node.textContent === '运行时间')
        ?.nextElementSibling?.textContent;
    expect(wrapper.text()).toContain('已运行 1分钟');
    expect(uptime()).toBe('1分钟');
    store.applySample({ ...store.sample!, at: now + 120000 });
    await flushPromises();
    expect(wrapper.text()).toContain('已运行 3分钟');
    expect(uptime()).toBe('3分钟');
  });
});

describe('Monitor sparkline gaps', () => {
  it.each([1000, 2000, 5000])('Connects valid %d ms readings across the expected sampling interval', async interval => {
    const store = await fixedStore();
    const base = store.sample!;
    store.history = Array.from({ length: HISTORY }, (_, index) => ({
      ...base,
      at: base.at - (HISTORY - 1 - index) * interval
    }));
    const wrapper = mount(MonitorSpark, {
      props: { values: store.series(entry => entry.cpu.usage), color: 'currentColor', max: 1 }
    });
    if (interval === 1000) {
      expect(wrapper.findAll('polyline')).toHaveLength(1);
      expect(wrapper.find('polyline').attributes('points')?.split(' ')).toHaveLength(HISTORY);
      expect(wrapper.findAll('circle')).toHaveLength(0);
    } else {
      expect(wrapper.findAll('polyline')).toHaveLength(1);
      expect(wrapper.find('polyline').attributes('points')?.split(' ')).toHaveLength(60000 / interval);
      expect(wrapper.findAll('circle')).toHaveLength(0);
      expect(wrapper.findAll('polygon')).toHaveLength(1);
    }
  });

  it('Breaks the line across a long pause and keeps isolated points visible', () => {
    const wrapper = mount(MonitorSpark, {
      props: {
        values: [0.1, 0.2, null, null, null, null, null, null, 0.3, null, null, null, null, null, null, 0.4],
        color: 'currentColor',
        max: 1
      }
    });
    expect(wrapper.findAll('polyline').map(line => line.attributes('points')?.split(' ').length)).toEqual([2]);
    expect(wrapper.findAll('polygon')).toHaveLength(1);
    expect(wrapper.findAll('circle')).toHaveLength(2);
    expect(wrapper.findAll('circle').map(circle => circle.attributes('cx'))).toEqual(['160.0', '300.0']);
  });
});

describe('Monitor page', () => {
  it('Shows a card per module this Mac has; a card opens its detail with its own menu bar switch', async () => {
    const ctx = await context('/monitor', 'desktop');
    const wrapper = await page(ctx);
    const store = useMonitorStore();
    // A desktop Mac has no battery: no battery module in overview strip or performance rail.
    expect(store.modules).toEqual(MODULES.filter(module => module !== 'battery'));
    expect(wrapper.findAll('[data-testid="monitor-overview-strip"] [data-module]')).toHaveLength(5);
    expect(wrapper.find('[data-module="fans"]').exists()).toBe(false);
    expect(store.views.page).not.toContain('fans');
    expect(wrapper.find('[data-testid="monitor-health-pill"]').text()).toContain('CPU、内存和磁盘都在正常范围');
    expect(wrapper.text()).toContain('菜单栏 · 2 项');

    await click(document.querySelector<HTMLElement>('[aria-label="查看GPU详情"]')!);
    await vi.waitFor(() => expect(ctx.router.currentRoute.value.query.detail).toBe('gpu'));
    await flushPromises();
    const detail = document.querySelector<HTMLElement>('[data-testid="monitor-detail"]');
    expect(detail).not.toBeNull();
    // Performance rail lists the 6 desktop modules (no battery, no standalone fans).
    expect(wrapper.findAll('[data-testid="monitor-performance"] [data-device]')).toHaveLength(6);
    expect(wrapper.find('[data-testid="monitor-performance"] [data-device="battery"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="monitor-performance"] [data-device="fans"]').exists()).toBe(false);
    expect(store.views.detail).toEqual(['gpu']);

    // Every module is its own menu bar item; turning one on adds it without touching the others.
    await click(detail!.querySelector<HTMLElement>('[role="switch"]')!);
    const settings = useSettingsStore();
    await vi.waitFor(() => expect(settings.value?.monitorMenuBar.gpu.enabled).toBe(true));
    expect(settings.value?.monitorMenuBar.cpu.enabled).toBe(true);
    expect(toastTitles()).toContain('已把「GPU」放到菜单栏');
    expect(wrapper.text()).toContain('菜单栏 · 3 项');

    // Switching to sensors in the rail exposes the Mac's two fans inline.
    await click(wrapper.find('[data-testid="monitor-performance"] [data-device="sensors"]').element as HTMLElement);
    await vi.waitFor(() => expect(wrapper.findAll('[data-testid="monitor-fan"]')).toHaveLength(2));

    await ctx.router.replace({ query: {} });
    await flushPromises();
    expect(store.views.detail).toBeUndefined();
  });

  it('Health names what needs attention; an app can be quit only after confirmation', async () => {
    const ctx = await context('/monitor', 'cpu-busy');
    const wrapper = await page(ctx);
    const health = wrapper.find('[data-testid="monitor-health"]');
    expect(health.text()).toContain('1 项需要注意');
    expect(health.text()).toContain('CPU 已经连续 3 分钟超过 85%');
    expect(health.text()).toContain('查看进程');

    // Show system processes so we can verify kernel_task cannot be quit.
    await click(wrapper.find('[data-testid="monitor-hide-system"]').element as HTMLElement);
    const tableRow = (name: string) =>
      [...document.querySelectorAll<HTMLElement>('[data-testid="monitor-processes"] tbody tr[data-pid]')].find(item =>
        item.textContent?.includes(name)
      );
    // Expand the system group if collapsed so kernel_task is visible.
    const sysGroup = [...document.querySelectorAll<HTMLElement>('[data-testid="monitor-processes"] tbody tr')].find(
      item => item.textContent?.includes('系统与内核进程')
    );
    if (sysGroup && !tableRow('kernel_task')) await click(sysGroup);
    const kernel = tableRow('kernel_task');
    expect(kernel).toBeDefined();
    await click(kernel);
    const inspector = () => document.querySelector<HTMLElement>('[data-testid="monitor-inspector"]')!;
    expect(find(inspector(), 'button', '退出')).toBeUndefined();

    const xcode = tableRow('Xcode');
    expect(xcode).toBeDefined();
    await click(xcode);
    await click(find(inspector(), 'button', '退出'));
    const dialog = document.querySelector<HTMLElement>('[role="alertdialog"]');
    expect(dialog?.textContent).toContain('退出 Xcode？');
    await click(find(dialog!, 'button', '退出'));
    await vi.waitFor(() => expect(toastTitles()).toContain('已让 Xcode 退出'));
    await vi.waitFor(() =>
      expect(useMonitorStore().sample?.processes?.some(entry => entry.name === 'Xcode')).toBe(false)
    );
  });

  it('Stops sampling for the page once it is closed', async () => {
    const ctx = await context();
    const wrapper = await page(ctx);
    const store = useMonitorStore();
    const unsubscribe = vi.spyOn(commands, 'monitorUnsubscribe');
    wrapper.unmount();
    await flushPromises();
    expect(unsubscribe).toHaveBeenCalledWith('page');
    expect(store.views.page).toBeUndefined();
  });
});

describe('Process list', () => {
  const rows = (root: ParentNode) => [
    ...root.querySelectorAll<HTMLElement>('[data-testid="monitor-processes"] > ul > li')
  ];
  const rowOf = (root: ParentNode, name: string) => rows(root).find(item => item.textContent?.includes(name));
  /** A fixed sample in an unsubscribed list: the mock stops ticking once its page is gone. */
  async function fixed(mutate: (sample: MonitorSample) => MonitorSample, props: Record<string, unknown> = {}) {
    const ctx = await context('/monitor', 'cpu-busy');
    const wrapper = await page(ctx);
    const store = useMonitorStore();
    const copy = JSON.parse(JSON.stringify(store.sample)) as MonitorSample;
    wrapper.unmount();
    await flushPromises();
    store.history = [mutate(copy)];
    return mount(MonitorProcesses, {
      props,
      global: { plugins: [ctx.pinia, ctx.router, i18n] },
      attachTo: document.body
    });
  }

  it('Says what a share is in cores and how to read the scale, so a busy Mac does not look idle', async () => {
    const ctx = await context('/monitor', 'cpu-busy');
    await page(ctx);
    const list = document.querySelector<HTMLElement>('[data-testid="monitor-processes"]')!;
    // The mock Mac has 14 logical cores: one core is 7% of it.
    expect(list.textContent).toContain('占整机比例 · 1 核 ≈ 7%');
    const xcode = [...list.querySelectorAll<HTMLElement>('tbody tr[data-pid]')].find(item =>
      item.textContent?.includes('Xcode')
    )!;
    expect(xcode.textContent).toMatch(/\d+%\s*≈\d+(\.\d)?\s*核/);
    expect(xcode.querySelector('span[title]')?.getAttribute('title')).toContain('活动监视器口径');
  });

  it('Accounts for the rest of a busy CPU under the list: other processes, finished short-lived ones, the system', async () => {
    const ctx = await context('/monitor', 'cpu-busy');
    await page(ctx);
    const breakdown = document.querySelector<HTMLElement>('[data-testid="monitor-cpu-breakdown"]')!;
    expect(breakdown.textContent).toMatch(/其余进程（\d+）/);
    expect(breakdown.textContent).toContain('已结束的短命进程');
    expect(breakdown.textContent).toContain('主要来自 node和zsh');
    expect(breakdown.textContent).toContain('系统与 root 进程');
    expect(breakdown.querySelector('[role="img"]')?.getAttribute('aria-label')).toBe('整机 CPU 的去向');
    expect(breakdown.querySelector('li[title]')?.getAttribute('title')).toBeTruthy();
  });

  it('Leaves the breakdown out when there is nothing to account for or the Mac is quiet', async () => {
    const none = await fixed(sample => ({ ...sample, cpuBreakdown: null }));
    expect(none.find('[data-testid="monitor-cpu-breakdown"]').exists()).toBe(false);
    none.unmount();
    const quiet = await fixed(sample => ({
      ...sample,
      cpuBreakdown: { ...sample.cpuBreakdown!, usage: 0.06 }
    }));
    expect(quiet.find('[data-testid="monitor-cpu-breakdown"]').exists()).toBe(false);
    // Only the CPU list explains itself this way.
    quiet.unmount();
    const memory = await fixed(sample => sample, { sort: 'memory' });
    expect(memory.find('[data-testid="monitor-cpu-breakdown"]').exists()).toBe(false);
  });

  it('Uses the caller’s waiting state while the CPU list has no rows', async () => {
    const waiting = await fixed(sample => ({ ...sample, processes: [] }), { sort: 'cpu', waiting: true });
    expect(waiting.text()).toContain('正在读取');
    waiting.unmount();
    const done = await fixed(sample => ({ ...sample, processes: [] }), { sort: 'cpu', waiting: false });
    expect(done.text()).toContain('—');
  });

  it('Keeps reading while the first network rates are still pending', async () => {
    const wrapper = await fixed(
      sample => ({
        ...sample,
        processNetworkPending: true,
        processes: sample.processes!.map(entry => ({
          ...entry,
          netDownBytesPerSec: null,
          netUpBytesPerSec: null
        }))
      }),
      { sort: 'network' }
    );
    expect(wrapper.text()).toContain('正在读取');
    expect(wrapper.text()).not.toContain('—');
  });

  it('Keeps reading while the first disk rates are still pending', async () => {
    const wrapper = await fixed(
      sample => ({
        ...sample,
        processDiskPending: true,
        processes: sample.processes!.map(entry => ({
          ...entry,
          diskReadBytesPerSec: null,
          diskWriteBytesPerSec: null
        }))
      }),
      { sort: 'disk' }
    );
    expect(wrapper.text()).toContain('正在读取');
    expect(wrapper.text()).not.toContain('—');
  });

  it('Says there are no rows once the second network capture has completed', async () => {
    const wrapper = await fixed(
      sample => ({
        ...sample,
        processNetworkPending: false,
        processes: sample.processes!.map(entry => ({
          ...entry,
          netDownBytesPerSec: null,
          netUpBytesPerSec: null
        }))
      }),
      { sort: 'network' }
    );
    expect(wrapper.text()).not.toContain('正在读取');
    expect(wrapper.text()).toContain('—');
  });

  it('Names only the parts big enough to read, and keeps the bar within the machine when they overshoot it', async () => {
    // Three rows list about 37% of the machine between them; 60% is readable, so 23% is the rest.
    const plain = await fixed(
      sample => ({
        ...sample,
        cpuBreakdown: { usage: 0.7, readable: 0.6, activeCount: 12, finished: 0.001, finishedFrom: [], other: 0 }
      }),
      { limit: 3 }
    );
    const text = plain.find('[data-testid="monitor-cpu-breakdown"]').text();
    expect(text).toMatch(/其余进程（\d+）/);
    expect(text).not.toContain('已结束的短命进程');
    expect(text).not.toContain('系统与 root 进程');
    plain.unmount();
    const over = await fixed(
      sample => ({
        ...sample,
        cpuBreakdown: { usage: 0.9, readable: 0.9, activeCount: 12, finished: 0.3, finishedFrom: [], other: 0 }
      }),
      { limit: 3 }
    );
    const widths = [...over.findAll('[data-testid="monitor-cpu-breakdown"] [role="img"] i')].map(node =>
      Number.parseFloat((node.element as HTMLElement).style.width)
    );
    expect(widths.reduce((sum, width) => sum + width, 0)).toBeCloseTo(100, 3);
  });

  it('Lists OpenNavo itself, marked, and never offers to quit it', async () => {
    const wrapper = await fixed(sample => sample, { limit: 20 });
    const self = rowOf(wrapper.element, 'OpenNavo')!;
    expect(self.textContent).toContain('本应用');
    expect(find(self, 'button', '退出')).toBeUndefined();
  });

  it('Merges an app’s helpers on request, in every list, and remembers the choice', async () => {
    const ctx = await context('/monitor', 'cpu-busy');
    await page(ctx);
    const tableRow = (name: string) =>
      [...document.querySelectorAll<HTMLElement>('[data-testid="monitor-processes"] tbody tr[data-pid]')].find(item =>
        item.textContent?.includes(name)
      );
    const viewPicker = () => document.querySelector<HTMLElement>('[data-testid="monitor-process-view"]')!;
    // Default App Grouped mode merges Chrome helpers under Google Chrome (×3).
    expect(tableRow('Google Chrome')?.textContent).toContain('×3');
    expect(tableRow('Google Chrome Helper (Renderer)')).toBeUndefined();

    // Switching to Flat List shows individual helpers and remembers 'process' in localStorage.
    await click(find(viewPicker(), '[role="radio"]', '列表'));
    await vi.waitFor(() => expect(tableRow('Google Chrome Helper (Renderer)')).toBeDefined());
    expect(localStorage.getItem(VIEW_KEY)).toBe('process');

    // Switching back to App Grouped merges Chrome again and remembers 'app'.
    await click(find(viewPicker(), '[role="radio"]', '按应用'));
    await vi.waitFor(() => expect(tableRow('Google Chrome Helper (Renderer)')).toBeUndefined());
    const chrome = tableRow('Google Chrome')!;
    expect(chrome.textContent).toContain('×3');
    await click(chrome);
    // The main process leads the merged entry, so the app can still be quit from the Inspector.
    expect(
      find(document.querySelector<HTMLElement>('[data-testid="monitor-inspector"]')!, 'button', '退出')
    ).toBeDefined();
    expect(localStorage.getItem(VIEW_KEY)).toBe('app');

    // Another window of the app changes the choice back: this one follows.
    localStorage.setItem(VIEW_KEY, 'process');
    window.dispatchEvent(new StorageEvent('storage', { key: VIEW_KEY }));
    await vi.waitFor(() => expect(tableRow('Google Chrome Helper (Renderer)')).toBeDefined());
    expect(tableRow('Google Chrome')?.textContent).not.toContain('×3');
  });

  it('Shows the top network processes in the menu bar popover', async () => {
    const ctx = await context('/tray-monitor?module=network');
    const wrapper = mountWith(TrayMonitorPage, ctx);
    await vi.waitFor(() =>
      expect(useMonitorStore().sample?.processes?.some(entry => entry.netDownBytesPerSec != null)).toBe(true)
    );
    await flushPromises();
    const popover = wrapper.find('[data-testid="monitor-popover"]').element as HTMLElement;
    expect(popover.textContent).toContain('网络流量最多的进程');
    expect(rows(popover).length).toBeGreaterThan(0);
    expect(rows(popover)[0]?.textContent).toContain('Dropbox');
  });

  it('Shows three rows and the accounting in the menu bar popover, in the saved view', async () => {
    localStorage.setItem(VIEW_KEY, 'app');
    const ctx = await context('/tray-monitor?module=cpu', 'cpu-busy');
    const wrapper = mountWith(TrayMonitorPage, ctx);
    await vi.waitFor(() => expect(useMonitorStore().sample?.processes?.length).toBeGreaterThan(0));
    await flushPromises();
    const popover = wrapper.find('[data-testid="monitor-popover"]').element as HTMLElement;
    expect(rows(popover)).toHaveLength(3);
    expect(popover.querySelector('[data-testid="monitor-process-view"] [aria-checked="true"]')?.textContent).toContain(
      '应用'
    );
    expect(popover.querySelector('[data-testid="monitor-cpu-breakdown"]')?.textContent).toContain('已结束的短命进程');
    // Merged: Chrome's helpers are one entry among them, not three.
    expect(popover.textContent).not.toContain('Helper');
  });
});

describe('Monitor store', () => {
  it.each(['resolve', 'reject'] as const)(
    'A delayed settings request that %ss cannot release a newer page subscription',
    async completion => {
      await context();
      const store = useMonitorStore();
      const original = commands.monitorSubscribe;
      let release!: () => void;
      const gate = new Promise<void>(resolve => {
        release = resolve;
      });
      vi.spyOn(commands, 'monitorSubscribe').mockImplementationOnce(async (...args) => {
        const result = await original(...args);
        await gate;
        if (completion === 'reject') throw new Error('delayed settings failure');
        return result;
      });
      const unsubscribe = vi.spyOn(commands, 'monitorUnsubscribe');
      const pending = store.loadAvailable().catch(error => error);
      await flushPromises();
      await store.subscribe('page', ['cpu', 'memory']);
      // A late settings snapshot must not replace the new page's data either.
      store.available = ['cpu', 'memory'];
      release();
      const result = await pending;
      if (completion === 'reject') expect(result).toBeInstanceOf(Error);
      expect(store.views.page).toEqual(['cpu', 'memory']);
      expect(store.available).toEqual(['cpu', 'memory']);
      expect(unsubscribe).not.toHaveBeenCalled();
      await store.unsubscribe('page');
      expect(unsubscribe).toHaveBeenCalledOnce();
    }
  );

  it('Releases the settings-only subscription after loading availability', async () => {
    await context();
    const store = useMonitorStore();
    const unsubscribe = vi.spyOn(commands, 'monitorUnsubscribe');
    await store.loadAvailable();
    expect(store.available.length).toBeGreaterThan(0);
    expect(store.views.page).toBeUndefined();
    expect(unsubscribe).toHaveBeenCalledWith('page');
  });

  it('Releases a failed settings-only subscription so availability can be retried', async () => {
    await context();
    const store = useMonitorStore();
    vi.spyOn(commands, 'monitorSubscribe').mockRejectedValueOnce(new Error('unavailable'));
    await expect(store.loadAvailable()).rejects.toThrow('unavailable');
    expect(store.views.page).toBeUndefined();
    await store.loadAvailable();
    expect(store.available.length).toBeGreaterThan(0);
  });

  it('Keeps the last minute of samples and reuses the shared history', async () => {
    await context();
    const store = useMonitorStore();
    await store.subscribe('popover', ['cpu']);
    expect(store.history).toHaveLength(HISTORY);
    const last = store.history.at(-1)!;
    for (let index = 1; index <= 5; index += 1) store.applySample({ ...last, at: last.at + index } as MonitorSample);
    expect(store.history).toHaveLength(HISTORY);
    expect(store.sample?.at).toBe(last.at + 5);
    expect(store.series(sample => sample.cpu.usage)).toHaveLength(HISTORY);
    // Another outlet subscribing later does not shorten what this window already holds.
    await store.subscribe('detail', ['memory']);
    expect(store.history).toHaveLength(HISTORY);
    await store.unsubscribe('popover');
    await store.unsubscribe('detail');
    expect(store.views).toEqual({});
  });
});

describe('Fan control', () => {
  it.each(['success', 'failure'] as const)(
    'Clears a committed slider draft after %s without interrupting a drag',
    async result => {
      const ctx = await context('/monitor', 'fan-helper-ready');
      const store = useMonitorStore();
      await store.subscribe('detail', ['sensors']);
      await store.unsubscribe('detail');
      await store.setFanMode(null, 'manual');
      await store.setFanSpeed(null, 2400);
      const wrapper = mountWith(FanControl, ctx);
      await flushPromises();
      const gate = deferred<Awaited<ReturnType<typeof commands.fanSetSpeed>>>();
      const speed = vi.spyOn(commands, 'fanSetSpeed').mockImplementationOnce(() => gate.promise);
      const slider = wrapper.find('input[type="range"]');
      const input = slider.element as HTMLInputElement;
      const targetLabel = () => input.previousElementSibling?.querySelector('b')?.textContent;
      input.value = '3000';
      await slider.trigger('input');
      await events.fanChanged.emit({ fans: store.fans!.map(fan => ({ ...fan, targetRpm: 2600 })), reason: 'user' });
      await flushPromises();
      // Live updates cannot steal the thumb while the user is dragging it.
      expect(input.value).toBe('3000');
      expect(targetLabel()).toBe('3,000\u00a0rpm');
      expect(speed).not.toHaveBeenCalled();
      await slider.trigger('change');
      expect(speed).toHaveBeenCalledWith(null, 3000);
      expect(input.disabled).toBe(true);
      if (result === 'success') {
        // The helper confirms the request's clamped target; the draft gives way to that confirmed value.
        gate.resolve({ status: 'ok', data: store.fans!.map(fan => ({ ...fan, targetRpm: 3000 })) });
      } else gate.reject(new Error('fan write failed'));
      await flushPromises();
      expect(input.disabled).toBe(false);
      expect(input.value).toBe(result === 'success' ? '3000' : '2600');
      expect(targetLabel()).toBe(result === 'success' ? '3,000\u00a0rpm' : '2,600\u00a0rpm');
      if (result === 'failure') expect(toasts().at(-1)?.tone).toBe('danger');
      await events.fanChanged.emit({ fans: store.fans!.map(fan => ({ ...fan, targetRpm: 4200 })), reason: 'user' });
      await flushPromises();
      expect(input.value).toBe('4200');
      await click(find(wrapper.element, 'button', '全速'));
      expect(store.fans?.map(fan => fan.targetRpm)).toEqual([5800, 5800]);
      expect(input.value).toBe('5800');
      expect(targetLabel()).toBe('5,800\u00a0rpm');
    }
  );

  it('Rejects a speed reply that still describes automatic fans instead of showing its previous state', async () => {
    await context('/monitor', 'fan-helper-ready');
    const store = useMonitorStore();
    await store.subscribe('detail', ['sensors']);
    await store.unsubscribe('detail');
    await store.setFanMode(null, 'manual');
    const stale = store.fans!.map(fan => ({ ...fan, mode: 'auto' as const, targetRpm: null }));
    vi.spyOn(commands, 'fanSetSpeed').mockResolvedValueOnce({ status: 'ok', data: stale });
    await expect(store.setFanSpeed(null, 3000)).rejects.toMatchObject({ code: 'E_FAN_WRITE_FAILED' });
    // The confirmed manual state stays on screen; the stale reply never reaches the UI.
    expect(store.fans?.every(fan => fan.mode === 'manual')).toBe(true);
  });

  it('Rejects a speed reply that still shows the previous target when the fans are already manual', async () => {
    await context('/monitor', 'fan-helper-ready');
    const store = useMonitorStore();
    await store.subscribe('detail', ['sensors']);
    await store.unsubscribe('detail');
    await store.setFanMode(null, 'manual');
    await store.setFanSpeed(null, 2400);
    // An older helper reports the write with the manual reading from before it, so only the target tells them apart.
    const stale = store.fans!.map(fan => ({ ...fan, mode: 'manual' as const, targetRpm: 2400 }));
    vi.spyOn(commands, 'fanSetSpeed').mockResolvedValueOnce({ status: 'ok', data: stale });
    await expect(store.setFanSpeed(null, 3000)).rejects.toMatchObject({ code: 'E_FAN_WRITE_FAILED' });
    expect(store.fans?.map(fan => fan.targetRpm)).toEqual([2400, 2400]);
  });

  it('Rejects a restore reply that leaves a saved fan automatic', async () => {
    await context('/monitor', 'fan-helper-ready');
    await useSettingsStore().update('fanLastManual', { 0: 2400, 1: 2600 });
    const store = useMonitorStore();
    await store.subscribe('detail', ['sensors']);
    await store.unsubscribe('detail');
    const stale = store.fans!.map(fan => ({ ...fan, mode: 'auto' as const, targetRpm: null }));
    vi.spyOn(commands, 'fanRestoreLast').mockResolvedValueOnce({ status: 'ok', data: stale });
    await expect(store.restoreLastFans()).rejects.toMatchObject({ code: 'E_FAN_WRITE_FAILED' });
    expect(store.fans?.every(fan => fan.mode === 'auto')).toBe(true);
  });

  it('Rejects a restore reply that shows the speed from before the restore', async () => {
    await context('/monitor', 'fan-helper-ready');
    await useSettingsStore().update('fanLastManual', { 0: 2400, 1: 2600 });
    const store = useMonitorStore();
    await store.subscribe('detail', ['sensors']);
    await store.unsubscribe('detail');
    const stale = store.fans!.map(fan => ({ ...fan, mode: 'manual' as const, targetRpm: 2000 }));
    vi.spyOn(commands, 'fanRestoreLast').mockResolvedValueOnce({ status: 'ok', data: stale });
    await expect(store.restoreLastFans()).rejects.toMatchObject({ code: 'E_FAN_WRITE_FAILED' });
    expect(store.fans?.every(fan => fan.mode === 'auto')).toBe(true);
  });

  it.each([
    { mode: 'manual', label: '手动', previous: '自动', success: '风扇已切到手动' },
    { mode: 'auto', label: '自动', previous: '手动', success: '风扇已交还系统控制' }
  ] as const)(
    'Shows the pending $mode selection immediately and only reports success after confirmation',
    async ({ mode, label, previous, success }) => {
      const { pinia, router } = await context('/monitor', 'fan-helper-ready');
      const store = useMonitorStore();
      await store.subscribe('detail', ['sensors']);
      await store.unsubscribe('detail');
      if (mode === 'auto') await store.setFanMode(null, 'manual');
      const wrapper = mount(FanControl, {
        props: { compact: true },
        global: { plugins: [pinia, router, i18n] },
        attachTo: document.body
      });
      await flushPromises();
      const gate = deferred<Awaited<ReturnType<typeof commands.fanSetMode>>>();
      const command = vi.spyOn(commands, 'fanSetMode').mockImplementationOnce(() => gate.promise);
      const selected = () => wrapper.get('[role="radio"][aria-checked="true"]').text();
      const notice = () => wrapper.find('[data-testid="fan-notice"]');
      expect(selected()).toBe(previous);

      const next = find(wrapper.element, '[role="radio"]', label)!;
      next.click();
      next.click();
      await nextTick();
      expect(command).toHaveBeenCalledTimes(1);
      expect(wrapper.attributes('aria-busy')).toBe('true');
      expect(wrapper.find('[role="radiogroup"]').attributes('inert')).toBeDefined();
      expect(selected()).toBe(label);
      expect(notice().exists()).toBe(false);
      expect(wrapper.find('input[type="range"]').exists()).toBe(false);

      // An older helper can return an OK reply that still describes the previous mode.
      gate.resolve({ status: 'ok', data: store.fans! });
      await flushPromises();
      expect(wrapper.attributes('aria-busy')).toBe('false');
      expect(selected()).toBe(previous);
      expect(notice().text()).toBe('没能改变风扇设置');

      await click(next);
      expect(command).toHaveBeenCalledTimes(2);
      expect(selected()).toBe(label);
      expect(notice().text()).toBe(success);
      expect(wrapper.find('input[type="range"]').exists()).toBe(mode === 'manual');
    }
  );

  it('Shares pending helper probes and ignores a stale not-installed result after installation', async () => {
    await context();
    const store = useMonitorStore();
    let resolve!: (value: Awaited<ReturnType<typeof commands.fanHelperStatus>>) => void;
    const status = vi.spyOn(commands, 'fanHelperStatus').mockImplementationOnce(
      () =>
        new Promise(done => {
          resolve = done;
        })
    );
    const first = store.loadHelper();
    const second = store.loadHelper();
    expect(status).toHaveBeenCalledTimes(1);
    await store.installHelper();
    expect(store.helper?.status).toBe('requires_approval');
    resolve({ status: 'ok', data: { status: 'not_installed', support: 'unverified', manualAllowed: true } });
    await Promise.all([first, second]);
    expect(store.helper?.status).toBe('requires_approval');
    await store.loadHelper();
    expect(status).toHaveBeenCalledTimes(2);
  });

  it('Waits for installation during polling and preserves a queued uninstall from another view', async () => {
    await context();
    const store = useMonitorStore();
    let resolve!: (value: Awaited<ReturnType<typeof commands.fanHelperInstall>>) => void;
    vi.spyOn(commands, 'fanHelperInstall').mockImplementationOnce(
      () =>
        new Promise(done => {
          resolve = done;
        })
    );
    const status = vi.spyOn(commands, 'fanHelperStatus');
    const uninstall = vi.spyOn(commands, 'fanHelperUninstall');
    const installation = store.installHelper();
    const probe = store.loadHelper();
    const removal = store.uninstallHelper();
    expect(status).not.toHaveBeenCalled();
    expect(uninstall).not.toHaveBeenCalled();
    resolve({ status: 'ok', data: { status: 'requires_approval', support: 'unverified', manualAllowed: true } });
    await Promise.all([installation, probe, removal]);
    expect(uninstall).toHaveBeenCalledTimes(1);
    expect(store.helper?.status).toBe('not_installed');
  });

  it.each(['not_installed', 'error'] as const)('Automatically recovers a transient %s after an update', async state => {
    const ctx = await context('/monitor', 'fan-helper-ready');
    const store = useMonitorStore();
    store.helper = { status: state, support: 'unverified', manualAllowed: true };
    const status = vi.spyOn(commands, 'fanHelperStatus');
    vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
    const Probe = defineComponent({
      setup() {
        useHelperApproval(10);
        return () => null;
      }
    });
    mountWith(Probe, ctx);
    await vi.waitFor(() => expect(store.helper?.status).toBe('enabled'));
    const calls = status.mock.calls.length;
    await new Promise(resolve => setTimeout(resolve, 40));
    expect(status.mock.calls.length).toBe(calls);
  });

  it('Shows loading instead of not installed before the first helper status arrives', async () => {
    const ctx = await context('/settings/monitor', 'fan-helper-ready');
    const store = useMonitorStore();
    await store.loadAvailable();
    let resolve!: (value: Awaited<ReturnType<typeof commands.fanHelperStatus>>) => void;
    vi.spyOn(commands, 'fanHelperStatus').mockImplementationOnce(
      () =>
        new Promise(done => {
          resolve = done;
        })
    );
    const wrapper = mountWith(MonitorSettings, ctx);
    await flushPromises();
    expect(wrapper.text()).toContain('正在加载');
    expect(wrapper.text()).not.toContain('未安装');
    resolve({ status: 'ok', data: { status: 'enabled', support: 'unverified', manualAllowed: true } });
    await flushPromises();
    expect(store.helper?.status).toBe('enabled');
  });

  it('Offers the helper right away, waits for approval, then switches to manual; Automatic hands fans back', async () => {
    const ctx = await context('/monitor?detail=sensors');
    await page(ctx);
    const store = useMonitorStore();
    await vi.waitFor(() => expect(store.helper?.status).toBe('not_installed'));
    // Every known chip is unverified, which no longer hides the helper: the offer is there without a click.
    expect(store.helper).toMatchObject({ support: 'unverified', manualAllowed: true });
    expect(fanControl()?.textContent).toContain('手动控制风扇要先装一个辅助程序');
    // The switch appears once the helper answers.
    expect(fanControl()?.querySelector('[role="radiogroup"]')).toBeNull();
    // Fans sit in the sensors detail, before the temperatures; both share one range, so it is listed once.
    const detail = document.querySelector<HTMLElement>('[data-testid="monitor-detail"]')!;
    const fansSection = detail.querySelector<HTMLElement>('[data-testid="monitor-fans"]')!;
    expect([...fansSection.querySelectorAll('dt')].map(node => node.textContent)).toEqual(['转速范围']);
    const headings = [...detail.querySelectorAll('h3')].map(node => node.textContent?.trim());
    expect(headings.indexOf('风扇')).toBeGreaterThan(-1);
    expect(headings.indexOf('风扇')).toBeLessThan(headings.indexOf('温度'));

    await click(find(fanControl()!, 'button', '安装辅助程序'));
    expect(fanControl()?.textContent).toContain('还差一步');
    expect(store.fans?.every(fan => fan.mode === 'auto')).toBe(true);
    // macOS asks for the approval in Login Items & Extensions; the button opens that pane.
    const approval = vi.spyOn(commands, 'fanHelperOpenApproval');
    await click(find(fanControl()!, 'button', '打开系统设置'));
    expect(approval).toHaveBeenCalledTimes(1);
    await click(find(fanControl()!, 'button', '我已允许'));
    await vi.waitFor(() => expect(store.helper?.status).toBe('enabled'));
    expect(toastTitles()).toContain('风扇辅助程序已就绪');
    // Ready is not manual: the user still chooses.
    expect(store.fans?.every(fan => fan.mode === 'auto')).toBe(true);
    await click(find(fanControl()!, '[role="radio"]', '手动'));
    await vi.waitFor(() => expect(store.fans?.every(fan => fan.mode === 'manual')).toBe(true));
    expect(toastTitles()).toContain('风扇已切到手动');

    // Synced by default: one slider for all fans; unsynced, each fan gets its own named slider.
    const sliders = () => [...fanControl()!.querySelectorAll<HTMLInputElement>('input[type="range"]')];
    expect(sliders().map(slider => slider.getAttribute('aria-label'))).toEqual(['所有风扇']);
    const all = sliders()[0]!;
    all.value = '3000';
    all.dispatchEvent(new Event('input'));
    all.dispatchEvent(new Event('change'));
    await vi.waitFor(() => expect(store.fans?.map(fan => fan.targetRpm)).toEqual([3000, 3000]));
    await vi.waitFor(() => expect(useSettingsStore().value?.fanLastManual).toEqual({ 0: 3000, 1: 3000 }));
    await click(fanControl()!.querySelector<HTMLElement>('[aria-label="同步所有风扇"]')!);
    expect(sliders().map(slider => slider.getAttribute('aria-label'))).toEqual(['左侧风扇', '右侧风扇']);

    await click(find(fanControl()!, 'button', '全速'));
    await vi.waitFor(() => expect(store.fans?.map(fan => fan.targetRpm)).toEqual([5800, 5800]));
    expect(toastTitles()).toContain('风扇已拉到全速');

    await click(find(fanControl()!, 'button', '恢复自动'));
    await vi.waitFor(() => expect(store.fans?.every(fan => fan.mode === 'auto')).toBe(true));
    expect(toastTitles()).toContain('风扇已交还系统控制');
    // Only hand-backs caused by something else get a notice, not the user's own switch.
    expect(toastTitles()).not.toContain('风扇已回到自动');
  });

  it('Keeps a finished mode switch when a sample captured before it arrives late', async () => {
    const ctx = await context('/monitor', 'fan-helper-ready');
    const store = useMonitorStore();
    await store.subscribe('detail', ['sensors']);
    await store.unsubscribe('detail');
    let clock = Date.now() + 1000;
    vi.spyOn(Date, 'now').mockImplementation(() => clock);
    const manual = (store.sample?.fans ?? []).map(fan => ({
      ...fan,
      mode: 'manual' as const,
      targetRpm: fan.rpm
    }));
    // The window's last reading before the click is still manual.
    store.applySample({ ...store.sample!, at: clock, fans: manual });
    const wrapper = mountWith(FanControl, ctx);
    await flushPromises();
    expect(wrapper.find('input[type="range"]').exists()).toBe(true);

    clock += 1000;
    await store.setFanMode(null, 'auto');
    await flushPromises();
    expect(wrapper.find('[role="radio"][aria-checked="true"]').text()).toBe('自动');
    expect(wrapper.find('input[type="range"]').exists()).toBe(false);

    // A sample published before the switch can reach the window after the command's reply.
    store.applySample({ ...store.sample!, at: clock - 500, fans: manual });
    await flushPromises();
    expect(wrapper.find('[role="radio"][aria-checked="true"]').text()).toBe('自动');
    expect(wrapper.find('input[type="range"]').exists()).toBe(false);

    // A reading taken after the switch still takes over.
    store.applySample({ ...store.sample!, at: clock + 1000, fans: manual });
    await flushPromises();
    expect(wrapper.find('input[type="range"]').exists()).toBe(true);
  });

  it('Rechecks the helper when a write reports it is no longer enabled', async () => {
    const ctx = await context('/monitor', 'fan-helper-ready');
    const store = useMonitorStore();
    await store.subscribe('detail', ['sensors']);
    await store.unsubscribe('detail');
    const wrapper = mountWith(FanControl, ctx);
    await vi.waitFor(() => expect(store.helper?.status).toBe('enabled'));
    await flushPromises();
    expect(wrapper.find('[role="radio"]').exists()).toBe(true);

    vi.spyOn(commands, 'fanSetMode').mockResolvedValueOnce({
      status: 'error',
      error: { code: 'E_FAN_HELPER_NOT_ENABLED', message: 'helper', detail: null }
    });
    const status = vi.spyOn(commands, 'fanHelperStatus').mockResolvedValue({
      status: 'ok',
      data: { status: 'not_installed', support: 'unverified', manualAllowed: true }
    });

    await click(find(wrapper.element, '[role="radio"]', '手动'));

    // The failed write re-reads the helper, so the stale segmented control gives way to the install offer.
    await vi.waitFor(() => expect(status).toHaveBeenCalled());
    await vi.waitFor(() => expect(wrapper.find('[data-testid="fan-helper-offer"]').exists()).toBe(true));
    expect(toasts()[0]?.description).toContain('风扇辅助程序还没有安装或允许');
  });

  it('Restores the last manual speed after a relaunch', async () => {
    const ctx = await context('/monitor?detail=sensors', 'fan-helper-ready');
    await useSettingsStore().update('fanLastManual', { 0: 2400, 1: 2600 });
    await page(ctx);
    const store = useMonitorStore();
    await vi.waitFor(() => expect(store.helper?.status).toBe('enabled'));
    expect(store.fans?.every(fan => fan.mode === 'auto')).toBe(true);
    await click(find(fanControl()!, 'button', '恢复上次的手动转速'));
    await vi.waitFor(() => expect(store.fans?.map(fan => fan.targetRpm)).toEqual([2400, 2600]));
  });

  it('Allows manual control while the Mac is hot, so the fans can be turned up', async () => {
    const ctx = await context('/monitor?detail=sensors', 'fan-helper-ready,hot');
    await page(ctx);
    const store = useMonitorStore();
    await vi.waitFor(() => expect(store.helper?.status).toBe('enabled'));
    await click(find(fanControl()!, '[role="radio"]', '手动'));
    await vi.waitFor(() => expect(store.fans?.every(fan => fan.mode === 'manual')).toBe(true));
    expect(toasts().some(toast => toast.tone === 'danger')).toBe(false);
    await click(find(fanControl()!, 'button', '全速'));
    await vi.waitFor(() => expect(store.fans?.map(fan => fan.targetRpm)).toEqual([5800, 5800]));
  });

  it('Unknown chips only show fan speeds and never offer the helper', async () => {
    const ctx = await context('/monitor?detail=sensors', 'fan-unsupported');
    await page(ctx);
    await vi.waitFor(() => expect(fanControl()?.textContent).toContain('这台 Mac 的芯片暂不支持风扇控制'));
    expect(fanControl()?.querySelector('[role="radiogroup"]')).toBeNull();
    // Nothing can be switched, so there is no hand-back promise to make either.
    expect(fanControl()?.textContent).not.toContain('没有「关闭风扇」');
    const detail = document.querySelector<HTMLElement>('[data-testid="monitor-detail"]')!;
    expect(detail.querySelectorAll('[data-testid="monitor-fan"]')).toHaveLength(2);

    const settings = mountWith(MonitorSettings, ctx);
    await vi.waitFor(() => expect(settings.text()).toContain('这台 Mac 的芯片暂不支持风扇控制'));
    expect(settings.findAll('button').some(button => button.text() === '安装')).toBe(false);
  });

  it('A development build says why it cannot install the helper', async () => {
    const ctx = await context('/monitor?detail=sensors', 'fan-unsigned');
    await page(ctx);
    const store = useMonitorStore();
    await vi.waitFor(() => expect(store.helper?.status).toBe('not_installed'));
    await click(find(fanControl()!, 'button', '安装辅助程序'));
    await vi.waitFor(() =>
      expect(toasts().at(-1)).toMatchObject({
        tone: 'danger',
        description: '这份 OpenNavo 没有正式签名（比如开发版），装不了风扇辅助程序。请用正式安装包'
      })
    );
    expect(store.helper?.status).toBe('not_installed');
  });

  it('A helper that stopped answering is offered again as a reinstall, here and in Settings', async () => {
    const ctx = await context('/monitor?detail=sensors', 'fan-helper-broken');
    await page(ctx);
    const store = useMonitorStore();
    await vi.waitFor(() => expect(fanControl()?.textContent).toContain('风扇辅助程序没有响应'));
    const settings = mountWith(MonitorSettings, ctx);
    await vi.waitFor(() => expect(settings.findAll('button').some(button => button.text() === '重新安装')).toBe(true));
    const uninstall = vi.spyOn(commands, 'fanHelperUninstall');
    await click(find(fanControl()!, 'button', '重新安装辅助程序'));
    expect(uninstall).toHaveBeenCalledTimes(1);
    await vi.waitFor(() => expect(store.helper?.status).toBe('requires_approval'));
    expect(fanControl()?.textContent).toContain('还差一步');
  });

  it('Refreshes helper status in Settings when a reinstall fails after uninstall', async () => {
    const ctx = await context('/settings/monitor', 'fan-helper-broken');
    const store = useMonitorStore();
    await store.loadAvailable();
    const settings = mountWith(MonitorSettings, ctx);
    await vi.waitFor(() => expect(store.helper?.status).toBe('error'));
    await vi.waitFor(() => expect(settings.findAll('button').some(button => button.text() === '重新安装')).toBe(true));

    vi.spyOn(commands, 'fanHelperInstall').mockResolvedValueOnce({
      status: 'error',
      error: { code: 'E_FAN_HELPER_UNAVAILABLE', message: 'register', detail: null }
    });

    await click(find(settings.element, 'button', '重新安装'));
    await vi.waitFor(() => expect(store.helper?.status).toBe('not_installed'));
    expect(toasts().at(-1)).toMatchObject({
      tone: 'danger',
      title: '操作没有完成',
      description: '连不上风扇辅助程序，请稍后再试'
    });
  });

  it('Runs a queued helper mutation even if the previous mutation failed', async () => {
    await context();
    const store = useMonitorStore();
    const order: string[] = [];
    let resolveFirst!: (value: Awaited<ReturnType<typeof commands.fanHelperInstall>>) => void;
    const install = vi
      .spyOn(commands, 'fanHelperInstall')
      .mockImplementationOnce(
        () =>
          new Promise(done => {
            order.push('install1');
            resolveFirst = done;
          })
      )
      .mockImplementationOnce(async () => {
        order.push('install3');
        return { status: 'ok', data: { status: 'requires_approval', support: 'unverified', manualAllowed: true } };
      });
    const uninstall = vi.spyOn(commands, 'fanHelperUninstall').mockImplementationOnce(async () => {
      order.push('uninstall2');
      return { status: 'ok', data: null };
    });
    const status = vi.spyOn(commands, 'fanHelperStatus').mockImplementationOnce(async () => {
      order.push('status2');
      return { status: 'ok', data: { status: 'not_installed', support: 'unverified', manualAllowed: true } };
    });

    const failedInstall = store.installHelper();
    const queuedUninstall = store.uninstallHelper();
    let followUpProbe: ReturnType<typeof store.loadHelper> | null = null;
    let followUpInstall: ReturnType<typeof store.installHelper> | null = null;
    const observedFailure = failedInstall.catch(() => {
      // Runs on the immediate rejection microtask: helperMutation must still point at queuedUninstall.
      followUpProbe = store.loadHelper();
      followUpInstall = store.installHelper();
      return 'failed';
    });

    resolveFirst({
      status: 'error',
      error: { code: 'E_FAN_HELPER_UNAVAILABLE', message: 'register', detail: null }
    });

    expect(await observedFailure).toBe('failed');
    await Promise.all([queuedUninstall, followUpProbe, followUpInstall]);
    expect(uninstall).toHaveBeenCalledTimes(1);
    expect(status).toHaveBeenCalledTimes(1);
    expect(install).toHaveBeenCalledTimes(2);
    expect(order).toEqual(['install1', 'uninstall2', 'status2', 'install3']);
    expect(store.helper?.status).toBe('requires_approval');
  });

  it('Notices the approval from System Settings without another click, only while visible', async () => {
    const ctx = await context('/monitor', 'fan-helper-broken');
    const store = useMonitorStore();
    await store.reinstallHelper();
    expect(store.helper?.status).toBe('requires_approval');
    const status = vi.spyOn(commands, 'fanHelperStatus');
    const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden');
    const Probe = defineComponent({
      setup() {
        useHelperApproval(10);
        return () => null;
      }
    });
    mountWith(Probe, ctx);
    await new Promise(resolve => setTimeout(resolve, 60));
    expect(status).not.toHaveBeenCalled();
    visibility.mockReturnValue('visible');
    await vi.waitFor(() => expect(store.helper?.status).toBe('enabled'));
    const calls = status.mock.calls.length;
    await new Promise(resolve => setTimeout(resolve, 60));
    // Once allowed, it stops asking.
    expect(status.mock.calls.length).toBe(calls);
  });

  it('Announces fans that Rust changed on its own, not the user’s own changes', async () => {
    const ctx = await context();
    // The menu bar introduction is independent of fan-change notifications.
    await useSettingsStore().update('monitorMenuBarIntro', true);
    mountWith(MonitorNotifier, ctx);
    const store = useMonitorStore();
    const fans: FanState[] = [
      { id: 0, name: 'Left', rpm: 5800, minRpm: 1200, maxRpm: 5800, targetRpm: 5800, mode: 'manual' }
    ];
    store.applyFanChange({ fans, reason: 'user' });
    await flushPromises();
    expect(toasts()).toHaveLength(0);
    // Too hot for long: manual fans went to full speed and stayed manual.
    store.applyFanChange({ fans, reason: 'overheat' });
    await flushPromises();
    expect(toasts()).toMatchObject([
      { tone: 'warning', title: '风扇已拉到全速', description: '温度持续 10 秒达到 95 °C' }
    ]);
    // The pushed state wins until the next sample arrives.
    expect(store.fans).toEqual(fans);
    const auto: FanState[] = [{ ...fans[0]!, targetRpm: null, mode: 'auto' }];
    store.applyFanChange({ fans: auto, reason: 'heartbeat_lost' });
    await flushPromises();
    expect(toasts().at(-1)).toMatchObject({ tone: 'info', title: '风扇已回到自动', description: 'OpenNavo 没有响应' });
    // Repeated notices with the same reason replace in place instead of stacking.
    store.applyFanChange({ fans: auto, reason: 'write_failed' });
    await flushPromises();
    store.applyFanChange({ fans: auto, reason: 'write_failed' });
    await flushPromises();
    expect(toasts().filter(toast => toast.description === '写入风扇设置失败')).toHaveLength(1);
    // When fans are still manual after a failed reset, never claim they returned to automatic.
    useToasts().clear();
    store.applyFanChange({ fans, reason: 'sleep' });
    await flushPromises();
    expect(toasts()).toHaveLength(0);
    store.applyFanChange({ fans, reason: 'write_failed' });
    await flushPromises();
    expect(toasts()).toMatchObject([{ tone: 'warning', title: '写入风扇设置失败', description: undefined }]);
    // Partial overheat boost (one fan boosted, another stuck low) must not claim all fans went full speed.
    useToasts().clear();
    const partialOverheat: FanState[] = [
      { id: 0, name: 'Left', rpm: 2000, minRpm: 1200, maxRpm: 6000, targetRpm: 2000, mode: 'manual' },
      { id: 1, name: 'Right', rpm: 6000, minRpm: 1200, maxRpm: 6000, targetRpm: 6000, mode: 'manual' }
    ];
    store.applyFanChange({ fans: partialOverheat, reason: 'overheat' });
    await flushPromises();
    expect(toasts()).toMatchObject([
      { tone: 'warning', title: '写入风扇设置失败', description: '温度持续 10 秒达到 95 °C' }
    ]);
  });
});

describe('Names', () => {
  it('Localizes fan positions and known sensor zones; unknown names pass through', async () => {
    await context();
    let names!: ReturnType<typeof useMonitorNames>;
    mount(
      defineComponent({
        setup() {
          names = useMonitorNames();
          return () => null;
        }
      }),
      { global: { plugins: [i18n] } }
    );
    const fan = (id: number, name: string): FanState => ({
      id,
      name,
      rpm: 1300,
      minRpm: 1200,
      maxRpm: 5800,
      targetRpm: null,
      mode: 'auto'
    });
    expect(names.fan(fan(0, 'Left'), 1)).toBe('风扇');
    expect(names.fan(fan(0, 'Left side'), 2)).toBe('左侧风扇');
    expect(names.fan(fan(1, 'Right'), 2)).toBe('右侧风扇');
    expect(names.fan(fan(2, 'Exhaust'), 3)).toBe('风扇 3');
    const sensor = (name: string): SensorReading => ({ key: 'T', name, group: 'cpu', celsius: 50 });
    expect(names.sensor(sensor('CPU performance cores'))).toBe('CPU 性能核心');
    expect(names.sensor(sensor('battery'))).toBe('电池');
    expect(names.sensor(sensor('Airflow left'))).toBe('Airflow left');
  });
});

describe('Menu bar', () => {
  it('Introduces the menu bar once, after onboarding, only for items Rust created', async () => {
    const ctx = await context();
    const settings = useSettingsStore();
    await settings.update('onboardingCompleted', true);
    mountWith(MonitorNotifier, ctx);
    await vi.waitFor(() => expect(toastTitles()).toEqual(['电脑监控已经放到菜单栏']));
    await vi.waitFor(() => expect(settings.value?.monitorMenuBarIntro).toBe(true));
    expect(toasts()[0]?.actionLabel).toBe('查看');
    useToasts().runAction(toasts()[0]!.id);
    await vi.waitFor(() => expect(ctx.router.currentRoute.value.path).toBe('/monitor'));

    mountWith(MonitorNotifier, ctx);
    await flushPromises();
    expect(toasts()).toHaveLength(0);
  });

  it('Announces successful resident registration once and opens its settings', async () => {
    const ctx = await context();
    const settings = useSettingsStore();
    await settings.update('onboardingCompleted', true);
    await settings.update('monitorResidentIntro', false);
    const wrapper = mountWith(MonitorNotifier, ctx);
    await vi.waitFor(() => expect(toastTitles()).toEqual(['OpenNavo Monitor 已常驻菜单栏']));
    expect(toasts()[0]?.description).toContain('登录项与扩展');
    expect(toasts()[0]?.description).toContain('OpenNavo');
    expect(toasts()[0]?.actionLabel).toBe('打开电脑监控设置');
    expect(toasts()[0]?.dismissLabel).toBeUndefined();
    await vi.waitFor(() => expect(settings.value?.monitorResidentIntro).toBe(true));
    useToasts().runAction(toasts()[0]!.id);
    await vi.waitFor(() => expect(ctx.router.currentRoute.value.path).toBe('/settings/monitor'));

    wrapper.unmount();
    useToasts().clear();
    mountWith(MonitorNotifier, ctx);
    await flushPromises();
    expect(toasts()).toHaveLength(0);
  });

  it('Leaves the resident notice unread until the main window is visible', async () => {
    const ctx = await context();
    const settings = useSettingsStore();
    await settings.update('onboardingCompleted', true);
    await settings.update('monitorResidentIntro', false);
    const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden');
    mountWith(MonitorNotifier, ctx);
    await flushPromises();
    expect(toasts()).toHaveLength(0);
    expect(settings.value?.monitorResidentIntro).toBe(false);
    visibility.mockReturnValue('visible');
    window.dispatchEvent(new Event('focus'));
    await vi.waitFor(() => expect(toastTitles()).toEqual(['OpenNavo Monitor 已常驻菜单栏']));
    expect(settings.value?.monitorResidentIntro).toBe(true);
  });

  it('Shows the resident switch state and stops it from System Monitor settings', async () => {
    const ctx = await context('/settings/monitor');
    const wrapper = mountWith(MonitorSettings, ctx);
    const settings = useSettingsStore();
    await vi.waitFor(() => expect(wrapper.text()).toContain('运行中'));
    const toggle = wrapper.find('[aria-labelledby="monitor-setting-resident"]');
    expect(toggle.attributes('aria-checked')).toBe('true');
    await toggle.trigger('click');
    await vi.waitFor(() => expect(settings.value?.monitorResident).toBe(false));
    await vi.waitFor(() => expect(wrapper.text()).toContain('已停止'));
    expect(toggle.attributes('aria-checked')).toBe('false');
  });

  it('Shows a disabled login item as needing permission and retries registration', async () => {
    const ctx = await context('/settings/monitor');
    const status = {
      enabled: true,
      registered: false,
      active: true,
      noticePending: false,
      monitorName: 'OpenNavo Monitor',
      loginItemsPaneNew: true,
      canRegister: true
    };
    vi.spyOn(commands, 'monitorResidentStatus').mockResolvedValue({ status: 'ok', data: status });
    const register = vi.spyOn(commands, 'monitorResidentRegister').mockResolvedValue({
      status: 'ok',
      data: { ...status, registered: true }
    });
    const wrapper = mountWith(MonitorSettings, ctx);
    await vi.waitFor(() => expect(wrapper.text()).toContain('需要允许'));
    await click(find(wrapper.element, 'button', '登录时启动'));
    expect(register).toHaveBeenCalledOnce();
    await vi.waitFor(() => expect(wrapper.text()).toContain('运行中'));
  });

  it('The shared popover shows the clicked item and samples only while visible', async () => {
    const ctx = await context('/discover', 'fan-helper-ready');
    ctx.router.addRoute({
      path: '/tray-monitor',
      name: 'tray-monitor',
      component: stub('popover'),
      meta: { bare: true }
    });
    await ctx.router.push('/tray-monitor?module=memory');
    const store = useMonitorStore();
    const wrapper = mountWith(TrayMonitorPage, ctx);
    await vi.waitFor(() => expect(store.views.popover).toEqual(['memory']));
    await flushPromises();
    expect(wrapper.find('[data-testid="monitor-popover"]').text()).toContain('内存');

    // Rust reuses one window for every item and says which one was clicked.
    await events.monitorPopover.emit({ modules: ['cpu'], selected: 'cpu', combined: false });
    await vi.waitFor(() => expect(store.views.popover).toEqual(['cpu']));
    const open = vi.spyOn(commands, 'monitorOpenInMain');
    await click(find(document.body, 'button', '在 OpenNavo 中查看'));
    expect(open).toHaveBeenCalledWith('detail', 'cpu');
    await click(document.querySelector<HTMLElement>('button[aria-label="菜单栏设置"]')!);
    expect(open).toHaveBeenCalledWith('settings', null);

    const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden');
    document.dispatchEvent(new Event('visibilitychange'));
    await flushPromises();
    expect(store.views.popover).toBeUndefined();
    visibility.mockReturnValue('visible');
    document.dispatchEvent(new Event('visibilitychange'));
    await vi.waitFor(() => expect(store.views.popover).toEqual(['cpu']));

    // Like Stats, the sensors item opens temperatures and fans together, so Rust samples both.
    const subscribe = vi.spyOn(commands, 'monitorSubscribe');
    await events.monitorPopover.emit({ modules: ['sensors'], selected: 'sensors', combined: false });
    await vi.waitFor(() => expect(store.views.popover).toEqual(['sensors']));
    expect(subscribe).toHaveBeenLastCalledWith('popover', ['sensors', 'fans']);
    await flushPromises();
    const popover = wrapper.find('[data-testid="monitor-popover"]');
    expect(popover.text()).toContain('传感器');
    expect(popover.findAll('[data-testid="monitor-fan"]')).toHaveLength(2);
    expect(popover.text()).toContain('转速范围');
    expect(popover.findAll('[data-testid="monitor-fan"]').every(fan => fan.element.textContent?.includes('自动'))).toBe(
      true
    );
    // The popover controls the fans in place: switching modes must not send the user to the main window.
    const control = popover.find('[data-testid="fan-control"]');
    expect(control.exists()).toBe(true);
    await vi.waitFor(() => expect(store.helper?.status).toBe('enabled'));
    const jumps = open.mock.calls.length;
    await click(find(control.element, '[role="radio"]', '手动'));
    await vi.waitFor(() => expect(store.fans?.every(fan => fan.mode === 'manual')).toBe(true));
    expect(control.find('input[type="range"]').exists()).toBe(true);
    expect(control.find('[data-testid="fan-notice"]').text()).toContain('风扇已切到手动');
    expect(open).toHaveBeenCalledTimes(jumps);
    const slider = control.find<HTMLInputElement>('input[type="range"]');
    slider.element.value = '3000';
    await slider.trigger('input');
    await slider.trigger('change');
    await vi.waitFor(() => expect(store.fans?.every(fan => fan.targetRpm === 3000)).toBe(true));
    await vi.waitFor(() => expect(slider.element.disabled).toBe(false));
    expect(open).toHaveBeenCalledTimes(jumps);
    await click(find(control.element, '[role="radio"]', '自动'));
    await vi.waitFor(() => expect(store.fans?.every(fan => fan.mode === 'auto')).toBe(true));
    expect(control.find('input[type="range"]').exists()).toBe(false);
    expect(control.find('[data-testid="fan-notice"]').text()).toContain('风扇已交还系统控制');
    expect(open).toHaveBeenCalledTimes(jumps);
    // The popover has no toast region; results stay inside the compact control.
    expect(toasts()).toHaveLength(0);

    // Combined mode keeps one item and lets the shared panel switch between every enabled metric.
    await events.monitorPopover.emit({ modules: ['cpu', 'memory'], selected: 'memory', combined: true });
    await vi.waitFor(() => expect(store.views.popover).toEqual(['memory']));
    await flushPromises();
    expect(wrapper.findAll('[data-testid="monitor-popover-tab"]')).toHaveLength(2);
    expect(wrapper.find('[data-testid="monitor-popover"]').text()).toContain('内存');
    await click(wrapper.findAll('[data-testid="monitor-popover-tab"]')[0]!.element as HTMLElement);
    await vi.waitFor(() => expect(store.views.popover).toEqual(['cpu']));
    expect(wrapper.find('[data-testid="monitor-popover"]').text()).toContain('CPU');
  });

  it('Rechecks the fan helper when the shared sensor popover is opened again', async () => {
    const ctx = await context('/discover', 'fan-helper-ready');
    ctx.router.addRoute({
      path: '/tray-monitor',
      name: 'tray-monitor',
      component: stub('popover'),
      meta: { bare: true }
    });
    await ctx.router.push('/tray-monitor?module=sensors');
    const wrapper = mountWith(TrayMonitorPage, ctx);
    const store = useMonitorStore();
    const control = () => wrapper.find('[data-testid="fan-control"]');
    await vi.waitFor(() => expect(store.helper?.status).toBe('enabled'));
    await flushPromises();
    expect(control().find('[role="radio"]').exists()).toBe(true);

    // The helper was disabled in System Settings (or uninstalled in the main window) while the panel was closed.
    const status = vi.spyOn(commands, 'fanHelperStatus').mockResolvedValue({
      status: 'ok',
      data: { status: 'not_installed', support: 'unverified', manualAllowed: true }
    });

    // Reopening the same menu bar item presents the shared popover again; its still-mounted control must re-read
    // the helper instead of keeping the state from the previous open.
    await events.monitorPopover.emit({ modules: ['sensors'], selected: 'sensors', combined: false });
    await flushPromises();

    expect(status).toHaveBeenCalled();
    await vi.waitFor(() => expect(control().find('[data-testid="fan-helper-offer"]').exists()).toBe(true));
    expect(control().text()).toContain('安装辅助程序');
  });

  it('Reports a failed jump from the standalone popover instead of leaving the click inert', async () => {
    const ctx = await context('/discover');
    ctx.router.addRoute({
      path: '/tray-monitor',
      name: 'tray-monitor',
      component: stub('popover'),
      meta: { bare: true }
    });
    await ctx.router.push('/tray-monitor?module=sensors');
    const wrapper = mountWith(TrayMonitorPage, ctx);
    const openMain = () => find(wrapper.element, 'button', '在 OpenNavo 中查看');
    await vi.waitFor(() => expect(openMain()).toBeDefined());
    vi.spyOn(commands, 'monitorOpenInMain')
      .mockResolvedValueOnce({
        status: 'error',
        error: { code: 'E_UNKNOWN', message: 'main window unavailable', detail: null }
      })
      .mockResolvedValueOnce({
        status: 'error',
        error: { code: 'E_TEST_UNLISTED', message: 'main window unavailable', detail: null }
      });

    await click(openMain());

    // A known code shows its localized copy; the raw message is only the fallback for codes without copy.
    await vi.waitFor(() =>
      expect(wrapper.find('[data-testid="monitor-open-error"]').text()).toContain('操作失败，可以查看日志')
    );
    expect(wrapper.find('[data-testid="monitor-open-error"]').text()).toContain('操作没有完成');
    await click(openMain());
    await vi.waitFor(() =>
      expect(wrapper.find('[data-testid="monitor-open-error"]').text()).toContain('main window unavailable')
    );
  });

  it('Prompts for permission, then opens an explicit monitor detail after the gate unlocks', async () => {
    const ctx = await context('/monitor?detail=sensors', 'no-app-management');
    const wrapper = mountWith(MonitorPage, ctx);
    await flushPromises();

    expect(usePermissionGateStore().ready).toBe(false);
    expect(document.querySelector('[data-testid="monitor-detail"]')).toBeNull();
    expect(usePermissionGateStore().current?.feature).toBe('monitor');

    const permissions = usePermissionsStore();
    permissions.apply({ ...permissions.status!, appManagementSwitch: 'granted' });
    await flushPromises();

    expect(wrapper.findComponent(MonitorPerformanceTab).props('device')).toBe('sensors');
    expect(document.querySelector('[data-testid="monitor-detail"]')).not.toBeNull();
  });

  it('Does not reopen the permission prompt for a detail that is not a monitor module', async () => {
    const ctx = await context('/monitor', 'no-app-management');
    mountWith(MonitorPage, ctx);
    await flushPromises();
    const gate = usePermissionGateStore();
    // The locked page itself asks for permissions once; dismissing it must be respected.
    expect(gate.current?.feature).toBe('monitor');
    gate.dismiss();
    expect(gate.current).toBeNull();

    await ctx.router.replace('/monitor?detail=not-a-module');
    await flushPromises();

    expect(gate.current).toBeNull();
  });

  it('Prompts for an explicit detail when the first permission status arrives after a cold start', async () => {
    window.history.replaceState(null, '', '/?mock=no-app-management');
    const ctx = await setup('/monitor?detail=sensors', { brew: true, tickMs: 5 });
    const denied = await commands.permissionsGet();
    if (denied.status !== 'ok') throw new Error('mock permissions unavailable');
    const permissions = usePermissionsStore();
    const gate = usePermissionGateStore();
    // The page-level prompt was already dismissed this session, so only the explicit detail request may reopen it.
    permissions.status = denied.data;
    gate.show('monitor');
    await flushPromises();
    gate.dismiss();
    await flushPromises();
    permissions.status = null;

    const pending = deferred<Awaited<ReturnType<typeof commands.permissionsGet>>>();
    vi.spyOn(commands, 'permissionsGet').mockReturnValue(pending.promise);

    mountWith(MonitorPage, ctx);
    await flushPromises();

    expect(permissions.status).toBeNull();
    expect(gate.current).toBeNull();

    pending.resolve(denied);
    await flushPromises();
    expect(gate.current?.feature).toBe('monitor');

    // A later status refresh must not reopen the prompt the user already dismissed.
    gate.dismiss();
    permissions.apply({ ...permissions.status!, appManagementSwitch: 'denied' });
    await flushPromises();
    expect(gate.current).toBeNull();
  });

  it('Offers to keep OpenNavo in the menu bar when closing the window would quit it', async () => {
    const ctx = await context('/settings/monitor');
    const settings = useSettingsStore();
    await settings.update('keepInMenuBarOnClose', false);
    const store = useMonitorStore();
    await store.setMenuBar('gpu', { enabled: true });
    await store.setMenuBar('disk', { enabled: true });
    // One prompt, however many items were turned on.
    expect(toasts()).toMatchObject([{ title: '关闭窗口时菜单栏项会一起消失', actionLabel: '一起打开' }]);
    useToasts().runAction(toasts()[0]!.id);
    await vi.waitFor(() => expect(settings.value?.keepInMenuBarOnClose).toBe(true));
    await store.setMenuBar('network', { enabled: true });
    expect(toasts()).toHaveLength(0);
    expect(ctx.router.currentRoute.value.path).toBe('/settings/monitor');
  });

  it('Does not offer to keep OpenNavo when the menu bar icon is off', async () => {
    await context('/settings/monitor');
    const settings = useSettingsStore();
    await settings.update('keepInMenuBarOnClose', false);
    await settings.update('showInMenuBar', false);
    const store = useMonitorStore();
    await store.setMenuBar('gpu', { enabled: true });
    // Closing the window quits either way, so there is nothing to keep.
    expect(toasts()).toHaveLength(0);
  });

  it('Settings turn on any number of items and change the refresh rate', async () => {
    const ctx = await context('/settings/monitor');
    const wrapper = mountWith(MonitorSettings, ctx);
    const store = useMonitorStore();
    await vi.waitFor(() => expect(store.available.length).toBeGreaterThan(0));
    await flushPromises();
    for (const toggle of wrapper.findAll('[data-module] [role="switch"][aria-checked="false"]')) {
      await toggle.trigger('click');
      await flushPromises();
    }
    await vi.waitFor(() => expect(store.menuBarCount).toBe(MODULES.length));
    await click(find(document.body, '[role="radio"]', '1 秒'));
    await vi.waitFor(() => expect(useSettingsStore().value?.monitorIntervalMs).toBe(1000));
  });

  it('Combines every enabled metric into one menu bar item on request', async () => {
    const ctx = await context('/settings/monitor');
    const wrapper = mountWith(MonitorSettings, ctx);
    const store = useMonitorStore();
    const settings = useSettingsStore();
    await vi.waitFor(() => expect(store.available.length).toBeGreaterThan(0));
    await flushPromises();
    expect(store.menuBarCount).toBe(2);
    const toggle = wrapper.find('[aria-labelledby="monitor-setting-combined"]');
    expect(toggle.attributes('aria-checked')).toBe('false');
    await click(toggle.element as HTMLElement);
    await vi.waitFor(() => expect(settings.value?.monitorMenuBar.combined).toBe(true));
    expect(store.menuBarCount).toBe(1);
    expect(wrapper.find('[data-testid="monitor-menubar-combined"]').exists()).toBe(true);
    expect(wrapper.find('[data-module="cpu"] [data-testid="menubar-style"]').exists()).toBe(false);
    await click(toggle.element as HTMLElement);
    await vi.waitFor(() => expect(settings.value?.monitorMenuBar.combined).toBe(false));
    expect(store.menuBarCount).toBe(2);
    expect(wrapper.find('[data-module="cpu"] [data-testid="menubar-style"]').exists()).toBe(true);
  });

  it('Rotates the combined preview through the enabled metrics', async () => {
    const ctx = await context('/settings/monitor');
    const store = useMonitorStore();
    const settings = useSettingsStore();
    await store.loadAvailable();
    expect(store.available.length).toBeGreaterThan(0);
    await store.subscribe('popover', ['cpu']);
    await store.unsubscribe('popover');
    await settings.update('monitorMenuBar', current => ({ ...current, combined: true }));
    vi.useFakeTimers();
    try {
      const widget = mount(MenuBarCombinedWidget, {
        global: { plugins: [ctx.pinia, ctx.router, i18n] }
      });
      const visible = () => widget.findAll('.whitespace-nowrap')[0]!.text();
      expect(visible()).toContain('CPU');
      vi.advanceTimersByTime(5_000);
      await nextTick();
      expect(visible()).toContain('RAM');
    } finally {
      vi.useRealTimers();
    }
  });
});

describe('M3 additions', () => {
  /** Items of the menu opened last (menus are teleported to the body). */
  const menuItems = () =>
    [
      ...([...document.querySelectorAll<HTMLElement>('[role="menu"]')].at(-1)?.querySelectorAll('[role="menuitem"]') ??
        [])
    ].map(node => node.textContent?.trim());

  it('Offers chart styles only where the value moves, and the preview draws them', async () => {
    const ctx = await context('/settings/monitor');
    const wrapper = mountWith(MonitorSettings, ctx);
    const store = useMonitorStore();
    await vi.waitFor(() => expect(store.available.length).toBeGreaterThan(0));
    await flushPromises();
    const picker = (module: string) =>
      wrapper.find(`[data-module="${module}"] [data-testid="menubar-style"]`).element as HTMLElement;
    await click(picker('disk'));
    expect(menuItems()).toEqual(['两行文字', '只显示数值']);
    await click(picker('disk'));
    expect(document.querySelectorAll('[role="menu"]')).toHaveLength(0);
    // A temperature reads on its own, as in Stats: no two-line style, and no separate fans item.
    expect(wrapper.find('[data-module="fans"]').exists()).toBe(false);
    expect(wrapper.find('[data-module="sensors"] [data-testid="menubar-style"]').text()).toBe('只显示数值');
    await click(picker('sensors'));
    expect(menuItems()).toEqual(['只显示数值', '迷你折线', '柱状']);
    await click(picker('sensors'));
    await click(picker('cpu'));
    expect(menuItems()).toEqual(['两行文字', '只显示数值', '迷你折线', '柱状']);
    await click(find(document.body, '[role="menuitem"]', '迷你折线'));
    await vi.waitFor(() => expect(useSettingsStore().value?.monitorMenuBar.cpu.style).toBe('line'));

    await store.subscribe('popover', ['cpu']);
    const line = mount(MenuBarWidget, {
      props: { module: 'cpu' },
      global: { plugins: [ctx.pinia, ctx.router, i18n] }
    });
    expect(line.find('[data-style="line"] path').attributes('d')).toMatch(/^M/);
    const bars = mount(MenuBarWidget, {
      props: { module: 'cpu', styleKind: 'bars' },
      global: { plugins: [ctx.pinia, ctx.router, i18n] }
    });
    // One bar per core, performance cores first.
    expect(bars.findAll('[data-style="bars"] rect')).toHaveLength(14);
    // Disk space and battery have no chart: a chart style saved for them is drawn as two lines.
    const disk = mount(MenuBarWidget, {
      props: { module: 'disk', styleKind: 'line' },
      global: { plugins: [ctx.pinia, ctx.router, i18n] }
    });
    expect(disk.find('[data-style]').attributes('data-style')).toBe('text');
    // The label is Rust's English one, as in the menu bar; only the accessible name is translated.
    expect(disk.text()).toContain('DISK');
    expect(disk.text()).not.toContain('磁盘');
    expect(disk.attributes('aria-label')).toMatch(/^磁盘 \d+G$/);
  });

  it('Switches a detail to the last hour from the 5-second trend, with gaps where nothing was sampled', async () => {
    const ctx = await context('/monitor?detail=cpu');
    await page(ctx);
    const store = useMonitorStore();
    const trend = vi.spyOn(commands, 'monitorTrend');
    const detail = () => document.querySelector<HTMLElement>('[data-testid="monitor-detail"]')!;
    expect(detail().textContent).toContain('60 秒前');
    await click(find(detail(), '[role="radio"]', '最近 1 小时'));
    expect(trend).toHaveBeenCalledTimes(1);
    await vi.waitFor(() => expect(detail().textContent).toContain('1 小时前'));
    const slots = store.trendSeries(point => point.cpu);
    expect(slots).toHaveLength(720);
    // Ten minutes without samples stay empty rather than being joined up.
    expect(slots.filter(value => value == null).length).toBeGreaterThanOrEqual(100);
    // Power is read while the CPU is on screen.
    const rows = [...detail().querySelectorAll('dt')].map(node => node.textContent);
    expect(rows).toContain('功耗');
  });

  it('Lists disk-heavy processes and every drive’s SMART status in the disk detail', async () => {
    const ctx = await context('/monitor?detail=disk');
    await page(ctx);
    const detail = () => document.querySelector<HTMLElement>('[data-testid="monitor-detail"]')!;
    await vi.waitFor(() =>
      expect(useMonitorStore().sample?.processes?.some(entry => entry.diskReadBytesPerSec != null)).toBe(true)
    );
    await flushPromises();
    const list = detail().querySelector<HTMLElement>('[data-testid="monitor-processes"]')!;
    expect(list.textContent).toContain('磁盘读写最多的进程');
    expect(list.querySelector('li')?.textContent).toContain('mds_stores');
    const drives = detail().querySelector<HTMLElement>('[data-testid="monitor-disk-devices"]')!;
    expect(drives.textContent).toContain('APPLE SSD AP0512Z');
    expect(drives.textContent).toContain('已验证');
    expect(drives.textContent).toContain('磨损');
    expect(drives.textContent).toContain('Samsung PSSD T7 Shield');
    expect(drives.textContent).toContain('不支持');
  });

  it('Orders the network detail’s processes by traffic', async () => {
    const ctx = await context('/monitor?detail=network');
    await page(ctx);
    await vi.waitFor(() =>
      expect(useMonitorStore().sample?.processes?.some(entry => entry.netDownBytesPerSec != null)).toBe(true)
    );
    await flushPromises();
    const list = document.querySelector<HTMLElement>(
      '[data-testid="monitor-detail"] [data-testid="monitor-processes"]'
    )!;
    expect(list.textContent).toContain('网络流量最多的进程');
    expect(list.querySelector('li')?.textContent).toContain('Dropbox');
  });

  it('Does not keep saying it is reading when a loaded network detail has no traffic rows', async () => {
    const ctx = await context();
    const store = useMonitorStore();
    await store.subscribe('page', ['network']);
    await vi.waitFor(() => expect(store.sample?.processes?.length).toBeGreaterThan(0));
    const base = JSON.parse(JSON.stringify(store.sample)) as MonitorSample;
    await store.unsubscribe('page');
    const idle: MonitorSample = {
      ...base,
      processNetworkPending: false,
      processes: base.processes!.map(entry => ({
        ...entry,
        netDownBytesPerSec: null,
        netUpBytesPerSec: null
      }))
    };
    vi.spyOn(commands, 'monitorSubscribe').mockResolvedValueOnce({
      status: 'ok',
      data: { system: store.system!, available: store.available, history: [idle] }
    });
    mount(MonitorPerformanceTab, {
      props: { device: 'network', range: 'minute' },
      global: { plugins: [ctx.pinia, ctx.router, i18n] },
      attachTo: document.body
    });
    await vi.waitFor(() => expect(store.sample).toEqual(idle));
    await flushPromises();
    const list = document.querySelector<HTMLElement>(
      '[data-testid="monitor-detail"] [data-testid="monitor-processes"]'
    )!;
    expect(list.textContent).toContain('网络流量最多的进程');
    expect(list.textContent).not.toContain('正在读取');
    expect(list.textContent).toContain('—');
  });

  it('Makes a failing drive a critical issue that opens the disk detail', async () => {
    const ctx = await context('/monitor', 'disk-failing');
    const wrapper = await page(ctx);
    const health = wrapper.find('[data-testid="monitor-health"]');
    expect(health.text()).toContain('「APPLE SSD AP0512Z」的 SMART 状态异常，请尽快备份');
    await click(find(health.element, 'button', '查看磁盘详情'));
    await vi.waitFor(() => expect(ctx.router.currentRoute.value.query.detail).toBe('disk'));
  });

  it('Turns on alerts from settings', async () => {
    const ctx = await context('/settings/monitor');
    const wrapper = mountWith(MonitorSettings, ctx);
    await vi.waitFor(() => expect(wrapper.find('[aria-labelledby="monitor-setting-alerts"]').exists()).toBe(true));
    await wrapper.find('[aria-labelledby="monitor-setting-alerts"]').trigger('click');
    await vi.waitFor(() => expect(useSettingsStore().value?.monitorAlerts).toBe(true));
  });
});

describe('Argus monitor workspace', () => {
  it('Supports process tree, search, Inspector actions, and per-core grid in Performance', async () => {
    const ctx = await context('/monitor', 'cpu-busy');
    const wrapper = await page(ctx);

    // Process Tree view renders hierarchy rows.
    const viewPicker = wrapper.find('[data-testid="monitor-process-view"]').element as HTMLElement;
    await click(find(viewPicker, '[role="radio"]', '进程树'));
    expect(wrapper.findAll('[data-testid="monitor-processes"] tbody tr[data-pid]').length).toBeGreaterThan(0);

    // Search filters processes by name or PID.
    const search = wrapper.find('[data-testid="monitor-search"]');
    await search.setValue('Xcode');
    await flushPromises();
    const matchedRows = wrapper.findAll('[data-testid="monitor-processes"] tbody tr[data-pid]');
    expect(matchedRows.length).toBe(1);
    expect(matchedRows[0]!.text()).toContain('Xcode');

    // Selecting Xcode shows its Inspector with Reveal in Finder.
    await matchedRows[0]!.trigger('click');
    await flushPromises();
    const reveal = vi.spyOn(commands, 'monitorRevealProcess');
    const inspector = wrapper.find('[data-testid="monitor-inspector"]').element as HTMLElement;
    expect(inspector.textContent).toContain('Xcode');
    await click(find(inspector, 'button', '在访达中显示'));
    expect(reveal).toHaveBeenCalled();

    // Switch to Performance tab and toggle Per-Core grid.
    await click(find(wrapper.element, '[role="tab"]', '性能'));
    await vi.waitFor(() => expect(wrapper.find('[data-testid="monitor-performance"]').exists()).toBe(true));
    const perCoreRadio = [...(wrapper.element as HTMLElement).querySelectorAll<HTMLElement>('[role="radio"]')].find(
      node => node.textContent?.includes('每核心')
    );
    await click(perCoreRadio);
    await vi.waitFor(() => expect(wrapper.find('[data-testid="monitor-core-grid"]').exists()).toBe(true));
    expect(wrapper.findAll('[data-testid="monitor-core-grid"] > div')).toHaveLength(14);
  });

  it('History Time-Travel loads trend buckets and renders busiest processes snapshot', async () => {
    const ctx = await context('/monitor');
    const wrapper = await page(ctx);
    const trend = vi.spyOn(commands, 'monitorTrend');

    await click(find(wrapper.element, '[role="tab"]', '历史回溯'));
    await vi.waitFor(() => expect(wrapper.find('[data-testid="monitor-history"]').exists()).toBe(true));
    expect(trend).toHaveBeenCalled();

    // Snapshot table renders the topProcesses attached to the selected 5-second bucket.
    const historyEl = wrapper.find('[data-testid="monitor-history"]').element as HTMLElement;
    expect(historyEl.textContent).toContain('此刻最忙进程');
    expect(historyEl.querySelectorAll('tbody tr').length).toBeGreaterThan(0);

    // Switching range works cleanly.
    const range15m = [...historyEl.querySelectorAll<HTMLElement>('button')].find(
      node => node.textContent?.trim() === '15 分钟'
    );
    await click(range15m);
    expect(wrapper.find('[data-testid="monitor-history"]').exists()).toBe(true);
  });

  it('Connections & Ports filters by state/protocol/port and double-click jumps to process', async () => {
    const ctx = await context('/monitor');
    const wrapper = await page(ctx);
    const listConn = vi.spyOn(commands, 'monitorConnections');

    const connTab = [...(wrapper.element as HTMLElement).querySelectorAll<HTMLElement>('[role="tab"]')].find(node =>
      node.textContent?.includes('连接与端口')
    );
    await click(connTab);
    await vi.waitFor(() => expect(wrapper.find('[data-testid="monitor-connections"]').exists()).toBe(true));
    expect(listConn).toHaveBeenCalled();

    // Filter by LISTEN and port 5173.
    const connEl = wrapper.find('[data-testid="monitor-connections"]').element as HTMLElement;
    await click(find(connEl, '[role="radio"]', '监听 (LISTEN)'));
    const search = wrapper.find('[data-testid="monitor-search"]');
    await search.setValue('5173');
    await flushPromises();
    const rows = wrapper.findAll('[data-testid="monitor-connections"] tbody tr');
    expect(rows.length).toBe(1);
    expect(rows[0]!.text()).toContain('5173');

    // Double-clicking a connection row jumps back to Processes tab with that PID selected.
    await rows[0]!.trigger('dblclick');
    await flushPromises();
    expect(wrapper.find('[data-testid="monitor-processes"]').exists()).toBe(true);
  });

  it('Status bar changes refresh cadence and truly freezes/resumes live samples', async () => {
    const ctx = await context('/monitor');
    const wrapper = await page(ctx);
    const store = useMonitorStore();

    const select = wrapper.find('[data-testid="monitor-cadence-select"]');
    await select.setValue('5000');
    await vi.waitFor(() => expect(useSettingsStore().value?.monitorIntervalMs).toBe(5000));

    const pauseBtn = wrapper.find('[data-testid="monitor-pause-btn"]');
    await pauseBtn.trigger('click');
    await flushPromises();
    expect(pauseBtn.attributes('aria-label')).toBe('恢复实时刷新');
    const frozenAt = store.sample!.at;
    const future: MonitorSample = {
      ...JSON.parse(JSON.stringify(store.sample)),
      at: frozenAt + 10_000
    };
    store.applySample({ ...future, available: null });
    // While paused, incoming samples are buffered without mutating the displayed snapshot.
    expect(store.sample!.at).toBe(frozenAt);

    // Resuming flushes buffered samples seamlessly.
    await pauseBtn.trigger('click');
    await flushPromises();
    expect(store.sample!.at).toBe(frozenAt + 10_000);
  });

  it('Preserves tree view without clobbering shared processView and deduplicates concurrent connection scans', async () => {
    localStorage.setItem(VIEW_KEY, 'app');
    const ctx = await context('/monitor', 'cpu-busy');
    const wrapper = await page(ctx);
    const store = useMonitorStore();

    // Switching to Tree mode leaves shared two-state VIEW_KEY intact for TrayMonitorPage.
    const viewPicker = wrapper.find('[data-testid="monitor-process-view"]').element as HTMLElement;
    await click(find(viewPicker, '[role="radio"]', '进程树'));
    expect(localStorage.getItem(VIEW_KEY)).toBe('app');
    expect(localStorage.getItem('opennavo.monitor.processTree')).toBe('1');

    // Concurrent loadConnections() calls share a single in-flight IPC request.
    const spy = vi.spyOn(commands, 'monitorConnections');
    spy.mockClear();
    const p1 = store.loadConnections();
    const p2 = store.loadConnections();
    await Promise.all([p1, p2]);
    expect(spy).toHaveBeenCalledTimes(1);
  });

  it('TrayMonitorPage v2 switches between Detail and 2×2 Overview grid', async () => {
    const ctx = await context('/tray-monitor?module=cpu');
    const wrapper = mountWith(TrayMonitorPage, ctx);
    await vi.waitFor(() => expect(useMonitorStore().sample).not.toBeNull());
    await flushPromises();

    // Default Detail mode shows single-module body.
    expect(wrapper.find('[data-testid="monitor-popover-overview"]').exists()).toBe(false);

    // Switch to 2×2 Overview mode.
    await click(find(wrapper.element, '[role="radio"]', '2×2 全景'));
    await vi.waitFor(() => expect(wrapper.find('[data-testid="monitor-popover-overview"]').exists()).toBe(true));
    expect(wrapper.findAll('[data-testid="monitor-popover-overview"] button').length).toBeGreaterThanOrEqual(3);

    // Clicking a card in 2×2 Overview jumps to that module's detail in the main window.
    const openMain = vi.spyOn(commands, 'monitorOpenInMain');
    const memCard = wrapper.find('[data-testid="monitor-popover-overview"] [data-module="memory"]');
    await memCard.trigger('click');
    await flushPromises();
    expect(openMain).toHaveBeenCalledWith('detail', 'memory');

    // Switching back to Detail mode restores the single-module view.
    await click(find(wrapper.element, '[role="radio"]', '详情'));
    await vi.waitFor(() => expect(wrapper.find('[data-testid="monitor-popover-overview"]').exists()).toBe(false));
  });

  it('MonitorCanvasChart avoids idle 60fps rAF loops by default, caches CSS colors, and releases connections on unmount', async () => {
    const raf = vi.spyOn(window, 'requestAnimationFrame');
    const chart = mount(MonitorCanvasChart, {
      props: { values: [0.1, 0.25, 0.4], color: '--on-m-cpu' },
      attachTo: document.body
    });
    expect(raf).not.toHaveBeenCalled();
    await chart.setProps({ values: [0.25, 0.4, 0.55] });
    expect(raf).not.toHaveBeenCalled();
    chart.unmount();

    document.documentElement.style.setProperty('--on-test-cache-color', '#123456');
    const styleSpy = vi.spyOn(window, 'getComputedStyle');
    expect(resolveCssColor('--on-test-cache-color')).toBe('#123456');
    const callsAfterFirst = styleSpy.mock.calls.length;
    expect(resolveCssColor('--on-test-cache-color')).toBe('#123456');
    expect(resolveCssColor('var(--on-test-cache-color)')).toBe('#123456');
    expect(styleSpy.mock.calls.length).toBe(callsAfterFirst);

    document.documentElement.setAttribute('data-theme', 'light');
    document.documentElement.style.setProperty('--on-test-cache-color', '#654321');
    expect(resolveCssColor('--on-test-cache-color')).toBe('#654321');
    document.documentElement.removeAttribute('data-theme');
    document.documentElement.style.removeProperty('--on-test-cache-color');

    const ctx = await context('/monitor');
    const wrapper = await page(ctx);
    const store = useMonitorStore();
    await vi.waitFor(() => expect(store.connections.length).toBeGreaterThan(0));
    wrapper.unmount();
    expect(store.connections).toHaveLength(0);
  });
});
