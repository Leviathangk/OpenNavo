<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import { OnAppIcon, OnSegmented } from '@opennavo/ui';
import type { ConnectionProtocol, ConnectionState, NetworkConnection } from '@/ipc/bindings';
import { cachedFileSrc, localAppIcon, useLocalAppsStore } from '@/stores/localApps';
import { useMonitorStore } from '@/stores/monitor';
import { NONE } from './meta';

export type ConnectionViewMode = 'flat' | 'app';

const props = withDefaults(
  defineProps<{
    viewMode: ConnectionViewMode;
    search: string;
    hideSystem: boolean;
    paused?: boolean;
    /** Exact PIDs to show after a jump from the process inspector; the search box text is only a label then. */
    pids?: number[] | null;
  }>(),
  { paused: false, pids: null }
);

const emit = defineEmits<{
  jumpProcess: [pid: number];
}>();

const { t, locale } = useI18n();
const store = useMonitorStore();
const localApps = useLocalAppsStore();

function iconSrc(iconPath: string | null | undefined, bundleId: string | null | undefined) {
  return cachedFileSrc(iconPath) ?? (bundleId ? localAppIcon(localApps.findByBundleId(bundleId)) : null);
}

const IPV6_TAG = 'v6';
const stateFilter = ref<'all' | 'listen' | 'established'>('all');
const protoFilter = ref<'all' | ConnectionProtocol>('all');

let pollTimer: ReturnType<typeof setInterval> | null = null;

const CONN_VIRTUAL_THRESHOLD = 100;
const CONN_ROW_HEIGHT = 34;
const CONN_OVERSCAN = 12;

const scrollContainerRef = ref<HTMLElement | null>(null);
const scrollTop = ref(0);
const viewportHeight = ref(0);
let scrollResizeObserver: ResizeObserver | null = null;

function onTableScroll(event: Event) {
  scrollTop.value = (event.currentTarget as HTMLElement).scrollTop;
}

