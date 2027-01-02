export type AgentKind =
  | "open_code_acp"
  | "agy_cli"
  | "codex_cli"
  | "removed_cli"
  | "generic_acp"
  | "direct_llm"
  | "pty_terminal"
  | "claude_bridge";

export type ThemePreference = "dark" | "light" | "system";
export type ResolvedTheme = "dark" | "light";

export type SessionStatus = "idle" | "working" | "blocked" | "done" | "error";

export interface Project {
  id: string;
  name: string;
  root_path: string;
  is_git: boolean;
  default_branch: string;
  created_at: string;
}

export interface Worktree {
  id: string;
  project_id: string;
  name: string;
  path: string;
  branch: string;
  is_main: boolean;
  created_at: string;
}

export interface Session {
  id: string;
  project_id: string;
  worktree_id: string;
  parent_session_id: string | null;
  handoff_from_session_id: string | null;
  title: string;
  agent_kind: AgentKind;
  provider: string;
  model: string;
  command: string | null;
  status: SessionStatus;
  unread: boolean;
  auto_approve: boolean;
  pty_id: string | null;
  created_at: string;
  updated_at: string;
}

export type CanonicalEventKind =
  | { type: "user_message"; text: string }
  | { type: "assistant_message"; text: string; route?: string }
  | { type: "thinking"; text: string }
  | { type: "tool_call"; call_id: string; tool_name: string; args: Record<string, unknown> }
  | { type: "tool_result"; call_id: string; tool_name: string; output: string; is_error: boolean }
  | {
      type: "approval_request";
      approval_id: string;
      tool_name: string;
      summary: string;
      args: Record<string, unknown>;
    }
  | { type: "approval_decision"; approval_id: string; approved: boolean; reason: string | null }
  | {
      type: "handoff_notice";
      handoff_id: string;
      direction: string;
      peer_session_id: string;
      peer_agent: string;
      summary: string;
    }
  | { type: "agent_message"; from_session_id: string; to_session_id: string; text: string }
  | { type: "system_notice"; level: string; text: string };

export interface CanonicalEvent {
  id: string;
  session_id: string;
  seq: number;
  payload: CanonicalEventKind;
  created_at: string;
}

export interface ApprovalItem {
  id: string;
  session_id: string;
  tool_name: string;
  summary: string;
  args: Record<string, unknown>;
  status: string;
  created_at: string;
  resolved_at: string | null;
}

export interface HandoffPacket {
  id: string;
  source_session_id: string;
  target_session_id: string;
  source_agent: string;
  target_agent: string;
  goal: string;
  summary: string;
  decisions: string[];
  touched_files: string[];
  git_diff_excerpt: string;
  next_instructions: string;
  created_at: string;
}

export interface BridgeConfig {
  id: string;
  name: string;
  kind: "native_glibc_claude" | "ssh_host" | "custom_local_command";
  host: string;
  port: number;
  username: string;
  distro: string;
  remote_workdir: string;
  command: string;
  created_at: string;
}

export interface ClaudeSessionConfig {
  permission_mode: string;
  claude_session_id: string | null;
}

export interface CodexSessionConfig {
  sandbox_mode: string;
  reasoning_effort: string;
  codex_session_id: string | null;
}

export interface NativeClaudeStatus {
  glibc_installed: boolean;
  host_glibc_available: boolean;
  bash_installed: boolean;
  dns_configured: boolean;
  claude_installed: boolean;
  claude_version: string | null;
  claude_sha256: string | null;
  platform: string;
  wrapper_path: string;
}

export interface NativeAgyStatus {
  installed: boolean;
  version: string | null;
  sha512: string | null;
  platform: string;
  wrapper_path: string;
}

export interface NativeCodexStatus {
  installed: boolean;
  version: string | null;
  sha256: string | null;
  platform: string;
  wrapper_path: string;
}

export interface NativeEngineStatus {
  id: string;
  agent_kind: AgentKind;
  name: string;
  short_name: string;
  tagline: string;
  protocol: string;
  runtime: string;
  installed: boolean;
  prereqs_ready: boolean;
  prereq_label: string;
  version: string | null;
  sha256: string | null;
  wrapper_path: string;
  default_command: string;
  tui_command: string;
  auth_hint: string;
  upstream_url: string;
}

export interface GitFileStatus {
  path: string;
  status: string;
  staged: boolean;
}

export interface FileEntry {
  name: string;
  path: string;
  is_dir: boolean;
  size: number;
}

export interface BoardDoc {
  name: string;
  content: string;
  updated_at: string;
}

export interface AcpOptionChoice {
  value: string;
  name: string;
  description: string;
  group: string;
}

export interface AcpConfigOption {
  id: string;
  name: string;
  category: string;
  current_value: string;
  options: AcpOptionChoice[];
  transport: string;
}

export interface AcpSessionInfo {
  acp_session_id: string;
  agent_name: string;
  config_options: AcpConfigOption[];
}

export interface DaemonInfo {
  name: string;
  version: string;
  version_code?: number;
  web_version?: string;
  pkg_id: string;
  data_dir: string;
  prefix_dir: string;
  default_project_base: string;
  sh_available: boolean;
  dash_installed: boolean;
  git_available: boolean;
  saisoe_ctl_available: boolean;
  opencode_available: boolean;
  ssh_available: boolean;
  claude_native?: NativeClaudeStatus;
  agy_native?: NativeAgyStatus;
  codex_native?: NativeCodexStatus;
  engines?: NativeEngineStatus[];
  max_workers: number;
  secrets: Record<string, { configured: boolean; hint: string }>;
}

