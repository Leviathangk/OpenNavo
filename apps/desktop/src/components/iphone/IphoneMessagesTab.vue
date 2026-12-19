<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import { formatBytes, formatDate, formatRelativeTime } from '@opennavo/shared';
import { OnButton, OnCard, OnCheckbox, OnChip, OnEmpty, OnIcon, OnModal } from '@opennavo/ui';
import type {
  IphoneMessageExportFormat,
  IphoneMessageExportResult,
  IphoneMessageItem,
  IphoneMessageSource,
  IphoneMessagesOverview
} from '@/ipc/bindings';
import type { IphoneSelectedThread } from '@/stores/iphone';
import { useAppLocale } from '@/composables/useAppLocale';

const props = defineProps<{
  overview: IphoneMessagesOverview | null;
  threadItems: IphoneMessageItem[];
  selectedThread?: IphoneSelectedThread | null;
  loadedThreadKey?: IphoneSelectedThread | null;
  threadError?: string | null;
  lastExport: IphoneMessageExportResult | null;
  locked?: boolean;
  snapshotId?: string | null;
  snapshotName?: string;
  canBackupRefresh: boolean;
  busy?: boolean;
}>();

const emit = defineEmits<{
  unlockSnapshot: [passcode: string];
  selectThread: [source: IphoneMessageSource, threadId: string];
  exportThread: [
    source: IphoneMessageSource,
    threadId: string,
    title: string,
    format: IphoneMessageExportFormat,
    includeSourceHeader: boolean
  ];
  backupAndRefresh: [];
}>();

const { t } = useI18n();
const { appLocale } = useAppLocale();
const fmtBytes = (bytes: number) => formatBytes(bytes, { locale: appLocale.value });

const unlockPasscode = ref('');
const activeSource = ref<IphoneMessageSource>('imessage');
const selectedThreadId = ref<string | null>(null);
const pdfPreviewOpen = ref(false);
const includeSourceHeader = ref(true);

watch(
  () => props.snapshotId,
  () => {
    unlockPasscode.value = '';
    selectedThreadId.value = null;
    pdfPreviewOpen.value = false;
  }
);

function submitUnlock() {
  const code = unlockPasscode.value;
  if (!code) return;
  emit('unlockSnapshot', code);
}

const matchingOverview = computed(() => {
  if (props.locked || !props.overview) return null;
  if (props.snapshotId && props.overview.snapshotId !== props.snapshotId) return null;
  return props.overview;
});

const sources: { id: IphoneMessageSource; icon: string }[] = [
  { id: 'imessage', icon: 'message-circle' },
  { id: 'whatsapp', icon: 'message-circle' },
  { id: 'calls', icon: 'phone' },
  { id: 'voicemail', icon: 'voicemail' },
  { id: 'notes', icon: 'notebook-pen' }
];

const sourceThreads = computed(() =>
  (matchingOverview.value?.threads ?? []).filter(th => th.source === activeSource.value)
);

// Single source of truth for selected thread across snapshot + source + threadId.
const activeThread = computed(() => {
  const ov = matchingOverview.value;
  if (!ov) return null;
  const storeSel = props.selectedThread;
  if (storeSel && storeSel.snapshotId === ov.snapshotId && storeSel.source === activeSource.value) {
    const exact = sourceThreads.value.find(th => th.id === storeSel.threadId);
    if (exact) return exact;
  }
  if (selectedThreadId.value) {
    const local = sourceThreads.value.find(th => th.id === selectedThreadId.value);
    if (local) return local;
  }
  return sourceThreads.value[0] ?? null;
});

// Only expose `threadItems` when they strictly match the currently displayed `(snapshotId, source, threadId)`.
const threadItemsMatchActive = computed(() => {
  const ov = matchingOverview.value;
  const th = activeThread.value;
  const loaded = props.loadedThreadKey;
  if (!ov || !th) return false;
  if (!loaded) return false;
  return loaded.snapshotId === ov.snapshotId && loaded.source === th.source && loaded.threadId === th.id;
});

const visibleThreadItems = computed(() => (threadItemsMatchActive.value ? props.threadItems : []));

watch(
  () => props.selectedThread,
  sel => {
    const ov = matchingOverview.value;
    if (!sel || !ov || sel.snapshotId !== ov.snapshotId) return;
    if (sel.source === activeSource.value) {
      selectedThreadId.value = sel.threadId;
    }
  },
  { immediate: true }
);

