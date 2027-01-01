import React, { Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowRightLeft,
  Check,
  Columns2,
  FolderGit2,
  GitFork,
  Globe,
  MoreHorizontal,
  PanelLeft,
  PanelRight,
  Pencil,
  Plus,
  Search,
  SquarePen,
  TerminalSquare,
  Trash2,
  X,
} from "lucide-react";
import {
  AcpSessionInfo,
  AgentKind,
  agentLabel,
  api,
  ApprovalItem,
  BridgeConfig,
  CanonicalEvent,
  DaemonInfo,
  FileEntry,
  getHostToken,
  GithubIssue,
  openHostBrowser,
  OtaCheckResult,
  OtaProgressEvent,
  OtaStatus,
  Project,
  reloadHostWebApp,
  ResolvedTheme,
  Session,
  syncHostTheme,
  Team,
  ThemePreference,
  Worktree,
  WsMessage,
  wsUrl,
} from "./api/client";
import {
  defaultConfigForKind,
  engineSpecForKind,
  isAcpAgentKind,
  isEngineReady,
  NATIVE_ENGINE_SPECS,
} from "./api/engines";
import { Sidebar } from "./components/Sidebar";
import { ChatPane } from "./components/ChatPane";
import { HandoffModal } from "./components/HandoffModal";
import { NewSessionModal } from "./components/NewSessionModal";
import type { SettingsTab } from "./components/SettingsModal";
import { BottomSheet, SheetOptionRow } from "./components/BottomSheet";


const OTA_RECHECK_MS = 60 * 60 * 1000;

// Never show an update prompt for a version that is not strictly newer
// than the installed app (stale cached manifest/state after an update).
function semverGreater(a?: string | null, b?: string | null): boolean {
  if (!a || !b) return false;
  const pa = a.replace(/^v/i, "").split(".").map((n) => parseInt(n, 10) || 0);
  const pb = b.replace(/^v/i, "").split(".").map((n) => parseInt(n, 10) || 0);
  for (let i = 0; i < 3; i++) {
    if ((pa[i] || 0) !== (pb[i] || 0)) return (pa[i] || 0) > (pb[i] || 0);
  }
  return false;
}

function otaPromptIsNewer(
  check: { web_update_available: boolean; app_update_available: boolean; manifest: { web?: { version: string } | null; app?: { version: string } | null } } | null,
  installedVersion?: string | null
): boolean {
  if (!check || !installedVersion) return false;
  return (
    (check.web_update_available && semverGreater(check.manifest.web?.version, installedVersion)) ||
    (check.app_update_available && semverGreater(check.manifest.app?.version, installedVersion))
  );
}

const TerminalPane = React.lazy(() =>
  import("./components/TerminalPane").then((m) => ({ default: m.TerminalPane }))
);
const SettingsModal = React.lazy(() =>
  import("./components/SettingsModal").then((m) => ({ default: m.SettingsModal }))
);
const DiffFilesPane = React.lazy(() =>
  import("./components/DiffFilesPane").then((m) => ({ default: m.DiffFilesPane }))
);
const PreviewPane = React.lazy(() =>
  import("./components/PreviewPane").then((m) => ({ default: m.PreviewPane }))
);
const CommandPalette = React.lazy(() =>
  import("./components/CommandPalette").then((m) => ({ default: m.CommandPalette }))
);

interface StreamBuffer {
  text: string;
  thinking: string;
}

function slugifyName(name: string): string {
  const s = name
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "");
  return s || "my-project";
}

function readInitialThemePref(): ThemePreference {
  try {
    const raw = localStorage.getItem("saisoe_theme");
    if (raw === "light" || raw === "dark" || raw === "system") return raw;
  } catch {
    // ignore storage errors
  }
  return "dark";
}

function getSystemTheme(): ResolvedTheme {
  if (typeof window !== "undefined" && window.matchMedia?.("(prefers-color-scheme: light)").matches) {
    return "light";
  }
  return "dark";
}

function dedupeSessions(list: Session[]): Session[] {
  const seen = new Map<string, Session>();
  const order: string[] = [];
  for (const s of list) {
    const prev = seen.get(s.id);
    if (!prev) {
      order.push(s.id);
      seen.set(s.id, s);
    } else {
      const winner = s.updated_at >= prev.updated_at ? s : prev;
      seen.set(s.id, {
        ...winner,
        pty_id: winner.pty_id ?? prev.pty_id ?? s.pty_id ?? null,
      });
    }
  }
  return order.map((id) => seen.get(id)!);
}

function upsertSession(prev: Session[], incoming: Session): Session[] {
  const list = dedupeSessions(prev);
  const idx = list.findIndex((s) => s.id === incoming.id);
  if (idx >= 0) {
    const cur = list[idx];
    const winner = incoming.updated_at >= cur.updated_at ? incoming : cur;
    const merged: Session = {
      ...winner,
      pty_id: winner.pty_id ?? cur.pty_id ?? incoming.pty_id ?? null,
    };
    const next = [...list];
    next[idx] = merged;
    return next;
  }
  return [incoming, ...list];
}

function deriveQuickTitle(prompt: string, kind: AgentKind): string {
  const firstLine = prompt.split("\n").map((l) => l.trim()).find(Boolean) || "";
  if (!firstLine) return agentLabel(kind);
  return firstLine.length > 40 ? `${firstLine.slice(0, 39)}…` : firstLine;
}

function quickConfigFor(kind: AgentKind): { provider: string; command?: string } {
  const cfg = defaultConfigForKind(kind);
  return { provider: cfg.provider, command: cfg.command || undefined };
}