export interface OtaAppArtifact {
  version: string;
  version_code?: number | null;
  apk_url: string;
  apk_sha256: string;
  apk_size?: number | null;
}

export interface OtaWebArtifact {
  version: string;
  bundle_url: string;
  bundle_sha256: string;
  bundle_size?: number | null;
  min_app_version?: string | null;
}

export interface OtaManifest {
  schema_version: number;
  published_at?: string | null;
  notes?: string | null;
  app?: OtaAppArtifact | null;
  web?: OtaWebArtifact | null;
}

export interface OtaCheckResult {
  checked_at: string;
  feed_url: string;
  resolved_feed_url: string;
  app_version: string;
  version_code: number;
  web_version: string;
  web_update_available: boolean;
  app_update_available: boolean;
  web_requires_app_update: boolean;
  notes: string;
  published_at?: string | null;
  manifest: OtaManifest;
}

export interface DownloadedApkInfo {
  file_name: string;
  version: string;
  sha256: string;
  size_bytes: number;
}

export interface OtaStatus {
  app_version: string;
  version_code: number;
  web_version: string;
  web_is_ota: boolean;
  web_has_backup: boolean;
  feed_url: string;
  resolved_feed_url: string;
  auto_check: boolean;
  last_check: OtaCheckResult | null;
  last_error: string | null;
  downloaded_apk: DownloadedApkInfo | null;
}

export interface OtaProgressEvent {
  target: string;
  stage: string;
  percent: number;
  message: string;
}

export interface PkgPreset {
  name: string;
  description: string;
  version?: string | null;
  size?: number | null;
}

export interface InstalledPkg {
  package: string;
  version: string;
  files_count: number;
  installed_at: string;
}

export interface PkgRecord {
  package: string;
  version: string;
  description: string;
  size: number;
}

export type WsMessage =
  | { type: "session_updated"; session: Session }
  | { type: "event_appended"; event: CanonicalEvent }
  | { type: "stream_delta"; session_id: string; kind: "text" | "thinking"; delta: string }
  | { type: "approval_created"; approval: ApprovalItem }
  | { type: "approval_resolved"; approval: ApprovalItem }
  | { type: "handoff_created"; handoff: HandoffPacket }
  | { type: "board_updated"; project_id: string; doc: string }
  | { type: "pkg_log"; job_id: string; line: string; done: boolean; error: string | null }
  | { type: "open_external_url"; url: string }
  | { type: "browser_command"; id: string; action: string }
  | ({ type: "ota_progress" } & OtaProgressEvent);

declare global {
  interface Window {
    SaisoeHost?: {
      pickFolder?: (cap: string) => void;
      requestAllFilesAccess?: (cap: string) => void;
      openExternalUrl?: (cap: string, url: string) => void;
      saveSecret?: (cap: string, key: string, value: string) => boolean;
      deleteSecret?: (cap: string, key: string) => boolean;
      notifyAttention?: (cap: string, title: string, body: string) => void;
      setTheme?: (cap: string, resolvedTheme: ResolvedTheme) => void;
      reloadWebApp?: (cap: string) => void;
      installApk?: (cap: string, fileName: string) => string;
      canInstallApks?: (cap: string) => boolean;
      hasVoiceDictation?: (cap: string) => boolean;
      startVoiceDictation?: (cap: string, languageTag: string) => boolean;
      openBrowser?: (cap: string) => void;
      getCapabilityToken?: () => string;
    };
    __SAISOE_TOKEN__?: string;
    __SAISOE_CAP__?: string;
    __saisoeHandleBack?: () => boolean;
  }
}

export interface GitBranchesResult {
  current: string;
  branches: string[];
}

export interface GithubIssue {
  number: number;
  title: string;
  state: string;
  url: string;
  body?: string;
  labels?: Array<{ name: string; color?: string }>;
  author?: { login?: string };
}

export interface GithubIssuesResponse {
  available: boolean;
  reason?: string;
  issues: GithubIssue[];
}

export interface AttachmentInfo {
  id: string;
  file_name: string;
  path: string;
  url: string;
  mime_type: string;
  size: number;
}

export interface PreviewServer {
  port: number;
  url: string;
  source: string;
  label: string;
}

export function getHostToken(): string | null {
  if (window.__SAISOE_TOKEN__) return window.__SAISOE_TOKEN__;
  const url = new URL(window.location.href);
  const fromUrl = url.searchParams.get("token");
  if (fromUrl) {
    sessionStorage.setItem("saisoe_token", fromUrl);
    if (window.history && typeof window.history.replaceState === "function") {
      url.searchParams.delete("token");
      const next = `${url.pathname}${url.search}${url.hash}`;
      window.history.replaceState({}, "", next);
    }
    return fromUrl;
  }
  return sessionStorage.getItem("saisoe_token");
}

function buildHeaders(extra?: HeadersInit): Headers {
  const h = new Headers(extra);
  if (!h.has("Content-Type")) {
    h.set("Content-Type", "application/json");
  }
  const tok = getHostToken();
  if (tok && !h.has("Authorization")) {
    h.set("Authorization", `Bearer ${tok}`);
  }
  return h;
}

