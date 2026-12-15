import { createContext, useCallback, useContext, useEffect, useMemo, useReducer, useRef, useState, type ReactNode } from "react";
import { api, setApiLocale, ApiError } from "./api";
import { demoConfig, demoExchangeRates, demoServers } from "./demo";
import {
  applyBatch,
  createLivePlayback,
  indexServers,
  mergeServerLive,
  pruneLiveMetrics,
  type LiveMetrics,
  type LiveMetricsMap,
  type ServerIndex,
} from "./live";
import { isOnline } from "./format";
import { createNodeObservation, type NodeStatuses } from "./nodeStatus";
import { ui } from "./locale";
import { useFavicon, useStoredAppearance, useSystemDark } from "./hooks/useBrowserAppearance";
import { resolveBackground, themeToggle } from "./theme";
import {
  BOOTSTRAP_POLL_INTERVAL_MS,
  createRefreshQueue,
  LIVE_CARD_REFRESH_INTERVAL_MS,
  shouldSyncBootstrap,
} from "./refresh";
import { connectLive } from "./transport";
import type { Config, ExchangeRates, Server } from "./types";
import { derivePassword } from "./password";

const search = new URLSearchParams(window.location.search);
export const demoMode = import.meta.env.DEV && search.has("demo");
const demoViewConfig: Config = demoMode && search.has("carrier")
  ? { ...demoConfig, theme_options: { ...demoConfig.theme_options, showCarrierLatency: true } }
  : demoConfig;
const defaultConfig: Config = { ...demoViewConfig, site_description: "", site_name: "" };

type Access = "ok" | "login" | "turnstile";

interface AppState {
  config: Config;
  configReady: boolean;
  servers: Server[];
  liveMetrics: LiveMetricsMap;
  liveConnected: boolean;
  nodeStatuses: NodeStatuses;
  exchangeRates: ExchangeRates | null;
  loading: boolean;
  error: string;
  setError: (message: string) => void;
  access: Access;
  dark: boolean;
  background: string;
  carrierLatency: boolean;
  toggleTheme: () => void;
  selectedId: string | null;
  openServer: (server: Server) => void;
  goHome: () => void;
  reload: () => Promise<void>;
  login: (username: string, password: string, turnstileToken: string, totpCode: string) => Promise<void>;
  verify: (token: string) => Promise<void>;
}

const AppContext = createContext<AppState | null>(null);

export function useApp(): AppState {
  const state = useContext(AppContext);
  if (!state) throw new Error("useApp must be used within AppProvider");
  return state;
}

function routeServerId() {
  const match = window.location.pathname.match(/^\/instance\/([^/]+)\/?$/);
  if (!match) return null;
  try { return decodeURIComponent(match[1]); } catch { return null; }
}

