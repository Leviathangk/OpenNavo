// Simulated iPhone Manager IPC commands for browser mode (`pnpm dev:web`) and component tests.
// Supports ?mock=iphone-usb2, ?mock=iphone-trust, ?mock=iphone-empty, ?mock=iphone-offline.
import { events as ipcEvents } from '../bindings';
import type {
  IphoneAppItem,
  IphoneBackupDomainEntry,
  IphoneBackupFileEntry,
  IphoneBackupRepo,
  IphoneBackupSnapshot,
  IphoneBackupVerifyResult,
  IphoneBatteryHealth,
  IphoneBatteryPoint,
  IphoneCleanupPlan,
  IphoneCleanupResult,
  IphoneDeviceSummary,
  IphoneIpaPreflight,
  IphoneMessageExportFormat,
  IphoneMessageExportResult,
  IphoneMessageItem,
  IphoneMessagesOverview,
  IphoneOverview,
  IphonePhotoArchiveSummary,
  IphonePhotoExportMode,
  IphonePhotoExportResult,
  IphonePhotoPreviewResult,
  IphonePhotoThumbRequest,
  IphonePortForward,
  IphoneRingtoneBuildResult,
  IphoneSandboxFile,
  IphoneSyslogEntry
} from '../bindings';
import type { AppSettings } from '../client';

const GB = 1_000_000_000;
const MB = 1_000_000;
const DAY = 86_400;

export interface IphoneMockOptions {
  flags: ReadonlySet<string>;
  settings: () => AppSettings;
}