async function req<T>(path: string, init?: RequestInit): Promise<T> {
  const res = await fetch(path, {
    ...init,
    credentials: "include",
    headers: buildHeaders(init?.headers),
  });
  if (!res.ok) {
    let msg = `HTTP ${res.status}`;
    try {
      const data = await res.json();
      if (data?.error) msg = data.error;
    } catch {
      // ignore parse failure
    }
    throw new Error(msg);
  }
  return res.json() as Promise<T>;
}

export function wsUrl(path: string): string {
  const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
  const tok = getHostToken();
  const sep = path.includes("?") ? "&" : "?";
  const query = tok ? `${sep}token=${encodeURIComponent(tok)}` : "";
  return `${proto}//${window.location.host}${path}${query}`;
}

export interface NineRouterApplyResult {
  engine: string;
  ok: boolean;
  detail: string;
}

export interface NvidiaBackupStatus {
  configured: boolean;
  key_count: number;
  model: string;
  applied?: NineRouterApplyResult[];
}

export interface ScannedModel {
  id: string;
  owned_by?: string;
}

export interface ModelScanResult {
  models: ScannedModel[];
  count: number;
}

export interface NineRouterServiceStatus {
  installed: boolean;
  version: string | null;
  running: boolean;
  pid: number | null;
  port: number;
  dashboard_url: string;
  autostart: boolean;
  log_tail: string[];
}

export interface NineRouterStatus {
  configured: boolean;
  base_url: string;
  model: string;
  /** AGY model source: "builtin" (agy login) | "nine_router". */
  agy_source: string;
  /** AGY-specific 9router model/combo; "" follows the preset model. */
  agy_model: string;
  key_configured: boolean;
  key_hint: string;
  error: string | null;
  applied?: NineRouterApplyResult[];
}

export interface OfflineCatalogModel {
  id: string; label: string; repo: string; file: string;
  size: number; sha256: string; note: string;
}
export interface OfflineLocalModel {
  name: string; path: string; size: number; external: boolean; partial_bytes: number;
}
export interface OfflineStatus {
  llama_installed: boolean;
  running: boolean;
  pid: number | null;
  port: number;
  base_url: string;
  openai_base_url: string;
  api_key: string;
  mode: string;
  active_model: string | null;
  preset_active: boolean;
  preset_model: string;
  models: OfflineLocalModel[];
  catalog: OfflineCatalogModel[];
  download: {
    file: string; url: string; downloaded: number; total: number;
    active: boolean; error: string | null; done: boolean;
  } | null;
  ram_total_mb: number;
  ram_available_mb: number;
  /** Effective llama-server context for the next start. */
  context_size: number;
  /** Context the running server was started with, if running. */
  context_running: number | null;
  context_options: { size: number; est_ram_mb: number; fits_available: boolean }[];
  /** Model the RAM estimates were computed for. */
  context_model: string;
  /** Pre-start RAM warning for the effective context, if any. */
  context_warning: string | null;
  log_tail: string[];
}

export interface ConnectorLastTest {
  ok: boolean;
  at: number;
  reason: string;
}

export type ConnectorAccess = Record<string, boolean>;

export interface ConnectorsStatus {
  github: {
    configured: boolean;
    label: string;
    last_test: ConnectorLastTest | null;
    access: ConnectorAccess;
  };
  cloudflare: {
    configured: boolean;
    account_configured: boolean;
    label: string;
    last_test: ConnectorLastTest | null;
    access: ConnectorAccess;
  };
}

export interface ConnectorTestResult {
  ok: boolean;
  label: string;
  message: string;
  status: ConnectorsStatus;
}

export interface TeamMember {
  engine: string;
  label: string;
  area: string;
  session_id: string;
  worktree_id: string;
  branch: string;
  start_error?: string | null;
}

export interface Team {
  id: string;
  project_id: string;
  title: string;
  brief: string;
  members: TeamMember[];
  board_doc: string;
  warning?: string | null;
  stopped: boolean;
  created_at: string;
}

export interface ShellTestResult {
  ok: boolean;
  daemon_version: string;
  bash_path: string;
  bash_is_shim: boolean;
  bash_real_present: boolean;
  exit_code: number | null;
  stdout: string;
  stderr: string;
}

export interface AgyDiagEntry {
  seq: number;
  ts: string;
  kind: string;
  route?: string;
  stream?: boolean;
  instruction_mode?: string;
  declared_tools?: string[];
  saisoe_eager_declared?: boolean;
  call_mcp_tool_declared?: boolean;
  status?: number;
  has_function_call?: boolean;
  function_call_names?: string[];
  token_present?: boolean;
  session_id_present?: boolean;
  daemon_url_present?: boolean;
  engine?: string;
  verified?: boolean;
  line: string;
}

export interface AgyDiagnostics {
  capacity: number;
  max_file_bytes: number;
  entries: AgyDiagEntry[];
}

export interface EngineSupport {
  id: string;
  label: string;
  mcp: boolean;
  skills: boolean;
  note: string;
}

export interface SyncResult {
  engine: string;
  ok: boolean;
  detail: string;
}

