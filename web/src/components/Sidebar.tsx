import React, { useMemo, useState } from "react";
import {
  AlertCircle,
  Check,
  FolderGit2,
  Moon,
  PanelLeft,
  Plus,
  Settings,
  SlidersHorizontal,
  Square,
  SquarePen,
  Sun,
  Trash2,
  X,
} from "lucide-react";
import {
  agentLabel,
  ApprovalItem,
  Project,
  ResolvedTheme,
  Session,
  SessionStatus,
  Team,
  Worktree,
} from "../api/client";

interface SidebarProps {
  projects: Project[];
  activeProjectId: string | null;
  worktrees: Worktree[];
  sessions: Session[];
  activeSessionId: string | null;
  approvals: ApprovalItem[];
  resolvedTheme: ResolvedTheme;
  onToggleTheme: () => void;
  onToggleSidebar: () => void;
  onSelectProject: (id: string) => void;
  onNewProject: () => void;
  onDeleteProject: (id: string) => void;
  onSelectSession: (id: string) => void;
  onDeleteSession: (id: string) => void;
  onNewChat: () => void;
  onNewSession: () => void;
  onResolveApproval: (id: string, approved: boolean) => void;
  onOpenSettings: () => void;
  hasUpdate?: boolean;
  teams?: Team[];
  onStopTeam?: (teamId: string) => void;
}

const STATUS_LABEL: Record<SessionStatus, string> = {
  idle: "Idle",
  working: "Working",
  blocked: "Blocked",
  done: "Done",
  error: "Error",
};

function compactAgentName(kind: Session["agent_kind"]): string {
  switch (kind) {
    case "claude_bridge":
      return "Claude";
    case "open_code_acp":
      return "OpenCode";
    case "agy_cli":
      return "AGY";
    case "codex_cli":
      return "Codex";
    case "removed_cli":
      return "Removed";
    case "direct_llm":
      return "Direct API";
    case "pty_terminal":
      return "Terminal";
    case "generic_acp":
      return "ACP";
    default:
      return agentLabel(kind);
  }
}

