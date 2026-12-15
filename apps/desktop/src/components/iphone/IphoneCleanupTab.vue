<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import { formatBytes } from '@opennavo/shared';
import { OnButton, OnCard, OnCheckbox, OnChip, OnConfirm, OnIcon, OnModal } from '@opennavo/ui';
import type { OnChipTone } from '@opennavo/ui';
import type { IphoneCleanupCategory, IphoneCleanupPlan, IphoneCleanupResult, IphoneCleanupRisk } from '@/ipc/bindings';
import { useAppLocale } from '@/composables/useAppLocale';

const props = defineProps<{
  plan: IphoneCleanupPlan;
  lastResult: IphoneCleanupResult | null;
  busy?: boolean;
}>();

const emit = defineEmits<{
  rescan: [];
  execute: [categoryIds: string[], udid: string];
  startEncryptedBackup: [];
  openPhotos: [];
}>();

const { t } = useI18n();
const { appLocale } = useAppLocale();
const fmtBytes = (bytes: number) => formatBytes(bytes, { locale: appLocale.value });

// Audited invariant: ONLY `logs` (defaultChecked === true && kind !== 'guide') starts checked.
const selected = ref<Set<string>>(new Set());

function resetToRecommended(plan: IphoneCleanupPlan) {
  const next = new Set<string>();
  for (const cat of plan.categories) {
    if (cat.defaultChecked && cat.kind !== 'guide' && cat.unavailableReason == null && cat.sizeBytes > 0) {
      next.add(cat.id);
    }
  }
  selected.value = next;
}

watch(
  () => props.plan,
  plan => resetToRecommended(plan),
  { immediate: true }
);

function toggleCategory(cat: IphoneCleanupCategory, checked: boolean) {
  if (cat.kind === 'guide' || cat.unavailableReason != null || cat.sizeBytes === 0) return;
  const next = new Set(selected.value);
  if (checked) next.add(cat.id);
  else next.delete(cat.id);
  selected.value = next;
}

function clearSelection() {
  selected.value = new Set();
}

const selectedCategories = computed(() => props.plan.categories.filter(c => selected.value.has(c.id)));
const selectedDirectBytes = computed(() =>
  selectedCategories.value.filter(c => c.kind === 'release').reduce((s, c) => s + c.sizeBytes, 0)
);
const selectedArchiveBytes = computed(() =>
  selectedCategories.value.filter(c => c.kind === 'archive').reduce((s, c) => s + c.sizeBytes, 0)
);
const selectedTotalBytes = computed(() => selectedDirectBytes.value + selectedArchiveBytes.value);
const hasSandboxSelected = computed(() => selected.value.has('sandbox'));

const confirmOpen = ref(false);
const sysDataOpen = ref(false);

// Close active dialogs whenever the target device changes so confirmations can never cross devices.
watch(
  () => props.plan.udid,
  () => {
    confirmOpen.value = false;
    sysDataOpen.value = false;
  }
);

function isNotScannedReason(reason: string | null): boolean {
  return reason === 'crash_logs_not_scanned' || reason === 'media_not_scanned';
}

function riskTone(risk: IphoneCleanupRisk): OnChipTone {
  if (risk === 'safe_direct') return 'success';
  if (risk === 'undoable') return 'warning';
  if (risk === 'archive_only') return 'info';
  return 'neutral';
}

function confirmRun() {
  const ids = [...selected.value];
  const targetUdid = props.plan.udid;
  confirmOpen.value = false;
  if (ids.length) emit('execute', ids, targetUdid);
}
</script>

