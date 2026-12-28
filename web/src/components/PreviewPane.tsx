import React, { useCallback, useEffect, useRef, useState } from "react";
import {
  Globe,
  MousePointerClick,
  RefreshCw,
  TerminalSquare,
} from "lucide-react";
import { api, PreviewServer } from "../api/client";

interface PickedElement {
  selector: string;
  tag: string;
  id: string;
  classes: string[];
  text: string;
  rect: { width: number; height: number };
  styles: Record<string, string>;
  html: string;
}

interface PreviewPaneProps {
  visible: boolean;
  onQuoteToAgent: (text: string) => void;
  onOpenTerminal: () => void;
  onNotice?: (msg: string) => void;
}

export const PreviewPane: React.FC<PreviewPaneProps> = ({
  visible,
  onQuoteToAgent,
  onOpenTerminal,
  onNotice,
}) => {
  const iframeRef = useRef<HTMLIFrameElement>(null);
  const [servers, setServers] = useState<PreviewServer[]>([]);
  const [activePort, setActivePort] = useState<number | null>(null);
  const [portDraft, setPortDraft] = useState("5173");
  const [subPath, setSubPath] = useState("/");
  const [designMode, setDesignMode] = useState(false);
  const [useProxy, setUseProxy] = useState(true);
  const [reloadKey, setReloadKey] = useState(0);
  const [loading, setLoading] = useState(false);

  const refreshServers = useCallback(async () => {
    setLoading(true);
    try {
      const list = await api.listPreviewServers();
      setServers(list);
      setActivePort((cur) => {
        if (cur !== null && list.some((s) => s.port === cur)) return cur;
        return cur;
      });
    } catch {
      // ignore transient error
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (visible) {
      void refreshServers();
    }
  }, [visible, refreshServers]);

  const sendDesignMode = useCallback((enabled: boolean) => {
    const win = iframeRef.current?.contentWindow;
    if (!win) return;
    try {
      win.postMessage({ type: "saisoe:design-mode", enabled }, window.location.origin);
    } catch {
      // ignore cross-origin direct mode
    }
  }, []);

  useEffect(() => {
    if (useProxy) {
      sendDesignMode(designMode);
    }
  }, [designMode, useProxy, sendDesignMode]);

  useEffect(() => {
    const onMessage = (e: MessageEvent) => {
      if (e.origin !== window.location.origin) return;
      if (e.data?.type !== "saisoe:element-picked" || !e.data.element) return;
      const el = e.data.element as PickedElement;
      const styleLines = Object.entries(el.styles || {})
        .filter(([, v]) => v && v !== "none" && v !== "0px" && v !== "auto")
        .map(([k, v]) => `${k}: ${v}`)
        .join("; ");
      const snippet = [
        `UI Element from Preview (port ${activePort}):`,
        `- Selector: \`${el.selector}\` (${el.rect.width}x${el.rect.height}px)`,
        el.text ? `- Text: "${el.text}"` : "",
        styleLines ? `- Styles: \`${styleLines}\`` : "",
        "```html",
        el.html,
        "```",
        "Please update this element.",
      ]
        .filter(Boolean)
        .join("\n");
      onQuoteToAgent(snippet);
      onNotice?.(`Picked ${el.selector}`);
      setDesignMode(false);
    };
    window.addEventListener("message", onMessage);
    return () => window.removeEventListener("message", onMessage);
  }, [activePort, onQuoteToAgent, onNotice]);

  const connectPort = (rawPort?: string) => {
    const p = Number((rawPort ?? portDraft).replace(/[^\d]/g, ""));
    if (!Number.isInteger(p) || p < 1024 || p > 65535) {
      onNotice?.("Enter a port between 1024 and 65535");
      return;
    }
    setPortDraft(String(p));
    setActivePort(p);
    setReloadKey((k) => k + 1);
  };

  const iframeSrc = activePort
    ? useProxy
      ? api.previewProxyUrl(activePort, subPath)
      : `http://127.0.0.1:${activePort}/${subPath.replace(/^\/+/, "")}`
    : "";

  return (
    <div className="preview-pane">
      <div className="preview-toolbar">
        <div className="preview-url-row">
          <Globe size={14} className="muted-icon" />
          <input
            className="preview-port-input mono"
            aria-label="Local port"
            value={portDraft}
            onChange={(e) => setPortDraft(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") connectPort();
            }}
            placeholder="5173"
          />
          <input
            className="preview-path-input mono"
            aria-label="Preview path"
            value={subPath}
            onChange={(e) => setSubPath(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") connectPort();
            }}
            placeholder="/"
          />
          <button
            type="button"
            className="btn-sm btn-secondary"
            onClick={() => connectPort()}
          >
            Go
          </button>
          <button
            type="button"
            className="icon-btn"
            onClick={() => {
              void refreshServers();
              if (activePort) setReloadKey((k) => k + 1);
            }}
            title="Refresh preview"
            aria-label="Refresh preview"
          >
            <RefreshCw size={14} className={loading ? "spin" : ""} />
          </button>
          <button
            type="button"
            className={`icon-btn ${designMode && useProxy ? "active" : ""}`}
            onClick={() => {
              if (!useProxy) {
                setUseProxy(true);
                setDesignMode(true);
                return;
              }
              setDesignMode((v) => !v);
            }}
            disabled={!activePort}
            title="Design Mode: tap an element to send selector & styles to chat"
            aria-label="Toggle Design Mode"
          >
            <MousePointerClick size={15} />
          </button>
          <button
            type="button"
            className="preview-mode-pill"
            onClick={() => {
              setUseProxy((p) => {
                if (p) setDesignMode(false);
                return !p;
              });
            }}
            title={useProxy ? "Proxied same-origin (supports Design Mode)" : "Direct loopback iframe"}
          >
            {useProxy ? "Proxy" : "Direct"}
          </button>
        </div>

        {servers.length > 0 && (
          <div className="preview-server-chips horizontal-scroll">
            {servers.map((s) => (
              <button
                key={s.port}
                type="button"
                className={`preview-server-chip ${activePort === s.port ? "active" : ""}`}
                onClick={() => connectPort(String(s.port))}
              >
                <span className="readiness-dot ready" />
                <span>{s.label}</span>
                <span className="mono">:{s.port}</span>
              </button>
            ))}
          </div>
        )}
      </div>

      {designMode && useProxy && activePort && (
        <div className="preview-design-banner">
          Design Mode active — tap any element below to send its selector, styles, and HTML to chat.
        </div>
      )}

      {!activePort ? (
        <div className="preview-empty">
          <Globe size={28} className="muted-icon" />
          <h3>Live Preview</h3>
          <p className="muted-label">
            Connect to a local dev server running on this device to inspect pages and tap elements straight into chat.
          </p>
          <div className="preview-quick-ports">
            {["3000", "5173", "8080"].map((p) => (
              <button
                key={p}
                type="button"
                className="btn-sm btn-secondary mono"
                onClick={() => connectPort(p)}
              >
                :{p}
              </button>
            ))}
          </div>
          <button type="button" className="btn-sm btn-primary" onClick={onOpenTerminal}>
            <TerminalSquare size={14} /> Open Terminal
          </button>
        </div>
      ) : (
        <iframe
          key={`${activePort}-${useProxy ? "p" : "d"}-${reloadKey}`}
          ref={iframeRef}
          className="preview-iframe"
          src={iframeSrc}
          title={`Preview 127.0.0.1:${activePort}`}
          sandbox="allow-scripts allow-forms allow-same-origin allow-popups"
          onLoad={() => {
            if (useProxy && designMode) {
              sendDesignMode(true);
            }
          }}
        />
      )}
    </div>
  );
};
