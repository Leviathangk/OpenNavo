import { watch } from 'vue';
import { applyThemePreference } from '@opennavo/ui';
import { useToasts } from '@/composables/useToasts';
import { i18n } from '@/i18n';
import { useStateSubscriptions } from './stateSubscriptions';
import { IpcError, events } from '@/ipc/client';
import { updateErrorKey } from '@/ipc/updateErrors';
import { useCatalogStore } from './catalog';
import { useCleanupStore } from './cleanup';
import { useSecurityStore } from './security';
import { useFirewallStore } from './firewall';
import { useMasStore } from './mas';
import { useLinksStore } from './links';
import { useDownloadsStore } from './downloads';
import { useMonitorStore } from './monitor';
import { useIphoneStore } from './iphone';
import { useEnvStore } from './env';
import { useLibraryStore } from './library';
import { useLocalAppsStore } from './localApps';
import { useUninstallStore } from './uninstall';
import { useNamesStore } from './names';
import { usePermissionPromptStore } from './permissionPrompt';
import { usePermissionsStore } from './permissions';
import { usePermissionGateStore } from './permissionGate';
import { useSettingsStore } from './settings';
import { useTasksStore } from './tasks';
import { useUpdatesStore } from './updates';

export {
  useCatalogStore,
  useEnvStore,
  useIphoneStore,
  useLibraryStore,
  useLocalAppsStore,
  usePermissionPromptStore,
  usePermissionsStore,
  usePermissionGateStore,
  useSettingsStore,
  useTasksStore,
  useUpdatesStore
};

import type { FirewallEvent } from '@/ipc/bindings';

interface ScheduledFrame {
  kind: 'raf' | 'timeout';
  id: number;
}

const MAX_PENDING_LOG_LINES = 200;
const MAX_PENDING_FW_EVENTS = 1000;

function scheduleNextFrame(cb: () => void): ScheduledFrame {
  const hidden = typeof document !== 'undefined' && document.visibilityState === 'hidden';
  if (!hidden && typeof requestAnimationFrame === 'function') {
    return { kind: 'raf', id: requestAnimationFrame(cb) };
  }
  return { kind: 'timeout', id: setTimeout(cb, 16) as unknown as number };
}

function cancelScheduledFrame(handle: ScheduledFrame | null): null {
  if (!handle) return null;
  if (handle.kind === 'raf' && typeof cancelAnimationFrame === 'function') {
    cancelAnimationFrame(handle.id);
  } else {
    clearTimeout(handle.id);
  }
  return null;
}

/**
 * Leading-edge + trailing-animation-frame coalescer for high-frequency progress streams.
 * First event in an idle frame applies synchronously (0ms latency & deterministic test semantics);
 * subsequent bursts within the same frame coalesce to the latest payload and flush once on rAF
 * (or 16ms timer fallback while the document is hidden).
 */
function createLatestFrameCoalescer<T>(apply: (payload: T) => void) {
  let frame: ScheduledFrame | null = null;
  let pending: T | null = null;
  let hasPending = false;

  function onFrame() {
    frame = null;
    if (!hasPending) return;
    const value = pending as T;
    pending = null;
    hasPending = false;
    apply(value);
  }

  return {
    push(payload: T) {
      if (frame === null) {
        apply(payload);
        frame = scheduleNextFrame(onFrame);
      } else {
        pending = payload;
        hasPending = true;
      }
    },
    flush() {
      frame = cancelScheduledFrame(frame);
      if (hasPending) {
        const value = pending as T;
        pending = null;
        hasPending = false;
        apply(value);
      }
    },
    dispose() {
      frame = cancelScheduledFrame(frame);
      pending = null;
      hasPending = false;
    }
  };
}

