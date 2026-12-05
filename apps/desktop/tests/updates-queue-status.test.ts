import { flushPromises, mount } from '@vue/test-utils';
import { createOnUi } from '@opennavo/ui';
import { describe, expect, it } from 'vitest';
import { ref } from 'vue';
import RunningTask from '@/components/updates/RunningTask.vue';
import { i18n } from '@/i18n';
import { finishedTask } from '@/ipc/mock-data/fixtures';
import { useTasksStore } from '@/stores';
import { setup } from './helpers';

const ui = createOnUi({ locale: ref('zh-CN' as const) });

// Download-ahead (06 §6.3): queued Homebrew cask updates say whether they are waiting, downloading or cached.
describe('queued Homebrew downloads', () => {
  it('labels each queued cask update by its download state', async () => {
    const context = await setup('/updates');
    const tasks = useTasksStore();
    const now = Date.now();
    const running = finishedTask({
      op: 'upgrade',
      state: 'running',
      target: { kind: 'cask', token: 'running-app' },
      createdAt: now - 40
    });
    tasks.active = [
      running,
      finishedTask({
        op: 'upgrade',
        state: 'queued',
        target: { kind: 'cask', token: 'waiting-app' },
        download: 'pending',
        createdAt: now - 30
      }),
      finishedTask({
        op: 'upgrade',
        state: 'queued',
        target: { kind: 'cask', token: 'downloading-app' },
        download: 'downloading',
        createdAt: now - 20
      }),
      finishedTask({
        op: 'upgrade',
        state: 'queued',
        target: { kind: 'cask', token: 'ready-app' },
        download: 'ready',
        createdAt: now - 10
      }),
      // Other sources download inside their own update, so the queue shows no download stage for them.
      finishedTask({
        op: 'upgrade',
        state: 'queued',
        target: { kind: 'app', token: 'native-app' },
        options: { source: 'electron' },
        download: 'ready',
        createdAt: now - 5
      })
    ];
    const wrapper = mount(RunningTask, {
      props: { task: running },
      global: { plugins: [context.pinia, context.router, i18n, ui] }
    });
    await flushPromises();
    expect(wrapper.text()).toContain('等待下载');
    expect(wrapper.text()).toContain('正在下载');
    expect(wrapper.text()).toContain('已下载，等待安装');
    expect(wrapper.text().match(/等待下载/g)).toHaveLength(1);
    expect(wrapper.text().match(/已下载，等待安装/g)).toHaveLength(1);
    wrapper.unmount();
  });
});