export const App: React.FC = () => {
  const [daemonInfo, setDaemonInfo] = useState<DaemonInfo | null>(null);
  const [projects, setProjects] = useState<Project[]>([]);
  const [activeProjectId, setActiveProjectId] = useState<string | null>(null);
  const [worktrees, setWorktrees] = useState<Worktree[]>([]);
  const [sessions, setSessions] = useState<Session[]>([]);
  const [teams, setTeams] = useState<Team[]>([]);
  const [activeSessionId, setActiveSessionId] = useState<string | null>(null);
  const [events, setEvents] = useState<CanonicalEvent[]>([]);
  const [streamBuffers, setStreamBuffers] = useState<Record<string, StreamBuffer>>({});
  const [approvals, setApprovals] = useState<ApprovalItem[]>([]);
  const [bridges, setBridges] = useState<BridgeConfig[]>([]);

  const [quickAgent, setQuickAgent] = useState<AgentKind>("claude_bridge");
  const quickAgentTouchedRef = useRef(false);

  const [themePref, setThemePref] = useState<ThemePreference>(readInitialThemePref);
  const [systemTheme, setSystemTheme] = useState<ResolvedTheme>(getSystemTheme);
  const resolvedTheme: ResolvedTheme = themePref === "system" ? systemTheme : themePref;

  const [claudeMode, setClaudeMode] = useState("acceptEdits");
  const [codexSandbox, setCodexSandbox] = useState("workspace-write");
  const [codexEffort, setCodexEffort] = useState("");
  const [acpInfo, setAcpInfo] = useState<AcpSessionInfo | null>(null);
  const [acpLoading, setAcpLoading] = useState(false);
  const [acpError, setAcpError] = useState<string | null>(null);

  const [isCompact, setIsCompact] = useState(() =>
    typeof window !== "undefined" ? window.innerWidth < 960 : false
  );
  const [isNarrowInspector, setIsNarrowInspector] = useState(() =>
    typeof window !== "undefined" ? window.innerWidth < 1200 : false
  );
  const [centerMode, setCenterMode] = useState<"chat" | "terminal" | "preview">("chat");
  const [terminalMounted, setTerminalMounted] = useState(false);
  const [previewMounted, setPreviewMounted] = useState(false);
  const [splitMode, setSplitMode] = useState(false);
  const [splitRightPane, setSplitRightPane] = useState<"terminal" | "preview">("terminal");
  const [showPalette, setShowPalette] = useState(false);
  const [worktreeFiles, setWorktreeFiles] = useState<FileEntry[]>([]);
  const [paletteOpenFile, setPaletteOpenFile] = useState<{ path: string; nonce: number } | null>(null);
  const [inspectorRequestedTab, setInspectorRequestedTab] = useState<{
    tab: "diff" | "files" | "board" | "issues";
    nonce: number;
  } | null>(null);
  const [attachingTui, setAttachingTui] = useState(false);
  const [tuiError, setTuiError] = useState<{ sessionId: string; message: string } | null>(null);
  const [showSidebar, setShowSidebar] = useState(() =>
    typeof window !== "undefined" ? window.innerWidth >= 960 : true
  );
  const [showInspector, setShowInspector] = useState(() =>
    typeof window !== "undefined" ? window.innerWidth >= 1280 : false
  );
  const [inspectorMounted, setInspectorMounted] = useState(() =>
    typeof window !== "undefined" ? window.innerWidth >= 1280 : false
  );
  const [changedFilesCount, setChangedFilesCount] = useState(0);
  const [diffRefreshTick, setDiffRefreshTick] = useState(0);
  const [composerDraft, setComposerDraft] = useState("");
  const [boardTick, setBoardTick] = useState(0);
  const [pkgLogs, setPkgLogs] = useState<string[]>([]);
  const [pkgDoneTick, setPkgDoneTick] = useState(0);

  const [editingTitle, setEditingTitle] = useState(false);
  const [titleDraft, setTitleDraft] = useState("");
  const [sessionMenuOpen, setSessionMenuOpen] = useState(false);

  const [showNewProject, setShowNewProject] = useState(false);
  const [newProjName, setNewProjName] = useState("");
  const [newProjPath, setNewProjPath] = useState("");
  const [newProjErr, setNewProjErr] = useState("");
  const [pathEditedManually, setPathEditedManually] = useState(false);
  const [newProjInitGit, setNewProjInitGit] = useState(true);

  const [showNewSession, setShowNewSession] = useState(false);
  const [modalMode, setModalMode] = useState<"spawn" | "handoff" | null>(null);
  const [showSettings, setShowSettings] = useState(false);
  const [settingsInitialTab, setSettingsInitialTab] = useState<SettingsTab>("engines");
  const [toast, setToast] = useState<string | null>(null);
  const [otaStatus, setOtaStatus] = useState<OtaStatus | null>(null);
  const [otaCheck, setOtaCheck] = useState<OtaCheckResult | null>(null);
  const [otaProgress, setOtaProgress] = useState<OtaProgressEvent | null>(null);
  const [otaBannerDismissed, setOtaBannerDismissed] = useState(false);
  const [otaApplyingWeb, setOtaApplyingWeb] = useState(false);
  const lastOtaCheckRef = useRef(0);

  const chatOverlayCloserRef = useRef<(() => boolean) | null>(null);
  const termOverlayCloserRef = useRef<(() => boolean) | null>(null);
  const swipeStartRef = useRef<{ x: number; y: number; ignored: boolean } | null>(null);
  const activeProjectIdRef = useRef<string | null>(null);
  const activeSessionIdRef = useRef<string | null>(null);
  const lastEventSeqRef = useRef<number>(0);
  const loadWorkspaceRef = useRef<(projectId: string | null) => Promise<void> | void>(() => {});
  const pendingDeltasRef = useRef<Record<string, StreamBuffer>>({});
  const deltaRafRef = useRef<number | null>(null);

  const registerChatOverlayCloser = useCallback((fn: (() => boolean) | null) => {
    chatOverlayCloserRef.current = fn;
  }, []);

  const registerTermOverlayCloser = useCallback((fn: (() => boolean) | null) => {
    termOverlayCloserRef.current = fn;
  }, []);

  // Track breakpoints cleanly.
  useEffect(() => {
    const onResize = () => {
      const compact = window.innerWidth < 960;
      const narrow = window.innerWidth < 1200;
      setIsCompact(compact);
      setIsNarrowInspector(narrow);
    };
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);

  // Track visualViewport height so Android soft keyboard resizes the shell cleanly.
  useEffect(() => {
    const vv = window.visualViewport;
    const apply = () => {
      const h = vv ? Math.round(vv.height) : window.innerHeight;
      document.documentElement.style.setProperty("--app-height", `${h}px`);
    };
    apply();
    if (vv) {
      vv.addEventListener("resize", apply);
      vv.addEventListener("scroll", apply);
    }
    window.addEventListener("resize", apply);
    return () => {
      if (vv) {
        vv.removeEventListener("resize", apply);
        vv.removeEventListener("scroll", apply);
      }
      window.removeEventListener("resize", apply);
    };
  }, []);

  // Track OS theme when set to "system"
  useEffect(() => {
    const mq = window.matchMedia?.("(prefers-color-scheme: light)");
    if (!mq) return;
    const onChange = (e: MediaQueryListEvent) => setSystemTheme(e.matches ? "light" : "dark");
    mq.addEventListener("change", onChange);
    return () => mq.removeEventListener("change", onChange);
  }, []);

  // Persist preference, apply data-theme, update theme-color meta, and sync Android chrome
  useEffect(() => {
    try {
      localStorage.setItem("saisoe_theme", themePref);
    } catch {
      // ignore storage errors
    }
    document.documentElement.dataset.theme = resolvedTheme;
    const meta = document.querySelector('meta[name="theme-color"]');
    if (meta) {
      meta.setAttribute("content", resolvedTheme === "light" ? "#FFFFFF" : "#111112");
    }
    syncHostTheme(resolvedTheme);
  }, [themePref, resolvedTheme]);

  // Auto-select first installed engine for quick chat until user explicitly chooses one.
  useEffect(() => {
    if (!daemonInfo || quickAgentTouchedRef.current) return;
    const ready = NATIVE_ENGINE_SPECS.find((spec) =>
      isEngineReady(spec.kind, daemonInfo, daemonInfo.engines)
    );
    setQuickAgent(ready?.kind || "direct_llm");
  }, [daemonInfo]);

  // Lazily mount the inspector pane on first open.
  useEffect(() => {
    if (showInspector) setInspectorMounted(true);
  }, [showInspector]);

  // Global Cmd/Ctrl+K shortcut for Command Palette.
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setShowPalette((v) => !v);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  // Native Android back button handler (strict top-down dismissal).
  useEffect(() => {
    window.__saisoeHandleBack = () => {
      if (showPalette) {
        setShowPalette(false);
        return true;
      }
      if (sessionMenuOpen) {
        setSessionMenuOpen(false);
        return true;
      }
      if (chatOverlayCloserRef.current?.()) return true;
      if (termOverlayCloserRef.current?.()) return true;
      if (showSettings) {
        setShowSettings(false);
        return true;
      }
      if (showNewSession) {
        setShowNewSession(false);
        return true;
      }
      if (modalMode) {
        setModalMode(null);
        return true;
      }
      if (showNewProject) {
        setShowNewProject(false);
        return true;
      }
      if (showInspector && isNarrowInspector) {
        setShowInspector(false);
        return true;
      }
      if (showSidebar && isCompact) {
        setShowSidebar(false);
        return true;
      }
      if (centerMode === "terminal" || centerMode === "preview") {
        setCenterMode("chat");
        return true;
      }
      return false;
    };
    return () => {
      delete window.__saisoeHandleBack;
    };
  }, [
    showPalette,
    sessionMenuOpen,
    showSettings,
    showNewSession,
    modalMode,
    showNewProject,
    showInspector,
    isNarrowInspector,
    showSidebar,
    isCompact,
    centerMode,
  ]);

  const handleToggleTheme = useCallback(() => {
    setThemePref(resolvedTheme === "dark" ? "light" : "dark");
  }, [resolvedTheme]);

  const notify = useCallback((msg: string) => {
    setToast(msg);
    window.setTimeout(() => setToast((cur) => (cur === msg ? null : cur)), 3000);
  }, []);

  const defaultProjectBase =
    daemonInfo?.default_project_base || "/data/data/id.volvasight.saisoecode/files/usr/home";

  const openNewProjectModal = () => {
    setPathEditedManually(false);
    setNewProjName("");
    setNewProjPath(`${defaultProjectBase}/my-project`);
    setNewProjErr("");
    setShowNewProject(true);
    if (isCompact) setShowSidebar(false);
  };

  const openSettings = (tab: SettingsTab = "engines") => {
    setSettingsInitialTab(tab);
    setShowSettings(true);
    if (isCompact) setShowSidebar(false);
  };

  const loadWorkspace = useCallback(
    async (preferredProjId?: string | null) => {
      try {
        const [info, projs, aps, brs] = await Promise.all([
          api.getInfo(),
          api.listProjects(),
          api.listApprovals(true),
          api.listBridges(),
        ]);
        setDaemonInfo(info);
        setProjects(projs);
        setApprovals(aps);
        setBridges(brs);

        const pid =
          preferredProjId && projs.some((p) => p.id === preferredProjId)
            ? preferredProjId
            : projs[0]?.id || null;
        setActiveProjectId(pid);

        if (pid) {
          const [wts, sess] = await Promise.all([
            api.listWorktrees(pid),
            api.listSessions(pid),
          ]);
          const cleanSess = dedupeSessions(sess);
          setWorktrees(wts);
          setSessions(cleanSess);
          setActiveSessionId((cur) =>
            cur && cleanSess.some((s) => s.id === cur) ? cur : cleanSess[0]?.id || null
          );
        } else {
          setWorktrees([]);
          setSessions([]);
          setActiveSessionId(null);
        }
      } catch (e: unknown) {
        if (e instanceof Error && e.message.includes("401")) {
          notify("Unauthorized — open via SaIsoE Code Android app or pass ?token=...");
        }
      }
    },
    [notify]
  );

  const autoCheckOta = useCallback(async () => {
    lastOtaCheckRef.current = Date.now();
    try {
      const st = await api.otaStatus();
      setOtaStatus(st);
      if (st.last_check && st.last_check.app_version === st.app_version) {
        setOtaCheck(st.last_check);
      } else {
        setOtaCheck(null);
      }
      if (st.auto_check && st.feed_url.trim()) {
        const res = await api.otaCheck();
        setOtaCheck(res);
        const refreshed = await api.otaStatus();
        setOtaStatus(refreshed);
      }
    } catch {
      // stay silent when offline or the feed is unreachable
    }
  }, []);

  useEffect(() => {
    const boot = async () => {
      const tok = getHostToken();
      if (tok) {
        try {
          await api.exchangeAuth(tok);
        } catch {
          // Bearer header is still attached
        }
      }
      await loadWorkspace();
      await autoCheckOta();
    };
    boot();
  }, [loadWorkspace, autoCheckOta]);

  // The app can stay open for days, so look for updates again when the user returns to it.
  useEffect(() => {
    const onVisible = () => {
      if (
        document.visibilityState === "visible" &&
        lastOtaCheckRef.current > 0 &&
        Date.now() - lastOtaCheckRef.current > OTA_RECHECK_MS
      ) {
        autoCheckOta();
      }
    };
    document.addEventListener("visibilitychange", onVisible);
    return () => document.removeEventListener("visibilitychange", onVisible);
  }, [autoCheckOta]);

  const handleQuickApplyWebOta = useCallback(async () => {
    setOtaApplyingWeb(true);
    try {
      const res = await api.otaApplyWeb();
      notify(`Web UI updated to v${res.web_version}. Reloading…`);
      window.setTimeout(() => reloadHostWebApp(), 350);
    } catch (e: unknown) {
      notify(e instanceof Error ? e.message : "Failed applying Web UI update");
      setOtaApplyingWeb(false);
    }
  }, [notify]);

  useEffect(() => {
    if (!activeProjectId) return;
    let cancelled = false;
    Promise.all([api.listWorktrees(activeProjectId), api.listSessions(activeProjectId)])
      .then(([wts, sess]) => {
        if (cancelled) return;
        const cleanSess = dedupeSessions(sess);
        setWorktrees(wts);
        setSessions(cleanSess);
        setActiveSessionId((cur) =>
          cur && cleanSess.some((s) => s.id === cur) ? cur : cleanSess[0]?.id || null
        );
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [activeProjectId]);

  const activeProject = useMemo(
    () => projects.find((p) => p.id === activeProjectId) || null,
    [projects, activeProjectId]
  );

  useEffect(() => {
    if (!activeProjectId) {
      setTeams([]);
      return;
    }
    api.listTeams(activeProjectId).then(setTeams).catch(() => {});
  }, [activeProjectId, sessions.length]);

  const activeSession = useMemo(
    () => sessions.find((s) => s.id === activeSessionId) || null,
    [sessions, activeSessionId]
  );

  const probeAcp = useCallback(async (sessionId: string) => {
    setAcpLoading(true);
    setAcpError(null);
    try {
      const info = await api.getAcpOptions(sessionId);
      setAcpInfo(info);
    } catch (e: unknown) {
      setAcpInfo(null);
      setAcpError(e instanceof Error ? e.message : "Failed to query ACP agent options");
    } finally {
      setAcpLoading(false);
    }
  }, []);

  useEffect(() => {
    setEditingTitle(false);
    lastEventSeqRef.current = 0;
    if (!activeSessionId) {
      setEvents([]);
      setAcpInfo(null);
      setAcpError(null);
      return;
    }
    let cancelled = false;
    api
      .listEvents(activeSessionId)
      .then((evs) => {
        if (!cancelled) setEvents(evs);
      })
      .catch(() => {});
    api.markRead(activeSessionId).catch(() => {});

    const kind = activeSession?.agent_kind;
    if (isAcpAgentKind(kind)) {
      probeAcp(activeSessionId);
    } else {
      setAcpInfo(null);
      setAcpError(null);
    }

    if (kind === "claude_bridge") {
      api
        .getClaudeConfig(activeSessionId)
        .then((cfg) => {
          if (!cancelled) setClaudeMode(cfg.permission_mode || "acceptEdits");
        })
        .catch(() => {});
    }

    if (kind === "codex_cli") {
      api
        .getCodexConfig(activeSessionId)
        .then((cfg) => {
          if (!cancelled) {
            setCodexSandbox(cfg.sandbox_mode || "workspace-write");
            setCodexEffort(cfg.reasoning_effort || "");
          }
        })
        .catch(() => {});
    }

    return () => {
      cancelled = true;
    };
  }, [activeSessionId, activeSession?.agent_kind, probeAcp]);

  // Keep latest IDs/callbacks in refs so the global event WebSocket never reconnects on session switches.
  useEffect(() => {
    activeProjectIdRef.current = activeProjectId;
  }, [activeProjectId]);

  useEffect(() => {
    activeSessionIdRef.current = activeSessionId;
  }, [activeSessionId]);

  useEffect(() => {
    lastEventSeqRef.current = events.reduce((max, ev) => (ev.seq > max ? ev.seq : max), 0);
  }, [events]);

  useEffect(() => {
    loadWorkspaceRef.current = loadWorkspace;
  }, [loadWorkspace]);

  // Persistent live WebSocket stream with exponential backoff and rAF delta batching.
  useEffect(() => {
    let ws: WebSocket | null = null;
    let timer: number | undefined;
    let alive = true;
    let backoffMs = 500;
    let hasConnectedOnce = false;

    const flushPendingDeltas = () => {
      deltaRafRef.current = null;
      const queued = pendingDeltasRef.current;
      const keys = Object.keys(queued);
      if (keys.length === 0) return;
      pendingDeltasRef.current = {};
      setStreamBuffers((prev) => {
        const next = { ...prev };
        for (const sid of keys) {
          const add = queued[sid];
          const cur = next[sid] || { text: "", thinking: "" };
          next[sid] = {
            text: cur.text + add.text,
            thinking: cur.thinking + add.thinking,
          };
        }
        return next;
      });
    };

    const mergeEvents = (incoming: CanonicalEvent[]) => {
      if (incoming.length === 0) return;
      setEvents((prev) => {
        const seen = new Set(prev.map((x) => x.id));
        const additions = incoming.filter((ev) => !seen.has(ev.id));
        if (additions.length === 0) return prev;
        return [...prev, ...additions].sort((a, b) => a.seq - b.seq);
      });
    };

    const connect = () => {
      if (!alive) return;
      ws = new WebSocket(wsUrl("/ws/events"));
      ws.onopen = () => {
        backoffMs = 500;
        if (hasConnectedOnce) {
          void loadWorkspaceRef.current(activeProjectIdRef.current);
          const sid = activeSessionIdRef.current;
          if (sid) {
            api
              .listEvents(sid, lastEventSeqRef.current)
              .then(mergeEvents)
              .catch(() => {});
          }
        }
        hasConnectedOnce = true;
      };
      ws.onmessage = (e) => {
        try {
          const msg = JSON.parse(e.data) as WsMessage;
          switch (msg.type) {
            case "session_updated":
              setSessions((prev) => {
                const projId = activeProjectIdRef.current;
                if (projId && msg.session.project_id !== projId) {
                  return prev;
                }
                return upsertSession(prev, msg.session);
              });
              if (msg.session.status !== "working") {
                delete pendingDeltasRef.current[msg.session.id];
                setStreamBuffers((prev) => {
                  if (!prev[msg.session.id]) return prev;
                  const next = { ...prev };
                  delete next[msg.session.id];
                  return next;
                });
                if (msg.session.status === "done") {
                  setDiffRefreshTick((t) => t + 1);
                }
              }
              break;
            case "stream_delta": {
              const sid = msg.session_id;
              const cur = pendingDeltasRef.current[sid] || { text: "", thinking: "" };
              pendingDeltasRef.current[sid] =
                msg.kind === "text"
                  ? { ...cur, text: cur.text + msg.delta }
                  : { ...cur, thinking: cur.thinking + msg.delta };
              if (deltaRafRef.current === null) {
                deltaRafRef.current = window.requestAnimationFrame(flushPendingDeltas);
              }
              break;
            }
            case "event_appended":
              if (
                msg.event.payload.type === "assistant_message" ||
                msg.event.payload.type === "thinking"
              ) {
                const kindKey =
                  msg.event.payload.type === "assistant_message" ? "text" : "thinking";
                const pending = pendingDeltasRef.current[msg.event.session_id];
                if (pending) {
                  pendingDeltasRef.current[msg.event.session_id] = {
                    ...pending,
                    [kindKey]: "",
                  };
                }
                setStreamBuffers((prev) => {
                  const cur = prev[msg.event.session_id];
                  if (!cur) return prev;
                  return {
                    ...prev,
                    [msg.event.session_id]: { ...cur, [kindKey]: "" },
                  };
                });
              }
              if (msg.event.session_id === activeSessionIdRef.current) {
                if (msg.event.seq > lastEventSeqRef.current) {
                  lastEventSeqRef.current = msg.event.seq;
                }
                setEvents((prev) =>
                  prev.some((x) => x.id === msg.event.id)
                    ? prev.map((x) => (x.id === msg.event.id ? msg.event : x))
                    : [...prev, msg.event]
                );
              }
              break;
            case "approval_created":
              setApprovals((prev) =>
                prev.some((a) => a.id === msg.approval.id) ? prev : [...prev, msg.approval]
              );
              break;
            case "approval_resolved":
              setApprovals((prev) =>
                prev.map((a) => (a.id === msg.approval.id ? msg.approval : a))
              );
              break;
            case "board_updated":
              if (msg.project_id === activeProjectIdRef.current) {
                setBoardTick((t) => t + 1);
              }
              break;
            case "pkg_log":
              setPkgLogs((prev) => [...prev.slice(-200), msg.line]);
              if (msg.done) {
                setPkgDoneTick((t) => t + 1);
                api.getInfo().then(setDaemonInfo).catch(() => {});
              }
              break;
            case "ota_progress":
              setOtaProgress({
                target: msg.target,
                stage: msg.stage,
                percent: msg.percent,
                message: msg.message,
              });
              if (msg.stage === "error") {
                notify(msg.message);
              }
              break;
            case "handoff_created":
              notify(`Handoff created: ${msg.handoff.goal}`);
              break;
            case "browser_command": {
              // An engine asked for the built-in browser: bring the
              // BrowserActivity forward or the command sits in the
              // daemon queue until it times out on about:blank.
              if (msg.action === "open") openHostBrowser();
              break;
            }
            case "open_external_url": {
              const cap =
                window.__SAISOE_CAP__ ||
                window.SaisoeHost?.getCapabilityToken?.() ||
                "";
              if (cap && window.SaisoeHost?.openExternalUrl) {
                window.SaisoeHost.openExternalUrl(cap, msg.url);
              }
              notify(`Opening browser: ${msg.url}`);
              break;
            }
          }
        } catch {
          // ignore malformed frame
        }
      };
      ws.onclose = () => {
        if (alive) {
          const wait = backoffMs;
          backoffMs = Math.min(backoffMs * 2, 5000);
          timer = window.setTimeout(connect, wait);
        }
      };
    };

    connect();
    return () => {
      alive = false;
      if (timer) window.clearTimeout(timer);
      if (deltaRafRef.current !== null) {
        window.cancelAnimationFrame(deltaRafRef.current);
        deltaRafRef.current = null;
      }
      ws?.close();
    };
  }, [notify]);

  // Android host lifecycle resync
  useEffect(() => {
    const resync = () => {
      loadWorkspace(activeProjectId);
      if (activeSessionId) {
        api
          .listEvents(activeSessionId, lastEventSeqRef.current)
          .then((incoming) => {
            if (incoming.length === 0) return;
            setEvents((prev) => {
              const seen = new Set(prev.map((x) => x.id));
              const add = incoming.filter((ev) => !seen.has(ev.id));
              return add.length === 0 ? prev : [...prev, ...add].sort((a, b) => a.seq - b.seq);
            });
          })
          .catch(() => {});
      }
    };
    const onVis = () => {
      if (document.visibilityState === "visible") resync();
    };
    window.addEventListener("saisoe:host-resume", resync);
    document.addEventListener("visibilitychange", onVis);
    return () => {
      window.removeEventListener("saisoe:host-resume", resync);
      document.removeEventListener("visibilitychange", onVis);
    };
  }, [activeProjectId, activeSessionId, loadWorkspace]);

  const activeWorktree = useMemo(
    () =>
      activeSession
        ? worktrees.find((w) => w.id === activeSession.worktree_id) || worktrees[0] || null
        : worktrees[0] || null,
    [worktrees, activeSession]
  );

  const refreshWorktreeFiles = useCallback(() => {
    const wtId = activeWorktree?.id;
    if (!wtId) {
      setWorktreeFiles([]);
      return;
    }
    api
      .listFiles(wtId)
      .then((list) => setWorktreeFiles(list))
      .catch(() => {});
  }, [activeWorktree?.id]);

  useEffect(() => {
    refreshWorktreeFiles();
  }, [refreshWorktreeFiles]);

  // Mobile edge-swipe gestures (skip inside horizontal scrollers & terminal).
  const handleTouchStart = (e: React.TouchEvent<HTMLDivElement>) => {
    if (!isCompact || e.touches.length !== 1) return;
    const t = e.touches[0];
    const target = e.target as HTMLElement | null;
    const ignored = !!target?.closest(
      ".terminal-surface, .md-table-wrap, .md-code-pre, .horizontal-scroll, .modifier-bar, .settings-tabs"
    );
    swipeStartRef.current = { x: t.clientX, y: t.clientY, ignored };
  };

  const handleTouchEnd = (e: React.TouchEvent<HTMLDivElement>) => {
    if (!isCompact || !swipeStartRef.current || e.changedTouches.length !== 1) return;
    const start = swipeStartRef.current;
    swipeStartRef.current = null;
    if (start.ignored) return;
    const t = e.changedTouches[0];
    const dx = t.clientX - start.x;
    const dy = Math.abs(t.clientY - start.y);
    if (dy > 52) return;

    if (!showSidebar && !showInspector && start.x <= 28 && dx >= 56) {
      setShowSidebar(true);
    } else if (showSidebar && dx <= -56) {
      setShowSidebar(false);
    } else if (showInspector && isNarrowInspector && dx >= 56) {
      setShowInspector(false);
    }
  };

  const handleNewProjNameChange = (val: string) => {
    setNewProjName(val);
    if (!pathEditedManually) {
      setNewProjPath(`${defaultProjectBase}/${slugifyName(val)}`);
    }
  };

  const handleCreateProject = async (e: React.FormEvent) => {
    e.preventDefault();
    setNewProjErr("");
    try {
      const { project, worktree } = await api.createProject(
        newProjName.trim(),
        newProjPath.trim(),
        newProjInitGit
      );
      setProjects((prev) => [project, ...prev]);
      setActiveProjectId(project.id);
      setWorktrees([worktree]);
      setShowNewProject(false);
      setNewProjName("");
      setNewProjPath("");
      setPathEditedManually(false);
      notify(`Opened project "${project.name}"`);
    } catch (e: unknown) {
      setNewProjErr(e instanceof Error ? e.message : "Failed to create project");
    }
  };

  const handleDeleteProject = async (id: string) => {
    try {
      await api.deleteProject(id);
      const remaining = projects.filter((p) => p.id !== id);
      setProjects(remaining);
      if (activeProjectId === id) {
        const nextPid = remaining[0]?.id || null;
        setActiveProjectId(nextPid);
        if (!nextPid) {
          setWorktrees([]);
          setSessions([]);
          setActiveSessionId(null);
          setEvents([]);
        }
      }
      notify("Removed workspace from list");
    } catch (e: unknown) {
      notify(e instanceof Error ? e.message : "Failed to remove workspace");
    }
  };

  // Sessions of this project whose context can go along with a message, latest first.
  const contextSources = useMemo(() => {
    if (!activeSession || activeSession.agent_kind === "pty_terminal") return [];
    return sessions
      .filter(
        (s) =>
          s.project_id === activeSession.project_id &&
          s.id !== activeSession.id &&
          s.agent_kind !== "pty_terminal"
      )
      .sort((a, b) => Date.parse(b.updated_at) - Date.parse(a.updated_at));
  }, [sessions, activeSession]);

  // Suggest one when work moved on elsewhere, or when the last turn here failed and may
  // be sent again. A session that ended in an error has nothing new to pass on.
  const suggestedContext = useMemo(() => {
    if (!activeSession) return null;
    return (
      contextSources.find(
        (s) =>
          s.status !== "error" &&
          s.parent_session_id !== activeSession.id &&
          (activeSession.status === "error" ||
            Date.parse(s.updated_at) > Date.parse(activeSession.updated_at))
      ) ?? null
    );
  }, [contextSources, activeSession]);

  const handleOpenTerminal = useCallback(
    async (targetSession?: Session | null) => {
      setTerminalMounted(true);
      if (splitMode && !isCompact) {
        setSplitRightPane("terminal");
      } else {
        setCenterMode("terminal");
      }
      const sess = targetSession ?? activeSession;
      if (!sess) return;
      setAttachingTui(true);
      setTuiError(null);
      try {
        const res = await api.attachSessionTui(sess.id);
        setSessions((prev) =>
          prev.map((s) => (s.id === sess.id ? { ...s, pty_id: res.id } : s))
        );
      } catch (e: unknown) {
        const message = e instanceof Error ? e.message : "Failed to attach session terminal";
        setTuiError({ sessionId: sess.id, message });
        notify(message);
      } finally {
        setAttachingTui(false);
      }
    },
    [activeSession, splitMode, isCompact, notify]
  );

  const handleOpenPreview = useCallback(() => {
    setPreviewMounted(true);
    if (splitMode && !isCompact) {
      setSplitRightPane("preview");
    } else {
      setCenterMode("preview");
    }
  }, [splitMode, isCompact]);

  // The header globe is the agent browser (same BrowserActivity the
  // Settings → Browser tab opens), not Live Preview. Live Preview stays
  // reachable via /preview, the command palette, and the split tab.
  // Outside the Android host (web preview) fall back to Settings → Browser,
  // which shows the agent page status and URL entry.
  const handleOpenAgentBrowser = () => {
    if (!openHostBrowser()) {
      openSettings("browser");
    }
  };

  const handleToggleSplit = useCallback(() => {
    if (!splitMode) {
      if (centerMode === "preview") {
        setSplitRightPane("preview");
        setPreviewMounted(true);
      } else {
        setSplitRightPane("terminal");
        setTerminalMounted(true);
      }
      setCenterMode("chat");
      setSplitMode(true);
    } else {
      setSplitMode(false);
    }
  }, [splitMode, centerMode]);

  const handleOpenBoard = useCallback(() => {
    setInspectorMounted(true);
    setShowInspector(true);
    setInspectorRequestedTab({ tab: "board", nonce: Date.now() });
  }, []);

  const handleOpenPaletteFile = useCallback((path: string) => {
    setInspectorMounted(true);
    setShowInspector(true);
    setInspectorRequestedTab({ tab: "files", nonce: Date.now() });
    setPaletteOpenFile({ path, nonce: Date.now() });
  }, []);

  const handleWorktreeChanged = useCallback(() => {
    if (activeProjectId) {
      api.listWorktrees(activeProjectId).then(setWorktrees).catch(() => {});
    }
    refreshWorktreeFiles();
    setDiffRefreshTick((t) => t + 1);
  }, [activeProjectId, refreshWorktreeFiles]);

  const handleStartIssueWorktree = useCallback(
    async (issue: GithubIssue) => {
      if (!activeProjectId) {
        notify("Open or create a project first");
        return;
      }
      try {
        const wtName = `issue-${issue.number}`;
        const branch = `feat/issue-${issue.number}`;
        let wt = worktrees.find((w) => w.name === wtName || w.branch === branch) || null;
        if (!wt) {
          wt = await api.createWorktree(activeProjectId, wtName, branch);
          setWorktrees((prev) => (prev.some((x) => x.id === wt!.id) ? prev : [...prev, wt!]));
        }
        const cfg = quickConfigFor(quickAgent);
        const s = await api.createSession({
          project_id: activeProjectId,
          worktree_id: wt.id,
          title: `Issue #${issue.number}: ${issue.title}`.slice(0, 60),
          agent_kind: quickAgent,
          provider: cfg.provider,
          command: cfg.command,
          auto_approve: false,
        });
        setSessions((prev) => upsertSession(prev, s));
        setActiveSessionId(s.id);
        setCenterMode("chat");
        if (isNarrowInspector) setShowInspector(false);
        const prompt = [
          `Work on GitHub Issue #${issue.number}: ${issue.title}`,
          `URL: ${issue.url}`,
          issue.body?.trim() ? `\n${issue.body.trim().slice(0, 2000)}` : "",
          `\nPlease inspect the repo and propose or implement a minimal fix on branch \`${wt.branch}\`.`,
        ]
          .filter(Boolean)
          .join("\n");
        setComposerDraft(prompt);
        notify(`Prepared worktree ${wt.branch} for Issue #${issue.number}`);
      } catch (e: unknown) {
        notify(e instanceof Error ? e.message : "Failed to start issue worktree");
      }
    },
    [activeProjectId, worktrees, quickAgent, isNarrowInspector, notify]
  );

  const handleOpenChat = useCallback(() => {
    setCenterMode("chat");
    api.getInfo().then(setDaemonInfo).catch(() => {});
    if (activeSession && isAcpAgentKind(activeSession.agent_kind)) {
      probeAcp(activeSession.id);
    }
  }, [activeSession, probeAcp]);

  const handleSelectSession = (idOrSession: string | Session) => {
    const sessObj =
      typeof idOrSession === "string"
        ? sessions.find((x) => x.id === idOrSession) || null
        : idOrSession;
    const id = typeof idOrSession === "string" ? idOrSession : idOrSession.id;

    setActiveSessionId(id);
    if (isCompact) setShowSidebar(false);
    if (sessObj?.agent_kind === "pty_terminal") {
      void handleOpenTerminal(sessObj);
    } else {
      setCenterMode("chat");
    }
  };

  const handleNewChat = () => {
    if (!activeProjectId) {
      openNewProjectModal();
      return;
    }
    setActiveSessionId(null);
    setCenterMode("chat");
    setEvents([]);
    if (isCompact) setShowSidebar(false);
  };

  const handleQuickStartPrompt = async (prompt: string, agentOverride?: AgentKind) => {
    const kind = agentOverride || quickAgent;
    if (!activeProjectId) {
      setComposerDraft(prompt);
      openNewProjectModal();
      notify("Create or open a workspace first");
      return;
    }
    const cfg = quickConfigFor(kind);
    try {
      const s = await api.createSession({
        project_id: activeProjectId,
        worktree_id: activeWorktree?.id,
        title: deriveQuickTitle(prompt, kind),
        agent_kind: kind,
        provider: cfg.provider,
        command: cfg.command,
        auto_approve: false,
      });
      setSessions((prev) => upsertSession(prev, s));
      setActiveSessionId(s.id);
      setCenterMode("chat");
      setStreamBuffers((prev) => ({
        ...prev,
        [s.id]: { text: "", thinking: "" },
      }));
      await api.sendTurn(s.id, prompt);
    } catch (e: unknown) {
      setComposerDraft(prompt);
      notify(e instanceof Error ? e.message : "Failed to start chat");
    }
  };

  const handleStartNativeClaudeSession = async () => {
    if (!activeProjectId) {
      notify("Open or create a project first");
      return;
    }
    try {
      const s = await api.createSession({
        project_id: activeProjectId,
        worktree_id: activeWorktree?.id,
        title: "Claude Code",
        agent_kind: "claude_bridge",
        provider: "claude-bridge",
        command: "native_glibc",
        auto_approve: false,
      });
      setSessions((prev) => upsertSession(prev, s));
      setShowSettings(false);
      handleSelectSession(s);
      notify(`Started "${s.title}"`);
    } catch (e: unknown) {
      notify(e instanceof Error ? e.message : "Failed to create Claude Code session");
    }
  };

  const handleStartOpenCodeSession = async () => {
    if (!activeProjectId) {
      notify("Open or create a project first");
      return;
    }
    try {
      const s = await api.createSession({
        project_id: activeProjectId,
        worktree_id: activeWorktree?.id,
        title: "OpenCode",
        agent_kind: "open_code_acp",
        provider: "opencode",
        command: "opencode acp",
        auto_approve: false,
      });
      setSessions((prev) => upsertSession(prev, s));
      setShowSettings(false);
      handleSelectSession(s);
      notify(`Started "${s.title}"`);
    } catch (e: unknown) {
      notify(e instanceof Error ? e.message : "Failed to create OpenCode session");
    }
  };

  const handleStartAgySession = async () => {
    if (!activeProjectId) {
      notify("Open or create a project first");
      return;
    }
    try {
      const s = await api.createSession({
        project_id: activeProjectId,
        worktree_id: activeWorktree?.id,
        title: "AGY CLI",
        agent_kind: "agy_cli",
        provider: "agy",
        command: "agy acp",
        auto_approve: false,
      });
      setSessions((prev) => upsertSession(prev, s));
      setShowSettings(false);
      handleSelectSession(s);
      notify(`Started "${s.title}"`);
    } catch (e: unknown) {
      notify(e instanceof Error ? e.message : "Failed to create AGY CLI session");
    }
  };

  const handleStartCodexSession = async () => {
    if (!activeProjectId) {
      notify("Open or create a project first");
      return;
    }
    try {
      const s = await api.createSession({
        project_id: activeProjectId,
        worktree_id: activeWorktree?.id,
        title: "Codex CLI",
        agent_kind: "codex_cli",
        provider: "codex",
        command: "codex",
        auto_approve: false,
      });
      setSessions((prev) => upsertSession(prev, s));
      setShowSettings(false);
      handleSelectSession(s);
      notify(`Started "${s.title}"`);
    } catch (e: unknown) {
      notify(e instanceof Error ? e.message : "Failed to create Codex CLI session");
    }
  };

  const handleLaunchClaudeTui = async () => {
    if (!daemonInfo?.claude_native?.claude_installed) {
      openSettings("engines");
      return;
    }
    await handleOpenTerminal();
  };

  const handleLaunchAgyTui = async () => {
    if (!daemonInfo?.agy_native?.installed) {
      openSettings("engines");
      return;
    }
    await handleOpenTerminal();
  };

  const handleLaunchCodexTui = async () => {
    if (!daemonInfo?.codex_native?.installed) {
      openSettings("engines");
      return;
    }
    await handleOpenTerminal();
  };

  const handleStartEngineSession = async (kind: AgentKind) => {
    if (!activeProjectId) {
      notify("Open or create a project first");
      return;
    }
    const spec = engineSpecForKind(kind);
    const cfg = defaultConfigForKind(kind);
    try {
      const s = await api.createSession({
        project_id: activeProjectId,
        worktree_id: activeWorktree?.id,
        title: spec?.label || agentLabel(kind),
        agent_kind: kind,
        provider: cfg.provider,
        command: cfg.command || undefined,
        auto_approve: false,
      });
      setSessions((prev) => upsertSession(prev, s));
      setShowSettings(false);
      handleSelectSession(s);
      notify(`Started "${s.title}"`);
    } catch (e: unknown) {
      notify(e instanceof Error ? e.message : `Failed to start ${spec?.label || kind}`);
    }
  };

  const handleOpenEngineTerminal = async (kind: AgentKind) => {
    if (!activeProjectId) {
      notify("Open or create a project first");
      return;
    }
    const spec = engineSpecForKind(kind);
    const cfg = defaultConfigForKind(kind);
    try {
      const s = await api.createSession({
        project_id: activeProjectId,
        worktree_id: activeWorktree?.id,
        title: spec?.label || agentLabel(kind),
        agent_kind: kind,
        provider: cfg.provider,
        command: cfg.command || undefined,
        auto_approve: false,
      });
      setSessions((prev) => upsertSession(prev, s));
      setShowSettings(false);
      setActiveSessionId(s.id);
      if (isCompact) setShowSidebar(false);
      await handleOpenTerminal(s);
    } catch (e: unknown) {
      notify(e instanceof Error ? e.message : `Failed to open ${spec?.label || kind} terminal`);
    }
  };

  const handleDeleteSession = async (id: string) => {
    try {
      await api.deleteSession(id);
      setSessions((prev) => prev.filter((s) => s.id !== id));
      if (activeSessionId === id) {
        setActiveSessionId(null);
      }
      setSessionMenuOpen(false);
    } catch (e: unknown) {
      notify(e instanceof Error ? e.message : "Failed to delete session");
    }
  };

  const handleResolveApproval = async (id: string, approved: boolean) => {
    try {
      await api.resolveApproval(id, approved);
      setApprovals((prev) => prev.filter((a) => a.id !== id));
      notify(approved ? "Allowed tool call" : "Rejected tool call");
    } catch (e: unknown) {
      notify(e instanceof Error ? e.message : "Failed to resolve approval");
    }
  };

  const handleSendPrompt = async (prompt: string, contextFrom?: string) => {
    if (!activeSessionId) return;
    setStreamBuffers((prev) => ({
      ...prev,
      [activeSessionId]: { text: "", thinking: "" },
    }));
    try {
      await api.sendTurn(activeSessionId, prompt, contextFrom);
    } catch (e: unknown) {
      notify(e instanceof Error ? e.message : "Failed to send message");
    }
  };

  const handleCancelTurn = async () => {
    if (!activeSessionId) return;
    try {
      await api.cancelTurn(activeSessionId);
    } catch (e: unknown) {
      notify(e instanceof Error ? e.message : "Failed to stop turn");
    }
  };

  const handleSelectAcpOption = async (configId: string, value: string) => {
    if (!activeSessionId) return;
    try {
      const updated = await api.setAcpOption(activeSessionId, configId, value);
      setAcpInfo(updated);
      notify(`Updated ${configId} → ${value}`);
    } catch (e: unknown) {
      notify(e instanceof Error ? e.message : `Failed to update ${configId}`);
    }
  };

  const handleUpdateDirectModel = async (provider: string, model: string) => {
    if (!activeSessionId) return;
    try {
      const updated = await api.setSessionModel(activeSessionId, model, provider);
      setSessions((prev) => upsertSession(prev, updated));
      notify(`Saved model ${model || provider}`);
    } catch (e: unknown) {
      notify(e instanceof Error ? e.message : "Failed to update model");
    }
  };

  const handleUpdateClaudeConfig = async (cfg: { model?: string; claude_mode?: string }) => {
    if (!activeSessionId) return;
    try {
      const updated = await api.updateSessionConfig(activeSessionId, cfg);
      setSessions((prev) => upsertSession(prev, updated));
      if (cfg.claude_mode) setClaudeMode(cfg.claude_mode);
      notify(
        cfg.claude_mode
          ? `Permission mode → ${cfg.claude_mode}`
          : `Model → ${cfg.model || "Default"}`
      );
    } catch (e: unknown) {
      notify(e instanceof Error ? e.message : "Failed to update Claude config");
    }
  };

  const handleUpdateCodexConfig = async (cfg: {
    model?: string;
    codex_sandbox?: string;
    codex_effort?: string;
  }) => {
    if (!activeSessionId) return;
    try {
      const updated = await api.updateSessionConfig(activeSessionId, cfg);
      setSessions((prev) => upsertSession(prev, updated));
      if (cfg.codex_sandbox) setCodexSandbox(cfg.codex_sandbox);
      if (cfg.codex_effort !== undefined) setCodexEffort(cfg.codex_effort);
      if (cfg.codex_sandbox) notify(`Sandbox → ${cfg.codex_sandbox}`);
      else if (cfg.codex_effort !== undefined) notify(`Effort → ${cfg.codex_effort || "default"}`);
      else notify(`Model → ${cfg.model || "Default"}`);
    } catch (e: unknown) {
      notify(e instanceof Error ? e.message : "Failed to update Codex config");
    }
  };

  const handleSaveRename = async () => {
    const trimmed = titleDraft.trim();
    if (!activeSessionId || !trimmed) {
      setEditingTitle(false);
      return;
    }
    try {
      const updated = await api.updateSessionConfig(activeSessionId, { title: trimmed });
      setSessions((prev) => upsertSession(prev, updated));
      setEditingTitle(false);
    } catch (e: unknown) {
      notify(e instanceof Error ? e.message : "Failed to rename session");
    }
  };

  const handleQuoteToAgent = (snippet: string) => {
    setComposerDraft((prev) => (prev ? `${prev}\n\n${snippet}` : snippet));
    if (!(splitMode && !isCompact)) {
      setCenterMode("chat");
    }
    if (isNarrowInspector) setShowInspector(false);
    notify("Quoted into composer");
  };

  const activeStream = activeSessionId ? streamBuffers[activeSessionId] : undefined;
  const pendingCount = approvals.filter((a) => a.status === "pending").length;
  const nativeClaudeInstalled = !!daemonInfo?.claude_native?.claude_installed;
  const nativeAgyInstalled = !!daemonInfo?.agy_native?.installed;
  const nativeCodexInstalled = !!daemonInfo?.codex_native?.installed;
  const isSplit = splitMode && !isCompact;
  const terminalVisible = isSplit ? splitRightPane === "terminal" : centerMode === "terminal";
  const previewVisible = isSplit ? splitRightPane === "preview" : centerMode === "preview";

  const shellClasses = [
    "app-shell",
    showSidebar ? "sidebar-open" : "sidebar-collapsed",
    showInspector ? "with-inspector" : "",
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <div
      className={shellClasses}
      onTouchStart={handleTouchStart}
      onTouchEnd={handleTouchEnd}
    >
      {/* Mobile / Narrow Backdrop */}
      {((isCompact && showSidebar) || (isNarrowInspector && showInspector)) && (
        <div
          className="drawer-backdrop"
          onClick={() => {
            if (isNarrowInspector && showInspector) setShowInspector(false);
            if (isCompact && showSidebar) setShowSidebar(false);
          }}
          aria-hidden="true"
        />
      )}

      {/* Left Navigation Drawer / Sidebar */}
      <div className="pane-sidebar">
        <Sidebar
          projects={projects}
          activeProjectId={activeProjectId}
          worktrees={worktrees}
          sessions={sessions}
          activeSessionId={activeSessionId}
          approvals={approvals}
          resolvedTheme={resolvedTheme}
          onToggleTheme={handleToggleTheme}
          onToggleSidebar={() => setShowSidebar((v) => !v)}
          onSelectProject={setActiveProjectId}
          onNewProject={openNewProjectModal}
          onDeleteProject={handleDeleteProject}
          onSelectSession={(id) => handleSelectSession(id)}
          onDeleteSession={handleDeleteSession}
          onNewChat={handleNewChat}
          onNewSession={() => {
            setShowNewSession(true);
            if (isCompact) setShowSidebar(false);
          }}
          onResolveApproval={handleResolveApproval}
          onOpenSettings={() => openSettings("engines")}
          hasUpdate={otaPromptIsNewer(otaCheck, otaStatus?.app_version)}
          teams={teams}
          onStopTeam={async (teamId) => {
            try {
              const team = await api.stopTeam(teamId);
              setTeams((prev) => prev.map((t) => (t.id === team.id ? team : t)));
              notify(`Team "${team.title}" stopped (${team.members.length} sessions).`);
            } catch (e: unknown) {
              notify(e instanceof Error ? e.message : "Failed stopping team");
            }
          }}
        />
      </div>

      {/* Center Canvas */}
      <main className="pane-center">
        <header className="workbench-header">
          <div className="header-left-wrap">
            {(!showSidebar || isCompact) && (
              <button
                type="button"
                className="icon-btn header-icon-btn"
                onClick={() => setShowSidebar(true)}
                title="Open menu"
                aria-label="Open navigation drawer"
              >
                <PanelLeft size={19} />
                {pendingCount > 0 && <span className="nav-alert-dot" aria-label="Pending approvals" />}
              </button>
            )}

            <div className="header-title-area">
              {activeSession && editingTitle ? (
                <form
                  className="rename-form"
                  onSubmit={(e) => {
                    e.preventDefault();
                    void handleSaveRename();
                  }}
                >
                  <input
                    className="rename-input"
                    value={titleDraft}
                    onChange={(e) => setTitleDraft(e.target.value)}
                    autoFocus
                    onBlur={() => void handleSaveRename()}
                  />
                  <button type="submit" className="icon-btn" aria-label="Save title">
                    <Check size={15} />
                  </button>
                </form>
              ) : activeSession ? (
                <button
                  type="button"
                  className="session-heading-btn"
                  onClick={() => setSessionMenuOpen(true)}
                  title="Session options"
                >
                  {(activeSession.status === "working" ||
                    activeSession.status === "blocked" ||
                    activeSession.status === "error") && (
                    <span className={`status-dot status-${activeSession.status}`} />
                  )}
                  <span className="session-heading">{activeSession.title}</span>
                </button>
              ) : !showSidebar || isCompact ? (
                <span className="header-brand-wordmark">SaIsoE Code</span>
              ) : null}
            </div>
          </div>

          <div className="header-actions">
            <button
              type="button"
              className="icon-btn header-icon-btn"
              onClick={() => setShowPalette(true)}
              title="Search & commands (Ctrl+K)"
              aria-label="Open command palette"
            >
              <Search size={17} />
            </button>

            <button
              type="button"
              className="icon-btn header-icon-btn"
              onClick={handleNewChat}
              title="New chat"
              aria-label="New chat"
            >
              <SquarePen size={18} />
            </button>

            <button
              type="button"
              className={`icon-btn header-icon-btn ${terminalVisible ? "active" : ""}`}
              onClick={() => {
                if (terminalVisible && !isSplit) {
                  handleOpenChat();
                } else {
                  void handleOpenTerminal();
                }
              }}
              title={terminalVisible && !isSplit ? "Back to chat" : "Open terminal"}
              aria-label={terminalVisible && !isSplit ? "Back to chat" : "Open terminal"}
            >
              <TerminalSquare size={18} />
            </button>

            <button
              type="button"
              className="icon-btn header-icon-btn"
              onClick={handleOpenAgentBrowser}
              title="Agent browser"
              aria-label="Open agent browser"
            >
              <Globe size={18} />
            </button>

            {!isCompact && (
              <button
                type="button"
                className={`icon-btn header-icon-btn ${isSplit ? "active" : ""}`}
                onClick={handleToggleSplit}
                title={isSplit ? "Exit split view" : "Split view"}
                aria-label={isSplit ? "Exit split view" : "Toggle split view"}
              >
                <Columns2 size={18} />
              </button>
            )}

            <button
              type="button"
              className={`icon-btn header-icon-btn inspector-toggle ${showInspector ? "active" : ""}`}
              onClick={() => setShowInspector((v) => !v)}
              title="Changes & files"
              aria-label="Toggle changes and files"
            >
              <PanelRight size={18} />
              {changedFilesCount > 0 && !showInspector && (
                <span className="toggle-badge">{changedFilesCount}</span>
              )}
            </button>

            {activeSession && (
              <button
                type="button"
                className="icon-btn header-icon-btn"
                onClick={() => setSessionMenuOpen(true)}
                title="More actions"
                aria-label="Session actions"
              >
                <MoreHorizontal size={19} />
              </button>
            )}
          </div>
        </header>

        <div className="center-body">
          {!otaBannerDismissed &&
            otaCheck &&
            otaPromptIsNewer(otaCheck, otaStatus?.app_version) && (
              <div className="ota-banner" role="status">
                <span className="ota-banner-text truncate">
                  {otaCheck.web_update_available && otaCheck.manifest.web
                    ? `Web UI v${otaCheck.manifest.web.version} available`
                    : `SaIsoE Code v${otaCheck.manifest.app?.version} available`}
                </span>
                <div className="ota-banner-actions">
                  <button
                    type="button"
                    className="btn-sm btn-primary"
                    disabled={otaApplyingWeb}
                    onClick={() => {
                      if (otaCheck.web_update_available) {
                        void handleQuickApplyWebOta();
                      } else {
                        openSettings("system");
                      }
                    }}
                  >
                    {otaApplyingWeb
                      ? "Updating…"
                      : otaCheck.web_update_available
                      ? "Update"
                      : "View"}
                  </button>
                  <button
                    type="button"
                    className="icon-btn"
                    onClick={() => setOtaBannerDismissed(true)}
                    aria-label="Dismiss update banner"
                  >
                    <X size={15} />
                  </button>
                </div>
              </div>
            )}
          <div className={`center-panes ${isSplit ? "is-split" : ""}`}>
            <div className={isSplit || centerMode === "chat" ? "split-left-pane" : "hidden"}>
              <ChatPane
                session={activeSession}
                projects={projects}
                activeProject={activeProject}
                activeWorktreeBranch={activeWorktree?.branch || null}
                worktreeFiles={worktreeFiles}
                onRefreshWorktreeFiles={refreshWorktreeFiles}
                onOpenPreview={handleOpenPreview}
                onOpenBoard={handleOpenBoard}
                onNewChat={handleNewChat}
                quickAgent={quickAgent}
                onSelectQuickAgent={(kind) => {
                  quickAgentTouchedRef.current = true;
                  setQuickAgent(kind);
                }}
                onSelectProject={setActiveProjectId}
                onNewProject={openNewProjectModal}
                onQuickStartPrompt={handleQuickStartPrompt}
                onRegisterOverlayCloser={registerChatOverlayCloser}
                onOpenInspector={() => setShowInspector(true)}
                onOpenAdvancedNewSession={() => {
                  if (!activeProjectId) openNewProjectModal();
                  else setShowNewSession(true);
                }}
                events={events}
                approvals={approvals}
                composerDraft={composerDraft}
                streamingText={activeStream?.text || ""}
                streamingThinking={activeStream?.thinking || ""}
                claudeMode={claudeMode}
                codexSandbox={codexSandbox}
                codexEffort={codexEffort}
                nativeClaudeInstalled={nativeClaudeInstalled}
                nativeAgyInstalled={nativeAgyInstalled}
                nativeCodexInstalled={nativeCodexInstalled}
                opencodeAvailable={!!daemonInfo?.opencode_available}
                engines={daemonInfo?.engines}
                acpInfo={acpInfo}
                acpLoading={acpLoading}
                acpError={acpError}
                onSelectAcpOption={handleSelectAcpOption}
                onRefreshAcpOptions={() => activeSessionId && probeAcp(activeSessionId)}
                onUpdateDirectModel={handleUpdateDirectModel}
                onUpdateClaudeConfig={handleUpdateClaudeConfig}
                onUpdateCodexConfig={handleUpdateCodexConfig}
                onOpenClaudeSettings={() => openSettings("engines")}
                onComposerDraftChange={setComposerDraft}
                onSendPrompt={handleSendPrompt}
                contextSources={contextSources}
                suggestedContext={suggestedContext}
                onCancelTurn={handleCancelTurn}
                onResolveApproval={handleResolveApproval}
                onJumpSession={(id) => handleSelectSession(id)}
                onOpenSpawn={() => setModalMode("spawn")}
                onOpenHandoff={() => setModalMode("handoff")}
                onSwitchTerminal={() => {
                  void handleOpenTerminal();
                }}
                onLaunchClaudeTui={handleLaunchClaudeTui}
                onLaunchAgyTui={handleLaunchAgyTui}
                onLaunchCodexTui={handleLaunchCodexTui}
                onCopyNotice={notify}
              />
            </div>
            <div className={isSplit ? "split-right-pane" : centerMode !== "chat" ? "fill" : "hidden"}>
              {isSplit && (
                <div className="split-right-bar">
                  <button
                    type="button"
                    className={`split-tab ${splitRightPane === "terminal" ? "active" : ""}`}
                    onClick={() => {
                      setTerminalMounted(true);
                      setSplitRightPane("terminal");
                    }}
                  >
                    <TerminalSquare size={13} /> Terminal
                  </button>
                  <button
                    type="button"
                    className={`split-tab ${splitRightPane === "preview" ? "active" : ""}`}
                    onClick={() => {
                      setPreviewMounted(true);
                      setSplitRightPane("preview");
                    }}
                  >
                    <Globe size={13} /> Preview
                  </button>
                  <button
                    type="button"
                    className="icon-btn"
                    style={{ marginLeft: "auto", width: 28, height: 28 }}
                    onClick={() => setSplitMode(false)}
                    aria-label="Close split view"
                    title="Exit split view"
                  >
                    <X size={14} />
                  </button>
                </div>
              )}
              <div className={terminalVisible ? "fill" : "hidden"}>
                {terminalMounted && (
                  <Suspense fallback={null}>
                    <TerminalPane
                      session={activeSession}
                      worktreePath={activeWorktree?.path || null}
                      theme={resolvedTheme}
                      engines={daemonInfo?.engines}
                      opencodeAvailable={!!daemonInfo?.opencode_available}
                      nativeClaudeInstalled={nativeClaudeInstalled}
                      nativeAgyInstalled={nativeAgyInstalled}
                      nativeCodexInstalled={nativeCodexInstalled}
                      attaching={attachingTui}
                      attachError={
                        tuiError && tuiError.sessionId === activeSession?.id ? tuiError.message : null
                      }
                      onResumeSessionTui={() => {
                        void handleOpenTerminal();
                      }}
                      onOpenClaudeSettings={() => openSettings("engines")}
                      onOpenEnginesSettings={() => openSettings("engines")}
                      onRegisterOverlayCloser={registerTermOverlayCloser}
                      onError={notify}
                      visible={terminalVisible}
                      onPtyAttached={(sid, ptyId) => {
                        setSessions((prev) =>
                          prev.map((s) => (s.id === sid ? { ...s, pty_id: ptyId } : s))
                        );
                      }}
                    />
                  </Suspense>
                )}
              </div>
              <div className={previewVisible ? "fill" : "hidden"}>
                {previewMounted && (
                  <Suspense fallback={null}>
                    <PreviewPane
                      visible={previewVisible}
                      onQuoteToAgent={handleQuoteToAgent}
                      onOpenTerminal={() => {
                        void handleOpenTerminal();
                      }}
                      onNotice={notify}
                    />
                  </Suspense>
                )}
              </div>
            </div>
          </div>
        </div>
      </main>

      {/* Right Slide-Over Inspector */}
      <div className="pane-inspector">
        {inspectorMounted && (
          <Suspense fallback={null}>
            <DiffFilesPane
              projectId={activeProjectId}
              worktree={activeWorktree}
              boardTick={boardTick}
              refreshTick={diffRefreshTick}
              initialOpenFile={paletteOpenFile}
              requestedTab={inspectorRequestedTab}
              onChangedCount={setChangedFilesCount}
              onQuoteToAgent={handleQuoteToAgent}
              onStartIssueWorktree={handleStartIssueWorktree}
              onWorktreeChanged={handleWorktreeChanged}
              onClose={isNarrowInspector ? () => setShowInspector(false) : undefined}
            />
          </Suspense>
        )}
      </div>

      {/* Session Actions Bottom Sheet */}
      <BottomSheet
        open={sessionMenuOpen && !!activeSession}
        title={activeSession?.title || "Session"}
        subtitle={
          activeSession
            ? `${agentLabel(activeSession.agent_kind)}${
                activeWorktree ? ` · ${activeWorktree.branch}` : ""
              }`
            : undefined
        }
        onClose={() => setSessionMenuOpen(false)}
      >
        <SheetOptionRow
          icon={<TerminalSquare size={18} />}
          label={centerMode === "terminal" ? "Switch to Chat" : "Open Terminal TUI"}
          description="Keep the same session context"
          onClick={() => {
            setSessionMenuOpen(false);
            if (centerMode === "terminal") handleOpenChat();
            else void handleOpenTerminal();
          }}
        />
        <SheetOptionRow
          icon={<ArrowRightLeft size={18} />}
          label="Handoff to another agent"
          description="Continue this task in a different CLI"
          onClick={() => {
            setSessionMenuOpen(false);
            setModalMode("handoff");
          }}
        />
        <SheetOptionRow
          icon={<GitFork size={18} />}
          label="Spawn worker"
          description="Create a linked child session"
          onClick={() => {
            setSessionMenuOpen(false);
            setModalMode("spawn");
          }}
        />
        <SheetOptionRow
          icon={<Pencil size={18} />}
          label="Rename chat"
          onClick={() => {
            if (!activeSession) return;
            setSessionMenuOpen(false);
            setTitleDraft(activeSession.title);
            setEditingTitle(true);
          }}
        />
        <SheetOptionRow
          icon={<Plus size={18} />}
          label="Advanced new session"
          description="Choose worktree, command, or SSH runtime"
          onClick={() => {
            setSessionMenuOpen(false);
            if (!activeProjectId) openNewProjectModal();
            else setShowNewSession(true);
          }}
        />
        <SheetOptionRow
          icon={<Trash2 size={18} />}
          label="Delete chat"
          danger
          onClick={() => {
            if (activeSession) void handleDeleteSession(activeSession.id);
          }}
        />
      </BottomSheet>

      {/* Modals (responsive bottom sheets on mobile) */}
      {showNewProject && (
        <div className="modal-backdrop sheet-responsive" onClick={() => setShowNewProject(false)}>
          <div className="modal" onClick={(e) => e.stopPropagation()}>
            <div className="sheet-handle-wrap" aria-hidden="true">
              <div className="sheet-handle" />
            </div>
            <div className="modal-head">
              <div className="modal-title">
                <FolderGit2 size={18} />
                <span>Open Project</span>
              </div>
              <button className="icon-btn" onClick={() => setShowNewProject(false)} aria-label="Close">
                <X size={18} />
              </button>
            </div>
            <form className="modal-body" onSubmit={handleCreateProject}>
              {newProjErr && <div className="error-banner">{newProjErr}</div>}
              <label className="field">
                <span>Project Name</span>
                <input
                  value={newProjName}
                  onChange={(e) => handleNewProjNameChange(e.target.value)}
                  placeholder="my-app"
                  required
                />
              </label>
              <label className="field">
                <span>Directory Path</span>
                <input
                  className="mono"
                  value={newProjPath}
                  onChange={(e) => {
                    setPathEditedManually(true);
                    setNewProjPath(e.target.value);
                  }}
                  placeholder={`${defaultProjectBase}/my-project`}
                  required
                />
                <div className="path-presets">
                  <button
                    type="button"
                    className="btn-sm btn-secondary"
                    onClick={() => {
                      setPathEditedManually(false);
                      setNewProjPath(`${defaultProjectBase}/${slugifyName(newProjName)}`);
                    }}
                  >
                    App Home
                  </button>
                  <button
                    type="button"
                    className="btn-sm btn-secondary"
                    onClick={() => {
                      setPathEditedManually(true);
                      setNewProjPath(`/storage/emulated/0/Projects/${slugifyName(newProjName)}`);
                    }}
                  >
                    Internal Storage
                  </button>
                </div>
              </label>
              <label className="check-label">
                <input
                  type="checkbox"
                  checked={newProjInitGit}
                  onChange={(e) => setNewProjInitGit(e.target.checked)}
                />
                <span>Initialize Git repository</span>
              </label>
              <div className="modal-footer">
                <button
                  type="button"
                  className="btn-secondary"
                  onClick={() => setShowNewProject(false)}
                >
                  Cancel
                </button>
                <button type="submit" className="btn-primary">
                  Open
                </button>
              </div>
            </form>
          </div>
        </div>
      )}

      {showNewSession && activeProjectId && (
        <NewSessionModal
          projectId={activeProjectId}
          worktrees={worktrees}
          bridges={bridges}
          engines={daemonInfo?.engines}
          nativeClaudeInstalled={nativeClaudeInstalled}
          nativeAgyInstalled={nativeAgyInstalled}
          nativeCodexInstalled={nativeCodexInstalled}
          opencodeAvailable={!!daemonInfo?.opencode_available}
          onClose={() => setShowNewSession(false)}
          onCreateTeam={async (payload) => {
            const team = await api.createTeam(payload);
            setTeams((prev) => [team, ...prev.filter((t) => t.id !== team.id)]);
            if (activeProjectId) {
              const [sess, wts] = await Promise.all([
                api.listSessions(activeProjectId),
                api.listWorktrees(activeProjectId),
              ]);
              setSessions(dedupeSessions(sess));
              setWorktrees(wts);
            }
            const first = team.members[0];
            if (first) handleSelectSession(first.session_id);
            notify(
              team.warning
                ? `Team "${team.title}" started. ${team.warning}`
                : `Team "${team.title}" started (${team.members.length} engines).`
            );
            return team;
          }}
          onCreate={async (payload) => {
            const s = await api.createSession(payload);
            setSessions((prev) => upsertSession(prev, s));
            handleSelectSession(s);
            notify(`Started "${s.title}"`);
          }}
        />
      )}

      {modalMode && activeSession && (
        <HandoffModal
          mode={modalMode}
          sourceSession={activeSession}
          onClose={() => setModalMode(null)}
          onSubmitSpawn={async (payload) => {
            const worker = await api.spawnWorker(activeSession.id, payload);
            setSessions((prev) => upsertSession(prev, worker));
            if (activeProjectId) {
              api.listWorktrees(activeProjectId).then(setWorktrees).catch(() => {});
            }
            handleSelectSession(worker);
            notify(`Spawned worker "${worker.title}"`);
          }}
          onSubmitHandoff={async (payload) => {
            const res = await api.handoff(activeSession.id, payload);
            setSessions((prev) => upsertSession(prev, res.target_session));
            if (activeProjectId) {
              api.listWorktrees(activeProjectId).then(setWorktrees).catch(() => {});
            }
            handleSelectSession(res.target_session);
            notify(`Handed off to "${res.target_session.title}"`);
          }}
        />
      )}

      {showSettings && (
        <Suspense fallback={null}>
          <SettingsModal
            initialTab={settingsInitialTab}
            themePref={themePref}
            onChangeThemePref={setThemePref}
            pkgDoneTick={pkgDoneTick}
            onClose={() => setShowSettings(false)}
            pkgLogs={pkgLogs}
            onClearPkgLogs={() => setPkgLogs([])}
            onBridgesChanged={setBridges}
            onStartNativeClaudeSession={handleStartNativeClaudeSession}
            onStartOpenCodeSession={handleStartOpenCodeSession}
            onStartAgySession={handleStartAgySession}
            onStartCodexSession={handleStartCodexSession}
            onStartEngineSession={handleStartEngineSession}
            onOpenEngineTerminal={handleOpenEngineTerminal}
            otaStatus={otaStatus}
            otaCheck={otaCheck}
            otaProgress={otaProgress}
            onOtaStatusChange={setOtaStatus}
            onOtaCheckChange={(c) => {
              setOtaCheck(c);
              setOtaBannerDismissed(false);
            }}
            onOtaNotify={notify}
          />
        </Suspense>
      )}

      {showPalette && (
        <Suspense fallback={null}>
          <CommandPalette
            open={showPalette}
            projects={projects}
            sessions={sessions}
            files={worktreeFiles}
            canSplit={!isCompact}
            splitMode={isSplit}
            onClose={() => setShowPalette(false)}
            onNewChat={handleNewChat}
            onSelectProject={setActiveProjectId}
            onSelectSession={(s) => handleSelectSession(s)}
            onOpenFile={handleOpenPaletteFile}
            onOpenTerminal={() => {
              void handleOpenTerminal();
            }}
            onOpenPreview={handleOpenPreview}
            onToggleSplit={handleToggleSplit}
            onOpenHandoff={() => setModalMode("handoff")}
            onOpenSpawn={() => setModalMode("spawn")}
            onOpenSettings={() => openSettings("engines")}
            onToggleTheme={handleToggleTheme}
          />
        </Suspense>
      )}

      {toast && <div className="toast">{toast}</div>}
    </div>
  );
};
