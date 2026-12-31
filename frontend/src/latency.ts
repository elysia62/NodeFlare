import { clockLabel } from "./chart";
import { ui, type UiLocale } from "./locale";
import type { LatencySample } from "./types";

type LatencyTone = "good" | "fair" | "warning" | "poor" | "danger" | "empty";

export interface LatencyBar {
  key: string;
  tone: LatencyTone;
  tooltip: string;
}

export interface CarrierSlotKey {
  telecom: string;
  unicom: string;
  mobile: string;
}

export const BAR_COUNT = 20;

export const CARRIER_SLOTS = [
  { key: "telecom" as const, label: "电信", labelEn: "Telecom", color: "#fb7185", aliases: ["电信", "chinatelecom", "telecom", "ctcc", "ct"] },
  { key: "unicom" as const, label: "联通", labelEn: "Unicom", color: "#60a5fa", aliases: ["联通", "chinaunicom", "unicom", "cucc", "cu"] },
  { key: "mobile" as const, label: "移动", labelEn: "Mobile", color: "#34d399", aliases: ["移动", "chinamobile", "mobile", "cmcc", "cm"] },
] as const;

type CarrierSlot = typeof CARRIER_SLOTS[number];

function latencyTone(value: number): LatencyTone {
  if (value <= 60) return "good";
  if (value <= 100) return "fair";
  if (value <= 160) return "warning";
  if (value <= 200) return "poor";
  return "danger";
}

function lossTone(value: number): LatencyTone {
  if (value <= 1) return "good";
  if (value <= 3) return "fair";
  if (value <= 6) return "warning";
  if (value <= 9) return "poor";
  return "danger";
}

export function emptyBars(label: string): LatencyBar[] {
  return Array.from({ length: BAR_COUNT }, (_, index) => ({ key: `empty-${index}`, tone: "empty" as const, tooltip: label }));
}

function normalizeTaskName(name: string): string {
  return name.normalize("NFKC").toLowerCase().replace(/[\s_·、,，/|-]+/g, "");
}

export function groupLatencyByTask(points: readonly LatencySample[]) {
  const groups = new Map<string, LatencySample[]>();
  for (const point of points) {
    const samples = groups.get(point.task_id);
    if (samples) samples.push(point);
    else groups.set(point.task_id, [point]);
  }
  return groups;
}

interface LatencyTaskRef {
  id: string;
  name: string;
}

export function selectCarrierTasks(
  tasks: readonly LatencyTaskRef[],
  configured: CarrierSlotKey,
): Map<CarrierSlot["key"], LatencyTaskRef> {
  const selected = new Map<CarrierSlot["key"], LatencyTaskRef>();
  const used = new Set<string>();
  const names = CARRIER_SLOTS.map((slot) => configured[slot.key].trim());
  const explicit = names.some((name) => name !== "");

  if (explicit) {
    const byName = new Map<string, LatencyTaskRef>();
    for (const task of tasks) {
      const name = task.name.trim();
      if (name && !byName.has(name)) byName.set(name, task);
    }
    CARRIER_SLOTS.forEach((slot, index) => {
      const task = names[index] ? byName.get(names[index]) : undefined;
      if (!task || used.has(task.id)) return;
      selected.set(slot.key, task);
      used.add(task.id);
    });
    return selected;
  }

  const available = tasks.map((task) => ({ task, normalized: normalizeTaskName(task.name) }));
  for (const slot of CARRIER_SLOTS) {
    const match = available.find((candidate) => !used.has(candidate.task.id)
      && slot.aliases.some((alias) => candidate.normalized.includes(alias)));
    if (!match) continue;
    selected.set(slot.key, match.task);
    used.add(match.task.id);
  }
  for (const slot of CARRIER_SLOTS) {
    if (selected.has(slot.key)) continue;
    const match = available.find((candidate) => !used.has(candidate.task.id));
    if (!match) break;
    selected.set(slot.key, match.task);
    used.add(match.task.id);
  }
  return selected;
}

interface LatencyBucket {
  timestamp: number;
  latency: number | null;
  loss: number | null;
}

function validValue(value: number): number | null {
  return Number.isFinite(value) && value >= 0 ? value : null;
}

