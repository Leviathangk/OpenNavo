import { flushPromises, mount } from '@vue/test-utils';
import { afterEach, expect, it, vi } from 'vitest';
import App from '@/App.vue';
import HermesProfileShell from '@/layouts/HermesProfileShell.vue';
import { i18n } from '@/i18n';
import { setup } from './helpers';

const windowMocks = vi.hoisted(() => ({
  show: vi.fn(async () => undefined),
  setFocus: vi.fn(async () => undefined)
}));
vi.mock('@tauri-apps/api/core', async importOriginal => ({
  ...(await importOriginal<typeof import('@tauri-apps/api/core')>()),
  isTauri: () => true
}));
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => windowMocks
}));

afterEach(() => {
  delete document.documentElement.dataset.opennavoWindow;
});

it('secondary Hermes windows mount the profile shell instead of the main app shell', async () => {
  const { pinia, router } = await setup('/assistant');
  document.documentElement.dataset.opennavoWindow = 'hermes-profile';
  const wrapper = mount(App, {
    global: {
      plugins: [pinia, router],
      stubs: {
        AppShell: { template: '<div data-app-shell><router-view /></div>' },
        HermesProfileShell: { template: '<div data-profile-shell><router-view /></div>' }
      }
    }
  });

  expect(wrapper.find('[data-profile-shell]').exists()).toBe(true);
  expect(wrapper.find('[data-app-shell]').exists()).toBe(false);
  expect(wrapper.text()).toContain('Hermes 助手');
  wrapper.unmount();
});

it('reveals a new profile window only after its first view has rendered', async () => {
  let rendered = false;
  windowMocks.show.mockClear();
  windowMocks.setFocus.mockClear();
  windowMocks.show.mockImplementationOnce(async () => {
    rendered = document.body.textContent?.includes('Hermes 助手') ?? false;
  });
  const { pinia, router } = await setup('/assistant');
  const wrapper = mount(HermesProfileShell, {
    attachTo: document.body,
    global: { plugins: [pinia, router, i18n] }
  });

  await flushPromises();

  expect(rendered).toBe(true);
  expect(windowMocks.show).toHaveBeenCalledTimes(1);
  expect(windowMocks.show.mock.invocationCallOrder[0]).toBeLessThan(windowMocks.setFocus.mock.invocationCallOrder[0]!);
  wrapper.unmount();
});
