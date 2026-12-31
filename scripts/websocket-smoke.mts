import WebSocket, { type RawData } from "ws";
import assert from "node:assert/strict";
import { once } from "node:events";
import { gzipSync, gunzipSync } from "node:zlib";

function telemetryPayload(reports, persist) {
  return gzipSync(JSON.stringify({
    samples: reports.map((report) => {
      const metrics = { ...report };
      const info = {};
      for (const key of ["cpu_model", "os", "kernel", "arch", "virtualization", "gpu_model", "agent_version", "ip_v4", "ip_v6"]) {
        info[key] = metrics[key] ?? "";
        delete metrics[key];
      }
      return { metrics, info };
    }),
    persist,
  }));
}

const baseUrl = process.env.MONITOR_BASE_URL;
const adminToken = process.env.MONITOR_ADMIN_TOKEN;
const adminUsername = process.env.MONITOR_ADMIN_USERNAME;
const passwordDerived = process.env.MONITOR_PASSWORD_DERIVED;
const agentToken = process.env.MONITOR_AGENT_TOKEN;
const serverId = process.env.MONITOR_SERVER_ID;
const latencyTaskId = process.env.MONITOR_LATENCY_TASK_ID;
const expectTaskAssigned = process.env.MONITOR_EXPECT_TASK_ASSIGNED !== "0";
const configOnly = process.env.MONITOR_CONFIG_ONLY === "1";
const agentProtocolHeaders = {
  "X-NodeFlare-Agent-Protocol": "1",
  "X-NodeFlare-Agent-Capabilities":
    "metrics-v1,config-v1,remote-exec-v1,task-ack-v1",
};

if (!baseUrl || !adminToken || !agentToken || !serverId || !latencyTaskId) {
  throw new Error("MONITOR_BASE_URL, MONITOR_ADMIN_TOKEN, MONITOR_AGENT_TOKEN, MONITOR_SERVER_ID and MONITOR_LATENCY_TASK_ID are required");
}

function websocketUrl(path) {
  const url = new URL(path, baseUrl);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  return url.toString();
}

function decodeBase32(value) {
  const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
  let buffer = 0;
  let bits = 0;
  const bytes = [];
  for (const character of value.toUpperCase()) {
    const index = alphabet.indexOf(character);
    if (index < 0) throw new Error("Invalid TOTP secret");
    buffer = (buffer << 5) | index;
    bits += 5;
    if (bits >= 8) {
      bits -= 8;
      bytes.push((buffer >> bits) & 0xff);
    }
  }
  return new Uint8Array(bytes);
}

async function currentTotp(secret) {
  const key = await crypto.subtle.importKey(
    "raw",
    decodeBase32(secret),
    { name: "HMAC", hash: "SHA-1" },
    false,
    ["sign"],
  );
  const counter = new Uint8Array(8);
  let value = BigInt(Math.floor(Date.now() / 30_000));
  for (let index = counter.length - 1; index >= 0; index -= 1) {
    counter[index] = Number(value & 0xffn);
    value >>= 8n;
  }
  const digest = new Uint8Array(await crypto.subtle.sign("HMAC", key, counter));
  const offset = digest[digest.length - 1] & 0x0f;
  const binary =
    ((digest[offset] & 0x7f) << 24) |
    (digest[offset + 1] << 16) |
    (digest[offset + 2] << 8) |
    digest[offset + 3];
  return String(binary % 1_000_000).padStart(6, "0");
}

async function setTotpEnabled(secret, enabled) {
  const response = await fetch(
    new URL(`/api/admin/2fa/${enabled ? "enable" : "disable"}`, baseUrl),
    {
      method: "POST",
      headers: {
        Authorization: `Bearer ${adminToken}`,
        "Content-Type": "application/json",
      },
      body: JSON.stringify({ totp_code: await currentTotp(secret) }),
    },
  );
  if (!response.ok) {
    throw new Error(
      `${enabled ? "Enable" : "Disable"} TOTP returned HTTP ${response.status}: ${await response.text()}`,
    );
  }
}

