import React, { useEffect, useState } from "react";
import {
  ChevronDown,
  ChevronRight,
  Cpu,
  Download,
  Globe,
  Layers,
  Package,
  Plug,
  RefreshCw,
  Sparkles,
  SlidersHorizontal,
  TerminalSquare,
  Trash2,
  X,
} from "lucide-react";
import {
  AgentKind,
  AgyDiagnostics,
  api,
  BridgeConfig,
  DaemonInfo,
  deleteHostSecret,
  InstalledPkg,
  installHostApk,
  NativeAgyStatus,
  NativeClaudeStatus,
  NativeCodexStatus,
  BrowserStatus,
  ConnectorsStatus,
  McpListResult,
  McpPreset,
  McpServerInfo,
  McpTestResult,
  NativeEngineStatus,
  NineRouterServiceStatus,
  NineRouterStatus,
  NvidiaBackupStatus,
  OfflineStatus,
  ScannedModel,
  ShellTestResult,
  SkillListResult,
  OtaCheckResult,
  OtaProgressEvent,
  OtaStatus,
  PkgPreset,
  PkgRecord,
  openHostBrowser,
  reloadHostWebApp,
  saveHostSecret,
  ThemePreference,
} from "../api/client";
import { FLAGSHIP_ENGINE_IDS } from "../api/engines";

export type SettingsTab = "engines" | "models" | "connectors" | "mcp" | "skills" | "browser" | "packages" | "system";

interface SettingsModalProps {
  initialTab?: SettingsTab;
  themePref: ThemePreference;
  onChangeThemePref: (pref: ThemePreference) => void;
  pkgDoneTick: number;
  onClose: () => void;
  pkgLogs: string[];
  onClearPkgLogs: () => void;
  onBridgesChanged: (list: BridgeConfig[]) => void;
  onStartNativeClaudeSession: () => Promise<void>;
  onStartOpenCodeSession: () => Promise<void>;
  onStartAgySession: () => Promise<void>;
  onStartCodexSession: () => Promise<void>;
  onStartEngineSession: (kind: AgentKind) => Promise<void>;
  onOpenEngineTerminal: (kind: AgentKind) => Promise<void>;
  otaStatus: OtaStatus | null;
  otaCheck: OtaCheckResult | null;
  otaProgress: OtaProgressEvent | null;
  onOtaStatusChange: (s: OtaStatus) => void;
  onOtaCheckChange: (c: OtaCheckResult | null) => void;
  onOtaNotify: (msg: string) => void;
}

const PRIMARY_SECRET_FIELDS = [
  { key: "ANTHROPIC_API_KEY", label: "Anthropic", desc: "Claude API key" },
  { key: "GEMINI_API_KEY", label: "Google Gemini", desc: "Gemini API key (Direct LLM & AGY)" },
  { key: "OPENAI_API_KEY", label: "OpenAI", desc: "OpenAI API key" },
  { key: "OPENROUTER_API_KEY", label: "OpenRouter", desc: "Multi-provider API key" },
  { key: "OLLAMA_BASE_URL", label: "Ollama", desc: "Base URL, e.g. http://127.0.0.1:11434 or …/v1" },
];

const EXTRA_SECRET_FIELDS = [
  { key: "ANTHROPIC_BASE_URL", label: "Anthropic Base URL", desc: "Optional custom Anthropic endpoint (no /v1)" },
  { key: "OLLAMA_API_KEY", label: "Ollama API Key", desc: "Only if your Ollama server requires one" },
];

interface ModelScanState {
  busy: boolean;
  models: ScannedModel[] | null;
  filter: string;
  err: string;
}

const emptyScan = (): ModelScanState => ({ busy: false, models: null, filter: "", err: "" });

const ModelPicker: React.FC<{
  scan: ModelScanState;
  selected: string;
  onFilter: (v: string) => void;
  onPick: (id: string) => void;
}> = ({ scan, selected, onFilter, onPick }) => {
  if (scan.err) return <div className="error-banner">{scan.err}</div>;
  if (!scan.models) return null;
  const q = scan.filter.trim().toLowerCase();
  const visible = q
    ? scan.models.filter(
        (m) => m.id.toLowerCase().includes(q) || (m.owned_by || "").toLowerCase().includes(q)
      )
    : scan.models;
  return (
    <div className="model-picker">
      <div className="model-picker-head">
        <span>
          {scan.models.length} model{scan.models.length === 1 ? "" : "s"} found — tap to use
        </span>
        <input
          type="text"
          placeholder="Filter models…"
          value={scan.filter}
          onChange={(e) => onFilter(e.target.value)}
        />
      </div>
      <div className="model-picker-list">
        {visible.length === 0 && <div className="model-picker-empty">No model matches the filter.</div>}
        {visible.map((m) => (
          <button
            key={m.id}
            type="button"
            className={`model-picker-item ${m.id === selected ? "active" : ""}`}
            onClick={() => onPick(m.id)}
          >
            <span className="mono">{m.id}</span>
            {m.owned_by && <span className="model-picker-owner">{m.owned_by}</span>}
          </button>
        ))}
      </div>
    </div>
  );
};