export function createIphoneMock({ flags, settings }: IphoneMockOptions) {
  const now = Math.floor(Date.now() / 1000);
  const udidPrimary = '00008140-001A2B3C4D5E6F00';
  const udidIpad = '00008130-009B8A7C6D5E4F00';

  const primarySlow = flags.has('iphone-usb2');
  const needsTrust = flags.has('iphone-trust');
  const isEmpty = flags.has('iphone-empty');
  const isOffline = flags.has('iphone-offline');
  const primaryLocked = flags.has('iphone-locked');

  const devices: IphoneDeviceSummary[] =
    isEmpty || isOffline
      ? []
      : [
          {
            udid: udidPrimary,
            name: 'iPhone 16 Pro',
            productType: 'iPhone17,1',
            modelName: 'iPhone 16 Pro',
            chip: 'A18 Pro',
            iosVersion: '18.4',
            buildVersion: '22E240',
            capacityBytes: 256 * GB,
            availableBytes: Math.round(41.2 * GB),
            systemDataBytes: Math.round(38.4 * GB),
            connection: 'usb',
            usbSpeed: primarySlow ? 'usb2_slow' : 'usb3_fast',
            usbSpeedMbps: primarySlow ? 480 : 10_000,
            supportsUsb3: true,
            state: needsTrust ? 'needs_trust' : 'connected',
            batteryPercent: 84,
            isCharging: true,
            wifiSyncEnabled: true,
            icloudPhotosEnabled: true,
            lastBackupAt: now - DAY,
            directReclaimableBytes: 0
          },
          {
            udid: udidIpad,
            name: 'iPad mini (A17 Pro)',
            productType: 'iPad16,1',
            modelName: 'iPad mini (A17 Pro)',
            chip: 'A17 Pro',
            iosVersion: '18.4',
            buildVersion: '22E240',
            capacityBytes: 128 * GB,
            availableBytes: Math.round(63.8 * GB),
            systemDataBytes: Math.round(12.2 * GB),
            connection: 'wifi',
            usbSpeed: 'wifi',
            usbSpeedMbps: 680,
            supportsUsb3: true,
            state: 'connected',
            batteryPercent: 67,
            isCharging: false,
            wifiSyncEnabled: true,
            icloudPhotosEnabled: true,
            lastBackupAt: now - 14 * DAY,
            directReclaimableBytes: 0
          }
        ];

  const batteryHistory: Record<string, IphoneBatteryPoint[]> = {
    [udidPrimary]: [
      {
        recordedAt: now - 300 * DAY,
        cycleCount: 12,
        nominalMah: 3590,
        designMah: 3582,
        healthPercent: 100.0,
        currentPercent: 92
      },
      {
        recordedAt: now - 210 * DAY,
        cycleCount: 58,
        nominalMah: 3542,
        designMah: 3582,
        healthPercent: 98.9,
        currentPercent: 78
      },
      {
        recordedAt: now - 120 * DAY,
        cycleCount: 96,
        nominalMah: 3495,
        designMah: 3582,
        healthPercent: 97.6,
        currentPercent: 81
      },
      {
        recordedAt: now - 45 * DAY,
        cycleCount: 128,
        nominalMah: 3460,
        designMah: 3582,
        healthPercent: 96.6,
        currentPercent: 64
      },
      {
        recordedAt: now - 2 * DAY,
        cycleCount: 148,
        nominalMah: 3432,
        designMah: 3582,
        healthPercent: 95.8,
        currentPercent: 84
      }
    ],
    [udidIpad]: [
      {
        recordedAt: now - 60 * DAY,
        cycleCount: 14,
        nominalMah: 5078,
        designMah: 5078,
        healthPercent: 100.0,
        currentPercent: 67
      }
    ]
  };

  let snapshots: IphoneBackupSnapshot[] = isEmpty
    ? []
    : [
        {
          id: 'on:iphone16-latest',
          udid: udidPrimary,
          deviceName: 'iPhone 16 Pro',
          iosVersion: '18.4',
          createdAt: now - DAY,
          sizeBytes: Math.round(44.6 * GB),
          encrypted: true,
          locked: primaryLocked,
          source: 'opennavo',
          repoPath: '/Volumes/Samsung_T7/OpenNavo-iOS-Backups',
          backupPath: '/Volumes/Samsung_T7/OpenNavo-iOS-Backups/00008140-001A2B3C4D5E6F00',
          fileCount: 68_412,
          verifiedAt: now - DAY
        },
        {
          id: 'on:iphone16-ios183',
          udid: udidPrimary,
          deviceName: 'iPhone 16 Pro',
          iosVersion: '18.3.1',
          createdAt: now - 12 * DAY,
          sizeBytes: Math.round(42.1 * GB),
          encrypted: true,
          locked: true,
          source: 'opennavo',
          repoPath: '/Volumes/Samsung_T7/OpenNavo-iOS-Backups',
          backupPath: '/Volumes/Samsung_T7/OpenNavo-iOS-Backups/00008140-ios183',
          fileCount: 65_108,
          verifiedAt: now - 12 * DAY
        },
        {
          id: 'on:ipad-mini',
          udid: udidIpad,
          deviceName: 'iPad mini (A17 Pro)',
          iosVersion: '18.4',
          createdAt: now - 14 * DAY,
          sizeBytes: Math.round(19.8 * GB),
          encrypted: true,
          locked: false,
          source: 'opennavo',
          repoPath: '/Volumes/Samsung_T7/OpenNavo-iOS-Backups',
          backupPath: '/Volumes/Samsung_T7/OpenNavo-iOS-Backups/00008130-009B8A7C6D5E4F00',
          fileCount: 28_904,
          verifiedAt: now - 14 * DAY
        },
        {
          id: 'finder:iphone14-archive',
          udid: '00008120-LEGACYARCHIVE',
          deviceName: 'iPhone 14 Pro',
          iosVersion: '17.6.1',
          createdAt: now - 180 * DAY,
          sizeBytes: Math.round(118.4 * GB),
          encrypted: true,
          locked: true,
          source: 'finder',
          repoPath: '~/Library/Application Support/MobileSync/Backup',
          backupPath: '~/Library/Application Support/MobileSync/Backup/00008120-LEGACYARCHIVE',
          fileCount: 112_450,
          verifiedAt: null
        }
      ];

  const domains: IphoneBackupDomainEntry[] = [
    {
      domain: 'CameraRollDomain',
      kind: 'photos',
      itemCount: 4286,
      sizeBytes: Math.round(78.2 * GB),
      samplePaths: ['Media/DCIM/104APPLE/IMG_4912.HEIC', 'Media/DCIM/104APPLE/IMG_4910.MOV']
    },
    {
      domain: 'HomeDomain',
      kind: 'messages_and_system',
      itemCount: 16_123,
      sizeBytes: Math.round(6.42 * GB),
      samplePaths: ['Library/SMS/sms.db', 'Library/CallHistoryDB/CallHistory.storedata', 'Library/Voicemail/1.m4a']
    },
    {
      domain: 'AppDomainGroup-group.net.whatsapp.WhatsApp.shared',
      kind: 'whatsapp',
      itemCount: 6340,
      sizeBytes: Math.round(4.18 * GB),
      samplePaths: ['ChatStorage.sqlite', 'Message/Media/IMG-20261211.jpg']
    },
    {
      domain: 'AppDomain-com.goodnotesapp.x',
      kind: 'app',
      itemCount: 128,
      sizeBytes: Math.round(1.92 * GB),
      samplePaths: ['Documents/Architecture-2026.goodnotes', 'Documents/Apple-HIG-Notes.pdf']
    },
    {
      domain: 'AppDomain-com.tencent.xin',
      kind: 'app',
      itemCount: 9420,
      sizeBytes: Math.round(34.6 * GB),
      samplePaths: ['Documents/MM.sqlite']
    }
  ];

  let photos: IphonePhotoArchiveSummary['items'] = [
    {
      id: 'p1',
      remotePath: '/DCIM/104APPLE/IMG_4915_ProRes.MOV',
      filename: 'IMG_4915_ProRes.MOV',
      kind: 'video',
      sizeBytes: Math.round(3.42 * GB),
      capturedAt: now - 3600,
      archived: false,
      icloudOnly: false,
      hasEditPair: false,
      width: 3840,
      height: 2160
    },
    {
      id: 'p2',
      remotePath: '/DCIM/104APPLE/IMG_4912.HEIC',
      filename: 'IMG_4912.HEIC',
      kind: 'live_photo',
      sizeBytes: Math.round(8.6 * MB),
      capturedAt: now - 7200,
      archived: false,
      icloudOnly: false,
      hasEditPair: true,
      width: 4032,
      height: 3024
    },
    {
      id: 'p3',
      remotePath: '/DCIM/104APPLE/IMG_4910.MOV',
      filename: 'IMG_4910.MOV',
      kind: 'video',
      sizeBytes: Math.round(1.43 * GB),
      capturedAt: now - DAY,
      archived: false,
      icloudOnly: false,
      hasEditPair: false,
      width: 3840,
      height: 2160
    },
    {
      id: 'p4',
      remotePath: '/DCIM/104APPLE/IMG_4901.HEIC',
      filename: 'IMG_4901.HEIC',
      kind: 'photo',
      sizeBytes: 0,
      capturedAt: now - 2 * DAY,
      archived: false,
      icloudOnly: true,
      hasEditPair: false,
      width: 4032,
      height: 3024
    },
    {
      id: 'p5',
      remotePath: '/DCIM/104APPLE/IMG_4898.DNG',
      filename: 'IMG_4898.DNG',
      kind: 'pro_raw',
      sizeBytes: Math.round(56.4 * MB),
      capturedAt: now - 3 * DAY,
      archived: false,
      icloudOnly: false,
      hasEditPair: false,
      width: 8064,
      height: 6048
    },
    {
      id: 'p6',
      remotePath: '/DCIM/104APPLE/IMG_4850.HEIC',
      filename: 'IMG_4850.HEIC',
      kind: 'live_photo',
      sizeBytes: Math.round(7.1 * MB),
      capturedAt: now - 10 * DAY,
      archived: true,
      icloudOnly: false,
      hasEditPair: false,
      width: 4032,
      height: 3024
    }
  ];

  const mockIconSvg = (bg: string, label: string) =>
    `data:image/svg+xml;utf8,${encodeURIComponent(
      `<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64"><rect width="64" height="64" rx="14" fill="${bg}"/><text x="32" y="40" text-anchor="middle" font-family="sans-serif" font-size="24" font-weight="700" fill="#fff">${label}</text></svg>`
    )}`;

  const mockThumbSvg = (from: string, to: string, label: string) =>
    `data:image/svg+xml;utf8,${encodeURIComponent(
      `<svg xmlns="http://www.w3.org/2000/svg" width="320" height="240" viewBox="0 0 320 240"><defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="${from}"/><stop offset="100%" stop-color="${to}"/></linearGradient></defs><rect width="320" height="240" fill="url(#g)"/><circle cx="240" cy="68" r="24" fill="rgba(255,255,255,0.28)"/><path d="M0 190 L95 118 L175 168 L235 130 L320 192 L320 240 L0 240 Z" fill="rgba(0,0,0,0.22)"/><text x="16" y="220" font-family="sans-serif" font-size="13" fill="rgba(255,255,255,0.85)">${label}</text></svg>`
    )}`;

  let apps: IphoneAppItem[] = [
    {
      bundleId: 'com.tencent.xin',
      name: 'WeChat',
      version: '8.0.56',
      binaryBytes: Math.round(0.72 * GB),
      dataBytes: Math.round(34.6 * GB),
      fileSharing: false,
      inAppCacheHint: 'Me > Settings > General > Storage > Cache',
      iconPath: mockIconSvg('#07C160', 'W')
    },
    {
      bundleId: 'com.firecore.infuse',
      name: 'Infuse 8',
      version: '8.1.2',
      binaryBytes: Math.round(0.19 * GB),
      dataBytes: Math.round(22.8 * GB),
      fileSharing: true,
      inAppCacheHint: null,
      iconPath: mockIconSvg('#F97316', 'I')
    },
    {
      bundleId: 'com.xingin.discover',
      name: 'Xiaohongshu',
      version: '8.52.0',
      binaryBytes: Math.round(0.34 * GB),
      dataBytes: Math.round(11.4 * GB),
      fileSharing: false,
      inAppCacheHint: 'Me > Settings > General > Clear Cache',
      iconPath: mockIconSvg('#FF2442', 'X')
    },
    {
      bundleId: 'tv.danmaku.bilianime',
      name: 'Bilibili',
      version: '8.26.0',
      binaryBytes: Math.round(0.51 * GB),
      dataBytes: Math.round(9.78 * GB),
      fileSharing: false,
      inAppCacheHint: 'Mine > Offline Cache / Settings > Clear Cache',
      iconPath: null
    },
    {
      bundleId: 'org.videolan.vlc-ios',
      name: 'VLC Media Player',
      version: '3.6.4',
      binaryBytes: Math.round(0.14 * GB),
      dataBytes: Math.round(6.1 * GB),
      fileSharing: true,
      inAppCacheHint: null,
      iconPath: null
    },
    {
      bundleId: 'com.goodnotesapp.x',
      name: 'Goodnotes 6',
      version: '6.5.12',
      binaryBytes: Math.round(0.42 * GB),
      dataBytes: Math.round(1.92 * GB),
      fileSharing: true,
      inAppCacheHint: null,
      iconPath: null
    }
  ];

  const sandboxMap: Record<string, IphoneSandboxFile[]> = {
    'com.firecore.infuse': [
      {
        name: 'Severance.S01E01.2160p.DV.mkv',
        relativePath: 'Documents/Severance.S01E01.2160p.DV.mkv',
        isDir: false,
        sizeBytes: Math.round(7.8 * GB),
        modifiedAt: now - 30 * DAY
      },
      {
        name: 'Dune.Part.Two.IMAX.HDR.mkv',
        relativePath: 'Documents/Dune.Part.Two.IMAX.HDR.mkv',
        isDir: false,
        sizeBytes: Math.round(14.3 * GB),
        modifiedAt: now - 4 * DAY
      },
      {
        name: 'Dune.Part.Two.zh-CN.ass',
        relativePath: 'Documents/Dune.Part.Two.zh-CN.ass',
        isDir: false,
        sizeBytes: 142_000,
        modifiedAt: now - 4 * DAY
      }
    ],
    'org.videolan.vlc-ios': [
      {
        name: 'WWDC26-Keynote-4K.mov',
        relativePath: 'Documents/WWDC26-Keynote-4K.mov',
        isDir: false,
        sizeBytes: Math.round(3.4 * GB),
        modifiedAt: now - 20 * DAY
      }
    ],
    'com.goodnotesapp.x': [
      {
        name: 'Architecture-2026.goodnotes',
        relativePath: 'Documents/Architecture-2026.goodnotes',
        isDir: false,
        sizeBytes: Math.round(612 * MB),
        modifiedAt: now - DAY
      }
    ]
  };

  let logsCleared = false;

  let portForwards: IphonePortForward[] = [
    {
      id: 'pf-webkit',
      udid: udidPrimary,
      label: 'WebKit Remote Inspector',
      localPort: 9221,
      devicePort: 62078,
      enabled: true,
      active: true
    }
  ];

  let syslogs: IphoneSyslogEntry[] = [
    {
      timestamp: now - 8,
      process: 'usbmuxd',
      level: 'info',
      message: primarySlow
        ? 'Connected USB 2.0 (480 Mbps) - Pro model supports USB 3 (10 Gbps)'
        : 'Connected USB 3.2 (10000 Mbps) session active'
    },
    {
      timestamp: now - 5,
      process: 'ideviceinfo',
      level: 'info',
      message: 'Probed disk_usage, mobile.battery, and wireless_lockdown domains'
    },
    {
      timestamp: now - 2,
      process: 'mobilebackup2',
      level: 'info',
      message: 'Encrypted backup repository online and ready'
    }
  ];

  const threadMessages: Record<string, IphoneMessageItem[]> = {
    'sms:1': [
      {
        id: 'm1',
        fromMe: false,
        sender: 'Alice Lin',
        text: 'Uploaded the Q4 design system handoff and 48MP RAW proofs.',
        sentAt: now - DAY - 120,
        isRead: true,
        attachmentName: 'OpenNavo-Brand-v4.pdf',
        attachmentSize: Math.round(18.4 * MB)
      },
      {
        id: 'm2',
        fromMe: true,
        sender: 'Me',
        text: 'Confirmed! Archiving this thread from the encrypted backup.',
        sentAt: now - DAY - 40,
        isRead: true,
        attachmentName: null,
        attachmentSize: null
      }
    ],
    'sms:2': [
      {
        id: 'm3',
        fromMe: true,
        sender: 'Me',
        text: 'Confirming lease renewal and deposit refund schedule.',
        sentAt: now - 15 * DAY,
        isRead: true,
        attachmentName: null,
        attachmentSize: null
      },
      {
        id: 'm4',
        fromMe: false,
        sender: 'Mr. Chen (Lease)',
        text: 'Confirmed: full deposit returned on move-out inspection day.',
        sentAt: now - 15 * DAY + 180,
        isRead: true,
        attachmentName: null,
        attachmentSize: null
      }
    ],
    'wa:1': [
      {
        id: 'w1',
        fromMe: false,
        sender: 'Tokyo Studio',
        text: 'Invoice #2048 approved by finance today.',
        sentAt: now - 3 * DAY,
        isRead: true,
        attachmentName: null,
        attachmentSize: null
      },
      {
        id: 'w2',
        fromMe: true,
        sender: 'Me',
        text: 'Great, exporting this WhatsApp thread to PDF for accounting.',
        sentAt: now - 3 * DAY + 90,
        isRead: true,
        attachmentName: null,
        attachmentSize: null
      }
    ]
  };

  function checkSnapshotAccess(backupPath: string, passcode: unknown) {
    const snap = snapshots.find(s => s.backupPath === backupPath);
    if (!snap || !snap.locked) return;
    const code = typeof passcode === 'string' ? passcode.trim() : '';
    if (!code || code === 'wrong') {
      throw { code: 'E_IPHONE_BACKUP_PASSWORD', message: 'backup_password_required', detail: null };
    }
    snap.locked = false;
  }

  function emitDone(op: string, detail: string, protocolCmd: string) {
    void ipcEvents.iphoneProgress.emit({
      op,
      phase: 'done',
      percent: 100,
      detail,
      protocolCmd,
      done: true
    });
  }

  function currentCleanupPlan(udid: string, deep: boolean): IphoneCleanupPlan {
    const recoveryDir = settings().iphoneRecoveryDir ?? '/Volumes/Samsung_T7/OpenNavo-Recovery';
    const logsBytes = deep && !logsCleared ? 210 * MB : 0;
    const logsUnavailableReason = deep ? null : 'crash_logs_not_scanned';
    const mediaBytes = deep ? Math.round(14.8 * GB) : 0;
    const mediaUnavailableReason = deep ? null : 'media_not_scanned';
    const inAppBytes = Math.round(21.18 * GB);
    return {
      scannedAt: now - 120,
      udid,
      icloudPhotosEnabled: true,
      totalSpaceBytes: logsBytes + mediaBytes + inAppBytes,
      directReclaimableBytes: 0,
      phoneDeleteBytes: mediaBytes,
      inAppBytes,
      systemDataBytes: Math.round(38.4 * GB),
      recoveryDir,
      categories: [
        {
          id: 'logs',
          risk: 'safe_direct',
          kind: 'archive',
          mechanism: 'idevicecrashreport -k -> copy & archive .ips logs to Mac recovery folder',
          sizeBytes: logsBytes,
          defaultChecked: deep && !logsCleared,
          unavailableReason: logsUnavailableReason,
          items:
            !deep || logsCleared
              ? []
              : [
                  {
                    id: 'log-1',
                    name: 'DiagnosticReports (418)',
                    path: '/DiagnosticReports',
                    sizeBytes: 186 * MB,
                    hint: null
                  },
                  {
                    id: 'log-2',
                    name: 'JetsamEvent Logs',
                    path: '/DiagnosticReports/Jetsam',
                    sizeBytes: 24 * MB,
                    hint: null
                  }
                ]
        },
        {
          id: 'sandbox',
          risk: 'undoable',
          kind: 'release',
          mechanism: `house_arrest VendDocuments -> copy to ${recoveryDir} first`,
          sizeBytes: 0,
          defaultChecked: false,
          unavailableReason: 'sandbox_cleanup_requires_file_sharing_helper',
          items: []
        },
        {
          id: 'media',
          risk: 'archive_only',
          kind: 'archive',
          mechanism: 'afc pull -> SHA-256 verify -> phone delete checklist (iCloud Photos on)',
          sizeBytes: mediaBytes,
          defaultChecked: false,
          unavailableReason: mediaUnavailableReason,
          items: deep
            ? [
                {
                  id: 'md-1',
                  name: '9 x 4K Videos (>1 GB, 30d+ old)',
                  path: '/DCIM/104APPLE',
                  sizeBytes: Math.round(12.6 * GB),
                  hint: null
                },
                {
                  id: 'md-2',
                  name: '112 Burst Duplicates & 248 Old Screenshots',
                  path: '/DCIM/103APPLE',
                  sizeBytes: Math.round(2.2 * GB),
                  hint: null
                }
              ]
            : []
        },
        {
          id: 'bloated',
          risk: 'in_app_guide',
          kind: 'guide',
          mechanism: 'installation_proxy StaticDiskUsage / DynamicDiskUsage (read-only)',
          sizeBytes: inAppBytes,
          defaultChecked: false,
          unavailableReason: null,
          items: [
            {
              id: 'guide:com.xingin.discover',
              name: 'Xiaohongshu (binary 340 MB)',
              path: 'com.xingin.discover',
              sizeBytes: Math.round(11.4 * GB),
              hint: 'Me > Settings > General > Clear Cache'
            },
            {
              id: 'guide:tv.danmaku.bilianime',
              name: 'Bilibili (binary 510 MB)',
              path: 'tv.danmaku.bilianime',
              sizeBytes: Math.round(9.78 * GB),
              hint: 'Mine > Offline Cache / Settings > Clear Cache'
            }
          ]
        }
      ]
    };
  }

  return {
    iphone_devices: () => devices,

    iphone_overview: (args: Record<string, unknown>): IphoneOverview => {
      const udid = String(args.udid ?? udidPrimary);
      const dev = devices.find(d => d.udid === udid) ?? devices[0];
      if (!dev) throw { code: 'E_NOT_FOUND', message: 'iphone_device_not_found', detail: null };
      const isPrimary = dev.udid === udidPrimary;
      const battery: IphoneBatteryHealth = isPrimary
        ? {
            cycleCount: 148,
            nominalMah: 3432,
            designMah: 3582,
            healthPercent: 95.8,
            currentPercent: 84,
            isCharging: true,
            temperatureC: 29.4,
            powerWatts: 27.2
          }
        : {
            cycleCount: 14,
            nominalMah: 5078,
            designMah: 5078,
            healthPercent: 100.0,
            currentPercent: 67,
            isCharging: false,
            temperatureC: 26.8,
            powerWatts: null
          };
      return {
        device: dev,
        battery,
        batteryHistory: batteryHistory[dev.udid] ?? [],
        storage: isPrimary
          ? [
              { key: 'photos', bytes: Math.round(81.9 * GB) },
              { key: 'apps', bytes: Math.round(61.4 * GB) },
              { key: 'media', bytes: Math.round(33.1 * GB) },
              { key: 'system_data', bytes: Math.round(38.4 * GB) }
            ]
          : [
              { key: 'photos', bytes: Math.round(18.2 * GB) },
              { key: 'apps', bytes: Math.round(28.6 * GB) },
              { key: 'media', bytes: Math.round(5.2 * GB) },
              { key: 'system_data', bytes: Math.round(12.2 * GB) }
            ],
        posture: [
          { id: 'mdm_profiles', state: 'ok', count: 0, backupAt: null, detail: null },
          { id: 'root_certs', state: 'ok', count: 0, backupAt: null, detail: null },
          { id: 'developer_mode', state: 'info', count: 0, backupAt: null, detail: null },
          { id: 'stix2_indicators', state: 'info', count: 0, backupAt: now - DAY, detail: null }
        ],
        backupRepoPath: settings().iphoneBackupRoot ?? '/Volumes/Samsung_T7/OpenNavo-iOS-Backups',
        backupRepoOnline: true,
        backupRepoFreeBytes: Math.round(1420 * GB)
      };
    },

    iphone_battery_record: (args: Record<string, unknown>): IphoneBatteryPoint => {
      const udid = String(args.udid ?? udidPrimary);
      const r = args.reading as IphoneBatteryHealth;
      const pt: IphoneBatteryPoint = {
        recordedAt: Math.floor(Date.now() / 1000),
        cycleCount: r.cycleCount,
        nominalMah: r.nominalMah,
        designMah: r.designMah,
        healthPercent: r.healthPercent,
        currentPercent: r.currentPercent
      };
      (batteryHistory[udid] ??= []).push(pt);
      return pt;
    },

    iphone_wifi_sync_set: (args: Record<string, unknown>): boolean => {
      const udid = String(args.udid ?? udidPrimary);
      const enabled = Boolean(args.enabled);
      const dev = devices.find(d => d.udid === udid);
      if (dev) dev.wifiSyncEnabled = enabled;
      return enabled;
    },

    iphone_cleanup_scan: (args: Record<string, unknown>): IphoneCleanupPlan =>
      currentCleanupPlan(String(args.udid ?? udidPrimary), Boolean(args.deep)),

    iphone_cleanup_execute: (args: Record<string, unknown>): IphoneCleanupResult => {
      const ids = (args.categoryIds as string[] | undefined) ?? [];
      const released = 0;
      let archived = 0;
      const cleared: string[] = [];
      const errors: string[] = [];
      if (ids.includes('logs') && !logsCleared) {
        logsCleared = true;
        archived += 210 * MB;
        cleared.push('logs');
      }
      if (ids.includes('sandbox')) {
        errors.push('sandbox_cleanup_requires_file_sharing_helper');
      }
      if (ids.includes('media')) {
        archived += Math.round(14.8 * GB);
        cleared.push('media');
      }
      emitDone('cleanup', `${cleared.length}`, 'idevicecrashreport -k + house_arrest + afc archive');
      return {
        releasedBytes: released,
        archivedBytes: archived,
        recoveryPath: settings().iphoneRecoveryDir ?? '/Volumes/Samsung_T7/OpenNavo-Recovery',
        archivePath: settings().iphonePhotoExportDir ?? '/Volumes/Samsung_T7/Photos',
        deleteChecklistPath: archived > 0 ? '/Volumes/Samsung_T7/Photos/opennavo-archived-delete-checklist.md' : null,
        clearedIds: cleared,
        errors
      };
    },

    iphone_backup_repos: (): IphoneBackupRepo[] => [
      {
        id: 'primary',
        label: 'Samsung_T7',
        path: settings().iphoneBackupRoot ?? '/Volumes/Samsung_T7/OpenNavo-iOS-Backups',
        isDefault: true,
        online: true,
        freeBytes: Math.round(1420 * GB),
        totalBytes: Math.round(2000 * GB),
        isFinderDefault: false
      },
      {
        id: 'finder',
        label: 'Finder MobileSync',
        path: '~/Library/Application Support/MobileSync/Backup',
        isDefault: false,
        online: true,
        freeBytes: Math.round(118 * GB),
        totalBytes: Math.round(512 * GB),
        isFinderDefault: true
      }
    ],

    iphone_backup_snapshots: (): IphoneBackupSnapshot[] => snapshots,

    iphone_backup_start: (args: Record<string, unknown>): string => {
      const udid = String(args.udid ?? udidPrimary);
      const encrypted = Boolean(args.encrypted ?? true);
      const dev = devices.find(d => d.udid === udid);
      const ts = Math.floor(Date.now() / 1000);
      const snap: IphoneBackupSnapshot = {
        id: `on:${ts}`,
        udid,
        deviceName: dev?.name ?? 'iPhone',
        iosVersion: dev?.iosVersion ?? '18.4',
        createdAt: ts,
        sizeBytes: Math.round(44.8 * GB),
        encrypted,
        locked: false,
        source: 'opennavo',
        repoPath: settings().iphoneBackupRoot ?? '/Volumes/Samsung_T7/OpenNavo-iOS-Backups',
        backupPath: `/Volumes/Samsung_T7/OpenNavo-iOS-Backups/${udid}-${ts}`,
        fileCount: 68_510,
        verifiedAt: ts
      };
      snapshots = [snap, ...snapshots];
      if (dev) dev.lastBackupAt = ts;
      emitDone('backup', snap.backupPath, 'mobilebackup2 --incremental --encrypted');
      return snap.backupPath;
    },

    iphone_backup_verify: (args: Record<string, unknown>): IphoneBackupVerifyResult => {
      const snapshotId = String(args.snapshotId ?? '');
      checkSnapshotAccess(String(args.backupPath ?? ''), args.passcode);
      const verifiedAt = Math.floor(Date.now() / 1000);
      const snap = snapshots.find(s => s.id === snapshotId);
      if (snap) snap.verifiedAt = verifiedAt;
      const checked = snap?.fileCount ?? 68_412;
      emitDone('backup_verify', snapshotId, 'manifest.db sha1 verify');
      return {
        snapshotId,
        checkedFiles: checked,
        digestVerifiedFiles: checked,
        sizeOnlyFiles: 0,
        unverifiableFiles: 0,
        missingFiles: 0,
        corruptedFiles: 0,
        level: 'digest_verified',
        ok: true,
        verifiedAt
      };
    },

    iphone_backup_domains: (args: Record<string, unknown>): IphoneBackupDomainEntry[] => {
      checkSnapshotAccess(String(args.backupPath ?? ''), args.passcode);
      const q = String(args.query ?? '')
        .trim()
        .toLowerCase();
      if (!q) return domains;
      return domains.filter(
        d => d.domain.toLowerCase().includes(q) || d.samplePaths.some(p => p.toLowerCase().includes(q))
      );
    },

    iphone_backup_files: (args: Record<string, unknown>): IphoneBackupFileEntry[] => {
      checkSnapshotAccess(String(args.backupPath ?? ''), args.passcode);
      const domain = String(args.domain ?? 'HomeDomain');
      const d = domains.find(item => item.domain === domain);
      return (d?.samplePaths ?? []).map((rel, idx) => ({
        fileId: `000000000000000000000000000000000000000${idx}`,
        domain,
        relativePath: rel,
        sizeBytes: Math.round((idx + 1) * 4.2 * MB),
        modifiedAt: now - DAY,
        isDir: false
      }));
    },

    iphone_backup_extract: (args: Record<string, unknown>): number => {
      checkSnapshotAccess(String(args.backupPath ?? ''), args.passcode);
      const domain = String(args.domain ?? 'HomeDomain');
      const entry = domains.find(d => d.domain === domain);
      emitDone('backup_extract', domain, `manifest.db extract domain=${domain}`);
      return entry?.itemCount ?? 1;
    },

    iphone_photos_list: (): IphonePhotoArchiveSummary => ({
      destDir: settings().iphonePhotoExportDir ?? '/Volumes/Samsung_T7/Photos',
      totalCount: 4286,
      unarchivedCount: photos.filter(p => !p.archived && !p.icloudOnly).length,
      unarchivedBytes: photos.filter(p => !p.archived && !p.icloudOnly).reduce((a, p) => a + p.sizeBytes, 0),
      icloudOnlyCount: photos.filter(p => p.icloudOnly).length,
      videoCount: photos.filter(p => p.kind === 'video').length,
      liveCount: 1120,
      icloudPhotosEnabled: true,
      items: photos
    }),

    iphone_photos_export: (args: Record<string, unknown>): IphonePhotoExportResult => {
      const ids = (args.photoIds as string[] | undefined) ?? [];
      const mode = (args.mode as IphonePhotoExportMode | undefined) ?? 'keep_originals';
      const targetIds = ids.length ? new Set(ids) : new Set(photos.filter(p => !p.archived).map(p => p.id));
      let exportedCount = 0;
      let skippedIcloudOnly = 0;
      let exportedBytes = 0;
      photos = photos.map(p => {
        if (!targetIds.has(p.id)) return p;
        if (p.icloudOnly) {
          skippedIcloudOnly += 1;
          return p;
        }
        exportedCount += 1;
        exportedBytes += p.sizeBytes;
        return { ...p, archived: true };
      });
      const destDir = String(args.destDir ?? settings().iphonePhotoExportDir ?? '/Volumes/Samsung_T7/Photos');
      emitDone('photos_export', destDir, `afc pull + sha256 verify (${mode})`);
      return {
        exportedCount,
        skippedExisting: 0,
        skippedIcloudOnly,
        failedCount: 0,
        exportedBytes,
        destDir,
        checklistPath: exportedCount > 0 ? `${destDir}/opennavo-archived-delete-checklist.md` : null,
        failedFiles: []
      };
    },

    iphone_photo_thumbnails: (args: Record<string, unknown>): Record<string, string> => {
      const items = (args.items as IphonePhotoThumbRequest[] | undefined) ?? [];
      const out: Record<string, string> = {};
      const palettes: [string, string][] = [
        ['#2a4d69', '#4b86b4'],
        ['#5c3d6e', '#c06c84'],
        ['#2b5876', '#4e4376'],
        ['#1f4037', '#4a7c59'],
        ['#7b4397', '#dc2430']
      ];
      items.forEach((item, idx) => {
        if (item.sizeBytes <= 0) return;
        const [from, to] = palettes[idx % palettes.length]!;
        out[item.remotePath] = mockThumbSvg(from, to, item.filename);
      });
      return out;
    },

    iphone_photo_preview: (args: Record<string, unknown>): IphonePhotoPreviewResult => {
      const item = args.item as IphonePhotoThumbRequest;
      if (item.kind === 'video') {
        return {
          mediaKind: 'video',
          localPath: 'data:video/mp4;base64,'
        };
      }
      return {
        mediaKind: 'image',
        localPath: mockThumbSvg('#2a4d69', '#4b86b4', `${item.filename} (HD)`)
      };
    },

    iphone_messages_overview: (args: Record<string, unknown>): IphoneMessagesOverview => {
      checkSnapshotAccess(String(args.backupPath ?? ''), args.passcode);
      const snapId = String(args.snapshotId ?? snapshots[0]?.id ?? 'on:iphone16-latest');
      const snap = snapshots.find(s => s.id === snapId) ?? snapshots[0];
      return {
        snapshotId: snap?.id ?? snapId,
        snapshotAt: snap?.createdAt ?? now - DAY,
        encrypted: snap?.encrypted ?? true,
        counts: {
          imessage: 14_820,
          whatsapp: 6340,
          calls: 1284,
          voicemail: 19,
          notes: 142
        },
        sourceErrors: {},
        threads: [
          {
            id: 'sms:1',
            source: 'imessage',
            title: 'Alice Lin',
            handle: '+86 138****9021',
            snippet: 'Confirmed! Archiving this thread from the encrypted backup.',
            lastAt: now - DAY,
            messageCount: 1842,
            attachmentCount: 96
          },
          {
            id: 'sms:2',
            source: 'imessage',
            title: 'Mr. Chen (Lease)',
            handle: '+86 139****4410',
            snippet: 'Confirmed: full deposit returned on move-out inspection day.',
            lastAt: now - 15 * DAY,
            messageCount: 326,
            attachmentCount: 4
          },
          {
            id: 'wa:1',
            source: 'whatsapp',
            title: 'Tokyo Studio',
            handle: '+81 90****1120',
            snippet: 'Great, exporting this WhatsApp thread to PDF for accounting.',
            lastAt: now - 3 * DAY,
            messageCount: 642,
            attachmentCount: 18
          }
        ],
        calls: [
          {
            id: 'c1',
            contact: 'Alice Lin',
            address: '+86 138****9021',
            direction: 'incoming',
            startedAt: now - DAY,
            durationSecs: 862
          },
          {
            id: 'c2',
            contact: 'Mr. Chen',
            address: '+86 139****4410',
            direction: 'outgoing',
            startedAt: now - 15 * DAY,
            durationSecs: 375
          },
          {
            id: 'c3',
            contact: 'Delivery Courier',
            address: '95338',
            direction: 'missed',
            startedAt: now - 18 * DAY,
            durationSecs: 0
          }
        ],
        voicemails: [
          {
            id: 'v1',
            sender: 'Alice Lin',
            recordedAt: now - 4 * DAY,
            durationSecs: 38,
            filename: 'Voicemail-20261209.m4a',
            sizeBytes: 612_000
          },
          {
            id: 'v2',
            sender: 'Dental Clinic',
            recordedAt: now - 24 * DAY,
            durationSecs: 24,
            filename: 'Voicemail-20261119.m4a',
            sizeBytes: 392_000
          }
        ],
        notes: [
          {
            id: 'n1',
            title: '2026 Travel & Camera Checklist',
            snippet: 'Passport, USB 3 10Gbps cable, Samsung T7 SSD...',
            updatedAt: now - DAY,
            folder: 'Notes'
          },
          {
            id: 'n2',
            title: 'Home Router & NAS Config',
            snippet: 'VLAN 10 main, VLAN 20 IoT...',
            updatedAt: now - 14 * DAY,
            folder: 'Notes'
          }
        ]
      };
    },

    iphone_messages_thread: (args: Record<string, unknown>): IphoneMessageItem[] => {
      checkSnapshotAccess(String(args.backupPath ?? ''), args.passcode);
      const id = String(args.threadId ?? 'sms:1');
      return threadMessages[id] ?? [];
    },

    iphone_messages_export: (args: Record<string, unknown>): IphoneMessageExportResult => {
      const req = (args.request as Record<string, unknown> | undefined) ?? args;
      checkSnapshotAccess(String(req.backupPath ?? ''), req.passcode);
      const format = (req.format as IphoneMessageExportFormat | undefined) ?? 'pdf';
      const outputPath = String(req.outputPath ?? `~/Desktop/iphone-export.${format}`);
      const threadId = String(req.threadId ?? 'sms:1');
      const count = (threadMessages[threadId] ?? []).length;
      emitDone('messages_export', outputPath, `messages_export --format ${format}`);
      return {
        outputPath,
        format,
        recordCount: count,
        sourceSha256: '9f4c81e0b7a24d3182b1e0a3c5f7789d',
        pageCount: format === 'pdf' ? 2 : 1
      };
    },

    iphone_apps_list: (): IphoneAppItem[] => apps,

    iphone_app_uninstall: (args: Record<string, unknown>): null => {
      const bundleId = String(args.bundleId ?? '');
      apps = apps.filter(a => a.bundleId !== bundleId);
      emitDone('app_uninstall', bundleId, `installation_proxy --uninstall ${bundleId}`);
      return null;
    },

    iphone_sandbox_list: (args: Record<string, unknown>): IphoneSandboxFile[] => {
      const bundleId = String(args.bundleId ?? 'com.firecore.infuse');
      return sandboxMap[bundleId] ?? [];
    },

    iphone_ipa_preflight: (args: Record<string, unknown>): IphoneIpaPreflight => ({
      path: String(args.ipaPath ?? '~/Downloads/OpenNavo-Beta.ipa'),
      bundleId: 'com.opennavo.ios.beta',
      appName: 'OpenNavo Companion Beta',
      version: '0.4.2',
      sizeBytes: Math.round(38.4 * MB),
      minIos: '17.0',
      signerName: 'Apple Development (OpenNavo)',
      udidIncluded: true,
      expiresAt: now + 280 * DAY,
      valid: true,
      warnings: []
    }),

    iphone_ringtone_build: (args: Record<string, unknown>): IphoneRingtoneBuildResult => {
      const name = String(args.name ?? 'Morning Chime');
      const durationSecs = Number(args.durationSecs ?? 30);
      emitDone('ringtone', name, 'afconvert -f m4af -d aac -> .m4r');
      return {
        m4rPath: `~/Library/Application Support/OpenNavo/iphone/ringtones/${name}.m4r`,
        name,
        durationSecs,
        writtenToDevice: false,
        fallbackReason: 'experimental_direct_write_fallback_garageband'
      };
    },

    iphone_port_forwards: (): IphonePortForward[] => portForwards,

    iphone_port_forward_add: (args: Record<string, unknown>): IphonePortForward => {
      const item: IphonePortForward = {
        id: `pf-${Date.now()}`,
        udid: String(args.udid ?? udidPrimary),
        label: String(args.label ?? 'Local Dev'),
        localPort: Number(args.localPort ?? 8080),
        devicePort: Number(args.devicePort ?? 8080),
        enabled: true,
        active: true
      };
      portForwards = [item, ...portForwards];
      return item;
    },

    iphone_port_forward_remove: (args: Record<string, unknown>): null => {
      const id = String(args.id ?? '');
      portForwards = portForwards.filter(p => p.id !== id);
      return null;
    },

    iphone_syslog_list: (): IphoneSyslogEntry[] => syslogs,

    iphone_syslog_clear: (): null => {
      syslogs = [];
      return null;
    }
  };
}
