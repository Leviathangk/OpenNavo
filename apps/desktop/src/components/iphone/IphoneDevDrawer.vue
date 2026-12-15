<script setup lang="ts">
import { computed, ref } from 'vue';
import { useI18n } from 'vue-i18n';
import { formatDate } from '@opennavo/shared';
import { OnButton, OnChip, OnSheet } from '@opennavo/ui';
import type { IphonePortForward, IphoneProgress, IphoneSyslogEntry } from '@/ipc/bindings';
import { useAppLocale } from '@/composables/useAppLocale';

defineProps<{
  open: boolean;
  protocolLog: IphoneProgress[];
  syslogs: IphoneSyslogEntry[];
  portForwards: IphonePortForward[];
  canForward: boolean;
}>();

const emit = defineEmits<{
  'update:open': [open: boolean];
  clearSyslog: [];
  addPortForward: [label: string, localPort: number, devicePort: number];
  removePortForward: [id: string];
}>();

const { t } = useI18n();
const { appLocale } = useAppLocale();

const newLabel = ref('');
const newLocalPort = ref<number | string>(8080);
const newDevicePort = ref<number | string>(8080);

const parsedPorts = computed(() => {
  const local = Number(newLocalPort.value);
  const device = Number(newDevicePort.value);
  const valid =
    newLabel.value.trim().length > 0 &&
    Number.isInteger(local) &&
    local >= 1024 &&
    local <= 65535 &&
    Number.isInteger(device) &&
    device >= 1 &&
    device <= 65535;
  return { valid, local, device };
});

function submitForward() {
  const label = newLabel.value.trim();
  if (!parsedPorts.value.valid) return;
  emit('addPortForward', label, parsedPorts.value.local, parsedPorts.value.device);
  newLabel.value = '';
}
</script>

<template>
  <OnSheet :open="open" :title="t('iphone.devDrawer.title')" @update:open="value => emit('update:open', value)">
    <div class="flex flex-col gap-18px">
      <!-- Transparent protocol command log -->
      <section>
        <div class="mb-8px flex items-center justify-between gap-8px">
          <h3 class="m-0 text-13px font-600 text-ink-primary">{{ t('iphone.devDrawer.protocolLogTitle') }}</h3>
          <OnChip size="sm" tone="neutral">{{ protocolLog.length }}</OnChip>
        </div>
        <div
          class="max-h-140px overflow-y-auto rounded-default border border-solid border-line-subtle bg-surface-inset p-10px font-mono text-11.5px"
        >
          <template v-if="protocolLog.length">
            <div v-for="(ev, idx) in protocolLog" :key="idx" class="py-2px text-ink-secondary">
              <span class="text-ink-primary">{{ ev.protocolCmd }}</span>
              <span class="text-ink-tertiary"> · {{ ev.detail }}</span>
            </div>
          </template>
          <div v-else class="text-ink-tertiary">{{ t('iphone.devDrawer.protocolLogEmpty') }}</div>
        </div>
      </section>

      <!-- In-memory local helper & protocol diagnostics -->
      <section>
        <div class="mb-8px flex items-center justify-between gap-8px">
          <div>
            <h3 class="m-0 text-13px font-600 text-ink-primary">{{ t('iphone.devDrawer.syslogTitle') }}</h3>
            <p class="m-0 mt-2px text-11.5px text-ink-tertiary">{{ t('iphone.devDrawer.syslogHint') }}</p>
          </div>
          <OnButton variant="ghost" size="xs" @click="emit('clearSyslog')">
            {{ t('iphone.devDrawer.clear') }}
          </OnButton>
        </div>
        <div
          class="max-h-180px overflow-y-auto rounded-default border border-solid border-line-subtle bg-surface-inset p-10px font-mono text-11.5px"
        >
          <template v-if="syslogs.length">
            <div
              v-for="(entry, idx) in syslogs"
              :key="idx"
              class="border-b border-b-solid border-line-subtle py-4px last:border-b-0"
            >
              <div class="text-ink-tertiary">
                {{ formatDate(entry.timestamp * 1000, { locale: appLocale }) }} · {{ entry.process }}
              </div>
              <div class="text-ink-primary">{{ entry.message }}</div>
            </div>
          </template>
          <div v-else class="text-ink-tertiary">{{ t('iphone.devDrawer.syslogEmpty') }}</div>
        </div>
      </section>

      <!-- TCP Port Forwards (iproxy) -->
      <section>
        <div class="mb-8px flex items-center justify-between gap-8px">
          <h3 class="m-0 text-13px font-600 text-ink-primary">{{ t('iphone.devDrawer.portForwardTitle') }}</h3>
          <OnChip size="sm" tone="neutral">{{ portForwards.length }}</OnChip>
        </div>

        <ul v-if="portForwards.length" class="m-0 mb-10px flex list-none flex-col gap-6px p-0">
          <li
            v-for="pf in portForwards"
            :key="pf.id"
            class="flex items-center justify-between gap-8px rounded-default border border-solid border-line-subtle bg-surface-card-alt px-10px py-8px text-12px"
          >
            <div class="min-w-0 flex-1">
              <div class="truncate font-500 text-ink-primary">{{ pf.label }}</div>
              <div class="font-mono text-11.5px text-ink-tertiary">:{{ pf.localPort }} → :{{ pf.devicePort }}</div>
            </div>
            <OnButton
              variant="ghost"
              size="xs"
              icon="x"
              icon-only
              :aria-label="t('iphone.devDrawer.removeForward')"
              @click="emit('removePortForward', pf.id)"
            />
          </li>
        </ul>

        <div
          v-if="canForward"
          class="flex flex-col gap-8px rounded-default border border-solid border-line-subtle bg-surface-card-alt p-10px"
        >
          <input
            v-model="newLabel"
            type="text"
            :placeholder="t('iphone.devDrawer.forwardLabelPlaceholder')"
            :aria-label="t('iphone.devDrawer.forwardLabelPlaceholder')"
            class="h-30px rounded-small border border-solid border-line-default bg-surface-control px-8px text-12px text-ink-primary outline-none focus-visible:shadow-focus-ring"
          />
          <div class="grid grid-cols-2 gap-8px">
            <input
              v-model.number="newLocalPort"
              type="number"
              min="1024"
              max="65535"
              :placeholder="t('iphone.devDrawer.localPortPlaceholder')"
              :aria-label="t('iphone.devDrawer.localPortPlaceholder')"
              class="h-30px rounded-small border border-solid border-line-default bg-surface-control px-8px font-mono text-12px text-ink-primary outline-none focus-visible:shadow-focus-ring"
            />
            <input
              v-model.number="newDevicePort"
              type="number"
              min="1"
              max="65535"
              :placeholder="t('iphone.devDrawer.devicePortPlaceholder')"
              :aria-label="t('iphone.devDrawer.devicePortPlaceholder')"
              class="h-30px rounded-small border border-solid border-line-default bg-surface-control px-8px font-mono text-12px text-ink-primary outline-none focus-visible:shadow-focus-ring"
            />
          </div>
          <OnButton variant="secondary" size="xs" icon="plus" :disabled="!parsedPorts.valid" @click="submitForward">
            {{ t('iphone.devDrawer.addForward') }}
          </OnButton>
        </div>
      </section>
    </div>
  </OnSheet>
</template>
