import { describe, expect, spyOn, test } from "bun:test";
import { connectLive, reconnectDelay } from "./transport";
import type { BatchUpdate } from "./live";
import { gzipSync } from "node:zlib";
import { createNodeObservation } from "./nodeStatus";
import { pollWhileActive } from "./refresh";

function compressed(value: unknown): ArrayBuffer {
  return Uint8Array.from(gzipSync(JSON.stringify(value))).buffer;
}

async function settle() { await new Promise((resolve) => setTimeout(resolve, 20)); }

describe("reconnectDelay", () => {
  test("backs off exponentially", () => {
    expect(reconnectDelay(0, 0.5)).toBe(1_000);
    expect(reconnectDelay(1, 0.5)).toBe(2_000);
    expect(reconnectDelay(4, 0.5)).toBe(16_000);
  });

  test("adds bounded jitter and caps long retries", () => {
    expect(reconnectDelay(0, 0)).toBe(800);
    expect(reconnectDelay(0, 1)).toBe(1_200);
    expect(reconnectDelay(20, 1)).toBe(30_000);
  });

  test("normalizes invalid attempt and random inputs", () => {
    expect(reconnectDelay(-5, -1)).toBe(800);
    expect(reconnectDelay(0.9, 2)).toBe(1_200);
  });
});

class FakeSocket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;
  static instances: FakeSocket[] = [];
  readyState = FakeSocket.CONNECTING;
  onopen: (() => void) | null = null;
  onclose: (() => void) | null = null;
  onerror: (() => void) | null = null;
  binaryType = "blob";
  onmessage: ((event: { data: string | ArrayBuffer }) => void) | null = null;
  sent: string[] = [];
  failSend = false;

  constructor(public url: URL) { FakeSocket.instances.push(this); }
  open() { this.readyState = FakeSocket.OPEN; this.onopen?.(); }
  close() { this.readyState = FakeSocket.CLOSED; this.onclose?.(); }
  receive(data: string | ArrayBuffer) { this.onmessage?.({ data }); }
  send(data: string) {
    if (this.failSend) throw new Error("Disconnected");
    this.sent.push(data);
  }
}

function transportHarness() {
  let now = 100_000;
  let nextTimer = 0;
  const timers = new Map<number, { at: number; run: () => void }>();
  const windowMock = Object.assign(new EventTarget(), {
    setTimeout: (run: () => void, delay: number) => {
      const id = ++nextTimer;
      timers.set(id, { at: now + delay, run });
      return id;
    },
    clearTimeout: (id: number) => { timers.delete(id); },
  });
  const documentMock = Object.assign(new EventTarget(), { hidden: false });
  const navigatorMock = { onLine: true };
  const globals = { window: windowMock, document: documentMock, navigator: navigatorMock, location: { origin: "https://monitor.example.com" }, WebSocket: FakeSocket };
  const originals = new Map(Object.keys(globals).map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)]));
  for (const [key, value] of Object.entries(globals)) Object.defineProperty(globalThis, key, { configurable: true, value });
  const clock = spyOn(Date, "now").mockImplementation(() => now);
  const random = spyOn(Math, "random").mockReturnValue(0.5);
  FakeSocket.instances = [];
  const connections: boolean[] = [];
  const batches: BatchUpdate[][] = [];
  const refreshed: string[] = [];
  const observation = createNodeObservation();
  const handlers = {
    onServerUpdated: (serverId: string) => { refreshed.push(serverId); },
    onBatch: (batch) => { batches.push(batch); },
    onConnectedChange: (connected: boolean) => {
      connections.push(connected);
      observation.setConnected(connected);
    },
  } satisfies Parameters<typeof connectLive>[1];
  let disconnect = connectLive({ serverId: "node/1" }, handlers);
  const dispose = () => disconnect();
  return {
    sockets: FakeSocket.instances,
    connections,
    batches,
    refreshed,
    timers,
    dispose,
    observation,
    replace(serverId: string | null) {
      disconnect();
      disconnect = connectLive({ serverId }, handlers);
    },
    advance(ms: number) {
      const target = now + ms;
      while (true) {
        const next = [...timers].sort((a, b) => a[1].at - b[1].at)[0];
        if (!next || next[1].at > target) break;
        now = next[1].at;
        timers.delete(next[0]);
        next[1].run();
      }
      now = target;
    },
    visibility(hidden: boolean) {
      documentMock.hidden = hidden;
      documentMock.dispatchEvent(new Event("visibilitychange"));
    },
    online(online: boolean) {
      navigatorMock.onLine = online;
      windowMock.dispatchEvent(new Event(online ? "online" : "offline"));
    },
    restore() {
      dispose();
      clock.mockRestore();
      random.mockRestore();
      for (const [key, original] of originals) {
        if (original) Object.defineProperty(globalThis, key, original);
        else Reflect.deleteProperty(globalThis, key);
      }
    },
  };
}

