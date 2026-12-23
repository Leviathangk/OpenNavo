<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from 'vue';
import { useI18n } from 'vue-i18n';
import { isTauri } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { formatBytes } from '@opennavo/shared';
import { OnButton, OnLogo } from '@opennavo/ui';
import type { McpConfirmView } from '@/ipc/bindings';
import { commands } from '@/ipc/client';
import { useAppLocale } from '@/composables/useAppLocale';

// One confirmation (a Local MCP write, an opennavo:// deep-link install, or one of OpenNavo's own destructive commands:
// Brewfile install, cleanup, uninstall, emptying from the Trash), in the window Rust creates for it. Everything shown comes from Rust as plain
// text (already filtered for display) and is rendered with text interpolation only. Deny is the default: Return,
// Escape and closing the window all deny. Allow takes a click or Command-Return while Allow holds focus, and Rust
// refuses it for about a second after this page first reads the request, whatever this page shows.
const { t } = useI18n();
const { appLocale } = useAppLocale();
const view = ref<McpConfirmView | null>(null);
const armed = ref(false);
const answering = ref(false);
const failure = ref<'expired' | 'failed' | null>(null);
const denyButton = ref<{ $el?: HTMLElement } | null>(null);
const allowButton = ref<{ $el?: HTMLElement } | null>(null);
const REARM_DELAY_MS = 1000;
let arming: ReturnType<typeof setTimeout> | undefined;
let allowDelayMs = REARM_DELAY_MS;
let armedDeadlineMs = 0;

/** Rust creates this window hidden; showing it after the prompt is painted avoids a blank first frame. */
async function revealWindow() {
  if (!isTauri()) return;
  try {
    const current = getCurrentWindow();
    await current.show();
    await current.setFocus();
  } catch (error) {
    // The Rust fallback still shows the window after the page loads.
    console.error('The confirmation window could not show itself', error);
  }
}

function arm(afterMs: number) {
  armed.value = false;
  clearTimeout(arming);
  const delay = Math.max(0, afterMs);
  armedDeadlineMs = Date.now() + delay;
  arming = setTimeout(() => {
    armedDeadlineMs = 0;
    armed.value = true;
  }, delay);
}

function armAtLeast(afterMs: number) {
  const remaining = armedDeadlineMs > 0 ? armedDeadlineMs - Date.now() : 0;
  if (remaining > 0 && remaining >= afterMs) return;
  arm(afterMs);
}

function onWindowFocus(event: FocusEvent) {
  if (event.target !== event.currentTarget || !view.value || answering.value) return;
  // Rust restarts the full ALLOW_ARM_DELAY (1000 ms) on WindowEvent::Focused(true); keep the UI
  // button aligned even when the initial allowAfterMs snapshot was shorter.
  arm(Math.max(REARM_DELAY_MS, allowDelayMs));
}

async function load() {
  const result = await commands.mcpConfirmGet().catch(() => null);
  view.value = result?.status === 'ok' ? result.data : null;
  if (!view.value) {
    failure.value = 'expired';
  } else {
    allowDelayMs = Math.max(0, view.value.allowAfterMs);
  }
  await nextTick();
  await revealWindow();
  if (view.value) {
    // Start the UI arm delay only after revealWindow() has shown and focused the window, because
    // show() triggers WindowEvent::Focused(true) and resets Rust's ALLOW_ARM_DELAY. Never shorten
    // a full REARM_DELAY_MS timer that onWindowFocus already started while revealWindow() was awaiting.
    armAtLeast(allowDelayMs);
    denyButton.value?.$el?.focus();
  }
}

async function answer(allow: boolean) {
  if (!view.value || answering.value || (allow && !armed.value)) return;
  answering.value = true;
  failure.value = null;
  try {
    const result = await commands.mcpConfirmAnswer(view.value.id, allow);
    if (result.status === 'ok') return;
    if (result.error.code === 'E_CONFIRMATION_TOO_EARLY') {
      const refreshed = await commands.mcpConfirmGet().catch(() => null);
      const remaining = refreshed?.status === 'ok' && refreshed.data ? refreshed.data.allowAfterMs : 300;
      arm(Math.max(100, remaining));
    } else {
      failure.value = result.error.code === 'E_CONFIRMATION_EXPIRED' ? 'expired' : 'failed';
    }
  } catch {
    failure.value = 'failed';
  } finally {
    answering.value = false;
  }
}

