import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AlertCircle,
  ArrowDown,
  ArrowRightLeft,
  ArrowUp,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Copy,
  FileCode2,
  FolderGit2,
  GitFork,
  Globe,
  ImagePlus,
  Loader2,
  MessageSquareShare,
  Mic,
  Plus,
  RefreshCw,
  ShieldAlert,
  SlidersHorizontal,
  Square,
  Terminal,
  Wrench,
  X,
} from "lucide-react";
import {
  AcpOptionChoice,
  AcpSessionInfo,
  AgentKind,
  agentLabel,
  api,
  ApprovalItem,
  AttachmentInfo,
  CanonicalEvent,
  FileEntry,
  NativeEngineStatus,
  OfflineStatus,
  Project,
  Session,
} from "../api/client";
import { engineSpecForKind, isAcpAgentKind, NATIVE_ENGINE_SPECS } from "../api/engines";
import { BottomSheet, SheetOptionRow, SheetSectionLabel } from "./BottomSheet";
import { DiffLines, isDiffText, MarkdownBody, stripAnsi } from "./MarkdownBody";

interface SlashCommandItem {
  cmd: string;
  label: string;
  desc: string;
  prompt?: string;
}

const SLASH_COMMANDS: SlashCommandItem[] = [
  { cmd: "/diff", label: "Review diff", desc: "Inspect uncommitted changes", prompt: "Review the current uncommitted git diff and summarize any risks or bugs." },
  { cmd: "/review", label: "Code review", desc: "Audit recent edits", prompt: "Do a focused code review of the recent changes and suggest minimal improvements." },
  { cmd: "/compact", label: "Summarize session", desc: "Distill key decisions & next steps", prompt: "Summarize what we have accomplished so far, key decisions made, and the exact next steps." },
  { cmd: "/handoff", label: "Handoff", desc: "Transfer context to another agent" },
  { cmd: "/spawn", label: "Spawn worker", desc: "Start a parallel child session" },
  { cmd: "/terminal", label: "Terminal", desc: "Open interactive PTY shell / TUI" },
  { cmd: "/preview", label: "Live Preview", desc: "Preview local dev server & Design Mode" },
  { cmd: "/board", label: "Board", desc: "Open shared project context notes" },
  { cmd: "/clear", label: "New chat", desc: "Start a fresh session" },
];

const DIRECT_MODEL_PRESETS: Record<string, string[]> = {
  anthropic: ["claude-sonnet-4-20250514", "claude-3-7-sonnet-latest", "claude-3-5-haiku-latest"],
  gemini: ["gemini-2.5-pro", "gemini-2.5-flash"],
  openai: ["gpt-4.1", "gpt-4o", "o3-mini"],
  openrouter: ["anthropic/claude-sonnet-4", "google/gemini-2.5-pro", "openai/gpt-4.1"],
  ollama: ["qwen2.5-coder:7b", "llama3.2", "deepseek-r1:7b"],
  "9router": [],
  mock: ["mock-v1"],
};

const DIRECT_PROVIDERS = [
  { id: "anthropic", label: "Anthropic", desc: "Claude API" },
  { id: "gemini", label: "Google Gemini", desc: "Gemini API" },
  { id: "openai", label: "OpenAI", desc: "GPT & o-series API" },
  { id: "openrouter", label: "OpenRouter", desc: "Multi-provider API" },
  { id: "ollama", label: "Ollama", desc: "Local model server" },
  { id: "9router", label: "9router", desc: "Preset from Settings" },
  { id: "mock", label: "Mock", desc: "Offline test engine" },
];

const CODEX_MODEL_PRESETS = ["gpt-5.4", "gpt-5.3-codex", "o3"];
const CLAUDE_MODELS = [
  { id: "", label: "Default", desc: "Recommended by Claude Code" },
  { id: "opus", label: "opus", desc: "Deep reasoning & complex edits" },
  { id: "sonnet", label: "sonnet", desc: "Balanced speed & quality" },
  { id: "haiku", label: "haiku", desc: "Fast & lightweight" },
];
const CLAUDE_MODES = [
  { id: "acceptEdits", label: "Accept Edits", desc: "Auto-apply file edits, prompt on risky actions" },
  { id: "auto", label: "Auto", desc: "Automatic tool execution" },
  { id: "plan", label: "Plan", desc: "Analyze and plan before editing" },
  { id: "bypassPermissions", label: "Bypass", desc: "Skip all permission prompts" },
];
const CODEX_SANDBOXES = [
  { id: "danger-full-access", label: "Full Access", desc: "Unrestricted filesystem & commands" },
  { id: "workspace-write", label: "Workspace", desc: "Write inside project workspace" },
  { id: "read-only", label: "Read Only", desc: "Inspect without modifying files" },
];
const CODEX_EFFORTS = [
  { id: "", label: "Default" },
  { id: "low", label: "Low" },
  { id: "medium", label: "Medium" },
  { id: "high", label: "High" },
  { id: "xhigh", label: "Max" },
];

type ComposerSheet =
  | null
  | { kind: "actions" }
  | { kind: "context" }
  | { kind: "project" }
  | { kind: "quick_agent" }
  | { kind: "claude_model" }
  | { kind: "claude_mode" }
  | { kind: "codex_model" }
  | { kind: "codex_mode" }
  | { kind: "direct_model" }
  | { kind: "acp_option"; configId: string };

interface ChatPaneProps {
  session: Session | null;
  projects: Project[];
  activeProject: Project | null;
  activeWorktreeBranch?: string | null;
  worktreeFiles?: FileEntry[];
  onRefreshWorktreeFiles?: () => void;
  onOpenPreview?: () => void;
  onOpenBoard?: () => void;
  onNewChat?: () => void;
  quickAgent: AgentKind;
  onSelectQuickAgent: (kind: AgentKind) => void;
  onSelectProject: (id: string) => void;
  onNewProject: () => void;
  onQuickStartPrompt: (prompt: string, agentOverride?: AgentKind) => Promise<void>;
  onRegisterOverlayCloser: (fn: (() => boolean) | null) => void;
  onOpenInspector: () => void;
  onOpenAdvancedNewSession: () => void;
  events: CanonicalEvent[];
  approvals: ApprovalItem[];
  composerDraft: string;
  streamingText: string;
  streamingThinking: string;
  claudeMode: string;
  codexSandbox: string;
  codexEffort: string;
  nativeClaudeInstalled: boolean;
  opencodeAvailable: boolean;
  nativeAgyInstalled: boolean;
  nativeCodexInstalled: boolean;
  engines?: NativeEngineStatus[];
  acpInfo: AcpSessionInfo | null;
  acpLoading: boolean;
  acpError: string | null;
  onSelectAcpOption: (configId: string, value: string) => void;
  onRefreshAcpOptions: () => void;
  onUpdateDirectModel: (provider: string, model: string) => void;
  onUpdateClaudeConfig: (cfg: { model?: string; claude_mode?: string }) => void;
  onUpdateCodexConfig: (cfg: {
    model?: string;
    codex_sandbox?: string;
    codex_effort?: string;
  }) => void;
  onOpenClaudeSettings: () => void;
  onComposerDraftChange: (val: string) => void;
  onSendPrompt: (text: string, contextFrom?: string) => void;
  contextSources: Session[];
  suggestedContext: Session | null;
  onCancelTurn: () => void;
  onResolveApproval: (id: string, approved: boolean) => void;
  onJumpSession: (id: string) => void;
  onOpenSpawn: () => void;
  onOpenHandoff: () => void;
  onSwitchTerminal: () => void;
  onLaunchClaudeTui: () => void;
  onLaunchAgyTui: () => void;
  onLaunchCodexTui: () => void;
  onCopyNotice?: (msg: string) => void;
}

function shortPillLabel(raw: string, max = 18): string {
  const s = (raw || "").trim();
  if (s.length <= max) return s;
  return `${s.slice(0, max - 1)}…`;
}

function shortQuickName(kind: AgentKind): string {
  const spec = engineSpecForKind(kind);
  if (spec) return spec.shortLabel;
  if (kind === "direct_llm") return "Direct";
  return agentLabel(kind);
}

function groupChoices(options: AcpOptionChoice[]): Array<{ group: string; items: AcpOptionChoice[] }> {
  const buckets: Array<{ group: string; items: AcpOptionChoice[] }> = [];
  const idxMap = new Map<string, number>();
  for (const opt of options) {
    const key = opt.group || "";
    const existingIdx = idxMap.get(key);
    if (existingIdx !== undefined) {
      buckets[existingIdx].items.push(opt);
    } else {
      idxMap.set(key, buckets.length);
      buckets.push({ group: key, items: [opt] });
    }
  }
  return buckets;
}

function isGenericToolLabel(label: string): boolean {
  const low = (label || "").trim().toLowerCase();
  return (
    !low ||
    low === "tool" ||
    low === "execute" ||
    low === "read" ||
    low === "edit" ||
    low === "other" ||
    low === "search" ||
    low === "think" ||
    low === "fetch" ||
    low === "acp_tool"
  );
}

function summarizeToolArgs(args: Record<string, unknown>): string {
  const raw =
    args.file_path ??
    args.path ??
    args.command ??
    args.query ??
    args.pattern ??
    args.url ??
    args.title ??
    args.goal ??
    "";
  if (typeof raw === "string" && raw.trim()) {
    const s = raw.trim().replace(/\s+/g, " ");
    return s.length > 56 ? `${s.slice(0, 54)}…` : s;
  }
  if (Array.isArray(args.locations) && args.locations.length > 0) {
    const first = args.locations[0];
    if (first && typeof first === "object" && "path" in first && typeof first.path === "string") {
      const p = first.path.trim();
      return p.length > 56 ? `${p.slice(0, 54)}…` : p;
    }
  }
  return "";
}

