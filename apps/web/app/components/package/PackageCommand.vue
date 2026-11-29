<script setup lang="ts">
import { nextTick, onBeforeUnmount, onMounted, ref, useId, watch } from 'vue';
import { OnIcon } from '@opennavo/ui';
import { useUiMessages } from '@opennavo/ui';

export interface OnInstallCommandProps {
  command: string;
  copyLabel: string;
  /** Title defaults to Install command; desktop clarifies this is the command OpenNavo executes. */
  title?: string;
  /** Copy implementation, browser clipboard by default; desktop may supply a plugin. */
  copy?: (text: string) => Promise<void>;
}

const props = defineProps<OnInstallCommandProps>();

const emit = defineEmits<{ copied: [command: string]; copyFailed: [error: unknown] }>();

const messages = useUiMessages();
const copied = ref(false);
const expanded = ref(false);
const overflowing = ref(false);
const commandId = useId();
const codeEl = ref<HTMLElement>();
let timer: ReturnType<typeof setTimeout> | undefined;
let observer: ResizeObserver | undefined;

function measureOverflow() {
  const el = codeEl.value;
  if (!el || expanded.value) return;
  overflowing.value = el.scrollWidth > el.clientWidth;
}

function toggleExpanded() {
  expanded.value = !expanded.value;
  if (!expanded.value) void nextTick(measureOverflow);
}

async function copyCommand() {
  const write = props.copy ?? ((text: string) => navigator.clipboard.writeText(text));
  try {
    await write(props.command);
    copied.value = true;
    emit('copied', props.command);
    clearTimeout(timer);
    // After copying, show Copied for 1.5 seconds (08 §8.19).
    timer = setTimeout(() => {
      copied.value = false;
    }, 1500);
  } catch (error) {
    emit('copyFailed', error);
  }
}

watch(
  () => props.command,
  () => {
    expanded.value = false;
    overflowing.value = false;
    void nextTick(measureOverflow);
  }
);

onMounted(() => {
  measureOverflow();
  if (typeof ResizeObserver !== 'undefined' && codeEl.value) {
    observer = new ResizeObserver(measureOverflow);
    observer.observe(codeEl.value);
  }
  const fonts = typeof document === 'undefined' ? undefined : document.fonts;
  void fonts?.ready.then(measureOverflow);
});

onBeforeUnmount(() => {
  clearTimeout(timer);
  observer?.disconnect();
});
</script>

<template>
  <div class="flex flex-col gap-10px">
    <div class="flex min-w-0 items-center justify-between gap-12px">
      <span class="min-w-0 truncate text-11.5px text-ink-tertiary">{{ title ?? messages.installCommand.title }}</span>
      <div class="flex shrink-0 items-center gap-10px">
        <button
          v-if="overflowing"
          type="button"
          class="m-0 inline-flex items-center gap-3px rounded-tiny border-none bg-transparent p-0 font-sans text-12px text-ink-secondary outline-none transition-colors duration-fast hover:text-ink-primary focus-visible:shadow-focus-ring"
          :aria-expanded="expanded ? 'true' : 'false'"
          :aria-controls="commandId"
          @click="toggleExpanded"
        >
          <span>{{ expanded ? messages.installCommand.collapse : messages.installCommand.expand }}</span>
          <OnIcon :name="expanded ? 'lucide:chevron-up' : 'lucide:chevron-down'" :size="13" />
        </button>
        <button
          type="button"
          :aria-label="copyLabel"
          class="m-0 inline-flex items-center gap-4px rounded-tiny border-none bg-transparent p-0 font-sans text-12px text-ink-secondary outline-none transition-colors duration-fast hover:text-ink-primary focus-visible:shadow-focus-ring"
          @click="copyCommand"
        >
          <OnIcon :name="copied ? 'lucide:check' : 'lucide:copy'" :size="13" />
          <span aria-live="polite">{{ copied ? messages.action.copied : messages.action.copy }}</span>
        </button>
      </div>
    </div>
    <!--
      The command is one text node (C7): the "$ " prompt is drawn by CSS, so copying, crawlers and text
      extraction read exactly the command that runs. Long commands stay on one line and ellipsize.
    -->
    <pre
      :id="commandId"
      :title="expanded ? undefined : command.trim()"
      class="m-0 min-w-0 overflow-hidden rounded-default border border-solid border-line-subtle bg-surface-inset px-14px py-12px font-mono text-11.5px leading-[1.6] text-ink-primary"
    ><code
      ref="codeEl"
      class="on-command block"
      :class="expanded ? 'on-command-expanded' : 'truncate'"
      >{{ command.trim() }}</code
    ></pre>
  </div>
</template>

<style scoped>
.on-command::before {
  content: '$ ';
  color: var(--on-brand-salmon);
  user-select: none;
}

.on-command-expanded {
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
</style>