export interface McpServerInfo {
  id: string;
  name: string;
  transport: "stdio" | "http";
  command: string;
  args: string[];
  env_names: string[];
  env_configured: string[];
  url: string;
  header_names: string[];
  headers_configured: string[];
  enabled: boolean;
}

export interface McpPreset {
  id: string;
  name: string;
  description: string;
  transport: "stdio" | "http" | "builtin";
  command: string;
  args: string[];
  url: string;
  key_env: string;
  key_header: string;
  key_prefix: string;
  key_label: string;
  key_required: boolean;
  runtime: string;
  runtime_package: string;
  note: string;
  runtime_available: boolean;
  installed: boolean;
}

export interface McpListResult {
  servers: McpServerInfo[];
  engines: EngineSupport[];
  presets?: McpPreset[];
  sync?: SyncResult[];
}

export interface BrowserStatus {
  open: boolean;
  minimized?: boolean;
  url: string;
  title: string;
  last_action: string;
  pending: number;
}

export interface McpTestResult {
  ok: boolean;
  tools: string[];
  error: string;
}

export interface SkillInfo {
  name: string;
  description: string;
  source: string;
  enabled: boolean;
  bundled?: boolean;
  engines: SyncResult[];
}

export interface InstalledSkill {
  name: string;
  description: string;
  source: string;
  enabled: boolean;
}

export interface SkillListResult {
  skills: SkillInfo[];
  engines: EngineSupport[];
  spread?: SyncResult[];
  installed?: InstalledSkill[];
  skipped?: { name: string; reason: string }[];
}