async function waitForRemoteTask(taskId, expectedStatus) {
  for (let attempt = 0; attempt < 30; attempt += 1) {
    const response = await fetch(
      new URL(`/api/admin/remote/task/${encodeURIComponent(taskId)}`, baseUrl),
      { headers: { Authorization: `Bearer ${adminToken}` } },
    );
    if (!response.ok) {
      throw new Error(`Remote task returned HTTP ${response.status}: ${await response.text()}`);
    }
    const task = await response.json();
    if (task.status === expectedStatus) return task;
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  throw new Error(`Remote task ${taskId} did not reach ${expectedStatus}`);
}

function socketHeaders(path, token, headers = {}, includeAgentProtocol = true) {
  return {
    Authorization: `Bearer ${token}`,
    ...(includeAgentProtocol && path === "/api/agent/ws" ? agentProtocolHeaders : {}),
    ...headers,
  };
}

function openSocket(path: string, token: string, headers: Record<string, string> = {}, observeMessage?: (data: RawData, binary: boolean) => void) {
  return new Promise<WebSocket>((resolve, reject) => {
    let serverProtocol;
    const socket = new WebSocket(websocketUrl(path), {
      headers: socketHeaders(path, token, headers),
    });
    if (observeMessage) socket.on("message", observeMessage);
    const timer = setTimeout(() => {
      socket.terminate();
      reject(new Error(`${path} WebSocket handshake timed out`));
    }, 5_000);
    socket.once("upgrade", (response) => {
      serverProtocol = response.headers["x-nodeflare-agent-protocol"];
    });
    socket.once("open", () => {
      clearTimeout(timer);
      if (path === "/api/agent/ws" && serverProtocol !== "1") {
        socket.terminate();
        reject(new Error(`Invalid backend Agent protocol: ${serverProtocol}`));
        return;
      }
      resolve(socket);
    });
    socket.once("unexpected-response", (_request, response) => {
      clearTimeout(timer);
      reject(new Error(`${path} WebSocket returned HTTP ${response.statusCode}`));
    });
    socket.once("error", (error) => {
      clearTimeout(timer);
      reject(error);
    });
  });
}

function expectSocketStatus(path, token, statusCode, headers = {}, includeAgentProtocol = true) {
  return new Promise<void>((resolve, reject) => {
    const socket = new WebSocket(websocketUrl(path), {
      headers: socketHeaders(path, token, headers, includeAgentProtocol),
    });
    const timer = setTimeout(() => {
      socket.terminate();
      reject(new Error(`${path} did not reject the WebSocket handshake`));
    }, 5_000);
    socket.once("open", () => {
      clearTimeout(timer);
      socket.terminate();
      reject(new Error(`${path} unexpectedly accepted the WebSocket handshake`));
    });
    socket.once("unexpected-response", (_request, response) => {
      clearTimeout(timer);
      response.destroy();
      socket.terminate();
      if (response.statusCode === statusCode) {
        resolve();
      } else {
        reject(new Error(`${path} returned HTTP ${response.statusCode}, expected ${statusCode}`));
      }
    });
    socket.once("error", (error) => {
      clearTimeout(timer);
      reject(error);
    });
  });
}

function waitForMessage(socket, expected) {
  return new Promise<void>((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`WebSocket did not receive ${expected}`)), 5_000);
    socket.once("message", (data) => {
      clearTimeout(timer);
      const message = data.toString();
      if (message !== expected) reject(new Error(`Expected ${expected}, received ${message}`));
      else resolve();
    });
    socket.once("error", (error) => {
      clearTimeout(timer);
      reject(error);
    });
  });
}

function waitForJsonMessage(socket: WebSocket, expected: string, predicate: (message: any) => boolean) {
  return new Promise<any>((resolve, reject) => {
    const cleanup = () => {
      clearTimeout(timer);
      socket.off("message", onMessage);
      socket.off("close", onClose);
      socket.off("error", onError);
    };
    const fail = (error) => {
      cleanup();
      reject(error);
    };
    const onMessage = (data, binary) => {
      let message;
      try {
        message = JSON.parse((binary ? gunzipSync(data) : data).toString());
      } catch {
        return;
      }
      if (!predicate(message)) return;
      cleanup();
      resolve(message);
    };
    const onClose = (code, reason) => {
      const detail = reason.length ? `: ${reason.toString()}` : "";
      fail(new Error(`WebSocket closed with code ${code}${detail} before receiving ${expected}`));
    };
    const onError = (error) => fail(error);
    const timer = setTimeout(
      () => fail(new Error(`WebSocket did not receive ${expected}`)),
      5_000,
    );
    socket.on("message", onMessage);
    socket.once("close", onClose);
    socket.once("error", onError);
  });
}

