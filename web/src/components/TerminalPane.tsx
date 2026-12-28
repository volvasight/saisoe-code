import React, { useEffect, useRef, useState } from "react";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import {
  ChevronDown,
  ClipboardPaste,
  Loader2,
  Minus,
  Play,
  Plus,
  RefreshCw,
  TerminalSquare,
} from "lucide-react";
import { api, NativeEngineStatus, ResolvedTheme, Session, wsUrl } from "../api/client";
import { NATIVE_ENGINE_SPECS } from "../api/engines";
import { BottomSheet, SheetOptionRow, SheetSectionLabel } from "./BottomSheet";

interface TerminalPaneProps {
  session: Session | null;
  worktreePath: string | null;
  theme: ResolvedTheme;
  engines?: NativeEngineStatus[];
  opencodeAvailable: boolean;
  nativeClaudeInstalled: boolean;
  nativeAgyInstalled: boolean;
  nativeCodexInstalled: boolean;
  attaching?: boolean;
  attachError?: string | null;
  onResumeSessionTui?: () => void;
  onOpenClaudeSettings?: () => void;
  onOpenEnginesSettings?: () => void;
  onRegisterOverlayCloser?: (fn: (() => boolean) | null) => void;
  onPtyAttached: (sessionId: string, ptyId: string) => void;
  onError?: (msg: string) => void;
  visible: boolean;
}

const FONT_SIZE_KEY = "saisoe_term_font_size";

const DARK_TERM_THEME = {
  background: "#111112",
  foreground: "#ECECEE",
  cursor: "#FFFFFF",
  selectionBackground: "rgba(255, 255, 255, 0.22)",
  black: "#18181A",
  red: "#EF4444",
  green: "#22C55E",
  yellow: "#EAB308",
  blue: "#3B82F6",
  magenta: "#A855F7",
  cyan: "#14B8A6",
  white: "#E5E5E7",
};

const LIGHT_TERM_THEME = {
  background: "#FAFAFA",
  foreground: "#18181B",
  cursor: "#111112",
  selectionBackground: "rgba(0, 0, 0, 0.16)",
  black: "#18181B",
  red: "#DC2626",
  green: "#16A34A",
  yellow: "#CA8A04",
  blue: "#2563EB",
  magenta: "#9333EA",
  cyan: "#0D9488",
  white: "#F4F4F5",
};

function readInitialFontSize(): number {
  try {
    const raw = Number(localStorage.getItem(FONT_SIZE_KEY));
    if (Number.isFinite(raw) && raw >= 11 && raw <= 18) return raw;
  } catch {
    // ignore storage errors
  }
  return 13;
}