onMounted(() => {
  if (!props.paused) void store.loadConnections().catch(() => undefined);
  pollTimer = setInterval(() => {
    if (!props.paused && document.visibilityState !== 'hidden') {
      void store.loadConnections().catch(() => undefined);
    }
  }, 3000);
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
watch(
  () => props.paused,
  (isPaused, wasPaused) => {
    if (wasPaused && !isPaused) {
      void store.loadConnections().catch(() => undefined);
    }
  }
);
onBeforeUnmount(() => {
  if (pollTimer) {
    clearInterval(pollTimer);
    pollTimer = null;
  }
  scrollContainerRef.value?.removeEventListener('scroll', onTableScroll);
  scrollResizeObserver?.disconnect();
  scrollResizeObserver = null;
});

const stateOptions = computed(() => [
  { value: 'all' as const, label: t('monitor.connections.stateAll') },
  { value: 'listen' as const, label: t('monitor.connections.stateListen') },
  { value: 'established' as const, label: t('monitor.connections.stateEstablished') }
]);

const protoOptions = computed(() => [
  { value: 'all' as const, label: t('monitor.connections.protoAll') },
  { value: 'tcp' as const, label: 'TCP' },
  { value: 'udp' as const, label: 'UDP' }
]);

const exactPids = computed(() => (props.pids?.length ? new Set(props.pids) : null));

const filtered = computed<NetworkConnection[]>(() => {
  const q = props.search.trim().toLowerCase();
  return store.connections.filter(c => {
    if (stateFilter.value !== 'all' && c.state !== stateFilter.value) return false;
    if (protoFilter.value !== 'all' && c.protocol !== protoFilter.value) return false;
    // A jump from the inspector already fixed the population; a text search could drop app-group helpers.
    if (exactPids.value) return exactPids.value.has(c.pid);
    if (props.hideSystem && c.kind === 'system' && !q) return false;
    if (q) {
      return (
        c.processName.toLowerCase().includes(q) ||
        String(c.pid).includes(q) ||
        String(c.localPort).includes(q) ||
        String(c.remotePort ?? '').includes(q) ||
        c.localAddr.toLowerCase().includes(q) ||
        (c.remoteAddr ?? '').toLowerCase().includes(q) ||
        (c.bundleId ?? '').toLowerCase().includes(q)
      );
    }
    return true;
  });
});

const grouped = computed(() => {
  const byApp = new Map<string, NetworkConnection[]>();
  for (const conn of filtered.value) {
    const bucket = byApp.get(conn.processName) ?? [];
    bucket.push(conn);
    byApp.set(conn.processName, bucket);
  }
  return [...byApp.entries()].map(([app, items]) => {
    const iconSource = items.find(c => c.iconPath) ?? items.find(c => c.bundleId) ?? items[0];
    return {
      app,
      items,
      bundleId: iconSource?.bundleId ?? null,
      iconPath: iconSource?.iconPath ?? null
    };
  });
});

type ConnectionTableRow =
  | { kind: 'group'; key: string; app: string; count: number; bundleId: string | null; iconPath: string | null }
  | { kind: 'conn'; key: string; conn: NetworkConnection };

const visibleRows = computed<ConnectionTableRow[]>(() => {
  const seen = new Map<string, number>();
  const keyFor = (c: NetworkConnection) => {
    const base = `${c.protocol}:${c.ipv6 ? '6' : '4'}:${c.pid}:${c.localAddr}:${c.localPort}:${c.remoteAddr ?? ''}:${c.remotePort ?? 0}`;
    const prev = seen.get(base) ?? 0;
    seen.set(base, prev + 1);
    return prev === 0 ? base : `${base}#${prev}`;
  };

  if (props.viewMode === 'app') {
    const out: ConnectionTableRow[] = [];
    for (const group of grouped.value) {
      out.push({
        kind: 'group',
        key: `grp:${group.app}`,
        app: group.app,
        count: group.items.length,
        bundleId: group.bundleId,
        iconPath: group.iconPath
      });
      for (const conn of group.items) {
        out.push({ kind: 'conn', key: keyFor(conn), conn });
      }
    }
    return out;
  }
  return filtered.value.map(conn => ({ kind: 'conn' as const, key: keyFor(conn), conn }));
});

const virtualWindow = computed(() => {
  const rows = visibleRows.value;
  const total = rows.length;
  if (total <= CONN_VIRTUAL_THRESHOLD) {
    return { rows, topPad: 0, bottomPad: 0 };
  }
  const vh = viewportHeight.value > 0 ? viewportHeight.value : 640;
  const maxScrollTop = Math.max(0, total * CONN_ROW_HEIGHT - vh);
  const effectiveScrollTop = Math.min(scrollTop.value, maxScrollTop);
  const start = Math.max(0, Math.floor(effectiveScrollTop / CONN_ROW_HEIGHT) - CONN_OVERSCAN);
  const count = Math.ceil(vh / CONN_ROW_HEIGHT) + CONN_OVERSCAN * 2;
  const end = Math.min(total, start + count);
  return {
    rows: rows.slice(start, end),
    topPad: start * CONN_ROW_HEIGHT,
    bottomPad: Math.max(0, (total - end) * CONN_ROW_HEIGHT)
  };
});

const summaryCounts = computed(() => {
  let listen = 0;
  let established = 0;
  let udp = 0;
  let lastPid = -1;
  const pids = new Set<number>();
  for (const c of filtered.value) {
    if (c.state === 'listen') listen += 1;
    else if (c.state === 'established') established += 1;
    if (c.protocol === 'udp') udp += 1;
    if (c.pid !== lastPid) {
      lastPid = c.pid;
      pids.add(c.pid);
    }
  }
  return { listen, established, udp, pids: pids.size };
});

function stateDotStyle(state: ConnectionState) {
  if (state === 'listen') return { background: 'var(--on-m-cpu)' };
  if (state === 'established') return { background: 'var(--on-m-net)' };
  return { background: 'var(--on-text-tertiary)' };
}

function stateLabel(conn: NetworkConnection) {
  if (conn.protocol === 'udp') return t('monitor.connections.udpEndpoint');
  return t(`monitor.connections.states.${conn.state}`);
}
</script>

<template>
  <div class="flex min-h-0 flex-1 flex-col gap-10px" data-testid="monitor-connections">
    <div class="flex shrink-0 flex-wrap items-center justify-between gap-10px">
      <div class="flex flex-wrap items-center gap-8px">
        <OnSegmented
          v-model="stateFilter"
          :options="stateOptions"
          size="sm"
          :aria-label="t('monitor.connections.filterState')"
        />
        <OnSegmented
          v-model="protoFilter"
          :options="protoOptions"
          size="sm"
          :aria-label="t('monitor.connections.filterProto')"
        />
      </div>
      <span class="text-11.5px text-ink-tertiary">{{ t('monitor.connections.portSearchHint') }}</span>
    </div>

    <div
      class="flex min-h-0 flex-1 flex-col overflow-hidden rounded-panel border border-solid border-line-subtle bg-surface-card"
    >
      <div ref="scrollContainerRef" class="min-h-0 flex-1 overflow-auto">
        <table class="w-full table-fixed border-collapse">
          <colgroup>
            <col style="width: 24%" />
            <col style="width: 8%" />
            <col style="width: 9%" />
            <col style="width: 15%" />
            <col style="width: 10%" />
            <col style="width: 15%" />
            <col style="width: 9%" />
            <col style="width: 10%" />
          </colgroup>
          <thead class="sticky top-0 z-10 border-b border-b-solid border-line-subtle bg-surface-card">
            <tr>
              <th class="py-7px pl-14px pr-10px text-left text-11px font-500 text-ink-tertiary">
                {{ t('monitor.connections.colProcess') }}
              </th>
              <th class="px-10px py-7px text-right text-11px font-500 text-ink-tertiary">
                {{ t('monitor.table.colPid') }}
              </th>
              <th class="px-10px py-7px text-left text-11px font-500 text-ink-tertiary">
                {{ t('monitor.connections.colProto') }}
              </th>
              <th class="px-10px py-7px text-left text-11px font-500 text-ink-tertiary">
                {{ t('monitor.connections.colLocalAddr') }}
              </th>
              <th class="px-10px py-7px text-right text-11px font-500 text-ink-tertiary">
                {{ t('monitor.connections.colLocalPort') }}
              </th>
              <th class="px-10px py-7px text-left text-11px font-500 text-ink-tertiary">
                {{ t('monitor.connections.colRemoteAddr') }}
              </th>
              <th class="px-10px py-7px text-right text-11px font-500 text-ink-tertiary">
                {{ t('monitor.connections.colRemotePort') }}
              </th>
              <th class="px-10px py-7px text-left text-11px font-500 text-ink-tertiary">
                {{ t('monitor.connections.colState') }}
              </th>
            </tr>
          </thead>

          <tbody>
            <tr v-if="virtualWindow.topPad > 0" aria-hidden="true">
              <td colspan="8" class="border-0 p-0" :style="{ height: `${virtualWindow.topPad}px` }" />
            </tr>

            <tr
              v-for="row in virtualWindow.rows"
              :key="row.key"
              v-memo="
                row.kind === 'group'
                  ? [row.kind, row.app, row.count, row.bundleId, row.iconPath, iconSrc(row.iconPath, row.bundleId)]
                  : [
                      row.kind,
                      row.conn.processName,
                      row.conn.bundleId,
                      row.conn.iconPath,
                      iconSrc(row.conn.iconPath, row.conn.bundleId),
                      row.conn.pid,
                      row.conn.protocol,
                      row.conn.ipv6,
                      row.conn.localAddr,
                      row.conn.localPort,
                      row.conn.remoteAddr,
                      row.conn.remotePort,
                      row.conn.state,
                      locale
                    ]
              "
              :class="
                row.kind === 'group'
                  ? 'on-mon-group-app border-b border-b-solid border-line-subtle text-12px font-600 text-ink-secondary'
                  : 'on-mon-proc-row cursor-pointer text-12.5px'
              "
              :title="row.kind === 'conn' ? t('monitor.connections.doubleClickHint') : undefined"
              @dblclick="row.kind === 'conn' ? emit('jumpProcess', row.conn.pid) : undefined"
            >
              <td v-if="row.kind === 'group'" colspan="8" class="h-31px pl-12px pr-10px">
                <div class="flex items-center gap-7px">
                  <OnAppIcon
                    kind="cask"
                    :token="row.bundleId ?? row.app"
                    :name="row.app"
                    :src="iconSrc(row.iconPath, row.bundleId)"
                    :size="20"
                  />
                  <span>{{ row.app }}</span>
                  <span class="rounded-full bg-surface-raised px-6px text-10.5px leading-16px tabular-nums">
                    {{ row.count }}
                  </span>
                </div>
              </td>
              <template v-else>
                <td class="h-34px overflow-hidden text-ellipsis whitespace-nowrap pl-14px pr-10px">
                  <div class="flex min-w-0 items-center gap-8px">
                    <OnAppIcon
                      kind="cask"
                      :token="row.conn.bundleId ?? row.conn.processName"
                      :name="row.conn.processName"
                      :src="iconSrc(row.conn.iconPath, row.conn.bundleId)"
                      :size="20"
                    />
                    <span class="truncate font-500 text-ink-primary">{{ row.conn.processName }}</span>
                  </div>
                </td>
                <td class="h-34px px-10px text-right font-mono text-11.5px tabular-nums text-ink-tertiary">
                  {{ row.conn.pid }}
                </td>
                <td class="h-34px px-10px font-mono text-11.5px uppercase text-ink-secondary">
                  {{ row.conn.protocol }}
                  <span
                    v-if="row.conn.ipv6"
                    class="ml-4px rounded-[4px] border border-solid border-line-default px-4px text-9.5px text-ink-tertiary"
                  >
                    {{ IPV6_TAG }}
                  </span>
                </td>
                <td
                  class="h-34px overflow-hidden text-ellipsis whitespace-nowrap px-10px font-mono text-12px text-ink-primary"
                >
                  {{ row.conn.localAddr }}
                </td>
                <td class="h-34px px-10px text-right font-mono font-500 tabular-nums text-ink-primary">
                  {{ row.conn.localPort }}
                </td>
                <td
                  class="h-34px overflow-hidden text-ellipsis whitespace-nowrap px-10px font-mono text-11.5px text-ink-tertiary"
                >
                  {{ row.conn.remoteAddr ?? NONE }}
                </td>
                <td class="h-34px px-10px text-right font-mono tabular-nums text-ink-tertiary">
                  {{ row.conn.remotePort ?? NONE }}
                </td>
                <td class="h-34px whitespace-nowrap px-10px text-12px text-ink-secondary">
                  <i class="mr-6px inline-block h-7px w-7px rounded-full" :style="stateDotStyle(row.conn.state)" />
                  {{ stateLabel(row.conn) }}
                </td>
              </template>
            </tr>

            <tr v-if="virtualWindow.bottomPad > 0" aria-hidden="true">
              <td colspan="8" class="border-0 p-0" :style="{ height: `${virtualWindow.bottomPad}px` }" />
            </tr>

            <tr v-if="!filtered.length">
              <td colspan="8" class="px-16px py-28px text-center text-12.5px text-ink-tertiary">
                {{ store.connectionsLoading ? t('monitor.waiting') : t('monitor.connections.empty') }}
              </td>
            </tr>
          </tbody>
        </table>
      </div>

      <div
        class="flex shrink-0 items-center justify-between gap-10px border-t border-t-solid border-line-subtle bg-surface-card-alt px-14px py-5px text-11.5px text-ink-tertiary"
      >
        <span class="tabular-nums">
          {{ t('monitor.connections.summary', summaryCounts) }}
        </span>
        <span>{{ t('monitor.connections.doubleClickHint') }}</span>
      </div>
    </div>
  </div>
</template>