export const SettingsModal: React.FC<SettingsModalProps> = ({
  initialTab = "engines",
  themePref,
  onChangeThemePref,
  pkgDoneTick,
  onClose,
  pkgLogs,
  onClearPkgLogs,
  onBridgesChanged,
  onStartNativeClaudeSession,
  onStartOpenCodeSession,
  onStartAgySession,
  onStartCodexSession,
  onStartEngineSession,
  onOpenEngineTerminal,
  otaStatus,
  otaCheck,
  otaProgress,
  onOtaStatusChange,
  onOtaCheckChange,
  onOtaNotify,
}) => {
  const [tab, setTab] = useState<SettingsTab>(initialTab);
  const [info, setInfo] = useState<DaemonInfo | null>(null);
  const [shellTest, setShellTest] = useState<ShellTestResult | null>(null);
  const [shellTestBusy, setShellTestBusy] = useState(false);
  const [shellTestErr, setShellTestErr] = useState("");
  const [agyDiag, setAgyDiag] = useState<AgyDiagnostics | null>(null);
  const [agyDiagBusy, setAgyDiagBusy] = useState(false);
  const [agyDiagErr, setAgyDiagErr] = useState("");
  const [agyDiagCopied, setAgyDiagCopied] = useState(false);
  const [claudeStatus, setClaudeStatus] = useState<NativeClaudeStatus | null>(null);
  const [agyStatus, setAgyStatus] = useState<NativeAgyStatus | null>(null);
  const [codexStatus, setCodexStatus] = useState<NativeCodexStatus | null>(null);
  const [enginesList, setEnginesList] = useState<NativeEngineStatus[]>([]);
  const [engineFilter, setEngineFilter] = useState<"all" | "installed" | "not_installed">("all");
  const [showMoreKeys, setShowMoreKeys] = useState(false);
  const [busy, setBusy] = useState(false);

  const [secretsStatus, setSecretsStatus] = useState<
    Record<string, { configured: boolean; hint: string }>
  >({});
  const [secretDrafts, setSecretDrafts] = useState<Record<string, string>>({});
  const [secretMsg, setSecretMsg] = useState("");
  const [secretErr, setSecretErr] = useState("");

  const [nineStatus, setNineStatus] = useState<NineRouterStatus | null>(null);
  const [nineSvc, setNineSvc] = useState<NineRouterServiceStatus | null>(null);
  const [nineSvcBusy, setNineSvcBusy] = useState("");
  const [nineSvcErr, setNineSvcErr] = useState("");
  const [nineDashPw, setNineDashPw] = useState("");
  const [nineImportPath, setNineImportPath] = useState("/sdcard/9router-pindah");
  const [nineImportDelete, setNineImportDelete] = useState(true);
  const [nineImportMsg, setNineImportMsg] = useState("");
  const [nineBaseUrl, setNineBaseUrl] = useState("");
  const [nineApiKey, setNineApiKey] = useState("");
  const [nineModel, setNineModel] = useState("");
  const [nineBusy, setNineBusy] = useState(false);
  const [nineMsg, setNineMsg] = useState("");
  const [nineErr, setNineErr] = useState("");
  const [nineScan, setNineScan] = useState<ModelScanState>(emptyScan);
  // Sumber model AGY: "builtin" (agy login) | "nine_router".
  const [agySource, setAgySource] = useState<"builtin" | "nine_router">("nine_router");
  const [agyModel, setAgyModel] = useState("");
  const [agyBusy, setAgyBusy] = useState(false);
  const [agyMsg, setAgyMsg] = useState("");
  const [agyErr, setAgyErr] = useState("");
  const [agyPickerFilter, setAgyPickerFilter] = useState("");

  const [nvidiaStatus, setNvidiaStatus] = useState<NvidiaBackupStatus | null>(null);
  const [nvidiaKeys, setNvidiaKeys] = useState("");
  const [nvidiaModel, setNvidiaModel] = useState("");
  const [nvidiaBusy, setNvidiaBusy] = useState(false);
  const [nvidiaMsg, setNvidiaMsg] = useState("");
  const [nvidiaErr, setNvidiaErr] = useState("");
  const [nvidiaScan, setNvidiaScan] = useState<ModelScanState>(emptyScan);

  const [offline, setOffline] = useState<OfflineStatus | null>(null);
  const [offlineBusy, setOfflineBusy] = useState("");
  const [offlineErr, setOfflineErr] = useState("");
  const [offlineMsg, setOfflineMsg] = useState("");
  const [offlineUrl, setOfflineUrl] = useState("");
  const [offlinePath, setOfflinePath] = useState("/sdcard/Download/model.gguf");
  const [offlinePickerFilter, setOfflinePickerFilter] = useState("");

  const [connStatus, setConnStatus] = useState<ConnectorsStatus | null>(null);
  const [ghToken, setGhToken] = useState("");
  const [cfToken, setCfToken] = useState("");
  const [cfAccount, setCfAccount] = useState("");
  const [connBusy, setConnBusy] = useState("");
  const [connMsg, setConnMsg] = useState("");
  const [connErr, setConnErr] = useState("");

  const [mcpData, setMcpData] = useState<McpListResult | null>(null);
  const [mcpMsg, setMcpMsg] = useState("");
  const [mcpErr, setMcpErr] = useState("");
  const [mcpBusy, setMcpBusy] = useState(false);
  const [mcpTests, setMcpTests] = useState<Record<string, McpTestResult | "busy">>({});
  const [mcpForm, setMcpForm] = useState({
    id: "", name: "", transport: "stdio" as "stdio" | "http",
    command: "", args: "", env: "", url: "", headers: "",
  });
  const [skillData, setSkillData] = useState<SkillListResult | null>(null);
  const [skillMsg, setSkillMsg] = useState("");
  const [skillErr, setSkillErr] = useState("");
  const [skillBusy, setSkillBusy] = useState(false);
  const [skillSource, setSkillSource] = useState<"github" | "zip" | "folder">("github");
  const [skillUrl, setSkillUrl] = useState("");
  const [skillPath, setSkillPath] = useState("");
  const [skillName, setSkillName] = useState("");
  const [presetKeys, setPresetKeys] = useState<Record<string, string>>({});
  const [presetBusy, setPresetBusy] = useState("");
  const [browserStatus, setBrowserStatus] = useState<BrowserStatus | null>(null);
  const [browserUrl, setBrowserUrl] = useState("");
  const [browserMsg, setBrowserMsg] = useState("");
  const [browserBusy, setBrowserBusy] = useState(false);

  const [presets, setPresets] = useState<PkgPreset[]>([]);
  const [installed, setInstalled] = useState<InstalledPkg[]>([]);
  const [searchQ, setSearchQ] = useState("");
  const [searchResults, setSearchResults] = useState<PkgRecord[]>([]);
  const [pkgMsg, setPkgMsg] = useState("");

  const [bridges, setBridges] = useState<BridgeConfig[]>([]);
  const [showSshForm, setShowSshForm] = useState(false);
  const [bridgeName, setBridgeName] = useState("Dev Server SSH");
  const [bridgeKind, setBridgeKind] = useState<BridgeConfig["kind"]>("ssh_host");
  const [bridgeHost, setBridgeHost] = useState("");
  const [bridgePort, setBridgePort] = useState(22);
  const [bridgeUser, setBridgeUser] = useState("");
  const [bridgeWorkdir, setBridgeWorkdir] = useState("~");
  const [bridgeCmd, setBridgeCmd] = useState("claude");
  const [bridgeErr, setBridgeErr] = useState("");

  const [maxWorkers, setMaxWorkers] = useState(3);
  const [permissionProfile, setPermissionProfile] = useState<"ask" | "workspace" | "full_auto">("workspace");
  const [sysMsg, setSysMsg] = useState("");
  const [sysErr, setSysErr] = useState("");

  const [otaFeedDraft, setOtaFeedDraft] = useState(otaStatus?.feed_url || "");
  const [otaAutoCheck, setOtaAutoCheck] = useState(otaStatus?.auto_check ?? true);
  const [otaBusy, setOtaBusy] = useState(false);
  const [otaMsg, setOtaMsg] = useState("");
  const [otaErr, setOtaErr] = useState("");

  useEffect(() => {
    if (otaStatus) {
      setOtaFeedDraft(otaStatus.feed_url || "");
      setOtaAutoCheck(otaStatus.auto_check);
    }
  }, [otaStatus]);

  const handleSaveOtaConfig = async () => {
    setOtaBusy(true);
    setOtaErr("");
    setOtaMsg("");
    try {
      const updated = await api.otaUpdateConfig({
        feed_url: otaFeedDraft.trim(),
        auto_check: otaAutoCheck,
      });
      onOtaStatusChange(updated);
      onOtaCheckChange(updated.last_check);
      setOtaMsg(updated.feed_url ? "Update feed saved." : "Update feed cleared.");
    } catch (e: unknown) {
      setOtaErr(e instanceof Error ? e.message : "Failed saving update feed");
    } finally {
      setOtaBusy(false);
    }
  };

  const handleToggleOtaAutoCheck = async (next: boolean) => {
    try {
      const updated = await api.otaUpdateConfig({ auto_check: next });
      onOtaStatusChange(updated);
    } catch (e: unknown) {
      setOtaErr(e instanceof Error ? e.message : "Failed saving auto-check preference");
    }
  };

  const handleCheckUpdates = async () => {
    setOtaBusy(true);
    setOtaErr("");
    setOtaMsg("");
    try {
      const feed = otaFeedDraft.trim();
      if (feed && feed !== (otaStatus?.feed_url || "")) {
        const saved = await api.otaUpdateConfig({ feed_url: feed, auto_check: otaAutoCheck });
        onOtaStatusChange(saved);
      }
      const res = await api.otaCheck(feed || undefined);
      onOtaCheckChange(res);
      const updated = await api.otaStatus();
      onOtaStatusChange(updated);
      if (!res.web_update_available && !res.app_update_available && !res.web_requires_app_update) {
        setOtaMsg("You are already on the latest version.");
      }
    } catch (e: unknown) {
      setOtaErr(e instanceof Error ? e.message : "Failed checking for updates");
    } finally {
      setOtaBusy(false);
    }
  };

  const handleApplyWebOta = async () => {
    setOtaBusy(true);
    setOtaErr("");
    setOtaMsg("");
    try {
      const res = await api.otaApplyWeb();
      onOtaNotify(`Web UI updated to v${res.web_version}. Reloading…`);
      window.setTimeout(() => reloadHostWebApp(), 350);
    } catch (e: unknown) {
      setOtaErr(e instanceof Error ? e.message : "Failed applying Web UI update");
      setOtaBusy(false);
    }
  };

  const handleRollbackWeb = async () => {
    setOtaBusy(true);
    setOtaErr("");
    setOtaMsg("");
    try {
      const res = await api.otaRollbackWeb();
      onOtaNotify(`Rolled back Web UI to v${res.web_version}. Reloading…`);
      window.setTimeout(() => reloadHostWebApp(), 350);
    } catch (e: unknown) {
      setOtaErr(e instanceof Error ? e.message : "Failed rolling back Web UI");
      setOtaBusy(false);
    }
  };

  const handleDownloadAndInstallApk = async () => {
    setOtaBusy(true);
    setOtaErr("");
    setOtaMsg("");
    try {
      const infoRes = await api.otaDownloadApk();
      const updated = await api.otaStatus();
      onOtaStatusChange(updated);
      const action = installHostApk(infoRes.file_name);
      if (action === "started") {
        setOtaMsg(`Opening Android installer for v${infoRes.version}…`);
      } else if (action === "needs_permission") {
        setOtaMsg(
          "Enable 'Allow from this source' in Android Settings — the update will open automatically when you return."
        );
      } else if (action === "not_found") {
        setOtaErr("Downloaded APK was not found by the Android installer.");
      } else {
        setOtaMsg(`APK verified & saved as ${infoRes.file_name} in data/updates/.`);
      }
    } catch (e: unknown) {
      setOtaErr(e instanceof Error ? e.message : "Failed downloading APK update");
    } finally {
      setOtaBusy(false);
    }
  };

  const loadAll = async () => {
    try {
      const [i, sec, cat, br, set, cn, ag, cx, engs, nine, nineSvcStatus, nvidia, conn, offlineStatus] = await Promise.all([
        api.getInfo(),
        api.getSecrets(),
        api.pkgCatalog(),
        api.listBridges(),
        api.getSettings(),
        api.getNativeClaudeStatus(),
        api.getNativeAgyStatus(),
        api.getNativeCodexStatus(),
        api.getEnginesStatus(),
        api.getNineRouter(),
        api.getNineRouterService().catch(() => null),
        api.getNvidiaBackup(),
        api.getConnectors(),
        api.getOffline().catch(() => null),
      ]);
      setConnStatus(conn);
      setOffline(offlineStatus);
      setNvidiaStatus(nvidia);
      setNvidiaModel(nvidia.model || "");
      setNineStatus(nine);
      setNineSvc(nineSvcStatus);
      setNineBaseUrl(nine.base_url || "");
      setNineModel(nine.model || "");
      setAgySource(nine.agy_source === "builtin" ? "builtin" : "nine_router");
      setAgyModel(nine.agy_model || "");
      setInfo(i);
      setSecretsStatus(sec);
      setPresets(cat.presets);
      setInstalled(cat.installed);
      setBridges(br);
      setMaxWorkers(set.max_workers);
      if (set.permission_profile) {
        setPermissionProfile(set.permission_profile);
      }
      setClaudeStatus(cn);
      setAgyStatus(ag);
      setCodexStatus(cx);
      setEnginesList(engs);
    } catch {
      // ignore transient refresh failure
    }
  };

  const refreshEngineStatuses = async () => {
    try {
      const [i, cn, ag, cx, engs] = await Promise.all([
        api.getInfo(),
        api.getNativeClaudeStatus(),
        api.getNativeAgyStatus(),
        api.getNativeCodexStatus(),
        api.getEnginesStatus(),
      ]);
      setInfo(i);
      setClaudeStatus(cn);
      setAgyStatus(ag);
      setCodexStatus(cx);
      setEnginesList(engs);
    } catch (e: unknown) {
      setPkgMsg(e instanceof Error ? e.message : "Failed to refresh engine status");
    }
  };

  // ---- MCP + Skills (shared by every engine) ----
  useEffect(() => {
    if (tab === "mcp" && !mcpData) {
      api.listMcp().then(setMcpData).catch((e: unknown) =>
        setMcpErr(e instanceof Error ? e.message : "Failed loading MCP servers")
      );
    }
    if (tab === "browser") {
      api.browserStatus().then((r) => setBrowserStatus(r.result)).catch(() => {});
    }
    if (tab === "system") {
      api.agyDiagnostics().then(setAgyDiag).catch((e: unknown) =>
        setAgyDiagErr(e instanceof Error ? e.message : "Failed loading AGY diagnostics")
      );
    }
    if (tab === "skills" && !skillData) {
      api.listSkills().then(setSkillData).catch((e: unknown) =>
        setSkillErr(e instanceof Error ? e.message : "Failed loading skills")
      );
    }
  }, [tab, mcpData, skillData]);

  const parseKeyValues = (text: string): Record<string, string> => {
    const out: Record<string, string> = {};
    for (const line of text.split("\n")) {
      const t = line.trim();
      if (!t) continue;
      const eq = t.indexOf("=");
      if (eq > 0) out[t.slice(0, eq).trim()] = t.slice(eq + 1).trim();
      else out[t] = "";
    }
    return out;
  };

  const installPreset = async (preset: McpPreset) => {
    setPresetBusy(preset.id);
    setMcpErr("");
    setMcpMsg("");
    try {
      const key = (presetKeys[preset.id] || "").trim();
      if (preset.key_required && !key) {
        throw new Error(`${preset.name} needs ${preset.key_label || "an API key"}`);
      }
      const env: Record<string, string> = {};
      const headers: Record<string, string> = {};
      if (key && preset.key_env) {
        env[preset.key_env] = key;
        saveHostSecret(`MCPENV_${preset.id}__${preset.key_env}`, key);
      }
      if (key && preset.key_header) {
        const value = `${preset.key_prefix}${key}`;
        headers[preset.key_header] = value;
        saveHostSecret(`MCPHDR_${preset.id}__${preset.key_header}`, value);
      }
      const res = await api.upsertMcp({
        id: preset.id,
        name: preset.name,
        transport: preset.transport === "http" ? "http" : "stdio",
        command: preset.command,
        args: preset.args,
        env,
        url: preset.url,
        headers,
        enabled: true,
      });
      setMcpData(res);
      setPresetKeys((k) => ({ ...k, [preset.id]: "" }));
      setMcpMsg(`${preset.name} installed and synced. Testing connection…`);
      const server = res.servers.find((x) => x.id === preset.id);
      if (server) await testMcpServer(server);
    } catch (e: unknown) {
      setMcpErr(e instanceof Error ? e.message : "Failed installing preset");
    } finally {
      setPresetBusy("");
    }
  };

  const installRuntimePackage = async (preset: McpPreset) => {
    setPresetBusy(preset.id);
    setMcpErr("");
    try {
      await api.pkgInstall([preset.runtime_package]);
      setMcpMsg(
        `Installing ${preset.runtime_package} for ${preset.name} — watch progress in the Packages tab, then install the preset.`
      );
    } catch (e: unknown) {
      setMcpErr(e instanceof Error ? e.message : "Failed installing runtime package");
    } finally {
      setPresetBusy("");
    }
  };

  const refreshBrowser = async () => {
    try {
      const r = await api.browserStatus();
      setBrowserStatus(r.result);
    } catch {
      // daemon busy; keep last status
    }
  };

  const openBrowserUrl = async () => {
    setBrowserBusy(true);
    setBrowserMsg("");
    try {
      const url = browserUrl.trim();
      if (url) {
        const r = await api.browserCommand("open", { url });
        setBrowserMsg(`Opened ${String(r.result.url || url)}`);
      } else if (!openHostBrowser()) {
        setBrowserMsg("Browser window opens from the Android app; use a URL here or ask an engine.");
      }
      await refreshBrowser();
    } catch (e: unknown) {
      setBrowserMsg(e instanceof Error ? e.message : "Failed opening browser");
    } finally {
      setBrowserBusy(false);
    }
  };

  const stopBrowser = async () => {
    try {
      const r = await api.browserStop();
      setBrowserStatus(r.result);
      setBrowserMsg("Browser stopped.");
    } catch (e: unknown) {
      setBrowserMsg(e instanceof Error ? e.message : "Failed stopping browser");
    }
  };

  const connLastTest = (t: ConnectorsStatus["github"]["last_test"]) =>
    t
      ? `Last test ${t.ok ? "passed" : "failed"} ${new Date(t.at * 1000).toLocaleString()}${t.reason ? ` — ${t.reason}` : ""}`
      : "Not tested yet";

  const CONNECTOR_ACCESS_ENGINES: Array<[string, string]> = [
    ["claude", "Claude"],
    ["codex", "Codex"],
    ["agy", "AGY"],
    ["opencode", "OpenCode"],
    ["terminal", "Terminal"],
  ];

  const toggleConnectorAccess = async (
    which: "github" | "cloudflare",
    id: string,
    on: boolean
  ) => {
    setConnErr("");
    try {
      const status =
        which === "github"
          ? await api.updateGithubConnector({ access: { [id]: on } })
          : await api.updateCloudflareConnector({ access: { [id]: on } });
      setConnStatus(status);
      // Persist the disabled list in the vault (empty = all on).
      const access = status[which].access || {};
      const disabled = CONNECTOR_ACCESS_ENGINES.map(([eid]) => eid).filter(
        (eid) => access[eid] === false
      );
      const vaultKey =
        which === "github" ? "CONNECTOR_GITHUB_ACCESS" : "CONNECTOR_CLOUDFLARE_ACCESS";
      if (disabled.length) saveHostSecret(vaultKey, disabled.join(","));
      else deleteHostSecret(vaultKey);
      setConnMsg(
        `${which === "github" ? "GitHub" : "Cloudflare"} access for ${id} ${on ? "on" : "off"} — applies to new sessions.`
      );
    } catch (e: unknown) {
      setConnErr(e instanceof Error ? e.message : "Failed updating connector access");
    }
  };

  const connectorAccessRow = (which: "github" | "cloudflare") => (
    <div className="provider-row">
      <div className="provider-meta">
        <span className="provider-name">Engine access</span>
        <span className="provider-desc">
          Token is only injected into sessions whose toggle is on.
        </span>
      </div>
      <div className="secret-input-row" style={{ flexWrap: "wrap", gap: 12 }}>
        {CONNECTOR_ACCESS_ENGINES.map(([id, label]) => (
          <label key={id} style={{ display: "inline-flex", gap: 6, alignItems: "center" }}>
            <input
              type="checkbox"
              checked={connStatus?.[which].access?.[id] !== false}
              onChange={(e) => void toggleConnectorAccess(which, id, e.target.checked)}
            />
            {label}
          </label>
        ))}
      </div>
    </div>
  );

  const saveGithubConnector = async () => {
    setConnBusy("github");
    setConnErr("");
    setConnMsg("");
    try {
      const token = ghToken.trim();
      const status = await api.updateGithubConnector({ token: token || undefined });
      if (token) saveHostSecret("CONNECTOR_GITHUB_TOKEN", token);
      setConnStatus(status);
      setGhToken("");
      setConnMsg("GitHub token saved to AndroidKeyStore. Testing…");
      const res = await api.testGithubConnector();
      setConnStatus(res.status);
      if (res.status.github.label) saveHostSecret("CONNECTOR_GITHUB_LABEL", res.status.github.label);
      if (res.ok) setConnMsg(res.message);
      else setConnErr(res.message);
    } catch (e: unknown) {
      setConnErr(e instanceof Error ? e.message : "Failed saving GitHub token");
    } finally {
      setConnBusy("");
    }
  };

  const testGithubConnector = async () => {
    setConnBusy("github-test");
    setConnErr("");
    setConnMsg("");
    try {
      const res = await api.testGithubConnector({ token: ghToken.trim() || undefined });
      setConnStatus(res.status);
      if (res.ok) setConnMsg(res.message);
      else setConnErr(res.message);
    } catch (e: unknown) {
      setConnErr(e instanceof Error ? e.message : "GitHub test failed");
    } finally {
      setConnBusy("");
    }
  };

  const clearGithubConnector = async () => {
    setConnBusy("github");
    setConnErr("");
    try {
      setConnStatus(await api.updateGithubConnector({ clear: true }));
      deleteHostSecret("CONNECTOR_GITHUB_TOKEN");
      deleteHostSecret("CONNECTOR_GITHUB_LABEL");
      deleteHostSecret("CONNECTOR_GITHUB_LAST_TEST");
      setGhToken("");
      setConnMsg("GitHub connector removed.");
    } catch (e: unknown) {
      setConnErr(e instanceof Error ? e.message : "Failed removing GitHub connector");
    } finally {
      setConnBusy("");
    }
  };

  const saveCloudflareConnector = async () => {
    setConnBusy("cloudflare");
    setConnErr("");
    setConnMsg("");
    try {
      const token = cfToken.trim();
      const account = cfAccount.trim();
      const status = await api.updateCloudflareConnector({
        token: token || undefined,
        account_id: account,
      });
      if (token) saveHostSecret("CONNECTOR_CLOUDFLARE_API_TOKEN", token);
      if (account) saveHostSecret("CONNECTOR_CLOUDFLARE_ACCOUNT_ID", account);
      setConnStatus(status);
      setCfToken("");
      setConnMsg("Cloudflare token saved to AndroidKeyStore. Testing…");
      const res = await api.testCloudflareConnector();
      setConnStatus(res.status);
      if (res.status.cloudflare.label)
        saveHostSecret("CONNECTOR_CLOUDFLARE_LABEL", res.status.cloudflare.label);
      if (res.ok) setConnMsg(res.message);
      else setConnErr(res.message);
    } catch (e: unknown) {
      setConnErr(e instanceof Error ? e.message : "Failed saving Cloudflare token");
    } finally {
      setConnBusy("");
    }
  };

  const testCloudflareConnector = async () => {
    setConnBusy("cloudflare-test");
    setConnErr("");
    setConnMsg("");
    try {
      const res = await api.testCloudflareConnector({
        token: cfToken.trim() || undefined,
        account_id: cfAccount.trim() || undefined,
      });
      setConnStatus(res.status);
      if (res.ok) setConnMsg(res.message);
      else setConnErr(res.message);
    } catch (e: unknown) {
      setConnErr(e instanceof Error ? e.message : "Cloudflare test failed");
    } finally {
      setConnBusy("");
    }
  };

  const clearCloudflareConnector = async () => {
    setConnBusy("cloudflare");
    setConnErr("");
    try {
      setConnStatus(await api.updateCloudflareConnector({ clear: true }));
      deleteHostSecret("CONNECTOR_CLOUDFLARE_API_TOKEN");
      deleteHostSecret("CONNECTOR_CLOUDFLARE_ACCOUNT_ID");
      deleteHostSecret("CONNECTOR_CLOUDFLARE_LABEL");
      deleteHostSecret("CONNECTOR_CLOUDFLARE_LAST_TEST");
      setCfToken("");
      setCfAccount("");
      setConnMsg("Cloudflare connector removed.");
    } catch (e: unknown) {
      setConnErr(e instanceof Error ? e.message : "Failed removing Cloudflare connector");
    } finally {
      setConnBusy("");
    }
  };

  const saveMcpServer = async () => {
    setMcpBusy(true);
    setMcpErr("");
    setMcpMsg("");
    try {
      const id = mcpForm.id.trim().toLowerCase();
      const env = parseKeyValues(mcpForm.env);
      const headers = parseKeyValues(mcpForm.headers);
      // Secret values go to the AndroidKeyStore vault under the same keys
      // the daemon uses, so they survive restarts.
      for (const [k, v] of Object.entries(env)) {
        if (v) saveHostSecret(`MCPENV_${id}__${k}`, v);
      }
      for (const [k, v] of Object.entries(headers)) {
        if (v) saveHostSecret(`MCPHDR_${id}__${k}`, v);
      }
      const res = await api.upsertMcp({
        id,
        name: mcpForm.name.trim() || id,
        transport: mcpForm.transport,
        command: mcpForm.command.trim(),
        args: mcpForm.args.trim() ? mcpForm.args.trim().split(/\s+/) : [],
        env,
        url: mcpForm.url.trim(),
        headers,
        enabled: true,
      });
      setMcpData(res);
      const failed = (res.sync || []).filter((s) => !s.ok);
      setMcpMsg(
        failed.length
          ? `Saved. Sync failed for ${failed.map((f) => f.engine).join(", ")}: ${failed[0].detail}`
          : "Saved and synced to every supported engine."
      );
      setMcpForm({ id: "", name: "", transport: "stdio", command: "", args: "", env: "", url: "", headers: "" });
    } catch (e: unknown) {
      setMcpErr(e instanceof Error ? e.message : "Failed saving MCP server");
    } finally {
      setMcpBusy(false);
    }
  };

  const toggleMcpServer = async (s: McpServerInfo) => {
    setMcpErr("");
    try {
      const env: Record<string, string> = {};
      for (const n of s.env_names) env[n] = "";
      const headers: Record<string, string> = {};
      for (const n of s.header_names) headers[n] = "";
      const res = await api.upsertMcp({
        id: s.id, name: s.name, transport: s.transport,
        command: s.command, args: s.args, env, url: s.url, headers,
        enabled: !s.enabled,
      });
      setMcpData(res);
    } catch (e: unknown) {
      setMcpErr(e instanceof Error ? e.message : "Failed toggling MCP server");
    }
  };

  const deleteMcpServer = async (s: McpServerInfo) => {
    setMcpErr("");
    try {
      for (const n of s.env_names) deleteHostSecret(`MCPENV_${s.id}__${n}`);
      for (const n of s.header_names) deleteHostSecret(`MCPHDR_${s.id}__${n}`);
      setMcpData(await api.deleteMcp(s.id));
      setMcpMsg(`${s.name} removed from every engine.`);
    } catch (e: unknown) {
      setMcpErr(e instanceof Error ? e.message : "Failed deleting MCP server");
    }
  };

  const testMcpServer = async (s: McpServerInfo) => {
    setMcpTests((t) => ({ ...t, [s.id]: "busy" }));
    try {
      const res = await api.testMcp(s.id);
      setMcpTests((t) => ({ ...t, [s.id]: res }));
    } catch (e: unknown) {
      setMcpTests((t) => ({
        ...t,
        [s.id]: { ok: false, tools: [], error: e instanceof Error ? e.message : "Test failed" },
      }));
    }
  };

  const installSkill = async (zipBase64?: string) => {
    setSkillBusy(true);
    setSkillErr("");
    setSkillMsg("");
    try {
      const res = await api.installSkill({
        source_type: skillSource,
        url: skillUrl.trim(),
        path: skillPath.trim(),
        zip_base64: zipBase64 || "",
        name: skillName.trim(),
      });
      setSkillData(res);
      const failed = (res.spread || []).filter((s) => !s.ok);
      const names = (res.installed || []).map((m) => m.name);
      const what =
        names.length > 1
          ? `${names.length} skills installed: ${names.join(", ")}.`
          : names.length === 1
            ? `Skill ${names[0]} installed.`
            : "Skill installed.";
      const skipped = res.skipped || [];
      const skippedNote = skipped.length
        ? ` Skipped ${skipped.length} duplicate${skipped.length > 1 ? "s" : ""}: ${skipped
            .map((k) => `${k.name} (${k.reason})`)
            .join("; ")}.`
        : "";
      setSkillMsg(
        (failed.length
          ? `${what} Spread failed for ${[...new Set(failed.map((f) => f.engine))].join(", ")}: ${failed[0].detail}`
          : `${what} Spread to every supported engine.`) + skippedNote
      );
      setSkillUrl("");
      setSkillPath("");
      setSkillName("");
    } catch (e: unknown) {
      setSkillErr(e instanceof Error ? e.message : "Failed installing skill");
    } finally {
      setSkillBusy(false);
    }
  };

  const onSkillZipFile = (file: File | null) => {
    if (!file) return;
    const reader = new FileReader();
    reader.onload = () => {
      const result = String(reader.result || "");
      const base64 = result.includes(",") ? result.split(",", 2)[1] : result;
      void installSkill(base64);
    };
    reader.onerror = () => setSkillErr("Could not read the zip file");
    reader.readAsDataURL(file);
  };

  const toggleSkill = async (name: string, enabled: boolean) => {
    setSkillErr("");
    try {
      setSkillData(await api.toggleSkill(name, enabled));
    } catch (e: unknown) {
      setSkillErr(e instanceof Error ? e.message : "Failed toggling skill");
    }
  };

  const restoreBundledSkills = async () => {
    setSkillErr("");
    try {
      setSkillData(await api.restoreBundledSkills());
      setSkillMsg("Bundled skills restored.");
    } catch (e: unknown) {
      setSkillErr(e instanceof Error ? e.message : "Failed restoring bundled skills");
    }
  };

  const deleteSkill = async (name: string) => {
    setSkillErr("");
    try {
      setSkillData(await api.deleteSkill(name));
      setSkillMsg(`${name} removed from every engine.`);
    } catch (e: unknown) {
      setSkillErr(e instanceof Error ? e.message : "Failed deleting skill");
    }
  };

  useEffect(() => {
    loadAll();
  }, [pkgDoneTick]);

  const handleInstallNativeClaude = async () => {
    onClearPkgLogs();
    setPkgMsg("Downloading official Claude Code binary…");
    try {
      await api.installNativeClaude();
    } catch (e: unknown) {
      setPkgMsg(e instanceof Error ? e.message : "Download failed");
    }
  };

  const handleInstallNativeAgy = async () => {
    onClearPkgLogs();
    setPkgMsg("Downloading official AGY CLI binary…");
    try {
      await api.installNativeAgy();
    } catch (e: unknown) {
      setPkgMsg(e instanceof Error ? e.message : "Download failed");
    }
  };

  const handleInstallNativeCodex = async () => {
    onClearPkgLogs();
    setPkgMsg("Downloading official Codex CLI binary…");
    try {
      await api.installNativeCodex();
    } catch (e: unknown) {
      setPkgMsg(e instanceof Error ? e.message : "Download failed");
    }
  };

  const handleInstallEngine = async (eng: NativeEngineStatus) => {
    onClearPkgLogs();
    setPkgMsg(`Installing ${eng.name}…`);
    try {
      await api.installEngine(eng.id);
    } catch (e: unknown) {
      setPkgMsg(e instanceof Error ? e.message : `Failed installing ${eng.name}`);
    }
  };

  const saveSecretKey = async (key: string) => {
    const val = (secretDrafts[key] || "").trim();
    if (!val) return;
    setSecretErr("");
    try {
      const savedInAndroid = saveHostSecret(key, val);
      const updated = await api.updateSecrets({ [key]: val });
      setSecretsStatus(updated);
      setSecretDrafts((d) => ({ ...d, [key]: "" }));
      setSecretMsg(
        savedInAndroid
          ? `${key} saved to AndroidKeyStore.`
          : `${key} updated in daemon memory.`
      );
      window.setTimeout(() => setSecretMsg(""), 3000);
    } catch (e: unknown) {
      setSecretErr(e instanceof Error ? e.message : `Failed saving ${key}`);
    }
  };

  const clearSecretKey = async (key: string) => {
    setSecretErr("");
    try {
      deleteHostSecret(key);
      const updated = await api.updateSecrets({ [key]: "" });
      setSecretsStatus(updated);
      setSecretMsg(`${key} removed.`);
      window.setTimeout(() => setSecretMsg(""), 2500);
    } catch (e: unknown) {
      setSecretErr(e instanceof Error ? e.message : `Failed clearing ${key}`);
    }
  };

  const runNineSvc = async (action: string, fn: () => Promise<NineRouterServiceStatus>) => {
    setNineSvcBusy(action);
    setNineSvcErr("");
    try {
      setNineSvc(await fn());
    } catch (e: unknown) {
      setNineSvcErr(e instanceof Error ? e.message : `9router ${action} failed`);
      api.getNineRouterService().then(setNineSvc).catch(() => {});
    } finally {
      setNineSvcBusy("");
    }
  };

  const runOffline = async (action: string, fn: () => Promise<OfflineStatus>, msg?: string) => {
    setOfflineBusy(action);
    setOfflineErr("");
    try {
      setOffline(await fn());
      if (msg) setOfflineMsg(msg);
    } catch (e: unknown) {
      setOfflineErr(e instanceof Error ? e.message : `Offline ${action} failed`);
      api.getOffline().then(setOffline).catch(() => {});
    } finally {
      setOfflineBusy("");
    }
  };

  useEffect(() => {
    if (tab !== "models" || !offline?.download?.active) return;
    const t = window.setInterval(() => {
      api.getOffline().then(setOffline).catch(() => {});
    }, 2000);
    return () => window.clearInterval(t);
  }, [tab, offline?.download?.active]);

  const useOfflinePreset = async (model: string, active: boolean) => {
    await runOffline(active ? "use" : "unuse", async () => {
      const st = await api.offlineUse(model, active);
      saveHostSecret("OFFLINE_GGUF_ACTIVE", active ? "1" : "0");
      if (active) saveHostSecret("OFFLINE_GGUF_MODEL", model);
      return st;
    }, active
      ? `Offline (GGUF) aktif: engine memakai ${model} lokal. Preset 9router/Buddy tidak berubah.`
      : "Kembali ke preset 9router/Buddy.");
  };

  const offlineMode = offline?.mode === "offline";
  // In offline mode every model picker shows the local GGUF models
  // (selected first), never the 9router/NVIDIA lists.
  const offlinePickerScan: ModelScanState = {
    busy: false,
    filter: offlinePickerFilter,
    err: "",
    models: (offline?.models || [])
      .filter((m) => m.size > 0)
      .sort((a, b) =>
        a.name === offline?.preset_model ? -1 : b.name === offline?.preset_model ? 1 : a.name.localeCompare(b.name)
      )
      .map((m) => ({ id: m.name, owned_by: "offline-gguf" })),
  };

  const changeOfflineContext = async (ctx: number) => {
    await runOffline("context", async () => {
      const st = await api.offlineContext(ctx);
      saveHostSecret("OFFLINE_GGUF_CTX", String(ctx));
      return st;
    }, offline?.running && offline.context_running !== ctx
      ? `Konteks ${ctx} tersimpan. Server yang jalan masih memakai ${offline.context_running ?? "-"}; tap Restart di baris konteks untuk menerapkannya.`
      : `Konteks llama-server: ${ctx} token (berlaku saat Start).`);
  };

  // Start with the chosen context. The daemon's RAM estimate is
  // shown before starting: when it does not fit the RAM the daemon
  // sees as available, the user confirms explicitly (force), and a
  // daemon-side warning for a different model gets the same ask.
  const startOffline = async (model: string) => {
    const ctx = offline?.context_size;
    const option = offline?.context_options?.find((o) => o.size === ctx);
    let force = false;
    if (offline && option && !option.fits_available) {
      const warning =
        offline.context_warning ||
        `Konteks ${ctx} diperkirakan butuh ~${option.est_ram_mb} MB RAM, tapi RAM bebas saat ini ${offline.ram_available_mb} MB. llama-server bisa gagal start atau dimatikan Android.`;
      if (!window.confirm(`${warning}\n\nTetap start ${model} dengan konteks ${ctx}?`)) return;
      force = true;
    }
    setOfflineBusy("start");
    setOfflineErr("");
    try {
      let st: OfflineStatus;
      try {
        st = await api.offlineStart(model, ctx, force);
      } catch (e) {
        const message = e instanceof Error ? e.message : "";
        if (!force && /RAM|konteks/i.test(message) && window.confirm(`${message}\n\nTetap start?`)) {
          st = await api.offlineStart(model, ctx, true);
        } else {
          throw e;
        }
      }
      setOffline(st);
      saveHostSecret("OFFLINE_GGUF_CTX", String(st.context_running ?? st.context_size));
      setOfflineMsg(`llama-server jalan: ${model}, konteks ${st.context_running ?? st.context_size} token.`);
    } catch (e: unknown) {
      setOfflineErr(e instanceof Error ? e.message : "Offline start failed");
      api.getOffline().then(setOffline).catch(() => {});
    } finally {
      setOfflineBusy("");
    }
  };

  const openNineDashboard = async () => {
    const url = nineSvc?.dashboard_url || "http://127.0.0.1:20128";
    try {
      await api.browserCommand("open", { url });
      openHostBrowser();
    } catch (e: unknown) {
      setNineSvcErr(e instanceof Error ? e.message : "Failed opening dashboard");
    }
  };

  const toggleNineDashPw = async () => {
    if (nineDashPw) { setNineDashPw(""); return; }
    try {
      const r = await api.getNineRouterDashboardPassword();
      setNineDashPw(r.password);
    } catch (e: unknown) {
      setNineSvcErr(e instanceof Error ? e.message : "Failed reading dashboard password");
    }
  };

  const copyNineDashPw = async () => {
    try {
      const pw = nineDashPw || (await api.getNineRouterDashboardPassword()).password;
      await navigator.clipboard.writeText(pw);
      setNineImportMsg("Dashboard password copied.");
    } catch (e: unknown) {
      setNineSvcErr(e instanceof Error ? e.message : "Failed copying dashboard password");
    }
  };

  const importNineData = async () => {
    if (!window.confirm("Import 9router data from " + nineImportPath + "? Current built-in data is backed up first.")) return;
    setNineSvcBusy("import");
    setNineSvcErr("");
    setNineImportMsg("");
    try {
      const r = await api.importNineRouterData(nineImportPath.trim(), nineImportDelete);
      setNineImportMsg(
        `Imported ${r.files} file(s).` +
        (r.backup ? ` Previous data backed up.` : "") +
        (r.source_deleted ? " Source copy deleted." : nineImportDelete ? " Source copy could not be deleted — remove it manually, it contains provider keys." : "")
      );
      api.getNineRouterService().then(setNineSvc).catch(() => {});
    } catch (e: unknown) {
      setNineSvcErr(e instanceof Error ? e.message : "9router import failed");
    } finally {
      setNineSvcBusy("");
    }
  };

  const applyNineStatus = (status: NineRouterStatus) => {
    setNineStatus(status);
    setNineBaseUrl(status.base_url || "");
    setNineModel(status.model || "");
    setAgySource(status.agy_source === "builtin" ? "builtin" : "nine_router");
    setAgyModel(status.agy_model || "");
    setNineApiKey("");
    const failed = (status.applied || []).filter((a) => !a.ok);
    if (failed.length > 0) {
      setNineErr(
        `Preset saved, but ${failed.map((f) => f.engine).join(", ")} config could not be updated: ${failed[0].detail}`
      );
    }
  };

  const scanNineModels = async () => {
    setNineScan((v) => ({ ...v, busy: true, err: "" }));
    try {
      const res = await api.scanNineRouterModels({
        base_url: nineBaseUrl.trim() || undefined,
        api_key: nineApiKey.trim() || undefined,
      });
      setNineScan({ busy: false, models: res.models, filter: "", err: "" });
    } catch (e: unknown) {
      setNineScan((v) => ({
        ...v,
        busy: false,
        err: e instanceof Error ? e.message : "9router model scan failed",
      }));
    }
  };

  const scanNvidiaModels = async () => {
    setNvidiaScan((v) => ({ ...v, busy: true, err: "" }));
    try {
      const res = await api.scanNvidiaModels({
        api_keys: nvidiaKeys.trim() || undefined,
      });
      setNvidiaScan({ busy: false, models: res.models, filter: "", err: "" });
    } catch (e: unknown) {
      setNvidiaScan((v) => ({
        ...v,
        busy: false,
        err: e instanceof Error ? e.message : "NVIDIA model scan failed",
      }));
    }
  };

  const saveNineRouter = async () => {
    setNineBusy(true);
    setNineErr("");
    setNineMsg("");
    try {
      const status = await api.updateNineRouter({
        base_url: nineBaseUrl.trim(),
        api_key: nineApiKey.trim() || undefined,
        model: nineModel.trim(),
      });
      // Persist in the Android vault so the preset survives restarts. The
      // canonical base URL comes back from the daemon.
      saveHostSecret("NINEROUTER_BASE_URL", status.base_url);
      if (nineApiKey.trim()) saveHostSecret("NINEROUTER_API_KEY", nineApiKey.trim());
      if (status.model) {
        saveHostSecret("NINEROUTER_MODEL", status.model);
      } else {
        deleteHostSecret("NINEROUTER_MODEL");
      }
      applyNineStatus(status);
      if (status.key_configured) void scanNineModels();
      setNineMsg(
        status.configured
          ? "9router preset active for Claude Code, Codex and OpenCode (AGY follows its model source below)."
          : "9router address saved. Add the API key to activate the preset."
      );
    } catch (e: unknown) {
      setNineErr(e instanceof Error ? e.message : "Failed saving 9router preset");
    } finally {
      setNineBusy(false);
    }
  };

  const clearNineRouter = async () => {
    setNineBusy(true);
    setNineErr("");
    setNineMsg("");
    try {
      const status = await api.updateNineRouter({ clear: true });
      deleteHostSecret("NINEROUTER_BASE_URL");
      deleteHostSecret("NINEROUTER_API_KEY");
      deleteHostSecret("NINEROUTER_MODEL");
      applyNineStatus(status);
      setNineMsg("9router preset removed from engine configs.");
    } catch (e: unknown) {
      setNineErr(e instanceof Error ? e.message : "Failed clearing 9router preset");
    } finally {
      setNineBusy(false);
    }
  };

  const saveAgySource = async () => {
    setAgyBusy(true);
    setAgyErr("");
    setAgyMsg("");
    try {
      const updated = await api.updateSecrets({
        AGY_MODEL_SOURCE: agySource,
        AGY_NINE_ROUTER_MODEL: agyModel.trim(),
      });
      setSecretsStatus(updated);
      // Persist in the Android vault so the choice survives restarts.
      saveHostSecret("AGY_MODEL_SOURCE", agySource);
      if (agyModel.trim()) {
        saveHostSecret("AGY_NINE_ROUTER_MODEL", agyModel.trim());
      } else {
        deleteHostSecret("AGY_NINE_ROUTER_MODEL");
      }
      setAgyMsg(
        agySource === "builtin"
          ? "Sumber model AGY: Bawaan AGY (agy login). Berlaku di sesi AGY baru — sesi yang sedang jalan tidak diubah paksa. Entri settings.json buatan app dibersihkan; login dan setting buatanmu tidak disentuh."
          : `Sumber model AGY: 9router${agyModel.trim() ? ` (${agyModel.trim()})` : " (ikut model/combo preset)"}. Berlaku di sesi AGY baru — sesi yang sedang jalan tidak diubah paksa.`
      );
    } catch (e: unknown) {
      setAgyErr(e instanceof Error ? e.message : "Failed saving AGY model source");
    } finally {
      setAgyBusy(false);
    }
  };

  const saveNvidiaBackup = async () => {
    setNvidiaBusy(true);
    setNvidiaErr("");
    setNvidiaMsg("");
    try {
      const status = await api.updateNvidiaBackup({
        api_keys: nvidiaKeys.trim() || undefined,
        model: nvidiaModel.trim(),
      });
      // Persist in the Android vault so the backup survives restarts.
      if (nvidiaKeys.trim()) saveHostSecret("NVIDIA_API_KEYS", nvidiaKeys.trim());
      if (status.model) {
        saveHostSecret("NVIDIA_MODEL", status.model);
      } else {
        deleteHostSecret("NVIDIA_MODEL");
      }
      setNvidiaStatus(status);
      setNvidiaModel(status.model || "");
      setNvidiaKeys("");
      if (status.key_count > 0) void scanNvidiaModels();
      setNvidiaMsg(
        status.configured
          ? `NVIDIA backup active with ${status.key_count} key${status.key_count === 1 ? "" : "s"} rotating automatically when 9router fails.`
          : "Saved. Add at least one key and a model to activate the backup."
      );
    } catch (e: unknown) {
      setNvidiaErr(e instanceof Error ? e.message : "Failed saving NVIDIA backup");
    } finally {
      setNvidiaBusy(false);
    }
  };

  const clearNvidiaBackup = async () => {
    setNvidiaBusy(true);
    setNvidiaErr("");
    setNvidiaMsg("");
    try {
      const status = await api.updateNvidiaBackup({ clear: true });
      deleteHostSecret("NVIDIA_API_KEYS");
      deleteHostSecret("NVIDIA_MODEL");
      setNvidiaStatus(status);
      setNvidiaModel("");
      setNvidiaKeys("");
      setNvidiaMsg("NVIDIA backup removed. Engines talk to 9router directly again.");
    } catch (e: unknown) {
      setNvidiaErr(e instanceof Error ? e.message : "Failed clearing NVIDIA backup");
    } finally {
      setNvidiaBusy(false);
    }
  };

  const handlePkgUpdate = async () => {
    setPkgMsg("Updating package index…");
    try {
      const res = await api.pkgUpdate();
      setPkgMsg(`Indexed ${res.packages_indexed} ARM64 packages.`);
    } catch (e: unknown) {
      setPkgMsg(e instanceof Error ? e.message : "Update failed");
    }
  };

  const handlePkgInstall = async (pkgs: string[]) => {
    onClearPkgLogs();
    setPkgMsg(`Installing ${pkgs.join(", ")}…`);
    try {
      await api.pkgInstall(pkgs);
    } catch (e: unknown) {
      setPkgMsg(e instanceof Error ? e.message : "Install failed");
    }
  };

  const handlePkgReinstall = async (name: string) => {
    onClearPkgLogs();
    setPkgMsg(`Reinstalling ${name}…`);
    try {
      await api.pkgInstall([name], true);
    } catch (e: unknown) {
      setPkgMsg(e instanceof Error ? e.message : "Reinstall failed");
    }
  };

  const handlePkgUninstall = async (name: string) => {
    if (!window.confirm(`Uninstall ${name}? Its files are removed; shared dependencies stay.`)) return;
    try {
      const res = await api.pkgUninstall([name]);
      const r = res.results[0];
      setPkgMsg(r?.ok ? `${name} uninstalled.` : r?.error || `Failed uninstalling ${name}`);
      await loadAll();
    } catch (e: unknown) {
      setPkgMsg(e instanceof Error ? e.message : "Uninstall failed");
    }
  };

  const handleEngineUninstall = async (id: string, name: string) => {
    if (
      !window.confirm(
        `Uninstall ${name}? The engine binary is removed; its config and old sessions stay, so reinstalling restores it as it was.`
      )
    )
      return;
    try {
      await api.uninstallEngine(id);
      setPkgMsg(`${name} uninstalled.`);
      await loadAll();
    } catch (e: unknown) {
      setPkgMsg(e instanceof Error ? e.message : `Failed uninstalling ${name}`);
    }
  };

  const handlePkgSearch = async () => {
    try {
      setSearchResults(await api.pkgSearch(searchQ));
    } catch (e: unknown) {
      setPkgMsg(e instanceof Error ? e.message : "Search failed (update index first)");
    }
  };

  const handleSaveBridge = async (e: React.FormEvent) => {
    e.preventDefault();
    setBridgeErr("");
    try {
      await api.upsertBridge({
        name: bridgeName.trim(),
        kind: bridgeKind,
        host: bridgeHost.trim(),
        port: Number(bridgePort) || 22,
        username: bridgeUser.trim(),
        distro: "",
        remote_workdir: bridgeWorkdir.trim() || "~",
        command: bridgeCmd.trim() || "claude",
      });
      const list = await api.listBridges();
      setBridges(list);
      onBridgesChanged(list);
      setShowSshForm(false);
    } catch (e: unknown) {
      setBridgeErr(e instanceof Error ? e.message : "Failed saving host");
    }
  };

  const handleDeleteBridge = async (id: string) => {
    setBridgeErr("");
    try {
      await api.deleteBridge(id);
      const list = await api.listBridges();
      setBridges(list);
      onBridgesChanged(list);
    } catch (e: unknown) {
      setBridgeErr(e instanceof Error ? e.message : "Failed deleting host");
    }
  };

  const handleSaveWorkers = async () => {
    setSysErr("");
    try {
      const res = await api.updateSettings({ max_workers: maxWorkers });
      setMaxWorkers(res.max_workers);
      setSysMsg(`Concurrency limit set to ${res.max_workers}.`);
      window.setTimeout(() => setSysMsg(""), 2500);
    } catch (e: unknown) {
      setSysErr(e instanceof Error ? e.message : "Failed updating settings");
    }
  };

  const handleSavePermissionProfile = async (profile: "ask" | "workspace" | "full_auto") => {
    setPermissionProfile(profile);
    setSysErr("");
    try {
      const res = await api.updateSettings({ permission_profile: profile });
      setPermissionProfile(res.permission_profile);
      const label =
        res.permission_profile === "ask"
          ? "Ask"
          : res.permission_profile === "full_auto"
          ? "Full Auto"
          : "Workspace";
      setSysMsg(`Default permission profile set to ${label}.`);
      window.setTimeout(() => setSysMsg(""), 2500);
    } catch (e: unknown) {
      setSysErr(e instanceof Error ? e.message : "Failed updating permission profile");
    }
  };

  const runSessionStarter = async (fn: () => Promise<void>) => {
    setBusy(true);
    try {
      await fn();
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="modal-backdrop sheet-responsive" onClick={onClose}>
      <div className="modal modal-wide modal-settings" onClick={(e) => e.stopPropagation()}>
        <div className="sheet-handle-wrap" aria-hidden="true">
          <div className="sheet-handle" />
        </div>
        <div className="modal-head">
          <div className="modal-title">
            <span>Settings</span>
          </div>
          <button type="button" className="icon-btn" onClick={onClose} aria-label="Close">
            <X size={18} />
          </button>
        </div>

        <div className="settings-tabs">
          <button
            className={tab === "engines" ? "active" : ""}
            onClick={() => setTab("engines")}
          >
            <SlidersHorizontal size={14} /> Engines
          </button>
          <button
            className={tab === "models" ? "active" : ""}
            onClick={() => setTab("models")}
          >
            <Layers size={14} /> Models
          </button>
          <button
            className={tab === "connectors" ? "active" : ""}
            onClick={() => setTab("connectors")}
          >
            <Plug size={14} /> Connectors
          </button>
          <button
            className={tab === "mcp" ? "active" : ""}
            onClick={() => setTab("mcp")}
          >
            <Plug size={14} /> MCP
          </button>
          <button
            className={tab === "skills" ? "active" : ""}
            onClick={() => setTab("skills")}
          >
            <Sparkles size={14} /> Skills
          </button>
          <button
            className={tab === "browser" ? "active" : ""}
            onClick={() => setTab("browser")}
          >
            <Globe size={14} /> Browser
          </button>
          <button
            className={tab === "packages" ? "active" : ""}
            onClick={() => setTab("packages")}
          >
            <Package size={14} /> Packages
          </button>
          <button
            className={tab === "system" ? "active" : ""}
            onClick={() => setTab("system")}
          >
            <Cpu size={14} /> System
          </button>
        </div>

        <div className="modal-body settings-scroll">
          {tab === "engines" && (() => {
            const matchesFilter = (installedFlag: boolean) =>
              engineFilter === "all" ||
              (engineFilter === "installed" && installedFlag) ||
              (engineFilter === "not_installed" && !installedFlag);
            const totalEngines = enginesList.length || 12;
            const installedCount = enginesList.length
              ? enginesList.filter((e) => e.installed).length
              : Number(!!claudeStatus?.claude_installed) +
                Number(!!info?.opencode_available) +
                Number(!!agyStatus?.installed) +
                Number(!!codexStatus?.installed);
            const extraEngines = enginesList.filter((e) => !FLAGSHIP_ENGINE_IDS.has(e.id));
            const visibleExtraEngines = extraEngines.filter((e) => matchesFilter(e.installed));
            const configuredExtraCount = EXTRA_SECRET_FIELDS.filter(
              (f) => secretsStatus[f.key]?.configured
            ).length;

            const renderSecretRow = (f: { key: string; label: string; desc: string }) => {
              const st = secretsStatus[f.key];
              return (
                <div key={f.key} className="provider-row">
                  <div className="provider-meta">
                    <div className="provider-title-line">
                      <span className="provider-name">{f.label}</span>
                      <span className={`status-pill ${st?.configured ? "ok" : ""}`}>
                        {st?.configured ? `Configured (${st.hint})` : "Not set"}
                      </span>
                    </div>
                    <span className="provider-desc">{f.desc}</span>
                  </div>
                  <div className="secret-input-row">
                    <input
                      type={f.key.endsWith("_BASE_URL") || f.key.endsWith("_HOST") ? "text" : "password"}
                      placeholder={`Paste ${f.key}…`}
                      value={secretDrafts[f.key] || ""}
                      onChange={(e) =>
                        setSecretDrafts((d) => ({ ...d, [f.key]: e.target.value }))
                      }
                    />
                    <button
                      className="btn-sm btn-primary"
                      onClick={() => saveSecretKey(f.key)}
                      disabled={!secretDrafts[f.key]?.trim()}
                    >
                      Save
                    </button>
                    {st?.configured && (
                      <button
                        className="icon-btn"
                        onClick={() => clearSecretKey(f.key)}
                        title={`Remove ${f.key}`}
                        aria-label={`Remove ${f.key}`}
                      >
                        <Trash2 size={14} />
                      </button>
                    )}
                  </div>
                </div>
              );
            };

            return (
            <div className="settings-stack">
              <div className="section-split-head">
                <span>Native CLI Engines ({totalEngines})</span>
                <button
                  className="text-btn"
                  type="button"
                  onClick={refreshEngineStatuses}
                  aria-label="Refresh engine statuses"
                >
                  <RefreshCw size={13} /> Refresh
                </button>
              </div>

              <div className="engine-filter-row" role="tablist" aria-label="Filter engines">
                <button
                  type="button"
                  role="tab"
                  aria-selected={engineFilter === "all"}
                  className={`engine-filter-pill ${engineFilter === "all" ? "active" : ""}`}
                  onClick={() => setEngineFilter("all")}
                >
                  All ({totalEngines})
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={engineFilter === "installed"}
                  className={`engine-filter-pill ${engineFilter === "installed" ? "active" : ""}`}
                  onClick={() => setEngineFilter("installed")}
                >
                  Installed ({installedCount})
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={engineFilter === "not_installed"}
                  className={`engine-filter-pill ${engineFilter === "not_installed" ? "active" : ""}`}
                  onClick={() => setEngineFilter("not_installed")}
                >
                  Not installed ({Math.max(0, totalEngines - installedCount)})
                </button>
              </div>

              {pkgMsg && <div className="inspector-banner">{pkgMsg}</div>}

              {/* 1. Claude Code */}
              {matchesFilter(!!claudeStatus?.claude_installed) && (
              <div className="engine-card">
                <div className="engine-card-head">
                  <div>
                    <div className="engine-card-title">Claude Code</div>
                    <div className="engine-card-sub">
                      Official Linux ARM64 binary executed via native <code>glibc</code>.
                    </div>
                  </div>
                  <span className={`status-pill ${claudeStatus?.claude_installed ? "ok" : ""}`}>
                    {claudeStatus?.claude_installed
                      ? `v${claudeStatus.claude_version || "ready"}`
                      : "Not installed"}
                  </span>
                </div>
                <div className="status-pill-row">
                  <span
                    className={`status-pill ${
                      claudeStatus?.glibc_installed && claudeStatus?.bash_installed ? "ok" : ""
                    }`}
                  >
                    glibc + bash:{" "}
                    {claudeStatus?.glibc_installed && claudeStatus?.bash_installed
                      ? "Ready"
                      : claudeStatus?.glibc_installed
                      ? "glibc only"
                      : "Missing"}
                  </span>
                  <span className={`status-pill ${claudeStatus?.dns_configured ? "ok" : ""}`}>
                    DNS: {claudeStatus?.dns_configured ? "Ready" : "Missing"}
                  </span>
                </div>
                {claudeStatus?.claude_sha256 && (
                  <div className="sha-row mono">
                    SHA-256: {claudeStatus.claude_sha256.slice(0, 24)}…
                  </div>
                )}
                <div className="engine-actions">
                  <button
                    type="button"
                    className={`btn-sm ${
                      claudeStatus?.glibc_installed && claudeStatus?.bash_installed
                        ? "btn-secondary"
                        : "btn-primary"
                    }`}
                    onClick={() => handlePkgInstall(["glibc", "bash"])}
                  >
                    <Download size={12} /> Install glibc + bash
                  </button>
                  <button
                    type="button"
                    className={`btn-sm ${
                      claudeStatus?.glibc_installed && !claudeStatus?.claude_installed
                        ? "btn-primary"
                        : "btn-secondary"
                    }`}
                    onClick={handleInstallNativeClaude}
                  >
                    <Download size={12} /> {claudeStatus?.claude_installed ? "Update" : "Install"}
                  </button>
                  {claudeStatus?.claude_installed && (
                    <button type="button" className="btn-sm btn-secondary" onClick={() => handleEngineUninstall("claude", "Claude Code")}>
                      <Trash2 size={12} /> Uninstall
                    </button>
                  )}
                  <button
                    type="button"
                    className="btn-sm btn-secondary"
                    disabled={busy || !claudeStatus?.claude_installed}
                    onClick={() => runSessionStarter(onStartNativeClaudeSession)}
                  >
                    <TerminalSquare size={12} /> New Session
                  </button>
                </div>
                <div className="engine-note">
                  Run <code>claude</code> in Term to sign in. OAuth credentials in <code>~/.claude/</code> take precedence over API keys.
                </div>
              </div>
              )}

              {/* 2. OpenCode */}
              {matchesFilter(!!info?.opencode_available) && (
              <div className="engine-card">
                <div className="engine-card-head">
                  <div>
                    <div className="engine-card-title">OpenCode</div>
                    <div className="engine-card-sub">
                      Native Bionic ARM64 ACP v1 and TUI binary.
                    </div>
                  </div>
                  <span className={`status-pill ${info?.opencode_available ? "ok" : ""}`}>
                    {info?.opencode_available ? "Installed" : "Not installed"}
                  </span>
                </div>
                <div className="engine-actions">
                  <button
                    type="button"
                    className={`btn-sm ${info?.opencode_available ? "btn-secondary" : "btn-primary"}`}
                    onClick={() => handlePkgInstall(["opencode"])}
                  >
                    <Download size={12} /> {info?.opencode_available ? "Update" : "Install"}
                  </button>
                  {info?.opencode_available && (
                    <button type="button" className="btn-sm btn-secondary" onClick={() => handleEngineUninstall("opencode", "OpenCode")}>
                      <Trash2 size={12} /> Uninstall
                    </button>
                  )}
                  <button
                    type="button"
                    className="btn-sm btn-secondary"
                    disabled={busy || !info?.opencode_available}
                    onClick={() => runSessionStarter(onStartOpenCodeSession)}
                  >
                    <TerminalSquare size={12} /> New Session
                  </button>
                </div>
                <div className="engine-note">
                  Runs OpenCode ACP v1 and TUI with free promo models or API keys below.
                </div>
              </div>
              )}

              {/* 3. AGY CLI */}
              {matchesFilter(!!agyStatus?.installed) && (
              <div className="engine-card">
                <div className="engine-card-head">
                  <div>
                    <div className="engine-card-title">AGY CLI</div>
                    <div className="engine-card-sub">
                      Official Google Antigravity CLI (<code>{agyStatus?.platform || "android_arm64"}</code>) via ACP v1 and TUI.
                    </div>
                  </div>
                  <span className={`status-pill ${agyStatus?.installed ? "ok" : ""}`}>
                    {agyStatus?.installed ? `v${agyStatus.version || "ready"}` : "Not installed"}
                  </span>
                </div>
                {agyStatus?.sha512 && (
                  <div className="sha-row mono">
                    SHA-512: {agyStatus.sha512.slice(0, 24)}…
                  </div>
                )}
                <div className="engine-actions">
                  <button
                    type="button"
                    className={`btn-sm ${agyStatus?.installed ? "btn-secondary" : "btn-primary"}`}
                    onClick={handleInstallNativeAgy}
                  >
                    <Download size={12} /> {agyStatus?.installed ? "Update AGY CLI" : "Install AGY CLI"}
                  </button>
                  {agyStatus?.installed && (
                    <button type="button" className="btn-sm btn-secondary" onClick={() => handleEngineUninstall("agy", "AGY CLI")}>
                      <Trash2 size={12} /> Uninstall
                    </button>
                  )}
                  <button
                    type="button"
                    className="btn-sm btn-secondary"
                    disabled={busy || !agyStatus?.installed}
                    onClick={() => runSessionStarter(onStartAgySession)}
                  >
                    <TerminalSquare size={12} /> New Session
                  </button>
                </div>
                <div className="engine-note">
                  Run <code>agy login</code> in Term, or configure <code>GEMINI_API_KEY</code> below.
                </div>
              </div>
              )}

              {/* 4. Codex CLI */}
              {matchesFilter(!!codexStatus?.installed) && (
              <div className="engine-card">
                <div className="engine-card-head">
                  <div>
                    <div className="engine-card-title">Codex CLI</div>
                    <div className="engine-card-sub">
                      Official OpenAI Codex static binary (<code>{codexStatus?.platform || "aarch64-unknown-linux-musl"}</code>).
                    </div>
                  </div>
                  <span className={`status-pill ${codexStatus?.installed ? "ok" : ""}`}>
                    {codexStatus?.installed ? `v${codexStatus.version || "ready"}` : "Not installed"}
                  </span>
                </div>
                {codexStatus?.sha256 && (
                  <div className="sha-row mono">
                    SHA-256: {codexStatus.sha256.slice(0, 24)}…
                  </div>
                )}
                <div className="engine-actions">
                  <button
                    type="button"
                    className={`btn-sm ${codexStatus?.installed ? "btn-secondary" : "btn-primary"}`}
                    onClick={handleInstallNativeCodex}
                  >
                    <Download size={12} /> {codexStatus?.installed ? "Update Codex CLI" : "Install Codex CLI"}
                  </button>
                  {codexStatus?.installed && (
                    <button type="button" className="btn-sm btn-secondary" onClick={() => handleEngineUninstall("codex", "Codex CLI")}>
                      <Trash2 size={12} /> Uninstall
                    </button>
                  )}
                  <button
                    type="button"
                    className="btn-sm btn-secondary"
                    disabled={busy || !codexStatus?.installed}
                    onClick={() => runSessionStarter(onStartCodexSession)}
                  >
                    <TerminalSquare size={12} /> New Session
                  </button>
                </div>
                <div className="engine-note">
                  Run <code>codex login</code> in Term, or configure <code>OPENAI_API_KEY</code> below.
                </div>
              </div>
              )}

              {/* 5-12. Additional Native CLI Engines */}
              {visibleExtraEngines.map((eng) => (
                <div key={eng.id} className="engine-card">
                  <div className="engine-card-head">
                    <div>
                      <div className="engine-card-title">{eng.name}</div>
                      <div className="engine-card-sub">{eng.tagline}</div>
                    </div>
                    <span className={`status-pill ${eng.installed ? "ok" : ""}`}>
                      {eng.installed ? (eng.version ? `v${eng.version}` : "Installed") : "Not installed"}
                    </span>
                  </div>
                  <div className="status-pill-row engine-card-meta-row">
                    <span className="status-pill">{eng.protocol}</span>
                    <span className={`status-pill ${eng.prereqs_ready ? "ok" : ""}`}>
                      {eng.prereq_label}
                    </span>
                  </div>
                  {eng.sha256 && (
                    <div className="sha-row mono">
                      SHA-256: {eng.sha256.slice(0, 24)}…
                    </div>
                  )}
                  <div className="engine-actions">
                    <button
                      type="button"
                      className={`btn-sm ${eng.installed ? "btn-secondary" : "btn-primary"}`}
                      onClick={() => handleInstallEngine(eng)}
                    >
                      <Download size={12} /> {eng.installed ? "Update" : "Install"}
                    </button>
                    <button
                      type="button"
                      className="btn-sm btn-secondary"
                      disabled={busy || !eng.installed}
                      onClick={() => runSessionStarter(() => onStartEngineSession(eng.agent_kind))}
                    >
                      <TerminalSquare size={12} /> New Session
                    </button>
                    <button
                      type="button"
                      className="btn-sm btn-secondary"
                      disabled={busy || !eng.installed}
                      onClick={() => runSessionStarter(() => onOpenEngineTerminal(eng.agent_kind))}
                    >
                      Terminal
                    </button>
                    {eng.installed && (
                      <button
                        type="button"
                        className="btn-sm btn-secondary"
                        onClick={() => handleEngineUninstall(eng.id, eng.name)}
                      >
                        <Trash2 size={12} /> Uninstall
                      </button>
                    )}
                  </div>
                  <div className="engine-note">{eng.auth_hint}</div>
                </div>
              ))}

              {pkgLogs.length > 0 && (
                <pre className="pkg-log-box">{pkgLogs.join("\n")}</pre>
              )}

              <div className="section-split-head">
                <span className="section-label">API Providers</span>
              </div>
              <p className="modal-desc">
                API keys are stored encrypted with AndroidKeyStore (AES-256-GCM) and kept in memory by the local daemon.
                Single-provider engines only receive their own key. OpenCode receives the provider keys; your own terminal receives all of them.
              </p>
              {secretMsg && <div className="inspector-banner">{secretMsg}</div>}
              {secretErr && <div className="error-banner">{secretErr}</div>}

              <div className="settings-group">
                {PRIMARY_SECRET_FIELDS.map(renderSecretRow)}
                <button
                  type="button"
                  className="more-keys-toggle"
                  onClick={() => setShowMoreKeys((v) => !v)}
                >
                  {showMoreKeys ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                  <span>
                    More engine API keys ({EXTRA_SECRET_FIELDS.length}
                    {configuredExtraCount > 0 ? ` · ${configuredExtraCount} set` : ""})
                  </span>
                </button>
                {showMoreKeys && EXTRA_SECRET_FIELDS.map(renderSecretRow)}
              </div>

              <div className="section-split-head">
                <span className="section-label">Remote SSH Hosts</span>
                <button
                  type="button"
                  className="btn-sm btn-secondary"
                  onClick={() => setShowSshForm((v) => !v)}
                >
                  {showSshForm ? "Cancel" : "+ Add Host"}
                </button>
              </div>

              {bridgeErr && <div className="error-banner">{bridgeErr}</div>}

              {bridges.length > 0 && (
                <div className="settings-group">
                  {bridges.map((b) => (
                    <div key={b.id} className="provider-row compact">
                      <div>
                        <strong>{b.name}</strong>
                        <div className="mono preset-desc">
                          {b.kind === "ssh_host"
                            ? `ssh · ${b.username ? `${b.username}@` : ""}${b.host}:${b.port} → ${b.command}`
                            : `${b.kind} → ${b.command}`}
                        </div>
                      </div>
                      <button
                        className="icon-btn"
                        onClick={() => handleDeleteBridge(b.id)}
                        title="Delete profile"
                        aria-label={`Delete ${b.name}`}
                      >
                        <Trash2 size={15} />
                      </button>
                    </div>
                  ))}
                </div>
              )}

              {showSshForm && (
                <form className="bridge-form" onSubmit={handleSaveBridge}>
                  <div className="field-row">
                    <label className="field">
                      <span>Name</span>
                      <input
                        value={bridgeName}
                        onChange={(e) => setBridgeName(e.target.value)}
                        required
                      />
                    </label>
                    <label className="field">
                      <span>Kind</span>
                      <select
                        value={bridgeKind}
                        onChange={(e) => setBridgeKind(e.target.value as BridgeConfig["kind"])}
                      >
                        <option value="ssh_host">Remote SSH Host</option>
                        <option value="custom_local_command">Custom Local Command</option>
                      </select>
                    </label>
                  </div>
                  {bridgeKind === "ssh_host" && (
                    <div className="field-row">
                      <label className="field">
                        <span>Host</span>
                        <input
                          value={bridgeHost}
                          onChange={(e) => setBridgeHost(e.target.value)}
                          placeholder="server.example.com"
                          required
                        />
                      </label>
                      <label className="field">
                        <span>Port</span>
                        <input
                          type="number"
                          value={bridgePort}
                          onChange={(e) => setBridgePort(Number(e.target.value))}
                        />
                      </label>
                      <label className="field">
                        <span>Username</span>
                        <input
                          value={bridgeUser}
                          onChange={(e) => setBridgeUser(e.target.value)}
                          placeholder="dev"
                        />
                      </label>
                    </div>
                  )}
                  <div className="field-row">
                    {bridgeKind === "ssh_host" && (
                      <label className="field">
                        <span>Remote Workdir</span>
                        <input
                          value={bridgeWorkdir}
                          onChange={(e) => setBridgeWorkdir(e.target.value)}
                        />
                      </label>
                    )}
                    <label className="field">
                      <span>Command</span>
                      <input
                        className="mono"
                        value={bridgeCmd}
                        onChange={(e) => setBridgeCmd(e.target.value)}
                      />
                    </label>
                  </div>
                  <button className="btn-primary" type="submit">
                    Save Host
                  </button>
                </form>
              )}
            </div>
          ); })()}

          {tab === "models" && (
            <div className="settings-stack">
              <div className="section-split-head">
                <span className="section-label">9router (built-in)</span>
                <span className={`status-pill ${nineSvc?.running ? "ok" : ""}`}>
                  {nineSvc?.running
                    ? `Running · 127.0.0.1:${nineSvc.port}`
                    : nineSvc?.installed
                    ? `Installed${nineSvc.version ? ` v${nineSvc.version}` : ""} · stopped`
                    : "Not installed"}
                </span>
              </div>
              <p className="modal-desc">
                Run 9router inside SaIsoE Code — no Termux needed. It binds
                127.0.0.1:{nineSvc?.port || 20128} only. Moving from Termux: stop
                9router there, run{" "}
                <code>mkdir -p ~/storage/shared/9router-pindah &amp;&amp; cp -r ~/.9router/. ~/storage/shared/9router-pindah/</code>{" "}
                in Termux (run <code>termux-setup-storage</code> first if needed), then
                tap Import below — no Terminal needed here. Then Start and point the
                preset below at <code>http://localhost:20128</code>.
              </p>
              {nineSvcErr && <div className="error-banner">{nineSvcErr}</div>}
              <div className="settings-group">
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">Built-in 9router</span>
                    <span className="provider-desc">
                      {nineSvc?.installed
                        ? `v${nineSvc.version || "?"} in the app prefix`
                        : "Pinned npm package, installed into the app prefix"}
                    </span>
                  </div>
                  <div className="secret-input-row">
                    {!nineSvc?.installed && (
                      <button
                        className="btn-sm btn-primary"
                        disabled={!!nineSvcBusy}
                        onClick={() => void runNineSvc("install", api.installNineRouterService)}
                      >
                        {nineSvcBusy === "install" ? "Installing…" : "Install"}
                      </button>
                    )}
                    {nineSvc?.installed && !nineSvc.running && (
                      <button
                        className="btn-sm btn-primary"
                        disabled={!!nineSvcBusy}
                        onClick={() => void runNineSvc("start", api.startNineRouterService)}
                      >
                        {nineSvcBusy === "start" ? "Starting…" : "Start"}
                      </button>
                    )}
                    {nineSvc?.running && (
                      <>
                        <button
                          className="btn-sm btn-secondary"
                          disabled={!!nineSvcBusy}
                          onClick={() => void runNineSvc("restart", api.restartNineRouterService)}
                        >
                          Restart
                        </button>
                        <button
                          className="btn-sm btn-secondary"
                          disabled={!!nineSvcBusy}
                          onClick={() => void runNineSvc("stop", api.stopNineRouterService)}
                        >
                          Stop
                        </button>
                        <button
                          className="btn-sm btn-secondary"
                          onClick={() => void openNineDashboard()}
                        >
                          Open dashboard
                        </button>
                      </>
                    )}
                  </div>
                </div>
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">Auto-start</span>
                    <span className="provider-desc">Start built-in 9router when the app daemon starts</span>
                  </div>
                  <div className="secret-input-row">
                    <button
                      className={`btn-sm ${nineSvc?.autostart ? "btn-primary" : "btn-secondary"}`}
                      disabled={!!nineSvcBusy}
                      onClick={() =>
                        void runNineSvc("autostart", () =>
                          api.setNineRouterAutostart(!nineSvc?.autostart)
                        )
                      }
                    >
                      {nineSvc?.autostart ? "On" : "Off"}
                    </button>
                  </div>
                </div>
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">Dashboard password</span>
                    <span className="provider-desc">
                      {nineDashPw ? nineDashPw : "••••••••••••"} — generated by this app.
                      If you set your own password in Termux before importing, use that one.
                    </span>
                  </div>
                  <div className="secret-input-row">
                    <button className="btn-sm btn-secondary" onClick={() => void toggleNineDashPw()}>
                      {nineDashPw ? "Hide" : "Show"}
                    </button>
                    <button className="btn-sm btn-secondary" onClick={() => void copyNineDashPw()}>
                      Copy
                    </button>
                  </div>
                </div>
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">Import data from Termux</span>
                    <span className="provider-desc">
                      Folder in shared storage. Stop built-in 9router first; current
                      data is backed up automatically.
                    </span>
                  </div>
                  <div className="secret-input-row">
                    <input
                      type="text"
                      value={nineImportPath}
                      onChange={(e) => setNineImportPath(e.target.value)}
                    />
                    <label className="modal-desc">
                      <input
                        type="checkbox"
                        checked={nineImportDelete}
                        onChange={(e) => setNineImportDelete(e.target.checked)}
                      />{" "}
                      Delete source copy after import (contains provider keys)
                    </label>
                    <button
                      className="btn-sm btn-primary"
                      disabled={!!nineSvcBusy || !nineImportPath.trim()}
                      onClick={() => void importNineData()}
                    >
                      {nineSvcBusy === "import" ? "Importing…" : "Import"}
                    </button>
                  </div>
                </div>
                {nineImportMsg && <div className="inspector-banner">{nineImportMsg}</div>}
                {nineSvc?.log_tail && nineSvc.log_tail.length > 0 && (
                  <pre className="modal-desc" style={{ whiteSpace: "pre-wrap" }}>
                    {nineSvc.log_tail.slice(-6).join("\n")}
                  </pre>
                )}
              </div>
              <div className="section-split-head">
                <span className="section-label">9router preset</span>
                <span className={`status-pill ${nineStatus?.configured ? "ok" : ""}`}>
                  {nineStatus?.configured
                    ? `Active${nineStatus.key_hint ? ` (${nineStatus.key_hint})` : ""}`
                    : nineStatus?.base_url
                    ? "Address saved, key missing"
                    : "Not set"}
                </span>
              </div>
              <p className="modal-desc">
                Fill in once: Claude Code, Codex, OpenCode, Direct
                API — and AGY when its model source below is 9router —
                are pointed at your 9router. The address may be a
                localhost or Tailscale host (with or without <code>/v1</code>); the model
                must be a 9router combo/model with tool calling. The key is stored in
                AndroidKeyStore and only handed to those engines — engine config files
                reference it by environment variable, never in plain text.
              </p>
              {nineMsg && <div className="inspector-banner">{nineMsg}</div>}
              {(nineErr || nineStatus?.error) && (
                <div className="error-banner">{nineErr || nineStatus?.error}</div>
              )}
              <div className="settings-group">
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">9router address</span>
                    <span className="provider-desc">
                      e.g. http://100.x.x.x:20128 (Tailscale) — /v1 suffix optional
                    </span>
                  </div>
                  <div className="secret-input-row">
                    <input
                      type="text"
                      placeholder="http://host:20128"
                      value={nineBaseUrl}
                      onChange={(e) => setNineBaseUrl(e.target.value)}
                    />
                  </div>
                </div>
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">9router API key</span>
                    <span className="provider-desc">
                      {nineStatus?.key_configured
                        ? "Saved — leave empty to keep it"
                        : "Your own 9router key"}
                    </span>
                  </div>
                  <div className="secret-input-row">
                    <input
                      type="password"
                      placeholder={nineStatus?.key_configured ? "••••••••" : "Paste 9router key…"}
                      value={nineApiKey}
                      onChange={(e) => setNineApiKey(e.target.value)}
                    />
                  </div>
                </div>
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">Default model / combo</span>
                    <span className="provider-desc">9router combo or model name</span>
                  </div>
                  <div className="secret-input-row">
                    <input
                      type="text"
                      placeholder="combo name"
                      value={nineModel}
                      onChange={(e) => setNineModel(e.target.value)}
                    />
                    <button
                      type="button"
                      className="btn-sm btn-secondary"
                      onClick={() => void scanNineModels()}
                      disabled={nineScan.busy || (!nineBaseUrl.trim() && !nineStatus?.base_url)}
                    >
                      <RefreshCw size={12} /> {nineScan.busy ? "Scanning…" : "Scan models"}
                    </button>
                    <button
                      className="btn-sm btn-primary"
                      onClick={() => void saveNineRouter()}
                      disabled={nineBusy || !nineBaseUrl.trim()}
                    >
                      Save preset
                    </button>
                    {(nineStatus?.base_url || nineStatus?.key_configured) && (
                      <button
                        className="icon-btn"
                        onClick={() => void clearNineRouter()}
                        disabled={nineBusy}
                        title="Remove 9router preset"
                        aria-label="Remove 9router preset"
                      >
                        <Trash2 size={14} />
                      </button>
                    )}
                  </div>
                </div>
                {offlineMode ? (
                  <>
                    <p className="modal-desc">
                      Mode offline aktif: picker menampilkan model GGUF lokal
                      terdownload, bukan daftar 9router. Tap untuk memakai di engine.
                    </p>
                    <ModelPicker
                      scan={offlinePickerScan}
                      selected={offline?.preset_model || ""}
                      onFilter={setOfflinePickerFilter}
                      onPick={(id) => void useOfflinePreset(id, true)}
                    />
                  </>
                ) : (
                  <ModelPicker
                    scan={nineScan}
                    selected={nineModel}
                    onFilter={(v) => setNineScan((st) => ({ ...st, filter: v }))}
                    onPick={(id) => setNineModel(id)}
                  />
                )}
              </div>
              <div className="section-split-head">
                <span className="section-label">Sumber model AGY</span>
                <span className={`status-pill ${agySource === "builtin" ? "" : "ok"}`}>
                  {agySource === "builtin"
                    ? "Bawaan AGY"
                    : `9router${agyModel.trim() ? ` · ${agyModel.trim()}` : ""}`}
                </span>
              </div>
              <p className="modal-desc">
                AGY saja — engine lain tidak berubah. Ganti sumber berlaku
                di <strong>sesi AGY baru</strong>; sesi yang sedang jalan
                tidak dihentikan atau diubah paksa.
                {offline?.mode === "offline" && (
                  <>
                    {" "}Routing saat ini <strong>offline</strong>: kalau sumber
                    AGY bawaan, AGY tetap online lewat login-nya sendiri
                    (bawaan menang untuk AGY), engine lain tetap offline
                    GGUF. Kalau sumber AGY 9router, AGY ikut offline GGUF
                    seperti engine lain.
                  </>
                )}
                {(offline?.mode === "combo" || offline?.mode === "combo_offline") && (
                  <>
                    {" "}Routing saat ini <strong>combo</strong>: sumber bawaan
                    membuat AGY langsung ke login-nya sendiri tanpa fallback
                    offline/9router; sumber 9router membuat AGY ikut urutan
                    combo. Engine lain tetap combo.
                  </>
                )}
              </p>
              {agyMsg && <div className="inspector-banner">{agyMsg}</div>}
              {agyErr && <div className="error-banner">{agyErr}</div>}
              <div className="settings-group">
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">Bawaan AGY (agy login)</span>
                    <span className="provider-desc">
                      Model asli AGY dari login kamu. Preset 9router tidak
                      diset ke AGY (endpoint/key preset tidak dipakai, request
                      tidak lewat proxy), entri settings.json buatan app
                      dibersihkan, login &amp; setting buatanmu tidak disentuh.
                      Picker menampilkan daftar model asli AGY.
                    </span>
                  </div>
                  <div className="secret-input-row">
                    <button
                      type="button"
                      className={`btn-sm ${agySource === "builtin" ? "btn-primary" : "btn-secondary"}`}
                      onClick={() => setAgySource("builtin")}
                    >
                      {agySource === "builtin" ? "Dipilih" : "Pilih"}
                    </button>
                  </div>
                </div>
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">9router (pilih model/combo)</span>
                    <span className="provider-desc">
                      AGY diarahkan ke 9router lewat proxy daemon, model/combo
                      khusus AGY bisa beda dari preset engine lain. Kosongkan
                      untuk ikut Default model / combo preset di atas.
                      Catatan: picker di dalam AGY bisa tetap menampilkan
                      label Gemini bawaannya — itu cuma label, request tetap
                      diarahkan proxy ke model/combo terpilih.
                    </span>
                  </div>
                  <div className="secret-input-row">
                    <button
                      type="button"
                      className={`btn-sm ${agySource === "nine_router" ? "btn-primary" : "btn-secondary"}`}
                      onClick={() => setAgySource("nine_router")}
                    >
                      {agySource === "nine_router" ? "Dipilih" : "Pilih"}
                    </button>
                  </div>
                </div>
                {agySource === "nine_router" && (
                  <>
                    <div className="provider-row">
                      <div className="provider-meta">
                        <span className="provider-name">Model/combo khusus AGY</span>
                        <span className="provider-desc">
                          {agyModel.trim()
                            ? `AGY memakai ${agyModel.trim()}; engine lain tetap ${nineModel.trim() || "model preset"}.`
                            : `Kosong = ikut preset (${nineModel.trim() || "belum diisi"}). Scan lalu tap model untuk memilih khusus AGY.`}
                          {!nineStatus?.configured &&
                            " Preset 9router belum aktif: AGY baru diarahkan setelah alamat + key preset tersimpan."}
                        </span>
                      </div>
                      <div className="secret-input-row">
                        <input
                          type="text"
                          placeholder={nineModel.trim() || "combo name"}
                          value={agyModel}
                          onChange={(e) => setAgyModel(e.target.value)}
                        />
                        <button
                          type="button"
                          className="btn-sm btn-secondary"
                          onClick={() => void scanNineModels()}
                          disabled={nineScan.busy || (!nineBaseUrl.trim() && !nineStatus?.base_url)}
                        >
                          <RefreshCw size={12} /> {nineScan.busy ? "Scanning…" : "Scan models"}
                        </button>
                      </div>
                    </div>
                    <ModelPicker
                      scan={{ ...nineScan, filter: agyPickerFilter }}
                      selected={agyModel}
                      onFilter={setAgyPickerFilter}
                      onPick={(id) => setAgyModel(id)}
                    />
                  </>
                )}
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">Simpan sumber AGY</span>
                    <span className="provider-desc">
                      Berlaku di sesi AGY baru.
                    </span>
                  </div>
                  <div className="secret-input-row">
                    <button
                      className="btn-sm btn-primary"
                      onClick={() => void saveAgySource()}
                      disabled={agyBusy}
                    >
                      {agyBusy ? "Menyimpan…" : "Simpan"}
                    </button>
                  </div>
                </div>
              </div>
              <div className="section-split-head">
                <span className="section-label">NVIDIA NIM (backup 9router)</span>
                <span className={`status-pill ${nvidiaStatus?.configured ? "ok" : ""}`}>
                  {nvidiaStatus?.configured
                    ? `Active · ${nvidiaStatus.key_count} key${nvidiaStatus.key_count === 1 ? "" : "s"}`
                    : nvidiaStatus && nvidiaStatus.key_count > 0
                    ? `${nvidiaStatus.key_count} keys saved, model missing`
                    : "Not set"}
                </span>
              </div>
              <p className="modal-desc">
                Optional backup: when 9router answers 429/5xx or cannot be reached,
                Claude Code, Codex, OpenCode and Direct API fall back to
                NVIDIA NIM through the local daemon proxy.
                Paste as many <code>nvapi-</code> keys as you like, one per line — they
                rotate automatically and a rate-limited key cools down for a minute.
                Keys stay in AndroidKeyStore and only the daemon proxy uses them; they
                are never written to engine configs. AGY in 9router mode goes
                through the daemon proxy only to rewrite its built-in Gemini
                label to your combo; it has no NVIDIA fallback. AGY in
                built-in mode does not use the proxy at all.
              </p>
              {nvidiaMsg && <div className="inspector-banner">{nvidiaMsg}</div>}
              {nvidiaErr && <div className="error-banner">{nvidiaErr}</div>}
              <div className="settings-group">
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">NVIDIA API keys</span>
                    <span className="provider-desc">
                      {nvidiaStatus && nvidiaStatus.key_count > 0
                        ? `${nvidiaStatus.key_count} saved — leave empty to keep them, paste to replace`
                        : "One nvapi- key per line"}
                    </span>
                  </div>
                  <div className="secret-input-row">
                    <textarea
                      rows={3}
                      placeholder={"nvapi-...\nnvapi-..."}
                      value={nvidiaKeys}
                      onChange={(e) => setNvidiaKeys(e.target.value)}
                      autoComplete="off"
                      spellCheck={false}
                    />
                  </div>
                </div>
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">NVIDIA model</span>
                    <span className="provider-desc">Hosted NIM model with tool calling</span>
                  </div>
                  <div className="secret-input-row">
                    <input
                      type="text"
                      placeholder="nvidia/llama-3.3-nemotron-super-49b-v1.5"
                      value={nvidiaModel}
                      onChange={(e) => setNvidiaModel(e.target.value)}
                    />
                    <button
                      type="button"
                      className="btn-sm btn-secondary"
                      onClick={() => void scanNvidiaModels()}
                      disabled={nvidiaScan.busy}
                    >
                      <RefreshCw size={12} /> {nvidiaScan.busy ? "Scanning…" : "Scan models"}
                    </button>
                    <button
                      className="btn-sm btn-primary"
                      onClick={() => void saveNvidiaBackup()}
                      disabled={nvidiaBusy}
                    >
                      Save preset
                    </button>
                    {nvidiaStatus && (nvidiaStatus.key_count > 0 || nvidiaStatus.model) && (
                      <button
                        className="icon-btn"
                        onClick={() => void clearNvidiaBackup()}
                        disabled={nvidiaBusy}
                        title="Remove NVIDIA backup"
                        aria-label="Remove NVIDIA backup"
                      >
                        <Trash2 size={14} />
                      </button>
                    )}
                  </div>
                </div>
                {offlineMode ? (
                  <p className="modal-desc">
                    Mode offline aktif: NVIDIA backup tidak dipakai. Model lokal
                    dipilih di picker Offline (GGUF) di bawah.
                  </p>
                ) : (
                  <ModelPicker
                    scan={nvidiaScan}
                    selected={nvidiaModel}
                    onFilter={(v) => setNvidiaScan((st) => ({ ...st, filter: v }))}
                    onPick={(id) => setNvidiaModel(id)}
                  />
                )}
              </div>

              <div className="section-split-head">
                <span className="section-label">Offline (GGUF)</span>
                <span className={`status-pill ${offline?.running ? "ok" : ""}`}>
                  {offline?.running
                    ? `Running · ${offline.active_model || ""}`
                    : offline?.preset_active
                    ? "Preset aktif · server berhenti"
                    : offline?.llama_installed
                    ? "llama.cpp siap · berhenti"
                    : "llama.cpp belum terinstall"}
                </span>
              </div>
              <p className="modal-desc">
                Model AI jalan lokal di HP lewat llama.cpp (llama-server di
                127.0.0.1:{offline?.port || 18080}), tanpa internet sesudah
                model terdownload. Jujur: model 1.5-3B di HP 6 GB itu lambat
                dan tool-calling-nya lemah — ini cadangan saat offline, bukan
                pengganti Buddy. RAM: {offline ? `${offline.ram_available_mb} MB bebas dari ${offline.ram_total_mb} MB` : "-"}.
              </p>
              {offlineMsg && <div className="inspector-banner">{offlineMsg}</div>}
              {offlineErr && <div className="error-banner">{offlineErr}</div>}
              {offline?.download && (offline.download.active || offline.download.error) && (
                <div className={offline.download.error ? "error-banner" : "inspector-banner"}>
                  {offline.download.error
                    ? offline.download.error
                    : `Download ${offline.download.file}: ${(offline.download.downloaded / 1048576).toFixed(0)} / ${offline.download.total ? (offline.download.total / 1048576).toFixed(0) : "?"} MB${offline.download.total ? ` (${Math.floor((offline.download.downloaded * 100) / offline.download.total)}%)` : ""}`}
                  {offline.download.active && (
                    <button className="btn-sm btn-secondary" onClick={() => void runOffline("cancel", api.offlineDownloadCancel)}>
                      Cancel (resume nanti)
                    </button>
                  )}
                </div>
              )}
              <div className="settings-group">
                {!offline?.llama_installed && (
                  <div className="provider-row">
                    <div className="provider-meta">
                      <span className="provider-name">llama.cpp</span>
                      <span className="provider-desc">Paket Termux llama-cpp (~9 MB), sekali install</span>
                    </div>
                    <div className="secret-input-row">
                      <button
                        className="btn-sm btn-primary"
                        disabled={!!offlineBusy}
                        onClick={() => void runOffline("install-llama", async () => {
                          await api.pkgInstall(["llama-cpp"]);
                          return api.getOffline();
                        }, "Install llama-cpp dimulai; cek tab Packages, lalu kembali ke sini.")}
                      >
                        Install llama.cpp
                      </button>
                    </div>
                  </div>
                )}
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">Konteks llama-server (-c)</span>
                    <span className="provider-desc">
                      Default 16384 kalau RAM cukup (prompt Claude Code ~14782 token,
                      Codex ~8507; 4096 kepanjangan). Estimasi untuk{" "}
                      {offline?.context_model || "model terpilih"} dari RAM bebas yang
                      dibaca daemon ({offline ? `${offline.ram_available_mb} MB bebas dari ${offline.ram_total_mb} MB` : "-"}).
                      {offline?.running
                        ? ` Server jalan dengan konteks ${offline.context_running ?? "-"}${offline.context_running !== offline.context_size ? `; pilihan ${offline.context_size} berlaku setelah Restart` : ""}.`
                        : ""}
                    </span>
                  </div>
                  <div className="secret-input-row">
                    <select
                      value={offline?.context_size ?? 16384}
                      disabled={!!offlineBusy}
                      onChange={(e) => void changeOfflineContext(Number(e.target.value))}
                      aria-label="Konteks llama-server"
                    >
                      {(offline?.context_options || []).map((o) => (
                        <option key={o.size} value={o.size}>
                          {o.size} token · estimasi ~{o.est_ram_mb} MB{o.fits_available ? "" : " · RAM mungkin kurang"}
                        </option>
                      ))}
                    </select>
                    {offline?.running && offline.active_model && offline.context_running !== offline.context_size && (
                      <button
                        className="btn-sm btn-primary"
                        disabled={!!offlineBusy}
                        onClick={() => void startOffline(offline.active_model || "")}
                      >
                        {offlineBusy === "start" ? "Restart…" : "Restart dengan konteks ini"}
                      </button>
                    )}
                  </div>
                </div>
                {offline?.context_warning && (
                  <div className="error-banner">{offline.context_warning}</div>
                )}
                {(offline?.catalog || []).map((m) => {
                  const local = offline?.models.find((x) => x.name === m.file);
                  const ready = !!local && local.size > 0;
                  return (
                    <div className="provider-row" key={m.id}>
                      <div className="provider-meta">
                        <span className="provider-name">{m.label}</span>
                        <span className="provider-desc">
                          {(m.size / 1073741824).toFixed(2)} GB · {m.note}
                          {local && local.partial_bytes > 0 && !ready
                            ? ` · terdownload sebagian ${(local.partial_bytes / 1048576).toFixed(0)} MB, download lagi untuk resume`
                            : ""}
                        </span>
                      </div>
                      <div className="secret-input-row">
                        {!ready && (
                          <button
                            className="btn-sm btn-primary"
                            disabled={!!offlineBusy || !!offline?.download?.active}
                            onClick={() => void runOffline("download", () => api.offlineDownload({ catalog_id: m.id }))}
                          >
                            {local && local.partial_bytes > 0 ? "Resume download" : "Download"}
                          </button>
                        )}
                        {ready && offline?.active_model !== m.file && (
                          <button
                            className="btn-sm btn-primary"
                            disabled={!!offlineBusy || !offline?.llama_installed}
                            onClick={() => void startOffline(m.file)}
                          >
                            {offlineBusy === "start" ? "Loading model…" : "Start"}
                          </button>
                        )}
                      </div>
                    </div>
                  );
                })}
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">Download dari URL Hugging Face</span>
                    <span className="provider-desc">Paste link file .gguf (resolve/blob), resume otomatis</span>
                  </div>
                  <div className="secret-input-row">
                    <input type="text" placeholder="https://huggingface.co/.../model.gguf" value={offlineUrl} onChange={(e) => setOfflineUrl(e.target.value)} />
                    <button className="btn-sm btn-primary" disabled={!!offlineBusy || !offlineUrl.trim() || !!offline?.download?.active} onClick={() => void runOffline("download-url", () => api.offlineDownload({ url: offlineUrl.trim() }))}>
                      Download
                    </button>
                  </div>
                </div>
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">Pakai file GGUF lokal</span>
                    <span className="provider-desc">Path file di storage HP, didaftarkan tanpa copy</span>
                  </div>
                  <div className="secret-input-row">
                    <input type="text" value={offlinePath} onChange={(e) => setOfflinePath(e.target.value)} />
                    <button className="btn-sm btn-primary" disabled={!!offlineBusy || !offlinePath.trim()} onClick={() => void runOffline("import", () => api.offlineImport(offlinePath.trim()), "Model lokal terdaftar.")}>
                      Daftarkan
                    </button>
                  </div>
                </div>
                {(offline?.models || []).filter((m) => m.size > 0).map((m) => (
                  <div className="provider-row" key={m.path}>
                    <div className="provider-meta">
                      <span className="provider-name">{m.name}</span>
                      <span className="provider-desc">
                        {(m.size / 1073741824).toFixed(2)} GB{m.external ? " · file lokal" : ""}
                        {offline?.active_model === m.name ? " · sedang jalan" : ""}
                        {offline?.preset_active && offline?.preset_model === m.name ? " · preset engine" : ""}
                      </span>
                    </div>
                    <div className="secret-input-row">
                      {offline?.active_model !== m.name && (
                        <button className="btn-sm btn-secondary" disabled={!!offlineBusy || !offline?.llama_installed} onClick={() => void startOffline(m.name)}>
                          Start
                        </button>
                      )}
                      {offline?.active_model === m.name && (
                        <button className="btn-sm btn-secondary" disabled={!!offlineBusy} onClick={() => void runOffline("stop", api.offlineStop, "llama-server berhenti.")}>
                          Stop
                        </button>
                      )}
                      {!(offline?.preset_active && offline?.preset_model === m.name) ? (
                        <button className="btn-sm btn-primary" disabled={!!offlineBusy} onClick={() => void useOfflinePreset(m.name, true)}>
                          Pakai di engine
                        </button>
                      ) : (
                        <button className="btn-sm btn-secondary" disabled={!!offlineBusy} onClick={() => void useOfflinePreset(m.name, false)}>
                          Kembali ke Buddy
                        </button>
                      )}
                      <button className="btn-sm btn-secondary" disabled={!!offlineBusy} onClick={() => { if (window.confirm(m.external ? "Lepas pendaftaran model ini? File aslinya tidak dihapus." : "Hapus model ini dari HP?")) void runOffline("delete", () => api.offlineDelete(m.name)); }}>
                        Hapus
                      </button>
                    </div>
                  </div>
                ))}
                {offline?.openai_base_url && (
                  <div className="provider-row">
                    <div className="provider-meta">
                      <span className="provider-name">Endpoint untuk didaftarkan di 9router</span>
                      <span className="provider-desc">
                        {offline.openai_base_url} · API key acak per instalasi di bawah
                        (jangan dibagikan).
                      </span>
                    </div>
                    <div className="secret-input-row">
                      <input type="text" readOnly value={offline.api_key || ""} />
                      <button className="btn-sm btn-secondary" onClick={() => void navigator.clipboard?.writeText(offline.api_key || "")}>
                        Copy key
                      </button>
                    </div>
                  </div>
                )}
                {offline?.log_tail && offline.log_tail.length > 0 && (
                  <pre className="modal-desc" style={{ whiteSpace: "pre-wrap" }}>
                    {offline.log_tail.slice(-6).join("\n")}
                  </pre>
                )}
              </div>

            </div>
          )}

          {tab === "connectors" && (
            <div className="settings-stack">
              <p className="modal-desc">
                Tokens entered once, stored encrypted in AndroidKeyStore,
                never shown again and never written to engine config files
                or .gitconfig. Every engine and terminal session receives
                them as environment variables, so git, GitHub API calls
                and wrangler work without re-typing.
              </p>
              {connMsg && <div className="inspector-banner">{connMsg}</div>}
              {connErr && <div className="error-banner">{connErr}</div>}

              <div className="section-split-head">
                <span className="section-label">GitHub</span>
                <span className={`status-pill ${connStatus?.github.configured ? "ok" : ""}`}>
                  {connStatus?.github.configured
                    ? `Connected${connStatus.github.label ? ` as ${connStatus.github.label}` : ""}`
                    : "Not connected"}
                </span>
              </div>
              <div className="settings-group">
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">Personal access token</span>
                    <span className="provider-desc">
                      {connStatus?.github.configured
                        ? "Saved — leave empty to keep it. "
                        : "Classic or fine-grained PAT. "}
                      Injected as GH_TOKEN / GITHUB_TOKEN; git https uses a
                      credential helper that reads the env, so clone/push
                      just work. {connLastTest(connStatus?.github.last_test ?? null)}
                    </span>
                  </div>
                  <div className="secret-input-row">
                    <input
                      type="password"
                      placeholder={connStatus?.github.configured ? "••••••••" : "Paste GitHub PAT…"}
                      value={ghToken}
                      onChange={(e) => setGhToken(e.target.value)}
                    />
                    <button
                      type="button"
                      className="btn-sm btn-primary"
                      disabled={connBusy !== "" || (!ghToken.trim() && !connStatus?.github.configured)}
                      onClick={() => void saveGithubConnector()}
                    >
                      {connBusy === "github" ? "Saving…" : "Save"}
                    </button>
                    <button
                      type="button"
                      className="btn-sm btn-secondary"
                      disabled={connBusy !== "" || (!ghToken.trim() && !connStatus?.github.configured)}
                      onClick={() => void testGithubConnector()}
                    >
                      {connBusy === "github-test" ? "Testing…" : "Test connection"}
                    </button>
                    {connStatus?.github.configured && (
                      <button
                        type="button"
                        className="icon-btn"
                        aria-label="Remove GitHub connector"
                        disabled={connBusy !== ""}
                        onClick={() => void clearGithubConnector()}
                      >
                        <Trash2 size={14} />
                      </button>
                    )}
                  </div>
                </div>
              </div>

              <div className="settings-group">{connectorAccessRow("github")}</div>

              <div className="section-split-head">
                <span className="section-label">Cloudflare</span>
                <span className={`status-pill ${connStatus?.cloudflare.configured ? "ok" : ""}`}>
                  {connStatus?.cloudflare.configured
                    ? `Connected${connStatus.cloudflare.label ? ` — ${connStatus.cloudflare.label}` : ""}`
                    : "Not connected"}
                </span>
              </div>
              <div className="settings-group">
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">API token</span>
                    <span className="provider-desc">
                      {connStatus?.cloudflare.configured
                        ? "Saved — leave empty to keep it. "
                        : "Cloudflare API token (not the global key). "}
                      Injected as CLOUDFLARE_API_TOKEN so wrangler runs
                      without a browser login. {connLastTest(connStatus?.cloudflare.last_test ?? null)}
                    </span>
                  </div>
                  <div className="secret-input-row">
                    <input
                      type="password"
                      placeholder={connStatus?.cloudflare.configured ? "••••••••" : "Paste Cloudflare API token…"}
                      value={cfToken}
                      onChange={(e) => setCfToken(e.target.value)}
                    />
                  </div>
                </div>
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">Account ID</span>
                    <span className="provider-desc">
                      {connStatus?.cloudflare.account_configured
                        ? "Saved — leave empty to keep it. "
                        : ""}
                      Injected as CLOUDFLARE_ACCOUNT_ID.
                    </span>
                  </div>
                  <div className="secret-input-row">
                    <input
                      type="text"
                      placeholder="Cloudflare account ID"
                      value={cfAccount}
                      onChange={(e) => setCfAccount(e.target.value)}
                    />
                    <button
                      type="button"
                      className="btn-sm btn-primary"
                      disabled={connBusy !== "" || (!cfToken.trim() && !connStatus?.cloudflare.configured)}
                      onClick={() => void saveCloudflareConnector()}
                    >
                      {connBusy === "cloudflare" ? "Saving…" : "Save"}
                    </button>
                    <button
                      type="button"
                      className="btn-sm btn-secondary"
                      disabled={connBusy !== "" || (!cfToken.trim() && !connStatus?.cloudflare.configured)}
                      onClick={() => void testCloudflareConnector()}
                    >
                      {connBusy === "cloudflare-test" ? "Testing…" : "Test connection"}
                    </button>
                    {connStatus?.cloudflare.configured && (
                      <button
                        type="button"
                        className="icon-btn"
                        aria-label="Remove Cloudflare connector"
                        disabled={connBusy !== ""}
                        onClick={() => void clearCloudflareConnector()}
                      >
                        <Trash2 size={14} />
                      </button>
                    )}
                  </div>
                </div>
              </div>
              <div className="settings-group">{connectorAccessRow("cloudflare")}</div>
            </div>
          )}

          {tab === "mcp" && (
            <div className="settings-stack">
              <p className="modal-desc">
                Add an MCP server once — it is merged into every supported
                engine's config (Claude Code, Codex, OpenCode, AGY),
                keeping your own entries. Env/header
                values are stored in AndroidKeyStore and referenced by name in
                engine configs, never written in plain text where the engine
                supports references. Engines without a proven MCP config
                format are listed below as not yet supported.
              </p>
              {mcpMsg && <div className="inspector-banner">{mcpMsg}</div>}
              {mcpErr && <div className="error-banner">{mcpErr}</div>}
              <div className="settings-group">
                {(mcpData?.servers || []).map((s) => {
                  const test = mcpTests[s.id];
                  return (
                    <div key={s.id} className="provider-row">
                      <div className="provider-meta">
                        <div className="provider-title-line">
                          <span className="provider-name">{s.name}</span>
                          <span className={`status-pill ${s.enabled ? "ok" : ""}`}>
                            {s.enabled ? "Enabled" : "Disabled"}
                          </span>
                        </div>
                        <span className="provider-desc mono">
                          {s.transport === "http"
                            ? s.url
                            : `${s.command} ${s.args.join(" ")}`.trim()}
                        </span>
                        {test && test !== "busy" && (
                          <span className="provider-desc">
                            {test.ok
                              ? `Test OK — tools: ${test.tools.join(", ") || "(none)"}`
                              : `Test failed: ${test.error}`}
                          </span>
                        )}
                      </div>
                      <div className="secret-input-row">
                        <button
                          type="button"
                          className="btn-sm btn-secondary"
                          disabled={test === "busy"}
                          onClick={() => void testMcpServer(s)}
                        >
                          {test === "busy" ? "Testing…" : "Test"}
                        </button>
                        <button
                          type="button"
                          className="btn-sm btn-secondary"
                          onClick={() => void toggleMcpServer(s)}
                        >
                          {s.enabled ? "Disable" : "Enable"}
                        </button>
                        <button
                          type="button"
                          className="btn-sm btn-secondary"
                          onClick={() => void deleteMcpServer(s)}
                        >
                          <Trash2 size={12} /> Delete
                        </button>
                      </div>
                    </div>
                  );
                })}
                {mcpData && mcpData.servers.length === 0 && (
                  <div className="provider-row">
                    <span className="provider-desc">No MCP servers yet. Add one below.</span>
                  </div>
                )}
              </div>
              <div className="section-split-head">
                <span className="section-label">Popular presets</span>
              </div>
              <div className="settings-group">
                {(mcpData?.presets || []).map((preset) => {
                  const test = mcpTests[preset.id];
                  const needsRuntime = !!preset.runtime && !preset.runtime_available;
                  return (
                    <div key={preset.id} className="provider-row">
                      <div className="provider-meta">
                        <div className="provider-title-line">
                          <span className="provider-name">{preset.name}</span>
                          <span className={`status-pill ${preset.installed || preset.transport === "builtin" ? "ok" : ""}`}>
                            {preset.transport === "builtin"
                              ? "Built in"
                              : preset.installed
                                ? "Installed"
                                : preset.transport}
                          </span>
                        </div>
                        <span className="provider-desc">{preset.description}</span>
                        <span className="provider-desc mono">
                          {preset.transport === "http"
                            ? preset.url
                            : preset.transport === "stdio"
                              ? `${preset.command} ${preset.args.join(" ")}`
                              : "saisoe-ctl browser_* tools"}
                        </span>
                        <span className="provider-desc">{preset.note}</span>
                        {needsRuntime && (
                          <span className="provider-desc">
                            Needs {preset.runtime} — install the {preset.runtime_package} package first.
                          </span>
                        )}
                        {test && test !== "busy" && (
                          <span className="provider-desc">
                            {test.ok
                              ? `Test OK — tools: ${test.tools.join(", ") || "(none)"}`
                              : `Test failed: ${test.error}`}
                          </span>
                        )}
                      </div>
                      {preset.transport !== "builtin" && (
                        <div className="secret-input-row">
                          {preset.key_label && (
                            <input
                              type="password"
                              placeholder={preset.key_label}
                              value={presetKeys[preset.id] || ""}
                              onChange={(e) =>
                                setPresetKeys((k) => ({ ...k, [preset.id]: e.target.value }))
                              }
                            />
                          )}
                          {needsRuntime ? (
                            <button
                              type="button"
                              className="btn-sm btn-secondary"
                              disabled={presetBusy === preset.id}
                              onClick={() => void installRuntimePackage(preset)}
                            >
                              {presetBusy === preset.id
                                ? "Installing…"
                                : `Install ${preset.runtime_package}`}
                            </button>
                          ) : (
                            <button
                              type="button"
                              className="btn-sm btn-primary"
                              disabled={presetBusy === preset.id}
                              onClick={() => void installPreset(preset)}
                            >
                              {presetBusy === preset.id
                                ? "Installing…"
                                : preset.installed
                                  ? "Reinstall preset"
                                  : "Install preset"}
                            </button>
                          )}
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
              <div className="section-split-head">
                <span className="section-label">Add MCP server</span>
              </div>
              <div className="settings-group">
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">ID / name</span>
                    <span className="provider-desc">ID: lowercase letters, digits, - or _</span>
                  </div>
                  <div className="secret-input-row">
                    <input
                      type="text"
                      placeholder="my-server"
                      value={mcpForm.id}
                      onChange={(e) => setMcpForm((f) => ({ ...f, id: e.target.value }))}
                    />
                    <input
                      type="text"
                      placeholder="Display name"
                      value={mcpForm.name}
                      onChange={(e) => setMcpForm((f) => ({ ...f, name: e.target.value }))}
                    />
                  </div>
                </div>
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">Transport</span>
                  </div>
                  <div className="secret-input-row">
                    <button
                      type="button"
                      className={`btn-sm ${mcpForm.transport === "stdio" ? "btn-primary" : "btn-secondary"}`}
                      onClick={() => setMcpForm((f) => ({ ...f, transport: "stdio" }))}
                    >
                      stdio (command)
                    </button>
                    <button
                      type="button"
                      className={`btn-sm ${mcpForm.transport === "http" ? "btn-primary" : "btn-secondary"}`}
                      onClick={() => setMcpForm((f) => ({ ...f, transport: "http" }))}
                    >
                      HTTP / SSE (URL)
                    </button>
                  </div>
                </div>
                {mcpForm.transport === "stdio" ? (
                  <>
                    <div className="provider-row">
                      <div className="provider-meta">
                        <span className="provider-name">Command / args</span>
                        <span className="provider-desc">e.g. npx with args -y @modelcontextprotocol/server-filesystem /sdcard</span>
                      </div>
                      <div className="secret-input-row">
                        <input
                          type="text"
                          placeholder="command"
                          value={mcpForm.command}
                          onChange={(e) => setMcpForm((f) => ({ ...f, command: e.target.value }))}
                        />
                        <input
                          type="text"
                          placeholder="args (space separated)"
                          value={mcpForm.args}
                          onChange={(e) => setMcpForm((f) => ({ ...f, args: e.target.value }))}
                        />
                      </div>
                    </div>
                    <div className="provider-row">
                      <div className="provider-meta">
                        <span className="provider-name">Environment</span>
                        <span className="provider-desc">One NAME=value per line; values go to the vault</span>
                      </div>
                      <div className="secret-input-row">
                        <textarea
                          placeholder={"MY_API_KEY=…"}
                          value={mcpForm.env}
                          onChange={(e) => setMcpForm((f) => ({ ...f, env: e.target.value }))}
                          rows={3}
                        />
                      </div>
                    </div>
                  </>
                ) : (
                  <>
                    <div className="provider-row">
                      <div className="provider-meta">
                        <span className="provider-name">URL</span>
                      </div>
                      <div className="secret-input-row">
                        <input
                          type="text"
                          placeholder="https://example.com/mcp"
                          value={mcpForm.url}
                          onChange={(e) => setMcpForm((f) => ({ ...f, url: e.target.value }))}
                        />
                      </div>
                    </div>
                    <div className="provider-row">
                      <div className="provider-meta">
                        <span className="provider-name">Headers</span>
                        <span className="provider-desc">One Name=value per line; values go to the vault</span>
                      </div>
                      <div className="secret-input-row">
                        <textarea
                          placeholder={"Authorization=Bearer …"}
                          value={mcpForm.headers}
                          onChange={(e) => setMcpForm((f) => ({ ...f, headers: e.target.value }))}
                          rows={3}
                        />
                      </div>
                    </div>
                  </>
                )}
                <div className="provider-row">
                  <div className="secret-input-row">
                    <button
                      type="button"
                      className="btn-sm btn-primary"
                      disabled={mcpBusy || !mcpForm.id.trim()}
                      onClick={() => void saveMcpServer()}
                    >
                      {mcpBusy ? "Saving…" : "Save & sync to engines"}
                    </button>
                  </div>
                </div>
              </div>
              <div className="section-split-head">
                <span className="section-label">Engine support</span>
              </div>
              <div className="settings-group">
                {(mcpData?.engines || []).map((e) => (
                  <div key={e.id} className="provider-row compact">
                    <div>
                      <span className="provider-name">{e.label}</span>{" "}
                      <span className={`status-pill ${e.mcp ? "ok" : ""}`}>
                        {e.mcp ? "MCP synced" : "Not yet supported"}
                      </span>
                      <div className="preset-desc">{e.note}</div>
                    </div>
                  </div>
                ))}
              </div>
            </div>
          )}

          {tab === "skills" && (
            <div className="settings-stack">
              <p className="modal-desc">
                Install a skill once — it is stored centrally and spread to
                every supported engine's skills folder (Claude Code, Codex,
                OpenCode). Ponytail and caveman
                skills come bundled with the app. Bundled skills can be
                disabled or deleted; your choice survives updates, and
                deleted ones only come back via Restore bundled skills.
                Skill scripts are never executed by SaIsoE Code; engines
                only read them.
              </p>
              {skillMsg && <div className="inspector-banner">{skillMsg}</div>}
              {skillErr && <div className="error-banner">{skillErr}</div>}
              <div className="settings-group">
                {(skillData?.skills || []).map((s) => (
                  <div key={s.name} className="provider-row">
                    <div className="provider-meta">
                      <div className="provider-title-line">
                        <span className="provider-name">{s.name}</span>
                        <span className={`status-pill ${s.enabled ? "ok" : ""}`}>
                          {s.enabled ? "Enabled" : "Disabled"}
                        </span>
                        {s.bundled && <span className="status-pill">Bundled</span>}
                      </div>
                      {s.description && <span className="provider-desc">{s.description}</span>}
                      <span className="provider-desc">
                        {s.engines
                          .map((e) => `${e.engine}: ${e.detail}`)
                          .join(" · ")}
                      </span>
                      {s.source && <span className="provider-desc mono">{s.source}</span>}
                    </div>
                    <div className="secret-input-row">
                      <button
                        type="button"
                        className="btn-sm btn-secondary"
                        onClick={() => void toggleSkill(s.name, !s.enabled)}
                      >
                        {s.enabled ? "Disable" : "Enable"}
                      </button>
                      <button
                        type="button"
                        className="btn-sm btn-secondary"
                        onClick={() => void deleteSkill(s.name)}
                      >
                        <Trash2 size={12} /> Delete
                      </button>
                    </div>
                  </div>
                ))}
                {skillData && skillData.skills.length === 0 && (
                  <div className="provider-row">
                    <span className="provider-desc">No skills yet. Install one below.</span>
                  </div>
                )}
              </div>
              <div>
                <button
                  type="button"
                  className="btn-sm btn-secondary"
                  disabled={skillBusy}
                  onClick={() => void restoreBundledSkills()}
                >
                  Restore bundled skills
                </button>
              </div>
              <div className="section-split-head">
                <span className="section-label">Install skill</span>
              </div>
              <div className="settings-group">
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">Source</span>
                  </div>
                  <div className="secret-input-row">
                    {(["github", "zip", "folder"] as const).map((src) => (
                      <button
                        key={src}
                        type="button"
                        className={`btn-sm ${skillSource === src ? "btn-primary" : "btn-secondary"}`}
                        onClick={() => setSkillSource(src)}
                      >
                        {src === "github" ? "GitHub URL" : src === "zip" ? "Zip file" : "Folder on phone"}
                      </button>
                    ))}
                  </div>
                </div>
                {skillSource === "github" && (
                  <div className="provider-row">
                    <div className="provider-meta">
                      <span className="provider-name">GitHub URL</span>
                      <span className="provider-desc">
                        Repo, /tree/branch/path, or raw SKILL.md URL
                      </span>
                    </div>
                    <div className="secret-input-row">
                      <input
                        type="text"
                        placeholder="https://github.com/owner/repo/tree/main/my-skill"
                        value={skillUrl}
                        onChange={(e) => setSkillUrl(e.target.value)}
                      />
                    </div>
                  </div>
                )}
                {skillSource === "folder" && (
                  <div className="provider-row">
                    <div className="provider-meta">
                      <span className="provider-name">Folder path</span>
                      <span className="provider-desc">Folder containing SKILL.md</span>
                    </div>
                    <div className="secret-input-row">
                      <input
                        type="text"
                        placeholder="/storage/emulated/0/my-skill"
                        value={skillPath}
                        onChange={(e) => setSkillPath(e.target.value)}
                      />
                    </div>
                  </div>
                )}
                <div className="provider-row">
                  <div className="provider-meta">
                    <span className="provider-name">Name (optional)</span>
                    <span className="provider-desc">Defaults to the SKILL.md name; ignored when the source bundles several skills (all are installed)</span>
                  </div>
                  <div className="secret-input-row">
                    <input
                      type="text"
                      placeholder="my-skill"
                      value={skillName}
                      onChange={(e) => setSkillName(e.target.value)}
                    />
                    {skillSource === "zip" ? (
                      <label className="btn-sm btn-primary">
                        {skillBusy ? "Installing…" : "Choose zip"}
                        <input
                          type="file"
                          accept=".zip"
                          style={{ display: "none" }}
                          onChange={(e) => onSkillZipFile(e.target.files?.[0] || null)}
                        />
                      </label>
                    ) : (
                      <button
                        type="button"
                        className="btn-sm btn-primary"
                        disabled={skillBusy}
                        onClick={() => void installSkill()}
                      >
                        {skillBusy ? "Installing…" : "Install & spread"}
                      </button>
                    )}
                  </div>
                </div>
              </div>
              <div className="section-split-head">
                <span className="section-label">Engine support</span>
              </div>
              <div className="settings-group">
                {(skillData?.engines || []).map((e) => (
                  <div key={e.id} className="provider-row compact">
                    <div>
                      <span className="provider-name">{e.label}</span>{" "}
                      <span className={`status-pill ${e.skills ? "ok" : ""}`}>
                        {e.skills ? "Skills spread" : "Not yet supported"}
                      </span>
                      <div className="preset-desc">{e.note}</div>
                    </div>
                  </div>
                ))}
              </div>
            </div>
          )}

          {tab === "browser" && (
            <div className="settings-stack">
              <p className="modal-desc">
                Built-in agent browser: a separate WebView (phone Chromium,
                its own profile and cookies) that every engine can drive
                through saisoe-ctl tools — browser_open, browser_text,
                browser_click, browser_type, browser_screenshot,
                browser_eval, browser_close. It is not full Chrome; sites
                that block WebViews may refuse. Only http/https opens, the
                daemon's own loopback port is refused, other localhost
                ports work for dev previews, and downloads never start.
              </p>
              {browserMsg && <div className="inspector-banner">{browserMsg}</div>}
              <div className="settings-group">
                <div className="provider-row">
                  <div className="provider-meta">
                    <div className="provider-title-line">
                      <span className="provider-name">Agent browser</span>
                      <span className={`status-pill ${browserStatus?.open ? "ok" : ""}`}>
                        {browserStatus?.open ? (browserStatus.minimized ? "Minimized" : "Open") : "Closed"}
                      </span>
                    </div>
                    <span className="provider-desc mono">
                      {browserStatus?.url || "No page open"}
                    </span>
                    {browserStatus?.title && (
                      <span className="provider-desc">{browserStatus.title}</span>
                    )}
                  </div>
                  <div className="secret-input-row">
                    <input
                      type="text"
                      placeholder="https://example.com"
                      value={browserUrl}
                      onChange={(e) => setBrowserUrl(e.target.value)}
                    />
                    <button
                      type="button"
                      className="btn-sm btn-primary"
                      disabled={browserBusy}
                      onClick={() => void openBrowserUrl()}
                    >
                      {browserBusy ? "Opening…" : browserUrl.trim() ? "Open URL" : "Open browser"}
                    </button>
                    <button
                      type="button"
                      className="btn-sm btn-secondary"
                      onClick={() => void refreshBrowser()}
                    >
                      Refresh
                    </button>
                    <button
                      type="button"
                      className="btn-sm btn-secondary"
                      onClick={() => void stopBrowser()}
                    >
                      Stop
                    </button>
                  </div>
                </div>
                <div className="provider-row">
                  <span className="provider-desc">
                    When an engine uses the browser, its window comes to the
                    front so you can watch. Take over any time with the URL
                    bar in that window. Back/Minimize there returns here
                    without closing the page — reopening shows the same
                    page. Only Stop closes it.
                    Screenshots are saved under ~/browser-screenshots/
                    unless the engine passes a path.
                  </span>
                </div>
              </div>
            </div>
          )}

          {tab === "packages" && (
            <div className="settings-stack">
              <p className="modal-desc">
                Native ARM64 packages rewritten for <code>id.volvasight.saisoecode</code>.
              </p>
              <div className="pkg-toolbar">
                <button className="btn-sm btn-secondary" onClick={handlePkgUpdate}>
                  <RefreshCw size={13} /> Update Index
                </button>
                <div className="pkg-search">
                  <input
                    placeholder="Search packages…"
                    value={searchQ}
                    onChange={(e) => setSearchQ(e.target.value)}
                    onKeyDown={(e) => e.key === "Enter" && handlePkgSearch()}
                  />
                  <button className="btn-sm btn-primary" onClick={handlePkgSearch}>
                    Search
                  </button>
                </div>
              </div>
              {pkgMsg && <div className="inspector-banner">{pkgMsg}</div>}

              <div className="preset-grid">
                {presets.filter((p) => p.name !== "opencode").map((p) => {
                  const instRec = installed.find((i) => i.package === p.name);
                  const isInst = !!instRec;
                  return (
                    <div key={p.name} className="preset-card">
                      <div>
                        <div className="mono preset-name">
                          {p.name}
                          {instRec ? ` · v${instRec.version}` : p.version ? ` · v${p.version}` : ""}
                          {!isInst && p.size ? ` · ~${Math.max(1, Math.round(p.size / 1048576))} MB` : ""}
                        </div>
                        <div className="preset-desc">{p.description}</div>
                      </div>
                      <div className="engine-actions">
                        <button
                          className={`btn-sm ${isInst ? "btn-secondary" : "btn-primary"}`}
                          onClick={() =>
                            isInst ? handlePkgReinstall(p.name) : handlePkgInstall([p.name])
                          }
                        >
                          <Download size={12} /> {isInst ? "Reinstall" : "Install"}
                        </button>
                        {isInst && (
                          <button
                            className="btn-sm btn-secondary"
                            onClick={() => handlePkgUninstall(p.name)}
                          >
                            <Trash2 size={12} /> Uninstall
                          </button>
                        )}
                      </div>
                    </div>
                  );
                })}
              </div>

              {searchResults.length > 0 && (
                <div className="settings-group">
                  {searchResults.slice(0, 15).map((r) => (
                    <div key={r.package} className="provider-row compact">
                      <div>
                        <span className="mono">{r.package}</span>{" "}
                        <span className="muted-label">{r.version}</span>
                        <div className="preset-desc">{r.description}</div>
                      </div>
                      <button
                        className="btn-sm btn-primary"
                        onClick={() => handlePkgInstall([r.package])}
                      >
                        Install
                      </button>
                    </div>
                  ))}
                </div>
              )}

              {pkgLogs.length > 0 && (
                <pre className="pkg-log-box">{pkgLogs.join("\n")}</pre>
              )}
            </div>
          )}

          {tab === "system" && (
            <div className="settings-stack">
              <div className="engine-card">
                <div className="engine-card-head">
                  <div>
                    <div className="engine-card-title">Diagnostics</div>
                    <div className="engine-card-sub">
                      Daemon v{shellTest?.daemon_version || info?.version || "—"} · Shell
                      test runs bin/bash -lc 'echo ok; uname -a; dirname /a/b' with a clean environment, the way engines spawn it
                    </div>
                  </div>
                  <span className={`status-pill ${shellTest?.ok ? "ok" : ""}`}>
                    {shellTest ? (shellTest.ok ? "Shell OK" : "Shell failed") : "Not tested"}
                  </span>
                </div>
                <div className="engine-actions">
                  <button
                    type="button"
                    className="btn-sm btn-secondary"
                    disabled={shellTestBusy}
                    onClick={async () => {
                      setShellTestBusy(true);
                      setShellTestErr("");
                      try {
                        setShellTest(await api.shellTest());
                      } catch (e) {
                        setShellTestErr(e instanceof Error ? e.message : String(e));
                      } finally {
                        setShellTestBusy(false);
                      }
                    }}
                  >
                    <TerminalSquare size={13} /> {shellTestBusy ? "Testing…" : "Shell test"}
                  </button>
                </div>
                {shellTestErr && <div className="engine-note">{shellTestErr}</div>}
                {shellTest && (
                  <div className="engine-note">
                    bash shim: {shellTest.bash_is_shim ? "installed" : "missing"} · real
                    bash: {shellTest.bash_real_present ? "present" : "missing"} · exit{" "}
                    {shellTest.exit_code ?? "—"}
                    {shellTest.stdout && (
                      <>
                        <br />
                        {shellTest.stdout}
                      </>
                    )}
                    {shellTest.stderr && (
                      <>
                        <br />
                        {shellTest.stderr}
                      </>
                    )}
                  </div>
                )}
              </div>

              <div className="engine-card">
                <div className="engine-card-head">
                  <div>
                    <div className="engine-card-title">Log diagnostik AGY (browser)</div>
                    <div className="engine-card-sub">
                      {agyDiag
                        ? `${agyDiag.entries.length}/${agyDiag.capacity} entri terakhir (log berputar, maks ${Math.round(agyDiag.max_file_bytes / 1024)} KB). `
                        : ""}
                      Isinya hanya: nama tool yang dideklarasikan AGY di request Gemini
                      (functionDeclarations), ada/tidaknya functionCall di respons, dan
                      saisoe-ctl menerima SAISOE_TOKEN atau kosong (tanpa nilai token).
                      Tanpa isi chat, argumen tool, token, atau API key. Catatan: AGY
                      sumber bawaan (agy login) tidak lewat proxy daemon, jadi
                      gemini_request/gemini_response tidak muncul untuk mode itu —
                      yang tetap tercatat hanya saisoe_ctl_start.
                    </div>
                  </div>
                  <span className="status-pill">
                    {agyDiag ? `${agyDiag.entries.length} entri` : "—"}
                  </span>
                </div>
                <div className="engine-actions">
                  <button
                    type="button"
                    className="btn-sm btn-secondary"
                    disabled={agyDiagBusy}
                    onClick={async () => {
                      setAgyDiagBusy(true);
                      setAgyDiagErr("");
                      setAgyDiagCopied(false);
                      try {
                        setAgyDiag(await api.agyDiagnostics());
                      } catch (e) {
                        setAgyDiagErr(e instanceof Error ? e.message : String(e));
                      } finally {
                        setAgyDiagBusy(false);
                      }
                    }}
                  >
                    <RefreshCw size={13} className={agyDiagBusy ? "spin" : ""} /> Refresh log
                  </button>
                  <button
                    type="button"
                    className="btn-sm btn-secondary"
                    disabled={!agyDiag || agyDiag.entries.length === 0}
                    onClick={async () => {
                      const text = (agyDiag?.entries || []).map((e) => e.line).join("\n");
                      try {
                        await navigator.clipboard.writeText(text);
                        setAgyDiagCopied(true);
                      } catch {
                        setAgyDiagErr("Copy gagal — screenshot saja log ini.");
                      }
                    }}
                  >
                    {agyDiagCopied ? "Tercopy" : "Copy log"}
                  </button>
                  <button
                    type="button"
                    className="btn-sm btn-secondary"
                    disabled={agyDiagBusy || !agyDiag || agyDiag.entries.length === 0}
                    onClick={async () => {
                      setAgyDiagBusy(true);
                      setAgyDiagErr("");
                      try {
                        await api.clearAgyDiagnostics();
                        setAgyDiag(await api.agyDiagnostics());
                      } catch (e) {
                        setAgyDiagErr(e instanceof Error ? e.message : String(e));
                      } finally {
                        setAgyDiagBusy(false);
                      }
                    }}
                  >
                    <Trash2 size={13} /> Bersihkan
                  </button>
                </div>
                {agyDiagErr && <div className="engine-note">{agyDiagErr}</div>}
                {agyDiag && agyDiag.entries.length === 0 && (
                  <div className="engine-note">
                    Belum ada entri. Jalankan sesi AGY (minta cek browser), lalu Refresh
                    log. Kalau tetap kosong: request AGY tidak lewat proxy daemon
                    (sumber bawaan) dan saisoe-ctl belum pernah start.
                  </div>
                )}
                {agyDiag && agyDiag.entries.length > 0 && (
                  <pre className="pkg-log-box agy-diag-log">
                    {agyDiag.entries.map((e) => e.line).join("\n")}
                  </pre>
                )}
              </div>

              <div className="engine-card">
                <div className="secret-head">
                  <span>Appearance</span>
                </div>
                <div className="segmented theme-segmented" role="group" aria-label="Theme">
                  {(["dark", "light", "system"] as ThemePreference[]).map((opt) => (
                    <button
                      key={opt}
                      type="button"
                      className={themePref === opt ? "active" : ""}
                      onClick={() => onChangeThemePref(opt)}
                    >
                      {opt === "dark" ? "Dark" : opt === "light" ? "Light" : "System"}
                    </button>
                  ))}
                </div>
              </div>

              <div className="engine-card">
                <div className="engine-card-head">
                  <div>
                    <div className="engine-card-title">Updates</div>
                    <div className="engine-card-sub">
                      App v{otaStatus?.app_version || info?.version || "1.4.4"} (build{" "}
                      {otaStatus?.version_code ?? info?.version_code ?? 20}) · Web UI v
                      {otaStatus?.web_version || info?.web_version || info?.version || "1.4.4"}
                      {otaStatus?.web_is_ota ? " (OTA)" : ""}
                    </div>
                  </div>
                  <span
                    className={`status-pill ${
                      otaCheck?.web_update_available || otaCheck?.app_update_available
                        ? "ok"
                        : ""
                    }`}
                  >
                    {otaCheck?.web_update_available || otaCheck?.app_update_available
                      ? "Update available"
                      : otaStatus?.feed_url
                      ? "Up to date"
                      : "Not configured"}
                  </span>
                </div>

                <div className="secret-input-row">
                  <input
                    type="text"
                    placeholder="volvasight/saisoe-code or https://.../manifest.json"
                    value={otaFeedDraft}
                    onChange={(e) => setOtaFeedDraft(e.target.value)}
                  />
                  <button
                    type="button"
                    className="btn-sm btn-secondary"
                    onClick={handleSaveOtaConfig}
                    disabled={otaBusy}
                  >
                    Save
                  </button>
                </div>

                <label className="check-label">
                  <input
                    type="checkbox"
                    checked={otaAutoCheck}
                    onChange={(e) => {
                      const next = e.target.checked;
                      setOtaAutoCheck(next);
                      void handleToggleOtaAutoCheck(next);
                    }}
                  />
                  <span>Check automatically on launch</span>
                </label>

                <div className="engine-actions">
                  <button
                    type="button"
                    className="btn-sm btn-secondary"
                    onClick={handleCheckUpdates}
                    disabled={otaBusy || (!otaFeedDraft.trim() && !otaStatus?.feed_url)}
                  >
                    <RefreshCw size={13} className={otaBusy ? "spin" : ""} /> Check for Updates
                  </button>
                  {otaStatus?.web_has_backup && (
                    <button
                      type="button"
                      className="btn-sm btn-secondary"
                      onClick={handleRollbackWeb}
                      disabled={otaBusy}
                    >
                      Rollback Web UI
                    </button>
                  )}
                </div>

                {otaProgress && otaProgress.stage !== "error" && (
                  <div className="ota-progress-wrap">
                    <div className="ota-progress-track">
                      <div
                        className="ota-progress-fill"
                        style={{ width: `${Math.max(4, Math.min(100, otaProgress.percent))}%` }}
                      />
                    </div>
                    <span className="ota-progress-label">{otaProgress.message}</span>
                  </div>
                )}

                {otaCheck?.notes &&
                  (otaCheck.web_update_available || otaCheck.app_update_available) && (
                    <div className="ota-notes">{otaCheck.notes}</div>
                  )}

                {otaCheck?.web_requires_app_update && (
                  <div className="engine-note">
                    A newer Web UI (v{otaCheck.manifest.web?.version}) requires updating the app APK first.
                  </div>
                )}

                {otaCheck &&
                  (otaCheck.web_update_available || otaCheck.app_update_available) && (
                    <div className="engine-actions">
                      {otaCheck.web_update_available && otaCheck.manifest.web && (
                        <button
                          type="button"
                          className="btn-sm btn-primary"
                          onClick={handleApplyWebOta}
                          disabled={otaBusy}
                        >
                          <Download size={13} /> Install Web Update (v
                          {otaCheck.manifest.web.version})
                        </button>
                      )}
                      {otaCheck.app_update_available && otaCheck.manifest.app && (
                        <button
                          type="button"
                          className="btn-sm btn-primary"
                          onClick={handleDownloadAndInstallApk}
                          disabled={otaBusy}
                        >
                          <Download size={13} /> Download &amp; Update App (v
                          {otaCheck.manifest.app.version})
                        </button>
                      )}
                    </div>
                  )}

                {otaMsg && <div className="inspector-banner">{otaMsg}</div>}
                {otaErr && <div className="error-banner">{otaErr}</div>}
              </div>

              {info && (
                <div className="health-grid">
                  <div className="health-item">
                    <span>Version</span>
                    <strong className="mono">{info.version}</strong>
                  </div>
                  <div className="health-item">
                    <span>Package ID</span>
                    <strong className="mono">{info.pkg_id}</strong>
                  </div>
                  <div className="health-item">
                    <span>Runtime</span>
                    <strong>Native Android</strong>
                  </div>
                  <div className="health-item">
                    <span>Shell</span>
                    <strong>
                      {info.dash_installed
                        ? "dash"
                        : info.sh_available
                        ? "sh (fallback)"
                        : "Missing"}
                    </strong>
                  </div>
                  <div className="health-item">
                    <span>Git</span>
                    <strong>{info.git_available ? "Available" : "Missing"}</strong>
                  </div>
                  <div className="health-item">
                    <span>Claude Code</span>
                    <strong>
                      {claudeStatus?.claude_installed || info.claude_native?.claude_installed
                        ? `v${claudeStatus?.claude_version || info.claude_native?.claude_version || "ready"}`
                        : "Not installed"}
                    </strong>
                  </div>
                  <div className="health-item">
                    <span>OpenCode</span>
                    <strong>{info.opencode_available ? "Installed" : "Not installed"}</strong>
                  </div>
                  <div className="health-item">
                    <span>AGY CLI</span>
                    <strong>
                      {agyStatus?.installed || info.agy_native?.installed
                        ? `v${agyStatus?.version || info.agy_native?.version || "ready"}`
                        : "Not installed"}
                    </strong>
                  </div>
                  <div className="health-item">
                    <span>Codex CLI</span>
                    <strong>
                      {codexStatus?.installed || info.codex_native?.installed
                        ? `v${codexStatus?.version || info.codex_native?.version || "ready"}`
                        : "Not installed"}
                    </strong>
                  </div>
                  <div className="health-item">
                    <span>saisoe-ctl MCP</span>
                    <strong>{info.saisoe_ctl_available ? "Ready" : "Unavailable"}</strong>
                  </div>
                  <div className="health-item">
                    <span>SSH Client</span>
                    <strong>{info.ssh_available ? "Installed" : "Not installed"}</strong>
                  </div>
                </div>
              )}

              <div className="engine-card">
                <div className="secret-head">
                  <span>Default Permission Profile</span>
                </div>
                <div className="segmented-control" role="radiogroup" aria-label="Default permission profile">
                  {(
                    [
                      { id: "ask", label: "Ask" },
                      { id: "workspace", label: "Workspace" },
                      { id: "full_auto", label: "Full Auto" },
                    ] as const
                  ).map((opt) => (
                    <button
                      key={opt.id}
                      type="button"
                      className={`seg-btn ${permissionProfile === opt.id ? "active" : ""}`}
                      onClick={() => void handleSavePermissionProfile(opt.id)}
                    >
                      {opt.label}
                    </button>
                  ))}
                </div>
                <div className="muted-label">
                  {permissionProfile === "ask"
                    ? "Claude asks before edits; Codex defaults to read-only."
                    : permissionProfile === "full_auto"
                    ? "New sessions auto-approve tools (bypass permissions / full access)."
                    : "Balanced default: Claude acceptEdits, Codex workspace-write."}
                </div>
              </div>

              <div className="engine-card">
                <div className="secret-head">
                  <span>Max Parallel Workers</span>
                  <span className="mono-badge">{maxWorkers}</span>
                </div>
                <div className="secret-input-row">
                  <input
                    type="range"
                    min={1}
                    max={8}
                    value={maxWorkers}
                    onChange={(e) => setMaxWorkers(Number(e.target.value))}
                  />
                  <button className="btn-sm btn-primary" onClick={handleSaveWorkers}>
                    Apply
                  </button>
                </div>
                {sysMsg && <div className="muted-label">{sysMsg}</div>}
                {sysErr && <div className="error-banner">{sysErr}</div>}
              </div>

              <div className="engine-note">
                Set Android battery usage for SaIsoE Code to <strong>Unrestricted</strong> to keep the background daemon active when switching apps.
              </div>

            </div>
          )}
        </div>
      </div>
    </div>
  );
};
