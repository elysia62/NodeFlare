import { useEffect, useMemo, useRef, useState } from "react";
import { api, ApiError } from "../api";
import { liveLatencySamples } from "../live";
import { pollWhileActive } from "../refresh";
import {
  groupLatencyByTask,
  latencyAverages,
  mergeLatencySamples,
  bucketSamples,
  CARRIER_SLOTS,
  emptyBars,
  latencyBars,
  lossBars,
  selectCarrierTasks,
  type CarrierSlotKey,
  type LatencyBar,
} from "../latency";
import { ui, type UiLocale } from "../locale";
import type { LatencySample, LiveLatencyResult, Server } from "../types";

interface LatencyStats {
  latencyDisplay: string;
  lossDisplay: string;
  latencyBars: LatencyBar[];
  lossBars: LatencyBar[];
}

export interface CarrierLatencyRow extends LatencyStats {
  id: string;
  label: string;
  name: string;
  color: string;
}

interface NodeLatencyStats extends LatencyStats {
  carriers: CarrierLatencyRow[];
}

type History = Pick<Awaited<ReturnType<typeof api.latencyHistory>>, "points" | "bucket_seconds">;
const cache = new Map<string, { at: number; signature: string; history: History }>();
const requests = new Map<string, Promise<History>>();
const CACHE_TTL = 120_000;
const REFRESH_INTERVAL = 120_000;
const WINDOW_HOURS = 1;

function fetchHistory(id: string, signature: string) {
  const key = `${id}:${signature}`;
  let request = requests.get(key);
  if (!request) {
    request = api.latencyHistory(id, WINDOW_HOURS, undefined, 60).finally(() => requests.delete(key));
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

export function useNodeLatency(
  server: Server,
  enabled: boolean,
  locale: UiLocale,
  carrierSelection: CarrierSlotKey | null = null,
  liveResults?: LiveLatencyResult[],
  liveConnected = false,
): NodeLatencyStats {
  const [fetched, setFetched] = useState<History>({ points: [], bucket_seconds: 1 });
  const [loading, setLoading] = useState(enabled);

  const wasLiveConnectedRef = useRef(liveConnected);
  const needsReconnectRefreshRef = useRef(false);
  const taskSignature = JSON.stringify(server.latency.map((point) => [point.task_id, point.name, point.task_type, point.target, point.port]));
  const hasCarrierSelection = carrierSelection !== null;
  const carrierTelecom = carrierSelection?.telecom ?? "";
  const carrierUnicom = carrierSelection?.unicom ?? "";
  const carrierMobile = carrierSelection?.mobile ?? "";

  useEffect(() => {
    // Reset history when the node/task list changes, not on each live sample.
    setFetched({ points: [], bucket_seconds: 1 });
  }, [server.id, taskSignature]);

  useEffect(() => {
    const wasConnected = wasLiveConnectedRef.current;
    wasLiveConnectedRef.current = liveConnected;
    if (wasConnected && !liveConnected) {
      needsReconnectRefreshRef.current = true;
    }
    if (!enabled) { setLoading(false); return; }
    let stopped = false;
    let loaded = false;
    let retryAt = 0;
    const stop = pollWhileActive({
      immediate: true,
      interval: () => {
        if (liveConnected && loaded) return null;
        return retryAt ? Math.min(Math.max(0, retryAt - Date.now()), 2_147_483_647) : REFRESH_INTERVAL;
      },
      refresh: async (trigger) => {
        if (retryAt > Date.now()) return;
        const force = trigger === "timer" || !!retryAt || (liveConnected && needsReconnectRefreshRef.current);
        if (liveConnected) needsReconnectRefreshRef.current = false;
        retryAt = 0;
        const hit = cache.get(server.id);
        if (!force && hit?.signature === taskSignature && Date.now() - hit.at < CACHE_TTL) {
          setFetched(hit.history);
          setLoading(false);
          loaded = true;
          return;
        }
        if (!hit) setLoading(true);
        try {
          const history = await fetchHistory(server.id, taskSignature);
          if (stopped) return;
          const now = Date.now();
          pruneCache(now);
          cache.set(server.id, { at: now, signature: taskSignature, history });
          setFetched(history);
          loaded = true;
        } catch (reason) {
          loaded = false;
          if (reason instanceof ApiError && reason.status === 429) {
            retryAt = Date.now() + (reason.retryAfterMs ?? 1_000) + Math.floor(Math.random() * 250);
          }
        } finally {
          if (!stopped) setLoading(false);
        }
      },
    });
    return () => {
      stopped = true;
      stop();
    };
  }, [enabled, liveConnected, server.id, taskSignature]);

  const points = useMemo(() => {
    const cutoff = Date.now() / 1000 - WINDOW_HOURS * 3600;
    return mergeLatencySamples(fetched.points, [
      ...server.latency, ...liveLatencySamples(server.latency, liveResults),
    ], fetched.bucket_seconds, cutoff);
  }, [server.latency, fetched, liveResults]);
  return useMemo<NodeLatencyStats>(() => {
    const windowSeconds = WINDOW_HOURS * 3600;
    const placeholder = loading ? ui(locale, "加载中", "Loading") : ui(locale, "无采样数据", "No samples");

    function summarize(samples: LatencySample[], key: string, missing = "-"): LatencyStats {
      const buckets = bucketSamples(samples, windowSeconds);
      const { latency, loss } = latencyAverages(samples);
      return {
        latencyDisplay: latency === null ? missing : `${Math.round(latency)} ms`,
        lossDisplay: loss === null ? missing : `${loss.toFixed(1)}%`,
        latencyBars: buckets.length ? latencyBars(buckets, key, locale) : emptyBars(placeholder),
        lossBars: buckets.length ? lossBars(buckets, key, locale) : emptyBars(placeholder),
      };
    }

    const carriers: CarrierLatencyRow[] = [];
    if (hasCarrierSelection) {
      const byTask = groupLatencyByTask(points);
      const available = Array.from(byTask, ([id, samples]) => ({ id, name: samples[0].name }));
      const selected = selectCarrierTasks(available, {
        telecom: carrierTelecom,
        unicom: carrierUnicom,
        mobile: carrierMobile,
      });
      for (const slot of CARRIER_SLOTS) {
        const task = selected.get(slot.key);
        const samples = task ? byTask.get(task.id) ?? [] : [];
        const label = ui(locale, slot.label, slot.labelEn);
        carriers.push({
          id: slot.key, label, name: task?.name || label, color: slot.color,
          ...summarize(samples, task?.id ?? slot.key),
        });
      }
    }

    return { ...summarize(points, "all", loading ? placeholder : "-"), carriers };
  }, [carrierMobile, carrierTelecom, carrierUnicom, hasCarrierSelection, loading, locale, points]);
}
