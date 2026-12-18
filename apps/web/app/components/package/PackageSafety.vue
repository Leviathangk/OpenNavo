<script setup lang="ts">
import { formatDate } from '~/utils/packageDate';
import { BRAND, isAppStoreUrl } from '@opennavo/shared';
import { displayUrl, OnIcon } from '@opennavo/ui';
import { aroundDate, isoDate, isVerified, verifiedIdentities, verifiedPrices } from '~/utils/packageFacts';
import type { FactEvidence, PackagePage } from '~/utils/packageFacts';

// Security facts (F5): only what can be checked, each with its source and date: the developer and Team ID,
// where the app is distributed, whether its source is open and where, and known vulnerabilities, limited to
// CVEs NVD matches exactly to this product and version. Being listed, signed or scanned clean is never
// presented as a safety certification, and an empty CVE list is not shown as a verdict. The scan link opens
// a preview in the OpenNavo app; the person starts the scan there. Its note links to the page on ClamAV,
// the engine that scan runs on (F8).
const props = defineProps<{ pkg: PackagePage; showChecked?: boolean }>();

const { t, locale } = useI18n();
const localePath = useLocalePath();
const appLocale = computed(() => toAppLocale(locale.value));
const { openUrl } = useClientHandoff();

const security = computed(() => props.pkg.facts.security);
const identities = computed(() => verifiedIdentities(props.pkg));

function checked(evidence: FactEvidence) {
  if (!evidence.checkedAt) return null;
  return {
    iso: isoDate(evidence.checkedAt),
    date: formatDate(evidence.checkedAt, { locale: appLocale.value }),
    ...aroundDate(t, 'package.facts.checkedOn')
  };
}

const identity = computed(() => identities.value.find(item => item.developer || item.teamId));
const identityChecked = computed(() => (identity.value ? checked(identity.value.evidence) : null));

// A verified record that says the source is not public. It is a neutral fact in the same list, stated without a
// warning tone and without a claim either way: a closed record beside an open one, a catalog repository or an
// OSI licence leaves the row out, because only the open source answers the question there. An "unknown" record
// claims nothing and is not shown at all. The row keeps the record's evidence, so a reader can check the claim.
const closedIdentity = computed(() => {
  if (props.pkg.openSource || props.pkg.repository) return undefined;
  if (identities.value.some(item => item.openSource === 'yes' || item.repositoryUrl)) return undefined;
  return identities.value.find(item => item.openSource === 'no');
});
const closedChecked = computed(() => (closedIdentity.value ? checked(closedIdentity.value.evidence) : null));

// Channels a verified record names; without one, the ones the catalog itself shows (Homebrew for casks,
// Mac App Store or the developer's website for link apps, a Mac App Store listing with a verified price).
const channels = computed(() => {
  const named = new Set(identities.value.flatMap(item => item.channels));
  if (!named.size) {
    if (props.pkg.kind === 'cask') named.add('homebrew');
    if (props.pkg.kind === 'link') {
      if (props.pkg.link?.downloadUrl) named.add(isAppStoreUrl(props.pkg.link.downloadUrl) ? 'app_store' : 'vendor');
      else if (!props.pkg.link?.github && isAppStoreUrl(props.pkg.link?.homepage)) named.add('app_store');
    }
    if (verifiedPrices(props.pkg).some(price => price.channel === 'app_store')) named.add('app_store');
  }
  return (['homebrew', 'vendor', 'app_store'] as const)
    .filter(channel => named.has(channel))
    .map(channel => (channel === 'homebrew' ? 'Homebrew' : t(`package.price.channels.${channel}`)));
});

const vulnerabilities = computed(() =>
  (security.value?.vulnerabilities ?? []).filter(item => isVerified(item.evidence))
);
const visible = computed(() => Boolean(security.value) || channels.value.length > 0);

function scan(event: MouseEvent) {
  const url = security.value?.scanUrl;
  if (!url) return;
  // The API may return a plain web address; only the app's own preview link needs the handoff.
  if (!url.startsWith(`${BRAND.scheme}://`)) return;
  event.preventDefault();
  openUrl(url, 'scan', props.pkg.displayName);
}
</script>

