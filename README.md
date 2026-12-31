# NodeFlare

![Release](https://img.shields.io/github/v/release/elysia62/NodeFlare)
![License](https://img.shields.io/github/license/elysia62/NodeFlare)
![Platform](https://img.shields.io/badge/platform-Linux%20%7C%20Windows%20%7C%20macOS%20%7C%20FreeBSD-blue)

[English](./docs/README.en.md) | 简体中文

NodeFlare 是一款轻量级、可自托管的服务器监控面板：通过 Web 界面查看服务器状态，由轻量 Agent 采集数据并主动上报。支持实时监控、TCP/ICMP 拨测、多渠道告警通知（Telegram、Bark、Discord 等）、远程执行、TOTP 两步验证、主题定制，以及 SQLite / PostgreSQL 的备份恢复与在线迁移。

> [!WARNING]
> NodeFlare 是一款自托管的监控/控制程序，仅应部署在你拥有或已获得授权管理的系统上。在未获授权的系统上部署、访问或执行命令，由部署者自行承担责任。

[在线文档](https://elysia62.github.io/NodeFlareWiki/) | [在线演示](https://dash.elysiaya.xyz) | [常见问题](https://elysia62.github.io/NodeFlareWiki/faq.html) | [发布下载](https://github.com/elysia62/NodeFlare/releases)

## 界面预览

**公开看板** · [在线演示](https://dash.elysiaya.xyz)

[![公开看板](docs/frontend.png)](https://dash.elysiaya.xyz)

**管理后台**

![管理后台](docs/backend.png)

## 特性

- **实时监控**：CPU、内存、网速每秒采样，默认每 3 秒压缩批量上传；磁盘、GPU、连接数等慢指标单独缓存
- **延迟拨测**：TCP 与 ICMP 任务按节点分配，支持电信 / 联通 / 移动分线展示
- **告警通知**：资源阈值、离线、到期、流量告警；在“通知”的下拉框中可同时勾选 Telegram、Bark、Discord、Slack、企业微信、钉钉、飞书、ntfy、Gotify 和自定义 Webhook，各渠道独立配置、测试与失败重试，取消勾选保留配置
- **主题商店**：内置主题、仓库主题一键安装、本地 ZIP 上传、主题参数自定义
- **安全可控**：TOTP 两步验证、Cloudflare Turnstile 人机验证、登录限速与会话管理；服务端默认只监听 `127.0.0.1`，Agent 仅出站连接、无需开放入站端口
- **数据自持**：SQLite 与 PostgreSQL 双支持、在线迁移、一键备份恢复、历史数据按保留天数自动清理

## 历史数据保存

| 数据年龄 | 保存粒度 |
| --- | --- |
| 最近 7 天 | 1 分钟 |
| 7～30 天 | 5 分钟 |
| 30 天以后 | 1 小时 |

后台按批次合并已完成的时间段，保留样本权重、峰值和最新流量计数；重复执行不会重复计数。实时采样与上传不受影响，“历史写入间隔”只控制批量落库频率。拨测结果会暂留约两小时原始记录以处理迟到上报和去重，再按上表合并；丢包率包含失败样本，延迟平均值只计算成功样本。

历史保留期默认 30 天，可在后台设置为 1～3650 天。超过保留期的数据会删除；需要保留 30 天以后的小时数据时，请提高保留天数。详情图表支持按保留期查看最多一年的历史。已有粗粒度数据无法恢复成更细的记录。

图表按屏幕宽度请求数据。拨测详情里的最低值、P50、P99 和最高值均采用各时间段的平均延迟，抖动是相邻有效均值之差的绝对值的平均数。拉长时间范围会平滑短时尖峰。成功数和总数按原始探测次数累计，历史和实时数据重叠时只计一次。

## 看板与节点管理

- **一台服务器对应一个节点**。节点已有 Agent 在线时，重复连接会收到 HTTP 409，即使重新生成安装命令也不能接管。新版 Agent 首次连接后绑定保存在本机状态目录的 `instance-id`，原机离线时仍受保护。请勿把此文件复制到其他主机。旧版 Agent 没有实例标识，升级前仅限制同时在线的连接。
- **换机或误装**时，先停掉误装的 Agent。在「服务器」中重置该节点的 Agent 凭证，再只在目标主机执行新命令。重置会解除绑定并撤销所有旧凭证，保留本期已用流量。首次新上报作为计数起点。已混入其他主机的流量请按服务商账单在编辑节点时校准上行和下行当前值。
- **切回看板**时会立即请求快照并重连实时流。网络可用时先保留上次状态约 2 秒。旧数据已过期、仍未收到新数据时显示「待刷新」。浏览器断网时立即显示「待刷新」。服务端分别缓存公开和管理节点列表 500 毫秒，修改节点后清除缓存。
- **批量编辑**可一次选择最多 500 个节点，修改分组、标签、可见性、离线通知、自动更新、上传及历史写入间隔，或分配、移除一项拨测任务。留空的字段保持原值。任何一个节点校验失败，整批配置都会回滚。
- **批量注册**在「服务器」页面开启。注册码只在创建时显示，有效期 10 分钟，限 1～100 台。每台主机执行一次命令，用主机名注册并领取独立凭据。新节点默认隐藏且关闭远程执行。停止注册、名额用完、重新开启或服务端重启都会让原码失效。请通过 HTTPS 使用并妥善保管命令。FreeBSD 批量注册需要 curl。

## 通知与维护

开启自动续费且计费周期大于 0 天的节点不会收到提前到期提醒，也不会出现在每日到期汇总中。自动续费只在面板内顺延到期日期，实际扣款和续订仍由服务商处理。

同时待发的离线、恢复、到期通知按类型分开发送，每组最多 8 台。通知设置可开启管理员登录提醒、自动续期成功数量和每日到期汇总。启用汇总后，有到期提醒的日期在通知时区 09:00 起发送一次，取代逐台到期提醒。

可为一组节点设置一个维护时段，时间按浏览器本地时区输入。期间暂停这些节点的新告警和队列重试，结束后恢复。管理页显示最近 100 条投递记录，按渠道记录结果和失败原因。记录保留 30 天，随在线迁移转移，下载备份不含投递记录。

## 快速开始

安装服务端（自动下载最新 Release 并注册系统服务）：

Linux / macOS：

```bash
curl -fsSL https://raw.githubusercontent.com/elysia62/NodeFlare/main/install.sh | sudo sh
```

FreeBSD：

```sh
fetch -qo - https://raw.githubusercontent.com/elysia62/NodeFlare/main/install.sh | sudo sh
```

Windows PowerShell（管理员）：

```powershell
Invoke-WebRequest -UseBasicParsing https://raw.githubusercontent.com/elysia62/NodeFlare/main/install.ps1 -OutFile "$env:TEMP\nodeflare-install.ps1"
Unblock-File "$env:TEMP\nodeflare-install.ps1"
& "$env:TEMP\nodeflare-install.ps1"
```

首次安装会询问管理员用户名、密码、监听端口（默认 2206）和数据库地址（默认 SQLite）。服务端默认监听 `127.0.0.1:2206`，本机访问 `http://127.0.0.1:2206/admin/login`；对外使用需经 HTTPS 反向代理。

在管理后台「服务器」页面创建节点，执行弹窗中的安装命令即可安装 Agent：

```bash
curl -fsSL https://raw.githubusercontent.com/elysia62/NodeFlare/main/agent/agent.sh \
  | sudo sh -s -- -e 'https://nodeflare.example.com' -t 'Agent Token' --disable-remote
```

更新：重新运行安装脚本即可，配置数据保留，失败自动回滚。

节点配置中的「允许远程执行」默认不勾选，保存后「下载 Agent」按该节点的设置生成安装命令：未勾选时带 `--disable-remote`（Windows 安装脚本为 `-DisableRemote`）。安装脚本将禁用参数写入本机服务启动配置，监控和延迟检测不受影响。保存节点只改变安装选项，不能覆盖 Agent 的本地限制；勾选并保存后，需执行新命令重新安装，或在主机上移除禁用参数并重启，才能允许远程执行。不带禁用参数的现有 Agent 保持允许远程控制，无需二次配置。

Agent 启动命令带 `--disable-remote` 就禁止远程执行，不带就允许，无需额外环境变量或权限配置文件。Linux systemd 修改服务文件中的 `ExecStart`，随后执行 `sudo systemctl daemon-reload` 和 `sudo systemctl restart nodeflare-agent`；OpenRC / FreeBSD 修改 `command_args`，macOS 修改 launchd 的 `ProgramArguments`，Windows 修改计划任务启动参数中的 `-DisableRemote`，再重启对应服务或任务。Agent 手动更新参数 `--update`（Windows 为 `-Update`）保留已安装的禁用参数。

节点的流量重置时区默认 `UTC`，可在编辑节点时选择 `Asia/Shanghai`、`America/Los_Angeles` 等 IANA 时区。按该时区每月指定日零点重置，地区时区自动处理夏令时；修改重置日或时区时重新开始累计。

「上行/下行流量当前值」用于校准本周期已用流量，保存后立即生效；未编辑的方向保持原值，后续只累加新产生的流量。反复保存相同数值不会重复叠加，修改离线节点也不会改变其在线状态。

> [!TIP]
> 安装脚本参数、各平台 Agent 脚本与卸载方法见文档：[安装服务端](https://elysia62.github.io/NodeFlareWiki/guide/quick-start.html) · [安装 Agent](https://elysia62.github.io/NodeFlareWiki/guide/agent.html) · [卸载](https://elysia62.github.io/NodeFlareWiki/guide/uninstall.html)。

## Docker 部署

使用 Docker 或 Docker Compose 部署 NodeFlare。镜像 [`gxmandppx/nodeflare`](https://hub.docker.com/r/gxmandppx/nodeflare) 支持 amd64 / arm64，配置和数据保存在宿主机的 `/etc/nodeflare`。

首次启动前，准备配置文件并为容器设置数据目录的读写权限：

```bash
sudo mkdir -p /etc/nodeflare
sudo curl -fsSL https://raw.githubusercontent.com/elysia62/NodeFlare/main/docker/config.example.toml -o /etc/nodeflare/config.toml
# 编辑 /etc/nodeflare/config.toml，填好管理员账号密码
sudo chown -R 10001:10001 /etc/nodeflare
```

Docker：

```bash
docker run -d --name nodeflare \
  --restart unless-stopped \
  -p 2206:2206 \
  -v /etc/nodeflare:/etc/nodeflare \
  gxmandppx/nodeflare:latest
```

Docker Compose（将以下内容保存为 `compose.yaml`）：

```yaml
services:
  nodeflare:
    image: gxmandppx/nodeflare:latest
    container_name: nodeflare
    restart: unless-stopped
    ports:
      - "2206:2206"
    volumes:
      - /etc/nodeflare:/etc/nodeflare
```

```bash
docker compose up -d
```

启动后访问 `http://<服务器地址>:2206/admin/login`。面板自身不提供 HTTPS，对外网提供服务时建议只发布到本机（`-p 127.0.0.1:2206:2206`）并配合 HTTPS 反向代理；升级、日志与卸载见 [Docker 部署](https://elysia62.github.io/NodeFlareWiki/guide/docker.html)。

## 文档

| 文档 | 说明 |
| --- | --- |
| [安装服务端](https://elysia62.github.io/NodeFlareWiki/guide/quick-start.html) | 一键安装、首次初始化、脚本参数与更新 |
| [Docker 部署](https://elysia62.github.io/NodeFlareWiki/guide/docker.html) | 官方镜像、Compose 部署与数据持久化 |
| [安装 Agent](https://elysia62.github.io/NodeFlareWiki/guide/agent.html) | 各平台安装脚本与参数 |
| [平台支持与默认目录](https://elysia62.github.io/NodeFlareWiki/guide/platforms.html) | 支持的系统与架构、默认目录与日志位置 |
| [卸载](https://elysia62.github.io/NodeFlareWiki/guide/uninstall.html) | 服务端与 Agent 的卸载及数据清理 |
| [配置](https://elysia62.github.io/NodeFlareWiki/guide/config.html) | 配置项说明与完整示例 |
| [反向代理](https://elysia62.github.io/NodeFlareWiki/guide/proxy.html) | nginx / Caddy 配置与 trusted_proxies |
| [数据库与备份](https://elysia62.github.io/NodeFlareWiki/guide/database.html) | 备份恢复、SQLite ↔ PostgreSQL 在线迁移 |
| [监控口径与采样](https://elysia62.github.io/NodeFlareWiki/guide/monitoring.html) | 采样频率与内存统计口径 |
| [告警与通知](https://elysia62.github.io/NodeFlareWiki/guide/alerts.html) | 阈值、离线、到期、流量告警 |
| [主题开发](https://elysia62.github.io/NodeFlareWiki/guide/themes.html) | 主题包结构、设置表单与数据接口 |
| [常见问题](https://elysia62.github.io/NodeFlareWiki/faq.html) | 排障与 FAQ |
| [开发指南](https://elysia62.github.io/NodeFlareWiki/dev/develop.html) | 本地开发、测试与构建 |

## 开发

```bash
git clone https://github.com/elysia62/NodeFlare.git
cd NodeFlare
bun install --frozen-lockfile
cp backend/config.example.toml backend/config.toml
./dev.sh
```

`dev.sh` 会构建前端并以 `cargo run` 启动后端。测试、构建与仓库结构详见文档[开发指南](https://elysia62.github.io/NodeFlareWiki/dev/develop.html)与[仓库结构](https://elysia62.github.io/NodeFlareWiki/dev/structure.html)。

前端正确性检查使用 `bun run lint:frontend`；视觉回归和主题隔离测试见 [e2e/README.md](e2e/README.md)。

主题作者请同时阅读仓库内的[主题导航与桥接接口](docs/theme-bridge.md)，了解详情路由、预览兼容方式与沙箱权限范围。

手动审计前端依赖时运行 `bun audit --registry=https://registry.npmjs.org`。项目使用的 npmmirror 不提供兼容的 audit 接口，直接 `bun audit` 可能返回 404；`scripts/check.sh` 已指定官方 registry。

开发依赖中的 `minimatch` 暂时通过根目录 `overrides` 固定到已修复的 11.x；这是为了避开 ESLint / typescript-eslint 传递依赖的 [GHSA-g3hv-75wg-m249](https://github.com/advisories/GHSA-g3hv-75wg-m249)。上游升级依赖范围后可移除该覆盖，并重新运行 lint 与依赖审计。

## License

MIT