export const TerminalPane: React.FC<TerminalPaneProps> = ({
  session,
  worktreePath,
  theme,
  engines,
  opencodeAvailable,
  nativeClaudeInstalled,
  nativeAgyInstalled,
  nativeCodexInstalled,
  attaching,
  attachError,
  onResumeSessionTui,
  onOpenClaudeSettings,
  onOpenEnginesSettings,
  onRegisterOverlayCloser,
  onPtyAttached,
  onError,
  visible,
}) => {
  const containerRef = useRef<HTMLDivElement>(null);
  const termRef = useRef<Terminal | null>(null);
  const fitRef = useRef<FitAddon | null>(null);
  const wsRef = useRef<WebSocket | null>(null);
  const ctrlRef = useRef(false);
  const altRef = useRef(false);

  const [ctrlActive, setCtrlActive] = useState(false);
  const [altActive, setAltActive] = useState(false);
  const [connected, setConnected] = useState(false);
  const [stopped, setStopped] = useState(false);
  const [busy, setBusy] = useState(false);
  const [launcherOpen, setLauncherOpen] = useState(false);
  const [reconnectTick, setReconnectTick] = useState(0);
  const [fontSize, setFontSize] = useState<number>(readInitialFontSize);
  const [activePtyId, setActivePtyId] = useState<string | null>(session?.pty_id || null);

  useEffect(() => {
    ctrlRef.current = ctrlActive;
  }, [ctrlActive]);

  useEffect(() => {
    altRef.current = altActive;
  }, [altActive]);

  useEffect(() => {
    setActivePtyId(session?.pty_id || null);
  }, [session?.id, session?.pty_id]);

  useEffect(() => {
    if (!onRegisterOverlayCloser) return;
    onRegisterOverlayCloser(() => {
      if (launcherOpen) {
        setLauncherOpen(false);
        return true;
      }
      return false;
    });
    return () => onRegisterOverlayCloser(null);
  }, [launcherOpen, onRegisterOverlayCloser]);

  // Update xterm colors dynamically when theme changes without dropping the PTY WebSocket.
  useEffect(() => {
    if (termRef.current) {
      termRef.current.options.theme = theme === "light" ? LIGHT_TERM_THEME : DARK_TERM_THEME;
    }
  }, [theme]);

  const applyModifiers = (raw: string): string => {
    let data = raw;
    if (ctrlRef.current && data.length === 1) {
      const code = data.toUpperCase().charCodeAt(0);
      if (code >= 64 && code <= 95) {
        data = String.fromCharCode(code - 64);
      }
      ctrlRef.current = false;
      setCtrlActive(false);
    } else if (altRef.current && data.length > 0) {
      data = "\x1b" + data;
      altRef.current = false;
      setAltActive(false);
    }
    return data;
  };

  const sendData = (raw: string) => {
    const data = applyModifiers(raw);
    const ws = wsRef.current;
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ type: "input", data }));
    }
    termRef.current?.focus();
  };

  const adjustFontSize = (delta: number) => {
    setFontSize((prev) => {
      const next = Math.max(11, Math.min(18, prev + delta));
      try {
        localStorage.setItem(FONT_SIZE_KEY, String(next));
      } catch {
        // ignore
      }
      return next;
    });
  };

  useEffect(() => {
    const term = termRef.current;
    const fit = fitRef.current;
    const ws = wsRef.current;
    if (!term || !fit) return;
    term.options.fontSize = fontSize;
    try {
      fit.fit();
      if (ws && ws.readyState === WebSocket.OPEN) {
        ws.send(JSON.stringify({ type: "resize", rows: term.rows, cols: term.cols }));
      }
    } catch {
      // ignore hidden container
    }
  }, [fontSize]);

  useEffect(() => {
    setStopped(false);
    if (!containerRef.current || !activePtyId) return;

    const term = new Terminal({
      cursorBlink: true,
      fontSize,
      fontFamily: "'JetBrains Mono', 'Noto Sans Symbols 2', ui-monospace, Menlo, monospace",
      theme: theme === "light" ? LIGHT_TERM_THEME : DARK_TERM_THEME,
      scrollback: 5000,
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(containerRef.current);
    fit.fit();
    termRef.current = term;
    fitRef.current = fit;

    const ws = new WebSocket(wsUrl(`/ws/pty/${encodeURIComponent(activePtyId)}`));
    ws.binaryType = "arraybuffer";
    wsRef.current = ws;

    const sendResize = () => {
      if (ws.readyState === WebSocket.OPEN) {
        ws.send(JSON.stringify({ type: "resize", rows: term.rows, cols: term.cols }));
      }
    };

    ws.onopen = () => {
      setConnected(true);
      fit.fit();
      sendResize();
    };
    ws.onmessage = (ev) => {
      if (ev.data instanceof ArrayBuffer) {
        term.write(new Uint8Array(ev.data));
      } else if (typeof ev.data === "string") {
        try {
          const parsed = JSON.parse(ev.data);
          if (parsed.type === "exit") {
            // Without an exit code the process was closed from outside, e.g. by a chat message.
            term.writeln(
              parsed.code == null
                ? "\r\n[terminal closed]"
                : `\r\n[process exited with code ${parsed.code}]`
            );
            setStopped(parsed.code == null);
            setConnected(false);
            return;
          }
          if (parsed.type === "status") return;
        } catch {
          // plain text frame
        }
        term.write(ev.data);
      }
    };
    ws.onclose = () => setConnected(false);

    const dataSub = term.onData((d) => {
      if (ws.readyState === WebSocket.OPEN) {
        const transformed = applyModifiers(d);
        ws.send(JSON.stringify({ type: "input", data: transformed }));
      }
    });

    const ro = new ResizeObserver(() => {
      try {
        fit.fit();
        sendResize();
      } catch {
        // ignore hidden container
      }
    });
    ro.observe(containerRef.current);

    return () => {
      ro.disconnect();
      dataSub.dispose();
      ws.close();
      term.dispose();
      wsRef.current = null;
      termRef.current = null;
    };
    // fontSize and theme update live in separate effects without reconnecting the PTY socket.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activePtyId, reconnectTick]);

  useEffect(() => {
    if (visible && fitRef.current) {
      window.setTimeout(() => {
        try {
          fitRef.current?.fit();
          const term = termRef.current;
          const ws = wsRef.current;
          if (term && ws && ws.readyState === WebSocket.OPEN) {
            ws.send(JSON.stringify({ type: "resize", rows: term.rows, cols: term.cols }));
          }
        } catch {
          // ignore
        }
      }, 60);
    }
  }, [visible]);

  const openEngines = () => {
    if (onOpenEnginesSettings) onOpenEnginesSettings();
    else onOpenClaudeSettings?.();
  };

  const startPty = async (command?: string) => {
    setLauncherOpen(false);
    setBusy(true);
    try {
      const res = await api.spawnPty(command, worktreePath || undefined, session?.id);
      setActivePtyId(res.id);
      setReconnectTick((t) => t + 1);
      if (session) {
        onPtyAttached(session.id, res.id);
      }
    } catch (e: unknown) {
      const msg = e instanceof Error ? e.message : "Failed to launch terminal PTY";
      onError?.(msg);
    } finally {
      setBusy(false);
    }
  };

  const isCliReady = (kind: string): boolean => {
    const found = engines?.find((e) => e.agent_kind === kind);
    if (found) return found.installed;
    if (kind === "claude_bridge") return nativeClaudeInstalled;
    if (kind === "open_code_acp") return opencodeAvailable;
    if (kind === "agy_cli") return nativeAgyInstalled;
    if (kind === "codex_cli") return nativeCodexInstalled;
    return false;
  };

  const launchCliEngine = async (tuiCmd: string, ready: boolean) => {
    if (!ready) {
      setLauncherOpen(false);
      openEngines();
      return;
    }
    await startPty(tuiCmd);
  };

  const sortedLaunchEngines = [...NATIVE_ENGINE_SPECS]
    .map((s) => ({ spec: s, ready: isCliReady(s.kind) }))
    .sort((a, b) => Number(b.ready) - Number(a.ready));

  const pasteClipboard = async () => {
    try {
      const txt = await navigator.clipboard.readText();
      if (txt) sendData(txt);
    } catch {
      onError?.("Clipboard access denied by WebView");
    }
  };

  const launcherSheet = (
    <BottomSheet
      open={launcherOpen}
      title="Launch Terminal"
      subtitle={worktreePath || "Active workspace"}
      onClose={() => setLauncherOpen(false)}
    >
      {onResumeSessionTui && session && (
        <SheetOptionRow
          icon={<Play size={16} />}
          label="Resume session TUI"
          description={`Attach to "${session.title}"`}
          onClick={() => {
            setLauncherOpen(false);
            onResumeSessionTui();
          }}
        />
      )}
      <SheetSectionLabel>Shell &amp; Native CLIs (12)</SheetSectionLabel>
      <SheetOptionRow
        icon={<TerminalSquare size={16} />}
        label="Shell"
        description="Interactive native shell"
        onClick={() => void startPty()}
      />
      {sortedLaunchEngines.map(({ spec, ready }) => (
        <SheetOptionRow
          key={spec.id}
          label={spec.label}
          description={ready ? `${spec.meta} · ${spec.tuiCommand}` : "Tap to install in Engines"}
          badge={ready ? "Ready" : "Setup"}
          badgeTone={ready ? "ok" : "muted"}
          onClick={() => void launchCliEngine(spec.tuiCommand, ready)}
        />
      ))}
    </BottomSheet>
  );

  const chatWorking = session?.status === "working" || session?.status === "blocked";
  const notice =
    attachError ||
    (stopped && chatWorking
      ? "Chat is now running this agent, so its terminal was closed. The conversation continues in chat."
      : stopped
        ? "This terminal was closed. The conversation is saved."
        : null);

  if (!activePtyId) {
    if (attaching) {
      return (
        <div className="pane-empty">
          <Loader2 size={24} className="muted-icon spin" />
          <h3>Attaching terminal…</h3>
        </div>
      );
    }
    return (
      <div className="pane-empty">
        <TerminalSquare size={26} className="muted-icon" />
        <h3>Terminal</h3>
        <p>{attachError || "Launch a shell or native CLI in your workspace."}</p>
        <div className="term-empty-actions">
          {onResumeSessionTui && session && (
            <button className="btn-primary" onClick={onResumeSessionTui} disabled={busy}>
              <Play size={14} /> Resume TUI
            </button>
          )}
          <button className="btn-secondary" onClick={() => setLauncherOpen(true)} disabled={busy}>
            Launch <ChevronDown size={14} />
          </button>
        </div>
        {launcherSheet}
      </div>
    );
  }

  return (
    <div className="terminal-pane">
      <div className="terminal-status-bar">
        <div className="term-meta">
          <span className={`status-dot ${connected ? "status-done" : "status-idle"}`} />
          <span className={`term-state ${connected ? "live" : ""}`}>
            {connected ? "Live" : "Exited"}
          </span>
        </div>

        <div className="spacer" />

        <div className="term-actions">
          <button
            type="button"
            className="btn-sm btn-secondary term-launch-btn"
            onClick={() => setLauncherOpen(true)}
            disabled={busy || attaching}
          >
            <Play size={12} /> Launch <ChevronDown size={12} />
          </button>
          <button
            type="button"
            className="icon-btn"
            onClick={() => adjustFontSize(-1)}
            title={`Decrease font size (${fontSize}px)`}
            aria-label="Decrease terminal font size"
          >
            <Minus size={14} />
          </button>
          <button
            type="button"
            className="icon-btn"
            onClick={() => adjustFontSize(1)}
            title={`Increase font size (${fontSize}px)`}
            aria-label="Increase terminal font size"
          >
            <Plus size={14} />
          </button>
          <button type="button" className="icon-btn" onClick={pasteClipboard} title="Paste">
            <ClipboardPaste size={15} />
          </button>
          <button
            type="button"
            className="icon-btn"
            onClick={() => setReconnectTick((t) => t + 1)}
            title="Reconnect WebSocket"
            aria-label="Reconnect terminal"
          >
            <RefreshCw size={15} />
          </button>
        </div>
      </div>
      {notice && !attaching && (
        <div className="term-notice" role="status">
          <span>{notice}</span>
          {onResumeSessionTui && session && !chatWorking && (
            <button type="button" className="btn-sm btn-secondary" onClick={onResumeSessionTui}>
              Reopen
            </button>
          )}
        </div>
      )}
      <div className="terminal-surface" ref={containerRef} />
      <div className="modifier-bar" role="toolbar" aria-label="Terminal keys">
        <button type="button" className="mod-key" onClick={() => sendData("\x1b")}>Esc</button>
        <button type="button" className="mod-key" onClick={() => sendData("\t")}>Tab</button>
        <button
          type="button"
          className="mod-key"
          onClick={() => sendData("\x1b[Z")}
          title="Shift+Tab"
        >
          S-Tab
        </button>
        <button
          type="button"
          className={`mod-key ${ctrlActive ? "active" : ""}`}
          onClick={() => setCtrlActive((v) => !v)}
        >
          Ctrl
        </button>
        <button
          type="button"
          className={`mod-key ${altActive ? "active" : ""}`}
          onClick={() => setAltActive((v) => !v)}
        >
          Alt
        </button>
        <button type="button" className="mod-key" onClick={() => sendData("\x1b[A")}>↑</button>
        <button type="button" className="mod-key" onClick={() => sendData("\x1b[B")}>↓</button>
        <button type="button" className="mod-key" onClick={() => sendData("\x1b[D")}>←</button>
        <button type="button" className="mod-key" onClick={() => sendData("\x1b[C")}>→</button>
        <button type="button" className="mod-key danger" onClick={() => sendData("\x03")}>^C</button>
        <button type="button" className="mod-key" onClick={() => sendData("\x04")}>^D</button>
      </div>
      {launcherSheet}
    </div>
  );
};
