import { useEffect, useState } from "react";
import { Copy, Lock, Plus } from "lucide-react";
import { api, type RegistrationStatus } from "../../api";
import { ui, type UiLocale } from "../../locale";
import { pollWhileActive } from "../../refresh";
import { useDialog } from "../useDialog";
import { PLATFORMS, registrationCommand } from "./InstallDialog";
import { copyText, type AgentPlatform } from "./shared";

export function RegistrationDialog({ locale, onClose }: { locale: UiLocale; onClose: () => void }) {
  const dialog = useDialog<HTMLElement>(true, onClose);
  const [platform, setPlatform] = useState<AgentPlatform>("linux");
  const [group, setGroup] = useState("");
  const [limit, setLimit] = useState(10);
  const [windowInfo, setWindowInfo] = useState<RegistrationStatus & { code?: string }>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [copied, setCopied] = useState(false);
  const active = !!windowInfo?.remaining;
  const command = windowInfo?.code ? registrationCommand(windowInfo.code, platform, location.origin) : "";
  useEffect(() => {
    if (busy) return;
    const controller = new AbortController();
    const stop = pollWhileActive({
      immediate: true,
      interval: 5_000,
      refresh: async () => {
        try {
          const status = await api.registration(controller.signal);
          if (controller.signal.aborted) return;
          setWindowInfo((prev) => prev?.expires_at === status.expires_at ? { ...status, code: prev.code } : status);
        } catch (e) {
          if (!controller.signal.aborted && e instanceof Error) setError(e.message);
        }
      },
    });
    return () => {
      stop();
      controller.abort();
    };
  }, [busy]);
  async function toggle() {
    setBusy(true);
    setError("");
    setCopied(false);
    try {
      if (active) {
        await api.closeRegistration();
        setWindowInfo({ remaining: 0, expires_at: 0 });
      } else setWindowInfo(await api.openRegistration(group, limit));
    } catch (e) { if (e instanceof Error) setError(e.message); }
    finally { setBusy(false); }
  }
  return <div className="submodal-backdrop" role="presentation" onMouseDown={dialog.onBackdropMouseDown}>
    <section ref={dialog.dialogRef} className="install-modal glass-panel" role="dialog" aria-modal="true" aria-labelledby="registration-title" tabIndex={-1}>
      <header><h3 id="registration-title">{ui(locale,"批量注册","Batch enrollment")}</h3>
        {command && <div className="segmented install-platform">{PLATFORMS.map(({ id, label }) =>
          <button key={id} type="button" className={id === platform ? "active" : ""} aria-pressed={id === platform}
            onClick={() => { setPlatform(id); setCopied(false); }}>{label}</button>)}</div>}
      </header>
      {active && windowInfo ? <p>{ui(locale,"剩余名额","Remaining")} {windowInfo.remaining} · {ui(locale,"截止","Until")} {new Date(windowInfo.expires_at * 1000).toLocaleTimeString()}</p>
        : <div className="form-grid">
          <label><span>{ui(locale,"分组","Group")}</span><input maxLength={40} value={group} onChange={(e) => setGroup(e.target.value)} /></label>
          <label><span>{ui(locale,"名额（1–100）","Limit (1–100)")}</span><input type="number" min={1} max={100} value={limit || ""} onChange={(e) => setLimit(Number(e.target.value))} /></label>
        </div>}
      <p className="settings-hint">{ui(locale, "有效期 10 分钟 · 节点默认隐藏 · 远程执行关闭", "10 minutes · Hidden nodes · Remote execution off")}</p>
      {command && <div className="install-list"><pre>{command}</pre></div>}
      {command && platform === "freebsd" && <p>{ui(locale, "批量注册需要 curl", "Batch enrollment requires curl")}</p>}
      {active && !command && <p>{ui(locale,"当前注册码仅在创建时显示","Registration codes are shown once")}</p>}
      {error && <p role="alert">{error}</p>}
      <div className="form-actions">
        <button className="secondary-btn" disabled={busy} onClick={onClose}>{ui(locale,"返回","Back")}</button>
        <button className={active ? "danger-btn" : "primary-btn"} disabled={!windowInfo || busy || (!active && (limit < 1 || limit > 100 || !Number.isInteger(limit)))} onClick={() => void toggle()}>
          {active ? <Lock size={15}/> : <Plus size={15}/>}
          {active ? ui(locale,"停止注册","Stop enrollment") : ui(locale,"开启注册","Start enrollment")}
        </button>
        {command && <button className="primary-btn" onClick={() => void copyText(command).then(() => setCopied(true)).catch(() => setError(ui(locale,"复制失败","Copy failed")))}>
          <Copy size={15}/>{copied ? ui(locale,"已复制","Copied") : ui(locale,"复制命令","Copy command")}
        </button>}
      </div>
    </section>
  </div>;
}
