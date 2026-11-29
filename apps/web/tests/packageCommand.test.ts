// @vitest-environment jsdom
import { mount } from '@vue/test-utils';
import { nextTick } from 'vue';
import { afterEach, expect, it, vi } from 'vitest';
import PackageCommand from '../app/components/package/PackageCommand.vue';

afterEach(() => vi.unstubAllGlobals());

it('offers an accessible in-place expansion when the install command overflows by one pixel', async () => {
  let notify: ResizeObserverCallback | undefined;
  class TestResizeObserver {
    constructor(callback: ResizeObserverCallback) {
      notify = callback;
    }
    observe() {}
    unobserve() {}
    disconnect() {}
  }
  vi.stubGlobal('ResizeObserver', TestResizeObserver);
  const wrapper = mount(PackageCommand, {
    props: { command: 'brew install --cask microsoft-openjdk', copyLabel: 'Copy install command' }
  });
  const code = wrapper.get('pre code').element as HTMLElement;
  Object.defineProperty(code, 'scrollWidth', { configurable: true, value: 201 });
  Object.defineProperty(code, 'clientWidth', { configurable: true, value: 200 });

  notify?.([] as ResizeObserverEntry[], {} as ResizeObserver);
  await nextTick();

  const expand = wrapper.get('button[aria-controls]');
  expect(expand.text()).toBe('Expand');
  expect(expand.attributes('aria-expanded')).toBe('false');
  expect(expand.attributes('aria-controls')).toBe(wrapper.get('pre').attributes('id'));

  await expand.trigger('click');
  expect(expand.text()).toBe('Collapse');
  expect(expand.attributes('aria-expanded')).toBe('true');
  expect(code.classList).toContain('on-command-expanded');
  expect(code.classList).not.toContain('truncate');
});