export const Sidebar: React.FC<SidebarProps> = ({
  projects,
  activeProjectId,
  worktrees,
  sessions,
  activeSessionId,
  approvals,
  resolvedTheme,
  onToggleTheme,
  onToggleSidebar,
  onSelectProject,
  onNewProject,
  onDeleteProject,
  onSelectSession,
  onDeleteSession,
  onNewChat,
  onNewSession,
  onResolveApproval,
  onOpenSettings,
  hasUpdate,
  teams,
  onStopTeam,
}) => {
  const [confirmDeleteProj, setConfirmDeleteProj] = useState(false);
  const [confirmDeleteSessId, setConfirmDeleteSessId] = useState<string | null>(null);

  const worktreeMap = useMemo(() => {
    const m = new Map<string, Worktree>();
    worktrees.forEach((w) => m.set(w.id, w));
    return m;
  }, [worktrees]);

  // Defensive deduplication by session ID to guarantee zero duplicate cards.
  const uniqueSessions = useMemo(() => {
    const seen = new Map<string, Session>();
    for (const s of sessions) {
      const existing = seen.get(s.id);
      if (!existing || s.updated_at >= existing.updated_at) {
        seen.set(s.id, s);
      }
    }
    return Array.from(seen.values());
  }, [sessions]);

  const orderedTree = useMemo(() => {
    const byId = new Set(uniqueSessions.map((s) => s.id));
    const childrenMap = new Map<string, Session[]>();
    const roots: Session[] = [];

    for (const s of uniqueSessions) {
      if (s.parent_session_id && byId.has(s.parent_session_id)) {
        const arr = childrenMap.get(s.parent_session_id) || [];
        arr.push(s);
        childrenMap.set(s.parent_session_id, arr);
      } else {
        roots.push(s);
      }
    }

    const result: Array<{ session: Session; depth: number }> = [];
    const visit = (node: Session, depth: number) => {
      result.push({ session: node, depth });
      const kids = childrenMap.get(node.id) || [];
      kids.sort((a, b) => a.created_at.localeCompare(b.created_at));
      for (const k of kids) visit(k, Math.min(depth + 1, 3));
    };
    roots.forEach((r) => visit(r, 0));
    return result;
  }, [uniqueSessions]);

  const pendingApprovals = approvals.filter((a) => a.status === "pending");
  const activeProject = projects.find((p) => p.id === activeProjectId) || null;

  return (
    <aside className="sidebar">
      <div className="sidebar-brand">
        <span className="brand-wordmark">SaIsoE Code</span>
        <button
          type="button"
          className="icon-btn"
          onClick={onToggleSidebar}
          title="Close sidebar"
          aria-label="Close sidebar"
        >
          <PanelLeft size={18} />
        </button>
      </div>

      {/* Primary action */}
      <div className="sidebar-primary-actions">
        <button type="button" className="sidebar-new-chat-btn" onClick={onNewChat}>
          <SquarePen size={16} />
          <span>New chat</span>
        </button>
        <button
          type="button"
          className="icon-btn sidebar-adv-btn"
          onClick={onNewSession}
          disabled={!activeProjectId}
          title="Advanced new session"
          aria-label="Advanced new session"
        >
          <SlidersHorizontal size={15} />
        </button>
      </div>

      {/* Compact workspace selector */}
      <div className="sidebar-section">
        <div className="section-head">
          <span>Workspace</span>
          <button type="button" className="text-btn" onClick={onNewProject}>
            <Plus size={14} /> Add
          </button>
        </div>
        {projects.length === 0 ? (
          <button type="button" className="empty-pill" onClick={onNewProject}>
            <FolderGit2 size={15} /> Open workspace
          </button>
        ) : (
          <div className="project-controls">
            <div className="project-select-wrap">
              <FolderGit2 size={15} className="muted-icon" />
              <select
                className="project-select"
                value={activeProjectId || ""}
                onChange={(e) => {
                  setConfirmDeleteProj(false);
                  onSelectProject(e.target.value);
                }}
              >
                {projects.map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.name}
                  </option>
                ))}
              </select>
            </div>
            {activeProject && (
              <button
                type="button"
                className={`icon-btn proj-del-btn ${confirmDeleteProj ? "confirm" : ""}`}
                onClick={() => {
                  if (confirmDeleteProj) {
                    setConfirmDeleteProj(false);
                    onDeleteProject(activeProject.id);
                  } else {
                    setConfirmDeleteProj(true);
                    window.setTimeout(() => setConfirmDeleteProj(false), 3500);
                  }
                }}
                title={
                  confirmDeleteProj
                    ? "Tap again to remove workspace from list"
                    : "Remove workspace from list"
                }
                aria-label="Remove workspace"
              >
                {confirmDeleteProj ? <Check size={14} /> : <Trash2 size={14} />}
              </button>
            )}
          </div>
        )}
      </div>

      {/* Pending approvals */}
      {pendingApprovals.length > 0 && (
        <div className="sidebar-section inbox-section">
          <div className="section-head">
            <span className="inbox-title">
              <AlertCircle size={13} /> Permissions ({pendingApprovals.length})
            </span>
          </div>
          <div className="inbox-list">
            {pendingApprovals.map((ap) => (
              <div key={ap.id} className="inbox-card">
                <div className="inbox-meta">
                  <span className="mono-badge">{ap.tool_name}</span>
                </div>
                <div className="inbox-summary">{ap.summary}</div>
                <div className="inbox-actions">
                  <button
                    type="button"
                    className="btn-sm btn-reject"
                    onClick={() => onResolveApproval(ap.id, false)}
                  >
                    <X size={13} /> Reject
                  </button>
                  <button
                    type="button"
                    className="btn-sm btn-approve"
                    onClick={() => onResolveApproval(ap.id, true)}
                  >
                    <Check size={13} /> Allow
                  </button>
                </div>
              </div>
            ))}
          </div>
        </div>
      )}

      {/* Calm Chat List */}
      <div className="sidebar-section sidebar-sessions">
        <div className="section-head">
          <span>Chats</span>
          {uniqueSessions.length > 0 && (
            <span className="section-count">{uniqueSessions.length}</span>
          )}
        </div>

        <div className="session-list">
          {orderedTree.length === 0 ? (
            <div className="muted-empty">
              {activeProjectId ? "Start a conversation to see it here." : "Open a workspace first."}
            </div>
          ) : (
            orderedTree.map(({ session, depth }) => {
              const wt = worktreeMap.get(session.worktree_id);
              const isActive = session.id === activeSessionId;
              const isConfirming = confirmDeleteSessId === session.id;
              const metaParts = [compactAgentName(session.agent_kind)];
              if (wt && !wt.is_main) metaParts.push(wt.branch);
              else if (session.handoff_from_session_id) metaParts.push("handoff");

              return (
                <div
                  key={session.id}
                  className={`session-row ${isActive ? "active" : ""} ${depth > 0 ? "is-child" : ""}`}
                  style={depth > 0 ? { marginLeft: `${depth * 14}px` } : undefined}
                  onClick={() => onSelectSession(session.id)}
                  role="button"
                  tabIndex={0}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" || e.key === " ") onSelectSession(session.id);
                  }}
                >
                  <div className="session-row-main">
                    <div className="session-row-top">
                      <span
                        className={`status-dot status-${session.status}`}
                        title={STATUS_LABEL[session.status]}
                      />
                      <span className="session-title">{session.title}</span>
                      {session.unread && <span className="unread-dot" aria-label="Unread" />}
                    </div>
                    <div className="session-row-sub truncate">{metaParts.join(" · ")}</div>
                  </div>
                  {(() => {
                    const team = (teams || []).find(
                      (t) => !t.stopped && t.members[0]?.session_id === session.id
                    );
                    return team && onStopTeam ? (
                      <button
                        type="button"
                        className="session-del-btn"
                        title={`Stop team ${team.title} (all ${team.members.length} sessions)`}
                        aria-label={`Stop team ${team.title}`}
                        onClick={(e) => {
                          e.stopPropagation();
                          onStopTeam(team.id);
                        }}
                      >
                        <Square size={14} />
                      </button>
                    ) : null;
                  })()}
                  <button
                    type="button"
                    className={`session-del-btn ${isConfirming ? "confirm" : ""}`}
                    onClick={(e) => {
                      e.stopPropagation();
                      if (isConfirming) {
                        setConfirmDeleteSessId(null);
                        onDeleteSession(session.id);
                      } else {
                        setConfirmDeleteSessId(session.id);
                        window.setTimeout(
                          () =>
                            setConfirmDeleteSessId((cur) => (cur === session.id ? null : cur)),
                          3000
                        );
                      }
                    }}
                    title={isConfirming ? "Tap again to delete" : "Delete chat"}
                    aria-label={isConfirming ? `Confirm delete ${session.title}` : `Delete ${session.title}`}
                  >
                    {isConfirming ? <Check size={14} /> : <Trash2 size={14} />}
                  </button>
                </div>
              );
            })
          )}
        </div>
      </div>

      {/* Footer: Settings + Theme */}
      <div className="sidebar-footer">
        <button
          type="button"
          className="sidebar-footer-btn"
          onClick={onOpenSettings}
          title="Settings"
          aria-label="Open Settings"
        >
          <Settings size={16} />
          <span>Settings</span>
          {hasUpdate && <span className="update-dot" aria-label="Update available" />}
        </button>
        <button
          type="button"
          className="icon-btn"
          onClick={onToggleTheme}
          title={resolvedTheme === "dark" ? "Switch to light mode" : "Switch to dark mode"}
          aria-label={resolvedTheme === "dark" ? "Switch to light mode" : "Switch to dark mode"}
        >
          {resolvedTheme === "dark" ? <Sun size={16} /> : <Moon size={16} />}
        </button>
      </div>
    </aside>
  );
};
