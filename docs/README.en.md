# NodeFlare

![Release](https://img.shields.io/github/v/release/elysia62/NodeFlare)
![License](https://img.shields.io/github/license/elysia62/NodeFlare)
![Platform](https://img.shields.io/badge/platform-Linux%20%7C%20Windows%20%7C%20macOS%20%7C%20FreeBSD-blue)

English | [简体中文](../README.md)

NodeFlare is a lightweight, self-hosted server monitoring panel: view server status in a web UI while a small agent collects and pushes telemetry. It supports live metrics, TCP/ICMP probing, multi-channel alerts (Telegram, Bark, Discord and more), remote command execution, TOTP two-factor authentication, theme customization, and SQLite / PostgreSQL backup, restore, and online migration.

> [!WARNING]
> NodeFlare is a self-hosted monitoring and control program and should only be deployed on systems you own or are authorized to manage. Deploying, accessing, or executing commands on unauthorized systems is at the deployer's own responsibility.

[Documentation](https://elysia62.github.io/NodeFlareWiki/en/) | [Live Demo](https://dash.elysiaya.xyz) | [FAQ](https://elysia62.github.io/NodeFlareWiki/en/faq.html) | [Releases](https://github.com/elysia62/NodeFlare/releases)

## Screenshots

**Public dashboard** · [Live Demo](https://dash.elysiaya.xyz)

[![Public dashboard](frontend.png)](https://dash.elysiaya.xyz)

**Admin panel**

![Admin panel](backend.png)

## Features

- **Live metrics**: CPU, memory, and network speed sampled every second and uploaded in compressed batches every 3 seconds by default; slower metrics such as disks, GPU, and connection counts cached separately
- **Latency probing**: TCP and ICMP tasks assigned per node, with per-carrier (China Telecom / Unicom / Mobile) display
- **Alerts**: resource, offline, expiry, and traffic alerts; select any combination of Telegram, Bark, Discord, Slack, WeCom, DingTalk, Feishu, ntfy, Gotify and custom Webhook in Notifications. Each channel has its own settings, test and retries; deselecting a channel preserves its configuration
- **Theme store**: built-in themes, one-click install from GitHub repositories, local ZIP upload, and per-theme settings
- **Secure by default**: TOTP two-factor authentication, Cloudflare Turnstile, login rate limiting, and session management; the server listens on `127.0.0.1` only, and the agent connects outbound with no inbound ports
- **Data ownership**: SQLite and PostgreSQL with online migration between them, one-click backup and restore, and automatic history cleanup by retention days

## History storage

| Data age | Stored resolution |
| --- | --- |
| Last 7 days | 1 minute |
| Days 7–30 | 5 minutes |
| Older than 30 days | 1 hour |

Background batches merge completed time buckets while retaining sample weights, peaks, and the latest traffic counters. Retries do not double-count samples. Live sampling and uploads are unchanged; the history write interval controls batch persistence only. Probe results retain roughly two hours of raw samples for late arrivals and deduplication before compaction. Packet loss includes failed samples; latency averages use successful samples only.

Retention defaults to 30 days and is configurable from 1 to 3650 days. Older data is deleted, so increase retention to keep hourly history beyond day 30. Detail charts expose up to one year, subject to retention. Previously coarser data cannot be reconstructed at a finer resolution.

Charts request a point count based on screen width. Probe details calculate min, P50, P99 and max from interval means. Jitter is the mean absolute difference between successive valid means. Longer ranges can smooth out individual spikes. Success and total counts reflect the original probes, with duplicates removed where history and live data overlap.

## Dashboard and Node Management

- **Use one node per server.** A second connection receives HTTP 409 while an Agent is online, even with a newly generated install command. The first connection from an updated Agent binds the node to the `instance-id` in its local state directory. This protects the node while the host is offline. Do not copy this file to another host. Older Agents without an instance ID only have protection against simultaneous connections.
- **Moving a node or fixing a mistaken installation.** Stop any unintended Agent. In Servers, reset the node’s Agent credentials and run the new command only on the intended host. This clears the binding and revokes all old credentials. Current billing period usage is preserved, and the first new report sets the counter baseline. If traffic was mixed, edit the node and calibrate the upload and download totals against your provider’s figures.
- **Returning to the dashboard** triggers a snapshot request and reconnects the live stream. While the browser has network access, the previous state remains visible for about two seconds. If observations expire and fresh data is still missing, the dashboard shows a pending state. Going offline shows it immediately. The server caches public and admin server lists separately for 500 ms and clears them on edits.
- **Batch edit** updates up to 500 nodes at once. Set groups, tags, visibility, offline alerts, automatic updates, upload and history intervals, or assign or remove one probe task. Blank fields retain their values. If any node fails validation, the entire batch rolls back.
- **Batch enrollment** opens a 10-minute window for 1–100 machines. The code appears only when the window opens. Run the command once per host to register its hostname and obtain a unique credential. New nodes are hidden with remote execution disabled. Closing or replacing the window, filling all slots or restarting the server invalidates the code. Use HTTPS and keep the command private. FreeBSD enrollment requires curl.

## Notifications and Maintenance

Expiry reminders and daily digests exclude nodes with automatic renewal enabled and a positive billing cycle. Automatic renewal extends the date in the panel only. Your provider handles billing and subscription renewal.

Pending offline, recovery and expiry alerts are grouped separately by type, up to eight nodes per message. Optional notifications cover admin sign-ins, successful automatic renewal counts and daily expiry digests. Digests replace individual expiry reminders and run once from 09:00 in the notification time zone on days with qualifying nodes.

A maintenance window applies to one set of nodes. Enter the times in the browser's local time zone. New alerts and delivery retries for those nodes pause until the window ends. The admin panel shows the latest 100 delivery attempts with per-channel results and failure reasons. Records expire after 30 days and transfer during online migration. Downloadable backups exclude these records.

## Quick Start

Install the server (downloads the latest release and registers a system service automatically):

Linux / macOS:

```bash
curl -fsSL https://raw.githubusercontent.com/elysia62/NodeFlare/main/install.sh | sudo sh
```

FreeBSD:

```sh
fetch -qo - https://raw.githubusercontent.com/elysia62/NodeFlare/main/install.sh | sudo sh
```

Windows PowerShell (Administrator):

```powershell
Invoke-WebRequest -UseBasicParsing https://raw.githubusercontent.com/elysia62/NodeFlare/main/install.ps1 -OutFile "$env:TEMP\nodeflare-install.ps1"
Unblock-File "$env:TEMP\nodeflare-install.ps1"
& "$env:TEMP\nodeflare-install.ps1"
```

The first install asks for the admin username, password, listen port (default 2206), and database URL (SQLite by default). The server listens on `127.0.0.1:2206` by default — access it locally at `http://127.0.0.1:2206/admin/login`; use an HTTPS reverse proxy for external access.

Create a node on the **Servers** page of the admin panel and run the install command shown in its dialog to install the agent:

```bash
curl -fsSL https://raw.githubusercontent.com/elysia62/NodeFlare/main/agent/agent.sh \
  | sudo sh -s -- -e 'https://nodeflare.example.com' -t 'Agent Token' --disable-remote
```

Updating: re-run the install script. Config and data are preserved and a failed update rolls back automatically.

**Allow remote execution** is unchecked by default in the node configuration. After saving, **Download Agent** generates its command from that node's setting: unchecked includes `--disable-remote` (`-DisableRemote` for the Windows installer), which is saved in the local service startup arguments. Monitoring and latency checks continue. Saving the node only changes the installation preference and cannot override the Agent's local restriction. To enable remote execution, check and save the option, then reinstall using the new command, or remove the disable flag locally and restart. Existing agents without the flag keep remote control enabled without reconfiguration.

The Agent refuses remote commands when started with `--disable-remote` and allows them without it; no extra environment variable or permission file is needed. On systemd, edit `ExecStart` in the service file, then run `sudo systemctl daemon-reload` and `sudo systemctl restart nodeflare-agent`. OpenRC / FreeBSD use `command_args`, macOS uses launchd's `ProgramArguments`, and Windows uses `-DisableRemote` in its scheduled task arguments; restart the corresponding service or task afterward. Manual Agent updates (`--update`, or `-Update` on Windows) preserve the installed disable flag.

Each node's traffic reset timezone defaults to `UTC`. In the node editor, select an IANA timezone such as `Asia/Shanghai` or `America/Los_Angeles`. Traffic resets at midnight on the configured day each month, respecting regional daylight-saving rules. Changing the reset day or timezone starts a new counter.

**Current upload/download traffic** sets the amount used in this billing cycle immediately on save. Untouched directions retain their values, and subsequent reports add only new traffic. Saving the same value repeatedly does not add it again; editing an offline node does not change its online status.

> [!TIP]
> Script options, per-platform agent scripts, and uninstall steps are documented in [Install the Server](https://elysia62.github.io/NodeFlareWiki/en/guide/quick-start.html) · [Install the Agent](https://elysia62.github.io/NodeFlareWiki/en/guide/agent.html) · [Uninstall](https://elysia62.github.io/NodeFlareWiki/en/guide/uninstall.html).

## Docker Deployment

Deploy NodeFlare with Docker or Docker Compose. The [`gxmandppx/nodeflare`](https://hub.docker.com/r/gxmandppx/nodeflare) image supports amd64 / arm64 and stores configuration and data in `/etc/nodeflare` on the host.

Before the first start, prepare the configuration file and allow the container to write to the data directory:

```bash
sudo mkdir -p /etc/nodeflare
sudo curl -fsSL https://raw.githubusercontent.com/elysia62/NodeFlare/main/docker/config.example.toml -o /etc/nodeflare/config.toml
# Edit /etc/nodeflare/config.toml and set the administrator username and password
sudo chown -R 10001:10001 /etc/nodeflare
```

Docker:

```bash
docker run -d --name nodeflare \
  --restart unless-stopped \
  -p 2206:2206 \
  -v /etc/nodeflare:/etc/nodeflare \
  gxmandppx/nodeflare:latest
```

Docker Compose (save the following as `compose.yaml`):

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

Then open `http://<server-address>:2206/admin/login`. The panel does not serve HTTPS, so to expose it externally publish the port on loopback (`-p 127.0.0.1:2206:2206`) and put an HTTPS reverse proxy in front. Updates, logs, and uninstall: [Docker Deployment](https://elysia62.github.io/NodeFlareWiki/en/guide/docker.html).

## Documentation

| Document | Description |
| --- | --- |
| [Install the Server](https://elysia62.github.io/NodeFlareWiki/en/guide/quick-start.html) | One-line install, first-time setup, script options, updates |
| [Docker Deployment](https://elysia62.github.io/NodeFlareWiki/en/guide/docker.html) | Official image, Compose setup, and data persistence |
| [Install the Agent](https://elysia62.github.io/NodeFlareWiki/en/guide/agent.html) | Per-platform scripts and options |
| [Platforms & Paths](https://elysia62.github.io/NodeFlareWiki/en/guide/platforms.html) | Supported systems and architectures, default paths and logs |
| [Uninstall](https://elysia62.github.io/NodeFlareWiki/en/guide/uninstall.html) | Uninstalling the server and agent, data cleanup |
| [Configuration](https://elysia62.github.io/NodeFlareWiki/en/guide/config.html) | Config options and a full example |
| [Reverse Proxy](https://elysia62.github.io/NodeFlareWiki/en/guide/proxy.html) | nginx / Caddy setup and trusted_proxies |
| [Database & Backups](https://elysia62.github.io/NodeFlareWiki/en/guide/database.html) | Backup / restore, SQLite ↔ PostgreSQL migration |
| [Metrics & Sampling](https://elysia62.github.io/NodeFlareWiki/en/guide/monitoring.html) | Sampling rates and memory accounting |
| [Alerts & Notifications](https://elysia62.github.io/NodeFlareWiki/en/guide/alerts.html) | Threshold, offline, expiry, and traffic alerts |
| [Theme Development](https://elysia62.github.io/NodeFlareWiki/en/guide/themes.html) | Theme package layout and data API |
| [FAQ](https://elysia62.github.io/NodeFlareWiki/en/faq.html) | Troubleshooting and frequently asked questions |
| [Development Setup](https://elysia62.github.io/NodeFlareWiki/en/dev/develop.html) | Local development, tests, and builds |

## Development

```bash
git clone https://github.com/elysia62/NodeFlare.git
cd NodeFlare
bun install --frozen-lockfile
cp backend/config.example.toml backend/config.toml
./dev.sh
```

`dev.sh` builds the frontend and starts the backend with `cargo run`. Tests, builds, and the repository layout are described in [Development Setup](https://elysia62.github.io/NodeFlareWiki/en/dev/develop.html) and [Repository Layout](https://elysia62.github.io/NodeFlareWiki/en/dev/structure.html).

## License

MIT
