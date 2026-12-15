import assert from 'node:assert/strict';
import { expect } from '@playwright/test';
import type { BrowserContext } from 'playwright';

type Request = (path: string, options?: RequestInit) => Promise<Response>;
const json = (method: string, data: unknown) => ({ method, headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(data) });

// This service and all its nodes are temporary, created by theme-sandbox-test.
export async function testManagement(origin: string, context: BrowserContext, request: Request) {
  const page = await context.newPage();
  const list = async () => (await (await request('/api/admin/servers')).json()).servers;
  const visible = async () => (await (await request('/api/bootstrap')).json()).servers;
  const open = async (limit: number) => (await (await request('/api/admin/registration', json('POST', { group: 'Test', limit }))).json()).code;
  const enroll = (code: string, body: string) => fetch(origin + '/api/agent/register', {
    method: 'POST', body, headers: { Authorization: 'Bearer ' + code },
  });
  const code = await open(2);
  const replies = await Promise.all(['first', 'second'].map((name) => enroll(code, name)));
  assert(replies.every((r) => r.ok));
  assert.equal(new Set(await Promise.all(replies.map((r) => r.text()))).size, 2);
  assert.equal((await enroll(code, 'full')).status, 403);
  const nodes = await list();
  assert.equal(nodes.length, 2);
  const ids = nodes.map((node) => node.id);
  assert(nodes.every((node) => node.hidden && !node.agent_remote_control));
  assert.equal((await visible()).length, 0);
  await page.goto(origin + '/admin/servers');
  await page.setViewportSize({ width: 390, height: 844 });
  await page.getByText(/^(全选|Select all)$/).click();
  await page.getByRole('button', { name: /批量编辑|Batch edit/ }).click();
  const dialog = page.getByRole('dialog');
  const fits = async () => assert(await dialog.evaluate((el) => el.scrollWidth <= el.clientWidth + 1));
  await dialog.getByLabel(/分组|Group/).fill('Edited');
  await fits();
  await dialog.getByRole('button', { name: /^(保存|Save)$/ }).click();
  await expect(dialog).toHaveCount(0);
  assert((await list()).every((node) => node.group_name === 'Edited' && node.hidden));
  for (const hidden of [false, true]) {
    await request('/api/admin/servers', json('PATCH', { ids, patch: { hidden } }));
    const snapshot = await visible();
    assert.equal(snapshot.length, hidden ? 0 : 2);
    assert(snapshot.every((node) => !('last_ip' in node) && !('hidden' in node)));
  }
  await page.getByRole('button', { name: /批量注册|Batch enrollment/ }).click();
  await dialog.getByRole('button', { name: /开启注册|Start enrollment/ }).click();
  const command = dialog.locator('pre');
  await expect(command).toBeVisible();
  const match = (await command.innerText()).match(/Bearer ([0-9a-f]{64})/);
  assert(match);
  for (const platform of ['Windows', 'FreeBSD', 'macOS ARM', 'Linux']) {
    await dialog.getByRole('button', { name: platform }).click();
    const script = await command.innerText();
    assert(script.includes(platform === 'Windows' ? '-DisableRemote' : '--disable-remote'));
    assert(script.includes('/api/agent/register') && script.includes(match[1]));
    await fits();
  }
  await dialog.getByRole('button', { name: /停止注册|Stop enrollment/ }).click();
  await expect(command).toHaveCount(0);
  assert.equal((await enroll(match[1], 'stopped')).status, 403);
  await dialog.getByRole('button', { name: /返回|Back/ }).click();
  await page.goto(origin + '/admin/alerts');
  await page.getByRole('button', { name: /查看最近 100 条|Latest 100/ }).click();
  await expect(page.getByText(/暂无投递记录|No deliveries yet/)).toBeVisible();
  await page.close();
  console.log('Node registration, batch edits, snapshot isolation and delivery history passed');
  if (process.env.MONITOR_BENCHMARK === '1') {
    for (const size of [10, 100]) {
      const code = await open(size - ids.length);
      for (let i = ids.length; i < size; i++) assert((await enroll(code, 'node-' + i)).ok);
      const all = (await list()).map((node) => node.id);
      ids.splice(0, ids.length, ...all);
      await request('/api/admin/servers', json('PATCH', { ids, patch: { hidden: false } }));
      for (const readers of [1, 16]) {
        await new Promise((resolve) => setTimeout(resolve, 550));
        const start = performance.now();
        const snapshots = await Promise.all(Array.from({ length: readers }, visible));
        assert(snapshots.every((nodes) => nodes.length === size));
        console.log(`bootstrap · ${size} nodes · ${readers} clients · ${(performance.now() - start).toFixed(1)} ms total`);
      }
    }
  }
  await request('/api/admin/servers', json('DELETE', { ids }));
}