/** Subscribe to Rust events (06 §5.3) and load initial state once before mounting. */
export function startLocalState() {
  return useStateSubscriptions().start('local', async register => {
    const env = useEnvStore();
    const catalog = useCatalogStore();
    const library = useLibraryStore();
    const localApps = useLocalAppsStore();
    const uninstall = useUninstallStore();
    const cleanup = useCleanupStore();
    const monitor = useMonitorStore();
    const iphone = useIphoneStore();
    const security = useSecurityStore();
    const firewall = useFirewallStore();
    const updates = useUpdatesStore();
    const mas = useMasStore();
    const links = useLinksStore();
    const downloads = useDownloadsStore();
    const tasks = useTasksStore();
    const settings = useSettingsStore();
    const names = useNamesStore();
    const prompt = usePermissionPromptStore();
    const permissions = usePermissionsStore();

    const cleanupProgressBatch = createLatestFrameCoalescer((payload: Parameters<typeof cleanup.applyProgress>[0]) =>
      cleanup.applyProgress(payload)
    );
    const uninstallProgressBatch = createLatestFrameCoalescer(
      (payload: Parameters<typeof uninstall.applyProgress>[0]) => uninstall.applyProgress(payload)
    );
    const avProgressBatch = createLatestFrameCoalescer((payload: Parameters<typeof security.applyProgress>[0]) =>
      security.applyProgress(payload)
    );

    // Per-task log line coalescer: first log chunk applies immediately; intra-frame bursts batch per taskId.
    let logFrame: ScheduledFrame | null = null;
    const pendingLogs = new Map<string, string[]>();
    const flushLogs = () => {
      logFrame = cancelScheduledFrame(logFrame);
      if (!pendingLogs.size) return;
      const entries = [...pendingLogs.entries()];
      pendingLogs.clear();
      for (const [id, lines] of entries) {
        tasks.appendLog({ id, lines });
      }
    };
    const pushLog = (payload: { id: string; lines: string[] }) => {
      if (logFrame === null) {
        tasks.appendLog(payload);
        logFrame = scheduleNextFrame(() => {
          logFrame = null;
          flushLogs();
        });
      } else {
        const buf = pendingLogs.get(payload.id);
        if (buf) {
          buf.push(...payload.lines);
          if (buf.length > MAX_PENDING_LOG_LINES) {
            buf.splice(0, buf.length - MAX_PENDING_LOG_LINES);
          }
        } else {
          pendingLogs.set(
            payload.id,
            payload.lines.length > MAX_PENDING_LOG_LINES
              ? payload.lines.slice(-MAX_PENDING_LOG_LINES)
              : [...payload.lines]
          );
        }
      }
    };

    // Firewall activity batcher: leading-edge immediate + trailing-frame merge under heavy traffic.
    // Buffered trailing events are keyed by event.id so multi-batch coalescing never emits duplicate row keys.
    let fwFrame: ScheduledFrame | null = null;
    const pendingFwEvents = new Map<string, FirewallEvent>();
    const clearPendingFwActivity = () => {
      fwFrame = cancelScheduledFrame(fwFrame);
      pendingFwEvents.clear();
    };
    const flushFwActivity = () => {
      fwFrame = cancelScheduledFrame(fwFrame);
      if (!pendingFwEvents.size) return;
      const batch = [...pendingFwEvents.values()];
      pendingFwEvents.clear();
      if (firewall.followsActivity()) {
        firewall.applyActivity(batch);
      }
    };
    const pushFwActivity = (incoming: FirewallEvent[]) => {
      if (!firewall.followsActivity()) {
        clearPendingFwActivity();
        return;
      }
      if (fwFrame === null) {
        firewall.applyActivity(incoming);
        fwFrame = scheduleNextFrame(() => {
          fwFrame = null;
          flushFwActivity();
        });
      } else {
        for (const event of incoming) {
          if (pendingFwEvents.has(event.id)) {
            pendingFwEvents.delete(event.id);
          } else if (pendingFwEvents.size >= MAX_PENDING_FW_EVENTS) {
            const oldest = pendingFwEvents.keys().next().value;
            if (oldest !== undefined) pendingFwEvents.delete(oldest);
          }
          pendingFwEvents.set(event.id, event);
        }
      }
    };

    await register(firewall.onActivityCleared(clearPendingFwActivity));
    await register(() => {
      cleanupProgressBatch.dispose();
      uninstallProgressBatch.dispose();
      avProgressBatch.dispose();
      logFrame = cancelScheduledFrame(logFrame);
      pendingLogs.clear();
      clearPendingFwActivity();
    });

    await Promise.all([
      register(
        events.taskUpdated.listen(event => {
          flushLogs();
          tasks.applyUpdate(event.payload);
          prompt.observe(event.payload);
        })
      ),
      register(
        events.permissionsChanged.listen(event => {
          permissions.apply(event.payload);
          void localApps.load().catch(() => undefined);
        })
      ),
      register(events.taskLog.listen(event => pushLog(event.payload))),
      register(events.libraryChanged.listen(() => void library.load().catch(() => undefined))),
      register(events.localAppsChanged.listen(event => localApps.changed(event.payload.reason))),
      register(
        events.uninstallScanProgress.listen(event => {
          uninstallProgressBatch.push(event.payload);
        })
      ),
      register(events.cleanupScanProgress.listen(event => cleanupProgressBatch.push(event.payload))),
      register(
        events.cleanupChanged.listen(event => {
          cleanupProgressBatch.flush();
          cleanup.applySummary(event.payload);
        })
      ),
      register(events.monitorSample.listen(event => monitor.applySample(event.payload))),
      register(events.fanChanged.listen(event => monitor.applyFanChange(event.payload))),
      register(events.iphoneProgress.listen(event => iphone.pushProgress(event.payload))),
      register(events.securityChanged.listen(event => security.changed(event.payload))),
      register(events.avProgress.listen(event => avProgressBatch.push(event.payload))),
      register(
        events.avFinished.listen(event => {
          avProgressBatch.flush();
          security.applyFinished(event.payload);
        })
      ),
      register(events.startupAdded.listen(event => security.applyAdded(event.payload.items))),
      register(events.avSchedule.listen(() => void security.loadSchedule().catch(() => undefined))),
      register(events.appSignaturesChanged.listen(event => security.applySignatureChanges(event.payload.apps))),
      register(events.installScanned.listen(event => security.applyInstallScan(event.payload))),
      register(
        events.pasteBlocked.listen(event => {
          security.paste = event.payload;
        })
      ),
      register(events.firewallStatus.listen(event => firewall.applyStatus(event.payload))),
      register(events.firewallAlerts.listen(event => firewall.applyAlerts(event.payload.alerts))),
      register(
        events.firewallChanged.listen(event => {
          flushFwActivity();
          firewall.applyChanged(event.payload.what);
        })
      ),
      register(events.firewallActivity.listen(event => pushFwActivity(event.payload.events))),
      register(events.downloadDetected.listen(event => downloads.detected(event.payload))),
      register(events.downloadVerified.listen(event => downloads.verified(event.payload))),
      register(events.updatesChanged.listen(() => void updates.load().catch(() => undefined))),
      register(
        updates.listenRequested(error => {
          const description =
            error instanceof IpcError
              ? i18n.global.te(updateErrorKey(error))
                ? i18n.global.t(updateErrorKey(error))
                : error.message
              : error instanceof Error
                ? error.message
                : String(error);
          useToasts().push({
            tone: 'danger',
            title: i18n.global.t('errors.actionFailed'),
            description
          });
        })
      ),
      register(
        events.appstoreChanged.listen(event => {
          mas.changed(event.payload.reason);
          if (event.payload.reason !== 'region') void updates.load().catch(() => undefined);
        })
      ),
      register(
        events.catalogSynced.listen(event => {
          catalog.status = event.payload;
          catalog.revision += 1;
          void links.refresh();
          void names.refresh().catch(() => undefined);
          void catalog.loadCategories().catch(() => undefined);
        })
      ),
      register(
        events.envChanged.listen(event => {
          env.info = event.payload;
        })
      ),
      register(
        events.localeChanged.listen(() => {
          void settings.load().catch(() => undefined);
          void catalog.loadCategories().catch(() => undefined);
        })
      )
    ]);

    // Returning from System Settings: stop guidance waiting and read current permissions (06 §12.7).
    const onFocus = () => {
      void permissions.returned();
      void localApps.load().catch(() => undefined);
      // Homebrew or the command line tools may have just been installed in Terminal. Once Homebrew is found there is
      // nothing to wait for, so only a missing one is looked for again.
      if (env.info && !env.hasBrew) void env.detect().catch(() => undefined);
    };
    window.addEventListener('focus', onFocus);
    await register(() => window.removeEventListener('focus', onFocus));

    // Changing automatic checks or their schedule changes the next check time.
    await register(
      watch(
        () => [settings.value?.autoCheck, settings.value?.checkTime],
        (next, previous) => {
          if (previous.some(item => item !== undefined)) void updates.loadStatus().catch(() => undefined);
        }
      )
    );

    // Appearance: Rust sets the native appearance for every window; the main window also mirrors the choice as
    // data-theme, so it switches at once (and in browser mock mode, where there is no native appearance).
    await register(
      watch(
        () => settings.value?.appearance,
        appearance => applyThemePreference(appearance ?? 'dark')
      )
    );

    // Settings determine the startup route. Other regions load independently without blocking the first frame.
    await settings.load().catch(() => undefined);
    void Promise.allSettled([
      env.detect(),
      catalog.loadStatus(),
      catalog.loadCategories(),
      library.load(),
      localApps.load(),
      updates.load(),
      tasks.load(),
      permissions.refresh(),
      cleanup.loadSummary(),
      cleanup.loadRules(),
      iphone.refreshDevices(),
      security.loadOverview(),
      // The sidebar counts connections waiting for an answer.
      firewall.loadStatus().then(() => (firewall.installed ? firewall.loadAlerts() : undefined))
    ]);
  });
}

