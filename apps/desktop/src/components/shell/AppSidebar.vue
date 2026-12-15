<script setup lang="ts">
import { computed } from 'vue';
import { RouterLink, useRoute } from 'vue-router';
import { useI18n } from 'vue-i18n';
import { formatBytes } from '@opennavo/shared';
import { OnSidebar } from '@opennavo/ui';
import type { OnSidebarGroup, OnSidebarItem } from '@opennavo/ui';
import { useAppLocale } from '@/composables/useAppLocale';
import { refreshPage } from '@/composables/usePageRefresh';
import { useCleanupStore } from '@/stores/cleanup';
import { useSecurityStore } from '@/stores/security';
import { useFirewallStore } from '@/stores/firewall';
import { useIphoneStore } from '@/stores/iphone';
import { useLibraryStore, useLocalAppsStore, useUpdatesStore } from '@/stores';

// Use shared @opennavo/ui OnSidebar (ADR-017); provide desktop groups and local counts here.
const { t } = useI18n();
const route = useRoute();
const library = useLibraryStore();
const localApps = useLocalAppsStore();
// Installed counts every app on this Mac (uninstall decision 3); Homebrew's count covers the first read.
const installedCount = computed(() => (localApps.loaded ? localApps.items.length : library.items.length));
const updates = useUpdatesStore();
const cleanup = useCleanupStore();
const { appLocale } = useAppLocale();
// Clean Up Mac (cleanup decision 10): reclaimable size from the last scan; background items of deleted apps that still
// load show as an attention dot instead.
const cleanupItem = computed<Partial<OnSidebarItem>>(() => {
  const summary = cleanup.summary;
  if (summary?.scannedAt == null) return {};
  if (summary.activeBackgroundItems)
    return {
      dot: true,
      badgeLabel: t(
        'nav.cleanupBadge',
        { count: summary.activeBackgroundItems },
        { plural: summary.activeBackgroundItems }
      )
    };
  return summary.reclaimableBytes ? { meta: formatBytes(summary.reclaimableBytes, { locale: appLocale.value }) } : {};
});

// Security (store/security plan §6): a dot when threats or new startup items wait for review, like Clean Up Mac.
const security = useSecurityStore();
const securityItem = computed<Partial<OnSidebarItem>>(() =>
  security.attention
    ? {
        dot: true,
        badgeLabel: t('nav.securityBadge', { count: security.attention }, { plural: security.attention })
      }
    : {}
);

// App firewall: connections waiting for an answer are counted, like Updates.
const firewall = useFirewallStore();
const firewallItem = computed<Partial<OnSidebarItem>>(() => {
  const pending = firewall.alerts.length;
  return pending ? { badge: pending, badgeLabel: t('nav.firewallBadge', { count: pending }, { plural: pending }) } : {};
});

// iPhone Manager: shows direct-reclaimable bytes when connected, or a live dot when waiting for Trust.
const iphone = useIphoneStore();
const iphoneItem = computed<Partial<OnSidebarItem>>(() => {
  const dev = iphone.activeDevice;
  if (!dev) return {};
  if (dev.state === 'needs_trust') {
    return { dot: true, badgeLabel: t('nav.iphoneTrustBadge') };
  }
  return iphone.directReclaimableBytes
    ? { meta: formatBytes(iphone.directReclaimableBytes, { locale: appLocale.value }) }
    : {};
});

const item = (name: string, icon: string, label: string, extra: Partial<OnSidebarItem> = {}): OnSidebarItem => ({
  key: name,
  label,
  icon,
  href: `/${name}`,
  active: route.meta.nav === name,
  ...extra
});

const groups = computed<OnSidebarGroup[]>(() => [
  {
    key: 'browse',
    label: t('nav.browse'),
    items: [
      item('discover', 'lucide:compass', t('nav.discover')),
      item('webapps', 'lucide:app-window', t('nav.webapps')),
      item('developer-map', 'lucide:globe', t('nav.developerMap')),
      item('categories', 'lucide:layout-grid', t('nav.categories')),
      item('rankings', 'lucide:chart-no-axes-column', t('nav.rankings')),
      item('collections', 'lucide:library', t('collections.title')),
      item('recent', 'lucide:clock', t('nav.recent'))
    ]
  },
  {
    key: 'tools',
    label: t('nav.tools'),
    items: [
      item('security', 'lucide:shield-check', t('nav.security'), securityItem.value),
      item('firewall', 'lucide:brick-wall-fire', t('nav.firewall'), firewallItem.value),
      item('monitor', 'lucide:activity', t('nav.monitor')),
      item('iphone', 'lucide:smartphone', t('nav.iphone'), iphoneItem.value)
    ]
  },
  {
    key: 'mine',
    label: t('nav.mine'),
    items: [
      item('installed', 'lucide:package', t('nav.installed'), {
        count: installedCount.value || undefined
      }),
      item('updates', 'lucide:circle-arrow-down', t('nav.updates'), {
        badge: updates.actionable.length || undefined,
        badgeLabel: t('nav.updatesBadge', { count: updates.actionable.length }, { plural: updates.actionable.length })
      }),
      item('cleanup', 'lucide:eraser', t('nav.cleanup'), cleanupItem.value)
    ]
  }
]);

const footer = computed(() => [item('settings', 'lucide:sliders-horizontal', t('nav.settings'))]);
const emit = defineEmits<{ reselect: [] }>();
function reselect(event: MouseEvent) {
  if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
  const link = event.target instanceof Element ? event.target.closest('a') : null;
  if (route.path === '/installed' && link?.getAttribute('href')?.endsWith('/installed')) {
    void localApps.enterInstalled().catch(() => undefined);
  }
  if (route.path === '/discover' && link?.getAttribute('href')?.endsWith('/discover')) {
    emit('reselect');
    void refreshPage();
  }
}
</script>

<template>
  <OnSidebar
    :groups="groups"
    :footer-items="footer"
    :label="t('app.name')"
    drag-region
    :link-as="RouterLink"
    @click="reselect"
  />
</template>