export function AppProvider({ children }: { children: ReactNode }) {
  const [config, setConfig] = useState(defaultConfig);
  const [configReady, setConfigReady] = useState(demoMode);
  const [servers, setServers] = useState<Server[]>([]);
  const [liveMetrics, setLiveMetrics] = useState<LiveMetricsMap>({});
  const [liveConnected, setLiveConnected] = useState(false);
  const [livePlayback] = useState(createLivePlayback);
  const [nodeObservation] = useState(createNodeObservation);
  const [observationVersion, refreshObservation] = useReducer((version: number) => version + 1, 0);
  const nodeStatusesRef = useRef<NodeStatuses>({});
  const [clockNow, setClockNow] = useState(() => Date.now());
  const [exchangeRates, setExchangeRates] = useState<ExchangeRates | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [access, setAccess] = useState<Access>("ok");
  const [selectedId, setSelectedId] = useState<string | null>(routeServerId);
  const [appearance, setAppearance] = useStoredAppearance("nodeflare-theme");
  const systemDark = useSystemDark();
  const liveConnectedRef = useRef(false);
  const bootstrapRequest = useRef<AbortController | null>(null);
  const lastSnapshotAt = useRef(0);
  const serverIndex = useRef<ServerIndex>(new Map());
  const [cardCache] = useState(() => new Map<string, {
    server: Server;
    live: LiveMetrics | undefined;
    result: Server;
  }>());
  const liveServersRef = useRef<Server[]>([]);
  const localeRef = useRef(config.locale);
  useEffect(() => {
    localeRef.current = config.locale;
  }, [config.locale]);

  const dark = appearance ? appearance === "dark" : config.default_theme === "system" ? systemDark : config.default_theme === "dark";
  const background = resolveBackground(config.background_url, dark);
  const blur = themeToggle(config, "enableBlur");
  const carrierLatency = config.show_latency && themeToggle(config, "showCarrierLatency", false);
  const isolatedTheme = config.active_theme_id !== "builtin-nodeflare-glass"
    || /^\/__theme-preview\/[a-f0-9]+\/?$/.test(window.location.pathname);
  useFavicon(configReady ? config.logo_url : undefined);

  const [reload] = useState(() => createRefreshQueue(async (quiet) => {
    if (quiet && document.hidden) return;
    if (!quiet) setLoading(true);
    if (demoMode) {
      setConfig(demoViewConfig);
      serverIndex.current = indexServers(demoServers);
      setServers(demoServers);
      setExchangeRates(demoExchangeRates);
      setError("");
      setLoading(false);
      return;
    }
    const controller = new AbortController();
    bootstrapRequest.current = controller;
    try {
      const observationRequest = nodeObservation.beginSnapshot();
      const result = await api.bootstrap(controller.signal);
      if (controller.signal.aborted) return;
      // Set before any later request so server errors come back translated.
      setApiLocale(result.config.locale);
      setConfig(result.config);
      setConfigReady(true);
      // WebSocket callbacks can run before React commits the snapshot.
      const index = indexServers(result.servers);
      serverIndex.current = index;
      setServers(result.servers);
      setExchangeRates(result.exchange_rates);
      setAccess(result.access);
      nodeObservation.acceptSnapshot(observationRequest);
      lastSnapshotAt.current = Date.now();
      refreshObservation();
      setLiveMetrics((current) => result.access === "ok" ? pruneLiveMetrics(current, index) : {});
      setError("");
    } catch (reason) {
      if (controller.signal.aborted) return;
      lastSnapshotAt.current = 0;
      nodeObservation.failSnapshot();
      refreshObservation();
      const status = reason instanceof ApiError ? reason.status : 0;
      if (status === 401 || status === 403) {
        setAccess(status === 401 ? "login" : "turnstile");
        serverIndex.current = indexServers([]);
        setServers([]);
        setLiveMetrics({});
        setError(status === 403 && reason instanceof Error ? reason.message : "");
      } else {
        setError(reason instanceof Error ? reason.message : ui(localeRef.current, "无法加载节点状态", "Unable to load server status"));
      }
    } finally {
      bootstrapRequest.current = null;
      setLoading(false);
    }
  }));

  const login = useCallback(async (username: string, password: string, turnstileToken: string, totpCode: string) => {
    const derived = await derivePassword(password, config.password_client_salt, config.locale);
    await api.login(username.trim(), derived, turnstileToken, totpCode);
    setAccess("ok");
    await reload();
  }, [config.password_client_salt, config.locale, reload]);

  const verify = useCallback(async (token: string) => {
    await api.verifyTurnstile(token);
    setAccess("ok");
    await reload();
  }, [reload]);

  useEffect(() => { void reload(); }, [reload]);

  useEffect(() => {
    if (access !== "ok" || demoMode) return;
    let stopped = false;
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
      if (!stopped && canRefresh()) {
        timer = window.setTimeout(run, BOOTSTRAP_POLL_INTERVAL_MS);
      }
    };
    const run = async () => {
      clearTimer();
      if (stopped || !canRefresh()) return;
      if (shouldSyncBootstrap(liveConnectedRef.current || isolatedTheme, Date.now() - lastSnapshotAt.current)) {
        await reload(true);
      }
      schedule();
    };
    const refreshNow = () => {
      clearTimer();
      if (stopped || !canRefresh()) return;
      void reload(true).finally(schedule);
    };
    const pause = () => {
      clearTimer();
      bootstrapRequest.current?.abort();
    };
    const handleVisibility = () => document.hidden ? pause() : refreshNow();

    document.addEventListener("visibilitychange", handleVisibility);
    window.addEventListener("online", refreshNow);
    window.addEventListener("offline", pause);
    schedule();
    return () => {
      stopped = true;
      clearTimer();
      document.removeEventListener("visibilitychange", handleVisibility);
      window.removeEventListener("online", refreshNow);
      window.removeEventListener("offline", pause);
    };
  }, [access, reload, isolatedTheme]);

  useEffect(() => {
    if (isolatedTheme || demoMode || access !== "ok") return;
    let timer: number | undefined;
    const tick = () => {
      setClockNow(Date.now());
      const index = serverIndex.current;
      const batch = livePlayback.take(index);
      if (!batch.length) return;
      setLiveMetrics((current) => applyBatch(current, batch, index));
      nodeObservation.observe(batch.flatMap((update) => update.serverId ? [update.serverId] : []));
      refreshObservation();
    };
    const sync = () => {
      window.clearInterval(timer);
      timer = undefined;
      // 切到后台时保留上一帧，只有浏览器断网才立即失去在线依据。
      nodeObservation.setAvailable(navigator.onLine !== false);
      nodeObservation.setHidden(document.hidden);
      refreshObservation();
      if (document.hidden || navigator.onLine === false) {
        livePlayback.clear();
        return;
      }
      tick();
      timer = window.setInterval(tick, LIVE_CARD_REFRESH_INTERVAL_MS);
    };
    sync();
    document.addEventListener("visibilitychange", sync);
    window.addEventListener("online", sync);
    window.addEventListener("offline", sync);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", sync);
      window.removeEventListener("online", sync);
      window.removeEventListener("offline", sync);
    };
  }, [access, isolatedTheme, livePlayback, nodeObservation]);

  useEffect(() => {
    // The theme bridge owns its public sockets; the host only refreshes access/config.
    if (!configReady || access !== "ok" || demoMode || isolatedTheme) return;
    let active = true;
    const disconnect = connectLive({ serverId: selectedId }, {
      onServerUpdated: () => { void reload(true); },
      onBatch: (updates) => {
        livePlayback.enqueue(updates, serverIndex.current);
      },
      onConnectedChange: (connected) => {
        liveConnectedRef.current = connected;
        setLiveConnected(connected);
        nodeObservation.setConnected(connected);
        refreshObservation();
        if (!connected) {
          livePlayback.clear();
        }
        if (active && !connected && !document.hidden && navigator.onLine !== false) {
          void reload(true);
        }
      },
    });
    return () => {
      active = false;
      livePlayback.clear();
      disconnect();
    };
  }, [access, configReady, reload, selectedId, isolatedTheme, livePlayback, nodeObservation]);

  useEffect(() => {
    document.documentElement.classList.toggle("dark", dark);
    document.documentElement.style.colorScheme = dark ? "dark" : "light";
    document.documentElement.dataset.blur = blur ? "on" : "off";
    document.documentElement.lang = config.locale;
  }, [blur, config.locale, dark]);

  useEffect(() => {
    const onPop = () => setSelectedId(routeServerId());
    window.addEventListener("popstate", onPop);
    return () => window.removeEventListener("popstate", onPop);
  }, []);

  // 从详情页回到看板时补一次快照。详情页的 WS 只订阅单节点，
  // 看板快照可能已超过 30s 宽限期；不补的话所有卡片会闪"待刷新"。
  // 统一放在 selectedId 变化处，goHome()、浏览器后退、直接改 URL 都能覆盖。
  const previousSelectedRef = useRef(selectedId);
  useEffect(() => {
    const wasDetail = previousSelectedRef.current !== null;
    previousSelectedRef.current = selectedId;
    if (wasDetail && selectedId === null && access === "ok" && !demoMode) {
      void reload(true);
    }
  }, [access, reload, selectedId]);

  // Merge live metrics into servers with identity preservation: a server's object
  // only changes when its own data changes, and the array itself
  // stays referentially stable on quiet ticks. Status is kept separately so a
  // browser reconnection never rewrites the agent's timestamp or metric data.
  const liveServers = useMemo(() => {
    const next = servers.map((server) => {
      const live = liveMetrics[server.id];
      const cached = cardCache.get(server.id);
      if (cached && cached.server === server && cached.live === live) {
        return cached.result;
      }
      const merged = mergeServerLive(server, live);
      cardCache.set(server.id, { server, live, result: merged });
      return merged;
    });
    if (cardCache.size > next.length) {
      const ids = new Set(next.map((server) => server.id));
      for (const id of cardCache.keys()) {
        if (!ids.has(id)) cardCache.delete(id);
      }
    }
    const previous = liveServersRef.current;
    const stable = previous.length === next.length
      && next.every((server, index) => server === previous[index]);
    liveServersRef.current = stable ? previous : next;
    return liveServersRef.current;
  }, [cardCache, liveMetrics, servers]);

  const nodeStatuses = useMemo(() => {
    const next: NodeStatuses = {};
    const previous = nodeStatusesRef.current;
    const restoring = nodeObservation.keepPrevious(clockNow);
    for (const server of liveServers) {
      // 每个节点用后端算好的窗口（站点下限与 3 个上报周期的较大者），
      // 而不是站点级的单一阈值：上报间隔长的节点不会被误判离线。
      const threshold = server.offline_after_seconds ?? config.offline_threshold_seconds;
      next[server.id] = demoMode
        ? isOnline(server, threshold, clockNow / 1000) ? "online" : "offline"
        : nodeObservation.status(server, threshold, clockNow);
      if (restoring && next[server.id] === "pending" && previous[server.id]) {
        next[server.id] = previous[server.id];
      }
    }
    if (Object.keys(previous).length === liveServers.length
      && liveServers.every((server) => previous[server.id] === next[server.id])) return previous;
    nodeStatusesRef.current = next;
    // The observer keeps its own state. Its revision invalidates this cache.
    return next;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [clockNow, config.offline_threshold_seconds, liveServers, nodeObservation, observationVersion]);

  useEffect(() => {
    if (!configReady) return;
    const selected = liveServers.find((server) => server.id === selectedId);
    document.title = selected ? `${selected.name} · ${config.site_name}` : config.site_name;
  }, [config.site_name, configReady, liveServers, selectedId]);

  const goHome = useCallback(() => {
    window.history.pushState({}, "", demoMode ? "/?demo=1" : "/");
    setSelectedId(null);
    window.scrollTo({ top: 0, behavior: "auto" });
  }, []);

  const openServer = useCallback((server: Server) => {
    window.history.pushState({}, "", `/instance/${encodeURIComponent(server.id)}${demoMode ? "?demo=1" : ""}`);
    setSelectedId(server.id);
    window.scrollTo({ top: 0, behavior: "auto" });
  }, []);

  const toggleTheme = useCallback(() => {
    setAppearance((current) => {
      const resolved = current ?? (dark ? "dark" : "light");
      const next = resolved === "dark" ? "light" : "dark";
      return next;
    });
  }, [dark, setAppearance]);

  const value = useMemo<AppState>(() => ({
    config,
    configReady,
    servers: liveServers,
    liveMetrics,
    liveConnected,
    nodeStatuses,
    exchangeRates,
    loading,
    error,
    setError,
    access,
    dark,
    background,
    carrierLatency,
    toggleTheme,
    selectedId,
    openServer,
    goHome,
    reload,
    login,
    verify,
  }), [access, background, carrierLatency, config, configReady, dark, error, exchangeRates, goHome, liveConnected, liveMetrics, liveServers, loading, login, nodeStatuses, openServer, reload, selectedId, toggleTheme, verify]);

  return <AppContext.Provider value={value}>{children}</AppContext.Provider>;
}
