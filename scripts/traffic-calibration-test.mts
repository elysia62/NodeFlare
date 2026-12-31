import type { BrowserContext, Locator } from "playwright";
import assert from 'node:assert/strict';
import { once } from 'node:events';
import { gzipSync } from 'node:zlib';
import { expect } from '@playwright/test';
import WebSocket from 'ws';

// Run only on the isolated service created by theme-sandbox-test.mts.
export async function testTrafficCalibration(origin: string, context: BrowserContext, request: (path: string, options?: RequestInit) => Promise<Response>) {
  await request('/api/admin/themes/builtin-nodeflare-glass/activate', { method: 'POST' });
  const input = {
    name: 'Traffic calibration', region: 'CN', group_name: '', tags: '', hidden: false,
    expires_at: null, traffic_limit: 0, traffic_limit_type: 'sum', price: 0,
    billing_cycle: 30, currency: 'CNY', auto_renewal: false, network_interface: '',
    reset_day: 1, reset_timezone: 'UTC', report_interval: 60, collect_interval: 3,
    agent_mirror: '', agent_remote_control: false, offline_notify_disabled: true, auto_update: false,
  };
  const node = await (await request('/api/admin/servers', {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(input),
  })).json();
  const sockets = [];
  const openAgent = async () => {
    const socket = new WebSocket(origin.replace('http', 'ws') + '/api/agent/ws', { headers: {
      Authorization: `Bearer ${node.agent_token}`, 'X-NodeFlare-Agent-Protocol': '1',
      'X-NodeFlare-Agent-Capabilities': 'metrics-v1,config-v1,task-ack-v1',
    } });
    sockets.push(socket);
    await once(socket, 'open', { signal: AbortSignal.timeout(5000) });
    return socket;
  };
  const gib = 1024 ** 3;
  const at = Math.floor(Date.now() / 1000) - 10;
  const sample = (offset, raw) => ({ metrics: {
    timestamp: at + offset, cpu: 10, mem_total: 1024, mem_used: 512,
    net_rx_total: raw * gib, net_tx_total: raw * gib * 2,
  }, info: {
    cpu_model: '', os: '', kernel: '', arch: '', virtualization: '',
    gpu_model: '', agent_version: '', ip_v4: '', ip_v6: '',
  } });
  const send = (socket, samples, persist = false) => socket.send(gzipSync(JSON.stringify({ samples, persist })));
  const current = async () => (await (await request('/api/admin/servers')).json()).servers.find(server => server.id === node.id);
  const totals = async () => {
    const server = await current();
    return [server.net_rx_total / gib, server.net_tx_total / gib];
  };
  const admin = await context.newPage();
  const dashboard = await context.newPage();
  try {
    let agent = await openAgent();
    send(agent, [sample(0, 100)], true);
    await expect.poll(async () => (await current()).timestamp).toBe(at);
    // A rolled-back batch edit must leave the original live stream usable.
    const rejected = await context.request.patch(origin + '/api/admin/servers', {
      data: { ids: [node.id, 'missing'], patch: { hidden: true } },
    });
    assert.equal(rejected.status(), 409);
    assert.equal((await current()).hidden, false);
    send(agent, [sample(1, 110)]);
    await expect.poll(totals).toEqual([10, 20]);
    await dashboard.goto(origin);
    const card = dashboard.locator('.node-card').filter({ hasText: input.name });
    await expect(card).toBeVisible();
    await admin.goto(origin + '/admin');
    const remove = admin.getByRole('button', { name: /^(删除节点|Delete server)$/ });
    await expect(remove).toBeVisible();
    for (const width of [1024, 1280, 1366, 1920]) {
      await admin.setViewportSize({ width, height: 768 });
      await expect(remove).toBeInViewport({ ratio: 1 });
      assert(await remove.evaluate(button => {
        const list = button.closest('.server-list');
        return list.scrollLeft === 0 && list.scrollWidth <= list.clientWidth;
      }), `Server actions overflow at ${width}px`);
    }
    const edit = async () => {
      await admin.getByRole('button', { name: /^(编辑节点|Edit server)$/ }).click();
      const dialog = admin.getByRole('dialog');
      await expect(dialog.locator('input').first()).toBeFocused();
      return dialog;
    };
    const save = async (dialog: Locator) => {
      const sent = admin.waitForResponse(response => {
        const req = response.request();
        return req.method() === 'PATCH' && req.url().endsWith(`/api/admin/servers/${node.id}`);
      });
      await dialog.getByRole('button', { name: /^(保存节点|Save server)$/ }).click();
      const response = await sent;
      assert(response.ok(), `Save failed: ${response.status()} ${await response.text()}`);
      const body = response.request().postDataJSON();
      await expect(dialog).toHaveCount(0);
      assert(!Object.hasOwn(body, 'rx_correction') && !Object.hasOwn(body, 'tx_correction'));
      return body;
    };
    let dialog = await edit();
    // Reports arrive after opening the form and remain below the persistence interval.
    send(agent, [sample(2, 120)]);
    await expect.poll(totals).toEqual([20, 40]);
    await dialog.getByLabel(/^(下行流量当前值|Current download traffic)$/).fill('500 G');
    await dialog.getByLabel(/^(上行流量当前值|Current upload traffic)$/).fill('36 G');
    const closed = once(agent, 'close', { signal: AbortSignal.timeout(5000) });
    const body = await save(dialog);
    await closed;
    assert.equal(body.net_rx_total, 500 * gib);
    assert.equal(body.net_tx_total, 36 * gib);
    assert.deepEqual(await totals(), [500, 36]);
    assert.equal((await current()).timestamp, at + 2);
    // The dashboard is already open and no Agent is reporting now.
    await expect(card.locator('[title="累计流量"], [title="Total traffic"]')).toContainText('500.0 GB');

    dialog = await edit();
    await expect(dialog.getByLabel(/^(下行流量当前值|Current download traffic)$/)).toHaveValue('500 G');
    await dialog.getByLabel(/^(下行流量当前值|Current download traffic)$/).fill('500 G');
    assert(!Object.hasOwn(await save(dialog), 'net_tx_total'));
    assert.deepEqual(await totals(), [500, 36]);
    dialog = await edit();
    const unchanged = await save(dialog);
    assert(!Object.hasOwn(unchanged, 'net_rx_total') && !Object.hasOwn(unchanged, 'net_tx_total'));
    assert.deepEqual(await totals(), [500, 36]);

    dialog = await edit();
    await dialog.getByLabel(/^(下行流量当前值|Current download traffic)$/).fill('0');
    assert.equal((await save(dialog)).net_rx_total, 0);
    await expect.poll(totals).toEqual([0, 36]);
    await expect(card.locator('[title="累计流量"], [title="Total traffic"]')).toContainText('0 B');
    agent = await openAgent();
    send(agent, [sample(0, 100), sample(1, 110), sample(2, 120), sample(3, 130)], true);
    await expect.poll(totals).toEqual([10, 56]);
    await expect(card.locator('[title="累计流量"], [title="Total traffic"]')).toContainText('10.0 GB');
    // Closing before a regular flush still preserves the latest raw counters.
    send(agent, [sample(4, 135)]);
    await expect.poll(totals).toEqual([15, 66]);
    const disconnected = once(agent, 'close', { signal: AbortSignal.timeout(5000) });
    agent.close();
    await disconnected;
    await request(`/api/admin/servers/${node.id}`, {
      method: 'PATCH', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ ...input, net_rx_total: 100 * gib }),
    });
    agent = await openAgent();
    send(agent, [sample(4, 135), sample(5, 140)], true);
    await expect.poll(totals).toEqual([105, 76]);
    console.log('traffic calibration: immediate UI/snapshot, stale form, repeated save, clear, pending tail and replay passed');
  } finally {
    for (const socket of sockets) socket.terminate();
    await admin.close();
    await dashboard.close();
    await request(`/api/admin/servers/${node.id}`, { method: 'DELETE' });
  }
}
