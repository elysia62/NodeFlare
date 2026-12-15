import { isOnline } from "./format";
import { BOOTSTRAP_POLL_INTERVAL_MS } from "./refresh";
import type { Server } from "./types";

export type NodeStatus = "online" | "offline" | "pending";
export type NodeStatuses = Record<string, NodeStatus>;

// A disconnected browser cannot distinguish a silent node from missed updates.
// HTTP snapshots remain useful briefly, but must not keep nodes online forever.
const SNAPSHOT_MAX_AGE_MS = BOOTSTRAP_POLL_INTERVAL_MS * 2;

export function createNodeObservation() {
  let generation = 0;
  let available = true;
  let suspended = false;
  let resumeUntil = 0;
  let snapshotAt: number | null = null;
  let connectedAt: number | null = null;
  const observed = new Set<string>();
  // Per-node receipts survive a route handoff for the same bounded grace as an
  // HTTP snapshot. They never imply that a closed stream is still connected.
  const receivedAt = new Map<string, number>();

  const invalidateStream = () => {
    generation += 1;
    connectedAt = null;
    observed.clear();
  };

  return {
    setHidden(hidden: boolean, now = Date.now()) {
      if (suspended === hidden) return;
      suspended = hidden;
      if (hidden) invalidateStream();
      resumeUntil = hidden || !available ? 0 : now + 2_000;
    },
    // Allow the first refresh to finish without treating a previous frame as a new receipt.
    keepPrevious(now: number) {
      return available && (suspended || now < resumeUntil);
    },
    failSnapshot() { resumeUntil = 0; },
    setAvailable(next: boolean) {
      if (available === next) return;
      available = next;
      resumeUntil = 0;
      invalidateStream();
    },
    setConnected(connected: boolean, now = Date.now()) {
      if (!connected) invalidateStream();
      else if (available) connectedAt = now;
    },
    beginSnapshot(now = Date.now()) { return { generation, startedAt: now }; },
    acceptSnapshot(request: { generation: number; startedAt: number }) {
      if (!available || suspended || request.generation !== generation) return;
      resumeUntil = 0;
      // Use request time, not completion time: a slow response is not a fresh heartbeat.
      snapshotAt = request.startedAt;
    },
    observe(serverIds: readonly string[], now = Date.now()) {
      if (available && connectedAt !== null) {
        for (const [id, at] of receivedAt) {
          if (now - at > SNAPSHOT_MAX_AGE_MS) receivedAt.delete(id);
        }
        for (const id of serverIds) {
          observed.add(id);
          receivedAt.set(id, now);
        }
      }
    },
    status(server: Pick<Server, "id" | "timestamp">, threshold: number, now = Date.now()): NodeStatus {
      if (!available) return "pending";
      const streamObserved = connectedAt !== null && (
        observed.has(server.id)
        // The last HTTP snapshot is a valid baseline while it is still fresh; it
        // outlives a suspension and is replaced by the next poll after resume.
        || (snapshotAt !== null && snapshotAt >= connectedAt - SNAPSHOT_MAX_AGE_MS)
        || now - connectedAt >= threshold * 1000
      );
      if (streamObserved) return isOnline(server, threshold, now / 1000) ? "online" : "offline";
      const receipt = receivedAt.get(server.id);
      if (receipt !== undefined && (snapshotAt === null || receipt > snapshotAt)
        && now - receipt <= SNAPSHOT_MAX_AGE_MS) {
        return isOnline(server, threshold, receipt / 1000) ? "online" : "offline";
      }
      if (snapshotAt === null || now - snapshotAt > SNAPSHOT_MAX_AGE_MS) return "pending";
      // Without a live stream, only a refreshed snapshot can confirm an outage.
      // Advancing the local clock alone must not turn missed reports into outages.
      return isOnline(server, threshold, snapshotAt / 1000) ? "online" : "offline";
    },
  };
}