export function bucketSamples(points: readonly LatencySample[], windowSeconds: number, now = Date.now() / 1000): LatencyBucket[] {
  const samples = points
    .filter((point) => Number.isFinite(point.timestamp) && point.timestamp > 0)
    .map((point) => ({
      timestamp: point.timestamp, latency: validValue(point.latency_ms), loss: validValue(point.packet_loss),
      valid: point.valid_count ?? 1, total: point.sample_count ?? 1,
    }))
    .filter((point) => point.latency !== null || point.loss !== null)
    .sort((left, right) => left.timestamp - right.timestamp);
  if (!samples.length) return [];

  const deltas = samples
    .slice(1)
    .map((sample, index) => sample.timestamp - samples[index].timestamp)
    .filter((delta) => delta > 0 && Number.isFinite(delta))
    .sort((left, right) => left - right);
  const cadence = deltas.length ? deltas[Math.floor((deltas.length - 1) / 4)] : 0;
  const span = Math.max(1, windowSeconds);
  const bucketSize = span / BAR_COUNT;
  const end = Math.max(now, samples[samples.length - 1].timestamp);
  const start = end - span;
  const carryFor = cadence > bucketSize ? cadence * 1.5 : 0;

  const buckets: LatencyBucket[] = [];
  let cursor = 0;
  let carried: LatencyBucket | null = null;
  let carriedAt = -Infinity;
  while (cursor < samples.length && samples[cursor].timestamp < start) {
    carried = { timestamp: 0, latency: samples[cursor].latency, loss: samples[cursor].loss };
    carriedAt = samples[cursor].timestamp;
    cursor += 1;
  }

  for (let index = 0; index < BAR_COUNT; index += 1) {
    const bucketStart = start + bucketSize * index;
    const bucketEnd = bucketStart + bucketSize;
    const inclusive = index === BAR_COUNT - 1;
    let latencySum = 0;
    let latencyCount = 0;
    let lossSum = 0;
    let lossCount = 0;
    while (cursor < samples.length
      && (inclusive ? samples[cursor].timestamp <= bucketEnd : samples[cursor].timestamp < bucketEnd)) {
      const sample = samples[cursor];
      if (sample.latency !== null) { latencySum += sample.latency * sample.valid; latencyCount += sample.valid; }
      if (sample.loss !== null) { lossSum += sample.loss * sample.total; lossCount += sample.total; }
      carriedAt = sample.timestamp;
      cursor += 1;
    }
    if (latencyCount || lossCount) {
      const bucket = {
        timestamp: Math.round(bucketStart),
        latency: latencyCount ? latencySum / latencyCount : null,
        loss: lossCount ? lossSum / lossCount : null,
      };
      carried = bucket;
      buckets.push(bucket);
      continue;
    }
    const bridged = carryFor > 0 && carried !== null && bucketStart - carriedAt <= carryFor;
    buckets.push({
      timestamp: Math.round(bucketStart),
      latency: bridged ? carried!.latency : null,
      loss: bridged ? carried!.loss : null,
    });
  }
  return buckets;
}

export function latencyBars(buckets: readonly LatencyBucket[], prefix: string, locale: UiLocale): LatencyBar[] {
  const missing = ui(locale, "无采样数据", "No samples");
  return buckets.map((bucket, index) => ({
    key: `${prefix}-latency-${bucket.timestamp}-${index}`,
    tone: bucket.latency === null ? "empty" as const : latencyTone(bucket.latency),
    tooltip: `${clockLabel(bucket.timestamp * 1000, locale)}\n${bucket.latency === null ? missing : `${Math.round(bucket.latency)} ms`}`,
  }));
}

export function lossBars(buckets: readonly LatencyBucket[], prefix: string, locale: UiLocale): LatencyBar[] {
  const missing = ui(locale, "无采样数据", "No samples");
  return buckets.map((bucket, index) => ({
    key: `${prefix}-loss-${bucket.timestamp}-${index}`,
    tone: bucket.loss === null ? "empty" as const : lossTone(bucket.loss),
    tooltip: `${clockLabel(bucket.timestamp * 1000, locale)}\n${bucket.loss === null ? missing : `${bucket.loss.toFixed(1)}%`}`,
  }));
}

export function latencyAverages(points: readonly LatencySample[]) {
  let sum = 0, valid = 0, losses = 0, total = 0;
  for (const point of points) {
    if (validValue(point.latency_ms) !== null) {
      const n = point.valid_count ?? 1;
      sum += point.latency_ms * n;
      valid += n;
    }
    if (validValue(point.packet_loss) !== null) {
      const n = point.sample_count ?? 1;
      losses += point.packet_loss * n;
      total += n;
    }
  }
  return { latency: valid ? sum / valid : null, loss: total ? losses / total : null, valid, total };
}

// Only add live readings newer than the stored tail of that task and bucket.
// A snapshot and the live stream can contain the same probe.
export function mergeLatencySamples(history: readonly LatencySample[], live: readonly LatencySample[], interval: number | null, since: number) {
  const buckets = new Map<string, LatencySample>();
  const start = (ts: number) => interval ? Math.floor(ts / interval) * interval : 0;
  const key = (p: LatencySample) => `${p.task_id}:${start(p.timestamp)}`;
  for (const p of history) {
    if ((p.last_timestamp ?? p.timestamp) >= since && p.timestamp > 0) buckets.set(key(p), p);
  }
  for (const p of [...live].sort((a, b) => a.timestamp - b.timestamp)) {
    if (!(p.timestamp >= since && p.timestamp > 0)) continue;
    const id = key(p);
    const prev = buckets.get(id);
    if (prev && p.timestamp <= (prev.last_timestamp ?? prev.timestamp)) continue;
    const stats = latencyAverages(prev ? [prev, p] : [p]);
    buckets.set(id, {
      ...p, timestamp: start(p.timestamp) || p.timestamp, last_timestamp: p.timestamp,
      latency_ms: stats.latency ?? -1, packet_loss: stats.loss ?? -1,
      sample_count: stats.total, valid_count: stats.valid,
    });
  }
  return [...buckets.values()].sort((a, b) => a.timestamp - b.timestamp);
}

export function latencyDistribution(samples: readonly LatencySample[]) {
  const values = samples.map((p) => p.latency_ms).filter((v) => validValue(v) !== null);
  if (!values.length) return null;
  let changes = 0;
  for (let i = 1; i < values.length; i++) changes += Math.abs(values[i] - values[i - 1]);
  values.sort((a, b) => a - b);
  return {
    min: values[0], max: values[values.length - 1],
    p50: values[Math.ceil(values.length * 0.5) - 1], p99: values[Math.ceil(values.length * 0.99) - 1],
    jitter: values.length > 1 ? changes / (values.length - 1) : null,
  };
}