function closeSocket(socket) {
  return new Promise<void>((resolve, reject) => {
    if (socket.readyState === WebSocket.CLOSED) {
      resolve();
      return;
    }
    const cleanup = () => {
      clearTimeout(timer);
      socket.off("close", onClose);
      socket.off("error", onError);
    };
    const onClose = () => {
      cleanup();
      resolve();
    };
    const onError = (error) => {
      cleanup();
      reject(error);
    };
    const timer = setTimeout(() => {
      cleanup();
      socket.terminate();
      reject(new Error("WebSocket close timed out"));
    }, 5_000);
    socket.once("close", onClose);
    socket.once("error", onError);
    if (socket.readyState === WebSocket.OPEN) socket.close();
  });
}

function waitForSocketClose(socket, expected, timeoutMs = 5_000) {
  return new Promise<void>((resolve, reject) => {
    const cleanup = () => {
      clearTimeout(timer);
      socket.off("close", onClose);
      socket.off("error", onError);
    };
    const onClose = () => {
      cleanup();
      resolve();
    };
    const onError = (error) => {
      cleanup();
      reject(error);
    };
    const timer = setTimeout(() => {
      cleanup();
      reject(new Error(`WebSocket did not close after ${expected}`));
    }, timeoutMs);
    socket.once("close", onClose);
    socket.once("error", onError);
  });
}

