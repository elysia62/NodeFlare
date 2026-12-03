import { createContext, useCallback, useContext, useEffect, useMemo, useReducer, useRef, useState, type ReactNode } from "react";
import { api, setApiLocale, ApiError } from "./api";
import { demoConfig, demoExchangeRates, demoServers } from "./demo";
import {
  applyBatch,
  createLivePlayback,
  mergeServerLive,
  pruneLiveMetrics,
  type LiveMetrics,
  type LiveMetricsMap,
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
  blur: boolean;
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
  const livePlayback = useRef(createLivePlayback());
  const nodeObservation = useRef(createNodeObservation());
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
  const serversRef = useRef<Server[]>([]);
  const cardCacheRef = useRef(new Map<string, {
    server: Server;
    live: LiveMetrics | undefined;
    result: Server;
  }>());
  const liveServersRef = useRef<Server[]>([]);
  const localeRef = useRef(config.locale);
  const reloadQueueRef = useRef<ReturnType<typeof createRefreshQueue> | null>(null);

  localeRef.current = config.locale;

  const dark = appearance ? appearance === "dark" : config.default_theme === "system" ? systemDark : config.default_theme === "dark";
  const background = resolveBackground(config.background_url, dark);
  const blur = themeToggle(config, "enableBlur");
  const carrierLatency = config.show_latency && themeToggle(config, "showCarrierLatency", false);
  const isolatedTheme = config.active_theme_id !== 'builtin-nodeflare-glass'
    || window.location.pathname.startsWith('/__theme-preview/');
  useFavicon(configReady ? config.logo_url : undefined);

  if (!reloadQueueRef.current) {
    reloadQueueRef.current = createRefreshQueue(async (quiet) => {
      if (!quiet) setLoading(true);
      if (demoMode) {
        setConfig(demoViewConfig);
        setConfigReady(true);
        setServers(demoServers);
        setExchangeRates(demoExchangeRates);
        setError("");
        setLoading(false);
        return;
      }
      try {
        const observationRequest = nodeObservation.current.beginSnapshot();
        const result = await api.bootstrap();
        // Set before any later request so server errors come back translated.
        setApiLocale(result.config.locale);
        setConfig(result.config);
        setConfigReady(true);
        serversRef.current = result.servers;
        setServers(result.servers);
        setExchangeRates(result.exchange_rates);
        setAccess(result.access);
        nodeObservation.current.acceptSnapshot(observationRequest);
        refreshObservation();
        if (result.access !== "ok") {
          setLiveMetrics({});
        }
        setError("");
      } catch (reason) {
        const status = reason instanceof ApiError ? reason.status : 0;
        if (status === 401 || status === 403) {
          setAccess(status === 401 ? "login" : "turnstile");
          serversRef.current = [];
          setServers([]);
          setLiveMetrics({});
          setError(status === 403 && reason instanceof Error ? reason.message : "");
        } else {
          setError(reason instanceof Error ? reason.message : ui(localeRef.current, "无法加载节点状态", "Unable to load server status"));
        }
      } finally {
        setLoading(false);
      }
    });
  }

  const reload = useCallback((quiet = false): Promise<void> => {
    return reloadQueueRef.current!(quiet);
  }, []);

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
    serversRef.current = servers;
    setLiveMetrics((current) => pruneLiveMetrics(current, servers));
  }, [servers]);

  useEffect(() => {
    if (access !== "ok" || demoMode) return;
    let stopped = false;
    let timer: number | undefined;
    let lastSyncAt = Date.now();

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
      const now = Date.now();
      if (shouldSyncBootstrap(liveConnectedRef.current || isolatedTheme, now - lastSyncAt)) {
        await reload(true);
        lastSyncAt = Date.now();
      }
      schedule();
    };
    const refreshNow = () => {
      clearTimer();
      if (stopped || !canRefresh()) return;
      void reload(true).finally(() => {
        if (stopped) return;
        lastSyncAt = Date.now();
        schedule();
      });
    };
    const handleVisibility = () => {
      if (document.hidden) clearTimer();
      else refreshNow();
    };
    const handleOffline = () => clearTimer();

    document.addEventListener("visibilitychange", handleVisibility);
    window.addEventListener("online", refreshNow);
    window.addEventListener("offline", handleOffline);
    schedule();
    return () => {
      stopped = true;
      clearTimer();
      document.removeEventListener("visibilitychange", handleVisibility);
      window.removeEventListener("online", refreshNow);
      window.removeEventListener("offline", handleOffline);
    };
  }, [access, reload, isolatedTheme]);

  useEffect(() => {
    let timer: number | undefined;
    const tick = () => {
      setClockNow(Date.now());
      const batch = livePlayback.current.take(serversRef.current);
      if (!batch.length) return;
      setLiveMetrics((current) => applyBatch(current, batch, serversRef.current));
      nodeObservation.current.observe(batch.flatMap((update) => update.serverId ? [update.serverId] : []));
      refreshObservation();
    };
    const sync = () => {
      window.clearInterval(timer);
      timer = undefined;
      // available 只反映网络可达性，不再混入页面可见性：标签页隐藏不代表节点
      // 掉线，卡片应保持切走前的状态，由快照新鲜度决定切回后是否直接恢复。
      nodeObservation.current.setAvailable(navigator.onLine !== false);
      refreshObservation();
      if (document.hidden || navigator.onLine === false) {
        livePlayback.current.clear();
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
  }, []);

  useEffect(() => {
    // The theme bridge owns its public sockets; the host only refreshes access/config.
    if (!configReady || access !== "ok" || demoMode || isolatedTheme) return;
    let active = true;
    const playback = livePlayback.current;
    const disconnect = connectLive({ serverId: selectedId }, {
      onServerUpdated: () => { void reload(true); },
      onBatch: (updates) => {
        playback.enqueue(updates, serversRef.current);
      },
      onConnectedChange: (connected) => {
        liveConnectedRef.current = connected;
        setLiveConnected(connected);
        nodeObservation.current.setConnected(connected);
        refreshObservation();
        if (!connected) {
          playback.clear();
        }
        if (active && !connected && !document.hidden && navigator.onLine !== false) {
          void reload(true);
        }
      },
    });
    return () => {
      active = false;
      playback.clear();
      disconnect();
    };
  }, [access, configReady, reload, selectedId, isolatedTheme]);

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
  const previousSelectedRef = useRef<string | null>(routeServerId());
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
    const cache = cardCacheRef.current;
    const next = servers.map((server) => {
      const live = liveMetrics[server.id];
      const cached = cache.get(server.id);
      if (cached && cached.server === server && cached.live === live) {
        return cached.result;
      }
      const merged = mergeServerLive(server, live);
      cache.set(server.id, { server, live, result: merged });
      return merged;
    });
    if (cache.size > next.length) {
      const ids = new Set(next.map((server) => server.id));
      for (const id of cache.keys()) {
        if (!ids.has(id)) cache.delete(id);
      }
    }
    const previous = liveServersRef.current;
    const stable = previous.length === next.length
      && next.every((server, index) => server === previous[index]);
    liveServersRef.current = stable ? previous : next;
    return liveServersRef.current;
  }, [liveMetrics, servers]);

  const nodeStatuses = useMemo(() => {
    const next: NodeStatuses = {};
    for (const server of liveServers) {
      // 每个节点用后端算好的窗口（站点下限与 3 个上报周期的较大者），
      // 而不是站点级的单一阈值：上报间隔长的节点不会被误判离线。
      const threshold = server.offline_after_seconds ?? config.offline_threshold_seconds;
      next[server.id] = demoMode
        ? isOnline(server, threshold, clockNow / 1000) ? "online" : "offline"
        : nodeObservation.current.status(server, threshold, clockNow);
    }
    const previous = nodeStatusesRef.current;
    if (Object.keys(previous).length === liveServers.length
      && liveServers.every((server) => previous[server.id] === next[server.id])) return previous;
    nodeStatusesRef.current = next;
    // Observation mutates behind a ref; its revision intentionally invalidates this cache.
    return next;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [clockNow, config.offline_threshold_seconds, liveServers, observationVersion]);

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
    blur,
    background,
    carrierLatency,
    toggleTheme,
    selectedId,
    openServer,
    goHome,
    reload: () => reload(),
    login,
    verify,
  }), [access, background, blur, carrierLatency, config, configReady, dark, error, exchangeRates, goHome, liveConnected, liveMetrics, liveServers, loading, login, nodeStatuses, openServer, reload, selectedId, toggleTheme, verify]);

  return <AppContext.Provider value={value}>{children}</AppContext.Provider>;
}