watch(
  [matchingOverview, activeSource],
  () => {
    const ov = matchingOverview.value;
    if (!ov || (activeSource.value !== 'imessage' && activeSource.value !== 'whatsapp')) return;
    const first = sourceThreads.value[0];
    if (!first) return;
    // Reuse store selection for this `(snapshotId, source)` instead of firing a duplicate request.
    const storeSel = props.selectedThread;
    if (
      storeSel &&
      storeSel.snapshotId === ov.snapshotId &&
      storeSel.source === activeSource.value &&
      sourceThreads.value.some(th => th.id === storeSel.threadId)
    ) {
      selectedThreadId.value = storeSel.threadId;
      return;
    }
    if (!sourceThreads.value.some(th => th.id === selectedThreadId.value)) {
      selectedThreadId.value = first.id;
      emit('selectThread', first.source, first.id);
    }
  },
  { immediate: true }
);

function pickThread(source: IphoneMessageSource, threadId: string) {
  selectedThreadId.value = threadId;
  pdfPreviewOpen.value = false;
  emit('selectThread', source, threadId);
}

function sourceError(id: IphoneMessageSource): string | null {
  return matchingOverview.value?.sourceErrors?.[id] ?? null;
}

const activeSourceError = computed(() => sourceError(activeSource.value));

function sourceCount(id: IphoneMessageSource): number | string {
  if (sourceError(id)) return t('iphone.messages.sourceErrorCount');
  const counts = matchingOverview.value?.counts;
  if (!counts) return 0;
  return counts[id] ?? 0;
}

function formatDuration(secs: number): string {
  const m = Math.floor(secs / 60);
  const s = secs % 60;
  return m > 0 ? t('iphone.messages.durationMinSec', { min: m, sec: s }) : t('iphone.messages.durationSec', { sec: s });
}

function exportFormat(format: IphoneMessageExportFormat) {
  if (!activeThread.value) return;
  if (format === 'pdf') {
    pdfPreviewOpen.value = true;
    return;
  }
  emit('exportThread', activeThread.value.source, activeThread.value.id, activeThread.value.title, format, true);
}

function confirmPdfExport() {
  if (!activeThread.value) return;
  pdfPreviewOpen.value = false;
  emit(
    'exportThread',
    activeThread.value.source,
    activeThread.value.id,
    activeThread.value.title,
    'pdf',
    includeSourceHeader.value
  );
}
</script>

