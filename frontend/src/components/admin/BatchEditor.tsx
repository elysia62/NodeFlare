import { Save } from "lucide-react";
import { useEffect, useState } from "react";
import { api } from "../../api";
import { ui, type UiLocale } from "../../locale";
import type { LatencyTask, ServerPatch } from "../../types";
import { useDialog } from "../useDialog";
import { Select } from "./Select";

export function BatchEditor({ ids, locale, onClose, onSaved }: {
  ids: string[];
  locale: UiLocale;
  onClose: () => void;
  onSaved: () => void;
}) {
  const [patch, setPatch] = useState<ServerPatch>({});
  const [tasks, setTasks] = useState<LatencyTask[]>([]);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const dialog = useDialog<HTMLFormElement>(true, () => { if (!busy) onClose(); });
  const keep = ui(locale, "保持不变", "Unchanged");
  const booleans = [
    ["hidden", ui(locale, "公开看板", "Dashboard"), ui(locale, "隐藏", "Hide"), ui(locale, "显示", "Show")],
    ["offline_notify_disabled", ui(locale, "离线通知", "Offline alerts"), ui(locale, "关闭", "Off"), ui(locale, "开启", "On")],
    ["auto_update", ui(locale, "自动更新", "Auto update"), ui(locale, "开启", "On"), ui(locale, "关闭", "Off")],
  ] as const;
  useEffect(() => {
    void api.latencyTasks().then((r) => setTasks(r.tasks)).catch((e: Error) => setError(e.message));
  }, []);
  async function save() {
    setBusy(true);
    try {
      await api.updateServers(ids, patch);
      onSaved();
    } catch (e) {
      setError(e instanceof Error ? e.message : ui(locale, "保存失败", "Save failed"));
    } finally { setBusy(false); }
  }
  return <div className="submodal-backdrop" role="presentation" onMouseDown={dialog.onBackdropMouseDown}>
    <form className="editor-modal glass-panel" role="dialog" aria-modal="true" aria-labelledby="batch-title"
      ref={dialog.dialogRef} tabIndex={-1} onSubmit={(e) => { e.preventDefault(); void save(); }}>
      <header><h3 id="batch-title">{ui(locale, "批量编辑", "Batch edit")} · {ids.length}</h3></header>
      <div className="form-grid">
        {(["group_name", "tags"] as const).map((key) => <label key={key}>
          <span>{key === "tags" ? ui(locale,"标签","Tags") : ui(locale,"分组","Group")}</span>
          <input maxLength={key === "tags" ? 240 : 40} placeholder={keep}
            onChange={(e) => setPatch({ ...patch, [key]: e.target.value.trim() || undefined })} />
        </label>)}
        {(["collect_interval", "report_interval"] as const).map((key) => <label key={key}>
          <span>{key === "collect_interval" ? ui(locale,"上传间隔（秒）","Upload interval (s)") : ui(locale,"历史写入间隔（秒）","History interval (s)")}</span>
          <input type="number" min={key === "collect_interval" ? 3 : 15} max={key === "collect_interval" ? 60 : 3600}
            placeholder={keep} onChange={(e) => setPatch({ ...patch, [key]: e.target.value ? Number(e.target.value) : undefined })} />
        </label>)}
        {booleans.map(([key, label, yes, no]) => <Select key={key} label={label} value={String(patch[key] ?? "")} options={[{ value: "", label: keep }, { value: "true", label: yes }, { value: "false", label: no }]}
            onChange={(value) => setPatch({ ...patch, [key]: value === "" ? undefined : value === "true" })} />
        )}
          <Select label={ui(locale, "拨测任务", "Probe task")} value={patch.assign_task || (patch.remove_task ? "-" + patch.remove_task : "")}
            options={[{ value: "", label: keep }, ...tasks.flatMap((t) => [
              { value: t.id, label: ui(locale, "分配 ", "Assign ") + t.name },
              { value: "-" + t.id, label: ui(locale, "移除 ", "Remove ") + t.name },
            ])]}
            onChange={(value) => setPatch({ ...patch, assign_task: value && !value.startsWith("-") ? value : undefined, remove_task: value.startsWith("-") ? value.slice(1) : undefined })} />
      </div>
      {error && <p role="alert">{error}</p>}
      <div className="form-actions">
        <button type="button" className="secondary-btn" disabled={busy} onClick={onClose}>{ui(locale, "取消", "Cancel")}</button>
        <button className="primary-btn" disabled={busy || Object.values(patch).every((v) => v === undefined)}><Save size={15} />{ui(locale, "保存", "Save")}</button>
      </div>
    </form>
  </div>;
}
