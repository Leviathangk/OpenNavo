import type { IphoneAppItem, IphoneCleanupItem } from '@/ipc/bindings';
import { cachedFileSrc, localAppIcon } from '@/stores/localApps';
import type { LocalApp } from '@/ipc/bindings';

type TranslateFn = (key: string, params?: Record<string, unknown>) => string;
type ExistsFn = (key: string) => boolean;

const CACHE_HINT_KEYS: Record<string, string> = {
  'com.tencent.xin': 'wechat',
  'com.xingin.discover': 'xiaohongshu',
  'tv.danmaku.bilianime': 'bilibili',
  'com.ss.iphone.ugc.Aweme': 'douyin',
  'ph.telegra.Telegraph': 'telegram',
  'com.spotify.client': 'spotify',
  'com.burbn.instagram': 'instagram'
};

const KNOWN_APP_NAMES: Record<string, string> = {
  'com.tencent.xin': 'wechat',
  'com.xingin.discover': 'xiaohongshu',
  'tv.danmaku.bilianime': 'bilibili',
  'com.ss.iphone.ugc.Aweme': 'douyin',
  'com.goodnotesapp.x': 'Goodnotes',
  'com.firecore.infuse': 'Infuse',
  'org.videolan.vlc-ios': 'VLC'
};

/** Resolve a local image/thumbnail path or already-valid URL (data:, asset:, http:, https:, blob:) for `<img>`. */
export function resolveIphoneMediaSrc(path: string | null | undefined): string | null {
  if (!path) return null;
  if (/^(?:data:|blob:|asset:|https?:)/i.test(path)) return path;
  return cachedFileSrc(path);
}

/** Resolve a real PNG icon URL for an iPhone app: SpringBoardServices cache first, then matching Mac app icon. */
export function resolveIphoneAppIconSrc(
  bundleId: string | null | undefined,
  iconPath: string | null | undefined,
  findLocalByBundleId?: (bundleId: string) => LocalApp | undefined
): string | null {
  const direct = resolveIphoneMediaSrc(iconPath);
  if (direct) return direct;
  if (bundleId && findLocalByBundleId) {
    return localAppIcon(findLocalByBundleId(bundleId));
  }
  return null;
}

/** Return localized in-app cache clear guidance for known iOS bundle IDs, falling back to Rust-provided hints. */
export function localizedCacheHint(
  bundleId: string | null | undefined,
  fallbackHint: string | null | undefined,
  t: TranslateFn,
  te: ExistsFn
): string | null {
  if (bundleId) {
    const key = CACHE_HINT_KEYS[bundleId];
    if (key && te(`iphone.apps.cacheHints.${key}`)) {
      return t(`iphone.apps.cacheHints.${key}`);
    }
  }
  return fallbackHint ?? null;
}

export interface FormattedBackupDomain {
  title: string;
  kindLabel: string;
  bundleId: string | null;
  icon: string;
}

/** Map raw iOS backup domain names and kinds to human-readable localized titles while keeping raw domain as subtitle. */
export function formatBackupDomain(
  domain: string,
  kind: string,
  apps: readonly IphoneAppItem[],
  t: TranslateFn,
  te: ExistsFn
): FormattedBackupDomain {
  const kindKey = `iphone.backups.domainKinds.${kind}`;
  const kindLabel = te(kindKey) ? t(kindKey) : kind;

  if (domain === 'CameraRollDomain') {
    return { title: t('iphone.backups.domainNames.cameraRoll'), kindLabel, bundleId: null, icon: 'image' };
  }
  if (domain === 'HomeDomain') {
    return { title: t('iphone.backups.domainNames.home'), kindLabel, bundleId: null, icon: 'message-circle' };
  }
  if (domain === 'MediaDomain') {
    return { title: t('iphone.backups.domainNames.media'), kindLabel, bundleId: null, icon: 'film' };
  }
  if (domain === 'SystemPreferencesDomain' || domain === 'RootDomain') {
    return { title: t('iphone.backups.domainNames.system'), kindLabel, bundleId: null, icon: 'sliders-horizontal' };
  }
  if (domain.includes('whatsapp.WhatsApp')) {
    return { title: 'WhatsApp', kindLabel, bundleId: 'net.whatsapp.WhatsApp', icon: 'message-circle' };
  }

  let bundleId: string | null = null;
  for (const prefix of ['AppDomain-', 'AppDomainGroup-group.', 'AppDomainGroup-', 'AppDomainPlugin-']) {
    if (domain.startsWith(prefix)) {
      bundleId = domain.slice(prefix.length).replace(/\.shared$/, '');
      break;
    }
  }
  if (bundleId) {
    const matched = apps.find(a => a.bundleId === bundleId);
    if (matched) {
      return { title: matched.name, kindLabel, bundleId: matched.bundleId, icon: 'package' };
    }
    const known = KNOWN_APP_NAMES[bundleId];
    if (known) {
      const nameKey = `iphone.backups.knownApps.${known}`;
      return { title: te(nameKey) ? t(nameKey) : known, kindLabel, bundleId, icon: 'package' };
    }
    const lastSeg = bundleId.split('.').filter(Boolean).pop() ?? bundleId;
    return { title: lastSeg, kindLabel, bundleId, icon: 'package' };
  }

  return { title: domain, kindLabel, bundleId: null, icon: 'folder' };
}