export const api = {
  exchangeAuth: (token: string) =>
    req<{ ok: boolean }>("/api/auth/session", {
      method: "POST",
      body: JSON.stringify({ token }),
    }),
  getInfo: () => req<DaemonInfo>("/api/info"),
  shellTest: () =>
    req<ShellTestResult>("/api/system/shell-test", { method: "POST" }),
  agyDiagnostics: () => req<AgyDiagnostics>("/api/diagnostics/agy"),
  clearAgyDiagnostics: () =>
    req<{ ok: boolean }>("/api/diagnostics/agy", { method: "DELETE" }),
  listProjects: () => req<Project[]>("/api/projects"),
  createProject: (name: string, root_path: string, init_git: boolean) =>
    req<{ project: Project; worktree: Worktree }>("/api/projects", {
      method: "POST",
      body: JSON.stringify({ name, root_path, init_git }),
    }),
  deleteProject: (id: string) => req<{ ok: boolean }>(`/api/projects/${id}`, { method: "DELETE" }),
  listWorktrees: (projectId: string) => req<Worktree[]>(`/api/projects/${projectId}/worktrees`),
  createWorktree: (projectId: string, name: string, branch: string) =>
    req<Worktree>(`/api/projects/${projectId}/worktrees`, {
      method: "POST",
      body: JSON.stringify({ name, branch }),
    }),
  deleteWorktree: (worktreeId: string) =>
    req<{ ok: boolean }>(`/api/worktrees/${worktreeId}`, { method: "DELETE" }),
  listFiles: (worktreeId: string) => req<FileEntry[]>(`/api/worktrees/${worktreeId}/files`),
  readFile: (worktreeId: string, path: string) =>
    req<{ path: string; content: string }>(
      `/api/worktrees/${worktreeId}/file?path=${encodeURIComponent(path)}`
    ),
  writeFile: (worktreeId: string, path: string, content: string) =>
    req<{ ok: boolean }>(`/api/worktrees/${worktreeId}/file`, {
      method: "PUT",
      body: JSON.stringify({ path, content }),
    }),
  gitStatus: (worktreeId: string) => req<GitFileStatus[]>(`/api/worktrees/${worktreeId}/status`),
  gitDiff: (worktreeId: string, file?: string) =>
    req<{ diff: string }>(
      `/api/worktrees/${worktreeId}/diff${file ? `?file=${encodeURIComponent(file)}` : ""}`
    ),
  gitCommit: (worktreeId: string, message: string, opts?: { files?: string[]; staged_only?: boolean }) =>
    req<{ ok: boolean; output: string }>(`/api/worktrees/${worktreeId}/commit`, {
      method: "POST",
      body: JSON.stringify({ message, files: opts?.files, staged_only: opts?.staged_only ?? false }),
    }),
  gitMerge: (worktreeId: string) =>
    req<{ ok: boolean; output: string }>(`/api/worktrees/${worktreeId}/merge`, {
      method: "POST",
    }),
  gitStage: (worktreeId: string, path: string) =>
    req<{ ok: boolean }>(`/api/worktrees/${worktreeId}/stage`, {
      method: "POST",
      body: JSON.stringify({ path }),
    }),
  gitUnstage: (worktreeId: string, path: string) =>
    req<{ ok: boolean }>(`/api/worktrees/${worktreeId}/unstage`, {
      method: "POST",
      body: JSON.stringify({ path }),
    }),
  gitDiscard: (worktreeId: string, path: string) =>
    req<{ ok: boolean }>(`/api/worktrees/${worktreeId}/discard`, {
      method: "POST",
      body: JSON.stringify({ path }),
    }),
  gitBranches: (worktreeId: string) =>
    req<GitBranchesResult>(`/api/worktrees/${worktreeId}/branches`),
  gitCheckout: (worktreeId: string, branch: string, create = false) =>
    req<{ ok: boolean; branch: string; worktree?: Worktree; output: string }>(
      `/api/worktrees/${worktreeId}/checkout`,
      { method: "POST", body: JSON.stringify({ branch, create }) }
    ),
  gitPull: (worktreeId: string) =>
    req<{ ok: boolean; output: string }>(`/api/worktrees/${worktreeId}/pull`, { method: "POST" }),
  gitPush: (worktreeId: string, set_upstream = false) =>
    req<{ ok: boolean; output: string }>(`/api/worktrees/${worktreeId}/push`, {
      method: "POST",
      body: JSON.stringify({ set_upstream }),
    }),
  gitDraftCommit: (worktreeId: string) =>
    req<{ message: string }>(`/api/worktrees/${worktreeId}/draft-commit`, { method: "POST" }),
  listGithubIssues: (worktreeId: string) =>
    req<GithubIssuesResponse>(`/api/worktrees/${worktreeId}/github/issues`),
  createGithubPr: (
    worktreeId: string,
    body: { title: string; body?: string; base?: string; draft?: boolean }
  ) =>
    req<{ ok: boolean; url: string }>(`/api/worktrees/${worktreeId}/github/pr`, {
      method: "POST",
      body: JSON.stringify(body),
    }),
  uploadAttachment: async (file: File): Promise<AttachmentInfo> => {
    const dataUrl = await new Promise<string>((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(String(reader.result || ""));
      reader.onerror = () => reject(new Error("Failed reading image file"));
      reader.readAsDataURL(file);
    });
    return req<AttachmentInfo>("/api/attachments", {
      method: "POST",
      body: JSON.stringify({
        filename: file.name || "image.png",
        mime_type: file.type || "image/png",
        data_base64: dataUrl,
      }),
    });
  },
  listPreviewServers: () => req<PreviewServer[]>("/api/preview/servers"),
  previewProxyUrl: (port: number, subPath = "") => {
    const clean = subPath.replace(/^\/+/, "");
    return `/api/preview/proxy/${port}/${clean}`;
  },
  listBoard: (projectId: string) => req<BoardDoc[]>(`/api/projects/${projectId}/board`),
  readBoard: (projectId: string, doc: string) =>
    req<BoardDoc>(`/api/projects/${projectId}/board/${encodeURIComponent(doc)}`),
  writeBoard: (projectId: string, doc: string, content: string, append = false) =>
    req<BoardDoc>(`/api/projects/${projectId}/board/${encodeURIComponent(doc)}`, {
      method: "PUT",
      body: JSON.stringify({ content, append }),
    }),
  listSessions: (projectId?: string) =>
    req<Session[]>(projectId ? `/api/sessions?project_id=${encodeURIComponent(projectId)}` : "/api/sessions"),
  createSession: (body: {
    project_id: string;
    worktree_id?: string;
    title: string;
    agent_kind: AgentKind;
    provider?: string;
    model?: string;
    command?: string;
    auto_approve?: boolean;
  }) => req<Session>("/api/sessions", { method: "POST", body: JSON.stringify(body) }),
  deleteSession: (id: string) => req<{ ok: boolean }>(`/api/sessions/${id}`, { method: "DELETE" }),
  markRead: (id: string) => req<Session>(`/api/sessions/${id}/read`, { method: "POST" }),
  listEvents: (id: string, sinceSeq?: number) =>
    req<CanonicalEvent[]>(
      sinceSeq !== undefined
        ? `/api/sessions/${id}/events?since_seq=${encodeURIComponent(String(sinceSeq))}&limit=250`
        : `/api/sessions/${id}/events?limit=250`
    ),
  sendTurn: (id: string, prompt: string, contextFrom?: string) =>
    req<{ ok: boolean }>(`/api/sessions/${id}/turns`, {
      method: "POST",
      body: JSON.stringify({ prompt, context_from: contextFrom }),
    }),
  cancelTurn: (id: string) => req<{ ok: boolean }>(`/api/sessions/${id}/cancel`, { method: "POST" }),
  listTeams: (projectId?: string) =>
    req<Team[]>(`/api/teams${projectId ? `?project_id=${encodeURIComponent(projectId)}` : ""}`),
  createTeam: (body: {
    project_id: string;
    title: string;
    brief: string;
    members: Array<{ engine: string; area: string }>;
    auto_approve?: boolean;
  }) =>
    req<Team>("/api/teams", { method: "POST", body: JSON.stringify(body) }),
  stopTeam: (id: string) =>
    req<Team>(`/api/teams/${encodeURIComponent(id)}/stop`, { method: "POST" }),
  spawnWorker: (
    parentId: string,
    body: {
      title: string;
      agent_kind: AgentKind;
      provider?: string;
      model?: string;
      branch?: string;
      create_worktree: boolean;
      task_prompt: string;
    }
  ) =>
    req<Session>(`/api/sessions/${parentId}/spawn-worker`, {
      method: "POST",
      body: JSON.stringify(body),
    }),
  handoff: (
    sourceId: string,
    body: {
      target_agent_kind: AgentKind;
      target_provider?: string;
      target_model?: string;
      target_command?: string;
      goal: string;
      summary: string;
      decisions: string[];
      next_instructions: string;
      include_diff: boolean;
      create_worktree?: boolean;
    }
  ) =>
    req<{ handoff: HandoffPacket; target_session: Session }>(`/api/sessions/${sourceId}/handoff`, {
      method: "POST",
      body: JSON.stringify(body),
    }),
  getAcpOptions: (sessionId: string) =>
    req<AcpSessionInfo>(`/api/sessions/${encodeURIComponent(sessionId)}/acp/options`),
  setAcpOption: (sessionId: string, config_id: string, value: string) =>
    req<AcpSessionInfo>(`/api/sessions/${encodeURIComponent(sessionId)}/acp/option`, {
      method: "POST",
      body: JSON.stringify({ config_id, value }),
    }),
  setSessionModel: (sessionId: string, model: string, provider?: string) =>
    req<Session>(`/api/sessions/${encodeURIComponent(sessionId)}/model`, {
      method: "POST",
      body: JSON.stringify({ model, provider }),
    }),
  updateSessionConfig: (
    sessionId: string,
    body: {
      title?: string;
      model?: string;
      provider?: string;
      auto_approve?: boolean;
      claude_mode?: string;
      codex_sandbox?: string;
      codex_effort?: string;
    }
  ) =>
    req<Session>(`/api/sessions/${encodeURIComponent(sessionId)}/config`, {
      method: "POST",
      body: JSON.stringify(body),
    }),
  getClaudeConfig: (sessionId: string) =>
    req<ClaudeSessionConfig>(`/api/sessions/${encodeURIComponent(sessionId)}/claude-config`),
  getCodexConfig: (sessionId: string) =>
    req<CodexSessionConfig>(`/api/sessions/${encodeURIComponent(sessionId)}/codex-config`),
  listApprovals: (pendingOnly = true) =>
    req<ApprovalItem[]>(`/api/approvals?pending_only=${pendingOnly}`),
  resolveApproval: (id: string, approved: boolean, reason?: string) =>
    req<ApprovalItem>(`/api/approvals/${id}/resolve`, {
      method: "POST",
      body: JSON.stringify({ approved, reason }),
    }),
  attachSessionTui: (sessionId: string) =>
    req<{ id: string; reused: boolean }>(
      `/api/sessions/${encodeURIComponent(sessionId)}/attach-tui`,
      { method: "POST" }
    ),
  spawnPty: (command?: string, cwd?: string, session_id?: string) =>
    req<{ id: string }>("/api/pty", {
      method: "POST",
      body: JSON.stringify({ command, cwd, session_id }),
    }),
  getNativeClaudeStatus: () => req<NativeClaudeStatus>("/api/claude-native/status"),
  installNativeClaude: () =>
    req<{ job_id: string }>("/api/claude-native/install", { method: "POST" }),
  getNativeAgyStatus: () => req<NativeAgyStatus>("/api/agy-native/status"),
  installNativeAgy: () =>
    req<{ job_id: string }>("/api/agy-native/install", { method: "POST" }),
  getNativeCodexStatus: () => req<NativeCodexStatus>("/api/codex-native/status"),
  installNativeCodex: () =>
    req<{ job_id: string }>("/api/codex-native/install", { method: "POST" }),
  getEnginesStatus: () => req<NativeEngineStatus[]>("/api/engines/status"),
  installEngine: (id: string) =>
    req<{ job_id: string }>(`/api/engines/${encodeURIComponent(id)}/install`, { method: "POST" }),
  uninstallEngine: (id: string) =>
    req<{ ok: boolean; id: string; removed: number }>(
      `/api/engines/${encodeURIComponent(id)}/uninstall`,
      { method: "POST" }
    ),
  listBridges: () => req<BridgeConfig[]>("/api/bridges"),
  upsertBridge: (b: Partial<BridgeConfig> & { name: string; kind: BridgeConfig["kind"] }) =>
    req<BridgeConfig>("/api/bridges", { method: "POST", body: JSON.stringify(b) }),
  deleteBridge: (id: string) => req<{ ok: boolean }>(`/api/bridges/${id}`, { method: "DELETE" }),
  getSecrets: () => req<Record<string, { configured: boolean; hint: string }>>("/api/secrets"),
  updateSecrets: (updates: Record<string, string>) =>
    req<Record<string, { configured: boolean; hint: string }>>("/api/secrets", {
      method: "POST",
      body: JSON.stringify(updates),
    }),
  getNineRouter: () => req<NineRouterStatus>("/api/nine-router"),
  updateNineRouter: (body: {
    base_url?: string;
    api_key?: string;
    model?: string;
    agy_source?: string;
    agy_model?: string;
    clear?: boolean;
  }) =>
    req<NineRouterStatus>("/api/nine-router", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  getNineRouterService: () =>
    req<NineRouterServiceStatus>("/api/nine-router/service"),
  installNineRouterService: () =>
    req<NineRouterServiceStatus>("/api/nine-router/service/install", { method: "POST" }),
  startNineRouterService: () =>
    req<NineRouterServiceStatus>("/api/nine-router/service/start", { method: "POST" }),
  stopNineRouterService: () =>
    req<NineRouterServiceStatus>("/api/nine-router/service/stop", { method: "POST" }),
  restartNineRouterService: () =>
    req<NineRouterServiceStatus>("/api/nine-router/service/restart", { method: "POST" }),
  getNineRouterDashboardPassword: () =>
    req<{ password: string }>("/api/nine-router/service/password", { method: "POST" }),
  importNineRouterData: (path: string, deleteSource: boolean) =>
    req<{ files: number; backup: string | null; source_deleted: boolean }>(
      "/api/nine-router/service/import",
      { method: "POST", body: JSON.stringify({ path, delete_source: deleteSource }) }
    ),
  setNineRouterAutostart: (autostart: boolean) =>
    req<NineRouterServiceStatus>("/api/nine-router/service", {
      method: "POST",
      body: JSON.stringify({ autostart }),
    }),
  scanNineRouterModels: (body: { base_url?: string; api_key?: string }) =>
    req<ModelScanResult>("/api/nine-router/scan-models", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  getNvidiaBackup: () => req<NvidiaBackupStatus>("/api/nvidia-backup"),
  getOffline: () => req<OfflineStatus>("/api/offline"),
  offlineDownload: (body: { catalog_id?: string; url?: string; sha256?: string }) =>
    req<OfflineStatus>("/api/offline/download", { method: "POST", body: JSON.stringify(body) }),
  offlineDownloadCancel: () =>
    req<OfflineStatus>("/api/offline/download/cancel", { method: "POST" }),
  offlineImport: (path: string) =>
    req<OfflineStatus>("/api/offline/import", { method: "POST", body: JSON.stringify({ path }) }),
  offlineDelete: (model: string) =>
    req<OfflineStatus>("/api/offline/delete", { method: "POST", body: JSON.stringify({ model }) }),
  offlineStart: (model: string, contextSize?: number, force?: boolean) =>
    req<OfflineStatus>("/api/offline/start", {
      method: "POST",
      body: JSON.stringify({ model, context_size: contextSize, force: !!force }),
    }),
  offlineContext: (contextSize: number) =>
    req<OfflineStatus>("/api/offline/context", {
      method: "POST",
      body: JSON.stringify({ context_size: contextSize }),
    }),
  offlineStop: () => req<OfflineStatus>("/api/offline/stop", { method: "POST" }),
  offlineUse: (model: string, active: boolean) =>
    req<OfflineStatus>("/api/offline/use", { method: "POST", body: JSON.stringify({ model, active }) }),
  getConnectors: () => req<ConnectorsStatus>("/api/connectors"),
  updateGithubConnector: (body: { token?: string; clear?: boolean; access?: ConnectorAccess }) =>
    req<ConnectorsStatus>("/api/connectors/github", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  testGithubConnector: (body: { token?: string } = {}) =>
    req<ConnectorTestResult>("/api/connectors/github/test", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  updateCloudflareConnector: (body: {
    token?: string;
    account_id?: string;
    clear?: boolean;
    access?: ConnectorAccess;
  }) =>
    req<ConnectorsStatus>("/api/connectors/cloudflare", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  testCloudflareConnector: (body: { token?: string; account_id?: string } = {}) =>
    req<ConnectorTestResult>("/api/connectors/cloudflare/test", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  scanNvidiaModels: (body: { api_keys?: string }) =>
    req<ModelScanResult>("/api/nvidia-backup/scan-models", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  listMcp: () => req<McpListResult>("/api/mcp"),
  browserStatus: () =>
    req<{ ok: boolean; result: BrowserStatus }>("/api/browser/status"),
  browserStop: () =>
    req<{ ok: boolean; result: BrowserStatus }>("/api/browser/stop", { method: "POST" }),
  browserCommand: (action: string, args: Record<string, unknown>) =>
    req<{ ok: boolean; result: Record<string, unknown> }>("/api/browser/command", {
      method: "POST",
      body: JSON.stringify({ action, args }),
    }),
  upsertMcp: (body: {
    id: string;
    name: string;
    transport: "stdio" | "http";
    command?: string;
    args?: string[];
    env?: Record<string, string | null>;
    url?: string;
    headers?: Record<string, string | null>;
    enabled?: boolean;
  }) =>
    req<McpListResult>("/api/mcp", { method: "POST", body: JSON.stringify(body) }),
  deleteMcp: (id: string) =>
    req<McpListResult>(`/api/mcp/${encodeURIComponent(id)}`, { method: "DELETE" }),
  testMcp: (id: string) =>
    req<McpTestResult>(`/api/mcp/${encodeURIComponent(id)}/test`, { method: "POST" }),
  listSkills: () => req<SkillListResult>("/api/skills"),
  installSkill: (body: {
    source_type: "github" | "zip" | "folder";
    url?: string;
    path?: string;
    zip_base64?: string;
    name?: string;
  }) =>
    req<SkillListResult>("/api/skills", { method: "POST", body: JSON.stringify(body) }),
  toggleSkill: (name: string, enabled: boolean) =>
    req<SkillListResult>(`/api/skills/${encodeURIComponent(name)}/toggle`, {
      method: "POST",
      body: JSON.stringify({ enabled }),
    }),
  deleteSkill: (name: string) =>
    req<SkillListResult>(`/api/skills/${encodeURIComponent(name)}`, { method: "DELETE" }),
  restoreBundledSkills: () =>
    req<SkillListResult>("/api/skills/restore-bundled", { method: "POST" }),
  updateNvidiaBackup: (body: {
    api_keys?: string;
    model?: string;
    clear?: boolean;
  }) =>
    req<NvidiaBackupStatus>("/api/nvidia-backup", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  getSettings: () =>
    req<{
      max_workers: number;
      default_provider: string;
      default_model: string;
      permission_profile: "ask" | "workspace" | "full_auto";
    }>("/api/settings"),
  updateSettings: (body: {
    max_workers?: number;
    default_provider?: string;
    default_model?: string;
    permission_profile?: "ask" | "workspace" | "full_auto";
  }) =>
    req<{
      max_workers: number;
      default_provider: string;
      default_model: string;
      permission_profile: "ask" | "workspace" | "full_auto";
    }>("/api/settings", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  pkgCatalog: () =>
    req<{ presets: PkgPreset[]; installed: InstalledPkg[]; prefix_dir: string }>("/api/pkg/catalog"),
  pkgSearch: (q: string) => req<PkgRecord[]>(`/api/pkg/search?q=${encodeURIComponent(q)}`),
  pkgUpdate: () => req<{ ok: boolean; packages_indexed: number }>("/api/pkg/update", { method: "POST" }),
  pkgInstall: (packages: string[], force = false) =>
    req<{ job_id: string }>("/api/pkg/install", {
      method: "POST",
      body: JSON.stringify({ packages, force }),
    }),
  pkgUninstall: (packages: string[]) =>
    req<{ ok: boolean; results: { package: string; ok: boolean; removed?: number; error?: string }[] }>(
      "/api/pkg/uninstall",
      { method: "POST", body: JSON.stringify({ packages }) }
    ),
  otaStatus: () => req<OtaStatus>("/api/ota/status"),
  otaUpdateConfig: (body: { feed_url?: string; auto_check?: boolean }) =>
    req<OtaStatus>("/api/ota/config", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  otaCheck: (feed_url?: string) =>
    req<OtaCheckResult>("/api/ota/check", {
      method: "POST",
      body: JSON.stringify(feed_url ? { feed_url } : {}),
    }),
  otaApplyWeb: () =>
    req<{ ok: boolean; web_version: string; sha256: string; reload_required: boolean }>(
      "/api/ota/apply-web",
      { method: "POST" }
    ),
  otaRollbackWeb: () =>
    req<{ ok: boolean; web_version: string; reload_required: boolean }>(
      "/api/ota/rollback-web",
      { method: "POST" }
    ),
  otaDownloadApk: () => req<DownloadedApkInfo>("/api/ota/download-apk", { method: "POST" }),
};

export function agentLabel(kind: AgentKind): string {
  switch (kind) {
    case "open_code_acp":
      return "OpenCode ACP";
    case "agy_cli":
      return "AGY CLI";
    case "codex_cli":
      return "Codex CLI";
    case "removed_cli":
      return "Engine removed";
    case "generic_acp":
      return "ACP Agent";
    case "direct_llm":
      return "Direct LLM";
    case "pty_terminal":
      return "Terminal";
    case "claude_bridge":
      return "Claude Code";
  }
}

export function syncHostTheme(resolved: ResolvedTheme): void {
  const cap = window.__SAISOE_CAP__ || window.SaisoeHost?.getCapabilityToken?.() || "";
  if (window.SaisoeHost?.setTheme && cap) {
    try {
      window.SaisoeHost.setTheme(cap, resolved);
    } catch {
      // ignore host bridge errors in browser preview
    }
  }
}

export function reloadHostWebApp(): void {
  const cap = window.__SAISOE_CAP__ || window.SaisoeHost?.getCapabilityToken?.() || "";
  if (window.SaisoeHost?.reloadWebApp && cap) {
    try {
      window.SaisoeHost.reloadWebApp(cap);
      return;
    } catch {
      // fallback to browser reload
    }
  }
  const url = new URL(window.location.href);
  url.searchParams.set("ota", String(Date.now()));
  window.location.replace(url.toString());
}

export function installHostApk(
  fileName: string
): "started" | "needs_permission" | "not_found" | "unsupported" {
  const cap = window.__SAISOE_CAP__ || window.SaisoeHost?.getCapabilityToken?.() || "";
  if (window.SaisoeHost?.installApk && cap) {
    try {
      const res = window.SaisoeHost.installApk(cap, fileName);
      if (res === "started" || res === "needs_permission" || res === "not_found") {
        return res;
      }
    } catch {
      return "unsupported";
    }
  }
  return "unsupported";
}

export function saveHostSecret(key: string, value: string): boolean {
  const cap = window.__SAISOE_CAP__ || window.SaisoeHost?.getCapabilityToken?.() || "";
  if (window.SaisoeHost?.saveSecret && cap) {
    return window.SaisoeHost.saveSecret(cap, key, value);
  }
  return false;
}

export function deleteHostSecret(key: string): boolean {
  const cap = window.__SAISOE_CAP__ || window.SaisoeHost?.getCapabilityToken?.() || "";
  if (window.SaisoeHost?.deleteSecret && cap) {
    return window.SaisoeHost.deleteSecret(cap, key);
  }
  return false;
}


export function openHostBrowser(): boolean {
  const cap = window.__SAISOE_CAP__ || window.SaisoeHost?.getCapabilityToken?.() || "";
  if (window.SaisoeHost?.openBrowser && cap) {
    window.SaisoeHost.openBrowser(cap);
    return true;
  }
  return false;
}
