import React, { useEffect, useMemo, useState } from "react";
import {
  ArrowDownToLine,
  ArrowUpFromLine,
  Check,
  Eye,
  FileCode2,
  Folder,
  GitBranch,
  GitCommit,
  GitMerge,
  GitPullRequest,
  MessageSquarePlus,
  Pencil,
  Plus,
  RefreshCw,
  Save,
  Search,
  Sparkles,
  Trash2,
  Undo2,
  X,
} from "lucide-react";
import {
  api,
  BoardDoc,
  FileEntry,
  GitFileStatus,
  GithubIssue,
  Worktree,
} from "../api/client";
import { highlightCodeLine } from "../utils/syntax";
import { MarkdownBody } from "./MarkdownBody";

interface ReviewNote {
  id: string;
  file: string;
  line: number;
  snippet: string;
  note: string;
}

interface DiffFilesPaneProps {
  projectId: string | null;
  worktree: Worktree | null;
  boardTick: number;
  refreshTick: number;
  initialOpenFile?: { path: string; nonce: number } | null;
  requestedTab?: { tab: "diff" | "files" | "board" | "issues"; nonce: number } | null;
  onChangedCount?: (count: number) => void;
  onQuoteToAgent: (snippet: string) => void;
  onStartIssueWorktree?: (issue: GithubIssue) => Promise<void> | void;
  onWorktreeChanged?: () => void;
  onClose?: () => void;
}

function statusBadge(st: string): string {
  switch (st) {
    case "modified":
      return "M";
    case "added":
      return "A";
    case "deleted":
      return "D";
    case "renamed":
      return "R";
    case "untracked":
      return "?";
    default:
      return "•";
  }
}