export interface GroupedCleanupItem {
  id: string;
  name: string;
  sub: string;
  sizeBytes: number;
  count: number;
}

const IPS_FILE_RE = /^([A-Za-z0-9_.+ -]+?)-\d{4}-\d{2}-\d{2}[-_]\d+.*\.(?:ips|synced|log|crash)$/i;
const PROXIED_UUID_RE = /\/ProxiedDevice-[0-9a-f]{24,}\//gi;

/** Strip noisy 40-char ProxiedDevice UUIDs from diagnostic paths for concise display. */
export function compactDiagnosticPath(path: string): string {
  return path.replace(PROXIED_UUID_RE, '/Apple Watch/');
}

/**
 * Aggregate raw individual `.ips` crash report rows by process name when many raw files are returned,
 * avoiding a wall of 50+ `.ips` rows while still letting users expand raw file details on demand.
 */
export function groupCleanupLogItems(
  items: readonly IphoneCleanupItem[],
  t: TranslateFn
): { grouped: GroupedCleanupItem[]; isAggregated: boolean } {
  const parsed = items.map(item => {
    const match = item.name.match(IPS_FILE_RE);
    return { item, prefix: match?.[1] ?? null };
  });
  const ipsCount = parsed.filter(entry => entry.prefix !== null).length;
  if (items.length <= 5 || ipsCount < 4) {
    return {
      isAggregated: false,
      grouped: items.map(item => ({
        id: item.id,
        name: item.name,
        sub: compactDiagnosticPath(item.path),
        sizeBytes: item.sizeBytes,
        count: 1
      }))
    };
  }

  const buckets = new Map<string, { name: string; count: number; sizeBytes: number; samplePath: string }>();
  for (const { item, prefix } of parsed) {
    const key = prefix ?? item.name;
    const prev = buckets.get(key);
    if (prev) {
      prev.count += 1;
      prev.sizeBytes += item.sizeBytes;
    } else {
      buckets.set(key, {
        name: key,
        count: 1,
        sizeBytes: item.sizeBytes,
        samplePath: compactDiagnosticPath(item.path)
      });
    }
  }

  const grouped: GroupedCleanupItem[] = [...buckets.entries()]
    .map(([key, bucket]) => ({
      id: `grp:${key}`,
      name:
        bucket.count > 1 ? t('iphone.cleanup.logGroupTitle', { name: bucket.name, count: bucket.count }) : bucket.name,
      sub: bucket.samplePath,
      sizeBytes: bucket.sizeBytes,
      count: bucket.count
    }))
    .sort((a, b) => b.sizeBytes - a.sizeBytes);

  return { grouped, isAggregated: true };
}

/** Translate backend cleanup `unavailableReason` codes into clear user-facing copy. */
export function formatCleanupUnavailableReason(reason: string, t: TranslateFn): string {
  if (reason === 'crash_logs_not_scanned' || reason === 'media_not_scanned') {
    return t('iphone.cleanup.notScannedHint');
  }
  if (reason === 'sandbox_cleanup_requires_file_sharing_helper') {
    return t('iphone.cleanup.sandboxUnavailableReason');
  }
  return t('iphone.cleanup.unavailableHint', { reason });
}