describe("live connection lifecycle", () => {
  test("requests a snapshot after server edits and ignores stale notifications", async () => {
    const h = transportHarness();
    try {
      h.sockets[0].open();
      h.sockets[0].receive(compressed({ type: "serverUpdated", serverId: "node/1" }));
      await settle();
      expect(h.refreshed).toEqual(["node/1"]);
      expect(h.batches).toEqual([]);
      h.sockets[0].receive(compressed({ type: "serverUpdated", serverId: "stale" }));
      h.replace(null);
      await settle();
      expect(h.refreshed).toEqual(["node/1"]);
    } finally { h.restore(); }
  });

  test("times out a stalled handshake and retries", () => {
    const h = transportHarness();
    try {
      expect(h.sockets[0].url.protocol).toBe("wss:");
      expect(h.sockets[0].url.searchParams.get("server_id")).toBe("node/1");
      h.advance(10_000);
      expect(h.sockets[0].readyState).toBe(FakeSocket.CLOSED);
      h.advance(1_000);
      expect(h.sockets).toHaveLength(2);
      expect(h.connections).toEqual([]);
    } finally { h.restore(); }
  });

  test("requires pong responses and reconnects a half-open socket", () => {
    const h = transportHarness();
    try {
      h.sockets[0].open();
      expect(h.sockets[0].sent).toEqual(["ping"]);
      h.sockets[0].receive("pong");
      h.advance(30_000);
      expect(h.sockets[0].sent).toEqual(["ping", "ping"]);
      h.advance(10_000);
      expect(h.connections).toEqual([true, false]);
      h.advance(1_000);
      expect(h.sockets).toHaveLength(2);
    } finally { h.restore(); }
  });

  test("handles send errors without waiting for a close event", () => {
    const h = transportHarness();
    try {
      h.sockets[0].failSend = true;
      h.sockets[0].open();
      expect(h.connections).toEqual([true, false]);
      h.advance(1_000);
      expect(h.sockets).toHaveLength(2);
    } finally { h.restore(); }
  });

  test("suspends all timers while hidden or offline and creates one socket on resume", () => {
    const h = transportHarness();
    try {
      h.sockets[0].open();
      h.sockets[0].receive("pong");
      h.visibility(true);
      expect(h.timers.size).toBe(0);
      h.advance(60_000);
      expect(h.sockets).toHaveLength(1);
      h.online(false);
      h.visibility(false);
      expect(h.sockets).toHaveLength(1);
      h.online(true);
      h.visibility(false);
      expect(h.sockets).toHaveLength(2);
      h.dispose();
      expect(h.timers.size).toBe(0);
      h.online(true);
      h.advance(60_000);
      expect(h.sockets).toHaveLength(2);
    } finally { h.restore(); }
  });

  test("pollers share browser listeners and pause with the live socket", async () => {
    const h = transportHarness();
    const attach = spyOn(document, "addEventListener");
    const detach = spyOn(document, "removeEventListener");
    const events: string[] = [];
    const stop = pollWhileActive({
      interval: 500,
      onPause: () => events.push("pause"),
      refresh: async (trigger) => { events.push(trigger); },
    });
    try {
      expect(attach).not.toHaveBeenCalled();
      h.visibility(true);
      h.advance(1_000);
      expect(events).toEqual(["pause"]);
      h.visibility(false);
      await Promise.resolve();
      h.dispose();
      expect(detach).not.toHaveBeenCalled();
      h.advance(500);
      expect(events).toEqual(["pause", "resume", "timer"]);
      stop();
      await Promise.resolve();
      expect(detach).toHaveBeenCalledTimes(1);
      expect(h.timers.size).toBe(0);
    } finally {
      attach.mockRestore();
      detach.mockRestore();
      stop();
      h.restore();
    }
  });

  test("a pending poll coalesces rapid resumes, then stops scheduling when caught up", async () => {
    const h = transportHarness();
    const events: string[] = [];
    let finish!: () => void;
    const stop = pollWhileActive({
      immediate: true,
      interval: () => null,
      refresh: (trigger) => {
        events.push(trigger);
        return new Promise<void>((resolve) => { finish = resolve; });
      },
    });
    try {
      h.dispose();
      h.visibility(true);
      h.visibility(false);
      h.online(false);
      h.online(true);
      expect(events).toEqual(["start"]);
      finish();
      await Promise.resolve();
      expect(events).toEqual(["start", "resume"]);
      finish();
      await Promise.resolve();
      expect(h.timers.size).toBe(0);
    } finally {
      stop();
      h.restore();
    }
  });

  test("ignores callbacks from closed sockets and decodes batches in wire order", async () => {
    const h = transportHarness();
    try {
      const staleMessage = h.sockets[0].onmessage!;
      const staleOpen = h.sockets[0].onopen!;
      h.sockets[0].onerror?.();
      h.advance(1_000);
      staleOpen();
      staleMessage({ data: '{"type":"batchUpdate","updates":[{"serverId":"stale"}]}' });
      expect(h.connections).toEqual([]);
      expect(h.batches).toEqual([]);
      h.sockets[1].open();
      expect(h.sockets[1].binaryType).toBe("arraybuffer");
      h.sockets[1].receive(compressed({ type: "batchUpdate", updates: [{ serverId: "first" }] }));
      h.sockets[1].receive(compressed({ type: "batchUpdate", updates: [{ serverId: "second" }] }));
      await settle();
      expect(h.batches).toEqual([[{ serverId: "first" }], [{ serverId: "second" }]]);
    } finally { h.restore(); }
  });

  test("drops queued decoding after disconnect and reconnects on invalid gzip", async () => {
    const h = transportHarness();
    try {
      h.sockets[0].open();
      h.sockets[0].receive(compressed({ type: "batchUpdate", updates: [{ serverId: "stale" }] }));
      h.visibility(true);
      await settle();
      expect(h.batches).toEqual([]);
      h.visibility(false);
      h.sockets[1].open();
      h.sockets[1].receive(new Uint8Array([1, 2, 3]).buffer);
      await settle();
      expect(h.sockets[1].readyState).toBe(FakeSocket.CLOSED);
      h.advance(1_000);
      expect(h.sockets).toHaveLength(3);
    } finally { h.restore(); }
  });

  test("rejects decompression bombs", async () => {
    const h = transportHarness();
    try {
      h.sockets[0].open();
      h.sockets[0].receive(compressed("x".repeat(2 * 1024 * 1024 + 1)));
      await settle();
      expect(h.sockets[0].readyState).toBe(FakeSocket.CLOSED);
      expect(h.batches).toEqual([]);
    } finally { h.restore(); }
  });

  test("disposing closes the stream and clears its connected state", () => {
    const h = transportHarness();
    try {
      h.sockets[0].open();
      h.sockets[0].receive("pong");
      expect(h.connections).toEqual([true]);
      h.dispose();
      expect(h.connections).toEqual([true, false]);
      expect(h.sockets[0].readyState).toBe(FakeSocket.CLOSED);
      expect(h.timers.size).toBe(0);
    } finally { h.restore(); }
  });

  test("a real socket failure still reports disconnection", () => {
    // 与上面的主动切换相对：真正的断线必须照常上报，否则离线节点永远不会变灰。
    const h = transportHarness();
    try {
      h.sockets[0].open();
      h.sockets[0].receive("pong");
      h.sockets[0].close();
      expect(h.connections).toEqual([true, false]);
    } finally { h.restore(); }
  });

  test("failed replacement expires receipt evidence instead of declaring an outage", () => {
    const h = transportHarness();
    try {
      h.sockets[0].open();
      h.sockets[0].receive("pong");
      h.observation.observe(["node/1"]);
      const node = { id: "node/1", timestamp: 100 };
      h.replace(null);
      expect(h.connections).toEqual([true, false]);
      expect(h.observation.status(node, 180)).toBe("online");
      h.sockets[1].onerror?.();
      h.advance(181_000);
      expect(h.connections).toEqual([true, false]);
      expect(h.observation.status(node, 180)).toBe("pending");

      h.replace(null);
      h.sockets.at(-1)!.open();
      h.sockets.at(-1)!.receive("pong");
      h.observation.observe(["node/1"]);
      expect(h.observation.status({ ...node, timestamp: Date.now() / 1000 }, 180)).toBe("online");
    } finally { h.restore(); }
  });
});
