import React, { useState } from "react";
import { ChevronDown, ChevronRight, X } from "lucide-react";
import { AgentKind, BridgeConfig, NativeEngineStatus, Team, Worktree } from "../api/client";
import {
  defaultConfigForKind,
  engineSpecForKind,
  isAcpAgentKind,
  NATIVE_ENGINE_SPECS,
} from "../api/engines";

interface NewSessionModalProps {
  projectId: string;
  worktrees: Worktree[];
  bridges: BridgeConfig[];
  engines?: NativeEngineStatus[];
  nativeClaudeInstalled: boolean;
  nativeAgyInstalled: boolean;
  nativeCodexInstalled: boolean;
  opencodeAvailable: boolean;
  onClose: () => void;
  onCreateTeam: (payload: {
    project_id: string;
    title: string;
    brief: string;
    members: Array<{ engine: string; area: string }>;
    auto_approve: boolean;
  }) => Promise<Team>;
  onCreate: (payload: {
    project_id: string;
    worktree_id: string;
    title: string;
    agent_kind: AgentKind;
    provider: string;
    model: string;
    command?: string;
    auto_approve: boolean;
  }) => Promise<void>;
}

function defaultTitleFor(kind: AgentKind): string {
  const spec = engineSpecForKind(kind);
  if (spec) return spec.label;
  switch (kind) {
    case "generic_acp":
      return "ACP Session";
    case "pty_terminal":
      return "Terminal";
    case "direct_llm":
      return "Direct API";
    default:
      return "Session";
  }
}

function defaultsFor(kind: AgentKind): { provider: string; command: string } {
  return defaultConfigForKind(kind);
}

