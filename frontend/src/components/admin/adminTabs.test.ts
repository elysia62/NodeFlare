import { describe, expect, test } from "bun:test";
import { installCommandFor, registrationCommand } from "./InstallDialog";
import { databaseNames, emptyServer, migrationTarget, sessionActivity, toInput, trafficTimezones, type AgentInstallInfo } from "./shared";
import type { AdminServer } from "../../types";

const install: AgentInstallInfo = {
  name: "Test node",
  agent_token: "secret-token",
  agent_mirror: "",
  agent_remote_control: false,
};

test("migration labels point to the other database in both directions", () => {
  expect(databaseNames[migrationTarget("sqlite")]).toBe("PostgreSQL");
  expect(databaseNames[migrationTarget("postgresql")]).toBe("SQLite");
});

test("session activity uses the configured language and keeps each timestamp distinct", () => {
  const session = {
    id: "current", current: true, ip_address: "", user_agent: "",
    created_at: 1_700_000_000, last_seen_at: 1_700_003_600, expires_at: 1_700_086_400,
  };
  for (const locale of ["zh-CN", "en"] as const) {
    const text = sessionActivity(session, locale);
    expect(text).toStartWith(locale === "en" ? "Last active " : "最近活动 ");
    for (const timestamp of [session.last_seen_at, session.created_at, session.expires_at]) {
      expect(text).toContain(new Date(timestamp * 1000).toLocaleString(locale));
    }
  }
});

describe("Batch enrollment", () => {
  const origin = "https://panel.example.com";
  test("Unix installers receive the issued token only after a valid response", () => {
    for (const platform of ["linux", "macos", "freebsd"] as const) {
      const command = registrationCommand("temporary", platform, origin);
      expect(command).toContain("Bearer temporary");
      expect(command).toContain('-t "$node_token" --disable-remote');
      const stubs = [
        'curl() { if [ "$1" = "-fsS" ]; then printf "%s" "$REPLY"; fi; }',
        'fetch() { :; }',
        'sudo() { printf "%s" "$*"; }',
      ].join("\n");
      const run = (reply: string) => Bun.spawnSync(["sh", "-c", stubs + "\n" + command], {
        env: { ...process.env, REPLY: reply },
      });
      const token = "3a".repeat(32);
      const valid = run(token);
      expect(valid.exitCode).toBe(0);
      expect(valid.stdout.toString()).toContain("-t " + token + " --disable-remote");
      expect(run("<html>").exitCode).not.toBe(0);
    }
  });

  const powershell = Bun.which("pwsh");
  test.skipIf(!powershell)("PowerShell enrollment script parses", () => {
    const script = registrationCommand("temporary", "windows", origin);
    expect(script).toContain("-t $nodeToken -DisableRemote");
    const parsed = Bun.spawnSync([powershell!, "-NoProfile", "-Command",
      "$ErrorActionPreference = 'Stop'; [void][scriptblock]::Create($env:TEST_SCRIPT)"],
      { env: { ...process.env, TEST_SCRIPT: script } });
    expect(parsed.exitCode).toBe(0);
  });
});