<template>
  <OnCard v-if="locked">
    <OnEmpty
      icon="lucide:lock"
      :title="t('iphone.messages.unlockTitle', { device: snapshotName ?? t('iphone.header.offlineBadge') })"
      :description="t('iphone.messages.unlockBody')"
    >
      <template #actions>
        <form class="flex flex-wrap items-center justify-center gap-8px" @submit.prevent="submitUnlock">
          <input
            v-model="unlockPasscode"
            type="password"
            :placeholder="t('iphone.backups.passcodePlaceholder')"
            :aria-label="t('iphone.backups.passcodePlaceholder')"
            class="h-32px w-220px rounded-small border border-solid border-line-default bg-surface-control px-10px text-12.5px text-ink-primary outline-none focus-visible:shadow-focus-ring"
          />
          <OnButton
            type="submit"
            variant="primary"
            size="sm"
            icon="lock"
            :loading="busy"
            :disabled="!unlockPasscode || busy"
          >
            {{ t('iphone.messages.unlockAction') }}
          </OnButton>
        </form>
      </template>
    </OnEmpty>
  </OnCard>

  <div v-else-if="matchingOverview" class="flex flex-col gap-12px">
    <!-- Combined top toolbar: source selector + compact backup snapshot metadata & refresh -->
    <div
      class="flex flex-wrap items-center justify-between gap-10px rounded-big border border-solid border-line-subtle bg-surface-card px-14px py-10px"
    >
      <div class="flex flex-wrap items-center gap-6px">
        <OnButton
          v-for="src in sources"
          :key="src.id"
          size="xs"
          :icon="sourceError(src.id) ? 'triangle-alert' : src.icon"
          :variant="activeSource === src.id ? 'primary' : 'secondary'"
          @click="activeSource = src.id"
        >
          {{ t(`iphone.messages.sources.${src.id}`, { count: sourceCount(src.id) }) }}
        </OnButton>
      </div>

      <div class="flex flex-wrap items-center gap-8px text-12px text-ink-tertiary" role="status">
        <span
          class="inline-flex items-center gap-6px"
          :title="
            t('iphone.messages.backupSourceBanner', {
              time: formatRelativeTime(matchingOverview.snapshotAt * 1000, { locale: appLocale }),
              date: formatDate(matchingOverview.snapshotAt * 1000, { locale: appLocale })
            })
          "
        >
          <OnIcon name="clock" :size="13" class="shrink-0 text-status-info" />
          <span>
            {{
              t('iphone.messages.backupSourceCompact', {
                time: formatRelativeTime(matchingOverview.snapshotAt * 1000, { locale: appLocale })
              })
            }}
          </span>
        </span>
        <OnButton
          variant="secondary"
          size="xs"
          icon="refresh-cw"
          :disabled="!canBackupRefresh || busy"
          @click="emit('backupAndRefresh')"
        >
          {{ t('iphone.messages.backupAndRefresh') }}
        </OnButton>
      </div>
    </div>

    <!-- Last export banner -->
    <div
      v-if="lastExport"
      class="flex flex-wrap items-center gap-8px rounded-default border border-solid border-line-subtle bg-status-success-subtle px-14px py-10px text-12px text-ink-primary"
      role="status"
    >
      <OnIcon name="circle-check" :size="15" class="shrink-0 text-status-success" />
      <span>
        {{
          t('iphone.messages.exportSuccess', {
            count: lastExport.recordCount,
            path: lastExport.outputPath
          })
        }}
      </span>
    </div>

    <!-- Per-source read/decrypt/WAL error card (distinguished from genuinely empty sources) -->
    <OnCard v-if="activeSourceError">
      <div
        class="flex items-start gap-10px rounded-default border border-solid border-line-subtle bg-status-warning-subtle px-14px py-12px text-12.5px leading-[1.5] text-ink-primary"
        role="alert"
      >
        <OnIcon name="triangle-alert" :size="16" class="mt-2px shrink-0 text-status-warning" />
        <div class="min-w-0 flex-1">
          <div class="font-600">{{ t('iphone.messages.sourceReadFailedTitle') }}</div>
          <div class="mt-4px break-all font-mono text-11.5px text-ink-secondary">{{ activeSourceError }}</div>
        </div>
      </div>
    </OnCard>

    <!-- Equal-height split-pane chat viewer: iMessage / WhatsApp -->
    <div
      v-else-if="activeSource === 'imessage' || activeSource === 'whatsapp'"
      class="grid h-480px grid-cols-[280px_minmax(0,1fr)] gap-14px max-[900px]:h-auto max-[900px]:grid-cols-1"
    >
      <OnCard padding="none" class="flex min-h-0 flex-col overflow-hidden">
        <div
          class="shrink-0 border-b border-b-solid border-line-subtle px-14px py-10px text-12px font-600 text-ink-tertiary"
        >
          {{ t('iphone.messages.threadsHeader', { count: sourceThreads.length }) }}
        </div>
        <div v-if="sourceThreads.length" class="flex min-h-0 flex-1 flex-col overflow-y-auto">
          <button
            v-for="th in sourceThreads"
            :key="th.id"
            type="button"
            class="w-full shrink-0 cursor-pointer border-0 border-b border-b-solid border-line-subtle bg-transparent px-14px py-12px text-left transition-colors duration-fast ease-standard last:border-b-0 outline-none focus-visible:shadow-focus-ring"
            :class="activeThread?.id === th.id ? 'bg-component-item-active' : 'hover:bg-surface-card-alt'"
            @click="pickThread(th.source, th.id)"
          >
            <div class="flex items-center justify-between gap-6px">
              <span class="truncate text-13px font-600 text-ink-primary">{{ th.title }}</span>
              <span class="shrink-0 text-11px tabular-nums text-ink-tertiary">
                {{ formatDate(th.lastAt * 1000, { locale: appLocale }) }}
              </span>
            </div>
            <div class="mt-2px truncate text-12px text-ink-secondary">{{ th.snippet }}</div>
            <div class="mt-4px flex items-center gap-8px text-11px tabular-nums text-ink-tertiary">
              <span>{{ t('iphone.messages.messageCount', { count: th.messageCount }) }}</span>
              <span v-if="th.attachmentCount > 0">
                {{ t('iphone.messages.attachmentCount', { count: th.attachmentCount }) }}
              </span>
            </div>
          </button>
        </div>
        <OnEmpty
          v-else
          icon="lucide:message-circle"
          :title="t('iphone.messages.noThreadsTitle')"
          :description="t('iphone.messages.noThreadsBody')"
        />
      </OnCard>

      <OnCard padding="none" class="flex min-h-0 flex-col overflow-hidden">
        <template v-if="activeThread">
          <div
            class="flex shrink-0 flex-wrap items-center justify-between gap-10px border-b border-b-solid border-line-subtle px-16px py-12px"
          >
            <div class="min-w-0 flex-1">
              <div class="truncate text-14px font-600 text-ink-primary">{{ activeThread.title }}</div>
              <div class="mt-2px truncate font-mono text-11.5px text-ink-tertiary">{{ activeThread.handle }}</div>
            </div>
            <div class="flex flex-wrap items-center gap-6px">
              <OnButton
                variant="secondary"
                size="xs"
                :disabled="busy || Boolean(threadError) || !threadItemsMatchActive"
                @click="exportFormat('csv')"
              >
                {{ t('iphone.messages.exportCsv') }}
              </OnButton>
              <OnButton
                variant="secondary"
                size="xs"
                :disabled="busy || Boolean(threadError) || !threadItemsMatchActive"
                @click="exportFormat('html')"
              >
                {{ t('iphone.messages.exportHtml') }}
              </OnButton>
              <OnButton
                variant="primary"
                size="xs"
                icon="file-text"
                :disabled="busy || Boolean(threadError) || !threadItemsMatchActive"
                @click="exportFormat('pdf')"
              >
                {{ t('iphone.messages.exportPdf') }}
              </OnButton>
            </div>
          </div>

          <div
            v-if="threadError"
            class="flex items-start gap-8px bg-status-warning-subtle px-16px py-14px text-12.5px text-ink-primary"
            role="alert"
          >
            <OnIcon name="triangle-alert" :size="15" class="mt-2px shrink-0 text-status-warning" />
            <span>{{ t('iphone.messages.threadLoadFailed') }}: {{ threadError }}</span>
          </div>
          <div v-else class="flex min-h-0 flex-1 flex-col gap-10px overflow-y-auto bg-surface-inset p-16px">
            <div
              v-for="msg in visibleThreadItems"
              :key="msg.id"
              class="flex flex-col"
              :class="msg.fromMe ? 'items-end' : 'items-start'"
            >
              <div
                class="max-w-[78%] rounded-big border border-solid px-12px py-8px text-13px leading-[1.45]"
                :class="
                  msg.fromMe
                    ? 'border-line-subtle bg-accent-coral-subtle text-ink-primary'
                    : 'border-line-subtle bg-surface-card text-ink-primary'
                "
              >
                <div class="whitespace-pre-wrap break-words">{{ msg.text }}</div>
                <div
                  v-if="msg.attachmentName"
                  class="mt-6px flex items-center gap-6px rounded-small bg-surface-card-alt px-8px py-4px font-mono text-11.5px text-ink-secondary"
                >
                  <OnIcon name="paperclip" :size="12" />
                  <span class="truncate">{{ msg.attachmentName }}</span>
                  <span v-if="msg.attachmentSize" class="shrink-0 tabular-nums text-ink-tertiary">
                    {{ fmtBytes(msg.attachmentSize) }}
                  </span>
                </div>
              </div>
              <div class="mt-3px text-11px tabular-nums text-ink-tertiary">
                {{ msg.sender }} · {{ formatDate(msg.sentAt * 1000, { locale: appLocale }) }}
              </div>
            </div>
          </div>
        </template>
        <OnEmpty
          v-else
          icon="lucide:message-circle"
          :title="t('iphone.messages.selectThreadTitle')"
          :description="t('iphone.messages.selectThreadBody')"
        />
      </OnCard>
    </div>

    <!-- Call History -->
    <OnCard v-else-if="activeSource === 'calls'" padding="none">
      <div class="border-b border-b-solid border-line-subtle px-18px py-12px text-14px font-600 text-ink-primary">
        {{ t('iphone.messages.callsTitle') }}
      </div>
      <ul v-if="matchingOverview.calls.length" class="m-0 list-none p-0">
        <li
          v-for="call in matchingOverview.calls"
          :key="call.id"
          class="flex flex-wrap items-center justify-between gap-10px border-b border-b-solid border-line-subtle px-18px py-10px text-13px last:border-b-0"
        >
          <div>
            <div class="font-500 text-ink-primary">{{ call.contact }}</div>
            <div class="font-mono text-11.5px text-ink-tertiary">{{ call.address }}</div>
          </div>
          <div class="flex items-center gap-10px">
            <OnChip size="sm" :tone="call.direction === 'missed' ? 'danger' : 'neutral'">
              {{ t(`iphone.messages.callDirection.${call.direction}`) }}
            </OnChip>
            <span class="text-12px tabular-nums text-ink-secondary">{{ formatDuration(call.durationSecs) }}</span>
            <span class="text-12px tabular-nums text-ink-tertiary">
              {{ formatDate(call.startedAt * 1000, { locale: appLocale }) }}
            </span>
          </div>
        </li>
      </ul>
      <OnEmpty v-else icon="lucide:phone" :title="t('iphone.messages.noRecords')" />
    </OnCard>

    <!-- Voicemail -->
    <OnCard v-else-if="activeSource === 'voicemail'" padding="none">
      <div class="border-b border-b-solid border-line-subtle px-18px py-12px text-14px font-600 text-ink-primary">
        {{ t('iphone.messages.voicemailTitle') }}
      </div>
      <ul v-if="matchingOverview.voicemails.length" class="m-0 list-none p-0">
        <li
          v-for="vm in matchingOverview.voicemails"
          :key="vm.id"
          class="flex flex-wrap items-center justify-between gap-10px border-b border-b-solid border-line-subtle px-18px py-10px text-13px last:border-b-0"
        >
          <div class="flex items-center gap-10px">
            <OnIcon name="file-audio" :size="16" class="text-ink-tertiary" />
            <div>
              <div class="font-500 text-ink-primary">{{ vm.sender }}</div>
              <div class="font-mono text-11.5px text-ink-tertiary">{{ vm.filename }}</div>
            </div>
          </div>
          <div class="flex items-center gap-10px text-12px tabular-nums text-ink-secondary">
            <span>{{ formatDuration(vm.durationSecs) }}</span>
            <span>{{ fmtBytes(vm.sizeBytes) }}</span>
            <span class="text-ink-tertiary">{{ formatDate(vm.recordedAt * 1000, { locale: appLocale }) }}</span>
          </div>
        </li>
      </ul>
      <OnEmpty v-else icon="lucide:voicemail" :title="t('iphone.messages.noRecords')" />
    </OnCard>

    <!-- Notes -->
    <OnCard v-else padding="none">
      <div class="border-b border-b-solid border-line-subtle px-18px py-12px text-14px font-600 text-ink-primary">
        {{ t('iphone.messages.notesTitle') }}
      </div>
      <ul v-if="matchingOverview.notes.length" class="m-0 list-none p-0">
        <li
          v-for="note in matchingOverview.notes"
          :key="note.id"
          class="flex flex-wrap items-center justify-between gap-10px border-b border-b-solid border-line-subtle px-18px py-12px last:border-b-0"
        >
          <div class="min-w-0 flex-1">
            <div class="text-13px font-600 text-ink-primary">{{ note.title }}</div>
            <div class="mt-2px truncate text-12px text-ink-secondary">{{ note.snippet }}</div>
          </div>
          <div class="flex items-center gap-8px text-11.5px text-ink-tertiary">
            <OnChip size="sm" tone="neutral">{{ note.folder }}</OnChip>
            <span class="tabular-nums">{{ formatDate(note.updatedAt * 1000, { locale: appLocale }) }}</span>
          </div>
        </li>
      </ul>
      <OnEmpty v-else icon="lucide:notebook-pen" :title="t('iphone.messages.noRecords')" />
    </OnCard>

    <!-- Honest PDF preview modal -->
    <OnModal
      v-model:open="pdfPreviewOpen"
      size="md"
      :title="t('iphone.messages.pdfModal.title')"
      :description="t('iphone.messages.pdfModal.honestNote')"
    >
      <div class="flex flex-col gap-12px">
        <div class="rounded-default border border-solid border-line-subtle bg-surface-card-alt p-12px text-12.5px">
          <div class="font-600 text-ink-primary">{{ activeThread?.title }}</div>
          <div class="mt-4px text-ink-secondary">
            {{
              t('iphone.messages.pdfModal.metaLine', {
                count: visibleThreadItems.length,
                date: formatDate(matchingOverview.snapshotAt * 1000, { locale: appLocale })
              })
            }}
          </div>
        </div>
        <OnCheckbox v-model="includeSourceHeader">
          <span class="text-13px text-ink-primary">{{ t('iphone.messages.pdfModal.includeHeader') }}</span>
        </OnCheckbox>
      </div>
      <template #footer>
        <OnButton variant="ghost" @click="pdfPreviewOpen = false">{{ t('iphone.common.cancel') }}</OnButton>
        <OnButton variant="primary" icon="file-text" :loading="busy" @click="confirmPdfExport">
          {{ t('iphone.messages.pdfModal.confirmExport') }}
        </OnButton>
      </template>
    </OnModal>
  </div>

  <OnCard v-else>
    <OnEmpty
      icon="lucide:message-circle"
      :title="t('iphone.messages.emptySnapshotTitle')"
      :description="t('iphone.messages.emptySnapshotBody')"
    />
  </OnCard>
</template>