export const NewSessionModal: React.FC<NewSessionModalProps> = ({
  projectId,
  worktrees,
  bridges,
  engines,
  nativeClaudeInstalled,
  nativeAgyInstalled,
  nativeCodexInstalled,
  opencodeAvailable,
  onClose,
  onCreate,
  onCreateTeam,
}) => {
  const readyFor = (kind: AgentKind): boolean => {
    const found = engines?.find((e) => e.agent_kind === kind);
    if (found) return found.installed;
    if (kind === "claude_bridge") return nativeClaudeInstalled;
    if (kind === "open_code_acp") return opencodeAvailable;
    if (kind === "agy_cli") return nativeAgyInstalled;
    if (kind === "codex_cli") return nativeCodexInstalled;
    return true;
  };

  const firstReadyNative = NATIVE_ENGINE_SPECS.find((s) => readyFor(s.kind));
  const initialKind: AgentKind = firstReadyNative?.kind || "direct_llm";

  const initialDefs = defaultsFor(initialKind);

  const [title, setTitle] = useState(defaultTitleFor(initialKind));
  const [titleEdited, setTitleEdited] = useState(false);
  const [agentKind, setAgentKind] = useState<AgentKind>(initialKind);
  const [provider, setProvider] = useState(initialDefs.provider);
  const [model, setModel] = useState("");
  const [command, setCommand] = useState(initialDefs.command);
  const [worktreeId, setWorktreeId] = useState(worktrees[0]?.id || "");
  const [autoApprove, setAutoApprove] = useState(false);
  const [showAdvanced, setShowAdvanced] = useState(initialKind === "direct_llm");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState("");
  const [customBridge, setCustomBridge] = useState(false);
  const [mode, setMode] = useState<"single" | "team">("single");
  const TEAM_ENGINES: Array<[string, string]> = [
    ["claude", "Claude Code"],
    ["codex", "Codex CLI"],
    ["agy", "AGY CLI"],
    ["opencode", "OpenCode"],
    ["hermes", "Hermes Agent"],
  ];
  const [teamPicked, setTeamPicked] = useState<Record<string, boolean>>({
    claude: true,
    codex: true,
  });
  const [teamAreas, setTeamAreas] = useState<Record<string, string>>({});
  const [teamBrief, setTeamBrief] = useState("");
  const [teamTitle, setTeamTitle] = useState("");
  const teamCount = TEAM_ENGINES.filter(([id]) => teamPicked[id]).length;

  const nativeCards = NATIVE_ENGINE_SPECS.map((s) => ({
    kind: s.kind,
    label: s.label,
    meta: s.meta,
    ready: readyFor(s.kind),
  }));
  nativeCards.sort((a, b) => Number(b.ready) - Number(a.ready));

  const agentCards: Array<{ kind: AgentKind; label: string; meta: string; ready: boolean }> = [
    ...nativeCards,
    { kind: "direct_llm", label: "Direct API", meta: "BYO key / Ollama / 9router", ready: true },
    { kind: "pty_terminal", label: "Terminal", meta: "Shell session", ready: true },
  ];

  const selectAgent = (k: AgentKind) => {
    const defs = defaultsFor(k);
    setAgentKind(k);
    setCustomBridge(false);
    setProvider(defs.provider);
    setCommand(defs.command);
    if (!titleEdited) setTitle(defaultTitleFor(k));
    if (k === "direct_llm" || k === "pty_terminal" || k === "generic_acp") {
      setShowAdvanced(true);
    }
  };

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setErr("");
    try {
      if (mode === "team") {
        const members = TEAM_ENGINES.filter(([id]) => teamPicked[id]).map(([id]) => ({
          engine: id,
          area: (teamAreas[id] || "").trim(),
        }));
        if (members.length === 0) throw new Error("Pick at least one engine for the team.");
        if (!teamBrief.trim()) throw new Error("Write the team brief first.");
        await onCreateTeam({
          project_id: projectId,
          title: teamTitle.trim() || "Team",
          brief: teamBrief.trim(),
          members,
          auto_approve: autoApprove,
        });
        onClose();
        return;
      }
      await onCreate({
        project_id: projectId,
        worktree_id: worktreeId || worktrees[0]?.id || "",
        title: title.trim() || defaultTitleFor(agentKind),
        agent_kind: agentKind,
        provider: provider.trim(),
        model: model.trim(),
        command: command.trim() || undefined,
        auto_approve: autoApprove,
      });
      onClose();
    } catch (e: unknown) {
      setErr(e instanceof Error ? e.message : "Failed to create session");
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="modal-backdrop sheet-responsive" onClick={onClose}>
      <div className="modal" onClick={(e) => e.stopPropagation()}>
        <div className="sheet-handle-wrap" aria-hidden="true">
          <div className="sheet-handle" />
        </div>
        <div className="modal-head">
          <div className="modal-title">
            <span>New Session</span>
          </div>
          <button type="button" className="icon-btn" onClick={onClose} aria-label="Close">
            <X size={18} />
          </button>
        </div>

        <form className="modal-body" onSubmit={submit}>
          {err && <div className="error-banner">{err}</div>}

          <div className="secret-input-row" style={{ gap: 8 }}>
            <button
              type="button"
              className={`btn-sm ${mode === "single" ? "btn-primary" : "btn-secondary"}`}
              onClick={() => setMode("single")}
            >
              Single engine
            </button>
            <button
              type="button"
              className={`btn-sm ${mode === "team" ? "btn-primary" : "btn-secondary"}`}
              onClick={() => setMode("team")}
            >
              Team (multi-engine)
            </button>
          </div>

          {mode === "team" && (
            <>
              <p className="modal-desc">
                Each picked engine gets its own connected session and git
                worktree/branch, one shared brief, and a TEAM.md handoff
                board stating who owns which area. Engines must not edit
                another engine's area. Connector tokens follow the
                per-engine toggles in Settings → Connectors.
              </p>
              {teamCount > 2 && (
                <div className="error-banner">
                  {teamCount} engines in parallel can be heavy on RAM on this
                  phone. Consider 2 at a time if it slows down.
                </div>
              )}
              <label className="field">
                <span>Team title</span>
                <input
                  value={teamTitle}
                  onChange={(e) => setTeamTitle(e.target.value)}
                  placeholder="e.g. Fitur login"
                />
              </label>
              {TEAM_ENGINES.map(([id, label]) => (
                <div key={id} className="secret-input-row" style={{ gap: 8 }}>
                  <label
                    className="check-label"
                    style={{ minWidth: 140 }}
                  >
                    <input
                      type="checkbox"
                      checked={!!teamPicked[id]}
                      onChange={(e) =>
                        setTeamPicked((v) => ({ ...v, [id]: e.target.checked }))
                      }
                    />
                    <span>{label}</span>
                  </label>
                  <input
                    value={teamAreas[id] || ""}
                    disabled={!teamPicked[id]}
                    onChange={(e) => setTeamAreas((v) => ({ ...v, [id]: e.target.value }))}
                    placeholder="Area, e.g. backend/ (optional)"
                  />
                </div>
              ))}
              <label className="field">
                <span>Brief (once, for the whole team)</span>
                <textarea
                  value={teamBrief}
                  onChange={(e) => setTeamBrief(e.target.value)}
                  placeholder="What the team must build, constraints, done criteria…"
                  rows={5}
                />
              </label>
              <label className="check-label">
                <input
                  type="checkbox"
                  checked={autoApprove}
                  onChange={(e) => setAutoApprove(e.target.checked)}
                />
                <span>Auto-approve tool calls</span>
              </label>
            </>
          )}

          {mode === "single" && (
            <>

          <div className="agent-card-grid">
            {agentCards.map((c) => (
              <button
                key={c.kind}
                type="button"
                className={`agent-pick-card ${agentKind === c.kind ? "active" : ""}`}
                onClick={() => selectAgent(c.kind)}
              >
                <div className="agent-pick-top">
                  <span className="agent-pick-title">{c.label}</span>
                  <span className={`readiness-dot ${c.ready ? "ready" : ""}`} />
                </div>
                <span className="agent-pick-meta">{c.meta}</span>
              </button>
            ))}
          </div>

          <label className="field">
            <span>Chat Title</span>
            <input
              value={title}
              onChange={(e) => {
                setTitleEdited(true);
                setTitle(e.target.value);
              }}
              placeholder="Give this chat a name"
              required
            />
          </label>

          <button
            type="button"
            className="advanced-toggle"
            onClick={() => setShowAdvanced((v) => !v)}
          >
            {showAdvanced ? <ChevronDown size={15} /> : <ChevronRight size={15} />}
            <span>Advanced options</span>
          </button>

          {showAdvanced && (
            <div className="advanced-section">
              <div className="field-row">
                <label className="field">
                  <span>Worktree</span>
                  <select value={worktreeId} onChange={(e) => setWorktreeId(e.target.value)}>
                    {worktrees.map((w) => (
                      <option key={w.id} value={w.id}>
                        {w.name} ({w.branch})
                      </option>
                    ))}
                  </select>
                </label>

                <label className="field">
                  <span>Engine Mode</span>
                  <select
                    value={agentKind}
                    onChange={(e) => selectAgent(e.target.value as AgentKind)}
                  >
                    {NATIVE_ENGINE_SPECS.map((s) => (
                      <option key={s.kind} value={s.kind}>
                        {s.label}
                      </option>
                    ))}
                    <option value="direct_llm">Direct LLM</option>
                    <option value="generic_acp">Generic ACP</option>
                    <option value="pty_terminal">Terminal</option>
                  </select>
                </label>
              </div>

              {agentKind === "direct_llm" && (
                <div className="field-row">
                  <label className="field">
                    <span>Provider</span>
                    <select value={provider} onChange={(e) => setProvider(e.target.value)}>
                      <option value="anthropic">Anthropic</option>
                      <option value="gemini">Google Gemini</option>
                      <option value="openai">OpenAI</option>
                      <option value="openrouter">OpenRouter</option>
                      <option value="ollama">Ollama (Local)</option>
                      <option value="9router">9router (preset)</option>
                      <option value="mock">Mock</option>
                    </select>
                  </label>
                  <label className="field">
                    <span>Model (optional)</span>
                    <input
                      value={model}
                      onChange={(e) => setModel(e.target.value)}
                      placeholder="Default model"
                    />
                  </label>
                </div>
              )}

              {agentKind === "codex_cli" && (
                <label className="field">
                  <span>Model (optional)</span>
                  <input
                    className="mono"
                    value={model}
                    onChange={(e) => setModel(e.target.value)}
                    placeholder="Default model"
                  />
                </label>
              )}

              {(isAcpAgentKind(agentKind) || agentKind === "pty_terminal") && (
                <label className="field">
                  <span>Command</span>
                  <input
                    className="mono"
                    value={command}
                    onChange={(e) => setCommand(e.target.value)}
                    placeholder={engineSpecForKind(agentKind)?.defaultCommand || "sh"}
                  />
                </label>
              )}

              {agentKind === "claude_bridge" && (
                <>
                  <label className="field">
                    <span>Runtime</span>
                    <select
                      value={customBridge ? "__custom__" : command || "native_glibc"}
                      onChange={(e) => {
                        const v = e.target.value;
                        if (v === "__custom__") {
                          setCustomBridge(true);
                          if (command === "native_glibc") setCommand("");
                        } else {
                          setCustomBridge(false);
                          setCommand(v);
                        }
                      }}
                    >
                      <option value="native_glibc">Native glibc (Android)</option>
                      {bridges.map((b) => (
                        <option key={b.id} value={b.id}>
                          {b.kind === "native_glibc_claude"
                            ? `${b.name} (Native glibc)`
                            : b.kind === "ssh_host"
                            ? `${b.name} (${b.host}:${b.port})`
                            : b.name}
                        </option>
                      ))}
                      <option value="__custom__">Custom command…</option>
                    </select>
                  </label>
                  {customBridge && (
                    <label className="field">
                      <span>Custom Command</span>
                      <input
                        className="mono"
                        value={command}
                        onChange={(e) => setCommand(e.target.value)}
                        placeholder="ssh -t user@host claude"
                      />
                    </label>
                  )}
                </>
              )}

              <label className="check-label">
                <input
                  type="checkbox"
                  checked={autoApprove}
                  onChange={(e) => setAutoApprove(e.target.checked)}
                />
                <span>Auto-approve tool calls</span>
              </label>
            </div>
          )}

            </>
          )}

          <div className="modal-footer">
            <button type="button" className="btn-secondary" onClick={onClose}>
              Cancel
            </button>
            <button type="submit" className="btn-primary" disabled={busy}>
              {busy ? "Starting…" : mode === "team" ? `Start team (${teamCount})` : "Start Session"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
};
