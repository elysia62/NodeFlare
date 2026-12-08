import { gzipSync } from "node:zlib";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { expect, type Page } from "@playwright/test";
import { test, VISUAL_NOW } from './visual-fixture';
import { Dashboard } from "./dashboard";

/**
 * 视觉回归（真实代码路径）。
 *
 * visual.spec.ts 用 demo 模式，走的是 `demoMode ? isOnline(...) : observation.status(...)`
 * 里的前一个分支，只覆盖布局与样式。这里改走生产构建并拦截网络：
 * 页面照常执行真实的 bootstrap 与 WebSocket 更新链路，只是数据由 fixture
 * 提供，从而既可重复比对像素，又覆盖真实数据路径下的外观
 * （待刷新/离线状态、延迟面板的空态、快照与流证据的交互）。
 *
 * fixture 由真实后端录制（见 e2e/fixtures/README.md）。
 */

const here = __dirname;
const fixture = (name: string) =>
  JSON.parse(readFileSync(join(here, "fixtures", name), "utf8"));

/**
 * fixture 录制于某个过去时刻，直接用会因超出 offline_threshold 被判离线。
 * 这里把节点时间戳平移到现在，仅保留相对关系，让两种场景都有确定结果。
 */
function anchoredBootstrap(ageSeconds = 5) {
  const data = fixture("bootstrap.json");
  const now = Math.floor(VISUAL_NOW / 1000);
  // 原始数据里各节点的时间偏移是相对录制时刻的，整体平移保持相对关系
  const recordedAt = Math.max(...data.servers.map((s: { timestamp: number }) => s.timestamp));
  const shift = now - ageSeconds - recordedAt;
  for (const server of data.servers) {
    server.timestamp += shift;
  }
  return data;
}

/** 由 fixture 派生的一个批次更新，使用真实前端协议并将时间戳锚定在固定时刻。 */
function batchUpdate() {
  const now = Math.floor(VISUAL_NOW / 1000);
  const server = anchoredBootstrap().servers[0];
  return {
    type: "batchUpdate",
    ts: now,
    updates: [
      {
        serverId: server.id,
        samples: [
          {
            ts: now,
            data: {
              cpu: server.cpu,
              load1: server.load1,
              load5: server.load5,
              load15: server.load15,
              mem_used: server.mem_used,
              mem_total: server.mem_total,
              disk_used: server.disk_used,
              disk_total: server.disk_total,
              net_in: server.net_in,
              net_out: server.net_out,
              uptime: server.uptime,
            },
          },
        ],
      },
    ],
  };
}

/** 用 fixture 替换后端数据，使页面走真实（非 demo）分支。 */
async function stubBackend(page: Page, bootstrap = anchoredBootstrap()) {
  await page.route("**/api/bootstrap*", (route) =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(bootstrap) }),
  );
  await page.routeWebSocket(/\/api\/ws/, (ws) => {
    ws.onMessage((message) => {
      if (message === "ping") ws.send("pong");
    });
    ws.send(gzipSync(JSON.stringify(batchUpdate())));
  });
}

test.describe("真实数据路径视觉", () => {
  test("在线节点卡片", async ({ page }) => {
    await stubBackend(page);
    const dash = new Dashboard(page);
    await dash.open({ path: "/" });
    await dash.settle();
    await expect(page).toHaveScreenshot("real-dashboard.png", { fullPage: true });
  });

  test("离线状态（喂入过期节点时间戳）", async ({ page }) => {
    // 快照本身刚到达，但其中节点最后上报时间戳已远超离线阈值，
    // 等价于真实环境中「agent 停止上报 1 小时」时卡片的离线外观。
    const stale = anchoredBootstrap();
    const staleAt = Math.floor(VISUAL_NOW / 1000) - 3600;
    for (const server of stale.servers) {
      server.timestamp = staleAt;
    }
    await page.route("**/api/bootstrap*", (route) =>
      route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(stale) }),
    );
    await page.routeWebSocket(/\/api\/ws/, (ws) => {
      // 不推送业务帧：没有流证据，页面只能依赖快照
      ws.onMessage((message) => {
        if (message === "ping") ws.send("pong");
      });
    });

    const dash = new Dashboard(page);
    await dash.open({ path: "/" });
    await page.waitForTimeout(3000);
    await dash.settle();
    await expect(dash.cards.first()).toHaveClass(/offline/);
    await expect(page).toHaveScreenshot("real-dashboard-stale.png", { fullPage: true });
  });
});
