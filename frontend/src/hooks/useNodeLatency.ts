import { useEffect, useMemo, useRef, useState } from "react";
import { api, ApiError } from "../api";
import { liveLatencySamples } from "../live";
import {
  averageOf,
  bucketSamples,
  CARRIER_SLOTS,
  emptyBars,
  latencyBars,
  lossBars,
  selectCarrierTasks,
  type CarrierSlotKey,
  type LatencyBar,
  type LatencyTaskRef,
} from "../latency";
import { ui, type UiLocale } from "../locale";
import type { LatencySample, LiveLatencyResult, Server } from "../types";

export type { LatencyBar } from "../latency";

export interface CarrierLatencyRow {
  id: string;
  label: string;
  name: string;
  color: string;
  latencyDisplay: string;
  lossDisplay: string;
  latencyBars: LatencyBar[];
  lossBars: LatencyBar[];
}

interface NodeLatencyStats {
  latencyDisplay: string;
  lossDisplay: string;
  latencyBars: LatencyBar[];
  lossBars: LatencyBar[];
  carriers: CarrierLatencyRow[];
}

const cache = new Map<string, { at: number; signature: string; points: LatencySample[] }>();
const requests = new Map<string, Promise<{ points: LatencySample[] }>>();
const CACHE_TTL = 120_000;
const REFRESH_INTERVAL = 120_000;
const WINDOW_HOURS = 1;

function fetchHistory(id: string, signature: string) {
  const key = `${id}:${signature}`;
  let request = requests.get(key);
  if (!request) {
    request = api.latencyHistory(id, WINDOW_HOURS).finally(() => requests.delete(key));
    requests.set(key, request);
  }
  return request;
}

// Stale entries are never reused (load only reads a hit while it is fresher than
// CACHE_TTL), so dropping expired ones keeps the shared map bounded and stops
// deleted servers from lingering for the lifetime of the page.
function pruneCache(now: number) {
  for (const [key, entry] of cache) {
    if (now - entry.at >= CACHE_TTL) cache.delete(key);
  }
}

function mergePoints(...sources: LatencySample[][]): LatencySample[] {
  const points = new Map<string, LatencySample>();
  for (const source of sources) {
    for (const point of source) {
      if (!Number.isFinite(point.timestamp) || point.timestamp <= 0) continue;
      points.set(`${point.task_id}:${point.timestamp}`, point);
    }
  }
  return Array.from(points.values()).sort((left, right) => left.timestamp - right.timestamp);
}

function taskRefs(points: readonly LatencySample[]): LatencyTaskRef[] {
  const tasks = new Map<string, LatencyTaskRef>();
  for (const point of points) {
    if (!point.task_id || tasks.has(point.task_id)) continue;
    tasks.set(point.task_id, { id: point.task_id, name: point.name ?? "" });
  }
  return Array.from(tasks.values());
}

