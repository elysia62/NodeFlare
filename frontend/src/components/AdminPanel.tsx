import {
  ArrowLeft,
  CircleAlert,
  CircleCheck,
  LogOut,
  Moon,
  Sun,
} from "lucide-react";
import { DragEvent, FormEvent, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ADMIN_UNAUTHORIZED_EVENT, api, ApiError } from "../api";
import { ui } from "../locale";
import { adminTabFromPath, adminTabPaths, canonicalAdminPath, type AdminTab } from "../adminRoutes";
import { derivePassword } from "../password";
import { useDatabaseActions } from "./admin/useDatabaseActions";
import { hasActiveRemoteTasks, isRemoteTaskActive, REMOTE_TASK_POLL_INTERVAL_MS, REMOTE_TASK_POLL_TIMEOUT_MS } from "../refresh";
import { type AdminServer, type Config, type LoginSession, type RemoteTask, type ServerInput, type Settings, type Theme, type ThemeSettingsSchema, type ThemeSettingValue, type TotpSetup, type TotpStatus } from "../types";
import { LoginForm } from "./LoginForm";
import { SiteLogo } from "./SiteLogo";
import { LatencyManager } from "./LatencyManager";
import { NotificationSettings } from "./NotificationSettings";
import { useVerification } from "./useVerification";
import { AboutTab } from "./admin/AboutTab";
import { RemoteTab } from "./admin/RemoteTab";
import { ServersTab } from "./admin/ServersTab";
import { InstallDialog } from "./admin/InstallDialog";
import { ServerEditor } from "./admin/ServerEditor";
import { SettingsTabs } from "./admin/SettingsTabs";
import { ThemesTab } from "./admin/ThemesTab";
import {
  adminNavigation,
  adminPages,
  copyText,
  describeLoginDevice,
  settingPatch,
  type AgentInstallInfo,
} from "./admin/shared";