await expectSocketStatus("/api/agent/ws", "invalid-agent-token", 426, {}, false);
await expectSocketStatus(
  "/api/agent/ws",
  "invalid-agent-token",
  426,
  { "X-NodeFlare-Agent-Protocol": "0" },
);
await expectSocketStatus(
  "/api/agent/ws",
  "invalid-agent-token",
  426,
  {
    "X-NodeFlare-Agent-Capabilities":
      "metrics-v1,config-v1,remote-exec-v1",
  },
);
await expectSocketStatus("/api/agent/ws", "invalid-agent-token", 401);
await expectSocketStatus("/api/agent/ws", "", 401);
await expectSocketStatus("/api/agent/ws", "x".repeat(513), 401);
const dashboard = configOnly ? null : await openSocket("/api/ws", adminToken);
let agent;
let enabledTotpSecret = "";
let offlineServer;
let remoteAdminToken;
try {
  if (dashboard) {
    const pong = waitForMessage(dashboard, "pong");
    dashboard.send("ping");
    await pong;

    const oversizedDashboard = await openSocket("/api/ws", adminToken);
    const oversizedClosed = waitForSocketClose(
      oversizedDashboard,
      "an oversized dashboard message was sent",
    );
    oversizedDashboard.send("x".repeat(16 * 1024));
    await oversizedClosed;
  }

  agent = await openSocket("/api/agent/ws", agentToken, { "X-Forwarded-For": "8.8.8.8" });
  const config = await waitForJsonMessage(
    agent,
    "Agent config",
    (message) => message.type === "config" && message.config,
  );
  const hasTask = config.config.latency_tasks?.some(
    (task) =>
      task.id === latencyTaskId &&
      task.task_type === "tcp" &&
      task.target === "example.com" &&
      task.port === 443,
  );
  if (
    config.config.collect_interval !== 5 ||
    config.config.agent_mirror !== "https://mirror.example.com" ||
    config.config.auto_update !== true ||
    hasTask !== expectTaskAssigned
  ) {
    throw new Error(`Invalid Agent config: ${JSON.stringify(config)}`);
  }
  if (!configOnly) {
  const installUrl = new URL(`/api/admin/servers/${encodeURIComponent(serverId)}/agent-token`, baseUrl);
  assert.equal((await fetch(installUrl, { method: "POST" })).status, 401);
  const installResponse = await fetch(installUrl, {
    method: "POST", headers: { Authorization: `Bearer ${adminToken}` },
  });
  assert(installResponse.ok, await installResponse.clone().text());
  const installToken = (await installResponse.json()).agent_token;
  assert(installToken && installToken !== agentToken);
  await expectSocketStatus("/api/agent/ws", agentToken, 409);
  await expectSocketStatus("/api/agent/ws", installToken, 409, { "X-NodeFlare-Agent-Instance": "b".repeat(32) });
  const originalPong = once(agent, "pong", { signal: AbortSignal.timeout(5_000) });
  agent.ping();
  await originalPong;

  await closeSocket(agent);
  agent = await openSocket("/api/agent/ws", installToken);
  await waitForJsonMessage(agent, "installed Agent config", (message) => message.type === "config");
  await closeSocket(agent);
  agent = await openSocket("/api/agent/ws", agentToken, { "X-Forwarded-For": "8.8.8.8" });
  await waitForJsonMessage(agent, "primary Agent config", (message) => message.type === "config");

  if (!passwordDerived) throw new Error("MONITOR_PASSWORD_DERIVED is required for TOTP setup");
  const setupResponse = await fetch(new URL("/api/admin/2fa/setup", baseUrl), {
    method: "POST",
    headers: {
      Authorization: `Bearer ${adminToken}`,
      "X-NodeFlare-Password": passwordDerived,
    },
  });
  if (!setupResponse.ok) {
    throw new Error(`TOTP setup returned HTTP ${setupResponse.status}: ${await setupResponse.text()}`);
  }
  const setup = await setupResponse.json();
  if (!setup.secret) throw new Error("TOTP setup did not return a secret");
  await setTotpEnabled(setup.secret, true);
  enabledTotpSecret = setup.secret;

  const offlineResponse = await fetch(new URL("/api/admin/servers", baseUrl), {
    method: "POST",
    headers: { Authorization: `Bearer ${adminToken}`, "Content-Type": "application/json" },
    body: JSON.stringify({
      name: "Offline remote smoke", region: "", group_name: "", tags: "", hidden: true,
      expires_at: null, traffic_limit: 0, traffic_limit_type: "max", price: 0,
      billing_cycle: 30, currency: "USD", auto_renewal: false, network_interface: "",
      reset_day: 1, reset_timezone: "UTC", report_interval: 60, collect_interval: 3, rx_correction: 0,
      tx_correction: 0, agent_mirror: "", agent_remote_control: false, offline_notify_disabled: true, auto_update: false,
    }),
  });
  assert.equal(offlineResponse.status, 201, await offlineResponse.clone().text());
  offlineServer = await offlineResponse.json();
  const offlineOnly = await fetch(new URL("/api/admin/remote/task", baseUrl), {
    method: "POST",
    headers: { Authorization: `Bearer ${adminToken}`, "Content-Type": "application/json" },
    body: JSON.stringify({ command: "printf offline", server_ids: [offlineServer.id], totp_code: await currentTotp(setup.secret) }),
  });
  assert.equal(offlineOnly.status, 400, "All-offline execution must fail immediately");

  await closeSocket(agent);
  agent = await openSocket("/api/agent/ws", agentToken, {
    "X-NodeFlare-Agent-Capabilities": "metrics-v1,config-v1,task-ack-v1",
  });
  await waitForJsonMessage(agent, "monitor-only Agent config", (message) => message.type === "config");
  const serversResponse = await fetch(new URL("/api/admin/servers", baseUrl), {
    headers: { Authorization: `Bearer ${adminToken}` },
  });
  assert(serversResponse.ok, await serversResponse.clone().text());
  const monitorOnlyServer = (await serversResponse.json()).servers.find((server) => server.id === serverId);
  assert.equal(monitorOnlyServer.agent_remote_control, true, "The saved install preference must not override local Agent permission");
  assert.equal(monitorOnlyServer.remote_control, false, "Admin must see the Agent's local permission");
  const disabledOnly = await fetch(new URL("/api/admin/remote/task", baseUrl), {
    method: "POST",
    headers: { Authorization: `Bearer ${adminToken}`, "Content-Type": "application/json" },
    body: JSON.stringify({ command: "printf forbidden", server_ids: [serverId], totp_code: await currentTotp(setup.secret) }),
  });
  assert.equal(disabledOnly.status, 400, "Remote execution must reject a locally disabled Agent");
  assert.match(await disabledOnly.text(), /本地关闭远程控制/);
  await closeSocket(agent);
  agent = await openSocket("/api/agent/ws", agentToken, { "X-Forwarded-For": "8.8.8.8" });
  await waitForJsonMessage(agent, "remote-capable Agent config", (message) => message.type === "config");

  const remoteLogin = await fetch(new URL("/api/admin/login", baseUrl), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ username: adminUsername, password_derived: passwordDerived, totp_code: await currentTotp(setup.secret) }),
  });
  assert(remoteLogin.ok, await remoteLogin.clone().text());
  remoteAdminToken = (await remoteLogin.json()).token;

  const command = "\n  printf nodeflare-smoke\n ";
  const assignedTaskPromise = waitForJsonMessage(
    agent,
    "remote task",
    (message) => message.type === "remote_task" && message.command === command,
  );
  const createTaskResponse = await fetch(new URL("/api/admin/remote/task", baseUrl), {
    method: "POST",
    headers: {
      Authorization: `Bearer ${remoteAdminToken}`,
      "Content-Type": "application/json",
    },
    body: JSON.stringify({
      command,
      server_ids: [serverId, offlineServer.id],
      totp_code: await currentTotp(setup.secret),
    }),
  });
  if (!createTaskResponse.ok) {
    throw new Error(
      `Remote task creation returned HTTP ${createTaskResponse.status}: ${await createTaskResponse.text()}`,
    );
  }
  const createdTask = await createTaskResponse.json();
  const taskId = createdTask.tasks?.find((task) => task.server_id === serverId)?.task_id;
  const offlineTaskId = createdTask.tasks?.find((task) => task.server_id === offlineServer.id)?.task_id;
  assert(offlineTaskId, "Mixed execution must report the offline node");
  const offlineTask = await waitForRemoteTask(offlineTaskId, "failed");
  assert(offlineTask.result.includes("未下发"));
  assert.equal(offlineTask.exit_code, -1);
  const assignedTask = await assignedTaskPromise;
  if (!taskId || assignedTask.task_id !== taskId) {
    throw new Error(`Invalid remote task assignment: ${JSON.stringify(assignedTask)}`);
  }

  agent.send(JSON.stringify({ type: "task_received", task_id: taskId }));
  await waitForRemoteTask(taskId, "sent");

  const logoutResponse = await fetch(new URL("/api/admin/logout", baseUrl), {
    method: "POST", headers: { Authorization: `Bearer ${remoteAdminToken}` },
  });
  assert(logoutResponse.ok, "Remote command owner must be able to log out");
  remoteAdminToken = "";
  await waitForRemoteTask(taskId, "sent");

  const unconfirmedCommand = "printf unconfirmed";
  const unconfirmedAssigned = waitForJsonMessage(agent, "unconfirmed task", (message) => message.type === "remote_task" && message.command === unconfirmedCommand);
  const unconfirmedResponse = await fetch(new URL("/api/admin/remote/task", baseUrl), {
    method: "POST",
    headers: { Authorization: `Bearer ${adminToken}`, "Content-Type": "application/json" },
    body: JSON.stringify({ command: unconfirmedCommand, server_ids: [serverId], totp_code: await currentTotp(setup.secret) }),
  });
  assert(unconfirmedResponse.ok, await unconfirmedResponse.clone().text());
  const unconfirmedId = (await unconfirmedResponse.json()).tasks[0].task_id;
  await unconfirmedAssigned;

  await closeSocket(agent);
  const replayedTasks = [];
  const recordReplay = (raw) => {
    const message = JSON.parse(raw.toString());
    if (message.type === "remote_task") replayedTasks.push(message);
  };
  agent = await openSocket("/api/agent/ws", agentToken, { "X-Forwarded-For": "8.8.8.8" }, recordReplay);
  await waitForJsonMessage(agent, "reconnected Agent config", (message) => message.type === "config");
  const pong = once(agent, "pong", { signal: AbortSignal.timeout(5_000) });
  agent.ping();
  await pong;
  assert.deepEqual(replayedTasks, [], "Reconnect must not replay pending or received commands");
  assert.equal((await waitForRemoteTask(taskId, "sent")).command, command);
  await waitForRemoteTask(unconfirmedId, "pending");

  const instance = { "X-NodeFlare-Agent-Instance": "a".repeat(32) };
  await expectSocketStatus("/api/agent/ws", offlineServer.agent_token, 400, { "X-NodeFlare-Agent-Instance": "bad" });
  const formerlyOffline = await openSocket("/api/agent/ws", offlineServer.agent_token, instance, recordReplay);
  try {
    await waitForJsonMessage(formerlyOffline, "formerly offline Agent config", (message) => message.type === "config");
    const offlinePong = once(formerlyOffline, "pong", { signal: AbortSignal.timeout(5_000) });
    formerlyOffline.ping();
    await offlinePong;
    assert.deepEqual(replayedTasks, [], "Bringing an offline node online must not run rejected commands");
  } finally {
    await closeSocket(formerlyOffline);
  }
  await expectSocketStatus("/api/agent/ws", offlineServer.agent_token, 409, { "X-NodeFlare-Agent-Instance": "b".repeat(32) });
  await expectSocketStatus("/api/agent/ws", offlineServer.agent_token, 409);
  const returning = await openSocket("/api/agent/ws", offlineServer.agent_token, instance);
  await waitForJsonMessage(returning, "bound Agent config", (message) => message.type === "config");
  await closeSocket(returning);

  const result = {
    type: "task_result",
    task_id: taskId,
    status: "success",
    result: "nodeflare-smoke",
    exit_code: 0,
  };
  const resultAckPromise = waitForJsonMessage(
    agent,
    "remote task result ACK",
    (message) => message.type === "task_result_ack" && message.task_id === taskId,
  );
  agent.send(JSON.stringify(result));
  await resultAckPromise;
  const completedTask = await waitForRemoteTask(taskId, "success");
  if (completedTask.result !== "nodeflare-smoke" || completedTask.exit_code !== 0) {
    throw new Error(`Invalid remote task result: ${JSON.stringify(completedTask)}`);
  }

  const duplicateAckPromise = waitForJsonMessage(
    agent,
    "duplicate remote task result ACK",
    (message) => message.type === "task_result_ack" && message.task_id === taskId,
  );
  agent.send(JSON.stringify(result));
  await duplicateAckPromise;

  await setTotpEnabled(setup.secret, false);
  enabledTotpSecret = "";

  if (!adminUsername || !passwordDerived) {
    throw new Error("MONITOR_ADMIN_USERNAME and MONITOR_PASSWORD_DERIVED are required");
  }
  const privateResponse = await fetch(new URL("/api/admin/settings", baseUrl), {
    method: "PATCH",
    headers: {
      Authorization: `Bearer ${adminToken}`,
      "Content-Type": "application/json",
    },
    body: JSON.stringify({ public_dashboard: false }),
  });
  if (!privateResponse.ok) {
    throw new Error(`Private dashboard update returned HTTP ${privateResponse.status}`);
  }
  try {
    const secondaryLogin = await fetch(new URL("/api/admin/login", baseUrl), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        username: adminUsername,
        password_derived: passwordDerived,
        turnstile_token: "",
        totp_code: "",
      }),
    });
    if (!secondaryLogin.ok) {
      throw new Error(`Secondary login returned HTTP ${secondaryLogin.status}`);
    }
    const secondaryToken = (await secondaryLogin.json()).token;
    const revokedDashboard = await openSocket("/api/ws", secondaryToken);
    const sessionsResponse = await fetch(new URL("/api/admin/sessions", baseUrl), {
      headers: { Authorization: `Bearer ${secondaryToken}` },
    });
    const sessions = await sessionsResponse.json();
    const secondarySessionId = sessions.sessions?.find((session) => session.current)?.id;
    if (!secondarySessionId) throw new Error("Secondary session was not listed");
    const revoked = waitForSocketClose(
      revokedDashboard,
      "its login session was revoked",
      20_000,
    );
    const revokeResponse = await fetch(
      new URL(`/api/admin/sessions/${encodeURIComponent(secondarySessionId)}`, baseUrl),
      {
        method: "DELETE",
        headers: { Authorization: `Bearer ${adminToken}` },
      },
    );
    if (!revokeResponse.ok) {
      throw new Error(`Session revocation returned HTTP ${revokeResponse.status}`);
    }
    await revoked;
  } finally {
    await fetch(new URL("/api/admin/settings", baseUrl), {
      method: "PATCH",
      headers: {
        Authorization: `Bearer ${adminToken}`,
        "Content-Type": "application/json",
      },
      body: JSON.stringify({ public_dashboard: true }),
    });
  }

  const timestamp = Math.floor(Date.now() / 1_000);
  const baseSample = {
    timestamp,
    cpu: 18.5,
    load1: 0.42,
    load5: 0.36,
    load15: 0.31,
    mem_used: 2147483648,
    mem_total: 4294967296,
    swap_used: 0,
    swap_total: 0,
    disk_used: 21474836480,
    disk_total: 53687091200,
    net_in: 4096,
    net_out: 2048,
    net_rx_total: 1073741824,
    net_tx_total: 536870912,
    uptime: 86400,
    processes: 90,
    tcp_connections: 18,
    udp_connections: 4,
    cpu_cores: 2,
    cpu_model: "Smoke CPU",
    os: "Debian 12",
    kernel: "6.1",
    arch: "x86_64",
    virtualization: "kvm",
    gpu_usage: 32.5,
    gpu_model: "NVIDIA T4",
    agent_version: "smoke",
    ip_v4: "203.0.113.7",
    ip_v6: "2001:db8::1",
    disk_read_bps: 4194304,
    disk_write_bps: 2097152,
    disk_read_iops: 120,
    disk_write_iops: 48,
    disk_await_ms: 1.4,
    disk_utilization: 8.2,
    disks: [
      {
        name: "/dev/vda1",
        mount_point: "/",
        used: 21474836480,
        total: 53687091200,
        read_bps: 4194304,
        write_bps: 2097152,
        read_iops: 120,
        write_iops: 48,
        await_ms: 1.4,
        utilization: 8.2,
      },
    ],
    gpus: [
      { model: "NVIDIA T4", usage: 32.5, memory_used: 1073741824, memory_total: 17179869184 },
    ],
    latency_results: [],
  };
  const sample = (offset, overrides = {}) => ({
    ...structuredClone(baseSample),
    timestamp: timestamp + offset,
    ...overrides,
  });
  const samples = [
    sample(0),
    sample(1, {
      latency_results: [
        { task_id: latencyTaskId, timestamp: timestamp + 1, latency_ms: 28.4, packet_loss: 25 },
      ],
    }),
    sample(2, {
      latency_results: [
        { task_id: latencyTaskId, timestamp: timestamp + 2, latency_ms: 48.4, packet_loss: 75 },
      ],
    }),
    sample(3, { net_rx_total: 2147483648, net_tx_total: 1073741824 }),
    sample(4, { net_rx_total: 268435456, net_tx_total: 134217728 }),
    sample(5, { net_rx_total: 536870912, net_tx_total: 268435456 }),
  ];
  const latestTimestamp = timestamp + 5;
  const ackPromise = waitForJsonMessage(
    agent,
    "Agent metric ACK",
    (message) => message.type === "ack",
  );
  const updatePromise = waitForJsonMessage(
    dashboard,
    "dashboard batchUpdate",
    (message) =>
      message.type === "batchUpdate" &&
      message.updates?.some(
        (update) =>
          update.serverId === serverId &&
          update.samples?.some(
            (entry) => entry.ts === latestTimestamp && entry.data?.cpu === 18.5,
          ),
      ),
  );
  agent.send(telemetryPayload(samples, true));
  const [ack, update] = await Promise.all([ackPromise, updatePromise]);
  if (
    ack.ts <= 0 ||
    ack.persisted !== true ||
    ack.persistenceError !== false ||
    !Number.isInteger(ack.persistedThroughTs) ||
    ack.persistedThroughTs < latestTimestamp ||
    ack.nextPersistAfterMs !== 60_000
  ) {
    throw new Error(`Invalid Agent metric ACK: ${JSON.stringify(ack)}`);
  }
  assert.deepEqual(update.updates[0].samples.map((sample) => sample.ts),
    samples.map((sample) => sample.timestamp), "Browser receives every real sample in order");
  assert.equal(update.updates[0].samples.flatMap((sample) => sample.data.latency_results).length,
    2, "All new latency results are retained");
  assert.deepEqual(
    update.updates[0].samples.map(({ data }) => [data.net_rx_total, data.net_tx_total]),
    [
      [0, 0], [0, 0], [0, 0],
      [1073741824, 536870912],
      [1342177280, 671088640],
      [1610612736, 805306368],
    ],
    "Live traffic excludes the first counters and accumulates increments across a counter reset",
  );

  const publicIdentityFields = [
    "cpu_model",
    "os",
    "kernel",
    "arch",
    "virtualization",
    "gpu_model",
    "agent_version",
  ];
  const browserOmittedFields = [
    ...publicIdentityFields,
    "ip_v4",
    "ip_v6",
  ];
  for (const entry of update.updates.flatMap((u) => u.samples ?? [])) {
    const leaked = browserOmittedFields.filter((field) => entry.data?.[field] !== undefined);
    if (leaked.length) {
      throw new Error(`Live sample leaked identity fields: ${leaked.join(", ")}`);
    }
    if (entry.data?.cpu === undefined) {
      throw new Error("Live sample lost a dynamic field (cpu)");
    }
  }
  const bootstrap = await fetch(new URL("/api/bootstrap", baseUrl)).then((r) => r.json());
  const persisted = bootstrap.servers?.find((s) => s.id === serverId);
  if (!persisted) {
    throw new Error(`Bootstrap missing server ${serverId}`);
  }
  const missing = publicIdentityFields.filter((field) => !persisted[field]);
  if (missing.length) {
    throw new Error(`Bootstrap missing identity fields: ${missing.join(", ")}`);
  }
  const publicIpLeak = ["ip_v4", "ip_v6"].filter((field) => persisted[field] !== undefined);
  if (publicIpLeak.length) {
    throw new Error(`Bootstrap leaked Agent public IP fields: ${publicIpLeak.join(", ")}`);
  }

  const adminServersResponse = await fetch(new URL("/api/admin/servers", baseUrl), {
    headers: { Authorization: `Bearer ${adminToken}` },
  });
  if (!adminServersResponse.ok) {
    throw new Error(`Admin servers returned HTTP ${adminServersResponse.status}`);
  }
  const adminServers = await adminServersResponse.json();
  const adminPersisted = adminServers.servers?.find((server) => server.id === serverId);
  if (
    adminPersisted?.ip_v4 !== baseSample.ip_v4 ||
    adminPersisted?.ip_v6 !== baseSample.ip_v6
  ) {
    throw new Error(`Admin servers returned invalid public IP fields: ${JSON.stringify(adminPersisted)}`);
  }
  }
} finally {
  if (remoteAdminToken) {
    await fetch(new URL("/api/admin/logout", baseUrl), {
      method: "POST", headers: { Authorization: `Bearer ${remoteAdminToken}` },
    });
  }
  if (offlineServer) {
    await fetch(new URL(`/api/admin/servers/${offlineServer.id}`, baseUrl), {
      method: "DELETE", headers: { Authorization: `Bearer ${adminToken}` },
    });
  }
  if (enabledTotpSecret) {
    try {
      await setTotpEnabled(enabledTotpSecret, false);
    } catch (error) {
      console.error(error);
    }
  }
  await Promise.all([
    agent ? closeSocket(agent) : Promise.resolve(),
    dashboard ? closeSocket(dashboard) : Promise.resolve(),
  ]);
}
