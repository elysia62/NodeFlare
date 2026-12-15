import { describe, expect, test } from "bun:test";
import { createNodeObservation } from "./nodeStatus";

const node = (timestamp: number | null, id = "node-1") => ({ id, timestamp });

describe("dashboard status observation", () => {
  test("a tab resume bridges only the initial refresh, without renewing old observations", () => {
    const observation = createNodeObservation();
    observation.acceptSnapshot(observation.beginSnapshot(100_000));
    observation.setHidden(true, 102_000);
    observation.setHidden(false, 200_000);
    expect(observation.keepPrevious(201_000)).toBe(true);
    expect(observation.status(node(100), 30, 201_000)).toBe("pending");
    expect(observation.keepPrevious(202_000)).toBe(false);
    observation.setHidden(true);
    observation.setHidden(false, 300_000);
    observation.failSnapshot();
    expect(observation.keepPrevious(300_001)).toBe(false);
    observation.setHidden(true);
    observation.setHidden(false, 400_000);
    observation.acceptSnapshot(observation.beginSnapshot(400_001));
    expect(observation.keepPrevious(400_002)).toBe(false);
    expect(observation.status(node(100), 30, 400_002)).toBe("offline");
  });

  test("route handoff preserves only recent receipts for the nodes actually observed", () => {
    const observation = createNodeObservation();
    observation.setConnected(true, 100_000);
    observation.observe(["node-1"], 200_000);
    observation.setConnected(false);
    const stale = observation.beginSnapshot(200_100);
    observation.setConnected(true, 201_000);
    expect(observation.status(node(200), 180, 201_000)).toBe("online");
    expect(observation.status(node(200, "node-2"), 180, 201_000)).toBe("pending");
    observation.setConnected(false);
    observation.acceptSnapshot(stale);
    expect(observation.status(node(200), 180, 231_000)).toBe("pending");
    observation.acceptSnapshot(observation.beginSnapshot(400_000));
    expect(observation.status(node(200), 180, 400_100)).toBe("offline");
  });

  test("resuming after a long hidden interval waits for a new snapshot, not the local clock", () => {
    const observation = createNodeObservation();
    observation.acceptSnapshot(observation.beginSnapshot(100_000));
    observation.setConnected(true, 100_000);
    expect(observation.status(node(100), 30, 110_000)).toBe("online");
    observation.setAvailable(false);
    expect(observation.status(node(100), 30, 200_000)).toBe("pending");
    observation.setAvailable(true);
    observation.setConnected(true, 200_000);
    expect(observation.status(node(100), 30, 200_000)).toBe("pending");
    observation.acceptSnapshot(observation.beginSnapshot(201_000));
    expect(observation.status(node(200), 30, 201_000)).toBe("online");
    expect(observation.status(node(100), 30, 201_000)).toBe("offline");
  });

  test("a short tab switch resumes from the last snapshot instead of flashing pending", () => {
    const observation = createNodeObservation();
    observation.acceptSnapshot(observation.beginSnapshot(100_000));
    observation.setConnected(true, 100_500);
    observation.observe(["node-1"], 100_500);
    expect(observation.status(node(100), 180, 101_000)).toBe("online");

    // Switch away briefly and come back. The socket reconnects, but no report has
    // arrived yet: the still-fresh snapshot keeps the confirmed state, so the card
    // does not fall back to "pending" while the next poll is in flight.
    observation.setAvailable(false);
    observation.setConnected(false);
    observation.setAvailable(true);
    observation.setConnected(true, 104_000);
    expect(observation.status(node(100), 180, 104_100)).toBe("online");
    expect(observation.status(node(103), 180, 104_100)).toBe("online");

    // The confirmed state is not frozen: a node that stops reporting still turns
    // offline once its own threshold passes.
    expect(observation.status(node(100), 180, 285_000)).toBe("offline");
  });

  test("hiding the tab keeps the last confirmed state instead of flashing pending", () => {
    const observation = createNodeObservation();
    observation.acceptSnapshot(observation.beginSnapshot(100_000));
    observation.setConnected(true, 100_500);
    observation.observe(["node-1"], 100_500);
    expect(observation.status(node(100), 180, 101_000)).toBe("online");

    observation.setHidden(true, 102_000);
    observation.setConnected(false);
    // 隐藏期间任意时刻、任意时长，只要快照仍新鲜，状态就保持切走前的 online。
    expect(observation.status(node(100), 180, 105_000)).toBe("online");
    expect(observation.status(node(100), 180, 125_000)).toBe("online");
    // The signal can expire in the background without changing the last rendered frame.
    expect(observation.keepPrevious(131_000)).toBe(true);
    expect(observation.status(node(100), 180, 131_000)).toBe("pending");

    // 切回：WS 重连但尚无上报，快照若仍新鲜则立即恢复，不闪 pending。
    const o2 = createNodeObservation();
    o2.acceptSnapshot(o2.beginSnapshot(200_000));
    o2.setConnected(true, 200_500);
    o2.observe(["node-1"], 200_500);
    o2.setHidden(true, 201_000);
    o2.setHidden(false, 205_000);
    o2.setConnected(true, 205_000);    // 5s 后切回，WS 重连，尚无新快照/上报
    expect(o2.status(node(200), 180, 205_100)).toBe("online");
  });

  test("an absence longer than the snapshot grace period still waits for fresh data", () => {
    const observation = createNodeObservation();
    observation.acceptSnapshot(observation.beginSnapshot(100_000));
    observation.setConnected(true, 100_500);
    observation.observe(["node-1"], 100_500);

    // Come back after the snapshot has aged out: nothing confirms the node yet, so
    // the dashboard must not assert a state from data that is already too old.
    observation.setAvailable(false);
    observation.setConnected(false);
    observation.setAvailable(true);
    observation.setConnected(true, 200_000);
    expect(observation.status(node(100), 180, 200_100)).toBe("pending");

    // A fresh poll re-confirms it: the snapshot decides from its own request time,
    // so a node quiet for longer than the threshold is reported offline.
    observation.acceptSnapshot(observation.beginSnapshot(201_000));
    expect(observation.status(node(200), 180, 201_100)).toBe("online");
    expect(observation.status(node(20), 180, 201_100)).toBe("offline");
  });

  test("late responses from before suspension cannot confirm stale node status", () => {
    const observation = createNodeObservation();
    const oldRequest = observation.beginSnapshot(100_000);
    observation.setAvailable(false);
    observation.setAvailable(true);
    observation.acceptSnapshot(oldRequest);
    expect(observation.status(node(100), 30, 200_000)).toBe("pending");
  });

  test("a failed refresh does not turn every cached node offline", () => {
    const observation = createNodeObservation();
    observation.acceptSnapshot(observation.beginSnapshot(100_000));
    observation.setConnected(true, 100_000);
    observation.setConnected(false);
    expect(observation.status(node(100), 30, 200_000)).toBe("pending");
    expect(observation.status(node(null), 30, 200_000)).toBe("pending");
  });

  test("one node receiving new samples cannot confirm other nodes after reconnect", () => {
    const observation = createNodeObservation();
    observation.setConnected(true, 200_000);
    observation.observe(["node-1"], 200_000);
    expect(observation.status(node(200), 30, 201_000)).toBe("online");
    expect(observation.status(node(100, "node-2"), 30, 201_000)).toBe("pending");
  });

  test("healthy streaming still detects a node that really stops reporting", () => {
    const observation = createNodeObservation();
    observation.setConnected(true, 100_000);
    observation.observe(["node-1"], 100_000);
    expect(observation.status(node(100), 30, 130_000)).toBe("online");
    expect(observation.status(node(100), 30, 131_000)).toBe("offline");
    expect(observation.status(node(131, "node-2"), 30, 131_000)).toBe("online");
  });

  test("a snapshot just before initial WS connection remains a baseline for silent nodes", () => {
    const observation = createNodeObservation();
    observation.acceptSnapshot(observation.beginSnapshot(100_000));
    observation.setConnected(true, 101_000);
    expect(observation.status(node(null), 3600, 140_000)).toBe("offline");
    expect(observation.status(node(100), 30, 131_000)).toBe("offline");
  });

  test("healthy streaming without HTTP eventually confirms silent nodes instead of freezing pending", () => {
    const observation = createNodeObservation();
    observation.setConnected(true, 200_000);
    expect(observation.status(node(100), 30, 229_000)).toBe("pending");
    expect(observation.status(node(100), 30, 230_000)).toBe("offline");
    expect(observation.status(node(null), 30, 230_000)).toBe("offline");
  });

  test("HTTP fallback uses observation time, and expires instead of freezing online", () => {
    const observation = createNodeObservation();
    observation.acceptSnapshot(observation.beginSnapshot(100_000));
    expect(observation.status(node(75), 30, 110_000)).toBe("online");
    observation.acceptSnapshot(observation.beginSnapshot(115_000));
    expect(observation.status(node(75), 30, 115_000)).toBe("offline");
    expect(observation.status(node(114), 30, 115_000)).toBe("online");
    expect(observation.status(node(114), 30, 146_000)).toBe("pending");
  });

  test("a slow HTTP response is not treated as a fresh heartbeat", () => {
    const observation = createNodeObservation();
    observation.acceptSnapshot(observation.beginSnapshot(100_000));
    expect(observation.status(node(100), 30, 140_000)).toBe("pending");
  });

  test("browser network loss invalidates observations without changing telemetry timestamps", () => {
    const observation = createNodeObservation();
    const server = node(100);
    observation.setConnected(true, 100_000);
    observation.observe([server.id], 100_000);
    observation.setAvailable(false);
    observation.acceptSnapshot(observation.beginSnapshot(200_000));
    observation.setConnected(true, 200_000);
    observation.observe([server.id], 200_000);
    expect(observation.status(server, 30, 200_000)).toBe("pending");
    expect(server.timestamp).toBe(100);
  });
});
