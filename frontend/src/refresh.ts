import type { RemoteTask } from "./types";

export const BOOTSTRAP_POLL_INTERVAL_MS = 15_000;
export const BOOTSTRAP_LIVE_SYNC_INTERVAL_MS = 5 * 60_000;
export const LIVE_CARD_REFRESH_INTERVAL_MS = 1_000;
export const REMOTE_TASK_POLL_INTERVAL_MS = 2_000;
export const REMOTE_TASK_POLL_TIMEOUT_MS = 5 * 60_000;

export function canRefresh() {
  return !document.hidden && navigator.onLine !== false;
}

// Every visible node can subscribe without adding another set of DOM listeners.
const activityListeners = new Set<() => void>();

function notifyActivity() {
  for (const listener of activityListeners) listener();
}

export function onPageActivity(listener: () => void) {
  if (!activityListeners.size) {
    document.addEventListener("visibilitychange", notifyActivity);
    window.addEventListener("online", notifyActivity);
    window.addEventListener("offline", notifyActivity);
  }
  activityListeners.add(listener);
  return () => {
    if (activityListeners.delete(listener) && !activityListeners.size) {
      document.removeEventListener("visibilitychange", notifyActivity);
      window.removeEventListener("online", notifyActivity);
      window.removeEventListener("offline", notifyActivity);
    }
  };
}

type PollTrigger = "start" | "timer" | "resume";

export function pollWhileActive(options: {
  interval: number | (() => number | null);
  refresh: (trigger: PollTrigger) => Promise<void>;
  immediate?: boolean;
  onPause?: () => void;
}) {
  let timer: number | undefined;
  let stopped = false;
  let running = false;
  let resumePending = false;

  function schedule() {
    if (stopped || !canRefresh()) return;
    const delay = typeof options.interval === "function" ? options.interval() : options.interval;
    if (delay !== null) timer = window.setTimeout(() => void run("timer"), delay);
  }

  async function run(trigger: PollTrigger) {
    if (stopped || !canRefresh()) return;
    if (running) {
      // An aborted request may still be settling when the tab becomes visible.
      resumePending = true;
      return;
    }
    running = true;
    try {
      await options.refresh(trigger);
    } finally {
      running = false;
      if (resumePending) {
        resumePending = false;
        void run("resume");
      } else schedule();
    }
  }

  const unsubscribe = onPageActivity(() => {
    window.clearTimeout(timer);
    if (canRefresh()) void run("resume");
    else options.onPause?.();
  });
  if (options.immediate) void run("start");
  else schedule();

  return () => {
    stopped = true;
    window.clearTimeout(timer);
    unsubscribe();
  };
}

export function createRefreshQueue(execute: (quiet: boolean) => Promise<void>) {
  let active: Promise<void> | null = null;
  let queued = false;
  let queuedQuiet = true;

  return (quiet = false): Promise<void> => {
    if (active) {
      queued = true;
      queuedQuiet = queuedQuiet && quiet;
      return active;
    }

    queued = false;
    queuedQuiet = true;
    active = Promise.resolve()
      .then(async () => {
        let nextQuiet = quiet;
        while (true) {
          await execute(nextQuiet);
          if (!queued) return;
          nextQuiet = queuedQuiet;
          queued = false;
          queuedQuiet = true;
        }
      })
      .finally(() => {
        active = null;
      });
    return active;
  };
}

export function shouldSyncBootstrap(liveConnected: boolean, elapsedSinceLastSyncMs: number) {
  return !liveConnected || elapsedSinceLastSyncMs >= BOOTSTRAP_LIVE_SYNC_INTERVAL_MS;
}

export function isRemoteTaskActive(status: RemoteTask["status"]) {
  return status === "pending" || status === "sent";
}

export function hasActiveRemoteTasks(tasks: readonly Pick<RemoteTask, "status">[]) {
  return tasks.some((task) => isRemoteTaskActive(task.status));
}