function formatToolInputPreview(args: Record<string, unknown>): string {
  const keys = Object.keys(args || {});
  if (keys.length === 0) return "";
  if (keys.length === 1 && keys[0] === "command" && typeof args.command === "string") {
    return args.command;
  }
  return JSON.stringify(args, null, 2);
}

function basenameLike(raw: string): string {
  const clean = raw.replace(/\\/g, "/").replace(/\/+$/, "");
  if (!clean.includes("/")) return clean;
  const parts = clean.split("/").filter(Boolean);
  return parts[parts.length - 1] || clean;
}

type ToolCategory = "read" | "edit" | "cmd" | "search" | "other";

function humanizeTool(step: ToolTimelineItem): {
  verb: string;
  activeVerb: string;
  target: string;
  category: ToolCategory;
} {
  const name = (step.toolName || "").trim();
  const low = name.toLowerCase();
  const rawHint = summarizeToolArgs(step.args || {});

  let verb = name.replace(/[_-]+/g, " ").trim() || "Action";
  let activeVerb = verb;
  let category: ToolCategory = "other";

  if (
    low.includes("read_file") ||
    low === "read" ||
    low.includes("view_file") ||
    low.includes("cat_file")
  ) {
    verb = "Read file";
    activeVerb = "Reading file";
    category = "read";
  } else if (
    low.includes("edit") ||
    low.includes("write") ||
    low.includes("patch") ||
    low.includes("str_replace") ||
    low.includes("create_file") ||
    low.includes("replace_file")
  ) {
    verb = "Edited file";
    activeVerb = "Editing file";
    category = "edit";
  } else if (
    low.includes("bash") ||
    low.includes("shell") ||
    low.includes("execute") ||
    low.includes("run_command") ||
    low === "exec" ||
    low === "command"
  ) {
    verb = "Ran command";
    activeVerb = "Running command";
    category = "cmd";
  } else if (
    low.includes("grep") ||
    low.includes("glob") ||
    low.includes("search") ||
    low.includes("find") ||
    low.includes("list_files") ||
    low === "rg" ||
    low === "ls"
  ) {
    verb = "Searched files";
    activeVerb = "Searching files";
    category = "search";
  } else if (
    low.startsWith("saisoe_") ||
    low.includes("handoff") ||
    low.includes("spawn") ||
    low.includes("board")
  ) {
    verb = "Workspace action";
    activeVerb = "Updating workspace";
    category = "other";
  } else if (verb.length > 0) {
    verb = verb.charAt(0).toUpperCase() + verb.slice(1);
    activeVerb = verb;
  }

  let target = rawHint;
  if ((category === "read" || category === "edit") && rawHint) {
    target = basenameLike(rawHint);
  } else if (category === "cmd" && rawHint.length > 44) {
    target = `${rawHint.slice(0, 42)}…`;
  }

  return { verb, activeVerb, target, category };
}

interface ToolTimelineItem {
  kind: "tool_step";
  id: string;
  callId: string;
  toolName: string;
  args: Record<string, unknown>;
  output: string;
  isError: boolean;
  hasCall: boolean;
  hasResult: boolean;
}

type RenderEntry =
  | { kind: "event"; event: CanonicalEvent }
  | { kind: "assistant_group"; id: string; text: string; route?: string }
  | { kind: "thinking_group"; id: string; text: string }
  | ToolTimelineItem;

type GroupedRenderEntry =
  | { kind: "event"; event: CanonicalEvent }
  | { kind: "assistant_group"; id: string; text: string; route?: string }
  | { kind: "thinking_group"; id: string; text: string }
  | { kind: "tool_group"; id: string; steps: ToolTimelineItem[] };

function coalesceEvents(events: CanonicalEvent[]): RenderEntry[] {
  const out: RenderEntry[] = [];
  const toolByCallId = new Map<string, ToolTimelineItem>();

  for (const ev of events) {
    if (ev.payload.type === "assistant_message") {
      const prev = out[out.length - 1];
      if (prev && prev.kind === "assistant_group") {
        prev.text += ev.payload.text;
        if (ev.payload.route !== "offline") prev.route = undefined;
      } else {
        out.push({
          kind: "assistant_group",
          id: ev.id,
          text: ev.payload.text,
          route: ev.payload.route,
        });
      }
      continue;
    }

    if (ev.payload.type === "thinking") {
      const prev = out[out.length - 1];
      if (prev && prev.kind === "thinking_group") {
        prev.text += (prev.text.endsWith("\n") ? "" : "\n") + ev.payload.text;
      } else {
        out.push({ kind: "thinking_group", id: ev.id, text: ev.payload.text });
      }
      continue;
    }

    if (ev.payload.type === "tool_call") {
      const callId = ev.payload.call_id || ev.id;
      const incomingArgs = (ev.payload.args || {}) as Record<string, unknown>;
      const existing = toolByCallId.get(callId);
      if (existing) {
        if (isGenericToolLabel(existing.toolName) || !isGenericToolLabel(ev.payload.tool_name)) {
          existing.toolName = ev.payload.tool_name || existing.toolName;
        }
        if (Object.keys(incomingArgs).length > 0) {
          existing.args = { ...existing.args, ...incomingArgs };
        }
        existing.hasCall = true;
      } else {
        const item: ToolTimelineItem = {
          kind: "tool_step",
          id: ev.id,
          callId,
          toolName: ev.payload.tool_name || "tool",
          args: incomingArgs,
          output: "",
          isError: false,
          hasCall: true,
          hasResult: false,
        };
        toolByCallId.set(callId, item);
        out.push(item);
      }
      continue;
    }

    if (ev.payload.type === "tool_result") {
      const callId = ev.payload.call_id || ev.id;
      const existing = toolByCallId.get(callId);
      if (existing) {
        if (
          ev.payload.tool_name &&
          (isGenericToolLabel(existing.toolName) || !isGenericToolLabel(ev.payload.tool_name))
        ) {
          existing.toolName = ev.payload.tool_name;
        }
        existing.output = ev.payload.output || "";
        existing.isError = !!ev.payload.is_error;
        existing.hasResult = true;
      } else {
        const item: ToolTimelineItem = {
          kind: "tool_step",
          id: ev.id,
          callId,
          toolName: ev.payload.tool_name || "tool",
          args: {},
          output: ev.payload.output || "",
          isError: !!ev.payload.is_error,
          hasCall: false,
          hasResult: true,
        };
        toolByCallId.set(callId, item);
        out.push(item);
      }
      continue;
    }

    out.push({ kind: "event", event: ev });
  }

  return out;
}

function groupRenderEntries(entries: RenderEntry[]): GroupedRenderEntry[] {
  const out: GroupedRenderEntry[] = [];
  for (const item of entries) {
    if (item.kind === "tool_step") {
      const prev = out[out.length - 1];
      if (prev && prev.kind === "tool_group") {
        prev.steps.push(item);
      } else {
        out.push({ kind: "tool_group", id: `tg_${item.id}`, steps: [item] });
      }
    } else {
      out.push(item);
    }
  }
  return out;
}

function summarizeToolGroup(steps: ToolTimelineItem[], isWorking: boolean): {
  title: string;
  subtitle: string;
  anyRunning: boolean;
  errorCount: number;
} {
  const runningStep = isWorking ? [...steps].reverse().find((s) => !s.hasResult) : undefined;
  const errorCount = steps.filter((s) => s.isError).length;

  if (steps.length === 1) {
    const h = humanizeTool(steps[0]);
    return {
      title: runningStep ? `${h.activeVerb}…` : h.verb,
      subtitle: h.target,
      anyRunning: !!runningStep,
      errorCount,
    };
  }

  if (runningStep) {
    const h = humanizeTool(runningStep);
    return {
      title: `${h.activeVerb}…`,
      subtitle: h.target ? `${h.target} · step ${steps.length}` : `step ${steps.length}`,
      anyRunning: true,
      errorCount,
    };
  }

  const counts: Record<ToolCategory, number> = {
    read: 0,
    edit: 0,
    cmd: 0,
    search: 0,
    other: 0,
  };
  for (const s of steps) {
    counts[humanizeTool(s).category]++;
  }
  const parts: string[] = [];
  if (counts.read > 0) parts.push(`${counts.read} read${counts.read > 1 ? "s" : ""}`);
  if (counts.edit > 0) parts.push(`${counts.edit} edit${counts.edit > 1 ? "s" : ""}`);
  if (counts.cmd > 0) parts.push(`${counts.cmd} command${counts.cmd > 1 ? "s" : ""}`);
  if (counts.search > 0) parts.push(`${counts.search} search${counts.search > 1 ? "es" : ""}`);
  if (counts.other > 0) parts.push(`${counts.other} action${counts.other > 1 ? "s" : ""}`);

  const title =
    errorCount > 0
      ? `${steps.length} steps · ${errorCount} failed`
      : `Completed ${steps.length} steps`;
  return {
    title,
    subtitle: parts.join(", "),
    anyRunning: false,
    errorCount,
  };
}

function needsClaudeLoginHint(text: string): boolean {
  const low = text.toLowerCase();
  return (
    low.includes("claude tui") ||
    low.includes("oauth") ||
    low.includes("/login") ||
    low.includes("not logged in") ||
    low.includes("authentication")
  );
}

function needsClaudeInstallHint(text: string): boolean {
  const low = text.toLowerCase();
  return low.includes("not installed yet") || low.includes("native claude code");
}

function needsAgyLoginHint(text: string): boolean {
  const low = text.toLowerCase();
  return low.includes("agy login") || low.includes("-32000") || low.includes("agy cli authentication");
}