export function useNodeLatency(
  server: Server,
  enabled: boolean,
  locale: UiLocale,
  carrierSelection: CarrierSlotKey | null = null,
  liveResults?: LiveLatencyResult[],
  liveConnected = false,
): NodeLatencyStats {
  const [fetched, setFetched] = useState<LatencySample[]>(server.latency);
  const [loading, setLoading] = useState(enabled);

  const latencySnapshot = useRef(server.latency);
  const wasLiveConnectedRef = useRef(liveConnected);
  const needsReconnectRefreshRef = useRef(false);
  const taskSignature = JSON.stringify(server.latency.map((point) => [point.task_id, point.name, point.task_type, point.target, point.port]));
  const hasCarrierSelection = carrierSelection !== null;
  const carrierTelecom = carrierSelection?.telecom ?? "";
  const carrierUnicom = carrierSelection?.unicom ?? "";
  const carrierMobile = carrierSelection?.mobile ?? "";

  useEffect(() => {
    latencySnapshot.current = server.latency;
  }, [server.latency]);

  useEffect(() => {
    // Reset history when the node/task list changes, not on each live sample.
    setFetched(latencySnapshot.current);
  }, [server.id, taskSignature]);

  useEffect(() => {
    const wasConnected = wasLiveConnectedRef.current;
    wasLiveConnectedRef.current = liveConnected;
    if (wasConnected && !liveConnected) {
      needsReconnectRefreshRef.current = true;
    }
    if (!enabled) { setLoading(false); return; }
    let stopped = false;
    let running = false;
    let loaded = false;
    let retryAt = 0;
    let timer: number | undefined;

    const canRefresh = () => !document.hidden && navigator.onLine !== false;
    const clearTimer = () => {
      if (timer !== undefined) {
        window.clearTimeout(timer);
        timer = undefined;
      }
    };
    const schedule = () => {
      clearTimer();
      if (!stopped && canRefresh() && (!liveConnected || !loaded)) {
        const delay = retryAt ? Math.max(0, retryAt - Date.now()) : REFRESH_INTERVAL;
        timer = window.setTimeout(() => void load(true), Math.min(delay, 2_147_483_647));
      }
    };
    const load = async (force: boolean) => {
      clearTimer();
      if (stopped || running || !canRefresh()) return;
      if (retryAt > Date.now()) { schedule(); return; }
      retryAt = 0;
      running = true;
      try {
        const hit = cache.get(server.id);
        if (!force && hit?.signature === taskSignature && Date.now() - hit.at < CACHE_TTL) {
          setFetched(hit.points);
          setLoading(false);
          loaded = true;
          return;
        }
        if (!hit) setLoading(true);
        const result = await fetchHistory(server.id, taskSignature);
        loaded = true;
        if (!stopped) {
          const now = Date.now();
          pruneCache(now);
          cache.set(server.id, { at: now, signature: taskSignature, points: result.points });
          setFetched(result.points);
        }
      } catch (reason) {
        if (reason instanceof ApiError && reason.status === 429) {
          loaded = false;
          retryAt = Date.now() + (reason.retryAfterMs ?? 1_000) + Math.floor(Math.random() * 250);
        }
      } finally {
        running = false;
        if (!stopped) setLoading(false);
        schedule();
      }
    };
    const resume = () => {
      clearTimer();
      if (!stopped && canRefresh() && !running) {
        const force = liveConnected && needsReconnectRefreshRef.current;
        if (force) needsReconnectRefreshRef.current = false;
        void load(force);
      }
    };
    const pause = () => clearTimer();
    const handleVisibility = () => {
      if (document.hidden) pause();
      else resume();
    };

    document.addEventListener("visibilitychange", handleVisibility);
    window.addEventListener("online", resume);
    window.addEventListener("offline", pause);
    if (canRefresh()) {
      const force = liveConnected && needsReconnectRefreshRef.current;
      if (force) needsReconnectRefreshRef.current = false;
      void load(force);
    }
    return () => {
      stopped = true;
      clearTimer();
      document.removeEventListener("visibilitychange", handleVisibility);
      window.removeEventListener("online", resume);
      window.removeEventListener("offline", pause);
    };
  }, [enabled, liveConnected, server.id, taskSignature]);

  const points = useMemo(() => {
    const cutoff = Date.now() / 1000 - WINDOW_HOURS * 3600;
    return mergePoints(fetched, server.latency, liveLatencySamples(server.latency, liveResults))
      .filter((point) => point.timestamp >= cutoff);
  }, [server.latency, fetched, liveResults]);
  return useMemo<NodeLatencyStats>(() => {
    const windowSeconds = WINDOW_HOURS * 3600;
    const placeholder = loading ? ui(locale, "加载中", "Loading") : ui(locale, "无采样数据", "No samples");

    const byTask = new Map<string, LatencySample[]>();
    for (const point of points) {
      const samples = byTask.get(point.task_id) ?? [];
      samples.push(point);
      byTask.set(point.task_id, samples);
    }
    // Failed probes still carry measured loss. Do not remove an entire task
    // merely because none of its probes produced a successful latency.
    const buckets = bucketSamples(points, windowSeconds);
    const averageLatency = averageOf(points.map((point) => point.latency_ms));
    const averageLoss = averageOf(points.map((point) => point.packet_loss));

    const carriers: CarrierLatencyRow[] = [];
    if (hasCarrierSelection) {
      const available = taskRefs(points);
      const selected = selectCarrierTasks(available, {
        telecom: carrierTelecom,
        unicom: carrierUnicom,
        mobile: carrierMobile,
      });
      for (const slot of CARRIER_SLOTS) {
        const task = selected.get(slot.key);
        const samples = task ? byTask.get(task.id) ?? [] : [];
        const taskBuckets = bucketSamples(samples, windowSeconds);
        const latency = averageOf(samples.map((sample) => sample.latency_ms));
        const loss = averageOf(samples.map((sample) => sample.packet_loss));
        carriers.push({
          id: slot.key,
          label: ui(locale, slot.label, slot.labelEn),
          name: task?.name || ui(locale, slot.label, slot.labelEn),
          color: slot.color,
          latencyDisplay: latency === null ? "-" : `${Math.round(latency)} ms`,
          lossDisplay: loss === null ? "-" : `${loss.toFixed(1)}%`,
          latencyBars: taskBuckets.length ? latencyBars(taskBuckets, task?.id ?? slot.key, locale) : emptyBars(placeholder),
          lossBars: taskBuckets.length ? lossBars(taskBuckets, task?.id ?? slot.key, locale) : emptyBars(placeholder),
        });
      }
    }

    return {
      latencyDisplay: averageLatency === null ? (loading ? placeholder : "-") : `${Math.round(averageLatency)} ms`,
      lossDisplay: averageLoss === null ? (loading ? placeholder : "-") : `${averageLoss.toFixed(1)}%`,
      latencyBars: buckets.length ? latencyBars(buckets, "all", locale) : emptyBars(placeholder),
      lossBars: buckets.length ? lossBars(buckets, "all", locale) : emptyBars(placeholder),
      carriers,
    };
  }, [carrierMobile, carrierTelecom, carrierUnicom, hasCarrierSelection, loading, locale, points]);
}