// Return, Space and Escape never approve on their own, wherever the focus is (Tab onto Allow included): they deny.
// The browser activates a focused button on Return keydown and Space keyup, so both phases are cancelled before it can.
// The one keyboard way to allow is Command-Return, and only while Allow itself holds focus: a deliberate chord on the
// approving control, never a lone key. Deny keeps the initial focus, so that chord also needs a Tab first (#104 A-2).
const ANSWER_KEYS = new Set(['Enter', 'Escape', ' ', 'Spacebar']);
// A chord with no other modifier, and not mid-composition: a Chinese or Japanese input method emits Enter as well.
function isAllowChord(event: KeyboardEvent) {
  return event.metaKey && !event.ctrlKey && !event.altKey && !event.shiftKey && !event.isComposing;
}
function onKey(event: KeyboardEvent) {
  if (!ANSWER_KEYS.has(event.key)) return;
  event.preventDefault();
  event.stopPropagation();
  if (event.type !== 'keydown') return;
  const onAllow = document.activeElement === allowButton.value?.$el;
  void answer(event.key === 'Enter' && onAllow && isAllowChord(event));
}

onMounted(() => {
  window.addEventListener('keydown', onKey, true);
  window.addEventListener('keyup', onKey, true);
  window.addEventListener('focus', onWindowFocus);
  void load();
});
onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKey, true);
  window.removeEventListener('keyup', onKey, true);
  window.removeEventListener('focus', onWindowFocus);
  clearTimeout(arming);
});

const caller = computed(() => {
  const current = view.value;
  if (!current) return '';
  if (current.signer) return current.signer;
  if (current.callerPath) return t('mcpConfirm.unsigned', { path: current.callerPath });
  return t('mcpConfirm.unknownCaller');
});
const isInstall = computed(() => view.value?.action !== 'uninstall');
const deepLink = computed(() => view.value?.origin === 'deepLink');
// OpenNavo's own window asked (Rust builds the list from its plan; the main window can't answer it).
const fromApp = computed(() => view.value?.origin === 'app');
// A cleanup asked for over Local MCP arrives with the same file list OpenNavo's own window draws, but
// an AI app asked for it: it keeps that layout and still names its caller like every other MCP request.
const mcpCleanup = computed(() => view.value?.origin === 'mcp' && view.value?.action === 'cleanup');
const ownLayout = computed(() => fromApp.value || mcpCleanup.value);
const isCollection = computed(() => view.value?.action === 'installCollection');
const isBrewfile = computed(() => fromApp.value && view.value?.action === 'brewfileInstall');
const appAction = computed(() => (ownLayout.value ? (view.value?.action ?? '') : ''));
const hasList = computed(() => isCollection.value || (ownLayout.value && Boolean(view.value?.items.length)));
const title = computed(() => {
  if (ownLayout.value) return t(`mcpConfirm.own.${appAction.value}.title`);
  return deepLink.value ? t('mcpConfirm.titleDeepLink') : t('mcpConfirm.title');
});
const intro = computed(() => {
  if (ownLayout.value) return t(`mcpConfirm.own.${appAction.value}.intro`);
  if (isCollection.value) return t('mcpConfirm.introCollection');
  if (deepLink.value) return t('mcpConfirm.introDeepLink');
  return isInstall.value ? t('mcpConfirm.introInstall') : t('mcpConfirm.introUninstall');
});
const badge = computed(() => {
  if (ownLayout.value) return t(`mcpConfirm.own.${appAction.value}.badge`);
  if (isCollection.value) return t('mcpConfirm.collection');
  return isInstall.value ? t('mcpConfirm.install') : t('mcpConfirm.uninstall');
});
const summary = computed(() => {
  const current = view.value;
  if (!current) return '';
  if (isCollection.value || isBrewfile.value)
    return t('mcpConfirm.collectionSummary', {
      count: current.items.length,
      install: current.installCount,
      skip: current.items.length - current.installCount
    });
  const size = formatBytes(current.bytes ?? 0, { locale: appLocale.value });
  return t('mcpConfirm.own.summary', { count: current.installCount, size }, { plural: current.installCount });
});
// Local MCP and deep links keep their line. A request that shows the file list says what happens to the
// files instead; when the red "can't be recovered" line is already shown, it says it once.
const footer = computed(() => {
  const current = view.value;
  if (!current) return '';
  if (!ownLayout.value) return t('mcpConfirm.footer');
  if (current.permanent) return '';
  if (current.action === 'uninstall') return t('mcpConfirm.own.footer.trash');
  if (current.action === 'cleanup') return t('mcpConfirm.own.footer.cleanup');
  if (current.action === 'brewfileInstall') return t('mcpConfirm.own.footer.brewfileInstall');
  return '';
});
// Rust lists at most 200 rows; the count above still covers everything.
const unlisted = computed(() =>
  ownLayout.value && !isBrewfile.value && view.value
    ? Math.max(0, view.value.installCount - view.value.items.length)
    : 0
);
</script>