/** Permission overlay (06 §12.7): the guide capability permits only permission/language reads and permission-change events during guidance. */
export function startGuideState() {
  return useStateSubscriptions().start('guide', async register => {
    const permissions = usePermissionsStore();
    await register(events.permissionsChanged.listen(event => permissions.apply(event.payload)));
    await permissions.refresh().catch(() => undefined);
  });
}

/**
 * Menu-bar popover (06 §4.2): tray capability permits only installed, update, and task-queue commands.
 * Read only those three; catalog sync rereads previously queried names/icons without calling catalog status/category commands.
 */
export function startTrayState() {
  return useStateSubscriptions().start('tray', async register => {
    const library = useLibraryStore();
    const updates = useUpdatesStore();
    const tasks = useTasksStore();
    const names = useNamesStore();

    await Promise.all([
      register(events.taskUpdated.listen(event => tasks.applyUpdate(event.payload))),
      register(events.libraryChanged.listen(() => void library.load().catch(() => undefined))),
      register(events.updatesChanged.listen(() => void updates.load().catch(() => undefined))),
      register(events.catalogSynced.listen(() => void names.refresh().catch(() => undefined)))
    ]);
    await Promise.allSettled([library.load(), updates.load(), tasks.load()]);
  });
}

/**
 * Monitoring popover (monitor proposal §12): its capability allows only monitoring and fan commands,
 * so it reads nothing else; the page subscribes for the module Rust asks it to show.
 */
export function startMonitorPopoverState() {
  return useStateSubscriptions().start('monitor-popover', async register => {
    const monitor = useMonitorStore();
    await Promise.all([
      register(events.monitorSample.listen(event => monitor.applySample(event.payload))),
      register(events.fanChanged.listen(event => monitor.applyFanChange(event.payload)))
    ]);
  });
}

/**
 * Firewall question window (firewall plan §4.4): its capability allows only reading and answering waiting connections,
 * so it subscribes to the list Rust sends after every change and reads it once.
 */
export function startFirewallAlertState() {
  return useStateSubscriptions().start('firewall-alert', async register => {
    const firewall = useFirewallStore();
    await register(events.firewallAlerts.listen(event => firewall.applyAlerts(event.payload.alerts)));
    await firewall.loadAlerts().catch(() => undefined);
  });
}

/** Release subscriptions before recreating a window application. */
export function stopStateSubscriptions() {
  useStateSubscriptions().stopAll();
}
