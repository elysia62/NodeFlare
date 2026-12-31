import { Bell, CheckCircle2, RotateCw, Save, Send, Trash2 } from "lucide-react";
import { type FormEvent, useEffect, useMemo, useRef, useState } from "react";
import { api } from "../api";
import { ui, type UiLocale } from "../locale";
import { NOTIFICATION_CHANNELS, notificationDraft, notificationUpdates, webhookDraft, webhookReady, type NotificationChannel, type NotificationDraft, type SavedNotificationChannels, type WebhookDraft } from "../notifications";
import type { AdminServer, Settings, WebhookPreset, WebhookSettingsView } from "../types";
import { WEBHOOK_PRESETS, WEBHOOK_PREVIEW_VALUES, renderWebhookBody } from "../webhook";
import { AlertRuleManager } from "./AlertRuleManager";
import { PasswordInput } from "./PasswordInput";
import { Select } from "./admin/Select";
import { Toggle } from "./admin/controls";
import { trafficTimezones } from "./admin/shared";

const emptySaved: SavedNotificationChannels = { telegram: null, webhooks: [] };

function channelName(channel: NotificationChannel, locale: UiLocale): string {
  if (channel === "telegram") return "Telegram";
  return channel === "custom" ? ui(locale, "自定义 Webhook", "Custom Webhook") : WEBHOOK_PRESETS[channel].name;
}

