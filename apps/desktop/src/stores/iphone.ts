import { computed, ref } from 'vue';
import { defineStore } from 'pinia';
import type {
  IphoneAppItem,
  IphoneBackupDomainEntry,
  IphoneBackupRepo,
  IphoneBackupSnapshot,
  IphoneBackupVerifyResult,
  IphoneBatteryHealth,
  IphoneCleanupPlan,
  IphoneCleanupResult,
  IphoneDeviceSummary,
  IphoneIpaPreflight,
  IphoneMessageExportFormat,
  IphoneMessageExportResult,
  IphoneMessageItem,
  IphoneMessageSource,
  IphoneMessagesOverview,
  IphoneOverview,
  IphonePhotoArchiveSummary,
  IphonePhotoExportMode,
  IphonePhotoExportResult,
  IphonePortForward,
  IphoneProgress,
  IphoneRingtoneBuildResult,
  IphoneSandboxFile,
  IphoneSyslogEntry
} from '@/ipc/bindings';
import { IpcError, commands, unwrap } from '@/ipc/client';
import { useSettingsStore } from './settings';

export type IphoneMode = 'device' | 'offline';

export interface IphoneSelectedThread {
  snapshotId: string;
  source: IphoneMessageSource;
  threadId: string;
}

function isBackupPasswordError(err: unknown): boolean {
  if (err instanceof IpcError) return err.code === 'E_IPHONE_BACKUP_PASSWORD';
  if (err && typeof err === 'object' && 'code' in err) {
    return (err as { code?: unknown }).code === 'E_IPHONE_BACKUP_PASSWORD';
  }
  return false;
}