<template>
  <div class="flex flex-col gap-12px">
    <!-- Top summary strip matching CleanupReview.vue -->
    <section
      class="flex flex-wrap items-center gap-22px rounded-big border border-solid border-line-subtle bg-surface-card py-16px pl-20px pr-18px"
    >
      <div class="shrink-0">
        <div class="mb-6px text-12px text-ink-tertiary">{{ t('iphone.cleanup.summary.directTitle') }}</div>
        <div class="whitespace-nowrap text-30px font-600 leading-none tracking-[-0.02em] tabular-nums text-ink-primary">
          {{ fmtBytes(plan.directReclaimableBytes) }}
        </div>
        <div class="mt-6px text-12px text-ink-tertiary">
          {{ t('iphone.cleanup.summary.excludesNote') }}
        </div>
      </div>

      <span class="hidden w-1px self-stretch bg-line-subtle sm:block" aria-hidden="true"></span>

      <div class="min-w-0 flex-1">
        <div class="mb-6px text-12px text-ink-tertiary">
          {{ t('iphone.cleanup.summary.selectedTitle', { count: selectedCategories.length }) }}
        </div>
        <div class="whitespace-nowrap text-20px font-600 leading-none tracking-[-0.01em] tabular-nums text-ink-primary">
          {{ fmtBytes(selectedTotalBytes) }}
        </div>
        <div class="mt-6px text-12px leading-[1.45] text-ink-tertiary tabular-nums">
          {{
            t('iphone.cleanup.summary.breakdown', {
              direct: fmtBytes(selectedDirectBytes),
              archive: fmtBytes(selectedArchiveBytes)
            })
          }}
        </div>
      </div>

      <div class="flex shrink-0 flex-col items-stretch gap-6px">
        <OnButton variant="ghost" size="sm" @click="resetToRecommended(plan)">
          {{ t('iphone.cleanup.summary.recommendedOnly') }}
        </OnButton>
        <OnButton variant="ghost" size="sm" @click="clearSelection">
          {{ t('iphone.cleanup.summary.clearSelection') }}
        </OnButton>
        <OnButton variant="secondary" size="sm" icon="refresh-cw" :disabled="busy" @click="emit('rescan')">
          {{ t('iphone.cleanup.summary.rescan') }}
        </OnButton>
      </div>
    </section>

    <!-- iCloud Photos guard warning -->
    <div
      v-if="plan.icloudPhotosEnabled === true"
      class="flex items-start gap-10px rounded-default border border-solid border-line-subtle bg-status-warning-subtle px-14px py-12px text-12.5px leading-[1.5] text-ink-primary"
      role="status"
    >
      <OnIcon name="triangle-alert" :size="16" class="mt-2px shrink-0 text-status-warning" />
      <div class="min-w-0 flex-1">
        <div class="font-600">{{ t('iphone.cleanup.icloudBanner.title') }}</div>
        <div class="mt-2px text-ink-secondary">{{ t('iphone.cleanup.icloudBanner.body') }}</div>
      </div>
    </div>
    <div
      v-else-if="plan.icloudPhotosEnabled === null"
      class="flex items-start gap-10px rounded-default border border-solid border-line-subtle bg-status-info-subtle px-14px py-10px text-12px leading-[1.5] text-ink-primary"
      role="status"
    >
      <OnIcon name="info" :size="15" class="mt-2px shrink-0 text-status-info" />
      <span>{{ t('iphone.cleanup.icloudUnknownBanner') }}</span>
    </div>

    <!-- Honest capability boundary notice -->
    <div
      class="flex items-start gap-10px rounded-default border border-solid border-line-subtle bg-surface-card-alt px-14px py-10px text-12px leading-[1.5] text-ink-secondary"
    >
      <OnIcon name="info" :size="15" class="mt-2px shrink-0 text-status-info" />
      <span>{{ t('iphone.cleanup.boundaryNotice') }}</span>
    </div>

    <!-- Last execution result banner -->
    <div
      v-if="lastResult"
      class="flex flex-wrap items-center justify-between gap-10px rounded-default border border-solid border-line-subtle px-14px py-12px text-12.5px text-ink-primary"
      :class="lastResult.errors.length ? 'bg-status-warning-subtle' : 'bg-status-success-subtle'"
      role="status"
    >
      <div class="flex min-w-0 flex-1 items-start gap-8px">
        <OnIcon
          :name="lastResult.errors.length ? 'triangle-alert' : 'circle-check'"
          :size="16"
          class="mt-2px shrink-0"
          :class="lastResult.errors.length ? 'text-status-warning' : 'text-status-success'"
        />
        <div class="min-w-0 flex-1">
          <div class="font-600">
            {{
              lastResult.releasedBytes > 0
                ? t('iphone.cleanup.resultBanner.summary', {
                    released: fmtBytes(lastResult.releasedBytes),
                    archived: fmtBytes(lastResult.archivedBytes)
                  })
                : lastResult.archivedBytes > 0
                  ? t('iphone.cleanup.resultBanner.archivedOnly', {
                      archived: fmtBytes(lastResult.archivedBytes)
                    })
                  : t('iphone.cleanup.resultBanner.nothingChanged')
            }}
          </div>
          <div
            v-if="lastResult.deleteChecklistPath || lastResult.recoveryPath"
            class="mt-2px font-mono text-11.5px text-ink-secondary"
          >
            {{
              lastResult.deleteChecklistPath
                ? t('iphone.cleanup.resultBanner.withChecklist', { path: lastResult.deleteChecklistPath })
                : t('iphone.cleanup.resultBanner.recoveryPath', { path: lastResult.recoveryPath })
            }}
          </div>
          <div v-if="lastResult.errors.length" class="mt-6px text-12px text-ink-primary">
            <div class="font-500">
              {{ t('iphone.cleanup.resultBanner.errorsHeading', { count: lastResult.errors.length }) }}
            </div>
            <ul class="m-0 mt-2px list-disc pl-16px font-mono text-11.5px text-ink-secondary">
              <li v-for="(errMsg, idx) in lastResult.errors" :key="idx">{{ errMsg }}</li>
            </ul>
          </div>
        </div>
      </div>
    </div>

    <!-- 4 audited cleanup categories -->
    <div class="flex flex-col gap-10px">
      <OnCard v-for="cat in plan.categories" :key="cat.id" padding="none">
        <div class="flex flex-wrap items-start gap-12px px-18px py-14px">
          <div v-if="cat.kind !== 'guide'" class="pt-2px">
            <OnCheckbox
              :model-value="selected.has(cat.id)"
              :disabled="cat.unavailableReason != null || cat.sizeBytes === 0"
              :aria-label="t(`iphone.cleanup.categories.${cat.id}.title`)"
              @update:model-value="checked => toggleCategory(cat, checked)"
            />
          </div>
          <div v-else class="pt-2px">
            <OnIcon name="info" :size="16" class="text-ink-tertiary" />
          </div>

          <div class="min-w-0 flex-1">
            <div class="flex flex-wrap items-center gap-8px">
              <span class="text-14px font-600 text-ink-primary">
                {{ t(`iphone.cleanup.categories.${cat.id}.title`) }}
              </span>
              <OnChip size="sm" :tone="riskTone(cat.risk)">
                {{ t(`iphone.cleanup.risks.${cat.risk}`) }}
              </OnChip>
              <OnChip
                v-if="cat.unavailableReason"
                size="sm"
                :tone="isNotScannedReason(cat.unavailableReason) ? 'neutral' : 'warning'"
              >
                {{
                  isNotScannedReason(cat.unavailableReason)
                    ? t('iphone.cleanup.notScannedBadge')
                    : t('iphone.cleanup.unavailableBadge')
                }}
              </OnChip>
              <OnButton v-if="cat.id === 'media'" variant="ghost" size="xs" @click="emit('openPhotos')">
                {{ t('iphone.tabs.photos') }}
              </OnButton>
              <OnChip v-if="cat.id === 'sandbox'" size="sm" tone="outline" icon="undo-2">
                {{ t('iphone.cleanup.undo30Days') }}
              </OnChip>
            </div>
            <p class="m-0 mt-4px text-12.5px leading-[1.45] text-ink-secondary">
              {{ t(`iphone.cleanup.categories.${cat.id}.description`) }}
            </p>
            <div class="mt-4px truncate font-mono text-11.5px text-ink-tertiary" :title="cat.mechanism">
              {{ cat.mechanism }}
            </div>
          </div>

          <div class="shrink-0 text-right">
            <div class="text-15px font-600 tabular-nums text-ink-primary">
              {{ cat.unavailableReason ? t('iphone.common.notProbed') : fmtBytes(cat.sizeBytes) }}
            </div>
            <div class="mt-2px text-11.5px text-ink-tertiary">
              {{
                cat.kind === 'release'
                  ? t('iphone.cleanup.kindLabels.release')
                  : cat.kind === 'archive'
                    ? t('iphone.cleanup.kindLabels.archive')
                    : t('iphone.cleanup.kindLabels.guide')
              }}
            </div>
          </div>
        </div>

        <ul
          v-if="cat.items.length"
          class="m-0 list-none border-t border-t-solid border-line-subtle bg-surface-card-alt p-0"
        >
          <li
            v-for="item in cat.items"
            :key="item.id"
            class="flex flex-wrap items-center justify-between gap-10px border-b border-b-solid border-line-subtle px-18px py-10px text-12.5px last:border-b-0"
          >
            <div class="min-w-0 flex-1">
              <div class="font-500 text-ink-primary">{{ item.name }}</div>
              <div class="mt-2px truncate font-mono text-11.5px text-ink-tertiary">
                {{ item.hint ? t('iphone.cleanup.inAppPath', { path: item.hint }) : item.path }}
              </div>
            </div>
            <span class="shrink-0 font-500 tabular-nums text-ink-secondary">{{ fmtBytes(item.sizeBytes) }}</span>
          </li>
        </ul>
        <div
          v-else
          class="border-t border-t-solid border-line-subtle bg-surface-card-alt px-18px py-10px text-12px text-ink-tertiary"
        >
          {{
            isNotScannedReason(cat.unavailableReason)
              ? t('iphone.cleanup.notScannedHint')
              : cat.unavailableReason
                ? t('iphone.cleanup.unavailableHint', { reason: cat.unavailableReason })
                : t('iphone.cleanup.categoryEmpty')
          }}
        </div>
      </OnCard>
    </div>

    <!-- High-risk experimental System Data card (excluded from reclaimable totals) -->
    <OnCard class="mt-4px">
      <div class="flex flex-wrap items-start justify-between gap-12px">
        <div class="min-w-0 flex-1">
          <div class="flex flex-wrap items-center gap-8px">
            <h3 class="m-0 text-14px font-600 text-ink-primary">
              {{
                plan.systemDataBytes != null
                  ? t('iphone.cleanup.systemData.title', { size: fmtBytes(plan.systemDataBytes) })
                  : t('iphone.cleanup.systemData.titleUnknown')
              }}
            </h3>
            <OnChip size="sm" tone="warning">{{ t('iphone.cleanup.systemData.highRiskBadge') }}</OnChip>
            <OnChip size="sm" tone="neutral">{{ t('iphone.cleanup.systemData.excludedBadge') }}</OnChip>
          </div>
          <p class="m-0 mt-6px text-12.5px leading-[1.5] text-ink-secondary">
            {{ t('iphone.cleanup.systemData.description') }}
          </p>
        </div>
        <OnButton variant="secondary" size="sm" icon="wrench" @click="sysDataOpen = true">
          {{ t('iphone.cleanup.systemData.openWizard') }}
        </OnButton>
      </div>
    </OnCard>

    <!-- Sticky action bar -->
    <div class="sticky bottom-12px z-sticky mt-6px">
      <div
        class="flex flex-wrap items-center gap-12px rounded-big border border-solid border-line-default bg-component-toast-bg py-10px pl-16px pr-10px shadow-toast backdrop-blur-8px"
        role="region"
        :aria-label="t('iphone.tabs.cleanup')"
      >
        <span class="min-w-0 flex-1">
          <span class="block text-13px font-600 text-ink-primary tabular-nums">
            {{
              t('iphone.cleanup.footer.selected', {
                count: selectedCategories.length,
                size: fmtBytes(selectedTotalBytes)
              })
            }}
          </span>
          <span class="block truncate text-12px text-ink-tertiary">
            {{
              selectedCategories.length
                ? t('iphone.cleanup.footer.note', {
                    direct: fmtBytes(selectedDirectBytes),
                    archive: fmtBytes(selectedArchiveBytes)
                  })
                : t('iphone.cleanup.footer.nothing')
            }}
          </span>
        </span>
        <OnButton
          :variant="hasSandboxSelected ? 'danger' : 'primary'"
          icon="eraser"
          :loading="busy"
          :disabled="!selectedCategories.length || busy"
          @click="confirmOpen = true"
        >
          {{ t('iphone.cleanup.footer.execute', { size: fmtBytes(selectedTotalBytes) }) }}
        </OnButton>
      </div>
    </div>

    <!-- Execution confirmation dialog -->
    <OnConfirm
      v-model:open="confirmOpen"
      :tone="hasSandboxSelected ? 'danger' : 'primary'"
      :title="t('iphone.cleanup.confirm.title')"
      :description="
        hasSandboxSelected
          ? t('iphone.cleanup.confirm.bodyWithSandbox', { recoveryDir: plan.recoveryDir })
          : t('iphone.cleanup.confirm.bodySafe')
      "
      :confirm-label="t('iphone.cleanup.confirm.confirmButton')"
      :loading="busy"
      @confirm="confirmRun"
    />

    <!-- 5-step high-risk experimental System Data wizard modal -->
    <OnModal
      v-model:open="sysDataOpen"
      size="lg"
      :title="t('iphone.cleanup.systemData.wizardTitle')"
      :description="t('iphone.cleanup.systemData.wizardDisclaimer')"
    >
      <ol class="m-0 flex list-none flex-col gap-10px p-0">
        <li
          v-for="step in [1, 2, 3, 4, 5]"
          :key="step"
          class="flex items-start gap-12px rounded-default border border-solid border-line-subtle bg-surface-card-alt p-12px"
        >
          <span
            class="grid h-22px w-22px shrink-0 place-items-center rounded-full bg-surface-chip text-12px font-600 tabular-nums text-ink-primary"
          >
            {{ step }}
          </span>
          <div class="min-w-0 flex-1">
            <div class="flex flex-wrap items-center gap-8px">
              <span class="text-13px font-600 text-ink-primary">
                {{ t(`iphone.cleanup.systemData.steps.s${step}.title`) }}
              </span>
              <OnChip v-if="step === 2 || step === 3" size="sm" tone="warning">
                {{ t('iphone.cleanup.systemData.phoneSideStep') }}
              </OnChip>
            </div>
            <p class="m-0 mt-4px text-12px leading-[1.5] text-ink-secondary">
              {{ t(`iphone.cleanup.systemData.steps.s${step}.body`) }}
            </p>
          </div>
        </li>
      </ol>
      <template #footer>
        <OnButton variant="ghost" @click="sysDataOpen = false">{{ t('iphone.common.close') }}</OnButton>
        <OnButton
          variant="primary"
          icon="hard-drive"
          @click="
            sysDataOpen = false;
            emit('startEncryptedBackup');
          "
        >
          {{ t('iphone.cleanup.systemData.startStep1') }}
        </OnButton>
      </template>
    </OnModal>
  </div>
</template>