export function AdminPanel({
  config,
  dark,
  onToggleTheme,
  onChanged,
}: {
  config: Config;
  dark: boolean;
  onToggleTheme: () => void;
  onChanged: () => void;
}) {
  const [authenticated, setAuthenticated] = useState(false);
  const [authChecked, setAuthChecked] = useState(false);
  const [busy, setBusy] = useState(false);
  const locale = config.locale;
  const pages = adminPages(locale);
  const navigation = adminNavigation(locale);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [tab, setTab] = useState<AdminTab>(() => adminTabFromPath(window.location.pathname));
  const [servers, setServers] = useState<AdminServer[]>([]);
  const [draggingId, setDraggingId] = useState("");
  const [selectedIds, setSelectedIds] = useState<string[]>([]);
  const [settings, setSettings] = useState<Settings | null>(null);
  const [exchangeRatesExpanded, setExchangeRatesExpanded] = useState(false);
  const [themes, setThemes] = useState<Theme[]>([]);
  const [themeSettingsSchema, setThemeSettingsSchema] = useState<ThemeSettingsSchema | null>(null);
  const [editing, setEditing] = useState<AdminServer | "new" | null>(null);
  const [install, setInstall] = useState<AgentInstallInfo | null>(null);
  const [remoteSelectedIds, setRemoteSelectedIds] = useState<string[]>([]);
  const [remoteQuery, setRemoteQuery] = useState("");
  const [remoteCommand, setRemoteCommand] = useState("");
  const [remoteTasks, setRemoteTasks] = useState<RemoteTask[]>([]);
  const [remotePollingUntil, setRemotePollingUntil] = useState(0);
  const [twoFactorStatus, setTwoFactorStatus] = useState<TotpStatus | null>(null);
  const [twoFactorSetup, setTwoFactorSetup] = useState<TotpSetup | null>(null);
  const [newPasswordConfirmation, setNewPasswordConfirmation] = useState("");
  const [twoFactorSecretCopied, setTwoFactorSecretCopied] = useState(false);
  const [loginSessions, setLoginSessions] = useState<LoginSession[]>([]);
  const [loginSessionsLoaded, setLoginSessionsLoaded] = useState(false);
  const [revokingSessionId, setRevokingSessionId] = useState("");
  const databaseRestoreInputRef = useRef<HTMLInputElement>(null);
  const remoteTasksRef = useRef<RemoteTask[]>([]);
  const remoteTasksRequestRef = useRef(0);
  const remoteTasksActive = useMemo(() => hasActiveRemoteTasks(remoteTasks), [remoteTasks]);
  const remotePayloadReady = Boolean(remoteCommand.trim());
  const verificationDialog = useVerification(authenticated, locale);

  useEffect(() => {
    remoteTasksRef.current = remoteTasks;
  }, [remoteTasks]);

  const {
    database, databaseMigrationUrl, setDatabaseMigrationUrl, databaseMigrationResult,
    restarting, exchangeRates, resetDatabaseState, loadDatabase, reclaimDatabase, migrateDatabase,
    restartAfterDatabaseMigration, refreshExchangeRates, exportDatabaseBackup, restoreDatabaseBackup,
  } = useDatabaseActions({ locale, setBusy, setError, setNotice, sensitiveProof });

  const clearSessionState = useCallback(() => {
    setAuthenticated(false);
    setServers([]);
    setDraggingId("");
    setSelectedIds([]);
    setSettings(null);
    setExchangeRatesExpanded(false);
    setThemes([]);
    setThemeSettingsSchema(null);
    setEditing(null);
    setInstall(null);
    setTwoFactorStatus(null);
    setTwoFactorSetup(null);
    setNewPasswordConfirmation("");
    setTwoFactorSecretCopied(false);
    setLoginSessions([]);
    setLoginSessionsLoaded(false);
    setRevokingSessionId("");
    setRemoteSelectedIds([]);
    setRemoteCommand("");
    setRemoteTasks([]);
    setRemoteQuery("");
    remoteTasksRequestRef.current += 1;
    remoteTasksRef.current = [];
    setRemotePollingUntil(0);
    resetDatabaseState();
  }, [resetDatabaseState]);

  const load = useCallback(async () => {
    setBusy(true);
    setError("");
    try {
      // 先单独探测鉴权，再拉取其余需要登录的数据。未登录时只产生一个 401，
      // 而不是四个并发请求一起失败刷满控制台。
      const twoFactorResult = await api.twoFactorStatus();
      setTwoFactorStatus(twoFactorResult);
      const [serverResult, settingsResult, themesResult] = await Promise.all([
        api.adminServers(),
        api.settings(),
        api.themes(),
      ]);
      setServers(serverResult.servers);
      const serverIds = new Set(serverResult.servers.map((server) => server.id));
      setSelectedIds((current) => current.filter((id) => serverIds.has(id)));
      const remoteServerIds = new Set(serverResult.servers.filter((server) => server.remote_control !== false).map((server) => server.id));
      setRemoteSelectedIds((current) => current.filter((id) => remoteServerIds.has(id)));
      setThemes(themesResult.themes);
      setSettings(settingsResult);
      setAuthenticated(true);
    } catch (reason) {
      if (reason instanceof ApiError && reason.status === 401) {
        setAuthenticated(false);
        setError("");
        return;
      }
      setError(reason instanceof Error ? reason.message : ui(locale, "加载失败", "Failed to load"));
    } finally {
      setAuthChecked(true);
      setBusy(false);
    }
  }, [locale]);

  useEffect(() => { void load(); }, [load]);

  useEffect(() => {
    if (!authChecked) return;
    const syncAdminPath = () => {
      const canonicalPath = canonicalAdminPath(window.location.pathname, authenticated);
      if (window.location.pathname !== canonicalPath) {
        window.history.replaceState(null, "", canonicalPath);
      }
      setTab(adminTabFromPath(canonicalPath));
      setNotice("");
      setError("");
    };
    syncAdminPath();
    const handlePopState = () => syncAdminPath();
    window.addEventListener("popstate", handlePopState);
    return () => window.removeEventListener("popstate", handlePopState);
  }, [authChecked, authenticated]);

  // These loaders are ordinary functions recreated on every render. Route the
  // tab effect through a ref so it always calls the latest version while its
  // dependencies stay [authenticated, tab]; listing them directly would either
  // be a stale-closure bug or refetch the active tab on every render.
  const tabLoaders = useRef({
    themeSettings: () => {},
    database: () => {},
    loginSessions: () => {},
  });
  useEffect(() => {
    tabLoaders.current = {
      themeSettings: loadThemeSettings,
      database: () => { if (!database) void loadDatabase(); },
      loginSessions: loadLoginSessions,
    };
  });

  useEffect(() => {
    if (!authenticated) return;
    if (tab === "themeSettings") void tabLoaders.current.themeSettings();
    if (tab === "data") void tabLoaders.current.database();
    if (tab === "security") void tabLoaders.current.loginSessions();
  }, [authenticated, tab]);

  useEffect(() => {
    const resetAuthentication = () => {
      clearSessionState();
      setAuthChecked(true);
      setError("");
      setNotice("");
    };
    window.addEventListener(ADMIN_UNAUTHORIZED_EVENT, resetAuthentication);
    return () => window.removeEventListener(ADMIN_UNAUTHORIZED_EVENT, resetAuthentication);
  }, [clearSessionState]);

  useEffect(() => {
    if (!notice) return;
    const timer = window.setTimeout(() => setNotice(""), 3200);
    return () => window.clearTimeout(timer);
  }, [notice]);

  useEffect(() => {
    if (!error) return;
    const timer = window.setTimeout(() => setError(""), 6000);
    return () => window.clearTimeout(timer);
  }, [error]);

  useEffect(() => {
    if (!twoFactorSecretCopied) return;
    const timer = window.setTimeout(() => setTwoFactorSecretCopied(false), 1800);
    return () => window.clearTimeout(timer);
  }, [twoFactorSecretCopied]);

  async function handleLoginSubmit(loginUsername: string, loginPassword: string, turnstileToken: string, totpCode: string) {
    const passwordDerived = await derivePassword(loginPassword, config.password_client_salt, locale);
    await api.login(loginUsername.trim(), passwordDerived, turnstileToken, totpCode);
    setAuthenticated(true);
    await load();
  }

  function openEditor(server?: AdminServer) {
    setEditing(server ?? "new");
    setError("");
  }

  async function saveServer(payload: ServerInput) {
    setBusy(true);
    setError("");
    try {
      if (editing === "new") {
        const result = await api.createServer(payload);
        setInstall({ agent_token: result.agent_token, agent_mirror: payload.agent_mirror, agent_remote_control: payload.agent_remote_control });
      } else if (editing) {
        await api.updateServer(editing.id, payload);
      }
      setEditing(null);
      await load();
      onChanged();
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : ui(locale, "保存节点失败", "Failed to save the server"));
    } finally { setBusy(false); }
  }

  async function removeSelected() {
    if (!selectedIds.length || !window.confirm(ui(locale, `确认删除选中的 ${selectedIds.length} 个节点及其全部历史数据？`, `Delete the selected ${selectedIds.length} server(s) and all their history?`))) return;
    setBusy(true);
    try {
      await api.deleteServers(selectedIds);
      setSelectedIds([]);
      await load();
      onChanged();
    } catch (reason) { setError(reason instanceof Error ? reason.message : ui(locale, "批量删除失败", "Batch delete failed")); }
    finally { setBusy(false); }
  }

  async function remove(server: AdminServer) {
    if (busy || !window.confirm(ui(locale, `确认删除“${server.name}”及其全部历史数据？`, `Delete "${server.name}" and all its history?`))) return;
    setBusy(true);
    setError("");
    try {
      await api.deleteServer(server.id);
      setSelectedIds((current) => current.filter((id) => id !== server.id));
      await load();
      onChanged();
    }
    catch (reason) { setError(reason instanceof Error ? reason.message : ui(locale, "删除失败", "Delete failed")); }
    finally { setBusy(false); }
  }

  async function rotateAgentToken(server: AdminServer) {
    if (!window.confirm(ui(locale, `重置“${server.name}”的 Agent 凭证后，所有旧安装命令立即失效，当前 Agent 会断开。需要在节点上执行新安装命令才能恢复上报。确认继续？`, `Reset credentials for "${server.name}"? All old installation commands will stop working and the Agent will disconnect. Run the new installation command on the node to resume reporting.`))) return;
    setBusy(true); setError("");
    try {
      const proof = await sensitiveProof(ui(locale, "重置 Agent 凭证", "Reset Agent credentials"));
      if (!proof) return;
      const { agent_token } = await api.rotateAgentToken(server.id, proof);
      setInstall({ agent_token, agent_mirror: server.agent_mirror, agent_remote_control: server.agent_remote_control });
      await load();
    } catch (reason) { setError(reason instanceof Error ? reason.message : ui(locale, "重置失败", "Reset failed")); }
    finally { setBusy(false); }
  }

  async function showInstallCommand(server: AdminServer) {
    setBusy(true);
    setError("");
    try {
      const { agent_token } = await api.createAgentInstallToken(server.id);
      setInstall({ agent_token, agent_mirror: server.agent_mirror, agent_remote_control: server.agent_remote_control });
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : ui(locale, "生成 Agent 安装命令失败", "Failed to generate the Agent install command"));
    } finally {
      setBusy(false);
    }
  }

  async function copyServerIp(ip: string) {
    try {
      await copyText(ip);
      setNotice(ui(locale, "IP 已复制", "IP copied"));
    } catch {
      setError(ui(locale, "复制失败，请手动选择复制", "Copy failed; please copy it manually"));
    }
  }

  async function move(index: number, offset: number) {
    const target = index + offset;
    if (target < 0 || target >= servers.length) return;
    const next = [...servers];
    [next[index], next[target]] = [next[target], next[index]];
    await persistOrder(next);
  }

  /** Drop a dragged row onto another, moving it to that position. */
  async function dropServer(event: DragEvent<HTMLDivElement>, targetId: string) {
    event.preventDefault();
    const sourceId = draggingId || event.dataTransfer.getData("text/plain");
    setDraggingId("");
    if (!sourceId || sourceId === targetId) return;
    const sourceIndex = servers.findIndex((server) => server.id === sourceId);
    const targetIndex = servers.findIndex((server) => server.id === targetId);
    if (sourceIndex < 0 || targetIndex < 0) return;
    const next = [...servers];
    const [moved] = next.splice(sourceIndex, 1);
    next.splice(targetIndex, 0, moved);
    await persistOrder(next);
  }

  /** Apply a new order optimistically and roll back if the server rejects it. */
  async function persistOrder(next: AdminServer[]) {
    if (busy) return;
    const previous = servers;
    setBusy(true);
    setError("");
    setServers(next);
    try { await api.reorderServers(next.map((server) => server.id)); onChanged(); }
    catch (reason) { setServers(previous); setError(reason instanceof Error ? reason.message : ui(locale, "排序失败", "Failed to reorder")); }
    finally { setBusy(false); }
  }

  async function saveSite(event: FormEvent) {
    event.preventDefault();
    if (!settings) return;
    let payload: Partial<Settings>;
    if (tab === "appearance") {
      payload = {
        site_name: settings.site_name,
        site_description: settings.site_description,
        site_announcement: settings.site_announcement,
        locale: settings.locale,
        logo_url: settings.logo_url,
        offline_threshold_seconds: settings.offline_threshold_seconds,
        history_retention_days: settings.history_retention_days,
      };
    } else if (tab === "themeSettings") {
      payload = {
        default_theme: settings.default_theme,
        background_url: settings.background_url,
        public_dashboard: settings.public_dashboard,
        theme_options: settings.theme_options,
        show_search: settings.show_search,
        show_groups: settings.show_groups,
        show_stats: settings.show_stats,
        show_assets: settings.show_assets,
        show_traffic: settings.show_traffic,
        show_speed: settings.show_speed,
        show_price: settings.show_price,
        show_expiry: settings.show_expiry,
        show_latency: settings.show_latency,
        show_uptime: settings.show_uptime,
      };
    } else if (tab === "security") {
      payload = {
        admin_username: settings.admin_username,
        turnstile_enabled: settings.turnstile_enabled,
        turnstile_login_enabled: settings.turnstile_login_enabled,
        turnstile_site_key: settings.turnstile_site_key,
        turnstile_secret_key: settings.turnstile_secret_key,
      };
    } else {
      return;
    }
    setBusy(true);
    setError("");
    setNotice("");
    try {
      if (tab === "security") {
        if (settings.new_password) {
          if (settings.new_password !== newPasswordConfirmation) throw new Error(ui(locale, "两次输入的新密码不一致", "The two new passwords do not match"));
          payload.new_password_derived = await derivePassword(settings.new_password, config.password_client_salt, locale);
        }
        const proof = await sensitiveProof(ui(locale, "保存设置", "Save settings"));
        if (!proof) return;
        if (proof.totpCode) {
          payload.current_totp_code = proof.totpCode;
        } else {
          payload.current_password_derived = proof.passwordDerived;
        }
      }
      const result = await api.saveSettings(payload);
      setSettings(result);
      setNewPasswordConfirmation("");
      if (tab === "security") await loadLoginSessions();
      setNotice(ui(locale, "设置已保存", "Settings saved"));
      onChanged();
    } catch (reason) { setError(reason instanceof Error ? reason.message : ui(locale, "保存设置失败", "Failed to save settings")); }
    finally { setBusy(false); }
  }

  async function sensitiveProof(action: string) {
    if (!twoFactorStatus) throw new Error(ui(locale, "正在读取两步验证状态，请稍候", "Reading two-factor status, please wait"));
    const entered = await verificationDialog.ask(action, twoFactorStatus.enabled);
    if (entered === null) return null;
    if (twoFactorStatus.enabled) return { totpCode: entered };
    return { passwordDerived: await derivePassword(entered, config.password_client_salt, locale) };
  }

  async function loadThemeSettings() {
    setBusy(true); setError("");
    try { setThemeSettingsSchema(await api.themeSettings()); }
    catch (reason) { setError(reason instanceof Error ? reason.message : ui(locale, "读取主题设置失败", "Failed to load theme settings")); }
    finally { setBusy(false); }
  }

  async function addTheme(
    input: { name: string; url: string },
    file: File | null,
  ): Promise<boolean> {
    setBusy(true); setError(""); setNotice("");
    try {
      if (file) {
        await api.uploadTheme({ name: input.name }, file);
      } else {
        await api.addTheme({ name: input.name, url: input.url });
      }
      await load();
      setNotice(file ? ui(locale, "主题 ZIP 已安装", "Theme ZIP installed") : ui(locale, "最新 Release 主题已安装", "Latest release theme installed"));
      return true;
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : ui(locale, "添加主题失败", "Failed to add the theme"));
      return false;
    } finally { setBusy(false); }
  }

  async function activateTheme(theme: Theme) {
    if (theme.active) return;
    setBusy(true); setError(""); setNotice("");
    try {
      await api.activateTheme(theme.id);
      await load();
      setNotice(ui(locale, `已启用主题：${theme.name}`, `Theme activated: ${theme.name}`));
      onChanged();
    } catch (reason) { setError(reason instanceof Error ? reason.message : ui(locale, "启用主题失败", "Failed to activate the theme")); }
    finally { setBusy(false); }
  }

  async function previewTheme(theme: Theme) {
    if (theme.builtin) return;
    const previewWindow = window.open("", "_blank");
    setBusy(true); setError("");
    try {
      const { preview_url } = await api.previewTheme(theme.id);
      if (previewWindow) {
        previewWindow.opener = null;
        previewWindow.location.replace(preview_url);
      } else {
        window.open(preview_url, "_blank", "noopener,noreferrer");
      }
    } catch (reason) {
      previewWindow?.close();
      setError(reason instanceof Error ? reason.message : ui(locale, "创建主题预览失败", "Failed to create the theme preview"));
    } finally { setBusy(false); }
  }

  async function removeTheme(theme: Theme) {
    if (theme.builtin || !window.confirm(ui(locale, `确认删除主题“${theme.name}”？`, `Delete the theme "${theme.name}"?`))) return;
    setBusy(true); setError(""); setNotice("");
    try {
      await api.deleteTheme(theme.id);
      await load();
      setNotice(ui(locale, "主题已删除", "Theme deleted"));
    } catch (reason) { setError(reason instanceof Error ? reason.message : ui(locale, "删除主题失败", "Failed to delete the theme")); }
    finally { setBusy(false); }
  }

  async function loadLoginSessions() {
    try {
      const result = await api.loginSessions();
      setLoginSessions(result.sessions);
      setLoginSessionsLoaded(true);
    } catch (reason) {
      if (!(reason instanceof ApiError && reason.status === 401)) {
        setError(reason instanceof Error ? reason.message : ui(locale, "读取登录设备失败", "Failed to load signed-in devices"));
      }
    }
  }

  async function revokeLoginSession(session: LoginSession) {
    if (session.current || !window.confirm(ui(locale, `确认让“${describeLoginDevice(session.user_agent, locale)}”下线？`, `Sign out "${describeLoginDevice(session.user_agent, locale)}"?`))) return;
    setRevokingSessionId(session.id); setError(""); setNotice("");
    try {
      await api.revokeLoginSession(session.id);
      setLoginSessions((current) => current.filter((item) => item.id !== session.id));
      setNotice(ui(locale, "设备已踢下线", "Device signed out"));
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : ui(locale, "设备下线失败", "Failed to sign out the device"));
    } finally { setRevokingSessionId(""); }
  }

  async function logout() {
    try { await api.logout(); }
    finally {
      clearSessionState();
    }
  }

  async function setupTwoFactor() {
    setBusy(true); setError(""); setNotice("");
    try {
      const proof = await sensitiveProof(ui(locale, "生成两步验证密钥", "Generate two-factor secret"));
      if (!proof) return;
      const setup = await api.setupTwoFactor(proof);
      setTwoFactorSetup(setup);
      setTwoFactorStatus({ enabled: false, has_secret: true });
      setTwoFactorSecretCopied(false);
      setNotice(ui(locale, "两步验证密钥已生成，请先加入验证器再启用", "Two-factor secret generated; add it to your authenticator before enabling"));
    } catch (reason) { setError(reason instanceof Error ? reason.message : ui(locale, "生成两步验证密钥失败", "Failed to generate the two-factor secret")); }
    finally { setBusy(false); }
  }

  async function enableTwoFactor() {
    setBusy(true); setError(""); setNotice("");
    try {
      const code = await verificationDialog.ask(ui(locale, "启用两步验证", "Enable two-factor authentication"), true);
      if (code === null) return;
      await api.enableTwoFactor(code);
      setTwoFactorStatus({ enabled: true, has_secret: true });
      setTwoFactorSetup(null);
      setTwoFactorSecretCopied(false);
      setNotice(ui(locale, "两步验证已启用", "Two-factor authentication enabled"));
      onChanged();
    } catch (reason) { setError(reason instanceof Error ? reason.message : ui(locale, "启用两步验证失败", "Failed to enable two-factor authentication")); }
    finally { setBusy(false); }
  }

  async function disableTwoFactor() {
    setBusy(true); setError(""); setNotice("");
    try {
      const code = await verificationDialog.ask(ui(locale, "禁用两步验证", "Disable two-factor authentication"), true);
      if (code === null) return;
      await api.disableTwoFactor(code);
      setTwoFactorStatus({ enabled: false, has_secret: true });
      setNotice(ui(locale, "两步验证已禁用", "Two-factor authentication disabled"));
      onChanged();
    } catch (reason) { setError(reason instanceof Error ? reason.message : ui(locale, "禁用两步验证失败", "Failed to disable two-factor authentication")); }
    finally { setBusy(false); }
  }

  async function copyTwoFactorSecret() {
    if (!twoFactorSetup) return;
    try {
      await copyText(twoFactorSetup.secret);
      setTwoFactorSecretCopied(true);
    } catch {
      setError(ui(locale, "复制失败，请手动选择复制", "Copy failed; please copy it manually"));
    }
  }

  const toggleSelected = (id: string) => setSelectedIds((current) => current.includes(id) ? current.filter((value) => value !== id) : [...current, id]);
  const allSelected = servers.length > 0 && selectedIds.length === servers.length;
  const updateSettings = <K extends keyof Settings>(key: K, value: Settings[K]) => setSettings((current) => current ? settingPatch(current, key, value) : current);
  const updateThemeOption = (key: string, value: ThemeSettingValue) => setSettings((current) => current ? {
    ...current,
    theme_options: { ...current.theme_options, [key]: value },
  } : current);
  const selectTab = (next: AdminTab) => {
    const path = adminTabPaths[next];
    if (window.location.pathname !== path) window.history.pushState(null, "", path);
    setTab(next);
    setNotice("");
    setError("");
  };
  const siteLogoUrl = settings ? settings.logo_url : config.logo_url;

  const remoteVisibleServers = useMemo(() => {
    const keyword = remoteQuery.trim().toLowerCase();
    if (!keyword) return servers;
    return servers.filter((server) => `${server.name} ${server.ip_v4} ${server.ip_v6} ${server.last_ip}`.toLowerCase().includes(keyword));
  }, [remoteQuery, servers]);
  const remoteServerById = useMemo(() => new Map(servers.map((server) => [server.id, server])), [servers]);
  const remoteSelectableServers = servers.filter((server) => server.remote_control !== false);
  const remoteAllSelected = remoteSelectableServers.length > 0
    && remoteSelectableServers.every((server) => remoteSelectedIds.includes(server.id));

  const toggleRemoteServer = (serverId: string) => {
    if (remoteServerById.get(serverId)?.remote_control === false) return;
    setRemoteSelectedIds((current) => current.includes(serverId)
      ? current.filter((id) => id !== serverId)
      : [...current, serverId]);
  };

  const refreshRemoteTasks = useCallback(async (quiet = false, includeCompleted = false) => {
    const snapshot = remoteTasksRef.current.filter((task) => includeCompleted || isRemoteTaskActive(task.status));
    if (!snapshot.length) return;
    const requestId = ++remoteTasksRequestRef.current;
    const responses = await Promise.allSettled(snapshot.map((task) => api.remoteTask(task.id)));
    if (requestId !== remoteTasksRequestRef.current) return;

    const updates = new Map<string, RemoteTask>();
    let failed = false;
    responses.forEach((response) => {
      if (response.status === "fulfilled") updates.set(response.value.id, response.value);
      else failed = true;
    });
    setRemoteTasks((current) => current.map((task) => updates.get(task.id) ?? task));
    if (failed && !quiet) setError(ui(locale, "部分执行结果刷新失败", "Some results failed to refresh"));
  }, [locale]);

  const createRemoteTask = async (event: FormEvent) => {
    event.preventDefault();
    if (!remoteSelectedIds.length) {
      setError(ui(locale, "请选择至少一台服务器", "Select at least one server"));
      return;
    }
    if (!remoteCommand.trim()) {
      setError(ui(locale, "请输入命令", "Enter a command"));
      return;
    }
    if (twoFactorStatus === null) {
      setError(ui(locale, "正在读取两步验证状态，请稍候", "Reading two-factor status, please wait"));
      return;
    }
    if (!twoFactorStatus.enabled) {
      setError(ui(locale, "请先在登录与安全中启用 TOTP 两步验证", "Enable TOTP two-factor authentication under Sign-in & security first"));
      return;
    }

    setBusy(true);
    setError("");
    try {
      const code = await verificationDialog.ask(ui(locale, "确认执行远程命令", "Confirm remote command execution"), true);
      if (code === null) return;
      const command = remoteCommand;
      const data = await api.createRemoteTask({
        server_ids: remoteSelectedIds,
        command,
        totp_code: code,
      });
      const requestedAt = Math.floor(Date.now() / 1000);
      const tasks = data.tasks.map(({ server_id, task_id }) => ({
        id: task_id,
        server_id,
        command,
        status: "pending" as const,
        requested_by: "",
        requested_at: requestedAt,
        started_at: null,
        completed_at: null,
        result: "",
        exit_code: null,
      }));
      remoteTasksRequestRef.current += 1;
      remoteTasksRef.current = tasks;
      setRemoteTasks(tasks);
      setRemotePollingUntil(Date.now() + REMOTE_TASK_POLL_TIMEOUT_MS);
      setRemoteCommand("");
      setNotice(ui(locale, "已提交命令，请查看各节点的执行结果", "Command submitted; check each node for results"));
      await refreshRemoteTasks(true, true);
    } catch (err) {
      setError(err instanceof Error && err.name === "TimeoutError"
        ? ui(locale, "下发请求超时，命令可能已提交，请先检查节点，避免重复执行", "Dispatch timed out; the command may have been submitted. Check the nodes before retrying")
        : err instanceof Error ? err.message : ui(locale, "下发命令失败", "Failed to dispatch the command"));
    } finally {
      setBusy(false);
    }
  };

  useEffect(() => {
    if (!authenticated || tab !== "remote" || !remoteTasksActive || !remotePollingUntil) return;
    if (Date.now() >= remotePollingUntil) {
      setRemotePollingUntil(0);
      return;
    }
    let stopped = false;
    let running = false;
    let timer: number | undefined;
    const timeout = window.setTimeout(() => setRemotePollingUntil(0), remotePollingUntil - Date.now());

    const canPoll = () => !document.hidden && navigator.onLine !== false;
    const clearTimer = () => {
      if (timer !== undefined) {
        window.clearTimeout(timer);
        timer = undefined;
      }
    };
    const schedule = () => {
      clearTimer();
      if (!stopped && canPoll()) {
        timer = window.setTimeout(run, REMOTE_TASK_POLL_INTERVAL_MS);
      }
    };
    const run = async () => {
      clearTimer();
      if (stopped || running || !canPoll()) return;
      if (Date.now() >= remotePollingUntil) {
        setRemotePollingUntil(0);
        return;
      }
      running = true;
      try {
        await refreshRemoteTasks(true);
      } finally {
        running = false;
        schedule();
      }
    };
    const resume = () => {
      clearTimer();
      if (!stopped && canPoll()) void run();
    };
    const pause = () => clearTimer();
    const handleVisibility = () => {
      if (document.hidden) pause();
      else resume();
    };

    document.addEventListener("visibilitychange", handleVisibility);
    window.addEventListener("online", resume);
    window.addEventListener("offline", pause);
    schedule();
    return () => {
      stopped = true;
      clearTimer();
      window.clearTimeout(timeout);
      document.removeEventListener("visibilitychange", handleVisibility);
      window.removeEventListener("online", resume);
      window.removeEventListener("offline", pause);
    };
  }, [authenticated, refreshRemoteTasks, remoteTasksActive, remotePollingUntil, tab]);

  if (!authChecked) {
    return <div className={`admin-page ${dark ? "admin-dark" : ""}`} aria-busy="true" />;
  }

  return (
    <div className={`admin-page ${dark ? "admin-dark" : ""}`}>
      {authenticated ? (error ? <div className="admin-toast error" role="alert" aria-live="assertive"><CircleAlert aria-hidden="true" /><span>{error}</span></div>
        : notice ? <div className="admin-toast" role="status" aria-live="polite"><CircleCheck aria-hidden="true" /><span>{notice}</span></div> : null) : null}
      {!authenticated ? <div className="admin-login-stage">
        <button className="admin-login-theme" type="button" onClick={onToggleTheme} title={dark ? ui(locale, "切换浅色主题", "Switch to light theme") : ui(locale, "切换深色主题", "Switch to dark theme")} aria-label={dark ? ui(locale, "切换浅色主题", "Switch to light theme") : ui(locale, "切换深色主题", "Switch to dark theme")}>{dark ? <Sun size={15} /> : <Moon size={15} />}</button>
        <LoginForm
          config={config}
          dark={dark}
          error={error}
          setError={setError}
          onSubmit={handleLoginSubmit}
          className="login-form glass-panel"
          turnstileClassName="login-turnstile"
          errorClassName="login-error"
          submitClassName="primary-btn login-submit"
        >
          <SiteLogo src={siteLogoUrl} alt="" width="48" height="48" />
          <div className="login-copy"><h1>{ui(locale, "管理员登录", "Admin sign in")}</h1><p>{config.site_name}</p></div>
        </LoginForm>
      </div> : <section className="admin-shell" aria-label={ui(locale, "管理面板", "Admin panel")}>
        <a className="skip-link" href="#admin-main">{ui(locale, "跳到主内容", "Skip to main content")}</a>
        <header className="admin-topbar">
          <div className="admin-brand">
            <SiteLogo src={siteLogoUrl} alt="" width="36" height="36" />
            <strong>{config.site_name}</strong>
          </div>
          <div className="admin-topbar-actions">
            <button type="button" onClick={onToggleTheme} title={dark ? ui(locale, "切换浅色主题", "Switch to light theme") : ui(locale, "切换深色主题", "Switch to dark theme")} aria-label={dark ? ui(locale, "切换浅色主题", "Switch to light theme") : ui(locale, "切换深色主题", "Switch to dark theme")}>{dark ? <Sun size={15} /> : <Moon size={15} />}</button>
            <a className="admin-home-link" href="/" target="_blank" rel="noopener noreferrer" title={ui(locale, "主页", "Home")} aria-label={ui(locale, "主页", "Home")}><ArrowLeft size={15} /></a>
            <button type="button" onClick={() => void logout()} title={ui(locale, "退出", "Sign out")} aria-label={ui(locale, "退出", "Sign out")}><LogOut size={15} /></button>
          </div>
        </header>

          <div className="admin-body">
            <aside className="admin-sidebar">
              <nav className="admin-tabs" aria-label={ui(locale, "管理导航", "Admin navigation")}>
                {navigation.map((item) => {
                  const Icon = item.icon;
                  return <a key={item.tab} href={adminTabPaths[item.tab]} className={tab === item.tab ? "active" : ""} aria-current={tab === item.tab ? "page" : undefined} onClick={(event) => {
                    if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
                    event.preventDefault();
                    selectTab(item.tab);
                  }}><Icon size={17} />{item.label}</a>;
                })}
              </nav>
            </aside>
            <main className="admin-content" id="admin-main" tabIndex={-1}>
              <header className="admin-content-header"><h1>{pages[tab].title}</h1><p>{pages[tab].description}</p></header>
              {tab === "servers" ? (
                <ServersTab
                  locale={locale}
                  servers={servers}
                  busy={busy}
                  selectedIds={selectedIds}
                  allSelected={allSelected}
                  draggingId={draggingId}
                  onStartDrag={(event, id) => { setDraggingId(id); event.dataTransfer.effectAllowed = "move"; event.dataTransfer.setData("text/plain", id); }}
                  onEndDrag={() => setDraggingId("")}
                  onDrop={(event, id) => void dropServer(event, id)}
                  onCopyIp={(ip) => void copyServerIp(ip)}
                  onAdd={() => openEditor()}
                  onToggleSelected={toggleSelected}
                  onToggleAll={() => setSelectedIds(allSelected ? [] : servers.map((server) => server.id))}
                  onReload={() => void load()}
                  onBatchSaved={() => { setSelectedIds([]); setNotice(ui(locale, "已更新所选节点", "Selected servers updated")); void load(); }}
                  onRemoveSelected={() => void removeSelected()}
                  onMove={(index, offset) => void move(index, offset)}
                  onInstallCommand={(server) => void showInstallCommand(server)}
                  onRotateToken={(server) => void rotateAgentToken(server)}
                  onEdit={(server) => openEditor(server)}
                  onRemove={(server) => void remove(server)}
                />
              ) : tab === "latency" ? (
                <LatencyManager locale={locale} servers={servers} onError={setError} onNotice={setNotice} />
              ) : tab === "themes" && settings ? (
                <ThemesTab
                  locale={locale}
                  themes={themes}
                  busy={busy}
                  onActivate={(theme) => void activateTheme(theme)}
                  onPreview={(theme) => void previewTheme(theme)}
                  onRemove={(theme) => void removeTheme(theme)}
                  onAdd={addTheme}
                  onError={setError}
                />
              ) : tab === "alerts" && settings ? (
                <NotificationSettings locale={locale} settings={settings} servers={servers} updateSettings={updateSettings}
                  onSaved={(next) => { setSettings(next); onChanged(); }} onError={setError} onNotice={setNotice} />
              ) : settings && (tab === "appearance" || tab === "themeSettings" || tab === "security" || tab === "data") ? (
                <SettingsTabs
                  tab={tab}
                  locale={locale}
                  settings={settings}
                  busy={busy}
                  saveSite={saveSite}
                  migrateDatabase={migrateDatabase}
                  updateSettings={updateSettings}
                  themeSettingsSchema={themeSettingsSchema}
                  updateThemeOption={updateThemeOption}
                  newPasswordConfirmation={newPasswordConfirmation}
                  setNewPasswordConfirmation={setNewPasswordConfirmation}
                  twoFactorStatus={twoFactorStatus}
                  twoFactorSetup={twoFactorSetup}
                  twoFactorSecretCopied={twoFactorSecretCopied}
                  copyTwoFactorSecret={copyTwoFactorSecret}
                  setupTwoFactor={setupTwoFactor}
                  enableTwoFactor={enableTwoFactor}
                  disableTwoFactor={disableTwoFactor}
                  loginSessions={loginSessions}
                  loginSessionsLoaded={loginSessionsLoaded}
                  loadLoginSessions={loadLoginSessions}
                  revokeLoginSession={revokeLoginSession}
                  revokingSessionId={revokingSessionId}
                  database={database}
                  databaseRestoreInputRef={databaseRestoreInputRef}
                  databaseMigrationUrl={databaseMigrationUrl}
                  setDatabaseMigrationUrl={setDatabaseMigrationUrl}
                  databaseMigrationResult={databaseMigrationResult}
                  exportDatabaseBackup={exportDatabaseBackup}
                  restoreDatabaseBackup={restoreDatabaseBackup}
                  reclaimDatabase={reclaimDatabase}
                  restarting={restarting}
                  restartAfterDatabaseMigration={restartAfterDatabaseMigration}
                  exchangeRates={exchangeRates}
                  exchangeRatesExpanded={exchangeRatesExpanded}
                  setExchangeRatesExpanded={setExchangeRatesExpanded}
                  refreshExchangeRates={refreshExchangeRates}
                />
              ) : tab === "remote" ? (
                <RemoteTab
                  locale={locale}
                  servers={servers}
                  busy={busy}
                  selectTab={selectTab}
                  createRemoteTask={createRemoteTask}
                  remoteCommand={remoteCommand}
                  setRemoteCommand={setRemoteCommand}
                  remoteSelectedIds={remoteSelectedIds}
                  setRemoteSelectedIds={setRemoteSelectedIds}
                  remoteAllSelected={remoteAllSelected}
                  remoteQuery={remoteQuery}
                  setRemoteQuery={setRemoteQuery}
                  remoteVisibleServers={remoteVisibleServers}
                  toggleRemoteServer={toggleRemoteServer}
                  remotePayloadReady={remotePayloadReady}
                  remoteTasks={remoteTasks}
                  remoteTasksActive={remoteTasksActive}
                  remotePollingUntil={remotePollingUntil}
                  setRemotePollingUntil={setRemotePollingUntil}
                  refreshRemoteTasks={refreshRemoteTasks}
                  remoteServerById={remoteServerById}
                  twoFactorStatus={twoFactorStatus}
                />
              ) : tab === "about" ? (
                <AboutTab locale={locale} />
              ) : null}
            </main>
          </div>
      </section>}

      {editing && (
        <ServerEditor
          key={editing === "new" ? "new" : editing.id}
          editing={editing}
          locale={locale}
          busy={busy}
          onClose={() => setEditing(null)}
          onSave={saveServer}
        />
      )}

      {install ? <InstallDialog locale={locale} install={install} onClose={() => setInstall(null)} onNotice={setNotice} onError={setError} /> : null}
      {verificationDialog.dialog}
    </div>
  );
}