export const DiffFilesPane: React.FC<DiffFilesPaneProps> = ({
  projectId,
  worktree,
  boardTick,
  refreshTick,
  initialOpenFile,
  requestedTab,
  onChangedCount,
  onQuoteToAgent,
  onStartIssueWorktree,
  onWorktreeChanged,
  onClose,
}) => {
  const [tab, setTab] = useState<"diff" | "files" | "board" | "issues">("diff");
  const [diffText, setDiffText] = useState("");
  const [diffFilterFile, setDiffFilterFile] = useState<string | null>(null);
  const [statusFiles, setStatusFiles] = useState<GitFileStatus[]>([]);
  const [branches, setBranches] = useState<string[]>([]);
  const [currentBranch, setCurrentBranch] = useState("");
  const [commitMsg, setCommitMsg] = useState("");
  const [gitFeedback, setGitFeedback] = useState("");
  const [selectedLine, setSelectedLine] = useState<{ idx: number; text: string } | null>(null);
  const [inlineComment, setInlineComment] = useState("");
  const [reviewQueue, setReviewQueue] = useState<ReviewNote[]>([]);
  const [confirmDiscard, setConfirmDiscard] = useState<string | null>(null);
  const [confirmDeleteWt, setConfirmDeleteWt] = useState(false);

  const [showPrForm, setShowPrForm] = useState(false);
  const [prTitle, setPrTitle] = useState("");
  const [prBody, setPrBody] = useState("");
  const [prDraft, setPrDraft] = useState(false);
  const [prBusy, setPrBusy] = useState(false);
  const [createdPrUrl, setCreatedPrUrl] = useState("");

  const [showNewBranch, setShowNewBranch] = useState(false);
  const [newBranchName, setNewBranchName] = useState("");

  const [files, setFiles] = useState<FileEntry[]>([]);
  const [fileQuery, setFileQuery] = useState("");
  const [selectedFile, setSelectedFile] = useState<string | null>(null);
  const [fileContent, setFileContent] = useState("");
  const [savedFileContent, setSavedFileContent] = useState("");

  const [docs, setDocs] = useState<BoardDoc[]>([]);
  const [activeDoc, setActiveDoc] = useState("BOARD.md");
  const [docDraft, setDocDraft] = useState("");
  const [savedDocContent, setSavedDocContent] = useState("");
  const [boardSavedMsg, setBoardSavedMsg] = useState("");
  const [boardMode, setBoardMode] = useState<"preview" | "edit">("preview");

  const [issues, setIssues] = useState<GithubIssue[]>([]);
  const [issuesAvailable, setIssuesAvailable] = useState(true);
  const [issuesReason, setIssuesReason] = useState("");
  const [issuesLoading, setIssuesLoading] = useState(false);

  const showBanner = (msg: string, ms = 3000) => {
    setGitFeedback(msg);
    window.setTimeout(() => setGitFeedback((cur) => (cur === msg ? "" : cur)), ms);
  };

  const refreshDiff = async (filterPath?: string | null) => {
    if (!worktree) return;
    const targetFilter = filterPath === undefined ? diffFilterFile : filterPath;
    try {
      const [st, d, br] = await Promise.all([
        api.gitStatus(worktree.id),
        api.gitDiff(worktree.id, targetFilter || undefined),
        api.gitBranches(worktree.id).catch(() => ({ current: worktree.branch, branches: [] })),
      ]);
      setStatusFiles(st);
      setDiffText(d.diff || "");
      setCurrentBranch(br.current || worktree.branch);
      setBranches(br.branches || []);
      onChangedCount?.(st.length);
    } catch {
      // ignore transient git errors on non-git dirs
    }
  };

  const refreshFiles = async () => {
    if (!worktree) return;
    try {
      setFiles(await api.listFiles(worktree.id));
    } catch (e: unknown) {
      showBanner(e instanceof Error ? e.message : "Failed to list files");
    }
  };

  const refreshBoard = async () => {
    if (!projectId) return;
    try {
      const list = await api.listBoard(projectId);
      setDocs(list);
      const found = list.find((d) => d.name === activeDoc) || list[0];
      if (found) {
        setActiveDoc(found.name);
        setDocDraft(found.content);
        setSavedDocContent(found.content);
      }
    } catch (e: unknown) {
      setBoardSavedMsg(e instanceof Error ? e.message : "Failed to load board");
    }
  };

  const refreshIssues = async () => {
    if (!worktree) return;
    setIssuesLoading(true);
    try {
      const res = await api.listGithubIssues(worktree.id);
      setIssuesAvailable(res.available);
      setIssuesReason(res.reason || "");
      setIssues(res.issues || []);
    } catch (e: unknown) {
      setIssuesAvailable(false);
      setIssuesReason(e instanceof Error ? e.message : "Failed fetching GitHub issues");
    } finally {
      setIssuesLoading(false);
    }
  };

  useEffect(() => {
    if (requestedTab) {
      setTab(requestedTab.tab);
    }
  }, [requestedTab]);

  useEffect(() => {
    if (tab === "diff") void refreshDiff();
    if (tab === "files") void refreshFiles();
    if (tab === "board") void refreshBoard();
    if (tab === "issues") void refreshIssues();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tab, worktree?.id, projectId]);

  useEffect(() => {
    void refreshDiff();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [refreshTick, worktree?.id]);

  useEffect(() => {
    if (tab === "board") void refreshBoard();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [boardTick]);

  useEffect(() => {
    if (!initialOpenFile || !worktree) return;
    setTab("files");
    api
      .readFile(worktree.id, initialOpenFile.path)
      .then((res) => {
        setSelectedFile(res.path);
        setFileContent(res.content);
        setSavedFileContent(res.content);
      })
      .catch((e: unknown) => {
        showBanner(e instanceof Error ? e.message : `Failed opening ${initialOpenFile.path}`);
      });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [initialOpenFile?.nonce, worktree?.id]);

  const handleOpenFile = async (entry: FileEntry) => {
    if (!worktree || entry.is_dir) return;
    try {
      const res = await api.readFile(worktree.id, entry.path);
      setSelectedFile(res.path);
      setFileContent(res.content);
      setSavedFileContent(res.content);
    } catch (e: unknown) {
      showBanner(e instanceof Error ? e.message : `Failed to open ${entry.path}`);
    }
  };

  const handleSaveFile = async () => {
    if (!worktree || !selectedFile) return;
    try {
      await api.writeFile(worktree.id, selectedFile, fileContent);
      setSavedFileContent(fileContent);
      showBanner(`Saved ${selectedFile}`, 2400);
    } catch (e: unknown) {
      showBanner(e instanceof Error ? e.message : `Failed to save ${selectedFile}`);
    }
  };

  const handleToggleStage = async (file: GitFileStatus) => {
    if (!worktree) return;
    try {
      if (file.staged) {
        await api.gitUnstage(worktree.id, file.path);
      } else {
        await api.gitStage(worktree.id, file.path);
      }
      await refreshDiff();
    } catch (e: unknown) {
      showBanner(e instanceof Error ? e.message : "Failed updating stage");
    }
  };

  const handleDiscard = async (filePath: string) => {
    if (!worktree) return;
    try {
      await api.gitDiscard(worktree.id, filePath);
      setConfirmDiscard(null);
      if (diffFilterFile === filePath) setDiffFilterFile(null);
      showBanner(`Discarded ${filePath}`);
      await refreshDiff(diffFilterFile === filePath ? null : undefined);
    } catch (e: unknown) {
      showBanner(e instanceof Error ? e.message : "Discard failed");
    }
  };

  const handleDraftCommit = async () => {
    if (!worktree) return;
    try {
      const res = await api.gitDraftCommit(worktree.id);
      setCommitMsg(res.message);
      showBanner("Drafted commit message.");
    } catch (e: unknown) {
      showBanner(e instanceof Error ? e.message : "Draft failed");
    }
  };

  const stagedCount = statusFiles.filter((f) => f.staged).length;

  const handleCommit = async () => {
    if (!worktree || !commitMsg.trim()) return;
    try {
      await api.gitCommit(worktree.id, commitMsg.trim(), { staged_only: stagedCount > 0 });
      setCommitMsg("");
      showBanner(stagedCount > 0 ? "Committed staged changes." : "Committed all changes.");
      await refreshDiff();
    } catch (e: unknown) {
      showBanner(e instanceof Error ? e.message : "Commit failed");
    }
  };

  const handleMerge = async () => {
    if (!worktree || worktree.is_main) return;
    try {
      await api.gitMerge(worktree.id);
      showBanner(`Merged ${worktree.branch} into main.`);
      await refreshDiff();
    } catch (e: unknown) {
      showBanner(e instanceof Error ? e.message : "Merge failed");
    }
  };

  const handleCheckout = async (branch: string, create = false) => {
    if (!worktree || !branch.trim()) return;
    try {
      const res = await api.gitCheckout(worktree.id, branch.trim(), create);
      setCurrentBranch(res.branch);
      setShowNewBranch(false);
      setNewBranchName("");
      showBanner(`Switched to ${res.branch}`);
      onWorktreeChanged?.();
      await refreshDiff();
    } catch (e: unknown) {
      showBanner(e instanceof Error ? e.message : "Checkout failed");
    }
  };

  const handlePull = async () => {
    if (!worktree) return;
    try {
      await api.gitPull(worktree.id);
      showBanner("Pulled latest changes.");
      await refreshDiff();
    } catch (e: unknown) {
      showBanner(e instanceof Error ? e.message : "Pull failed");
    }
  };

  const handlePush = async () => {
    if (!worktree) return;
    try {
      await api.gitPush(worktree.id, false);
      showBanner("Pushed branch.");
    } catch {
      try {
        await api.gitPush(worktree.id, true);
        showBanner(`Pushed & tracked ${currentBranch}.`);
      } catch (e2: unknown) {
        showBanner(e2 instanceof Error ? e2.message : "Push failed");
      }
    }
  };

  const handleDeleteWorktree = async () => {
    if (!worktree || worktree.is_main) return;
    try {
      await api.deleteWorktree(worktree.id);
      setConfirmDeleteWt(false);
      showBanner(`Deleted worktree ${worktree.name}.`);
      onWorktreeChanged?.();
    } catch (e: unknown) {
      showBanner(e instanceof Error ? e.message : "Failed deleting worktree");
    }
  };

  const handleCreatePr = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!worktree || !prTitle.trim()) return;
    setPrBusy(true);
    try {
      const res = await api.createGithubPr(worktree.id, {
        title: prTitle.trim(),
        body: prBody.trim(),
        draft: prDraft,
      });
      setCreatedPrUrl(res.url || "");
      setShowPrForm(false);
      setPrTitle("");
      setPrBody("");
      showBanner("Pull Request created.");
    } catch (err: unknown) {
      showBanner(err instanceof Error ? err.message : "PR creation failed");
    } finally {
      setPrBusy(false);
    }
  };

  const handleQueueReviewNote = (lineIdx: number, lineText: string) => {
    const note = inlineComment.trim() || "Please review this line.";
    setReviewQueue((prev) => [
      ...prev,
      {
        id: `${Date.now()}-${Math.random().toString(16).slice(2, 6)}`,
        file: diffFilterFile || "diff",
        line: lineIdx + 1,
        snippet: lineText,
        note,
      },
    ]);
    setInlineComment("");
    setSelectedLine(null);
  };

  const handleSendReviewQueue = () => {
    if (reviewQueue.length === 0) return;
    const formatted = reviewQueue
      .map(
        (n, i) =>
          `${i + 1}. \`${n.file}\` (line ${n.line}): ${n.note}\n\`\`\`diff\n${n.snippet}\n\`\`\``
      )
      .join("\n\n");
    onQuoteToAgent(`Review notes (${reviewQueue.length}):\n\n${formatted}`);
    setReviewQueue([]);
  };

  const handleSaveBoard = async () => {
    if (!projectId) return;
    try {
      await api.writeBoard(projectId, activeDoc, docDraft, false);
      setSavedDocContent(docDraft);
      setBoardSavedMsg("Saved");
      window.setTimeout(() => setBoardSavedMsg((cur) => (cur === "Saved" ? "" : cur)), 2000);
    } catch (e: unknown) {
      setBoardSavedMsg(e instanceof Error ? e.message : "Failed to save board");
    }
  };

  const filteredFiles = useMemo(() => {
    const q = fileQuery.trim().toLowerCase();
    if (!q) return files;
    return files.filter((f) => f.path.toLowerCase().includes(q));
  }, [files, fileQuery]);

  const fileDirty = selectedFile !== null && fileContent !== savedFileContent;
  const boardDirty = docDraft !== savedDocContent;
  const diffLines = diffText ? diffText.split("\n") : [];
  const diffLang = useMemo(() => {
    const ext = (diffFilterFile || "").split(".").pop()?.toLowerCase() || "";
    return ext;
  }, [diffFilterFile]);

  return (
    <aside className="inspector">
      <div className="inspector-tabs">
        <button className={tab === "diff" ? "active" : ""} onClick={() => setTab("diff")}>
          Changes {statusFiles.length > 0 && <span className="pill-count">{statusFiles.length}</span>}
        </button>
        <button className={tab === "files" ? "active" : ""} onClick={() => setTab("files")}>
          Files
        </button>
        <button className={tab === "board" ? "active" : ""} onClick={() => setTab("board")}>
          Board
        </button>
        <button className={tab === "issues" ? "active" : ""} onClick={() => setTab("issues")}>
          Issues
        </button>
        <div className="inspector-tab-actions ml-auto">
          <button
            type="button"
            className="icon-btn"
            onClick={() => {
              if (tab === "diff") void refreshDiff();
              if (tab === "files") void refreshFiles();
              if (tab === "board") void refreshBoard();
              if (tab === "issues") void refreshIssues();
            }}
            title="Refresh"
            aria-label="Refresh inspector"
          >
            <RefreshCw size={15} />
          </button>
          {onClose && (
            <button
              type="button"
              className="icon-btn"
              onClick={onClose}
              title="Close panel"
              aria-label="Close changes panel"
            >
              <X size={17} />
            </button>
          )}
        </div>
      </div>

      {gitFeedback && <div className="inspector-banner">{gitFeedback}</div>}

      {tab === "diff" && (
        <div className="inspector-body">
          {!worktree ? (
            <div className="muted-empty">No workspace open.</div>
          ) : (
            <>
              <div className="diff-meta-bar git-toolbar">
                <div className="branch-select-wrap">
                  <GitBranch size={13} className="muted-icon" />
                  <select
                    className="branch-select mono"
                    aria-label="Branch"
                    value={currentBranch || worktree.branch}
                    onChange={(e) => {
                      if (e.target.value === "__new__") {
                        setShowNewBranch(true);
                      } else {
                        void handleCheckout(e.target.value, false);
                      }
                    }}
                  >
                    {!branches.includes(currentBranch || worktree.branch) && (
                      <option value={currentBranch || worktree.branch}>
                        {currentBranch || worktree.branch}
                      </option>
                    )}
                    {branches.map((b) => (
                      <option key={b} value={b}>
                        {b}
                      </option>
                    ))}
                    <option value="__new__">+ New branch…</option>
                  </select>
                </div>
                <div className="git-action-btns">
                  <button className="icon-btn" onClick={() => void handlePull()} title="Git Pull" aria-label="Pull">
                    <ArrowDownToLine size={14} />
                  </button>
                  <button className="icon-btn" onClick={() => void handlePush()} title="Git Push" aria-label="Push">
                    <ArrowUpFromLine size={14} />
                  </button>
                  <button
                    className={`icon-btn ${showPrForm ? "active" : ""}`}
                    onClick={() => {
                      setShowPrForm((v) => !v);
                      if (!prTitle && commitMsg) setPrTitle(commitMsg);
                    }}
                    title="Create GitHub PR"
                    aria-label="Create Pull Request"
                  >
                    <GitPullRequest size={14} />
                  </button>
                  {!worktree.is_main && (
                    <>
                      <button className="btn-sm btn-secondary" onClick={() => void handleMerge()} title="Merge into main">
                        <GitMerge size={12} /> Merge
                      </button>
                      <button
                        className="icon-btn"
                        onClick={() => setConfirmDeleteWt((v) => !v)}
                        title="Delete worktree"
                        aria-label="Delete worktree"
                      >
                        <Trash2 size={13} />
                      </button>
                    </>
                  )}
                </div>
              </div>

              {confirmDeleteWt && !worktree.is_main && (
                <div className="inline-confirm-bar">
                  <span>Delete worktree {worktree.name}?</span>
                  <button className="btn-sm btn-secondary" onClick={() => setConfirmDeleteWt(false)}>Cancel</button>
                  <button className="btn-sm btn-primary" onClick={() => void handleDeleteWorktree()}>Delete</button>
                </div>
              )}

              {showNewBranch && (
                <div className="commit-box">
                  <input
                    className="input-sm mono"
                    placeholder="feat/new-branch"
                    value={newBranchName}
                    onChange={(e) => setNewBranchName(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") void handleCheckout(newBranchName, true);
                    }}
                    autoFocus
                  />
                  <button className="btn-sm btn-primary" onClick={() => void handleCheckout(newBranchName, true)}>
                    <Plus size={12} /> Create
                  </button>
                  <button className="icon-btn" onClick={() => setShowNewBranch(false)} aria-label="Cancel">
                    <X size={14} />
                  </button>
                </div>
              )}

              {showPrForm && (
                <form className="pr-inline-form" onSubmit={handleCreatePr}>
                  <input
                    className="input-sm"
                    placeholder="PR title"
                    value={prTitle}
                    onChange={(e) => setPrTitle(e.target.value)}
                    required
                  />
                  <textarea
                    className="pr-body-input"
                    rows={3}
                    placeholder="Summary of changes…"
                    value={prBody}
                    onChange={(e) => setPrBody(e.target.value)}
                  />
                  <div className="pr-form-footer">
                    <label className="check-label">
                      <input type="checkbox" checked={prDraft} onChange={(e) => setPrDraft(e.target.checked)} />
                      <span>Draft</span>
                    </label>
                    <button type="submit" className="btn-sm btn-primary" disabled={prBusy || !prTitle.trim()}>
                      <GitPullRequest size={12} /> {prBusy ? "Creating…" : "Create PR"}
                    </button>
                  </div>
                </form>
              )}

              {createdPrUrl && (
                <div className="inspector-banner pr-link-banner">
                  <a href={createdPrUrl} target="_blank" rel="noopener noreferrer" className="md-link truncate">
                    {createdPrUrl}
                  </a>
                  <button className="icon-btn" onClick={() => setCreatedPrUrl("")} aria-label="Dismiss PR link">
                    <X size={13} />
                  </button>
                </div>
              )}

              {statusFiles.length > 0 && (
                <div className="changed-files-list">
                  {statusFiles.map((f) => (
                    <div
                      key={f.path}
                      className={`changed-file-row ${diffFilterFile === f.path ? "active" : ""}`}
                    >
                      <button
                        type="button"
                        className={`stage-check ${f.staged ? "checked" : ""}`}
                        onClick={() => void handleToggleStage(f)}
                        title={f.staged ? "Unstage file" : "Stage file"}
                        aria-label={f.staged ? `Unstage ${f.path}` : `Stage ${f.path}`}
                      >
                        {f.staged && <Check size={10} />}
                      </button>
                      <button
                        type="button"
                        className="changed-file-name mono truncate"
                        onClick={() => {
                          const next = diffFilterFile === f.path ? null : f.path;
                          setDiffFilterFile(next);
                          void refreshDiff(next);
                        }}
                        title="Filter diff to this file"
                      >
                        {f.path}
                      </button>
                      <span className={`git-badge git-${f.status}`}>{statusBadge(f.status)}</span>
                      {confirmDiscard === f.path ? (
                        <button
                          type="button"
                          className="btn-xs btn-primary"
                          onClick={() => void handleDiscard(f.path)}
                        >
                          Discard?
                        </button>
                      ) : (
                        <button
                          type="button"
                          className="icon-btn"
                          onClick={() => setConfirmDiscard(f.path)}
                          title="Discard changes"
                          aria-label={`Discard ${f.path}`}
                        >
                          <Undo2 size={12} />
                        </button>
                      )}
                    </div>
                  ))}
                </div>
              )}

              {statusFiles.length > 0 && (
                <div className="commit-box">
                  <input
                    className="input-sm"
                    placeholder={stagedCount > 0 ? `Commit ${stagedCount} staged…` : "Commit message…"}
                    value={commitMsg}
                    onChange={(e) => setCommitMsg(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") void handleCommit();
                    }}
                  />
                  <button
                    type="button"
                    className="icon-btn"
                    onClick={() => void handleDraftCommit()}
                    title="Draft commit message"
                    aria-label="Draft commit message"
                  >
                    <Sparkles size={14} />
                  </button>
                  <button
                    className="btn-sm btn-primary"
                    onClick={() => void handleCommit()}
                    disabled={!commitMsg.trim()}
                  >
                    <GitCommit size={13} /> Commit
                  </button>
                </div>
              )}

              {reviewQueue.length > 0 && (
                <div className="review-queue-bar">
                  <span>Review notes ({reviewQueue.length})</span>
                  <div className="git-action-btns">
                    <button className="btn-xs btn-secondary" onClick={() => setReviewQueue([])}>
                      Clear
                    </button>
                    <button className="btn-xs btn-primary" onClick={handleSendReviewQueue}>
                      Send All
                    </button>
                  </div>
                </div>
              )}

              {diffLines.length === 0 ? (
                <div className="muted-empty">No uncommitted changes yet.</div>
              ) : (
                <div className="diff-view">
                  {diffLines.map((line, idx) => {
                    const cls =
                      line.startsWith("+") && !line.startsWith("+++")
                        ? "add"
                        : line.startsWith("-") && !line.startsWith("---")
                        ? "del"
                        : line.startsWith("@@")
                        ? "hunk"
                        : line.startsWith("diff --git")
                        ? "file"
                        : "";
                    const isCodeLine = cls === "add" || cls === "del" || cls === "";
                    const prefixChar = (cls === "add" || cls === "del") ? line[0] : "";
                    const bodyLine = prefixChar ? line.slice(1) : line;
                    return (
                      <div key={idx}>
                        <div
                          className={`diff-line ${cls}`}
                          onClick={() => setSelectedLine({ idx, text: line })}
                          title="Tap to comment or queue review note"
                        >
                          <span className="diff-ln">{idx + 1}</span>
                          <span className="diff-code">
                            {prefixChar}
                            {isCodeLine && diffLang ? (
                              highlightCodeLine(bodyLine, diffLang).map((tok, j) =>
                                tok.kind === "plain" ? (
                                  tok.text
                                ) : (
                                  <span key={j} className={`tok-${tok.kind}`}>
                                    {tok.text}
                                  </span>
                                )
                              )
                            ) : (
                              bodyLine || " "
                            )}
                          </span>
                        </div>
                        {selectedLine?.idx === idx && (
                          <div className="inline-comment-box">
                            <input
                              className="input-sm"
                              placeholder="Review note for agent…"
                              value={inlineComment}
                              onChange={(e) => setInlineComment(e.target.value)}
                              onKeyDown={(e) => {
                                if (e.key === "Enter") handleQueueReviewNote(idx, line);
                              }}
                              autoFocus
                            />
                            <button
                              className="btn-sm btn-secondary"
                              onClick={() => handleQueueReviewNote(idx, line)}
                            >
                              Queue
                            </button>
                            <button
                              className="btn-sm btn-primary"
                              onClick={() => {
                                const note = inlineComment.trim() || "Please review this line.";
                                onQuoteToAgent(
                                  `Regarding diff line ${idx + 1}:\n\`\`\`diff\n${line}\n\`\`\`\n${note}`
                                );
                                setInlineComment("");
                                setSelectedLine(null);
                              }}
                            >
                              <MessageSquarePlus size={13} /> Send
                            </button>
                          </div>
                        )}
                      </div>
                    );
                  })}
                </div>
              )}
            </>
          )}
        </div>
      )}

      {tab === "files" && (
        <div className="inspector-body files-split">
          <div className="file-search-bar">
            <Search size={13} className="muted-icon" />
            <input
              className="file-search-input"
              placeholder="Filter files…"
              value={fileQuery}
              onChange={(e) => setFileQuery(e.target.value)}
            />
          </div>
          <div className="file-list">
            {filteredFiles.length === 0 ? (
              <div className="muted-empty">No matching files.</div>
            ) : (
              filteredFiles.map((f) => (
                <button
                  key={f.path}
                  className={`file-row ${selectedFile === f.path ? "active" : ""}`}
                  onClick={() => void handleOpenFile(f)}
                >
                  {f.is_dir ? <Folder size={13} /> : <FileCode2 size={13} />}
                  <span className="mono truncate">{f.path}</span>
                </button>
              ))
            )}
          </div>
          {selectedFile && (
            <div className="file-editor">
              <div className="file-editor-head">
                <span className="mono truncate">{selectedFile}</span>
                <button className="btn-sm btn-primary" onClick={() => void handleSaveFile()}>
                  {fileDirty && <span className="dirty-dot" aria-label="Unsaved changes" />}
                  <Save size={13} /> {fileDirty ? "Save*" : "Save"}
                </button>
              </div>
              <textarea
                className="code-textarea"
                value={fileContent}
                onChange={(e) => setFileContent(e.target.value)}
                spellCheck={false}
              />
            </div>
          )}
        </div>
      )}

      {tab === "board" && (
        <div className="inspector-body board-panel">
          <div className="board-doc-tabs">
            <div className="board-doc-list">
              {docs.map((d) => (
                <button
                  key={d.name}
                  className={`doc-tab ${activeDoc === d.name ? "active" : ""}`}
                  onClick={() => {
                    setActiveDoc(d.name);
                    setDocDraft(d.content);
                    setSavedDocContent(d.content);
                  }}
                >
                  {d.name}
                </button>
              ))}
            </div>
            <div className="segmented board-mode-toggle">
              <button
                type="button"
                className={boardMode === "preview" ? "active" : ""}
                onClick={() => setBoardMode("preview")}
                title="Preview formatted Markdown"
              >
                <Eye size={12} /> Preview
              </button>
              <button
                type="button"
                className={boardMode === "edit" ? "active" : ""}
                onClick={() => setBoardMode("edit")}
                title="Edit raw Markdown"
              >
                <Pencil size={12} /> Edit
              </button>
            </div>
          </div>
          {boardMode === "preview" ? (
            <div className="board-preview">
              <MarkdownBody text={docDraft || "_No content yet. Switch to Edit to add context._"} />
            </div>
          ) : (
            <textarea
              className="code-textarea board-textarea"
              value={docDraft}
              onChange={(e) => setDocDraft(e.target.value)}
              placeholder="Shared project context visible to all connected agents…"
            />
          )}
          <div className="board-footer">
            <span className="muted-label">
              {boardSavedMsg || (boardDirty ? "Unsaved changes" : "Stored in .saisoe/context/")}
            </span>
            <button className="btn-sm btn-primary" onClick={() => void handleSaveBoard()}>
              <Save size={13} /> {boardDirty ? `Save* ${activeDoc}` : `Save ${activeDoc}`}
            </button>
          </div>
        </div>
      )}

      {tab === "issues" && (
        <div className="inspector-body">
          {issuesLoading ? (
            <div className="muted-empty">Loading GitHub issues…</div>
          ) : !issuesAvailable ? (
            <div className="muted-empty">
              {issuesReason || "GitHub CLI (gh) is unavailable or not signed in."}
            </div>
          ) : issues.length === 0 ? (
            <div className="muted-empty">No open GitHub issues.</div>
          ) : (
            <div className="issues-list">
              {issues.map((issue) => (
                <div key={issue.number} className="issue-card">
                  <div className="issue-card-head">
                    <span className="mono-badge">#{issue.number}</span>
                    <span className="issue-title">{issue.title}</span>
                  </div>
                  {issue.labels && issue.labels.length > 0 && (
                    <div className="issue-labels">
                      {issue.labels.slice(0, 3).map((lb) => (
                        <span key={lb.name} className="issue-label-pill">
                          {lb.name}
                        </span>
                      ))}
                    </div>
                  )}
                  <div className="issue-actions">
                    <a
                      href={issue.url}
                      target="_blank"
                      rel="noopener noreferrer"
                      className="btn-xs btn-secondary"
                    >
                      Open
                    </a>
                    {onStartIssueWorktree && (
                      <button
                        type="button"
                        className="btn-xs btn-primary"
                        onClick={() => void onStartIssueWorktree(issue)}
                      >
                        Work on Issue
                      </button>
                    )}
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>
      )}
    </aside>
  );
};
