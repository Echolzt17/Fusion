import { test, expect, type Page } from '@playwright/test';
import { mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

async function fixture(page: Page, options: { empty?: boolean; many?: boolean; enabled?: boolean } = {}) {
  await page.addInitScript(options => {
    const now = Math.floor(Date.now() / 1000);
    const settings = { enabled: options.enabled ?? false, mode: 'auto', allowedRegions: ['JP', 'US'], nodeOrder: [], fixedNodeId: null, excludedNodeIds: [], regionOverrides: {} };
    const node = (id: string, name: string, region: string, health = 'unknown') => ({ id, name, region, inferredRegion: region, health, delayMs: health === 'healthy' ? 120 : null, lastCheckedAt: health === 'healthy' ? now : null, failureCount: 0, cooldownUntil: null, excluded: false, businessSuccesses: 0, businessFailures: 0 });
    const nodes = options.empty ? [] : options.many ? Array.from({ length: 1000 }, (_, index) => node('node-' + index, `日本 测试节点 ${index + 1}`, 'JP', index % 2 ? 'unknown' : 'healthy')) : [node('jp-primary', '日本 主线路', 'JP', 'healthy'), node('jp-backup', '日本 备用线路', 'JP'), node('us-backup', '美国 备用线路', 'US', 'healthy'), node('unknown', '待归类线路', 'UNKNOWN')];
    const entries: Record<string, any> = options.empty ? {} : { initial: { id: 'initial', name: '公开测试订阅', kind: 'url', updatedAt: now, nodes, settings: structuredClone(settings), currentNodeId: options.enabled ? 'jp-primary' : null } };
    const state = {
      status: { settings, kernelRunning: options.enabled ?? false, currentNodeId: options.enabled ? 'jp-primary' : null, nodes, subscriptionName: options.empty ? null : '公开测试订阅', subscriptionUpdatedAt: options.empty ? null : now, subscriptionKind: options.empty ? null : 'url', selectedSubscriptionId: options.empty ? null as string | null : 'initial', subscriptions: [] as any[], pendingUpdate: false, phase: options.enabled ? 'running' : 'idle', error: null, lastSwitchReason: null },
      entries, nextId: 0,
      calls: [] as { command: string; args: Record<string, any> }[], callbacks: {} as Record<number, (event: unknown) => void>, statusError: false, importError: false, holdImport:false, releaseImport:null as (()=>void)|null,
    };
    const sync = () => {
      state.status.subscriptions = Object.values(entries).map(entry => ({ id: entry.id, name: entry.name, kind: entry.kind, updatedAt: entry.updatedAt, nodeCount: entry.nodes.length }));
      const selected = entries[state.status.selectedSubscriptionId || ''];
      state.status.nodes = selected?.nodes ?? [];
      state.status.subscriptionName = selected?.name ?? null;
      state.status.subscriptionKind = selected?.kind ?? null;
      state.status.subscriptionUpdatedAt = selected?.updatedAt ?? null;
    };
    const saveCurrent = () => {
      const selected = entries[state.status.selectedSubscriptionId || ''];
      if (selected) { selected.settings = structuredClone(state.status.settings); selected.currentNodeId = state.status.currentNodeId; }
    };
    const choose = (id: string) => {
      if (!entries[id]) throw new Error('订阅不存在');
      saveCurrent();
      const enabled = state.status.settings.enabled;
      state.status.selectedSubscriptionId = id;
      state.status.settings = { ...structuredClone(entries[id].settings), enabled };
      state.status.currentNodeId = entries[id].currentNodeId;
      sync();
    };
    sync();
    Object.assign(window, { networkFixture: state, __TAURI_INTERNALS__: {
      transformCallback: (callback: (event: unknown) => void) => { const id = Object.keys(state.callbacks).length + 1; state.callbacks[id] = callback; return id; },
      invoke: async (command: string, args: Record<string, any> = {}) => {
        state.calls.push({ command, args });
        switch (command) {
          case 'plugin:event|listen': return 1;
          case 'plugin:event|unlisten': return;
          case 'main_visible': return true;
          case 'uninstall_requested': return false;
          case 'accounts': case 'logs': case 'usage': case 'api_sources': case 'api_client_status': return [];
          case 'settings': return { port: 18765, concurrency: 4, fixedAccount: null, selectionPolicy: 'auto' };
          case 'service_status': return { running: false, draining: false, activeRequests: 0, baseUrl: 'http://127.0.0.1:18765/v1' };
          case 'connection_status': return { mode: 'off', configured: false, recoveryPending: false, error: null, operation: null };
          case 'login_status': return { phase: 'idle', message: '' };
          case 'scheduling_status': return { policy: 'auto', currentAccountId: null, preferredAccountId: null };
          case 'image_compatibility': return { client: { desktop: null, engine: null }, configurationReady: false, routesReady: false };
          case 'usage_dashboard': return { tokens: {}, measured: false, days: [], hours: [], today: '', timezone: 'UTC+08:00', updatedAt: now * 1000, scanning: false, historyPartial: false, activityPartial: false, error: null };
          case 'conversation_usage': return { conversations: [] };
          case 'request_history': return { items: [], nextCursor: null };
          case 'update_status': return { phase: 'idle', startupPromptPending: false };
          case 'ai_pricing': return { products: [], error: null, updatedAt: null };
          case 'network_status': if (state.statusError) throw new Error('公开测试状态读取失败'); return structuredClone(state.status);
          case 'network_import': {
            if(state.holdImport) await new Promise<void>(resolve=>state.releaseImport=resolve);
            if (state.importError) throw new Error('公开测试订阅导入失败 ' + (args.input.url || ''));
            const id = 'imported-' + (++state.nextId);
            entries[id] = { id, name: args.input.name || '已导入订阅', kind: args.input.url ? 'url' : 'file', updatedAt: now, nodes: [node(id + '-node', '日本 导入节点', 'JP')], settings: { ...structuredClone(settings), enabled: false, allowedRegions: ['JP'] }, currentNodeId: null };
            if (!state.status.selectedSubscriptionId) choose(id);
            sync();
            return structuredClone(state.status);
          }
          case 'network_select_subscription': choose(args.id); return structuredClone(state.status);
          case 'network_save_settings': state.status.settings = structuredClone(args.settings); saveCurrent(); return structuredClone(state.status);
          case 'network_select': state.status.currentNodeId = args.id; state.status.settings.mode = args.fixed ? 'fixed' : 'auto'; state.status.settings.fixedNodeId = args.fixed ? args.id : null; saveCurrent(); return structuredClone(state.status);
          case 'network_set_enabled': state.status.settings.enabled = args.enabled; state.status.kernelRunning = args.enabled; state.status.phase = args.enabled ? 'running' : 'idle'; saveCurrent(); return structuredClone(state.status);
          case 'network_remove': {
            const id = args.id || state.status.selectedSubscriptionId;
            if (!entries[id]) throw new Error('订阅不存在');
            delete entries[id];
            if (state.status.selectedSubscriptionId === id) {
              state.status.selectedSubscriptionId = null;
              state.status.settings = { ...state.status.settings, enabled: false, allowedRegions: [] };
              state.status.kernelRunning = false;
              state.status.currentNodeId = null;
            }
            sync(); return structuredClone(state.status);
          }
          case 'network_refresh': {
            const id = args.id || state.status.selectedSubscriptionId;
            if (!entries[id] || entries[id].kind !== 'url') throw new Error('订阅不能在线更新');
            entries[id].updatedAt++;
            sync(); return structuredClone(state.status);
          }
          case 'network_check':
            if ((state as any).holdCheck) {
              (state.status as any).manualCheck = { completed: 1, total: 4 };
              await new Promise<void>(resolve => { (state as any).resumeCheck = resolve; });
              (state.status as any).manualCheck = null;
            }
            return structuredClone(state.status);
          case 'network_cancel_check': (state as any).resumeCheck?.(); return;
          case 'network_retry': return structuredClone(state.status);
          default: return null;
        }
      },
    } });
  }, options);
  await page.goto('/');
  await page.getByRole('button', { name: '连接与设置', exact: true }).click();
  await expect(page.getByRole('group', { name: '代理与节点', exact: true })).toBeVisible();
  await expect(page.getByRole('heading', { name: '当前连接', exact: true })).toBeVisible();
}

const group = (page: Page) => page.getByRole('group', { name: '代理与节点', exact: true });
const calls = (page: Page, command: string) => page.evaluate(command => (window as any).networkFixture.calls.filter((value: any) => value.command === command), command);
const subscription = (page: Page, name = '公开测试订阅') => group(page).getByRole('article', { name: '订阅 ' + name, exact: true });
const manage = (page: Page, name = '公开测试订阅') => subscription(page, name).locator('summary').click();
const advanced = (page: Page) => group(page).locator('.network-advanced-settings > summary').click();
const allSubscriptions = (page: Page) => group(page).getByText('查看全部订阅', { exact: true });
const nodeSummary = (page: Page) => group(page).locator('.network-nodes-disclosure > summary');
const expandRegion = async (page: Page, name: string) => {
  if (await group(page).locator('.network-nodes-disclosure:not([open]) > summary').count()) {
    await nodeSummary(page).click();
  }
  await group(page).locator('.network-region-group > summary').filter({ hasText: name }).click();
};

test('network cards belong to connection settings and pool and kernel states remain separate', async ({ page }) => {
  await fixture(page, { enabled: true });
  await expect(page.getByRole('navigation', { name: '主导航' }).getByRole('button', { name: '代理与节点', exact: true })).toHaveCount(0);
  await expect(group(page).getByRole('region', { name: '专用网络状态' })).toContainText('账号池已关闭，专用网络仍供授权和额度查询使用。');
  await expect(group(page).getByLabel('内核运行中', { exact: true })).toBeVisible();
  expect(await calls(page, 'network_check')).toHaveLength(0);
  expect(await calls(page, 'network_set_enabled')).toHaveLength(0);
  await expandRegion(page, '日本');
  const primary = page.getByRole('article', { name: '节点 日本 主线路', exact: true });
  await expect(primary).toContainText('基础健康');
  await expect(primary).toContainText('近期业务：尚无记录');
  await group(page).getByRole('button', { name: '改用自动选路', exact: true }).click();
  expect((await calls(page, 'network_set_enabled'))[0].args).toEqual({ enabled: false });
  expect(await calls(page, 'close_pool')).toHaveLength(0);
});

test('subscription link is masked, cleared after import, and never enables the exit implicitly', async ({ page }) => {
  await fixture(page, { empty: true });
  await group(page).getByRole('button', { name: '添加订阅', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: '导入代理订阅', exact: true });
  const input = dialog.getByLabel('HTTPS 订阅链接', { exact: true });
  await expect(dialog).toContainText('未检测到代理时会阻止直连');
  await expect(input).toHaveAttribute('type', 'password');
  await input.fill('https://subscription.example.test/public-fixture?token=public-fake');
  await dialog.getByLabel('订阅名称（可选）', { exact: true }).fill('手动导入测试');
  await dialog.getByRole('button', { name: '导入链接', exact: true }).click();
  await expect(dialog).not.toBeVisible();
  await expect(group(page)).toContainText('手动导入测试');
  await expect(group(page)).not.toContainText('public-fake');
  expect((await calls(page, 'network_import'))[0].args.input).toEqual({ url: 'https://subscription.example.test/public-fixture?token=public-fake', yaml: null, name: '手动导入测试' });
  expect(await calls(page, 'network_set_enabled')).toHaveLength(0);
  await group(page).getByRole('button', { name: '添加订阅', exact: true }).click();
  await expect(input).toHaveValue('');
  await page.keyboard.press('Escape');
  await expect(dialog).not.toBeVisible();
});

test('an import failure hides the address and local YAML is passed only to the import IPC', async ({ page }) => {
  await fixture(page, { empty: true });
  await group(page).getByRole('button', { name: '添加订阅', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: '导入代理订阅', exact: true });
  const input = dialog.getByLabel('HTTPS 订阅链接', { exact: true });
  await input.fill('http://subscription.example.test/public-fixture');
  await dialog.getByRole('button', { name: '导入链接', exact: true }).click();
  await expect(dialog.getByRole('alert')).toContainText('需要使用 HTTPS');
  expect(await calls(page, 'network_import')).toHaveLength(0);
  await page.evaluate(() => { (window as any).networkFixture.importError = true; });
  await input.fill('https://subscription.example.test/public-fixture?token=public-fake');
  await dialog.getByRole('button', { name: '导入链接', exact: true }).click();
  await expect(dialog.getByRole('alert')).toContainText('[已隐藏]');
  await expect(dialog.getByRole('alert')).not.toContainText('public-fake');
  await page.evaluate(() => { (window as any).networkFixture.importError = false; });
  const yaml = 'proxies:\n  - name: 日本 公开测试\n    type: http\n    server: 127.0.0.1\n    port: 1\n';
  await dialog.locator('input[type=file]').setInputFiles({ name: 'public-fixture.yaml', mimeType: 'application/yaml', buffer: Buffer.from(yaml) });
  await expect(dialog).not.toBeVisible();
  expect((await calls(page, 'network_import')).at(-1).args.input).toEqual({ yaml, url: null, name: '本地订阅' });
  const localSubscription = subscription(page, '本地订阅');
  await expect(localSubscription.getByText('本地 YAML · 手动重新导入', { exact: true })).not.toBeVisible();
  await manage(page, '本地订阅');
  await expect(localSubscription.getByText('本地 YAML · 手动重新导入', { exact: true })).toBeVisible();
  await expect(localSubscription.getByRole('button', { name: '更新订阅', exact: true })).toBeDisabled();
});

async function addSubscription(page: Page, name: string) {
  await group(page).getByRole('button', { name: '添加订阅', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: '导入代理订阅', exact: true });
  await dialog.getByLabel('订阅名称（可选）', { exact: true }).fill(name);
  await dialog.getByLabel('HTTPS 订阅链接', { exact: true }).fill('https://subscription.example.test/public-' + name);
  await dialog.getByRole('button', { name: '导入链接', exact: true }).click();
  await expect(dialog).not.toBeVisible();
}

test('phase3 separates basic health, real Codex failures and automatic routes', async ({ page, baseURL }) => {
  const errors: string[] = [];
  page.on('pageerror', error => errors.push(error.message));
  page.on('console', message => {
    if (['warning', 'error'].includes(message.type())) errors.push(message.text());
  });
  await fixture(page, { enabled: true });
  await expect(page).toHaveTitle('Fusion');
  expect(page.url()).toBe(baseURL + '/');
  await expect(page.locator('vite-error-overlay')).toHaveCount(0);
  await page.evaluate(() => {
    const s = (window as any).networkFixture.status;
    const at = Math.floor(Date.now() / 1000);
    const lastBusiness = { outcome: 'response_interrupted', source: 'managed_kernel', at, httpStatus: 200, headersReceived: true,
      firstByteMs: 873, firstByteReceived: true, errorKind: 'connection_reset' };
    Object.assign(s.nodes[0], { lastBusiness, businessFailures: 3, lastCompletedAt: at - 340, recheckPending: true, preferBackupUntil: at + 290 });
    s.nodes[1].lastBusiness = { ...lastBusiness, outcome: 'rate_limit', httpStatus: 429, firstByteMs: null, errorKind: null };
    s.nodes[1].businessFailures = 1;
    s.lastAutomatic = { ...lastBusiness, source: 'windows_static_configured', errorKind: null, outcome: 'completed' };
  });
  const current = group(page).getByRole('region', { name: '专用网络状态' });
  await expect(current).toContainText('读取中断', { timeout: 7000 });
  await expect(current).toContainText('基础健康');
  await expect(current).toContainText('首字节 873 ms');
  await expect(current).toContainText('等待复核基础连接');
  await expect(current).toContainText('没有重发');
  if (process.env.FUSION_UI_EVIDENCE) {
    await page.setViewportSize({ width: 1080, height: 1100 });
    await group(page).evaluate(e => e.scrollIntoView({ block:'center', behavior:'instant' }));
    await group(page).screenshot({ path: join(process.env.FUSION_UI_EVIDENCE, 'network.png') });
  }
  await expandRegion(page, '日本');
  const backup = page.getByRole('article', { name: '节点 日本 备用线路' });
  await expect(backup).toContainText('限流或额度受限');
  await expect(backup).not.toContainText('传输故障');
  await page.setViewportSize({ width: 540, height: 700 });
  await page.evaluate(() => { document.documentElement.dataset.theme = 'dark'; });
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
  if (process.env.FUSION_UI_EVIDENCE) {
    await current.evaluate(e => e.scrollIntoView({ block:'center', behavior:'instant' }));
    await current.screenshot({ path: join(process.env.FUSION_UI_EVIDENCE, 'network-narrow.png') });
  }
  await current.getByRole('button', { name: '改用自动选路' }).click();
  await expect(current).toContainText('Windows 静态代理');
  await expect(current).toContainText('已完成');
  await expect(current).not.toContainText('读取中断');
  expect(await calls(page, 'network_check')).toHaveLength(0);
  expect(errors).toEqual([]);
});

test('phase3 manual progress counts only the current batch and can stop it', async ({ page }) => {
  await fixture(page, { enabled: true });
  await page.evaluate(() => { (window as any).networkFixture.holdCheck = true; });
  await nodeSummary(page).click();
  await group(page).getByRole('button', { name: '测试全部延迟' }).click();
  await expect(group(page)).toContainText('1 / 4 个节点已更新', { timeout: 7000 });
  await group(page).getByRole('button', { name: '停止测速' }).click();
  await expect(group(page).getByRole('button', { name: '测试全部延迟' })).toBeEnabled();
  expect(await calls(page, 'network_cancel_check')).toHaveLength(1);
  expect(await calls(page, 'network_set_enabled')).toHaveLength(0);
});

test('multiple subscriptions are added separately and only an explicit choice changes the selected source', async ({ page }) => {
  await fixture(page, { enabled: true });
  await addSubscription(page, '备用订阅');
  await addSubscription(page, '旅行订阅');
  await expect(subscription(page).getByRole('button', { name: '已选用', exact: true })).toHaveAttribute('aria-pressed', 'true');
  await expect(subscription(page, '备用订阅')).not.toBeVisible();
  await expect(subscription(page, '旅行订阅')).not.toBeVisible();
  await expect(subscription(page).getByText('链接订阅 · 每 6 小时更新', { exact: true })).not.toBeVisible();
  await manage(page);
  await expect(subscription(page).getByText('链接订阅 · 每 6 小时更新', { exact: true })).toBeVisible();
  await expect(subscription(page).getByText(/^更新：/)).toBeVisible();
  await manage(page);
  await expect(group(page).getByRole('region', { name: '专用网络状态' })).toContainText('已选订阅：公开测试订阅');
  expect(await calls(page, 'network_select_subscription')).toHaveLength(0);
  expect(await calls(page, 'network_set_enabled')).toHaveLength(0);
  await allSubscriptions(page).click();
  await expect(subscription(page, '旅行订阅')).toBeVisible();
  await manage(page, '备用订阅');
  await subscription(page, '备用订阅').getByRole('button', { name: '更新订阅', exact: true }).click();
  expect((await calls(page, 'network_refresh')).at(-1).args).toEqual({ id: 'imported-1', systemProxy: false });
  await expect(subscription(page).getByRole('button', { name: '已选用', exact: true })).toBeVisible();
  await subscription(page, '备用订阅').getByRole('button', { name: '选用', exact: true }).click();
  expect((await calls(page, 'network_select_subscription')).at(-1).args).toEqual({ id: 'imported-1' });
  await expect(group(page).getByRole('region', { name: '专用网络状态' })).toContainText('已选订阅：备用订阅');
  await expect(nodeSummary(page)).toContainText('1 / 1');
  await advanced(page);
  await group(page).getByRole('checkbox', { name: '日本 JP', exact: true }).uncheck();
  await expect(subscription(page).getByRole('button', { name: '选用', exact: true })).toBeDisabled();
  await expect.poll(() => calls(page, 'network_status').then(value => value.length), { timeout: 7000 }).toBeGreaterThan(1);
  await expect(group(page).getByRole('checkbox', { name: '日本 JP', exact: true })).not.toBeChecked();
  await group(page).getByRole('button', { name: '放弃修改', exact: true }).click();
  await subscription(page).getByRole('button', { name: '选用', exact: true }).click();
  await expect(group(page).getByRole('checkbox', { name: '美国 US', exact: true })).toBeChecked();
  await expect(nodeSummary(page)).toContainText('3 / 4');
});

test('removing an inactive subscription keeps the connection and removing the selected one does not select a replacement', async ({ page }) => {
  await fixture(page, { enabled: true });
  await addSubscription(page, '备用订阅');
  await allSubscriptions(page).click();
  await manage(page, '备用订阅');
  await subscription(page, '备用订阅').getByRole('button', { name: '移除订阅', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: '移除代理订阅', exact: true });
  await expect(dialog).toContainText('当前选用的订阅与连接保持');
  expect(await calls(page, 'network_remove')).toHaveLength(0);
  await dialog.getByRole('button', { name: '确认移除订阅', exact: true }).click();
  expect((await calls(page, 'network_remove')).at(-1).args).toEqual({ id: 'imported-1' });
  await expect(group(page).getByLabel('内核运行中', { exact: true })).toBeVisible();
  await expect(subscription(page).getByRole('button', { name: '已选用', exact: true })).toBeVisible();
  await addSubscription(page, '保留订阅');
  await manage(page);
  await subscription(page).getByRole('button', { name: '移除订阅', exact: true }).click();
  await expect(dialog).toContainText('其他订阅保留，需要时由你重新选用');
  await dialog.getByRole('button', { name: '确认移除订阅', exact: true }).click();
  await expect(subscription(page, '公开测试订阅')).toHaveCount(0);
  await expect(subscription(page, '保留订阅')).toBeVisible();
  await expect(group(page).getByRole('region', { name: '专用网络状态' })).toContainText('从下面的订阅列表中选用一个');
  await expect(group(page).getByRole('button', { name: '使用内置代理', exact: true })).toBeDisabled();
  expect(await calls(page, 'network_select_subscription')).toHaveLength(0);
  expect(await calls(page, 'network_set_enabled')).toHaveLength(0);
  await subscription(page, '保留订阅').getByRole('button', { name: '选用', exact: true }).click();
  await expect(group(page).getByRole('button', { name: '使用内置代理', exact: true })).toBeEnabled();
});

test('region order and node edits wait for explicit save and selection preserves automatic versus fixed mode', async ({ page }) => {
  await fixture(page);
  await expect(group(page).getByRole('button', { name: '上移美国地区', exact: true })).not.toBeVisible();
  await advanced(page);
  await group(page).getByRole('button', { name: '上移美国地区', exact: true }).click();
  await expect(group(page)).toContainText('有未保存的策略修改');
  await expandRegion(page, '日本');
  const backup = page.getByRole('article', { name: '节点 日本 备用线路', exact: true });
  await backup.getByLabel('排除', { exact: true }).check();
  await group(page).getByRole('button', { name: '上移节点 日本 备用线路', exact: true }).click();
  await expandRegion(page, '未分类');
  await page.getByRole('article', { name: '节点 待归类线路', exact: true }).getByRole('button', { name: '地区', exact: true }).click();
  const edit = page.getByRole('dialog', { name: '修改节点地区', exact: true });
  await edit.getByLabel('国家／地区', { exact: true }).selectOption('SG');
  await edit.getByRole('button', { name: '确定地区', exact: true }).click();
  expect(await calls(page, 'network_save_settings')).toHaveLength(0);
  await group(page).getByRole('button', { name: '保存节点策略', exact: true }).click();
  const saved = (await calls(page, 'network_save_settings'))[0].args.settings;
  expect(saved.allowedRegions).toEqual(['US', 'JP']);
  expect(saved.excludedNodeIds).toEqual(['jp-backup']);
  expect(saved.nodeOrder.slice(0, 2)).toEqual(['jp-backup', 'jp-primary']);
  expect(saved.regionOverrides).toEqual({ unknown: 'SG' });
  const primary = page.getByRole('article', { name: '节点 日本 主线路', exact: true });
  await primary.getByRole('button', { name: '固定', exact: true }).click();
  expect((await calls(page, 'network_select')).at(-1).args).toEqual({ id: 'jp-primary', fixed: true });
  await expect(group(page).getByRole('button', { name: '手动固定', exact: true })).toHaveAttribute('aria-pressed', 'true');
  await primary.getByRole('button', { name: '使用', exact: true }).click();
  expect((await calls(page, 'network_select')).at(-1).args).toEqual({ id: 'jp-primary', fixed: false });
  await expect(group(page).getByRole('button', { name: '自动切换', exact: true })).toHaveAttribute('aria-pressed', 'true');
  expect(await calls(page, 'network_set_enabled')).toHaveLength(0);
});

test('status read failures preserve the last snapshot and prevent stale controls from changing the exit', async ({ page }) => {
  await fixture(page);
  await page.evaluate(() => { (window as any).networkFixture.statusError = true; });
  await expect(group(page).getByRole('alert').filter({ hasText: '网络状态读取失败' })).toBeVisible({ timeout: 7000 });
  await expect(group(page)).toContainText('公开测试订阅');
  await expect(group(page).getByRole('button', { name: '使用内置代理', exact: true })).toBeDisabled();
  await page.evaluate(() => { (window as any).networkFixture.statusError = false; });
  await group(page).getByRole('button', { name: '重试读取网络状态', exact: true }).click();
  await expect(group(page).getByRole('button', { name: '使用内置代理', exact: true })).toBeEnabled();
});

test('a thousand nodes stay contained in light and dark narrow settings and removal requires an explicit action', async ({ page }) => {
  await page.setViewportSize({ width: 540, height: 700 });
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await fixture(page, { many: true });
  const screenshots = mkdtempSync(join(tmpdir(), 'fusion-network-ui-'));
  await expect(nodeSummary(page)).toContainText('1000 / 1000');
  await expect(group(page).getByRole('searchbox', { name: '查找节点' })).not.toBeVisible();
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
  await group(page).screenshot({ path: join(screenshots, 'network-collapsed-narrow.png') });
  await expandRegion(page, '日本');
  await expect(group(page).locator('.network-node')).toHaveCount(1000);
  for (const theme of ['light', 'dark']) {
    await page.evaluate(theme => { document.documentElement.dataset.theme = theme; }, theme);
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
    expect(await group(page).locator('.network-region-list').evaluate(element => element.clientHeight <= 441 && element.scrollHeight > element.clientHeight)).toBe(true);
    await group(page).getByRole('heading', { name: '代理与节点', exact: true }).scrollIntoViewIfNeeded();
    await page.screenshot({ path: join(screenshots, `network-${theme}.png`), fullPage: true });
  }
  await manage(page);
  await subscription(page).getByRole('button', { name: '移除订阅', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: '移除代理订阅', exact: true });
  expect(await calls(page, 'network_remove')).toHaveLength(0);
  await dialog.getByRole('button', { name: '确认移除订阅', exact: true }).click();
  await expect(dialog).not.toBeVisible();
  expect(await calls(page, 'network_remove')).toHaveLength(1);
  await expect(group(page)).toContainText('尚未导入订阅');
  console.log('Network card UI screenshots:', screenshots);
});

test('node tools are collapsed by default and available without enabling the dedicated proxy', async ({ page }) => {
  const pageErrors: string[] = [];
  page.on('pageerror', error => pageErrors.push(error.message));
  await fixture(page);
  const all = group(page).getByRole('button', { name: '测试全部延迟', exact: true });
  const search = group(page).getByRole('searchbox', { name: '查找节点' });
  await expect(nodeSummary(page)).toContainText('3 / 4 个可选节点');
  await expect(group(page).getByRole('button', { name: '使用内置代理', exact: true })).toBeVisible();
  await expect(subscription(page)).toBeVisible();
  await expect(all).not.toBeVisible();
  await expect(search).not.toBeVisible();
  const screenshots = mkdtempSync(join(tmpdir(), 'fusion-network-ui-'));
  await group(page).screenshot({ path: join(screenshots, 'network-collapsed-desktop.png') });
  await nodeSummary(page).focus();
  await page.keyboard.press('Enter');
  await expect(search).toBeVisible();
  await expect(all).toBeEnabled();
  await expect(group(page).getByRole('article', { name: '节点 美国 备用线路' })).not.toBeVisible();
  await search.fill('美国');
  await expandRegion(page, '美国');
  await expect(group(page).getByRole('article', { name: '节点 美国 备用线路' })).toBeVisible();
  await all.click();
  expect((await calls(page, 'network_check')).map(call => call.args)).toEqual([{ ids: null }]);
  await nodeSummary(page).click();
  await expect(search).not.toBeVisible();
  await expect(nodeSummary(page)).toContainText('3 / 4 个可选节点');
  expect(await calls(page, 'network_select')).toHaveLength(0);
  expect(await calls(page, 'network_set_enabled')).toHaveLength(0);
  expect(pageErrors).toEqual([]);
  console.log('Network card UI screenshot:', screenshots);
});

test('slow subscription import shows progress and can continue outside the dialog', async ({ page }) => {
  await fixture(page);await page.getByRole('button',{name:'连接与设置',exact:true}).click();
  await page.evaluate(()=>(window as any).networkFixture.holdImport=true);
  await group(page).getByRole('button',{name:'添加订阅',exact:true}).click();
  const dialog=page.getByRole('dialog',{name:'导入代理订阅'});
  await dialog.getByLabel('HTTPS 订阅链接',{exact:true}).fill('https://example.test/public-fixture');
  await dialog.getByRole('button',{name:'导入链接',exact:true}).click();
  await expect(dialog.getByRole('status')).toContainText('正在下载、解析并核验订阅');
  await dialog.getByRole('button',{name:'在后台继续',exact:true}).click();await expect(dialog).not.toBeVisible();
  await page.getByRole('button',{name:'账号控制台',exact:true}).click();
  await page.evaluate(()=>(window as any).networkFixture.releaseImport());
  expect(await calls(page,'network_import')).toHaveLength(1);
});
