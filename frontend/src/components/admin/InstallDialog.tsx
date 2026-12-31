import { useMemo, useState } from "react";
import { Copy } from "lucide-react";
import { ui, type UiLocale } from "../../locale";
import { useDialog } from "../useDialog";
import {
  AGENT_SCRIPT_BASE,
  copyText,
  mirroredUrl,
  powershellLiteral,
  shellLiteral,
  type AgentInstallInfo,
  type AgentPlatform,
} from "./shared";

export const PLATFORMS: Array<{ id: AgentPlatform; label: string }> = [
  { id: "linux", label: "Linux" },
  { id: "windows", label: "Windows" },
  { id: "macos", label: "macOS ARM" },
  { id: "freebsd", label: "FreeBSD" },
];

/** Builds the one-line install command for the selected platform. */
export function installCommandFor(install: AgentInstallInfo, platform: AgentPlatform, origin: string) {
  return installCommand(install, platform, origin, platform === "windows" ? powershellLiteral(install.agent_token) : shellLiteral(install.agent_token));
}

export function registrationCommand(code: string, platform: AgentPlatform, origin: string) {
  const url = origin + "/api/agent/register";
  const auth = "Bearer " + code;
  const options = { agent_mirror: "", agent_remote_control: false };
  if (platform === "windows") {
    return `$nodeToken = Invoke-RestMethod -ErrorAction Stop -Method Post -Uri ${powershellLiteral(url)} -Headers @{ Authorization = ${powershellLiteral(auth)} } -ContentType 'text/plain' -Body $env:COMPUTERNAME\n` +
      `if ($nodeToken -notmatch '^[0-9a-f]{64}$') { throw 'Invalid enrollment response' }\n` +
      installCommand(options, platform, origin, "$nodeToken");
  }
  const request = `curl -fsS -H ${shellLiteral("Authorization: " + auth)} --data-binary "$(hostname)" ${shellLiteral(url)}`;
  return `node_token=$(${request}) && printf '%s' "$node_token" | grep -Eq '^[0-9a-f]{64}$' && ` + installCommand(options, platform, origin, '"$node_token"');
}

function installCommand(install: Pick<AgentInstallInfo, "agent_mirror" | "agent_remote_control">, platform: AgentPlatform, origin: string, token: string) {
  const mirror = install.agent_mirror.trim().replace(/\/+$/, "");
  const shellMirror = mirror ? ` -m ${shellLiteral(mirror)}` : "";
  const powershellMirror = mirror ? ` -Mirror ${powershellLiteral(mirror)}` : "";
  const shellPermission = install.agent_remote_control ? "" : " --disable-remote";
  const powershellPermission = install.agent_remote_control ? "" : " -DisableRemote";
  // The mirror has to cover the script itself, not just the binary the script
  // downloads later: on a host that cannot reach GitHub the very first command
  // would otherwise stall before the mirror is ever consulted.
  const script = (name: string) => mirroredUrl(mirror, `${AGENT_SCRIPT_BASE}/${name}`);
  if (platform === "windows") {
    return `Invoke-WebRequest -UseBasicParsing -Uri ${powershellLiteral(script("install.ps1"))} -OutFile "$env:TEMP\\nodeflare-install.ps1"\nUnblock-File "$env:TEMP\\nodeflare-install.ps1"\n& "$env:TEMP\\nodeflare-install.ps1" -e ${powershellLiteral(origin)} -t ${token}${powershellMirror}${powershellPermission}`;
  }
  if (platform === "macos") {
    return `curl -fsSL ${shellLiteral(script("install-macos.sh"))} | sudo sh -s -- -e ${shellLiteral(origin)} -t ${token}${shellMirror}${shellPermission}`;
  }
  if (platform === "freebsd") {
    return `fetch -qo - ${shellLiteral(script("install-freebsd.sh"))} | sudo sh -s -- -e ${shellLiteral(origin)} -t ${token}${shellMirror}${shellPermission}`;
  }
  return `curl -fsSL ${shellLiteral(script("agent.sh"))} | sudo sh -s -- -e ${shellLiteral(origin)} -t ${token}${shellMirror}${shellPermission}`;
}

/** Modal that shows the per-platform Agent install command. */
export function InstallDialog({
  locale,
  install,
  onClose,
  onNotice,
  onError,
}: {
  locale: UiLocale;
  install: AgentInstallInfo;
  onClose: () => void;
  onNotice: (message: string) => void;
  onError: (message: string) => void;
}) {
  const [platform, setPlatform] = useState<AgentPlatform>("linux");
  const dialog = useDialog<HTMLElement>(true, onClose);
  const installCommand = useMemo(
    () => installCommandFor(install, platform, window.location.origin),
    [install, platform],
  );

  async function copy() {
    try {
      await copyText(installCommand);
      onNotice(ui(locale, "安装命令已复制", "Install command copied"));
    } catch {
      onError(ui(locale, "复制失败，请手动选择命令复制", "Copy failed; select and copy the command manually"));
    }
  }

  return (
    <div className="submodal-backdrop" role="presentation" onMouseDown={dialog.onBackdropMouseDown}>
      <section ref={dialog.dialogRef} className="install-modal glass-panel" role="dialog" aria-modal="true" aria-labelledby="install-dialog-title" tabIndex={-1}>
        <header><div><span className="eyebrow">{ui(locale, "Agent 部署", "Agent deployment")}</span><h3 id="install-dialog-title">{ui(locale, "下载 Agent", "Download Agent")}</h3></div><div className="segmented install-platform" role="group" aria-label={ui(locale, "Agent 平台", "Agent platform")}>{PLATFORMS.map((entry) => <button key={entry.id} type="button" className={platform === entry.id ? "active" : ""} aria-pressed={platform === entry.id} onClick={() => setPlatform(entry.id)}>{entry.label}</button>)}</div></header>
        <p className="settings-hint">{ui(locale, `此命令仅供「${install.name}」使用。请为其他服务器单独创建节点。换机请先重置 Agent 凭证。`, `Use this command only for “${install.name}”. Create a separate node for each server. Reset Agent credentials before moving to a new host.`)}</p>
        <div className="install-list"><pre>{installCommand}</pre></div>
        <div className="form-actions"><button className="secondary-btn" type="button" onClick={onClose}>{ui(locale, "关闭", "Close")}</button><button className="primary-btn" type="button" onClick={() => void copy()}><Copy size={15} />{ui(locale, "复制", "Copy")}</button></div>
      </section>
    </div>
  );
}