<template>
  <main class="box-border flex h-screen flex-col bg-surface-canvas px-24px pb-20px pt-22px font-sans text-ink-primary">
    <template v-if="view">
      <header class="flex shrink-0 items-center gap-12px">
        <OnLogo :size="30" />
        <div class="min-w-0">
          <h1 class="m-0 text-16px font-650 leading-[1.3]">
            {{ title }}
          </h1>
          <p class="m-0 mt-2px text-12.5px text-ink-secondary">
            {{ intro }}
          </p>
        </div>
      </header>

      <section
        class="mt-16px flex min-h-0 flex-col rounded-default border border-solid border-line-subtle bg-surface-raised px-16px py-14px"
        data-test="mcp-confirm-request"
      >
        <div class="flex items-baseline justify-between gap-12px">
          <span class="min-w-0 break-words text-15px font-650">{{ fromApp ? view.name || summary : view.name }}</span>
          <span
            class="shrink-0 rounded-full px-8px py-2px text-11.5px font-600"
            :class="
              view.permanent ? 'bg-status-danger-subtle text-status-danger' : 'bg-surface-inset text-ink-secondary'
            "
            data-test="mcp-confirm-badge"
            >{{ badge }}</span
          >
        </div>
        <dl
          v-if="!fromApp || view.path"
          class="m-0 mt-10px grid grid-cols-[96px_minmax(0,1fr)] gap-x-10px gap-y-6px text-12.5px"
        >
          <template v-if="view.action === 'install'">
            <dt class="text-ink-tertiary">{{ t('mcpConfirm.target') }}</dt>
            <dd class="m-0 min-w-0 break-all font-mono text-12px text-ink-secondary">
              {{ view.target }}
            </dd>
          </template>
          <template v-if="view.path">
            <dt class="text-ink-tertiary">{{ t('mcpConfirm.path') }}</dt>
            <dd class="m-0 min-w-0 break-all font-mono text-12px text-ink-secondary">
              {{ view.path }}
            </dd>
          </template>
          <!-- OpenNavo's own requests have no caller line: the title already says what this window does. -->
          <template v-if="deepLink">
            <dt class="text-ink-tertiary">{{ t('mcpConfirm.requestedBy') }}</dt>
            <dd class="m-0 min-w-0 text-ink-primary" data-test="mcp-confirm-caller">
              {{ t('mcpConfirm.webLink') }}
            </dd>
            <dt class="text-ink-tertiary">{{ t('mcpConfirm.source') }}</dt>
            <dd class="m-0 min-w-0 break-all font-mono text-12px text-ink-secondary" data-test="mcp-confirm-source">
              {{ view.source }}
            </dd>
          </template>
          <template v-else-if="!fromApp">
            <dt class="text-ink-tertiary">{{ t('mcpConfirm.requestedBy') }}</dt>
            <dd class="m-0 min-w-0 break-all text-ink-primary" data-test="mcp-confirm-caller">
              {{ caller }}
            </dd>
          </template>
          <template v-if="view.signer && view.callerPath">
            <dt class="sr-only">{{ t('mcpConfirm.path') }}</dt>
            <dd class="m-0 min-w-0 break-all font-mono text-11.5px text-ink-tertiary col-start-2">
              {{ view.callerPath }}
            </dd>
          </template>
          <template v-if="view.teamId">
            <dt class="text-ink-tertiary">{{ t('mcpConfirm.teamId') }}</dt>
            <dd class="m-0 min-w-0 break-all font-mono text-11.5px text-ink-secondary" data-test="mcp-confirm-team">
              {{ view.teamId }}
            </dd>
          </template>
          <template v-if="view.mayComeFrom">
            <dt class="text-ink-tertiary">{{ t('mcpConfirm.mayComeFrom') }}</dt>
            <dd class="m-0 min-w-0 break-all text-ink-secondary" data-test="mcp-confirm-origin">
              {{ t('mcpConfirm.unverified', { name: view.mayComeFrom }) }}
            </dd>
          </template>
          <template v-if="view.claimedName">
            <dt class="text-ink-tertiary">{{ t('mcpConfirm.claims') }}</dt>
            <dd class="m-0 min-w-0 break-all text-ink-secondary" data-test="mcp-confirm-claims">
              {{ view.claimedName }}
            </dd>
          </template>
        </dl>
        <template v-if="hasList">
          <!-- An app request without a name already shows the summary as its heading; one without a size has nothing to add. -->
          <p
            v-if="!fromApp || (view.name && (isBrewfile || view.bytes !== null))"
            class="m-0 mt-12px text-12.5px font-600 text-ink-primary"
            data-test="mcp-confirm-summary"
          >
            {{ summary }}
          </p>
          <p v-if="view.permanent" class="m-0 mt-6px text-12px text-status-danger" data-test="mcp-confirm-permanent">
            {{ t('mcpConfirm.own.permanent') }}
          </p>
          <ul
            class="m-0 mt-8px min-h-0 list-none overflow-y-auto border-t border-t-solid border-line-subtle p-0"
            data-test="mcp-confirm-items"
          >
            <li
              v-for="(item, index) in view.items"
              :key="index"
              class="flex items-baseline justify-between gap-10px border-b border-b-solid border-line-subtle py-6px text-12.5px last:border-b-0"
              :data-skip="item.skip ?? undefined"
            >
              <span class="min-w-0" :class="item.skip ? 'text-ink-tertiary' : 'text-ink-primary'">
                {{ item.note === 'cleanupGroup' ? t(`cleanup.groups.${item.name}`) : item.name }}
                <span class="ml-4px break-all font-mono text-11.5px text-ink-tertiary">{{ item.target }}</span>
              </span>
              <span v-if="item.skip" class="shrink-0 text-11.5px text-status-warning">{{
                t(`mcpConfirm.skip.${item.skip}`)
              }}</span>
              <span
                v-else-if="item.note === 'adopt'"
                class="shrink-0 text-11.5px text-ink-secondary"
                data-test="mcp-confirm-adopt"
                >{{ t('mcpConfirm.own.adopt') }}</span
              >
            </li>
            <li v-if="unlisted" class="py-6px text-12px text-ink-tertiary" data-test="mcp-confirm-unlisted">
              {{ t('mcpConfirm.own.more', { count: unlisted }, { plural: unlisted }) }}
            </li>
          </ul>
        </template>
      </section>

      <p
        v-if="footer"
        class="m-0 mt-14px shrink-0 text-12.5px font-600 text-ink-primary"
        data-test="mcp-confirm-footer"
      >
        {{ footer }}
      </p>
      <p v-if="failure" role="alert" class="m-0 mt-8px shrink-0 text-12px text-status-danger">
        {{ t(`mcpConfirm.${failure}`) }}
      </p>

      <footer class="mt-auto flex shrink-0 justify-end gap-8px pt-16px">
        <OnButton
          ref="denyButton"
          variant="primary"
          :disabled="answering"
          data-test="mcp-confirm-deny"
          @click="answer(false)"
          >{{ t('mcpConfirm.deny') }}</OnButton
        >
        <OnButton
          ref="allowButton"
          :disabled="!armed || answering"
          aria-keyshortcuts="Meta+Enter"
          data-test="mcp-confirm-allow"
          @click="answer(true)"
          >{{ t('mcpConfirm.allow')
          }}<kbd aria-hidden="true" class="ml-6px rounded-tiny bg-surface-chip px-5px font-sans text-11px"
            >⌘⏎</kbd
          ></OnButton
        >
      </footer>
    </template>
    <p v-else-if="failure" class="m-0 my-auto text-center text-12.5px text-ink-tertiary" data-test="mcp-confirm-none">
      {{ t('mcpConfirm.expired') }}
    </p>
  </main>
</template>
