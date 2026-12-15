import { Save } from "lucide-react";
import { useState, type ChangeEvent } from "react";
import { formatByteSize, parseByteSize } from "../../format";
import { ui, type UiLocale } from "../../locale";
import { ASSET_CURRENCIES, type AdminServer, type ServerInput } from "../../types";
import { useDialog } from "../useDialog";
import { Toggle } from "./controls";
import { Select } from "./Select";
import { billingCycles, emptyServer, formatDate, toInput, trafficTimezones } from "./shared";

interface ServerEditorProps {
  editing: AdminServer | "new";
  locale: UiLocale;
  busy: boolean;
  onClose: () => void;
  onSave: (payload: ServerInput) => Promise<void>;
}

export function ServerEditor({ editing, locale, busy, onClose, onSave }: ServerEditorProps) {
  const server = editing === "new" ? null : editing;
  const serverDialog = useDialog<HTMLFormElement>(true, onClose);
  const [form, setForm] = useState<ServerInput>(() => (server ? toInput(server) : { ...emptyServer }));
  const [priceText, setPriceText] = useState(() => String(form.price));
  const [trafficLimitText, setTrafficLimitText] = useState(() => formatByteSize(form.traffic_limit));
  // The totals are display values until the user edits that direction.
  const initialRx = server?.net_rx_total ?? 0;
  const initialTx = server?.net_tx_total ?? 0;
  const [rxCurrentText, setRxCurrentText] = useState(() => formatByteSize(initialRx));
  const [txCurrentText, setTxCurrentText] = useState(() => formatByteSize(initialTx));
  const cycles = billingCycles(locale);

  function updateForm<K extends keyof ServerInput>(key: K, value: ServerInput[K]) {
    setForm((current) => ({ ...current, [key]: value }));
  }

  function updatePriceText(raw: string) {
    if (!/^\d*\.?\d*$/.test(raw)) return;
    setPriceText(raw);
    const parsed = Number(raw);
    if (Number.isFinite(parsed)) updateForm("price", parsed);
  }

  function sizeInputProps(
    text: string,
    setText: (value: string) => void,
    commit: (bytes: number) => void,
    current: number,
  ) {
    return {
      value: text,
      inputMode: "decimal" as const,
      onChange: (event: ChangeEvent<HTMLInputElement>) => {
        const raw = event.target.value;
        setText(raw);
        const parsed = parseByteSize(raw);
        if (parsed !== null) commit(parsed);
      },
      onBlur: () => setText(formatByteSize(current)),
    };
  }

  return (
    <div className="submodal-backdrop" role="presentation" onMouseDown={serverDialog.onBackdropMouseDown}>
      <form
        ref={serverDialog.dialogRef}
        className="editor-modal glass-panel"
        role="dialog"
        aria-modal="true"
        aria-labelledby="server-editor-title"
        tabIndex={-1}
        onSubmit={(event) => {
          event.preventDefault();
          void onSave(form);
        }}
      >
        <header>
          <div>
            <span className="eyebrow">{ui(locale, "节点配置", "Server configuration")}</span>
            <h3 id="server-editor-title">
              {editing === "new"
                ? ui(locale, "添加节点", "Add server")
                : ui(locale, `编辑 · ${editing.name}`, `Edit · ${editing.name}`)}
            </h3>
          </div>
        </header>
        <div className="form-grid">
          <label>
            <span>{ui(locale, "名称", "Name")}</span>
            <input autoFocus required value={form.name} onChange={(event) => updateForm("name", event.target.value)} />
          </label>
          <label>
            <span>{ui(locale, "地区代码", "Region code")}</span>
            <input
              maxLength={16}
              placeholder="CN / JP / DE"
              value={form.region}
              onChange={(event) => updateForm("region", event.target.value.toUpperCase())}
            />
          </label>
          <label>
            <span>{ui(locale, "分组", "Group")}</span>
            <input value={form.group_name} onChange={(event) => updateForm("group_name", event.target.value)} />
          </label>
          <label>
            <span>{ui(locale, "标签", "Tags")}</span>
            <input
              placeholder={ui(locale, "主力, 线路:BGP", "primary, line:BGP")}
              value={form.tags}
              onChange={(event) => updateForm("tags", event.target.value)}
            />
          </label>
        </div>
        <div className="form-grid">
          <label>
            <span>{ui(locale, "流量限额（0 不限）", "Traffic limit (0 = unlimited)")}</span>
            <input
              placeholder={ui(
                locale,
                "如 100 G，不带单位按 GB；0 不限",
                "e.g. 100 G; bare numbers mean GB; 0 = unlimited",
              )}
              {...sizeInputProps(
                trafficLimitText,
                setTrafficLimitText,
                (bytes) => updateForm("traffic_limit", bytes),
                form.traffic_limit,
              )}
            />
          </label>
          <label>
            <span>{ui(locale, "流量口径", "Traffic accounting")}</span>
            <select
              value={form.traffic_limit_type}
              onChange={(event) =>
                updateForm("traffic_limit_type", event.target.value as ServerInput["traffic_limit_type"])
              }
            >
              <option value="sum">{ui(locale, "上下行合计", "Up + down")}</option>
              <option value="max">{ui(locale, "取较大值", "Larger of the two")}</option>
              <option value="min">{ui(locale, "取较小值", "Smaller of the two")}</option>
              <option value="up">{ui(locale, "仅上行", "Upload only")}</option>
              <option value="down">{ui(locale, "仅下行", "Download only")}</option>
            </select>
          </label>
          <label>
            <span>{ui(locale, "流量重置日", "Traffic reset day")}</span>
            <input
              min="1"
              max="31"
              type="number"
              value={form.reset_day}
              onChange={(event) => updateForm("reset_day", Number(event.target.value))}
            />
          </label>
          <Select
            label={ui(locale, "流量重置时区", "Traffic reset timezone")}
            value={form.reset_timezone}
            options={trafficTimezones(locale, form.reset_timezone)}
            onChange={(value) => updateForm("reset_timezone", value)}
          />
        </div>
        <div className="form-grid three">
          <label>
            <span>{ui(locale, "价格（0 免费）", "Price (0 = free)")}</span>
            <input
              type="number"
              min="0"
              max="1000000000"
              step="any"
              inputMode="decimal"
              value={priceText}
              onChange={(event) => updatePriceText(event.target.value)}
              onBlur={() => setPriceText(String(form.price))}
            />
          </label>
          <label>
            <span>{ui(locale, "币种", "Currency")}</span>
            <select value={form.currency} onChange={(event) => updateForm("currency", event.target.value)}>
              {ASSET_CURRENCIES.map((code) => (
                <option key={code}>{code}</option>
              ))}
            </select>
          </label>
          <label>
            <span>{ui(locale, "计费周期", "Billing cycle")}</span>
            <select
              value={String(form.billing_cycle)}
              onChange={(event) => updateForm("billing_cycle", Number(event.target.value))}
            >
              {cycles.map((cycle) => (
                <option key={cycle.days} value={cycle.days}>
                  {cycle.label}
                </option>
              ))}
              {cycles.every((cycle) => cycle.days !== form.billing_cycle) ? (
                <option value={form.billing_cycle}>
                  {ui(locale, `${form.billing_cycle} 天`, `${form.billing_cycle} days`)}
                </option>
              ) : null}
            </select>
          </label>
        </div>
        <div className="form-grid three">
          <label>
            <span>{ui(locale, "到期日期", "Expiry date")}</span>
            <input
              type="date"
              value={formatDate(form.expires_at)}
              onChange={(event) =>
                updateForm(
                  "expires_at",
                  event.target.value ? Math.floor(new Date(`${event.target.value}T00:00:00Z`).getTime() / 1000) : null,
                )
              }
            />
          </label>
          <label>
            <span>{ui(locale, "历史写入间隔（秒）", "History write interval (s)")}</span>
            <input
              min="15"
              max="3600"
              type="number"
              value={form.report_interval}
              onChange={(event) => updateForm("report_interval", Number(event.target.value))}
            />
          </label>
          <label>
            <span>{ui(locale, "实时上传间隔（秒，每秒采样）", "Live upload interval (s, sampled every second)")}</span>
            <input
              min="3"
              max="60"
              type="number"
              value={form.collect_interval}
              onChange={(event) => updateForm("collect_interval", Number(event.target.value))}
            />
          </label>
        </div>
        <div className="form-grid">
          <label>
            <span>
              {ui(
                locale,
                "统计网卡（支持 * 通配和 ! 排除，留空自动）",
                "Network interface (* wildcard and ! exclusion; empty = auto)",
              )}
            </span>
            <input
              value={form.network_interface}
              onChange={(event) => updateForm("network_interface", event.target.value)}
              placeholder="eth*,!eth1"
            />
          </label>
          <label>
            <span>{ui(locale, "Agent 下载加速（可选）", "Agent download mirror (optional)")}</span>
            <input
              value={form.agent_mirror}
              onChange={(event) => updateForm("agent_mirror", event.target.value.trim())}
              placeholder="https://gh-proxy.com"
            />
          </label>
          <label>
            <span>{ui(locale, "上行流量当前值", "Current upload traffic")}</span>
            <input
              placeholder={ui(locale, "如 500 G", "e.g. 500 G")}
              {...sizeInputProps(
                txCurrentText,
                setTxCurrentText,
                (bytes) => updateForm("net_tx_total", bytes),
                form.net_tx_total ?? initialTx,
              )}
            />
          </label>
          <label>
            <span>{ui(locale, "下行流量当前值", "Current download traffic")}</span>
            <input
              placeholder={ui(locale, "如 500 G", "e.g. 500 G")}
              {...sizeInputProps(
                rxCurrentText,
                setRxCurrentText,
                (bytes) => updateForm("net_rx_total", bytes),
                form.net_rx_total ?? initialRx,
              )}
            />
          </label>
        </div>
        <div className="settings-toggles editor-toggles">
          <Toggle
            label={
              form.billing_cycle <= 0
                ? ui(locale, "自动续费（一次性不适用）", "Auto-renew (N/A for one-time)")
                : ui(locale, "自动续费", "Auto-renew")
            }
            checked={form.auto_renewal}
            onChange={(value) => updateForm("auto_renewal", value)}
          />
          <Toggle
            label={ui(locale, "Agent 自动更新", "Agent auto-update")}
            checked={form.auto_update}
            onChange={(value) => updateForm("auto_update", value)}
          />
          <Toggle
            label={ui(locale, "隐藏节点", "Hide server")}
            checked={form.hidden}
            onChange={(value) => updateForm("hidden", value)}
          />
          <Toggle
            label={ui(locale, "关闭离线告警", "Disable offline alerts")}
            checked={form.offline_notify_disabled}
            onChange={(value) => updateForm("offline_notify_disabled", value)}
          />
          <Toggle
            label={ui(locale, "允许远程执行", "Allow remote execution")}
            checked={form.agent_remote_control}
            onChange={(value) => updateForm("agent_remote_control", value)}
          />
        </div>
        <div className="form-actions">
          <button type="button" className="secondary-btn" onClick={onClose}>
            {ui(locale, "取消", "Cancel")}
          </button>
          <button className="primary-btn" disabled={busy}>
            <Save size={15} />
            {ui(locale, "保存节点", "Save server")}
          </button>
        </div>
      </form>
    </div>
  );
}