function needsCodexLoginHint(text: string): boolean {
  const low = text.toLowerCase();
  return low.includes("codex login") || low.includes("401 unauthorized") || low.includes("missing bearer");
}

interface AssistantMessageBubbleProps {
  id: string;
  text: string;
  route?: string;
  copied: boolean;
  onCopy: (id: string, text: string) => void;
}

const AssistantMessageBubble = React.memo<AssistantMessageBubbleProps>(
  ({ id, text, route, copied, onCopy }) => (
    <div className="msg msg-assistant">
      <MarkdownBody text={text} />
      <div className="msg-footer-actions">
        {route === "offline" && (
          <span className="msg-route-badge" title="Dijawab model GGUF lokal di HP ini">
            Offline
          </span>
        )}
        <button
          type="button"
          className="msg-copy-btn"
          onClick={() => onCopy(id, text)}
          title="Copy response"
        >
          {copied ? <Check size={13} /> : <Copy size={13} />}
          <span>{copied ? "Copied" : "Copy"}</span>
        </button>
      </div>
    </div>
  )
);
AssistantMessageBubble.displayName = "AssistantMessageBubble";

export const ChatPane: React.FC<ChatPaneProps> = ({
  session,
  projects,
  activeProject,
  activeWorktreeBranch,
  worktreeFiles,
  onRefreshWorktreeFiles,
  onOpenPreview,
  onOpenBoard,
  onNewChat,
  quickAgent,
  onSelectQuickAgent,
  onSelectProject,
  onNewProject,
  onQuickStartPrompt,
  onRegisterOverlayCloser,
  onOpenInspector,
  onOpenAdvancedNewSession,
  events,
  approvals,
  composerDraft,
  streamingText,
  streamingThinking,
  claudeMode,
  codexSandbox,
  codexEffort,
  nativeClaudeInstalled,
  opencodeAvailable,
  nativeAgyInstalled,
  nativeCodexInstalled,
  engines,
  acpInfo,
  acpLoading,
  acpError,
  onSelectAcpOption,
  onRefreshAcpOptions,
  onUpdateDirectModel,
  onUpdateClaudeConfig,
  onUpdateCodexConfig,
  onOpenClaudeSettings,
  onComposerDraftChange,
  onSendPrompt,
  contextSources,
  suggestedContext,
  onCancelTurn,
  onResolveApproval,
  onJumpSession,
  onOpenSpawn,
  onOpenHandoff,
  onSwitchTerminal,
  onLaunchClaudeTui,
  onLaunchAgyTui,
  onLaunchCodexTui,
  onCopyNotice,
}) => {
  const scrollRef = useRef<HTMLDivElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const [expanded, setExpanded] = useState<Record<string, boolean>>({});
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const [sheet, setSheet] = useState<ComposerSheet>(null);
  // Offline routing: model pickers list the downloaded GGUF models
  // instead of cloud/9router presets. Loaded when a picker opens.
  const [offlineStatus, setOfflineStatus] = useState<OfflineStatus | null>(null);
  useEffect(() => {
    if (sheet?.kind === "claude_model" || sheet?.kind === "codex_model" || sheet?.kind === "direct_model") {
      api.getOffline().then(setOfflineStatus).catch(() => setOfflineStatus(null));
    }
  }, [sheet?.kind]);
  const offlinePickerModels =
    offlineStatus?.mode === "offline"
      ? (offlineStatus.models || [])
          .filter((m) => m.size > 0)
          .sort((a, b) =>
            a.name === offlineStatus.preset_model ? -1 : b.name === offlineStatus.preset_model ? 1 : a.name.localeCompare(b.name)
          )
      : null;
  const [isNearBottom, setIsNearBottom] = useState(true);
  const [customModelDraft, setCustomModelDraft] = useState("");
  const [directProviderDraft, setDirectProviderDraft] = useState(session?.provider || "anthropic");
  const [startingQuick, setStartingQuick] = useState(false);
  const [attachments, setAttachments] = useState<Array<AttachmentInfo & { previewUrl: string }>>([]);
  const [uploadingImage, setUploadingImage] = useState(false);
  const [contextChoice, setContextChoice] = useState<"offered" | "added" | "dismissed">("offered");
  const [pickedContextId, setPickedContextId] = useState<string | null>(null);
  const contextSource =
    contextSources.find((s) => s.id === pickedContextId) ?? suggestedContext;
  const [pickerDismissed, setPickerDismissed] = useState(false);
  const [pickerIndex, setPickerIndex] = useState(0);
  const [voiceListening, setVoiceListening] = useState(false);
  useEffect(() => {
    setContextChoice("offered");
    setPickedContextId(null);
  }, [session?.id]);

  const draftRef = useRef(composerDraft);
  useEffect(() => {
    draftRef.current = composerDraft;
  }, [composerDraft]);

  const hasNativeVoice = useMemo(() => {
    const cap = window.__SAISOE_CAP__ || window.SaisoeHost?.getCapabilityToken?.() || "";
    try {
      return !!(cap && window.SaisoeHost?.hasVoiceDictation?.(cap));
    } catch {
      return false;
    }
  }, []);

  const hasWebSpeech = useMemo(() => {
    const w = window as unknown as Record<string, unknown>;
    return typeof w.SpeechRecognition === "function" || typeof w.webkitSpeechRecognition === "function";
  }, []);

  const voiceSupported = hasNativeVoice || hasWebSpeech;

  useEffect(() => {
    const onVoice = (e: Event) => {
      const text = (e as CustomEvent<string>).detail;
      if (!text) return;
      const cur = draftRef.current;
      const next = cur && !cur.endsWith(" ") && !cur.endsWith("\n") ? `${cur} ${text}` : `${cur}${text}`;
      onComposerDraftChange(next);
      setVoiceListening(false);
    };
    window.addEventListener("saisoe:voice-result", onVoice);
    return () => window.removeEventListener("saisoe:voice-result", onVoice);
  }, [onComposerDraftChange]);

  const handleStartVoice = () => {
    if (!voiceSupported) return;
    if (hasNativeVoice) {
      const cap = window.__SAISOE_CAP__ || window.SaisoeHost?.getCapabilityToken?.() || "";
      if (cap && window.SaisoeHost?.startVoiceDictation?.(cap, "")) {
        setVoiceListening(true);
        window.setTimeout(() => setVoiceListening(false), 15000);
      }
      return;
    }
    const w = window as unknown as {
      SpeechRecognition?: new () => {
        lang: string;
        interimResults: boolean;
        onresult: ((ev: { results: ArrayLike<ArrayLike<{ transcript: string }>> }) => void) | null;
        onerror: (() => void) | null;
        onend: (() => void) | null;
        start: () => void;
      };
      webkitSpeechRecognition?: new () => {
        lang: string;
        interimResults: boolean;
        onresult: ((ev: { results: ArrayLike<ArrayLike<{ transcript: string }>> }) => void) | null;
        onerror: (() => void) | null;
        onend: (() => void) | null;
        start: () => void;
      };
    };
    const Ctor = w.SpeechRecognition || w.webkitSpeechRecognition;
    if (!Ctor) return;
    try {
      const rec = new Ctor();
      rec.lang = navigator.language || "en-US";
      rec.interimResults = false;
      rec.onresult = (ev) => {
        const transcript = ev.results?.[0]?.[0]?.transcript?.trim();
        if (transcript) {
          const cur = draftRef.current;
          onComposerDraftChange(
            cur && !cur.endsWith(" ") && !cur.endsWith("\n") ? `${cur} ${transcript}` : `${cur}${transcript}`
          );
        }
      };
      rec.onerror = () => setVoiceListening(false);
      rec.onend = () => setVoiceListening(false);
      setVoiceListening(true);
      rec.start();
    } catch {
      setVoiceListening(false);
    }
  };

  const handleUploadFiles = async (fileList: FileList | File[]) => {
    const imgs = Array.from(fileList).filter((f) => f.type.startsWith("image/") || /\.(png|jpe?g|webp|gif)$/i.test(f.name));
    if (imgs.length === 0) return;
    setUploadingImage(true);
    try {
      for (const file of imgs.slice(0, 4)) {
        const uploaded = await api.uploadAttachment(file);
        const previewUrl = URL.createObjectURL(file);
        setAttachments((prev) => [...prev, { ...uploaded, previewUrl }]);
      }
      onCopyNotice?.(imgs.length === 1 ? "Image attached" : `${Math.min(imgs.length, 4)} images attached`);
    } catch (e: unknown) {
      onCopyNotice?.(e instanceof Error ? e.message : "Failed attaching image");
    } finally {
      setUploadingImage(false);
      if (fileInputRef.current) fileInputRef.current.value = "";
    }
  };

  const removeAttachment = (id: string) => {
    setAttachments((prev) => {
      const found = prev.find((a) => a.id === id);
      if (found) URL.revokeObjectURL(found.previewUrl);
      return prev.filter((a) => a.id !== id);
    });
  };

  const slashQueryMatch = useMemo(() => {
    if (pickerDismissed) return null;
    if (composerDraft.includes("\n")) return null;
    const m = composerDraft.match(/^\/([a-zA-Z0-9_-]*)$/);
    return m ? m[1].toLowerCase() : null;
  }, [composerDraft, pickerDismissed]);

  const mentionMatch = useMemo(() => {
    if (pickerDismissed || slashQueryMatch !== null) return null;
    const m = composerDraft.match(/(?:^|\s)@([^\s@]*)$/);
    return m ? m[1].toLowerCase() : null;
  }, [composerDraft, pickerDismissed, slashQueryMatch]);

  const slashMatches = useMemo(() => {
    if (slashQueryMatch === null) return [];
    return SLASH_COMMANDS.filter(
      (c) =>
        !slashQueryMatch ||
        c.cmd.slice(1).includes(slashQueryMatch) ||
        c.label.toLowerCase().includes(slashQueryMatch)
    );
  }, [slashQueryMatch]);

  const mentionMatches = useMemo(() => {
    if (mentionMatch === null) return [];
    const list = (worktreeFiles || []).filter((f) => !f.is_dir);
    return list
      .filter((f) => !mentionMatch || f.path.toLowerCase().includes(mentionMatch))
      .slice(0, 8);
  }, [mentionMatch, worktreeFiles]);

  useEffect(() => {
    setPickerIndex(0);
    if (mentionMatch !== null && (!worktreeFiles || worktreeFiles.length === 0)) {
      onRefreshWorktreeFiles?.();
    }
  }, [mentionMatch, slashQueryMatch, worktreeFiles, onRefreshWorktreeFiles]);

  const insertFileMention = (filePath: string) => {
    const next = composerDraft.replace(/@([^\s@]*)$/, `@${filePath} `);
    onComposerDraftChange(next);
    setPickerDismissed(false);
    textareaRef.current?.focus();
  };

  const runSlashCommand = (item: SlashCommandItem) => {
    onComposerDraftChange("");
    setPickerDismissed(false);
    if (item.prompt) {
      void submitText(item.prompt);
      return;
    }
    switch (item.cmd) {
      case "/handoff":
        onOpenHandoff();
        break;
      case "/spawn":
        onOpenSpawn();
        break;
      case "/terminal":
        if (isClaude) onLaunchClaudeTui();
        else if (isAgy) onLaunchAgyTui();
        else if (isCodex) onLaunchCodexTui();
        else onSwitchTerminal();
        break;
      case "/preview":
        onOpenPreview?.();
        break;
      case "/board":
        onOpenBoard?.();
        break;
      case "/clear":
        onNewChat?.();
        break;
    }
  };

  useEffect(() => {
    setDirectProviderDraft(session?.provider || "anthropic");
    setCustomModelDraft(session?.model || "");
  }, [session?.id, session?.provider, session?.model]);

  // Register overlay closer so native Android Back closes open sheets first.
  useEffect(() => {
    onRegisterOverlayCloser(() => {
      if (sheet) {
        setSheet(null);
        return true;
      }
      return false;
    });
    return () => onRegisterOverlayCloser(null);
  }, [sheet, onRegisterOverlayCloser]);

  // Auto-grow composer textarea smoothly from 1 line up to 160px.
  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 160)}px`;
  }, [composerDraft]);

  const groupedEntries = useMemo(() => groupRenderEntries(coalesceEvents(events)), [events]);

  // Force scroll to bottom when switching sessions.
  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    el.scrollTop = el.scrollHeight;
    setIsNearBottom(true);
  }, [session?.id]);

  // Smart auto-scroll while streaming: only follow if user is near the bottom.
  useEffect(() => {
    const el = scrollRef.current;
    if (!el || !isNearBottom) return;
    el.scrollTop = el.scrollHeight;
  }, [groupedEntries.length, streamingText, streamingThinking, isNearBottom]);

  const handleScroll = () => {
    const el = scrollRef.current;
    if (!el) return;
    const dist = el.scrollHeight - el.scrollTop - el.clientHeight;
    setIsNearBottom(dist < 96);
  };

  const scrollToBottom = () => {
    const el = scrollRef.current;
    if (!el) return;
    el.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
    setIsNearBottom(true);
  };

  const toggle = (id: string) => {
    setExpanded((prev) => ({ ...prev, [id]: !prev[id] }));
  };

  const copyMessage = useCallback(async (id: string, text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedId(id);
      onCopyNotice?.("Copied response");
      window.setTimeout(() => setCopiedId((c) => (c === id ? null : c)), 1600);
    } catch {
      // ignore clipboard restrictions
    }
  }, [onCopyNotice]);

  const isWorking = session?.status === "working";
  const isAgy = session?.agent_kind === "agy_cli";
  const isCodex = session?.agent_kind === "codex_cli";
  const isOpenCode = session?.agent_kind === "open_code_acp";
  const isAcp = isAcpAgentKind(session?.agent_kind);
  const isDirect = session?.agent_kind === "direct_llm";
  const isClaude = session?.agent_kind === "claude_bridge";

  const isQuickReady = (kind: AgentKind): boolean => {
    const found = engines?.find((e) => e.agent_kind === kind);
    if (found) return found.installed;
    if (kind === "claude_bridge") return nativeClaudeInstalled;
    if (kind === "open_code_acp") return opencodeAvailable;
    if (kind === "agy_cli") return nativeAgyInstalled;
    if (kind === "codex_cli") return nativeCodexInstalled;
    return false;
  };

  const quickNativeItems: Array<{ kind: AgentKind; label: string; desc: string; ready: boolean }> =
    NATIVE_ENGINE_SPECS.map((spec) => {
      const ready = isQuickReady(spec.kind);
      const st = engines?.find((e) => e.agent_kind === spec.kind);
      const ver = st?.version ? `v${st.version} · ` : "";
      return {
        kind: spec.kind,
        label: spec.label,
        desc: ready ? `${ver}${spec.meta} · ready` : `${spec.meta} · tap to install in Engines`,
        ready,
      };
    });
  quickNativeItems.sort((a, b) => Number(b.ready) - Number(a.ready));

  const quickAgentItems: Array<{ kind: AgentKind; label: string; desc: string; ready: boolean }> = [
    ...quickNativeItems,
    {
      kind: "direct_llm",
      label: "Direct API",
      desc: "Anthropic, Gemini, OpenAI, OpenRouter, Ollama, 9router",
      ready: true,
    },
  ];

  const selectedQuickInfo =
    quickAgentItems.find((a) => a.kind === quickAgent) || quickAgentItems[0];

  const homeQuickPills: typeof quickAgentItems = (() => {
    const picked: typeof quickAgentItems = [selectedQuickInfo];
    for (const item of quickAgentItems) {
      if (picked.length >= 4) break;
      if (!picked.some((p) => p.kind === item.kind)) {
        picked.push(item);
      }
    }
    return picked;
  })();

  const pendingForSession = new Map<string, ApprovalItem>();
  if (session) {
    for (const a of approvals) {
      if (a.session_id === session.id && a.status === "pending") {
        pendingForSession.set(a.id, a);
      }
    }
  }

  const submitText = async (raw: string) => {
    const t = raw.trim();
    if ((!t && attachments.length === 0) || startingQuick) return;
    const prefixLines = attachments.map((a) => `[Attached image: ${a.path}]`);
    const finalPrompt = [...prefixLines, t].filter(Boolean).join("\n");
    const toRevoke = [...attachments];
    setAttachments([]);
    for (const a of toRevoke) {
      URL.revokeObjectURL(a.previewUrl);
    }
    setPickerDismissed(false);
    if (!session) {
      setStartingQuick(true);
      onComposerDraftChange("");
      try {
        await onQuickStartPrompt(finalPrompt, quickAgent);
      } finally {
        setStartingQuick(false);
      }
      return;
    }
    onSendPrompt(finalPrompt, contextChoice === "added" ? contextSource?.id : undefined);
    setContextChoice("offered");
    setPickedContextId(null);
    onComposerDraftChange("");
    setIsNearBottom(true);
    window.requestAnimationFrame(() => {
      const el = scrollRef.current;
      if (el) el.scrollTop = el.scrollHeight;
    });
  };

  const handleStarterPrompt = (prompt: string) => {
    void submitText(prompt);
  };

  const claudeModelLabel =
    session?.model === "opus" || session?.model === "sonnet" || session?.model === "haiku"
      ? session.model
      : "Default";
  const claudeModeLabel =
    CLAUDE_MODES.find((m) => m.id === claudeMode)?.label || "Accept Edits";
  const codexSandboxLabel =
    CODEX_SANDBOXES.find((s) => s.id === codexSandbox)?.label || "Full Access";
  const directProviderLabel =
    DIRECT_PROVIDERS.find((p) => p.id === (session?.provider || directProviderDraft))?.label ||
    session?.provider ||
    "Anthropic";

  const showHomeCanvas = !session || (groupedEntries.length === 0 && !isWorking);

  const activeAcpOpt =
    sheet?.kind === "acp_option" && acpInfo
      ? acpInfo.config_options.find((o) => o.id === sheet.configId) || null
      : null;

  const modelSuggestions = useMemo(
    () => DIRECT_MODEL_PRESETS[directProviderDraft] || [],
    [directProviderDraft]
  );

  return (
    <div className="chat-pane">
      {/* Subtle inline recovery bars when an engine needs setup */}
      {session && isAcp && acpError && (
        <div className="inline-recovery-bar">
          <span className="acp-error-text">{acpError}</span>
          <div className="acp-error-actions">
            {isAgy && needsAgyLoginHint(acpError) && (
              <button className="btn-sm btn-primary" onClick={onLaunchAgyTui}>
                <Terminal size={12} /> Login
              </button>
            )}
            <button className="btn-sm btn-secondary" onClick={onOpenClaudeSettings}>
              Engines
            </button>
            <button className="btn-sm btn-secondary" onClick={onRefreshAcpOptions}>
              <RefreshCw size={12} />
            </button>
          </div>
        </div>
      )}

      {session && isClaude && !nativeClaudeInstalled && (
        <div className="inline-recovery-bar">
          <span className="acp-error-text">Claude Code is not installed yet.</span>
          <button className="btn-sm btn-primary" onClick={onOpenClaudeSettings}>
            Open Engines
          </button>
        </div>
      )}

      {session && isOpenCode && !opencodeAvailable && (
        <div className="inline-recovery-bar">
          <span className="acp-error-text">OpenCode is not installed yet.</span>
          <button className="btn-sm btn-primary" onClick={onOpenClaudeSettings}>
            Open Engines
          </button>
        </div>
      )}

      {session && isAgy && !nativeAgyInstalled && (
        <div className="inline-recovery-bar">
          <span className="acp-error-text">AGY CLI is not installed yet.</span>
          <button className="btn-sm btn-primary" onClick={onOpenClaudeSettings}>
            Open Engines
          </button>
        </div>
      )}

      {session && isCodex && !nativeCodexInstalled && (
        <div className="inline-recovery-bar">
          <span className="acp-error-text">Codex CLI is not installed yet.</span>
          <button className="btn-sm btn-primary" onClick={onOpenClaudeSettings}>
            Open Engines
          </button>
        </div>
      )}

      {/* Main chat scroll stream */}
      <div className="chat-scroll" ref={scrollRef} onScroll={handleScroll}>
        <div className={`chat-stream ${showHomeCanvas ? "is-empty" : ""}`}>
          {showHomeCanvas ? (
            <div className="chat-welcome">
              <button
                type="button"
                className="workspace-pill"
                onClick={() => (projects.length > 0 ? setSheet({ kind: "project" }) : onNewProject())}
              >
                <FolderGit2 size={14} />
                <span className="truncate">{activeProject ? activeProject.name : "Open workspace"}</span>
                {projects.length > 0 && <ChevronDown size={13} className="muted-icon" />}
              </button>

              <h1>{session ? session.title : "What are we building?"}</h1>
              <p className="welcome-sub">
                {session
                  ? `${agentLabel(session.agent_kind)}${activeWorktreeBranch ? ` · ${activeWorktreeBranch}` : ""}`
                  : activeProject
                  ? `Choose an agent and start chatting directly in ${activeProject.name}.`
                  : "Open a project folder to begin working with native agents."}
              </p>

              {!session && (
                <>
                  <div className="quick-agent-row horizontal-scroll" role="tablist" aria-label="Select agent">
                    {homeQuickPills.map((item) => (
                      <button
                        key={item.kind}
                        type="button"
                        role="tab"
                        aria-selected={quickAgent === item.kind}
                        className={`quick-agent-pill ${quickAgent === item.kind ? "active" : ""}`}
                        onClick={() => onSelectQuickAgent(item.kind)}
                      >
                        <span className={`readiness-dot ${item.ready ? "ready" : ""}`} />
                        <span>{shortQuickName(item.kind)}</span>
                      </button>
                    ))}
                    <button
                      type="button"
                      className="quick-agent-pill"
                      onClick={() => setSheet({ kind: "quick_agent" })}
                      aria-label="Choose from all 4 engines"
                    >
                      <span>More</span>
                      <ChevronDown size={13} />
                    </button>
                  </div>
                  {!selectedQuickInfo.ready && (
                    <button
                      type="button"
                      className="inline-setup-link"
                      onClick={onOpenClaudeSettings}
                    >
                      {selectedQuickInfo.label} is not installed yet · Open Engines
                    </button>
                  )}
                </>
              )}

              <div className="starter-grid">
                <button
                  type="button"
                  className="starter-chip"
                  onClick={() => handleStarterPrompt("Explain the structure of this codebase and key entry points.")}
                >
                  <span className="starter-title">Explain this codebase</span>
                  <span className="starter-sub">Architecture & key files</span>
                </button>
                <button
                  type="button"
                  className="starter-chip"
                  onClick={() => handleStarterPrompt("Review the recent changes and highlight any risks or improvements.")}
                >
                  <span className="starter-title">Review recent changes</span>
                  <span className="starter-sub">Spot regressions early</span>
                </button>
                <button
                  type="button"
                  className="starter-chip"
                  onClick={() => handleStarterPrompt("Find likely bugs or edge cases and propose a minimal fix.")}
                >
                  <span className="starter-title">Find and fix bugs</span>
                  <span className="starter-sub">Inspect & patch issues</span>
                </button>
                <button
                  type="button"
                  className="starter-chip"
                  onClick={() => {
                    if (isClaude) onLaunchClaudeTui();
                    else if (isAgy) onLaunchAgyTui();
                    else if (isCodex) onLaunchCodexTui();
                    else onSwitchTerminal();
                  }}
                >
                  <span className="starter-title">Open Terminal</span>
                  <span className="starter-sub">Interactive shell or TUI</span>
                </button>
              </div>
            </div>
          ) : (
            groupedEntries.map((entry) => {
              if (entry.kind === "assistant_group") {
                return (
                  <AssistantMessageBubble
                    key={entry.id}
                    id={entry.id}
                    text={entry.text}
                    route={entry.route}
                    copied={copiedId === entry.id}
                    onCopy={copyMessage}
                  />
                );
              }

              if (entry.kind === "thinking_group") {
                const open = !!expanded[entry.id];
                return (
                  <div key={entry.id} className="thought-disclosure">
                    <button
                      type="button"
                      className="thought-head"
                      onClick={() => toggle(entry.id)}
                    >
                      {open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                      <span>Thought process</span>
                    </button>
                    {open && <pre className="thought-body">{stripAnsi(entry.text)}</pre>}
                  </div>
                );
              }

              if (entry.kind === "tool_group") {
                const groupOpen = !!expanded[entry.id];
                const summary = summarizeToolGroup(entry.steps, !!isWorking);
                const singleStep = entry.steps.length === 1 ? entry.steps[0] : null;
                const singleCleanOut = singleStep?.output ? stripAnsi(singleStep.output) : "";
                const singleInputPreview = singleStep ? formatToolInputPreview(singleStep.args || {}) : "";
                const singleHasDetails = !!singleCleanOut || !!singleInputPreview;

                return (
                  <div
                    key={entry.id}
                    className={`activity-group ${summary.errorCount > 0 ? "has-error" : ""}`}
                  >
                    <button
                      type="button"
                      className="activity-head"
                      onClick={() => (singleStep && !singleHasDetails ? undefined : toggle(entry.id))}
                      disabled={!!singleStep && !singleHasDetails}
                    >
                      {summary.anyRunning ? (
                        <Loader2 size={14} className="spin tool-icon-running" />
                      ) : summary.errorCount > 0 ? (
                        <AlertCircle size={14} className="tool-icon-error" />
                      ) : (
                        <CheckCircle2 size={14} className="tool-icon-done" />
                      )}
                      <span className="activity-title">{summary.title}</span>
                      {summary.subtitle && (
                        <span className="activity-sub truncate">{summary.subtitle}</span>
                      )}
                      {(!singleStep || singleHasDetails) && (
                        <span className="activity-chevron">
                          {groupOpen ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                        </span>
                      )}
                    </button>

                    {groupOpen && singleStep && singleHasDetails && (
                      <div className="activity-detail-pane">
                        {singleInputPreview && (
                          <div className="tool-section">
                            <div className="tool-section-label">Input</div>
                            <pre className="tool-step-pre">{singleInputPreview}</pre>
                          </div>
                        )}
                        {singleCleanOut && (
                          <div className="tool-section">
                            <div className="tool-section-label">
                              {singleStep.isError ? "Error" : "Output"}
                            </div>
                            <pre className={`tool-step-pre ${singleStep.isError ? "error" : ""}`}>
                              {isDiffText("", singleCleanOut) ? (
                                <DiffLines code={singleCleanOut} />
                              ) : (
                                singleCleanOut
                              )}
                            </pre>
                          </div>
                        )}
                      </div>
                    )}

                    {groupOpen && !singleStep && (
                      <div className="activity-steps-list">
                        {entry.steps.map((step) => {
                          const h = humanizeTool(step);
                          const stepOpen = !!expanded[step.id];
                          const inputPreview = formatToolInputPreview(step.args || {});
                          const cleanOut = step.output ? stripAnsi(step.output) : "";
                          const outIsDiff = cleanOut ? isDiffText("", cleanOut) : false;
                          const running = !step.hasResult && !!isWorking;
                          const hasDetails = !!inputPreview || !!cleanOut;
                          return (
                            <div key={step.id} className="activity-step">
                              <button
                                type="button"
                                className="activity-step-head"
                                onClick={() => hasDetails && toggle(step.id)}
                                disabled={!hasDetails}
                              >
                                {running ? (
                                  <Loader2 size={13} className="spin tool-icon-running" />
                                ) : step.isError ? (
                                  <AlertCircle size={13} className="tool-icon-error" />
                                ) : step.hasResult ? (
                                  <CheckCircle2 size={13} className="tool-icon-done" />
                                ) : (
                                  <Wrench size={13} className="tool-icon-idle" />
                                )}
                                <span className="activity-step-verb">
                                  {running ? `${h.activeVerb}…` : h.verb}
                                </span>
                                {h.target && (
                                  <span className="activity-step-target truncate">{h.target}</span>
                                )}
                                {hasDetails && (
                                  <span className="activity-chevron">
                                    {stepOpen ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
                                  </span>
                                )}
                              </button>
                              {stepOpen && hasDetails && (
                                <div className="activity-detail-pane nested">
                                  {inputPreview && (
                                    <div className="tool-section">
                                      <div className="tool-section-label">Input</div>
                                      <pre className="tool-step-pre">{inputPreview}</pre>
                                    </div>
                                  )}
                                  {cleanOut && (
                                    <div className="tool-section">
                                      <div className="tool-section-label">
                                        {step.isError ? "Error" : "Output"}
                                      </div>
                                      <pre className={`tool-step-pre ${step.isError ? "error" : ""}`}>
                                        {outIsDiff ? <DiffLines code={cleanOut} /> : cleanOut}
                                      </pre>
                                    </div>
                                  )}
                                </div>
                              )}
                            </div>
                          );
                        })}
                      </div>
                    )}
                  </div>
                );
              }

              const ev = entry.event;
              const p = ev.payload;
              switch (p.type) {
                case "user_message":
                  return (
                    <div key={ev.id} className="msg msg-user">
                      <div className="msg-body prewrap">{p.text}</div>
                    </div>
                  );
                case "approval_request": {
                  const pending = pendingForSession.get(p.approval_id);
                  return (
                    <div key={ev.id} className="approval-card">
                      <div className="approval-head">
                        <ShieldAlert size={16} />
                        <span>Permission needed</span>
                        <span className="mono-badge">{p.tool_name}</span>
                      </div>
                      <div className="approval-summary mono">{p.summary}</div>
                      {pending && (
                        <div className="approval-actions">
                          <button
                            className="btn-approval btn-reject"
                            onClick={() => onResolveApproval(p.approval_id, false)}
                          >
                            <X size={15} /> Reject
                          </button>
                          <button
                            className="btn-approval btn-allow"
                            onClick={() => onResolveApproval(p.approval_id, true)}
                          >
                            <Check size={15} /> Allow
                          </button>
                        </div>
                      )}
                    </div>
                  );
                }
                case "approval_decision":
                  return (
                    <div key={ev.id} className="system-pill">
                      {p.approved ? "Allowed" : "Rejected"}
                      {p.reason ? ` — ${p.reason}` : ""}
                    </div>
                  );
                case "handoff_notice":
                  return (
                    <button
                      key={ev.id}
                      className="handoff-banner"
                      onClick={() => onJumpSession(p.peer_session_id)}
                    >
                      <ArrowRightLeft size={14} />
                      <span>
                        {p.direction === "outgoing" ? "Handed off to" : "Continued from"}{" "}
                        <strong>{p.peer_agent}</strong> · {p.summary}
                      </span>
                    </button>
                  );
                case "agent_message":
                  return (
                    <div key={ev.id} className="agent-msg-card">
                      <div className="agent-msg-head">
                        <MessageSquareShare size={13} />
                        <span>Agent message</span>
                      </div>
                      <div className="prewrap">{p.text}</div>
                    </div>
                  );
                case "system_notice": {
                  const showAgyLogin = p.level === "error" && needsAgyLoginHint(p.text);
                  const showCodexLogin =
                    p.level === "error" && !showAgyLogin && needsCodexLoginHint(p.text);
                  const showClaudeLogin =
                    p.level === "error" &&
                    !showAgyLogin &&
                    !showCodexLogin &&
                    needsClaudeLoginHint(p.text);
                  const showSetup =
                    p.level === "error" &&
                    !showAgyLogin &&
                    !showCodexLogin &&
                    !showClaudeLogin &&
                    needsClaudeInstallHint(p.text);
                  const isRichNotice =
                    p.level !== "error" &&
                    (p.text.includes("\n") || p.text.startsWith("**Plan**"));
                  return (
                    <div key={ev.id} className="system-notice-wrap">
                      {isRichNotice ? (
                        <div className="system-pill level-plan">
                          <MarkdownBody text={p.text} />
                        </div>
                      ) : (
                        <div className={`system-pill level-${p.level}`}>{p.text}</div>
                      )}
                      {showAgyLogin && (
                        <button className="btn-sm btn-secondary" onClick={onLaunchAgyTui}>
                          <Terminal size={13} /> Open AGY Login
                        </button>
                      )}
                      {showCodexLogin && (
                        <button className="btn-sm btn-secondary" onClick={onLaunchCodexTui}>
                          <Terminal size={13} /> Open Codex Login
                        </button>
                      )}
                      {showClaudeLogin && (
                        <button className="btn-sm btn-secondary" onClick={onLaunchClaudeTui}>
                          <Terminal size={13} /> Open Claude Login
                        </button>
                      )}
                      {showSetup && (
                        <button className="btn-sm btn-primary" onClick={onOpenClaudeSettings}>
                          Open Engines
                        </button>
                      )}
                    </div>
                  );
                }
                default:
                  return null;
              }
            })
          )}

          {isWorking && (
            <div className="streaming-block">
              {streamingThinking && (
                <div className="thought-disclosure">
                  <button
                    type="button"
                    className="thought-head"
                    onClick={() => toggle("__live_thinking__")}
                  >
                    {expanded["__live_thinking__"] ? (
                      <ChevronDown size={14} />
                    ) : (
                      <ChevronRight size={14} />
                    )}
                    <span>Thinking…</span>
                  </button>
                  {expanded["__live_thinking__"] && (
                    <pre className="thought-body">{streamingThinking}</pre>
                  )}
                </div>
              )}
              {streamingText ? (
                <div className="msg msg-assistant live">
                  <MarkdownBody text={streamingText} />
                  <span className="streaming-cursor" aria-hidden="true" />
                </div>
              ) : (
                <div className="streaming-pulse">
                  <span className="pulse-dot" />
                  <span>Thinking…</span>
                </div>
              )}
            </div>
          )}
        </div>
      </div>

      {/* Floating scroll-to-bottom button */}
      {!isNearBottom && groupedEntries.length > 0 && (
        <button
          type="button"
          className="scroll-bottom-fab"
          onClick={scrollToBottom}
          aria-label="Jump to latest message"
        >
          <ArrowDown size={17} />
        </button>
      )}

      {/* Floating Mobile Power Composer */}
      <div className="composer-wrap">
        <div className="composer-card">
          {slashMatches.length > 0 && (
            <div className="composer-popover" role="listbox" aria-label="Slash commands">
              {slashMatches.map((item, idx) => (
                <button
                  key={item.cmd}
                  type="button"
                  className={`composer-popover-row ${idx === pickerIndex ? "active" : ""}`}
                  onClick={() => runSlashCommand(item)}
                >
                  <span className="mono popover-cmd">{item.cmd}</span>
                  <span className="popover-desc truncate">{item.desc}</span>
                </button>
              ))}
            </div>
          )}

          {mentionMatches.length > 0 && (
            <div className="composer-popover" role="listbox" aria-label="Mention file">
              {mentionMatches.map((file, idx) => (
                <button
                  key={file.path}
                  type="button"
                  className={`composer-popover-row ${idx === pickerIndex ? "active" : ""}`}
                  onClick={() => insertFileMention(file.path)}
                >
                  <FileCode2 size={13} className="muted-icon" />
                  <span className="mono truncate">{file.path}</span>
                </button>
              ))}
            </div>
          )}

          {session && contextSource && contextChoice !== "dismissed" && (
            <div className="context-offer">
              <ArrowRightLeft size={14} />
              <button
                type="button"
                className="context-offer-text"
                onClick={() => setSheet({ kind: "context" })}
                disabled={contextSources.length < 2}
                title="Choose another session"
              >
                <span>
                  {contextChoice === "added"
                    ? `Context from “${contextSource.title}” will be sent along`
                    : `Bring context from “${contextSource.title}”?`}
                </span>
                {contextSources.length > 1 && <ChevronDown size={13} />}
              </button>
              {contextChoice === "offered" && (
                <button
                  type="button"
                  className="btn-sm btn-secondary"
                  onClick={() => setContextChoice("added")}
                >
                  Add
                </button>
              )}
              <button
                type="button"
                className="icon-btn"
                onClick={() => setContextChoice(contextChoice === "added" ? "offered" : "dismissed")}
                aria-label={contextChoice === "added" ? "Remove context" : "Dismiss"}
              >
                <X size={14} />
              </button>
            </div>
          )}

          {attachments.length > 0 && (
            <div className="attachment-strip horizontal-scroll">
              {attachments.map((att) => (
                <div key={att.id} className="attachment-chip">
                  <img src={att.previewUrl} alt={att.file_name} className="attachment-thumb" />
                  <button
                    type="button"
                    className="attachment-remove"
                    onClick={() => removeAttachment(att.id)}
                    aria-label="Remove attachment"
                  >
                    <X size={11} />
                  </button>
                </div>
              ))}
            </div>
          )}

          <input
            ref={fileInputRef}
            type="file"
            accept="image/*"
            multiple
            className="hidden"
            onChange={(e) => {
              if (e.target.files) void handleUploadFiles(e.target.files);
            }}
          />

          <textarea
            ref={textareaRef}
            className="composer-input"
            placeholder={
              isWorking
                ? "Thinking…"
                : !session
                ? `Message ${shortQuickName(quickAgent)}… (@ file, / cmd)`
                : "Reply… (@ file, / cmd)"
            }
            rows={1}
            value={composerDraft}
            onChange={(e) => {
              setPickerDismissed(false);
              onComposerDraftChange(e.target.value);
            }}
            onPaste={(e) => {
              const items = e.clipboardData?.files;
              if (items && items.length > 0) {
                const hasImg = Array.from(items).some((f) => f.type.startsWith("image/"));
                if (hasImg) {
                  e.preventDefault();
                  void handleUploadFiles(items);
                }
              }
            }}
            onKeyDown={(e) => {
              if (slashMatches.length > 0) {
                if (e.key === "ArrowDown") {
                  e.preventDefault();
                  setPickerIndex((i) => Math.min(i + 1, slashMatches.length - 1));
                  return;
                }
                if (e.key === "ArrowUp") {
                  e.preventDefault();
                  setPickerIndex((i) => Math.max(i - 1, 0));
                  return;
                }
                if (e.key === "Escape") {
                  e.preventDefault();
                  setPickerDismissed(true);
                  return;
                }
                if ((e.key === "Enter" && !e.shiftKey) || e.key === "Tab") {
                  e.preventDefault();
                  runSlashCommand(slashMatches[pickerIndex] || slashMatches[0]);
                  return;
                }
              }
              if (mentionMatches.length > 0) {
                if (e.key === "ArrowDown") {
                  e.preventDefault();
                  setPickerIndex((i) => Math.min(i + 1, mentionMatches.length - 1));
                  return;
                }
                if (e.key === "ArrowUp") {
                  e.preventDefault();
                  setPickerIndex((i) => Math.max(i - 1, 0));
                  return;
                }
                if (e.key === "Escape") {
                  e.preventDefault();
                  setPickerDismissed(true);
                  return;
                }
                if ((e.key === "Enter" && !e.shiftKey) || e.key === "Tab") {
                  e.preventDefault();
                  insertFileMention((mentionMatches[pickerIndex] || mentionMatches[0]).path);
                  return;
                }
              }
              if (e.key === "Enter" && !e.shiftKey) {
                e.preventDefault();
                void submitText(composerDraft);
              }
            }}
          />

          <div className="composer-bar">
            <div className="composer-left">
              <button
                type="button"
                className="composer-plus-btn"
                onClick={() => setSheet({ kind: "actions" })}
                title="Actions"
                aria-label="Open quick actions"
              >
                <Plus size={18} />
              </button>

              <button
                type="button"
                className="composer-plus-btn"
                onClick={() => fileInputRef.current?.click()}
                disabled={uploadingImage}
                title="Attach image"
                aria-label="Attach image"
              >
                {uploadingImage ? <Loader2 size={15} className="spin" /> : <ImagePlus size={16} />}
              </button>

              {voiceSupported && (
                <button
                  type="button"
                  className={`composer-plus-btn ${voiceListening ? "active" : ""}`}
                  onClick={handleStartVoice}
                  title="Voice dictation"
                  aria-label="Voice dictation"
                >
                  <Mic size={16} />
                </button>
              )}

              <div className="composer-pills horizontal-scroll">
                {!session && (
                  <button
                    type="button"
                    className="composer-pill"
                    onClick={() => setSheet({ kind: "quick_agent" })}
                  >
                    <span className={`readiness-dot ${selectedQuickInfo.ready ? "ready" : ""}`} />
                    <span>{shortQuickName(quickAgent)}</span>
                    <ChevronDown size={13} />
                  </button>
                )}

                {session && isClaude && (
                  <>
                    <button
                      type="button"
                      className="composer-pill"
                      onClick={() => setSheet({ kind: "claude_model" })}
                    >
                      <span>{claudeModelLabel}</span>
                      <ChevronDown size={13} />
                    </button>
                    <button
                      type="button"
                      className="composer-pill"
                      onClick={() => setSheet({ kind: "claude_mode" })}
                    >
                      <span>{claudeModeLabel}</span>
                      <ChevronDown size={13} />
                    </button>
                  </>
                )}

                {session && isCodex && (
                  <>
                    <button
                      type="button"
                      className="composer-pill"
                      onClick={() => {
                        setCustomModelDraft(session.model || "");
                        setSheet({ kind: "codex_model" });
                      }}
                    >
                      <span>{shortPillLabel(session.model || "Default model", 16)}</span>
                      <ChevronDown size={13} />
                    </button>
                    <button
                      type="button"
                      className="composer-pill"
                      onClick={() => setSheet({ kind: "codex_mode" })}
                    >
                      <span>{codexSandboxLabel}</span>
                      <ChevronDown size={13} />
                    </button>
                  </>
                )}

                {session && isAcp && (
                  <>
                    {acpLoading ? (
                      <span className="composer-pill muted">
                        <Loader2 size={12} className="spin" /> Loading…
                      </span>
                    ) : acpInfo && acpInfo.config_options.length > 0 ? (
                      acpInfo.config_options.slice(0, 2).map((opt) => {
                        const curChoice = opt.options.find((o) => o.value === opt.current_value);
                        return (
                          <button
                            key={opt.id}
                            type="button"
                            className="composer-pill"
                            onClick={() => setSheet({ kind: "acp_option", configId: opt.id })}
                          >
                            <span>{shortPillLabel(curChoice?.name || opt.current_value || opt.name, 16)}</span>
                            <ChevronDown size={13} />
                          </button>
                        );
                      })
                    ) : (
                      <button
                        type="button"
                        className="composer-pill"
                        onClick={onRefreshAcpOptions}
                      >
                        <RefreshCw size={12} />
                        <span>{acpInfo ? shortPillLabel(acpInfo.agent_name, 14) : "Options"}</span>
                      </button>
                    )}
                  </>
                )}

                {session && isDirect && (
                  <button
                    type="button"
                    className="composer-pill"
                    onClick={() => {
                      setDirectProviderDraft(session.provider || "anthropic");
                      setCustomModelDraft(session.model || "");
                      setSheet({ kind: "direct_model" });
                    }}
                  >
                    <span>
                      {shortPillLabel(
                        session.model ? `${directProviderLabel} · ${session.model}` : directProviderLabel,
                        20
                      )}
                    </span>
                    <ChevronDown size={13} />
                  </button>
                )}
              </div>
            </div>

            {isWorking ? (
              <button
                type="button"
                className="btn-stop-circle"
                onClick={onCancelTurn}
                aria-label="Stop response"
              >
                <Square size={14} fill="currentColor" />
              </button>
            ) : (
              <button
                type="button"
                className="btn-send-circle"
                onClick={() => void submitText(composerDraft)}
                disabled={(!composerDraft.trim() && attachments.length === 0) || startingQuick}
                aria-label="Send message"
              >
                {startingQuick ? <Loader2 size={16} className="spin" /> : <ArrowUp size={18} />}
              </button>
            )}
          </div>
        </div>
      </div>

      {/* Bottom Sheets */}
      <BottomSheet
        open={sheet?.kind === "context"}
        title="Bring context from"
        onClose={() => setSheet(null)}
      >
        {contextSources.map((s) => (
          <SheetOptionRow
            key={s.id}
            label={s.title}
            description={agentLabel(s.agent_kind)}
            badge={s.status === "error" ? "Last turn failed" : undefined}
            badgeTone="muted"
            selected={s.id === contextSource?.id}
            onClick={() => {
              setPickedContextId(s.id);
              setContextChoice("added");
              setSheet(null);
            }}
          />
        ))}
      </BottomSheet>

      <BottomSheet
        open={sheet?.kind === "actions"}
        title="Actions"
        subtitle={session ? `${agentLabel(session.agent_kind)} · ${session.title}` : "Workspace tools"}
        onClose={() => setSheet(null)}
      >
        <SheetOptionRow
          icon={<ImagePlus size={18} />}
          label="Attach image or screenshot"
          description="Send visual context to the agent"
          onClick={() => {
            setSheet(null);
            fileInputRef.current?.click();
          }}
        />
        {onOpenPreview && (
          <SheetOptionRow
            icon={<Globe size={18} />}
            label="Live Preview"
            description="Open local server preview & Design Mode"
            onClick={() => {
              setSheet(null);
              onOpenPreview();
            }}
          />
        )}
        <SheetOptionRow
          icon={<Terminal size={18} />}
          label="Open Terminal TUI"
          description="Interactive shell or native CLI interface"
          onClick={() => {
            setSheet(null);
            if (isClaude) onLaunchClaudeTui();
            else if (isAgy) onLaunchAgyTui();
            else if (isCodex) onLaunchCodexTui();
            else onSwitchTerminal();
          }}
        />
        {session && (
          <>
            <SheetOptionRow
              icon={<ArrowRightLeft size={18} />}
              label="Handoff to another agent"
              description="Transfer context, decisions, and diff"
              onClick={() => {
                setSheet(null);
                onOpenHandoff();
              }}
            />
            <SheetOptionRow
              icon={<GitFork size={18} />}
              label="Spawn worker"
              description="Run a linked child session in parallel"
              onClick={() => {
                setSheet(null);
                onOpenSpawn();
              }}
            />
          </>
        )}
        <SheetOptionRow
          icon={<FolderGit2 size={18} />}
          label="Changes & Files"
          description="Inspect git diff, files, and board notes"
          onClick={() => {
            setSheet(null);
            onOpenInspector();
          }}
        />
        <SheetOptionRow
          icon={<Plus size={18} />}
          label="New session options"
          description="Pick custom worktree, runtime, or command"
          onClick={() => {
            setSheet(null);
            onOpenAdvancedNewSession();
          }}
        />
        <SheetOptionRow
          icon={<SlidersHorizontal size={18} />}
          label="Engines & Settings"
          description="Manage CLI agents, API keys, and theme"
          onClick={() => {
            setSheet(null);
            onOpenClaudeSettings();
          }}
        />
      </BottomSheet>

      <BottomSheet
        open={sheet?.kind === "project"}
        title="Workspace"
        subtitle="Switch active project folder"
        onClose={() => setSheet(null)}
      >
        {projects.map((p) => (
          <SheetOptionRow
            key={p.id}
            icon={<FolderGit2 size={18} />}
            label={p.name}
            description={p.root_path}
            selected={p.id === activeProject?.id}
            onClick={() => {
              onSelectProject(p.id);
              setSheet(null);
            }}
          />
        ))}
        <SheetOptionRow
          icon={<Plus size={18} />}
          label="Open another project"
          description="Add or create a local workspace"
          onClick={() => {
            setSheet(null);
            onNewProject();
          }}
        />
      </BottomSheet>

      <BottomSheet
        open={sheet?.kind === "quick_agent"}
        title="Choose Agent"
        subtitle="Your first message starts a session immediately"
        onClose={() => setSheet(null)}
      >
        {quickAgentItems.map((item) => (
          <SheetOptionRow
            key={item.kind}
            label={item.label}
            description={item.desc}
            badge={item.ready ? "Ready" : "Setup"}
            badgeTone={item.ready ? "ok" : "muted"}
            selected={quickAgent === item.kind}
            onClick={() => {
              onSelectQuickAgent(item.kind);
              setSheet(null);
            }}
          />
        ))}
        <SheetOptionRow
          icon={<SlidersHorizontal size={17} />}
          label="Manage engines"
          description="Install or update all 5 native CLIs"
          onClick={() => {
            setSheet(null);
            onOpenClaudeSettings();
          }}
        />
      </BottomSheet>

      <BottomSheet
        open={sheet?.kind === "claude_model"}
        title="Claude Model"
        onClose={() => setSheet(null)}
      >
        {offlinePickerModels ? (
          <>
            <SheetSectionLabel>Offline (GGUF lokal)</SheetSectionLabel>
            {offlinePickerModels.length === 0 && (
              <SheetOptionRow label="Belum ada model GGUF terdownload" description="Download di Settings -> Models -> Offline (GGUF)" onClick={() => setSheet(null)} />
            )}
            {offlinePickerModels.map((m) => (
              <SheetOptionRow
                key={m.name}
                label={m.name}
                description={`${(m.size / 1073741824).toFixed(2)} GB · konteks ${offlineStatus?.context_running ?? offlineStatus?.context_size ?? "-"}${m.name === offlineStatus?.preset_model ? " · terpilih" : ""}`}
                selected={m.name === offlineStatus?.preset_model}
                onClick={() => {
                  onUpdateClaudeConfig({ model: m.name });
                  setSheet(null);
                }}
              />
            ))}
          </>
        ) : (
          CLAUDE_MODELS.map((m) => (
            <SheetOptionRow
              key={m.id || "__default__"}
              label={m.label}
              description={m.desc}
              selected={(session?.model || "") === m.id}
              onClick={() => {
                onUpdateClaudeConfig({ model: m.id });
                setSheet(null);
              }}
            />
          ))
        )}
      </BottomSheet>

      <BottomSheet
        open={sheet?.kind === "claude_mode"}
        title="Permission Mode"
        onClose={() => setSheet(null)}
      >
        {CLAUDE_MODES.map((m) => (
          <SheetOptionRow
            key={m.id}
            label={m.label}
            description={m.desc}
            selected={claudeMode === m.id}
            onClick={() => {
              onUpdateClaudeConfig({ claude_mode: m.id });
              setSheet(null);
            }}
          />
        ))}
      </BottomSheet>

      <BottomSheet
        open={sheet?.kind === "codex_model"}
        title="Codex Model"
        onClose={() => setSheet(null)}
      >
        {offlinePickerModels ? (
          <>
            <SheetSectionLabel>Offline (GGUF lokal)</SheetSectionLabel>
            {offlinePickerModels.length === 0 && (
              <SheetOptionRow label="Belum ada model GGUF terdownload" description="Download di Settings -> Models -> Offline (GGUF)" onClick={() => setSheet(null)} />
            )}
            {offlinePickerModels.map((m) => (
              <SheetOptionRow
                key={m.name}
                label={m.name}
                description={`${(m.size / 1073741824).toFixed(2)} GB · konteks ${offlineStatus?.context_running ?? offlineStatus?.context_size ?? "-"}${m.name === offlineStatus?.preset_model ? " · terpilih" : ""}`}
                selected={m.name === offlineStatus?.preset_model}
                onClick={() => {
                  onUpdateCodexConfig({ model: m.name });
                  setSheet(null);
                }}
              />
            ))}
          </>
        ) : (
          <>
        <div className="sheet-input-row">
          <input
            className="sheet-input mono"
            value={customModelDraft}
            placeholder="Custom model ID…"
            onChange={(e) => setCustomModelDraft(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                onUpdateCodexConfig({ model: customModelDraft.trim() });
                setSheet(null);
              }
            }}
          />
          <button
            type="button"
            className="btn-primary btn-sm"
            onClick={() => {
              onUpdateCodexConfig({ model: customModelDraft.trim() });
              setSheet(null);
            }}
          >
            Apply
          </button>
        </div>
        <SheetOptionRow
          label="Default"
          description="Use Codex CLI default model"
          selected={!session?.model}
          onClick={() => {
            onUpdateCodexConfig({ model: "" });
            setSheet(null);
          }}
        />
        {CODEX_MODEL_PRESETS.map((m) => (
          <SheetOptionRow
            key={m}
            label={m}
            selected={session?.model === m}
            onClick={() => {
              onUpdateCodexConfig({ model: m });
              setSheet(null);
            }}
          />
        ))}
          </>
        )}
      </BottomSheet>

      <BottomSheet
        open={sheet?.kind === "codex_mode"}
        title="Codex Sandbox & Effort"
        onClose={() => setSheet(null)}
      >
        <SheetSectionLabel>Sandbox</SheetSectionLabel>
        {CODEX_SANDBOXES.map((s) => (
          <SheetOptionRow
            key={s.id}
            label={s.label}
            description={s.desc}
            selected={codexSandbox === s.id}
            onClick={() => {
              onUpdateCodexConfig({ codex_sandbox: s.id });
            }}
          />
        ))}
        <SheetSectionLabel>Reasoning Effort</SheetSectionLabel>
        <div className="sheet-chip-row">
          {CODEX_EFFORTS.map((ef) => (
            <button
              key={ef.id || "__default__"}
              type="button"
              className={`sheet-pill-choice ${codexEffort === ef.id ? "active" : ""}`}
              onClick={() => {
                onUpdateCodexConfig({ codex_effort: ef.id });
                setSheet(null);
              }}
            >
              {ef.label}
            </button>
          ))}
        </div>
      </BottomSheet>

      <BottomSheet
        open={sheet?.kind === "acp_option" && !!activeAcpOpt}
        title={activeAcpOpt?.name || "Options"}
        subtitle={acpInfo?.agent_name}
        onClose={() => setSheet(null)}
      >
        {activeAcpOpt &&
          groupChoices(activeAcpOpt.options).map((g) => (
            <React.Fragment key={g.group || "__ungrouped__"}>
              {g.group && <SheetSectionLabel>{g.group}</SheetSectionLabel>}
              {g.items.map((choice) => (
                <SheetOptionRow
                  key={choice.value}
                  label={choice.name}
                  selected={activeAcpOpt.current_value === choice.value}
                  onClick={() => {
                    onSelectAcpOption(activeAcpOpt.id, choice.value);
                    setSheet(null);
                  }}
                />
              ))}
            </React.Fragment>
          ))}
        <SheetOptionRow
          icon={<RefreshCw size={16} />}
          label="Refresh options"
          onClick={() => {
            onRefreshAcpOptions();
            setSheet(null);
          }}
        />
      </BottomSheet>

      <BottomSheet
        open={sheet?.kind === "direct_model"}
        title="Provider & Model"
        onClose={() => setSheet(null)}
      >
        {offlinePickerModels ? (
          <>
            <SheetSectionLabel>Offline (GGUF lokal)</SheetSectionLabel>
            {offlinePickerModels.length === 0 && (
              <SheetOptionRow label="Belum ada model GGUF terdownload" description="Download di Settings -> Models -> Offline (GGUF)" onClick={() => setSheet(null)} />
            )}
            {offlinePickerModels.map((m) => (
              <SheetOptionRow
                key={m.name}
                label={m.name}
                description={`${(m.size / 1073741824).toFixed(2)} GB · konteks ${offlineStatus?.context_running ?? offlineStatus?.context_size ?? "-"}${m.name === offlineStatus?.preset_model ? " · terpilih" : ""}`}
                selected={m.name === offlineStatus?.preset_model}
                onClick={() => {
                  setCustomModelDraft(m.name);
                  onUpdateDirectModel("9router", m.name);
                  setSheet(null);
                }}
              />
            ))}
          </>
        ) : (
          <>
        <SheetSectionLabel>Provider</SheetSectionLabel>
        <div className="sheet-chip-row">
          {DIRECT_PROVIDERS.map((p) => (
            <button
              key={p.id}
              type="button"
              className={`sheet-pill-choice ${directProviderDraft === p.id ? "active" : ""}`}
              onClick={() => {
                setDirectProviderDraft(p.id);
                onUpdateDirectModel(p.id, customModelDraft.trim());
              }}
            >
              {p.label}
            </button>
          ))}
        </div>
        <SheetSectionLabel>Model</SheetSectionLabel>
        <div className="sheet-input-row">
          <input
            className="sheet-input mono"
            value={customModelDraft}
            placeholder="Default model"
            onChange={(e) => setCustomModelDraft(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                onUpdateDirectModel(directProviderDraft, customModelDraft.trim());
                setSheet(null);
              }
            }}
          />
          <button
            type="button"
            className="btn-primary btn-sm"
            onClick={() => {
              onUpdateDirectModel(directProviderDraft, customModelDraft.trim());
              setSheet(null);
            }}
          >
            Apply
          </button>
        </div>
        {modelSuggestions.map((m) => (
          <SheetOptionRow
            key={m}
            label={m}
            selected={session?.model === m && (session?.provider || "") === directProviderDraft}
            onClick={() => {
              setCustomModelDraft(m);
              onUpdateDirectModel(directProviderDraft, m);
              setSheet(null);
            }}
          />
        ))}
          </>
        )}
      </BottomSheet>
    </div>
  );
};