<template>
  <section
    v-if="visible"
    id="safety"
    class="rounded-big border border-solid border-line-subtle bg-surface-card px-18px py-16px"
    aria-labelledby="safety-title"
    data-testid="package-safety"
  >
    <h2 id="safety-title" class="m-0 text-13.5px font-600 text-ink-primary">
      {{ t('package.safety.title', { name: pkg.displayName }) }}
    </h2>
    <p class="m-0 mt-4px text-12px leading-[1.6] text-ink-tertiary">
      {{ t('package.safety.hint') }}
    </p>
    <dl class="m-0 mt-10px flex flex-col gap-10px text-13px leading-[1.6]">
      <div v-if="identity">
        <dt class="text-12px text-ink-tertiary">{{ t('package.safety.identity') }}</dt>
        <dd class="m-0 text-ink-primary">
          <template v-if="identity.developer">{{ identity.developer }}</template>
          <template v-if="identity.teamId"
            >{{ `${identity.developer ? ' · ' : ''}${t('package.safety.teamId')} `
            }}<code class="font-mono text-12px text-component-mono-text">{{ identity.teamId }}</code></template
          >
          <span class="mt-2px block text-12px text-ink-tertiary"
            ><a
              :href="identity.evidence.sourceUrl"
              target="_blank"
              rel="nofollow noopener noreferrer"
              class="text-ink-secondary underline-offset-2 hover:text-ink-primary"
              >{{ displayUrl(identity.evidence.sourceUrl) }}</a
            ><template v-if="showChecked !== false && identityChecked"
              >{{ ` · ${identityChecked.before}`
              }}<time :datetime="identityChecked.iso">{{ identityChecked.date }}</time
              >{{ identityChecked.after }}</template
            ></span
          >
        </dd>
      </div>
      <div v-if="closedIdentity" data-testid="package-safety-source">
        <dt class="text-12px text-ink-tertiary">{{ t('package.safety.source') }}</dt>
        <dd class="m-0 text-ink-primary">
          {{ t('package.safety.sourceNotPublic') }}
          <!-- The record's own source, so the claim can be checked; a record with no repository has no other link. -->
          <span class="mt-2px block text-12px text-ink-tertiary"
            ><a
              :href="closedIdentity.evidence.sourceUrl"
              target="_blank"
              rel="nofollow noopener noreferrer"
              class="text-ink-secondary underline-offset-2 hover:text-ink-primary"
              >{{ displayUrl(closedIdentity.evidence.sourceUrl) }}</a
            ><template v-if="showChecked !== false && closedChecked"
              >{{ ` · ${closedChecked.before}` }}<time :datetime="closedChecked.iso">{{ closedChecked.date }}</time
              >{{ closedChecked.after }}</template
            ></span
          >
        </dd>
      </div>
      <div v-if="channels.length">
        <dt class="text-12px text-ink-tertiary">{{ t('package.safety.channels') }}</dt>
        <dd class="m-0 text-ink-primary">{{ channels.join(' · ') }}</dd>
      </div>
      <div v-if="vulnerabilities.length">
        <dt class="text-12px text-ink-tertiary">{{ t('package.safety.cves') }}</dt>
        <dd v-for="item in vulnerabilities" :key="item.id" class="m-0 text-ink-primary">
          <a
            :href="item.sourceUrl"
            target="_blank"
            rel="nofollow noopener noreferrer"
            class="font-mono text-12.5px text-ink-primary underline-offset-2 hover:underline"
            >{{ item.id }}</a
          >{{ ` · ${t('package.safety.cveVersion', { version: item.appVersion })}` }}
        </dd>
        <dd class="m-0 mt-2px text-12px text-ink-tertiary">{{ t('package.safety.cveNote') }}</dd>
      </div>
    </dl>
    <div v-if="security?.scanUrl" class="mt-12px flex flex-wrap items-center gap-x-12px gap-y-6px">
      <a
        :href="security.scanUrl"
        rel="nofollow"
        class="inline-flex items-center gap-6px rounded-default border border-solid border-line-default px-12px py-6px text-12.5px font-600 text-ink-primary no-underline outline-none hover:border-line-strong focus-visible:shadow-focus-ring"
        @click="scan"
      >
        <OnIcon name="shield-check" :size="14" />
        {{ t('package.safety.scan') }}
      </a>
      <span class="text-12px text-ink-tertiary"
        >{{ `${t('package.safety.scanNote')} `
        }}<NuxtLink
          :to="localePath('/security/clamav')"
          class="text-ink-secondary underline-offset-2 hover:text-ink-primary"
          >{{ t('securityTopics.links.clamav.title') }}</NuxtLink
        ></span
      >
    </div>
  </section>
</template>
