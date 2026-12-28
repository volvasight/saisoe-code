import React, { useState } from "react";
import { ChevronDown, ChevronRight, X } from "lucide-react";
import { AgentKind, Session } from "../api/client";
import { NATIVE_ENGINE_SPECS } from "../api/engines";

interface HandoffModalProps {
  mode: "spawn" | "handoff";
  sourceSession: Session;
  onClose: () => void;
  onSubmitSpawn: (payload: {
    title: string;
    agent_kind: AgentKind;
    provider: string;
    model: string;
    branch: string;
    create_worktree: boolean;
    task_prompt: string;
  }) => Promise<void>;
  onSubmitHandoff: (payload: {
    target_agent_kind: AgentKind;
    target_provider: string;
    target_model: string;
    target_command?: string;
    goal: string;
    summary: string;
    decisions: string[];
    next_instructions: string;
    include_diff: boolean;
    create_worktree: boolean;
  }) => Promise<void>;
}

const TARGET_ENGINES: Array<{ kind: AgentKind; label: string; provider: string; command: string }> = [
  ...NATIVE_ENGINE_SPECS.map((s) => ({
    kind: s.kind,
    label: s.shortLabel,
    provider: s.provider,
    command: s.defaultCommand,
  })),
  { kind: "direct_llm", label: "Direct API", provider: "anthropic", command: "" },
];