export function NotificationSettings({ locale, settings, servers, updateSettings, onSaved, onError, onNotice }: {
  locale: UiLocale;
  settings: Settings;
  servers: AdminServer[];
  updateSettings: <K extends keyof Settings>(key: K, value: Settings[K]) => void;
  onSaved: (settings: Settings) => void;
  onError: (message: string) => void;
  onNotice: (message: string) => void;
}) {
  const [log, setLog] = useState<Awaited<ReturnType<typeof api.notificationLog>> | null>(null);
  const [fetchingLog, setFetchingLog] = useState(false);
  const maintenance = settings.maintenance_window;
  async function refreshLog() {
    setFetchingLog(true);
    try { setLog(await api.notificationLog()); }
    catch (e) { onError(e instanceof Error ? e.message : ui(locale, "加载失败", "Load failed")); }
    finally { setFetchingLog(false); }
  }
  const [saved, setSaved] = useState<SavedNotificationChannels | null>(null);
  const [draft, setDraft] = useState(() => notificationDraft(emptySaved, false));
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [reload, setReload] = useState(0);
  const notificationEnabledRef = useRef(settings.notification_enabled);
  useEffect(() => {
    notificationEnabledRef.current = settings.notification_enabled;
  }, [settings.notification_enabled]);
  useEffect(() => {
    let active = true;
    setLoading(true);
    setSaved(null);
    Promise.all([api.telegramSettings(), api.webhookSettings()]).then(([telegram, webhook]) => {
      if (!active) return;
      const result = { telegram: telegram.telegram, webhooks: webhook.webhooks };
      setSaved(result);
      setDraft(notificationDraft(result, notificationEnabledRef.current));
    }).catch((reason) => {
      if (active) onError(reason instanceof Error ? reason.message : ui(locale, "读取通知配置失败", "Failed to load notification settings"));
    }).finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [locale, onError, reload]);

  function updateTelegram<K extends keyof NotificationDraft["telegram"]>(key: K, value: NotificationDraft["telegram"][K]) {
    setDraft((current) => ({ ...current, telegram: { ...current.telegram, [key]: value } }));
  }
  function updateWebhook(preset: WebhookPreset, changes: Partial<WebhookDraft>) {
    setDraft((current) => ({ ...current, webhooks: { ...current.webhooks, [preset]: { ...current.webhooks[preset], ...changes } } }));
  }

  const { telegram, webhooks, channels } = draft;
  const ready = channels.every((channel) => channel === "telegram"
    ? Boolean(telegram.bot_token.trim() && telegram.chat_id.trim() && telegram.template.trim())
    : webhookReady(webhooks[channel], saved?.webhooks.find((item) => item.preset === channel)));
  const locked = loading || busy || !saved;

  async function save(event: FormEvent) {
    event.preventDefault();
    if (locked || !ready || !saved) return;
    setBusy(true); onError(""); onNotice("");
    try {
      const input = notificationUpdates(draft, saved);
      const writes: Array<{ name: string; run: () => Promise<void> }> = [];
      if (input.telegram) {
        const value = input.telegram;
        writes.push({ name: "Telegram", run: async () => {
          await api.saveTelegramSettings(value);
          const { telegram } = await api.telegramSettings();
          setSaved((current) => current && { ...current, telegram });
          setDraft((current) => ({ ...current, telegram: notificationDraft({ ...emptySaved, telegram }, false).telegram }));
        } });
      }
      for (const value of input.webhooks) {
        writes.push({ name: channelName(value.preset, locale), run: async () => {
          const webhook = await api.saveWebhookSettings(value);
          setSaved((current) => current && { ...current, webhooks: [...current.webhooks.filter((item) => item.preset !== value.preset), webhook] });
          setDraft((current) => ({ ...current, webhooks: { ...current.webhooks, [value.preset]: webhookDraft(value.preset, webhook) } }));
        } });
      }
      const results = await Promise.allSettled(writes.map((write) => write.run()));
      const failures = results.flatMap((result, index) => result.status === "rejected"
        ? [`${writes[index].name}: ${result.reason instanceof Error ? result.reason.message : ui(locale, "保存失败", "Save failed")}`] : []);
      if (failures.length) throw new Error(`${ui(locale, "通知设置未全部保存，请重试。", "Notification settings were not fully saved; retry.")} ${failures.join("；")}`);
      const result = await api.saveSettings({
        notification_enabled: channels.length > 0,
        notification_timezone: settings.notification_timezone,
        login_notifications: settings.login_notifications,
        renewal_notifications: settings.renewal_notifications,
        expiry_digest: settings.expiry_digest,
        maintenance_window: maintenance,
        offline_alert_minutes: settings.offline_alert_minutes,
        expiry_alert_days: settings.expiry_alert_days,
        traffic_alert_percentage: settings.traffic_alert_percentage,
      });
      onSaved(result);
      onNotice(ui(locale, "通知设置已保存", "Notification settings saved"));
    } catch (reason) {
      onError(reason instanceof Error ? reason.message : ui(locale, "保存通知设置失败", "Failed to save notification settings"));
    } finally { setBusy(false); }
  }

  async function perform(action: () => Promise<void>, notice: string) {
    if (locked) return;
    setBusy(true); onError(""); onNotice("");
    try { await action(); onNotice(notice); }
    catch (reason) { onError(reason instanceof Error ? reason.message : ui(locale, "通知操作失败", "Notification operation failed")); }
    finally { setBusy(false); }
  }

  async function clearWebhook(preset: WebhookPreset) {
    await api.clearWebhookSettings(preset);
    setSaved((current) => current && { ...current, webhooks: current.webhooks.filter((item) => item.preset !== preset) });
    setDraft((current) => ({ ...current, channels: current.channels.filter((channel) => channel !== preset), webhooks: { ...current.webhooks, [preset]: webhookDraft(preset) } }));
  }

  return <>
    <form className="settings-form notification-form" onSubmit={(event) => void save(event)}>
      <div className="section-title"><Bell size={15} />{ui(locale, "通知", "Notifications")}</div>
      {loading ? <p className="settings-hint" role="status">{ui(locale, "正在读取通知配置…", "Loading notification settings…")}</p> : !saved ? <button type="button" className="secondary-btn" onClick={() => setReload((value) => value + 1)}><RotateCw size={15} />{ui(locale, "重新读取通知配置", "Reload notification settings")}</button> : null}
      <fieldset className="notification-form-fields" disabled={locked}>
        <div className="notification-channel-row">
          <Select multiple label={ui(locale, "启用通知渠道", "Enabled notification channels")}
            value={channels} onChange={(value) => setDraft((current) => ({ ...current, channels: value as NotificationChannel[] }))}
            placeholder={ui(locale, "未启用通知渠道", "No notification channels enabled")} disabled={locked}
            options={NOTIFICATION_CHANNELS.map((channel) => ({
              value: channel, label: channelName(channel, locale),
              description: (channel === "telegram" ? saved?.telegram : saved?.webhooks.some((item) => item.preset === channel))
                ? ui(locale, "已配置", "Configured") : ui(locale, "未配置", "Not configured"),
            }))} />
          <Select label={ui(locale, "通知时区", "Notification timezone")}
            value={settings.notification_timezone} disabled={locked}
            onChange={(value) => updateSettings("notification_timezone", value)}
            options={trafficTimezones(locale, settings.notification_timezone)} />
        </div>
        <div className="form-grid three">
          <label><span>{ui(locale, "离线告警延迟（分钟）", "Offline alert delay (min)")}</span><input type="number" required min="2" max="1440" value={settings.offline_alert_minutes} onChange={(event) => updateSettings("offline_alert_minutes", Number(event.target.value))} /></label>
          <label><span>{ui(locale, "到期提醒（天）", "Expiry reminder (days)")}</span><input type="number" required min="0" max="365" value={settings.expiry_alert_days} onChange={(event) => updateSettings("expiry_alert_days", Number(event.target.value))} /></label>
          <label><span>{ui(locale, "流量提醒起始阈值（%）", "Traffic alert threshold (%)")}</span><input type="number" required min="50" max="100" value={settings.traffic_alert_percentage} onChange={(event) => updateSettings("traffic_alert_percentage", Number(event.target.value))} /></label>
        </div>
        <p className="settings-hint">{ui(locale, "流量达到起始阈值后，每增加 5 个百分点生成一次事件，最多提醒到 100%。", "After the threshold is reached, an event is created for every additional 5 percentage points, up to 100%.")}</p>

        <div className="form-grid three">
          <Toggle label={ui(locale,"管理员登录提醒","Admin sign-in alerts")} checked={settings.login_notifications}
            onChange={(v) => updateSettings("login_notifications", v)} />
          <Toggle label={ui(locale,"每日到期汇总（09:00）","Daily expiry digest (09:00)")} checked={settings.expiry_digest}
            onChange={(v) => updateSettings("expiry_digest", v)} />
          <Toggle label={ui(locale,"自动续期成功提醒","Successful renewal notifications")} checked={settings.renewal_notifications}
            onChange={(v) => updateSettings("renewal_notifications", v)} />
        </div>
        <p className="settings-hint">{ui(locale, "开启自动续费且计费周期大于 0 天的节点不发送到期提醒，也不列入每日汇总。自动续费只在面板中顺延到期时间。", "Expiry reminders and daily digests exclude servers with automatic renewal and a positive billing cycle. Renewal only extends the date in this panel.")}</p>
        <div className="form-grid three">
          <Select multiple label={ui(locale,"维护静默节点","Muted servers")} value={maintenance.server_ids} disabled={locked}
            placeholder={ui(locale,"未设置","None")} options={servers.map((s) => ({value: s.id, label: s.name}))}
            onChange={(server_ids) => updateSettings("maintenance_window", server_ids.length ? { ...maintenance, server_ids } : { start: 0, end: 0, server_ids })} />
          {maintenance.server_ids.length > 0 && (["start", "end"] as const).map((key) => {
            const date = new Date(maintenance[key] * 1000);
            const value = maintenance[key] ? new Date(date.getTime() - date.getTimezoneOffset() * 60_000).toISOString().slice(0, 16) : "";
            return <label key={key}><span>{key === "start" ? ui(locale,"开始（本地时间）","Start (local)") : ui(locale,"结束（本地时间）","End (local)")}</span>
              <input type="datetime-local" required value={value}
                onChange={(e) => updateSettings("maintenance_window", { ...maintenance, [key]: Date.parse(e.target.value) / 1000 || 0 })} />
            </label>;
          })}
        </div>
        {channels.includes("telegram") ? <section className="notification-settings" data-channel="telegram" aria-labelledby="telegram-settings-title">
          <header className="notification-settings-header"><h3 id="telegram-settings-title">Telegram</h3><span className={`notification-state ${saved?.telegram ? "configured" : ""}`}>{saved?.telegram ? <CheckCircle2 size={13} /> : null}{saved?.telegram ? ui(locale, "已配置", "Configured") : ui(locale, "未配置", "Not configured")}</span></header>
          <div className="notification-fields">
            <label className="notification-token-field"><span>Bot Token</span><PasswordInput locale={locale} required maxLength={512} autoComplete="off" value={telegram.bot_token} onChange={(event) => updateTelegram("bot_token", event.target.value)} placeholder="123456789:AA..." /></label>
            <label><span>Chat ID</span><PasswordInput locale={locale} required maxLength={128} autoComplete="off" value={telegram.chat_id} onChange={(event) => updateTelegram("chat_id", event.target.value)} placeholder="-1001234567890" /></label>
            <label><span>{ui(locale, "话题 ID（可选）", "Topic ID (optional)")}</span><input type="number" min="1" value={telegram.message_thread_id ?? ""} onChange={(event) => updateTelegram("message_thread_id", event.target.value ? Number(event.target.value) : null)} /></label>
          </div>
          <label className="notification-template"><span>{ui(locale, "消息模板", "Message template")}</span><textarea required rows={5} maxLength={4000} value={telegram.template} onChange={(event) => updateTelegram("template", event.target.value)} /></label>
          <div className="notification-actions"><button type="button" className="secondary-btn" disabled={!saved?.telegram} onClick={() => void perform(api.testTelegram, ui(locale, "Telegram 测试消息已发送", "Telegram test message sent"))}><Send size={15} />{ui(locale, "测试 Telegram", "Test Telegram")}</button></div>
        </section> : null}

        {NOTIFICATION_CHANNELS.filter((channel): channel is WebhookPreset => channel !== "telegram" && channels.includes(channel)).map((preset) =>
          <WebhookFields key={preset} locale={locale} value={webhooks[preset]} saved={saved?.webhooks.find((item) => item.preset === preset)}
            onChange={(changes) => updateWebhook(preset, changes)}
            onTest={() => void perform(() => api.testWebhook(preset), ui(locale, `${channelName(preset, locale)} 测试消息已发送`, `${channelName(preset, locale)} test message sent`))}
            onClear={() => void perform(() => clearWebhook(preset), ui(locale, `${channelName(preset, locale)} 配置已清除`, `${channelName(preset, locale)} settings cleared`))} />)}
      </fieldset>
      <div className="form-actions"><button className="primary-btn" disabled={locked || !ready}><Save size={15} />{ui(locale, "保存设置", "Save settings")}</button></div>
    </form>
    <section className="admin-section notification-rules">
      <header className="section-head"><h3>{ui(locale, "通知投递记录", "Delivery history")}</h3>
        <button type="button" className="secondary-btn compact" disabled={fetchingLog} onClick={() => void refreshLog()}>
          <RotateCw size={14} />{log === null ? ui(locale, "查看最近 100 条", "Latest 100") : ui(locale,"刷新","Refresh")}
        </button>
      </header>
      {log && (log.length ? <div className="delivery-list"><table className="usage-table">
        <thead><tr>{[ui(locale,"时间","Time"),ui(locale,"事件","Event"),ui(locale,"节点","Server"),ui(locale,"渠道","Channel"),ui(locale,"结果","Result")].map((title) => <th key={title}>{title}</th>)}</tr></thead>
        <tbody>{log.map((entry, i) => <tr key={i}>
          <td>{new Date(entry.created_at * 1000).toLocaleString()}</td><td>{entry.title}</td>
          <td>{entry.server_name}</td><td>{entry.channel}</td><td>{entry.failure || ui(locale,"已送达","Delivered")}</td>
        </tr>)}</tbody></table></div> : <p className="settings-hint">{ui(locale, "暂无投递记录", "No deliveries yet")}</p>)}
    </section>
    <div className="admin-section notification-rules"><AlertRuleManager locale={locale} servers={servers} onError={onError} onNotice={onNotice} /></div>
  </>;
}

function WebhookFields({ locale, value, saved, onChange, onTest, onClear }: {
  locale: UiLocale;
  value: WebhookDraft;
  saved: WebhookSettingsView | undefined;
  onChange: (changes: Partial<WebhookDraft>) => void;
  onTest: () => void;
  onClear: () => void;
}) {
  const name = channelName(value.preset, locale);
  const titleId = `notification-${value.preset}-title`;
  const kept = ui(locale, "已保存；留空不修改", "Saved; leave empty to keep");
  const preview = useMemo(() => {
    if (!value.body.trim()) return { body: "", valid: true };
    try { return { body: renderWebhookBody(value.body, WEBHOOK_PREVIEW_VALUES), valid: true }; }
    catch { return { body: ui(locale, "请求体不是有效 JSON；请把占位符放在引号内。", "Invalid JSON body; put placeholders inside quotes."), valid: false }; }
  }, [value.body, locale]);
  return <section className="notification-settings" data-channel={value.preset} aria-labelledby={titleId}>
    <header className="notification-settings-header"><h3 id={titleId}>{name}</h3><span className={`notification-state ${saved ? "configured" : ""}`}>{saved ? <CheckCircle2 size={13} /> : null}{saved ? ui(locale, "已配置", "Configured") : ui(locale, "未配置", "Not configured")}</span></header>
    {!saved && value.preset !== "custom" ? <p className="settings-hint">{ui(locale, "已填入此渠道的请求示例，请替换 YOUR_KEY、YOUR_TOKEN、YOUR_DEVICE_KEY 等占位值。", "This channel's request example is prefilled; replace placeholders such as YOUR_KEY, YOUR_TOKEN and YOUR_DEVICE_KEY.")}</p> : null}
    <label><span>{ui(locale, "推送 URL", "Push URL")}</span><PasswordInput locale={locale} required={!saved?.url_configured} maxLength={2048} autoComplete="off" value={value.url} onChange={(event) => onChange({ url: event.target.value })} placeholder={saved?.url_configured ? kept : "https://example.com/webhook"} /></label>
    <label><span>{ui(locale, "请求头（可选，一行一个 Name: value）", "Headers (optional, one Name: value per line)")}</span><textarea rows={3} maxLength={8192} autoComplete="off" value={value.headers} onChange={(event) => onChange({ headers: event.target.value })} placeholder={value.clear_headers ? ui(locale, "保存后清除请求头", "Headers will be cleared on save") : saved?.headers_configured ? kept : "Authorization: Bearer ..."} /></label>
    {saved?.headers_configured ? <div className="notification-actions"><button type="button" className="secondary-btn compact" onClick={() => onChange({ headers: "", clear_headers: !value.clear_headers })}>{value.clear_headers ? ui(locale, "保留已保存请求头", "Keep saved headers") : ui(locale, "清除请求头（保存后生效）", "Clear headers on save")}</button></div> : null}
    <label className="notification-template"><span>{ui(locale, "JSON 请求体模板", "JSON body template")}</span><textarea required={!saved?.body_configured} rows={6} maxLength={16384} autoComplete="off" spellCheck={false} value={value.body} onChange={(event) => onChange({ body: event.target.value })} placeholder={saved?.body_configured ? kept : WEBHOOK_PRESETS[value.preset].body} /></label>
    <p className="settings-hint">{ui(locale, "支持 {{title}}、{{message}}、{{node}} / {{server}}、{{event}}、{{site}}、{{time}}，占位符需放在 JSON 字符串引号内。", "Supports {{title}}, {{message}}, {{node}} / {{server}}, {{event}}, {{site}} and {{time}}; place placeholders inside JSON string quotes.")}</p>
    {preview.body ? <details className="webhook-preview" open={!preview.valid}><summary>{ui(locale, "请求体预览", "Body preview")}</summary><pre className={preview.valid ? "" : "form-error"}>{preview.body}</pre></details> : null}
    {value.preset === "dingtalk" || value.preset === "feishu" ? <p className="settings-hint">{ui(locale, "机器人关键词请包含 NodeFlare；暂不支持动态签名。", "Include NodeFlare in the bot's keywords; dynamic signatures are not supported.")}</p> : null}
    <div className="notification-actions">
      {saved ? <button type="button" className="secondary-btn danger" onClick={onClear}><Trash2 size={15} />{ui(locale, `清除 ${name}`, `Clear ${name}`)}</button> : null}
      <button type="button" className="secondary-btn" disabled={!saved} onClick={onTest}><Send size={15} />{ui(locale, `测试 ${name}`, `Test ${name}`)}</button>
    </div>
  </section>;
}
