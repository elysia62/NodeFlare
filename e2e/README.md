# 端到端与视觉测试

用 Playwright 驱动真实 Chromium，覆盖 `bun test` 的单元测试（手写 DOM mock）触及不到的部分：

- 真实事件循环里的监听器协作与 WebSocket 重连时序
- 整页视觉回归（布局、字体、样式）

## 为什么需要它

单元测试用 `bun test` + 手写 DOM mock 覆盖纯逻辑，但 mock 出的行为就是假设的行为。典型案例是提交 `7ce7805` 修复的「切标签页后卡片短暂显示待刷新」：

`refresh.ts` 统一监听页面可见性和网络状态变化。看板快照、卡片播放、拨测轮询和 WebSocket 重连各自订阅这些事件。浏览器测试覆盖它们在真实事件循环中的执行顺序，特别是切回页面时旧请求刚取消、新快照尚未到达的情况。

## 环境准备

安装锁文件对应的 Chromium 和运行依赖。默认使用 Playwright 管理的浏览器和仓库内的测试字体。

```bash
bunx playwright install --with-deps chromium
```

## 运行

```bash
# 视觉回归（demo 模式，只需前端 dev server）
bun run test:visual

# 全部 e2e（含真实数据用例，需要后端 + agent 上报）
bun run test:e2e

# 界面改动后更新基线
bun run test:visual:update
```

## 用例分组

| 文件 | 依赖 | 覆盖 |
| --- | --- | --- |
| `visual.spec.ts` | 仅前端（demo 模式） | 看板整页、详情页、窄屏三张截图基线 |
| `real-visual.spec.ts` | 仅前端（拦截网络） | 真实数据路径的在线/离线外观 |
| `dashboard.spec.ts` | 仅前端 | 渲染、详情页导航、切标签页不闪待刷新 |
| `live.spec.ts` | 后端 + agent | 真实数据流下的切标签页行为 |

本地单独运行时，`live.spec.ts` 在后端不可用或没有节点时自动跳过。CI 在 SQLite 冒烟测试中设置 `MONITOR_BROWSER_TESTS=1`，等真实 Agent 的拨测数据落库后运行完整的 `bun run test:e2e`。此时缺少节点会导致测试失败。

长时间离开用例会隐藏标签页 35 秒，使旧快照超过 30 秒有效期。测试同时暂缓恢复后的 HTTP 快照和 WebSocket 上报，检查返回 300 毫秒时仍显示上次状态，约 2 秒后进入待刷新，再放行快照验证自动恢复。另有用例覆盖详情页仅订阅单个节点时返回看板的行为。

## 为什么视觉基线有两组

`visual.spec.ts` 走 demo 模式，数据静态、可比对完整像素，覆盖布局、字号、
颜色等细节；但它执行的是 `demoMode ? isOnline(...) : observation.status(...)`
里的**前一个分支**，因此看不到真实数据路径才有的外观：待刷新/离线状态、
延迟面板的空态、数值格式化的边界情况。

`real-visual.spec.ts` 补上这部分：不带 `?demo=1` 加载页面（`demoMode` 要求同时
存在该参数，因此走真实的 bootstrap 与 WebSocket 链路），用 `page.route` 与
`page.routeWebSocket` 把后端数据换成 `fixtures/` 里的录制响应，数据确定，
因此同样能做像素比对。

两组的分工是「样式细节」与「真实路径状态」，都不能省。

实测的有效性（变异测试）：

| 改动 | visual（demo） | real-visual（真实路径） |
| --- | --- | --- |
| 卡片圆角 12px → 0px | ✅ 抓到 | ⚪ 仅 192 像素，单卡片场景不敏感 |
| 详情页内边距 14/20 → 40/60px | ✅ 抓到 | — |
| 网格列宽 320px → 600px | — | ✅ 抓到（11% 像素差异） |

`real-visual` 只渲染单个节点，对细粒度改动不敏感，因此它负责的是
「真实路径状态是否正确渲染」，样式回归仍以 demo 基线为准。

## 为什么切标签页用例分两份

demo 模式的状态判定走的是另一条分支：

```ts
next[server.id] = demoMode
  ? isOnline(server, threshold, clockNow / 1000)   // 纯时间戳，永不返回 pending
  : nodeObservation.status(server, threshold, clockNow);  // 快照/流证据交互
```

因此 `dashboard.spec.ts` 里的切换用例只验证「UI 不崩」，**对 `7ce7805` 那类回归没有防护力**。真正起作用的是 `live.spec.ts`——已实测：临时还原到有 bug 的 `nodeStatus.ts` 后，该用例失败并报出「待刷新」。

## 视觉测试的两个坑

**1. 无限动画会污染截图。** `.status-dot` 有 2s 循环的 `status-pulse`，每次截图捕捉到不同相位，带来约 1800 像素抖动。Playwright 的 `animations: "disabled"` 不覆盖无限动画，需在页面对象里自行注入 CSS 停掉（见 `dashboard.ts` 的 `settle()`）。冻结后差异为 0。

**2. recharts 图表有亚像素抖动。** 详情页图表每次布局约有 2000 像素差异，用 `mask` 屏蔽 `.detail-chart`，页面其余部分仍严格比对。

由于噪声已降到 0，阈值可以设得很紧（`maxDiffPixelRatio: 0.0005`），从而能抓出真实改动。已验证的变异测试：

| 改动 | 结果 |
| --- | --- |
| 卡片圆角 12px → 0px | ✅ 被抓住 |
| 详情页内边距 14/20px → 40/60px | ✅ 被抓住 |
| 详情页圆角 8px → 0px | ⚪ 未抓住（仅 103 像素，实际不可见） |

## 环境变量

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `NODEFLARE_BASE_URL` | `http://127.0.0.1:5173` | 前端地址（视觉与 demo 用例） |
| `NODEFLARE_LIVE_URL` | `http://127.0.0.1:2206` | 后端地址（真实数据用例） |
| `CHROMIUM_PATH` | Playwright 锁定的 Chromium | 仅用于手动调试；更新基线时不要覆盖 |

## 注意

- 未指定 `NODEFLARE_BASE_URL` 时，测试自动启动监听 `127.0.0.1:5173` 的 Vite 服务。
- 截图基线（`e2e/__screenshots__/`）需提交；`e2e-report/`、`e2e-results/` 已加入 `.gitignore`。
- CI 使用固定 Ubuntu 24.04、锁文件指定的 Playwright 浏览器、仓库中的测试字体和固定时间。基线更新后必须再运行一次不带 `--update-snapshots` 的比较；浏览器升级或渲染变化需要人工检查截图。

## 主题隔离集成测试

先构建前后端，再运行 `bun run test:themes`。测试自行启动临时 SQLite 服务，覆盖详情深链接、普通链接、路由跳转、前进后退、带详情路径的预览、沙箱主题模块/CSS、只读 fetch、WebSocket 心跳、私有看板登录边界以及直接打开主题文件的隔离；也检查恢复上传的并发限制与中途断开后的锁释放。测试不会连接现有部署。

同一命令在 390 像素宽的窗口中检查批量注册、停止注册、四种平台的安装命令和批量编辑，并验证公开快照隔离与通知记录。用 `MONITOR_BENCHMARK=1 bun run test:themes` 可额外测量 10 和 100 个临时节点分别在 1 个和 16 个并发客户端下的看板快照请求。每轮等待缓存过期后开始，输出整轮请求和解析 JSON 的总耗时。