export const HandoffModal: React.FC<HandoffModalProps> = ({
  mode,
  sourceSession,
  onClose,
  onSubmitSpawn,
  onSubmitHandoff,
}) => {
  const defaultHandoffKind: AgentKind =
    sourceSession.agent_kind === "claude_bridge" ? "open_code_acp" : "claude_bridge";
  const defaultTarget =
    TARGET_ENGINES.find((t) => t.kind === defaultHandoffKind) || TARGET_ENGINES[0];

  const [title, setTitle] = useState(
    mode === "spawn" ? "Worker" : `${sourceSession.title} (continued)`
  );
  const [agentKind, setAgentKind] = useState<AgentKind>(
    mode === "spawn" ? sourceSession.agent_kind : defaultTarget.kind
  );
  const [provider, setProvider] = useState(
    mode === "spawn" ? sourceSession.provider || "anthropic" : defaultTarget.provider
  );
  const [model, setModel] = useState(mode === "spawn" ? sourceSession.model || "" : "");
  const [targetCommand, setTargetCommand] = useState(
    mode === "handoff" ? defaultTarget.command : ""
  );
  const [branch, setBranch] = useState("");
  const [createWorktree, setCreateWorktree] = useState(mode === "spawn");
  const [goal, setGoal] = useState("");
  const [summary, setSummary] = useState("");
  const [decisions, setDecisions] = useState("");
  const [instructions, setInstructions] = useState("");
  const [includeDiff, setIncludeDiff] = useState(true);
  const [showContext, setShowContext] = useState(false);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState("");

  const pickTarget = (kind: AgentKind) => {
    const found = TARGET_ENGINES.find((t) => t.kind === kind);
    setAgentKind(kind);
    if (found) {
      setProvider(found.provider);
      setTargetCommand(found.command);
    }
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setErr("");
    try {
      const mainText = instructions.trim() || goal.trim();
      if (mode === "spawn") {
        await onSubmitSpawn({
          title: title.trim() || "Worker",
          agent_kind: agentKind,
          provider: provider.trim(),
          model: model.trim(),
          branch: branch.trim(),
          create_worktree: createWorktree,
          task_prompt: mainText,
        });
      } else {
        await onSubmitHandoff({
          target_agent_kind: agentKind,
          target_provider: provider.trim(),
          target_model: model.trim(),
          target_command: targetCommand.trim() || undefined,
          goal: goal.trim(),
          summary: summary.trim(),
          decisions: decisions
            .split("\n")
            .map((l) => l.trim())
            .filter(Boolean),
          next_instructions: mainText,
          include_diff: includeDiff,
          create_worktree: createWorktree,
        });
      }
      onClose();
    } catch (e: unknown) {
      setErr(e instanceof Error ? e.message : "Operation failed");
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
            <span>{mode === "spawn" ? "Spawn Worker" : "Handoff"}</span>
          </div>
          <button type="button" className="icon-btn" onClick={onClose} aria-label="Close">
            <X size={18} />
          </button>
        </div>

        <form className="modal-body" onSubmit={handleSubmit}>
          <p className="modal-desc">
            {mode === "spawn"
              ? `Start a linked worker alongside "${sourceSession.title}".`
              : `Continue "${sourceSession.title}" with another agent.`}
          </p>

          {err && <div className="error-banner">{err}</div>}

          <div className="field">
            <span>{mode === "spawn" ? "Worker Agent" : "Continue With"}</span>
            <div className="sheet-chip-row">
              {TARGET_ENGINES.map((t) => (
                <button
                  key={t.kind}
                  type="button"
                  className={`sheet-pill-choice ${agentKind === t.kind ? "active" : ""}`}
                  onClick={() => pickTarget(t.kind)}
                >
                  {t.label}
                </button>
              ))}
            </div>
          </div>

          <label className="field">
            <span>
              {mode === "spawn" ? "Worker task" : "What should the next agent do?"}
            </span>
            <textarea
              rows={3}
              value={instructions}
              onChange={(e) => setInstructions(e.target.value)}
              placeholder={
                mode === "spawn"
                  ? "e.g. Write unit tests for the new auth helper"
                  : "e.g. Review the diff and finish the remaining fixes"
              }
              required
            />
          </label>

          <button
            type="button"
            className="advanced-toggle"
            onClick={() => setShowContext((v) => !v)}
          >
            {showContext ? <ChevronDown size={15} /> : <ChevronRight size={15} />}
            <span>Context &amp; options</span>
          </button>

          {showContext && (
            <div className="advanced-section">
              {mode === "spawn" ? (
                <label className="field">
                  <span>Worker Title</span>
                  <input value={title} onChange={(e) => setTitle(e.target.value)} />
                </label>
              ) : (
                <>
                  <label className="field">
                    <span>Goal (optional)</span>
                    <input
                      value={goal}
                      onChange={(e) => setGoal(e.target.value)}
                      placeholder="Taken from the original request if empty"
                    />
                  </label>
                  <label className="field">
                    <span>Extra notes (optional)</span>
                    <textarea
                      rows={2}
                      value={summary}
                      onChange={(e) => setSummary(e.target.value)}
                      placeholder="Session history is added automatically"
                    />
                  </label>
                  <label className="field">
                    <span>Decisions (one per line)</span>
                    <textarea
                      rows={2}
                      value={decisions}
                      onChange={(e) => setDecisions(e.target.value)}
                      placeholder="Key constraints or choices"
                    />
                  </label>
                </>
              )}

              <div className="field-row">
                <label className="field">
                  <span>Model (optional)</span>
                  <input
                    value={model}
                    onChange={(e) => setModel(e.target.value)}
                    placeholder="Default for engine"
                  />
                </label>
                {mode === "spawn" ? (
                  <label className="field">
                    <span>Branch (optional)</span>
                    <input
                      value={branch}
                      onChange={(e) => setBranch(e.target.value)}
                      placeholder="auto: saisoe/<slug>"
                    />
                  </label>
                ) : (
                  <label className="field">
                    <span>Provider</span>
                    <input
                      value={provider}
                      onChange={(e) => setProvider(e.target.value)}
                    />
                  </label>
                )}
              </div>

              {mode === "handoff" && agentKind === "claude_bridge" && (
                <label className="field">
                  <span>Runtime</span>
                  <input
                    className="mono"
                    value={targetCommand}
                    onChange={(e) => setTargetCommand(e.target.value)}
                    placeholder="native_glibc"
                  />
                </label>
              )}

              <div className="checkbox-row">
                <label className="check-label">
                  <input
                    type="checkbox"
                    checked={createWorktree}
                    onChange={(e) => setCreateWorktree(e.target.checked)}
                  />
                  <span>New Git worktree</span>
                </label>
                {mode === "handoff" && (
                  <label className="check-label">
                    <input
                      type="checkbox"
                      checked={includeDiff}
                      onChange={(e) => setIncludeDiff(e.target.checked)}
                    />
                    <span>Include git diff</span>
                  </label>
                )}
              </div>
            </div>
          )}

          <div className="modal-footer">
            <button type="button" className="btn-secondary" onClick={onClose}>
              Cancel
            </button>
            <button type="submit" className="btn-primary" disabled={busy}>
              {busy ? "Running…" : mode === "spawn" ? "Spawn" : "Handoff"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
};