describe("Agent install command builder", () => {
  test("uses each platform's native downloader", () => {
    expect(installCommandFor(install, "linux", "https://panel.example.com"))
      .toContain("curl -fsSL");
    expect(installCommandFor(install, "linux", "https://panel.example.com"))
      .toContain("agent.sh");
    expect(installCommandFor(install, "freebsd", "https://panel.example.com"))
      .toContain("fetch -qo -");
    expect(installCommandFor(install, "freebsd", "https://panel.example.com"))
      .toContain("install-freebsd.sh");
    expect(installCommandFor(install, "macos", "https://panel.example.com"))
      .toContain("install-macos.sh");
    expect(installCommandFor(install, "windows", "https://panel.example.com"))
      .toContain("Invoke-WebRequest");
  });

  test("quotes the endpoint and token for the target shell", () => {
    const linux = installCommandFor(install, "linux", "https://panel.example.com");
    expect(linux).toContain("-e 'https://panel.example.com'");
    expect(linux).toContain("-t 'secret-token'");

    // PowerShell arguments and download URLs are single-quoted.
    const windows = installCommandFor(install, "windows", "https://panel.example.com");
    expect(windows).toContain("-e 'https://panel.example.com'");
    expect(windows).toContain("-t 'secret-token'");
  });

  test("appends the mirror with the platform's own flag", () => {
    const mirrored = { ...install, agent_mirror: "https://gh-proxy.com/" };
    // The trailing slash is trimmed before being embedded.
    expect(installCommandFor(mirrored, "linux", "https://panel.example.com"))
      .toContain("-m 'https://gh-proxy.com'");
    expect(installCommandFor(mirrored, "windows", "https://panel.example.com"))
      .toContain("-Mirror 'https://gh-proxy.com'");
  });

  test("routes the installer script itself through the mirror", () => {
    // The mirror has to cover the script download, not just the release asset
    // the script fetches later. A host that cannot reach GitHub would otherwise
    // stall on this first command and never reach the mirror at all.
    const mirrored = { ...install, agent_mirror: "https://gh-proxy.com" };
    const scripts = { linux: "agent.sh", macos: "install-macos.sh", freebsd: "install-freebsd.sh", windows: "install.ps1" };
    for (const [platform, script] of Object.entries(scripts) as Array<[keyof typeof scripts, string]>) {
      const command = installCommandFor(mirrored, platform, "https://panel.example.com");
      expect(command).toContain(`https://gh-proxy.com/https://raw.githubusercontent.com/elysia62/NodeFlare/main/agent/${script}`);
      // The bare GitHub URL must not survive anywhere in the command.
      expect(command).not.toMatch(/(^|["'\s])https:\/\/raw\.githubusercontent\.com/);
    }
  });

  test("leaves the installer script URL untouched without a mirror", () => {
    for (const platform of ["linux", "macos", "freebsd", "windows"] as const) {
      expect(installCommandFor(install, platform, "https://panel.example.com"))
        .toContain("https://raw.githubusercontent.com/elysia62/NodeFlare/main/agent/");
    }
  });

  test("omits the mirror flag entirely when none is configured", () => {
    const linux = installCommandFor(install, "linux", "https://panel.example.com");
    expect(linux).not.toContain(" -m ");
    expect(installCommandFor(install, "windows", "https://panel.example.com"))
      .not.toContain("-Mirror");
    // A mirror must never leave a dangling flag when it is empty.
    expect(linux.trimEnd()).toMatch(/secret-token' --disable-remote$/);
  });

  test("escapes quotes inside the token so the command stays valid", () => {
    const tricky = { ...install, agent_token: `tok'en` };
    // The shell literal must escape the embedded quote rather than break out.
    expect(installCommandFor(tricky, "linux", "https://panel.example.com"))
      .toContain(`'tok'\\''en'`);
  });

  test("single-quotes installer script URLs so shell metacharacters in mirrors cannot execute", () => {
    const trickyMirror = { ...install, agent_mirror: "https://mirror.example.com/$(id);$env:PATH" };
    for (const [platform, script] of [
      ["linux", "agent.sh"],
      ["macos", "install-macos.sh"],
      ["freebsd", "install-freebsd.sh"],
      ["windows", "install.ps1"],
    ] as const) {
      const command = installCommandFor(trickyMirror, platform, "https://panel.example.com");
      const expected = `'https://mirror.example.com/$(id);$env:PATH/https://raw.githubusercontent.com/elysia62/NodeFlare/main/agent/${script}'`;
      expect(command).toContain(expected);
      expect(command).not.toContain(`-Uri "`);
    }
  });

  test("install commands follow the saved node permission on every platform", () => {
    for (const platform of ["linux", "macos", "freebsd", "windows"] as const) {
      const flag = platform === "windows" ? "-DisableRemote" : "--disable-remote";
      expect(installCommandFor(install, platform, "https://panel.example.com")).toEndWith(flag);
      const disabled = installCommandFor({ ...install, agent_remote_control: false }, platform, "https://panel.example.com");
      expect(disabled).toEndWith(flag);
      const enabled = installCommandFor({ ...install, agent_remote_control: true }, platform, "https://panel.example.com");
      expect(enabled).not.toContain(flag);
      expect(enabled).toEndWith("-t 'secret-token'");
    }
  });
});

test("node remote permission defaults off and is independent of the live Agent capability", () => {
  expect(emptyServer.agent_remote_control).toBe(false);
  for (const agent_remote_control of [true, false]) {
    for (const remote_control of [true, false, null]) {
      const server = { ...emptyServer, agent_remote_control, remote_control } as AdminServer;
      const input = toInput(server);
      expect(input.agent_remote_control).toBe(agent_remote_control);
      expect(input).not.toHaveProperty("remote_control");
    }
  }
});

describe("node traffic timezone", () => {
  test("lists UTC first without duplicating the selected preset", () => {
    const options = trafficTimezones("zh-CN", "Asia/Shanghai");
    expect(options[0].value).toBe("UTC");
    expect(options.filter((option) => option.value === "Asia/Shanghai")).toHaveLength(1);
    expect(new Set(options.map((option) => option.value)).size).toBe(options.length);
  });

  test("keeps a configured timezone outside the presets selectable", () => {
    const options = trafficTimezones("zh-CN", "America/Toronto");
    expect(options).toContainEqual({ value: "America/Toronto", label: "America/Toronto" });
    expect(trafficTimezones("en", "").some((option) => !option.value)).toBe(false);
  });

  test("defaults to UTC and preserves the configured timezone when editing", () => {
    expect(emptyServer.reset_timezone).toBe("UTC");
    const server = { ...emptyServer, reset_timezone: "America/Los_Angeles" } as AdminServer;
    expect(toInput(server).reset_timezone).toBe("America/Los_Angeles");
    for (const locale of ["zh-CN", "en"] as const) {
      for (const zone of trafficTimezones(locale)) {
        expect(() => new Intl.DateTimeFormat("en-US", { timeZone: zone.value })).not.toThrow();
      }
    }
  });
});
