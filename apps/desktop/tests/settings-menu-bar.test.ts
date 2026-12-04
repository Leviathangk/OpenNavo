import { flushPromises, mount } from '@vue/test-utils';
import { describe, expect, it, vi } from 'vitest';
import SettingsPage from '@/pages/SettingsPage.vue';
import { i18n } from '@/i18n';
import { useSettingsStore } from '@/stores/settings';
import { setup } from './helpers';

vi.mock('@/composables/useClientConfig', () => ({ fetchClientConfig: async () => null }));

describe('Menu bar settings', () => {
  it('Hides the icon setting and locks the controls that depend on it', async () => {
    const { pinia, router } = await setup('/settings/general');
    const settings = useSettingsStore();
    await settings.load();
    const wrapper = mount(SettingsPage, { global: { plugins: [pinia, router, i18n] } });
    try {
      await flushPromises();
      const show = wrapper.get('[aria-labelledby="setting-showInMenuBar"]');
      const keep = wrapper.get('[aria-labelledby="setting-keepInMenuBarOnClose"]');
      const count = wrapper.get('[aria-labelledby="setting-trayShowCount"]');
      expect(show.attributes('aria-checked')).toBe('true');
      expect(keep.attributes('disabled')).toBeUndefined();
      expect(count.attributes('disabled')).toBeUndefined();

      await show.trigger('click');
      await flushPromises();

      expect(settings.value?.showInMenuBar).toBe(false);
      expect(wrapper.get('[aria-labelledby="setting-keepInMenuBarOnClose"]').attributes('disabled')).toBeDefined();
      expect(wrapper.get('[aria-labelledby="setting-trayShowCount"]').attributes('disabled')).toBeDefined();

      await wrapper.get('[aria-labelledby="setting-showInMenuBar"]').trigger('click');
      await flushPromises();

      expect(settings.value?.showInMenuBar).toBe(true);
      expect(wrapper.get('[aria-labelledby="setting-keepInMenuBarOnClose"]').attributes('disabled')).toBeUndefined();
      expect(wrapper.get('[aria-labelledby="setting-trayShowCount"]').attributes('disabled')).toBeUndefined();
    } finally {
      wrapper.unmount();
    }
  });
});