export const useIphoneStore = defineStore('iphone', () => {
  const devices = ref<IphoneDeviceSummary[]>([]);
  const selectedUdid = ref<string | null>(null);
  const mode = ref<IphoneMode>('device');
  const offlineSnapshotId = ref<string | null>(null);

  const overview = ref<IphoneOverview | null>(null);
  const cleanupPlan = ref<IphoneCleanupPlan | null>(null);
  const cleanupDeepScannedUdid = ref<string | null>(null);
  const cleanupDeepAttemptedUdid = ref<string | null>(null);
  const cleanupScanning = ref(false);
  const lastCleanupResult = ref<IphoneCleanupResult | null>(null);

  const repos = ref<IphoneBackupRepo[]>([]);
  const snapshots = ref<IphoneBackupSnapshot[]>([]);
  const selectedSnapshotId = ref<string | null>(null);
  const domains = ref<IphoneBackupDomainEntry[]>([]);
  const lastVerify = ref<IphoneBackupVerifyResult | null>(null);

  // In-memory only per-snapshot passcodes for unlocked encrypted backups (never persisted to disk).
  const snapshotPasscodes = ref<Record<string, string>>({});
  const lockedSnapshotIds = ref<Set<string>>(new Set());

  const photos = ref<IphonePhotoArchiveSummary | null>(null);
  const photosLoading = ref(false);
  const photosError = ref<unknown>(null);
  const lastPhotoExport = ref<IphonePhotoExportResult | null>(null);

  const messages = ref<IphoneMessagesOverview | null>(null);
  const activeThreadKey = ref<IphoneSelectedThread | null>(null);
  const activeThreadItemsKey = ref<IphoneSelectedThread | null>(null);
  const activeThreadItems = ref<IphoneMessageItem[]>([]);
  const activeThreadError = ref<unknown>(null);
  const lastMessageExport = ref<IphoneMessageExportResult | null>(null);

  const apps = ref<IphoneAppItem[]>([]);
  const appsError = ref<unknown>(null);
  const sandboxBundleId = ref<string | null>(null);
  const sandboxFiles = ref<IphoneSandboxFile[]>([]);
  const sandboxError = ref<unknown>(null);
  const sandboxLoading = ref(false);
  const lastIpaPreflight = ref<IphoneIpaPreflight | null>(null);
  const lastRingtone = ref<IphoneRingtoneBuildResult | null>(null);

  const portForwards = ref<IphonePortForward[]>([]);
  const syslogs = ref<IphoneSyslogEntry[]>([]);
  const progress = ref<IphoneProgress | null>(null);
  const protocolLog = ref<IphoneProgress[]>([]);

  const loading = ref(false);
  const error = ref<unknown>(null);

  // Track the Settings backup/photo roots used on the last refresh so returning from `/settings/iphone`
  // after unmount reliably reloads repositories, snapshots, and photo archive status.
  const lastLoadedBackupRoot = ref<string | null | undefined>(undefined);
  const lastLoadedPhotoRoot = ref<string | null | undefined>(undefined);

  // Monotonic sequence counters to discard stale out-of-order async responses after target switches.
  let refreshSeq = 0;
  let deviceLoadSeq = 0;
  let cleanupScanSeq = 0;
  let cleanupDeepInFlight: {
    udid: string;
    seq: number;
    promise: Promise<IphoneCleanupPlan | null>;
  } | null = null;
  let photosLoadSeq = 0;
  let photosLoadingUdid: string | null = null;
  let sandboxLoadSeq = 0;
  let sandboxLoadedUdid: string | null = null;
  let snapshotLoadSeq = 0;
  let domainsLoadSeq = 0;
  let threadLoadSeq = 0;

  const activeDevice = computed(
    () => devices.value.find(d => d.udid === selectedUdid.value) ?? devices.value[0] ?? null
  );
  const activeSnapshot = computed(
    () => snapshots.value.find(s => s.id === selectedSnapshotId.value) ?? snapshots.value[0] ?? null
  );
  const offlineSnapshot = computed(
    () => snapshots.value.find(s => s.id === offlineSnapshotId.value) ?? snapshots.value[0] ?? null
  );
  const cleanupDeepScanned = computed(() =>
    Boolean(activeDevice.value && cleanupDeepScannedUdid.value === activeDevice.value.udid)
  );
  const cleanupDeepAttempted = computed(() =>
    Boolean(activeDevice.value && cleanupDeepAttemptedUdid.value === activeDevice.value.udid)
  );
  // Sidebar badge falls back to 0 until the user triggers a deep cleanup scan on the Cleanup tab.
  const directReclaimableBytes = computed(() =>
    cleanupDeepScanned.value ? (cleanupPlan.value?.directReclaimableBytes ?? 0) : 0
  );

  function clearDeviceState() {
    overview.value = null;
    cleanupPlan.value = null;
    cleanupDeepScannedUdid.value = null;
    cleanupDeepAttemptedUdid.value = null;
    cleanupScanning.value = false;
    cleanupDeepInFlight = null;
    lastCleanupResult.value = null;
    photos.value = null;
    photosLoading.value = false;
    photosLoadingUdid = null;
    photosError.value = null;
    lastPhotoExport.value = null;
    apps.value = [];
    appsError.value = null;
    sandboxBundleId.value = null;
    sandboxFiles.value = [];
    sandboxError.value = null;
    sandboxLoading.value = false;
    sandboxLoadedUdid = null;
    portForwards.value = [];
  }

  function normalizeSnapshotsLockState(list: IphoneBackupSnapshot[]): IphoneBackupSnapshot[] {
    return list.map(snap => (snapshotPasscodes.value[snap.id] ? { ...snap, locked: false } : snap));
  }

  function clearThreadState() {
    activeThreadKey.value = null;
    activeThreadItemsKey.value = null;
    activeThreadItems.value = [];
    activeThreadError.value = null;
  }

  function hasRootSettingsChanged(
    backupRoot: string | null | undefined,
    photoRoot: string | null | undefined
  ): boolean {
    if (lastLoadedBackupRoot.value === undefined && lastLoadedPhotoRoot.value === undefined) {
      return false;
    }
    return backupRoot !== lastLoadedBackupRoot.value || photoRoot !== lastLoadedPhotoRoot.value;
  }

  function isCurrentDevice(udid: string): boolean {
    return mode.value === 'device' && activeDevice.value?.udid === udid;
  }

  function getSnapshotPasscode(snapshotId: string): string | undefined {
    return snapshotPasscodes.value[snapshotId];
  }

  function markSnapshotLocked(snapshotId: string) {
    if (snapshotPasscodes.value[snapshotId]) {
      const rest = { ...snapshotPasscodes.value };
      delete rest[snapshotId];
      snapshotPasscodes.value = rest;
    }
    const next = new Set(lockedSnapshotIds.value);
    next.add(snapshotId);
    lockedSnapshotIds.value = next;
    const snap = snapshots.value.find(s => s.id === snapshotId);
    if (snap) snap.locked = true;
  }

  function markSnapshotUnlocked(snapshotId: string, passcode?: string) {
    if (passcode) {
      snapshotPasscodes.value = { ...snapshotPasscodes.value, [snapshotId]: passcode };
    }
    if (lockedSnapshotIds.value.has(snapshotId)) {
      const next = new Set(lockedSnapshotIds.value);
      next.delete(snapshotId);
      lockedSnapshotIds.value = next;
    }
    const snap = snapshots.value.find(s => s.id === snapshotId);
    if (snap) snap.locked = false;
  }

  function isSnapshotLocked(snapshotId: string): boolean {
    if (snapshotPasscodes.value[snapshotId]) return false;
    if (lockedSnapshotIds.value.has(snapshotId)) return true;
    const snap = snapshots.value.find(s => s.id === snapshotId);
    return Boolean(snap?.locked);
  }

  function pushProgress(ev: IphoneProgress) {
    progress.value = ev.done ? null : ev;
    protocolLog.value = [...protocolLog.value.slice(-49), ev];
  }

  /**
   * Best-effort preload for a snapshot during device refresh / mode switches:
   * if an encrypted backup requires a passcode, mark it locked and wait for user input
   * instead of failing the entire device refresh or mode switch.
   */
  async function preloadSnapshotSafe(snapshotId: string, seq = ++snapshotLoadSeq) {
    selectedSnapshotId.value = snapshotId;
    const snap = snapshots.value.find(s => s.id === snapshotId);
    if (!snap) return;
    const cachedPasscode = snapshotPasscodes.value[snapshotId];
    if (snap.locked && !cachedPasscode) {
      markSnapshotLocked(snapshotId);
      if (seq === snapshotLoadSeq && selectedSnapshotId.value === snapshotId) {
        domains.value = [];
        messages.value = null;
        clearThreadState();
      }
      return;
    }
    try {
      await loadBackupDomains(snapshotId, undefined, cachedPasscode);
    } catch (err) {
      if (isBackupPasswordError(err)) {
        markSnapshotLocked(snapshotId);
        if (seq === snapshotLoadSeq && selectedSnapshotId.value === snapshotId) {
          domains.value = [];
          messages.value = null;
          clearThreadState();
        }
        return;
      }
      throw err;
    }
    if (seq !== snapshotLoadSeq || selectedSnapshotId.value !== snapshotId) return;
    try {
      await loadMessagesOverview(snapshotId, cachedPasscode);
    } catch (err) {
      if (isBackupPasswordError(err)) {
        markSnapshotLocked(snapshotId);
        if (seq === snapshotLoadSeq && selectedSnapshotId.value === snapshotId) {
          messages.value = null;
          clearThreadState();
        }
        return;
      }
      throw err;
    }
  }

  async function refreshDevices() {
    const seq = ++refreshSeq;
    const settingsStore = useSettingsStore();
    lastLoadedBackupRoot.value = settingsStore.value?.iphoneBackupRoot ?? null;
    lastLoadedPhotoRoot.value = settingsStore.value?.iphonePhotoExportDir ?? null;
    loading.value = true;
    error.value = null;
    try {
      const [devs, backupRepos, rawSnaps] = await Promise.all([
        unwrap(commands.iphoneDevices()),
        unwrap(commands.iphoneBackupRepos()),
        unwrap(commands.iphoneBackupSnapshots())
      ]);
      if (seq !== refreshSeq) return;
      const snaps = normalizeSnapshotsLockState(rawSnaps);
      devices.value = devs;
      repos.value = backupRepos;
      snapshots.value = snaps;

      if (selectedUdid.value && !devs.some(d => d.udid === selectedUdid.value)) {
        selectedUdid.value = devs[0]?.udid ?? null;
        clearDeviceState();
      } else if (!selectedUdid.value && devs.length) {
        selectedUdid.value = devs[0]!.udid;
      }

      if (selectedSnapshotId.value && !snaps.some(s => s.id === selectedSnapshotId.value)) {
        selectedSnapshotId.value = snaps[0]?.id ?? null;
        domains.value = [];
        messages.value = null;
        clearThreadState();
      } else if (!selectedSnapshotId.value && snaps.length) {
        selectedSnapshotId.value = snaps[0]!.id;
      }
      if (!offlineSnapshotId.value && snaps.length) offlineSnapshotId.value = snaps[0]!.id;

      if (devs.length === 0 && snaps.length && selectedSnapshotId.value) {
        mode.value = 'offline';
        clearDeviceState();
        await preloadSnapshotSafe(selectedSnapshotId.value);
      } else if (mode.value === 'device' && activeDevice.value && activeDevice.value.state === 'connected') {
        await loadDeviceData(activeDevice.value.udid);
      } else if (snaps.length && selectedSnapshotId.value) {
        await preloadSnapshotSafe(selectedSnapshotId.value);
      } else {
        clearDeviceState();
      }
    } catch (err) {
      if (seq === refreshSeq) error.value = err;
    } finally {
      if (seq === refreshSeq) loading.value = false;
    }
  }

  async function selectDevice(udid: string) {
    refreshSeq++;
    loading.value = false;
    error.value = null;
    mode.value = 'device';
    selectedUdid.value = udid;
    // Immediately clear stale device data and invalidate any in-flight requests from the previous device.
    const seq = ++deviceLoadSeq;
    cleanupScanSeq++;
    photosLoadSeq++;
    sandboxLoadSeq++;
    clearDeviceState();
    const dev = devices.value.find(d => d.udid === udid);
    if (dev && dev.state === 'connected') {
      await loadDeviceData(udid, seq);
    }
  }

  async function enterOfflineBackup(snapshotId?: string) {
    refreshSeq++;
    loading.value = false;
    error.value = null;
    mode.value = 'offline';
    deviceLoadSeq++;
    cleanupScanSeq++;
    photosLoadSeq++;
    sandboxLoadSeq++;
    clearDeviceState();
    const target = snapshotId ?? offlineSnapshotId.value ?? snapshots.value[0]?.id ?? null;
    offlineSnapshotId.value = target;
    selectedSnapshotId.value = target;
    if (target) {
      await preloadSnapshotSafe(target);
    }
  }

  async function loadDeviceData(udid: string, seq = ++deviceLoadSeq) {
    cleanupScanSeq++;
    cleanupDeepInFlight = null;
    cleanupDeepScannedUdid.value = null;
    cleanupDeepAttemptedUdid.value = null;
    cleanupScanning.value = false;
    photosLoadSeq++;
    photosLoading.value = false;
    photosLoadingUdid = null;
    photos.value = null;
    photosError.value = null;
    appsError.value = null;
    sandboxLoadSeq++;
    sandboxBundleId.value = null;
    sandboxFiles.value = [];
    sandboxError.value = null;
    sandboxLoading.value = false;
    sandboxLoadedUdid = null;

    // Initial load stays fast: shallow cleanup scan only, photos and sandbox files are loaded
    // lazily when visiting their tabs, and snapshot preloading runs in parallel with device IPC.
    const appsPromise = unwrap(commands.iphoneAppsList(udid)).then(
      list => ({ ok: true as const, list }),
      err => ({ ok: false as const, err })
    );
    const snapshotPreload = selectedSnapshotId.value
      ? preloadSnapshotSafe(selectedSnapshotId.value)
      : Promise.resolve();
    let ov: IphoneOverview;
    let plan: IphoneCleanupPlan;
    let appResult: { ok: true; list: IphoneAppItem[] } | { ok: false; err: unknown };
    let forwards: IphonePortForward[];
    let logs: IphoneSyslogEntry[];
    try {
      [ov, plan, appResult, forwards, logs] = await Promise.all([
        unwrap(commands.iphoneOverview(udid)),
        unwrap(commands.iphoneCleanupScan(udid, false)),
        appsPromise,
        unwrap(commands.iphonePortForwards(udid)),
        unwrap(commands.iphoneSyslogList())
      ]);
    } catch (err) {
      void snapshotPreload.catch(() => undefined);
      if (seq === deviceLoadSeq && isCurrentDevice(udid)) {
        error.value = err;
      }
      throw err;
    }
    // Drop stale response if user switched devices or entered offline mode mid-flight.
    if (seq !== deviceLoadSeq || !isCurrentDevice(udid)) return;

    error.value = null;
    overview.value = ov;
    cleanupPlan.value = plan;
    if (appResult.ok) {
      apps.value = appResult.list;
      appsError.value = null;
    } else {
      apps.value = [];
      appsError.value = appResult.err;
    }
    portForwards.value = forwards;
    syslogs.value = logs;

    await snapshotPreload;
  }

  async function loadPhotos(expectedUdid?: string, options?: { force?: boolean }) {
    const udid = expectedUdid ?? activeDevice.value?.udid;
    if (!udid || !isCurrentDevice(udid)) return null;
    if (!options?.force && photosLoading.value && photosLoadingUdid === udid) return null;
    const settingsStore = useSettingsStore();
    lastLoadedPhotoRoot.value = settingsStore.value?.iphonePhotoExportDir ?? null;
    const seq = ++photosLoadSeq;
    photosLoadingUdid = udid;
    photosLoading.value = true;
    photosError.value = null;
    try {
      const summary = await unwrap(commands.iphonePhotosList(udid));
      if (seq !== photosLoadSeq || !isCurrentDevice(udid)) return null;
      photos.value = summary;
      photosError.value = null;
      return summary;
    } catch (err) {
      if (seq === photosLoadSeq && isCurrentDevice(udid)) {
        photos.value = null;
        photosError.value = err;
      }
      return null;
    } finally {
      if (seq === photosLoadSeq) {
        photosLoading.value = false;
        photosLoadingUdid = null;
      }
    }
  }

  async function recordBattery(reading: IphoneBatteryHealth, expectedUdid?: string) {
    const udid = expectedUdid ?? activeDevice.value?.udid;
    if (!udid || !isCurrentDevice(udid)) return null;
    const point = await unwrap(commands.iphoneBatteryRecord(udid, reading));
    if (isCurrentDevice(udid) && overview.value?.device.udid === udid) {
      overview.value.batteryHistory = [...overview.value.batteryHistory, point];
    }
    return point;
  }

  async function rescanCleanup(deep = true, expectedUdid?: string, options?: { force?: boolean }) {
    const udid = expectedUdid ?? activeDevice.value?.udid;
    if (!udid || !isCurrentDevice(udid)) return null;
    if (deep && !options?.force && cleanupDeepInFlight?.udid === udid && cleanupDeepInFlight.seq === cleanupScanSeq) {
      return cleanupDeepInFlight.promise;
    }
    const seq = ++cleanupScanSeq;
    if (deep) {
      cleanupDeepAttemptedUdid.value = udid;
      cleanupScanning.value = true;
    }
    const task = (async () => {
      try {
        const plan = await unwrap(commands.iphoneCleanupScan(udid, deep));
        if (seq !== cleanupScanSeq || !isCurrentDevice(udid)) return null;
        cleanupPlan.value = plan;
        if (deep) cleanupDeepScannedUdid.value = udid;
        return plan;
      } finally {
        if (deep && seq === cleanupScanSeq) {
          cleanupScanning.value = false;
          if (cleanupDeepInFlight?.seq === seq) {
            cleanupDeepInFlight = null;
          }
        }
      }
    })();
    if (deep) {
      cleanupDeepInFlight = { udid, seq, promise: task };
    }
    return task;
  }

  async function runCleanup(categoryIds: string[], expectedUdid?: string) {
    const udid = expectedUdid ?? activeDevice.value?.udid;
    if (!udid || !isCurrentDevice(udid)) return null;
    const hasCurrentDeepInFlight = cleanupDeepInFlight?.udid === udid && cleanupDeepInFlight.seq === cleanupScanSeq;
    if (cleanupDeepScannedUdid.value !== udid || hasCurrentDeepInFlight) {
      await rescanCleanup(true, udid);
      if (!isCurrentDevice(udid)) return null;
    }
    const res = await unwrap(commands.iphoneCleanupExecute(udid, categoryIds));
    if (!isCurrentDevice(udid)) return res;
    lastCleanupResult.value = res;
    await rescanCleanup(true, udid, { force: true });
    if (isCurrentDevice(udid)) {
      devices.value = await unwrap(commands.iphoneDevices());
    }
    return res;
  }

  async function startBackup(full: boolean, encrypted: boolean, expectedUdid?: string) {
    const udid = expectedUdid ?? activeDevice.value?.udid;
    if (!udid || !isCurrentDevice(udid)) return null;
    const startedMode = mode.value;
    const startedSnapshotId = selectedSnapshotId.value;
    const path = await unwrap(commands.iphoneBackupStart(udid, full, encrypted));
    const refreshed = normalizeSnapshotsLockState(await unwrap(commands.iphoneBackupSnapshots()));
    snapshots.value = refreshed;

    // Match the actually completed snapshot by returned `backupPath` + `udid` instead of assuming `snapshots[0]`.
    const norm = (p: string) => p.replace(/\/+$/, '');
    const targetPath = norm(path);
    const completedSnap =
      refreshed.find(s => norm(s.backupPath) === targetPath && s.udid === udid) ??
      refreshed.find(s => norm(s.backupPath) === targetPath) ??
      refreshed.find(s => s.udid === udid);

    // Only switch UI selection if the user did NOT switch devices, enter offline mode, or pick
    // another snapshot while the backup was running — and always route through `selectSnapshot` so
    // stale domains/messages/thread items are cleanly cleared.
    const contextStillValid =
      mode.value === startedMode && isCurrentDevice(udid) && selectedSnapshotId.value === startedSnapshotId;

    if (completedSnap && contextStillValid) {
      await selectSnapshot(completedSnap.id);
    }
    return path;
  }

  /**
   * Switch active snapshot cleanly: immediately clears stale domains/messages/thread items from
   * any previous snapshot and invalidates in-flight snapshot requests.
   */
  async function selectSnapshot(snapshotId: string) {
    const seq = ++snapshotLoadSeq;
    domainsLoadSeq++;
    threadLoadSeq++;
    selectedSnapshotId.value = snapshotId;
    domains.value = [];
    messages.value = null;
    clearThreadState();
    lastVerify.value = null;
    await preloadSnapshotSafe(snapshotId, seq);
  }

  async function unlockSnapshot(snapshotId: string, passcode: string) {
    const trimmed = passcode;
    await loadBackupDomains(snapshotId, undefined, trimmed);
    if (selectedSnapshotId.value !== snapshotId) return;
    await loadMessagesOverview(snapshotId, trimmed);
    markSnapshotUnlocked(snapshotId, trimmed);
  }

  async function loadBackupDomains(snapshotId: string, query?: string, passcode?: string) {
    selectedSnapshotId.value = snapshotId;
    const snap = snapshots.value.find(s => s.id === snapshotId);
    if (!snap) return;
    const seq = ++domainsLoadSeq;
    const effectivePasscode = passcode ?? snapshotPasscodes.value[snapshotId] ?? null;
    try {
      const list = await unwrap(commands.iphoneBackupDomains(snap.backupPath, effectivePasscode, query ?? null));
      if (seq !== domainsLoadSeq || selectedSnapshotId.value !== snapshotId) return;
      domains.value = list;
      markSnapshotUnlocked(snapshotId, effectivePasscode ?? undefined);
    } catch (err) {
      if (isBackupPasswordError(err)) {
        markSnapshotLocked(snapshotId);
        if (seq === domainsLoadSeq && selectedSnapshotId.value === snapshotId) {
          domains.value = [];
        }
      }
      throw err;
    }
  }

  async function verifySnapshot(snapshotId: string, passcode?: string) {
    const snap = snapshots.value.find(s => s.id === snapshotId);
    if (!snap) return null;
    const effectivePasscode = passcode ?? snapshotPasscodes.value[snapshotId] ?? null;
    const res = await unwrap(commands.iphoneBackupVerify(snap.id, snap.backupPath, effectivePasscode));
    if (selectedSnapshotId.value === snapshotId) {
      lastVerify.value = res;
    }
    // Only mark the snapshot verified when verification actually passed (`res.ok === true`).
    snap.verifiedAt = res.ok ? res.verifiedAt : null;
    if (effectivePasscode) markSnapshotUnlocked(snapshotId, effectivePasscode);
    return res;
  }

  async function extractDomain(snapshotId: string, domain: string, destDir: string, passcode?: string) {
    const snap = snapshots.value.find(s => s.id === snapshotId);
    if (!snap) return 0;
    const effectivePasscode = passcode ?? snapshotPasscodes.value[snapshotId] ?? null;
    const count = await unwrap(commands.iphoneBackupExtract(snap.backupPath, effectivePasscode, domain, null, destDir));
    if (effectivePasscode) markSnapshotUnlocked(snapshotId, effectivePasscode);
    return count;
  }

  async function exportPhotos(
    photoIds: string[],
    exportMode: IphonePhotoExportMode,
    destDir?: string,
    expectedUdid?: string
  ) {
    const udid = expectedUdid ?? activeDevice.value?.udid;
    if (!udid || !isCurrentDevice(udid)) return null;
    const res = await unwrap(commands.iphonePhotosExport(udid, photoIds, exportMode, destDir ?? null));
    if (!isCurrentDevice(udid)) return res;
    lastPhotoExport.value = res;
    await loadPhotos(udid);
    return res;
  }

  async function loadMessagesOverview(snapshotId: string, passcode?: string) {
    const snap = snapshots.value.find(s => s.id === snapshotId);
    if (!snap) return;
    const seq = ++snapshotLoadSeq;
    const effectivePasscode = passcode ?? snapshotPasscodes.value[snapshotId] ?? null;
    try {
      const ov = await unwrap(
        commands.iphoneMessagesOverview(snap.id, snap.backupPath, snap.createdAt, effectivePasscode)
      );
      if (seq !== snapshotLoadSeq || selectedSnapshotId.value !== snapshotId) return;
      messages.value = ov;
      markSnapshotUnlocked(snapshotId, effectivePasscode ?? undefined);
      // Preserve the user's current `(snapshotId, source, threadId)` selection when refreshing the
      // same snapshot; only fall back to `threads[0]` if no valid thread is selected yet.
      const prev = activeThreadKey.value;
      const preserved =
        prev && prev.snapshotId === snap.id
          ? ov.threads.find(th => th.source === prev.source && th.id === prev.threadId)
          : undefined;
      const target = preserved ?? ov.threads[0] ?? null;
      if (target) {
        await loadThread(snap.id, target.source, target.id, effectivePasscode ?? undefined);
      } else {
        clearThreadState();
      }
    } catch (err) {
      if (isBackupPasswordError(err)) {
        markSnapshotLocked(snapshotId);
        if (seq === snapshotLoadSeq && selectedSnapshotId.value === snapshotId) {
          messages.value = null;
          clearThreadState();
        }
      }
      throw err;
    }
  }

  async function loadThread(snapshotId: string, source: IphoneMessageSource, threadId: string, passcode?: string) {
    const snap = snapshots.value.find(s => s.id === snapshotId);
    if (!snap) return;
    const seq = ++threadLoadSeq;
    const targetKey: IphoneSelectedThread = { snapshotId, source, threadId };
    // Bind selection immediately and clear prior thread items BEFORE awaiting IPC so failed or
    // slow switches can NEVER display stale messages from a previous conversation.
    activeThreadKey.value = targetKey;
    activeThreadItemsKey.value = null;
    activeThreadItems.value = [];
    activeThreadError.value = null;

    const effectivePasscode = passcode ?? snapshotPasscodes.value[snapshotId] ?? null;
    try {
      const items = await unwrap(commands.iphoneMessagesThread(snap.backupPath, effectivePasscode, source, threadId));
      if (
        seq !== threadLoadSeq ||
        selectedSnapshotId.value !== snapshotId ||
        activeThreadKey.value?.snapshotId !== targetKey.snapshotId ||
        activeThreadKey.value?.source !== targetKey.source ||
        activeThreadKey.value?.threadId !== targetKey.threadId
      ) {
        return;
      }
      activeThreadItems.value = items;
      activeThreadItemsKey.value = targetKey;
      activeThreadError.value = null;
    } catch (err) {
      if (
        seq === threadLoadSeq &&
        selectedSnapshotId.value === snapshotId &&
        activeThreadKey.value?.snapshotId === targetKey.snapshotId &&
        activeThreadKey.value?.source === targetKey.source &&
        activeThreadKey.value?.threadId === targetKey.threadId
      ) {
        activeThreadItems.value = [];
        activeThreadItemsKey.value = null;
        activeThreadError.value = err;
      }
      throw err;
    }
  }

  async function exportMessages(
    snapshotId: string,
    source: IphoneMessageSource,
    threadId: string,
    title: string,
    format: IphoneMessageExportFormat,
    outputPath: string,
    includeSourceHeader: boolean,
    passcode?: string
  ) {
    const snap = snapshots.value.find(s => s.id === snapshotId);
    if (!snap) return null;
    const effectivePasscode = passcode ?? snapshotPasscodes.value[snapshotId] ?? null;
    const res = await unwrap(
      commands.iphoneMessagesExport({
        backupPath: snap.backupPath,
        passcode: effectivePasscode,
        source,
        threadId,
        title,
        deviceName: snap.deviceName,
        backupAt: snap.createdAt,
        format,
        outputPath,
        includeSourceHeader
      })
    );
    if (selectedSnapshotId.value === snapshotId) {
      lastMessageExport.value = res;
    }
    return res;
  }

  async function loadSandbox(bundleId: string, expectedUdid?: string, options?: { force?: boolean }) {
    const udid = expectedUdid ?? activeDevice.value?.udid;
    if (!udid || !isCurrentDevice(udid)) return;
    if (
      !options?.force &&
      sandboxLoadedUdid === udid &&
      sandboxBundleId.value === bundleId &&
      !sandboxError.value &&
      (sandboxLoading.value || sandboxFiles.value.length > 0)
    ) {
      return;
    }
    const seq = ++sandboxLoadSeq;
    sandboxLoadedUdid = udid;
    sandboxBundleId.value = bundleId;
    sandboxFiles.value = [];
    sandboxError.value = null;
    sandboxLoading.value = true;
    try {
      const list = await unwrap(commands.iphoneSandboxList(udid, bundleId, 'Documents'));
      if (seq !== sandboxLoadSeq || !isCurrentDevice(udid)) return;
      sandboxFiles.value = list;
      sandboxError.value = null;
    } catch (err) {
      if (seq === sandboxLoadSeq && isCurrentDevice(udid)) {
        sandboxFiles.value = [];
        sandboxError.value = err;
      }
    } finally {
      if (seq === sandboxLoadSeq) sandboxLoading.value = false;
    }
  }

  async function uninstallApp(bundleId: string, expectedUdid?: string): Promise<boolean> {
    const udid = expectedUdid ?? activeDevice.value?.udid;
    if (!udid || !isCurrentDevice(udid)) return false;
    await unwrap(commands.iphoneAppUninstall(udid, bundleId));
    if (isCurrentDevice(udid)) {
      apps.value = await unwrap(commands.iphoneAppsList(udid));
      if (
        sandboxBundleId.value === bundleId ||
        (sandboxBundleId.value && !apps.value.some(a => a.fileSharing && a.bundleId === sandboxBundleId.value))
      ) {
        sandboxLoadSeq++;
        sandboxLoadedUdid = null;
        sandboxBundleId.value = null;
        sandboxFiles.value = [];
        sandboxError.value = null;
        sandboxLoading.value = false;
        const nextShared = apps.value.find(a => a.fileSharing);
        if (nextShared) {
          void loadSandbox(nextShared.bundleId, udid);
        }
      }
    }
    return true;
  }

  async function preflightIpa(ipaPath: string) {
    const res = await unwrap(commands.iphoneIpaPreflight(ipaPath, activeDevice.value?.udid ?? null));
    lastIpaPreflight.value = res;
    return res;
  }

  async function buildRingtone(sourcePath: string, name: string, durationSecs: number | null) {
    const res = await unwrap(commands.iphoneRingtoneBuild(sourcePath, name, durationSecs));
    lastRingtone.value = res;
    return res;
  }

  async function addPortForward(label: string, localPort: number, devicePort: number) {
    const udid = activeDevice.value?.udid;
    if (!udid || !isCurrentDevice(udid)) return null;
    const item = await unwrap(commands.iphonePortForwardAdd(udid, label, localPort, devicePort));
    if (isCurrentDevice(udid)) {
      portForwards.value = [item, ...portForwards.value];
    }
    return item;
  }

  async function removePortForward(id: string) {
    await unwrap(commands.iphonePortForwardRemove(id));
    portForwards.value = portForwards.value.filter(p => p.id !== id);
  }

  async function clearSyslog() {
    await unwrap(commands.iphoneSyslogClear());
    syslogs.value = [];
  }

  return {
    devices,
    selectedUdid,
    mode,
    offlineSnapshotId,
    overview,
    cleanupPlan,
    cleanupDeepScanned,
    cleanupDeepAttempted,
    cleanupScanning,
    lastCleanupResult,
    repos,
    snapshots,
    selectedSnapshotId,
    domains,
    lastVerify,
    photos,
    photosLoading,
    photosError,
    lastPhotoExport,
    messages,
    activeThreadKey,
    activeThreadItemsKey,
    activeThreadItems,
    activeThreadError,
    lastMessageExport,
    apps,
    appsError,
    sandboxBundleId,
    sandboxFiles,
    sandboxError,
    sandboxLoading,
    lastIpaPreflight,
    lastRingtone,
    portForwards,
    syslogs,
    progress,
    protocolLog,
    loading,
    error,
    activeDevice,
    activeSnapshot,
    offlineSnapshot,
    directReclaimableBytes,
    hasRootSettingsChanged,
    getSnapshotPasscode,
    isSnapshotLocked,
    pushProgress,
    refreshDevices,
    selectDevice,
    enterOfflineBackup,
    loadPhotos,
    recordBattery,
    rescanCleanup,
    runCleanup,
    startBackup,
    selectSnapshot,
    unlockSnapshot,
    loadBackupDomains,
    verifySnapshot,
    extractDomain,
    exportPhotos,
    loadMessagesOverview,
    loadThread,
    exportMessages,
    loadSandbox,
    uninstallApp,
    preflightIpa,
    buildRingtone,
    addPortForward,
    removePortForward,
    clearSyslog
  };
});
