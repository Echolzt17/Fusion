import { expect, test, type Page } from '@playwright/test';
import { mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type { Project, Video } from '../../src/workbench/types';

async function setup(page: Page, withProject = false, open = true) {
  page.on('pageerror', error => console.error(error));
  await page.clock.setFixedTime(new Date(2026, 11, 15, 12));
  const root = mkdtempSync(join(tmpdir(), 'fusion-workbench-ui-'));
  await page.addInitScript(({ root, withProject }) => {
    const at = Math.floor(Date.now() / 1000);
    const details = { publication: { platform: '', account: '', accountName: '', date: '' }, credits: [], notes: '' };
    const project: Project = { id: 'trial', name: '试片（共三条）', month: '2026-12', created: '2026-12-03',
      categoryId: 'trial', details, origins: [], works: [] };
    const categories = [{ id: 'client', name: '客户项目', color: '#2f8fac' },
      { id: 'trial', name: '试片', color: '#a14fb6' }, { id: 'other', name: '其他', color: '#72738b' }];
    const state = {
      revision: 0, roots: [] as string[], destination: null as string | null,
      projects: withProject ? [project] : [],
      candidates: [] as any[],
      calls: [] as { command: string; args: Record<string, any> }[],
      listeners: {} as Record<string, number>, callbacks: {} as Record<number, (event: unknown) => void>,
      next: 0, nextPicker: [] as string[], scan: { phase: 'idle', checked: 0, classified: 0, skipped: 0, currentRoot: '', startedAt: null, error: null },
      job: { phase: '', description: '', total: 0, done: 0, result: null as any, error: null },
    };
    const totals = (projects: Project[]) => ({
      projects: projects.length, works: projects.flatMap(item => item.works).length,
      durationSeconds: projects.some(item => item.works.length) ? projects.flatMap(item => item.works).reduce((sum, work) => sum + (work.durationOverrideSeconds ?? work.videos.find(v => v.id === work.finalVideoId)?.durationSeconds ?? 0), 0) : null,
      unknownDurations: 0, reworks: 0,
    });
    Object.assign(window, { wbFixture: state, __TAURI_EVENT_PLUGIN_INTERNALS__: { unregisterListener: () => {} },
      __TAURI_INTERNALS__: {
        metadata: { currentWindow: { label: 'main' }, currentWebview: { label: 'main', windowLabel: 'main' } },
        transformCallback: (callback: (event: unknown) => void) => {
          const id = ++state.next;
          state.callbacks[id] = callback;
          return id;
        },
        invoke: async (command: string, args: Record<string, any> = {}) => {
          state.calls.push({ command, args });
          if (command === 'plugin:event|listen') {
            state.listeners[String(args.event)] = Number(args.handler);
            return Number(args.handler);
          }
          switch (command) {
            case 'main_visible': return true;
            case 'uninstall_requested': return false;
            case 'accounts': case 'logs': case 'usage': case 'api_client_status': return [];
            case 'settings': return { port: 18765, concurrency: 4, fixedAccount: null, selectionPolicy: 'auto' };
            case 'scheduling_status': return { policy: 'auto', preferredAccountId: null, currentAccountId: null };
            case 'conversation_usage': return { conversations: [] };
            case 'request_history': return { items: [], nextCursor: null };
            case 'image_compatibility': return { client: {}, detail: '', desktopAcceptance: 'pending' };
            case 'update_status': return { currentVersion: '1.0.15', phase: 'current', startupPromptPending: false, operationActive: false, installing: false };
            case 'login_status': return { phase: 'idle', message: '' };
            case 'connection_status': return { mode: 'off', configured: false, operation: null };
            case 'service_status': return { running: false, draining: false, activeRequests: 0, requests: [] };
            case 'workbench_status': return { revision: state.revision, scan: state.scan, export: state.job };
            case 'workbench_snapshot': {
              const projects = state.projects.filter(item => item.month === args.month);
              const sum = totals(projects);
              const months = Array.from({ length: 12 }, (_, i) => {
                const month = `${args.month.slice(0, 4)}-${String(i + 1).padStart(2, '0')}`;
                return { month, totals: totals(state.projects.filter(p => p.month === month)) };
              });
              return { revision: state.revision, month: args.month, roots: state.roots, destination: state.destination, categories,
                projects, projectIndex: state.projects.map(({ id, name, month }) => ({ id, name, month })),
                candidates: args.month === '2026-12' ? state.candidates : [], changes: [], reworks: [],
                exports: state.job.result?.month === args.month ? [state.job.result] : [], contacts: { publications: [], people: [] },
                lastScan: null, totals: sum, byType: categories.map(c => ({ id: c.id, totals: totals(projects.filter(p => p.categoryId === c.id)) })),
                year: months, trend: months.slice(6) };
            }
            case 'workbench_project': return state.projects.find(item => item.id === args.id);
            case 'workbench_pick': return state.nextPicker.splice(0);
            case 'workbench_scan': {
              const phase = ({ start: 'running', pause: 'paused', resume: 'running', stop: 'stopped' } as Record<string, string>)[args.action];
              state.scan.phase = phase;
              return;
            }
            case 'workbench_edit': {
              const edit = args.edit;
              state.revision++;
              if (edit.type === 'setRoots') state.roots = edit.paths;
              if (edit.type === 'setDestination') state.destination = edit.path;
              if (edit.type === 'resolveCandidate') {
                const candidate = state.candidates.find(c => c.id === edit.id);
                state.candidates = state.candidates.filter(c => c.id !== edit.id);
                if (edit.choice === 'accept') {
                  state.projects.push({ ...project, id: candidate.id, name: candidate.name, categoryId: edit.categoryId, month: edit.period });
                  return candidate.id;
                }
              }
              if (edit.type === 'moveProjects') {
                state.projects.filter(project => edit.ids.includes(project.id)).forEach(project => { project.categoryId = edit.categoryId; });
              }
              return null;
            }
            case 'workbench_add_videos': {
              const [attachment] = args.attachments;
              const project = state.projects.find(item => item.id === attachment.projectId)!;
              let count = 0;
              for (const path of attachment.paths as string[]) {
                if (project.works.some(work => work.videos.some(video => video.path === path))) continue;
                const name = path.split(/[\\/]/).at(-1)!;
                const video: Video = { id: path, path, name, size: 1000, durationSeconds: 31, width: 1920, height: 1080 };
                if (attachment.workId) {
                  const work = project.works.find(w => w.id === attachment.workId)!;
                  work.videos.push(video);
                  work.finalVideoId = video.id;
                } else {
                  project.works.push({ id: path, name: name.slice(0, -4), videos: [video], finalVideoId: video.id,
                    durationOverrideSeconds: null, monthOverride: null, details });
                }
                count++;
              }
              state.revision++;
              return count;
            }
            case 'workbench_export': {
              if (args.remember) state.destination = args.destination;
              state.job.phase = 'finished';
              state.job.result = { id: String(++state.next), month: args.month, at, kind: args.kind, path: args.destination + '/2026年12月工作汇总' };
              state.revision++;
              return;
            }
            case 'workbench_thumbnail': return null;
            default: return null;
          }
        },
      },
    });
  }, { root, withProject });
  await page.goto('/');
  if (open) {
    await workbenchToggle(page).click();
    await expect(page.getByRole('heading', { name: '个人工作台', exact: true })).toBeVisible();
    await expect(page.getByRole('button', { name: '开始扫描', exact: true })).toBeVisible();
  }
  return root;
}

const workbenchToggle = (page: Page) => page.getByRole('button', { name: '个人工作台', exact: true });
const calls = (page: Page, command: string) => page.evaluate(command => (window as any).wbFixture.calls.filter((record: { command: string }) => record.command === command), command);
const setPicker = (page: Page, paths: string[]) => page.evaluate(paths => { (window as any).wbFixture.nextPicker = paths; }, paths);

test('workbench toolbar toggle restores the previous page and hides the sidebar only while open', async ({ page }) => {
  const root = await setup(page, true, false);
  const navigation = page.getByRole('navigation', { name: '主导航' });
  const toggle = workbenchToggle(page);
  await expect(navigation.getByRole('button')).toHaveText(['账号控制台0', '连接与设置', '请求日志']);
  await expect(toggle).toHaveAttribute('aria-pressed', 'false');
  expect(await toggle.locator('img').evaluate(image => image.naturalWidth)).toBeGreaterThan(0);
  await toggle.hover();
  await expect(toggle).toHaveAttribute('aria-pressed', 'false');
  expect(await calls(page, 'workbench_status')).toEqual([]);

  const dark = page.getByRole('switch', { name: '黑夜模式' });
  if (!await dark.isChecked()) await dark.press('Space');
  await page.mouse.move(480, 100);
  await page.screenshot({ path: join(root, 'fusion-toolbar-workbench.png'), animations: 'disabled' });
  const logs = navigation.getByRole('button', { name: '请求日志', exact: true });
  await logs.click();
  const filter = page.getByRole('combobox', { name: '筛选请求结果' });
  await filter.click();
  await page.getByRole('option', { name: '成功', exact: true }).click();
  await expect(filter).toHaveText('成功');
  await page.evaluate(() => window.scrollTo(0, 0));
  const initial = (await toggle.boundingBox())!;

  await toggle.press('Space');
  await expect(toggle).toHaveAttribute('aria-pressed', 'true');
  await expect(navigation).toHaveCount(0);
  await expect(page.getByRole('heading', { name: '个人工作台', exact: true })).toBeVisible();
  await expect(page.getByRole('button', { name: '开始扫描', exact: true })).toBeVisible();
  const active = (await toggle.boundingBox())!;
  expect(Math.abs(active.x - initial.x)).toBeLessThanOrEqual(1);
  expect(Math.abs(active.y - initial.y)).toBeLessThanOrEqual(1);
  await page.mouse.move(480, 100);
  await page.screenshot({ path: join(root, 'fusion-toolbar-active.png'), animations: 'disabled' });
  await page.evaluate(() => window.scrollTo(0, document.body.scrollHeight));
  await expect(toggle).toBeInViewport();
  await toggle.press('Enter');
  await expect(toggle).toHaveAttribute('aria-pressed', 'false');
  await expect(logs).toHaveAttribute('aria-current', 'page');
  await expect(filter).toHaveText('成功');
  await expect(page.getByRole('heading', { name: '个人工作台', exact: true })).toHaveCount(0);
  expect(await calls(page, 'workbench_scan')).toEqual([]);
});

test('the toolbar stays in reach and the same click returns from the workbench', async ({ page }) => {
  await setup(page, false, false);
  const toggle = workbenchToggle(page);
  const theme = page.getByRole('switch', { name: '黑夜模式' });
  for (const width of [1080, 840, 580, 480, 320]) {
    await page.setViewportSize({ width, height: 760 });
    await expect(theme).toBeInViewport({ ratio: 1 });
    const { x, y, width: w, height: h } = (await toggle.boundingBox())!;
    await page.mouse.click(x + w / 2, y + h / 2);
    await expect(toggle).toHaveAttribute('aria-pressed', 'true');
    await expect(theme).toBeInViewport({ ratio: 1 });
    const active = (await toggle.boundingBox())!;
    expect(Math.abs(active.x - x)).toBeLessThanOrEqual(1);
    expect(Math.abs(active.y - y)).toBeLessThanOrEqual(1);
    await page.mouse.click(x + w / 2, y + h / 2);
    await expect(toggle).toHaveAttribute('aria-pressed', 'false');
  }
  expect(await calls(page, 'workbench_scan')).toEqual([]);
});

test('workbench navigation and scope changes never start a scan', async ({ page }) => {
  const root = await setup(page);
  const toggle = workbenchToggle(page);
  await expect(page.getByText('开始整理你的工作成果')).toBeVisible();
  for (let i = 0; i < 10; i++) {
    await toggle.click();
    await toggle.click();
    await expect(page.getByRole('button', { name: '开始扫描', exact: true })).toBeVisible();
  }
  await page.getByRole('button', { name: '上个月', exact: true }).click();
  await page.getByRole('button', { name: '回到本月', exact: true }).click();
  await page.getByRole('button', { name: '调整范围', exact: true }).click();
  await setPicker(page, [root]);
  await page.getByRole('button', { name: '添加盘符或文件夹' }).click();
  await expect(page.getByRole('dialog').getByText(root, { exact: true })).toBeVisible();
  await page.getByRole('button', { name: '保存范围' }).click();
  await expect(page.getByText('指定范围 · 1 个位置')).toBeVisible();
  expect(await calls(page, 'workbench_scan')).toEqual([]);
  await page.getByRole('button', { name: '开始扫描', exact: true }).click();
  await expect(page.getByRole('button', { name: '暂停', exact: true })).toBeVisible();
  await toggle.click();
  await toggle.click();
  await expect(page.getByRole('button', { name: '暂停', exact: true })).toBeVisible();
  await page.getByRole('button', { name: '暂停', exact: true }).click();
  await page.getByRole('button', { name: '继续扫描', exact: true }).click();
  await page.getByRole('button', { name: '停止', exact: true }).click();
  expect((await calls(page, 'workbench_scan')).map((call: any) => call.args.action)).toEqual(['start', 'pause', 'resume', 'stop']);
});

test('neutral sample state, Windows drop handling and version attachment', async ({ page }) => {
  const root = await setup(page, true);
  const card = page.locator('.wb-project');
  await expect(card.getByText('尚未添加样片', { exact: true })).toBeVisible();
  await expect(card).not.toContainText('缺失');
  const video1 = join(root, '试片01.mp4');
  await card.scrollIntoViewIfNeeded();
  await page.evaluate(path => {
    const state = (window as any).wbFixture;
    const rect = document.querySelector('.wb-card-cover')!.getBoundingClientRect();
    const ratio = window.devicePixelRatio;
    state.callbacks[state.listeners['tauri://drag-drop']]({
      payload: { paths: [path], position: { x: (rect.left + 10) * ratio, y: (rect.top + 10) * ratio } },
    });
  }, video1);
  await expect(card).toContainText('1 条样片');
  await setPicker(page, [video1, join(root, '试片02.mp4'), join(root, '试片03.mp4')]);
  await card.getByRole('button', { name: '为 试片（共三条） 添加样片' }).click();
  await expect(card).toContainText('3 条样片');
  await card.getByRole('button', { name: '试片（共三条）', exact: true }).click();
  const dialog = page.getByRole('dialog');
  await setPicker(page, [join(root, '新版试片.mp4')]);
  await dialog.getByRole('button', { name: '添加这个作品的版本' }).first().click();
  await expect(dialog.getByText('新版试片.mp4', { exact: true })).toBeVisible();
  await dialog.getByRole('button', { name: '关闭' }).click();
  await expect(card).toContainText('3 条样片');
});

test('archive uses first default path, one-time override and displays stable history', async ({ page }) => {
  const root = await setup(page, true);
  const defaultPath = join(root, '默认');
  const once = join(root, '本次');
  const archive = page.getByRole('button', { name: '生成归档文件夹', exact: true });
  await setPicker(page, [defaultPath]);
  await archive.click();
  await expect(page.getByRole('button', { name: '打开结果目录' })).toBeVisible();
  await page.getByRole('button', { name: '更改位置' }).click();
  await setPicker(page, [once]);
  await page.getByRole('button', { name: '仅本次更换' }).click();
  await expect(page.getByRole('dialog')).toHaveCount(0);
  await archive.click();
  await expect.poll(async () => (await calls(page, 'workbench_export')).length).toBe(2);
  await archive.click();
  await expect.poll(async () => (await calls(page, 'workbench_export')).length).toBe(3);
  expect((await calls(page, 'workbench_export')).map((call: any) => [call.args.destination, call.args.remember]))
    .toEqual([[defaultPath, true], [once, false], [defaultPath, false]]);
  await expect(page.getByRole('button', { name: '打开结果目录' })).toBeVisible();
});

test('workbench fits the native minimum window in both themes', async ({ page }) => {
  await page.setViewportSize({ width: 840, height: 620 });
  const root = await setup(page, true);
  for (const mode of ['light', 'dark']) {
    const dark = page.getByRole('switch', { name: '黑夜模式' });
    if (await dark.isChecked() !== (mode === 'dark')) await dark.press('Space');
    await expect(page.locator('html')).toHaveAttribute('data-theme', mode);
    const geometry = await page.locator('.wb').evaluate(element => ({
      edge: element.getBoundingClientRect().right, view: window.innerWidth, scroll: element.scrollWidth, client: element.clientWidth,
    }));
    expect(geometry.edge).toBeLessThanOrEqual(geometry.view);
    expect(geometry.scroll).toBeLessThanOrEqual(geometry.client + 1);
    await page.screenshot({ path: join(root, `workbench-${mode}.png`), fullPage: true, animations: 'disabled' });

  }
});

test('workbench centers the month and uses Fusion dropdowns for dates and filters', async ({ page }) => {
  const root = await setup(page, true);
  const month = page.getByRole('button', { name: /^统计月份/ });
  for (const width of [1080, 840, 580]) {
    await page.setViewportSize({ width, height: 760 });
    const center = (await page.locator('.wb').evaluate(node => {
      const { left, right } = node.getBoundingClientRect();
      return (left + right) / 2;
    }));
    const label = await month.locator('span').boundingBox();
    expect(Math.abs(center - (label!.x + label!.width / 2))).toBeLessThanOrEqual(1);
  }
  await page.setViewportSize({ width: 1080, height: 760 });
  await month.click();
  const calendar = page.getByRole('dialog', { name: '统计月份' });
  await expect(calendar.getByRole('button', { name: '12 月', exact: true })).toHaveAttribute('aria-pressed', 'true');
  await calendar.getByRole('button', { name: '上一年' }).click();
  await calendar.getByRole('button', { name: '3 月', exact: true }).click();
  await expect(month).toHaveText('2025 年 3 月');
  await expect(month).toBeFocused();
  await expect.poll(async () => (await calls(page, 'workbench_snapshot')).at(-1)?.args.month).toBe('2025-03');
  await page.getByRole('button', { name: '回到本月' }).click();
  await expect(month).toHaveText('2026 年 12 月');

  const dark = page.getByRole('switch', { name: '黑夜模式' });
  if (!await dark.isChecked()) await dark.press('Space');
  await page.screenshot({ path: join(root, 'fusion-workbench.png'), animations: 'disabled' });
  const category = page.getByRole('combobox', { name: '筛选工作类型' });
  await category.click();
  const categories = page.getByRole('listbox', { name: '筛选工作类型' });
  await expect(categories.getByRole('option', { name: '全部类型' })).toHaveAttribute('aria-selected', 'true');
  await expect(categories.locator('..')).toHaveCSS('animation-name', 'record-select-reveal');
  await page.screenshot({ path: join(root, 'fusion-workbench-dropdown.png'), animations: 'disabled' });
  await category.press('ArrowDown');
  await category.press('Enter');
  await expect(category).toHaveText('客户项目');
  await expect(page.locator('.wb-project')).toHaveCount(0);
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await category.click();
  await expect(categories.locator('..')).toHaveCSS('animation-name', 'none');
  await page.getByRole('heading', { name: '本月项目' }).click();
  await expect(categories).toHaveCount(0);
  await expect(category).toHaveText('客户项目');
});

test('a scan candidate enters the month only after choosing its category', async ({ page }) => {
  const root = await setup(page);
  await page.evaluate(path => {
    const state = (window as any).wbFixture;
    state.candidates = [{ id: 'ambiguous', name: '客户试片', categoryId: 'other', created: '2026-12-03',
      origin: { path, key: 'ambiguous' }, evidence: '视频文件，需确认是否为独立项目', conflict: false }];
    state.revision++;
  }, root);
  await workbenchToggle(page).click();
  await workbenchToggle(page).click();
  await expect(page.locator('.wb-project')).toHaveCount(0);
  await page.getByRole('button', { name: '查看发现' }).click();
  await page.getByRole('button', { name: '核对' }).click();
  const category = page.getByRole('dialog').getByRole('combobox', { name: '工作类型', exact: true });
  await category.click();
  await category.press('Escape');
  await expect(page.getByRole('dialog')).toBeVisible();
  await expect(category).toBeFocused();
  await category.click();
  await page.getByRole('dialog').getByRole('option', { name: '试片', exact: true }).click();
  await expect(category).toHaveText('试片');
  await page.getByRole('button', { name: '收录为项目' }).click();
  await page.getByRole('dialog').getByRole('button', { name: '关闭' }).click();
  const group = page.locator('.wb-group', { has: page.locator('summary strong', { hasText: /^试片$/ }) });
  await expect(group.locator('.wb-project')).toHaveCount(1);
  await expect(group.getByRole('button', { name: '客户试片', exact: true })).toBeVisible();
});
