# Architecture

SaIsoE Code is structured as a thin native Android shell supervising a local Rust orchestrator daemon and a static mobile-first React SPA served over loopback HTTP/WebSocket.

```
┌──────────────────────────────────────────────────────────┐
│ Android Shell (id.volvasight.saisoecode, pure platform Java, API 28+)  │
│  MainActivity (WebView + SaisoeHost JS bridge)            │
│  SaisoeService (ForegroundService + WakeLock + DNS sync)  │
│  SecretVault (AndroidKeyStore AES-256-GCM)               │
│  ApkFileProvider (read-only OTA APK ContentProvider)     │
└───────────────────────────┬──────────────────────────────┘
                            │ spawns & supervises
                            ▼
┌──────────────────────────────────────────────────────────┐
│ saisoe-daemon (Rust / Axum on 127.0.0.1:45207)            │
│  REST API + /ws/events + /ws/pty/:id                     │
│  Static SPA served from writable files/web/              │
│  Hybrid 2-Tier OTA engine (Web Hot-OTA + APK downloader) │
└──┬─────────────┬─────────────┬──────────────┬────────────┘
   │             │             │              │
   ▼             ▼             ▼              ▼
saisoe-core   saisoe-pty   saisoe-agents    saisoe-box
SQLite WAL   POSIX PTY   ACP v1 / CLI    .deb prefix rewriter
Git worktree OSC 7501    Direct LLM/SSH  Verified CLI installers
ContextBoard                             saisoe-ctl (MCP tools)
```

## Key Design Decisions

### 1. Pure Native ARM64 (Zero PRoot)
- `saisoe-daemon`, `saisoe-box`, and `saisoe-ctl` are cross-compiled for `aarch64-linux-android` with `-Wl,-z,max-page-size=16384` (16 KB page-size compatible for Android 15/16) and packaged under `lib/arm64-v8a/lib*.so` with `extractNativeLibs="true"`.
- `RuntimeInstaller.java` symlinks `saisoe-box` (`pkg`, `saisoe`) and `saisoe-ctl` into `$PREFIX/bin`.
- Bionic-native packages (`opencode`, `git`, `bash`, `dash`, `ssh`, etc.) are installed by `saisoe-box`, which rewrites the hardcoded Termux prefix `com.termux` to `id.volvasight.saisoecode` (or `id.volvasight.saisoecode.dev` for `--dev`) in text files and symlinks. Binary files keep their embedded strings because the longer package ID cannot be patched into ELF strings without shifting offsets; Bionic binaries use `/system/bin/linker64` plus `LD_LIBRARY_PATH`, and glibc binaries start through the loader wrapper. Engine installs need an on-device check.
- Official Linux ARM64 CLIs that depend on glibc (e.g., Claude Code) are launched directly via Termux's native `glibc` dynamic linker (`ld-linux-aarch64.so.1`) — zero PRoot syscall interception.
- `NetworkConfigWriter.java` registers a live Android `ConnectivityManager.NetworkCallback` to keep `$PREFIX/etc/resolv.conf` and `$PREFIX/glibc/etc/resolv.conf` synchronized across Wi-Fi / cellular switches.

### 2. Agent Execution & Inter-Agent Orchestration
- **Unified Engine Registry (`saisoe-box/src/engines.rs`)**: Tracks status, prerequisites, SHA-256 checksums, wrappers, and 1-tap installers for the **4 native CLI engines** (Claude Code, OpenCode, AGY CLI, Codex CLI). Muse Code was removed in v1.4.21 (its static binary is SIGSYS-killed by Android seccomp) and Hermes Agent in v1.4.29 (install kept failing on-device); old sessions of both parse to a `RemovedCli` tombstone and stay readable, and their leftovers are cleaned at daemon start. Status/install via `/api/engines/status` and `/api/engines/:id/install`.
- **ACP v1 (`acp.rs`)**: Stdio JSON-RPC 2.0 client supporting persistent sessions, dynamic `configOptions` (model/mode switching), session resume, provider-aware auth hints, and permission routing. Used for **OpenCode** and **AGY CLI**.
- **Claude Code (`claude_cli.rs`)**: Runs the unmodified official binary in structured streaming mode (`-p --output-format stream-json --verbose --include-partial-messages`) with `--resume` continuity and `--mcp-config`. Preserves OAuth credentials in `~/.claude/`.
- **Codex CLI (`codex_cli.rs`)**: Runs the official static musl binary via `codex exec --json` (and `resume`), preserving `~/.codex/auth.json`.
- **Direct LLM (`direct_llm.rs`)**: Built-in tool-calling loop supporting Anthropic, Gemini, OpenAI, OpenRouter, Ollama, and offline `mock` testing.
- **MCP Server (`saisoe-mcp` / `saisoe-ctl`)**: Orchestration tools (session list/read/spawn/handoff/send/wait, board read/write, git diff) plus the built-in browser tools (`browser_open`, `browser_text`, `browser_snapshot`, `browser_click`, `browser_type`, `browser_screenshot`, `browser_eval`, `browser_close`, `browser_status`). For AGY the server is registered once, eagerly, in `~/.gemini/config/mcp_config.json` (`"tools": {"<tool>": {"eager": true}}`), so AGY declares the tools as `mcp_saisoe_<tool>`; it is deliberately not also passed via ACP `mcpServers` (double registration made AGY hash-namespace the names, which non-Gemini models could not reproduce). A new AGY session is required after MCP config changes.
- **Context Board**: Project-scoped Markdown files under `.saisoe/context/{PLAN,DECISIONS,BOARD}.md`, guarded against path traversal.

### 3. Model Routing: 9router, NVIDIA Backup, Offline GGUF
- **Built-in 9router** (`nine_router_service.rs`): pinned npm `9router` installed into the prefix, daemon-managed start/stop, binds only `127.0.0.1:20128`, random dashboard password/JWT secret generated once into `~/.9router/.saisoe-secrets.json` (0600, never logged), dashboard opens in the built-in browser, Termux data import supported. Proven running on the maintainer's Poco (model scan + OpenCode answering through the combo).
- **9router preset + daemon proxy** (`nine_router.rs`, `nvidia_proxy.rs`): engines point at the daemon proxy, which rewrites model labels to the chosen combo (AGY always goes through the proxy; its ACP server ignores custom-model config). The proxy also repairs non-native tool-call text from combo models (DSML blocks, mangled/PascalCase tool names) into `functionCall` parts named exactly as declared, and auto-retries intention-only replies that stop without a tool call (max 2, `toolConfig` mode ANY). AGY tool execution through a real combo is still being verified on-device.
- **NVIDIA NIM backup**: many keys, round-robin with cooldown; proxy tries 9router first and falls back on 429/5xx/connect failure with format translation. Not yet proven against the live endpoint.
- **Offline GGUF** (`offline.rs`, v1.4.33): `llama-cpp` Termux package preset (payload `bin/llama-server`), catalog/paste-URL Hugging Face downloads with resume + SHA-256, register an on-phone GGUF without copying, daemon runs `llama-server` on `127.0.0.1:18080` (OpenAI-compatible) and engines can be pointed at it through the proxy without touching the saved 9router preset; routing modes in code: 9router only / offline only / combo (9router -> NVIDIA -> offline). Status honesty: on Kyra's phone `llama-cpp` installed, `llama-server` runs, and a request reached the local model, but failed on the 4096 context limit (Codex needed 8507 tokens, Claude Code 14782). The tahap 1-5 behaviour in v1.4.33 (per-engine offline pinning, configurable context, AGY model source, AGY browser diagnostics) is not yet phone-proven, and the AGY browser is not claimed fixed.

### 4. Hybrid 2-Tier OTA System
- **Tier 1 — Web Hot-OTA (`saisoe-web-vX.Y.Z.tar.gz`)**:
  - `saisoe-daemon` serves the SPA from writable `files/web/`.
  - On update, `ota.rs` streams the archive (32 MB cap), enforces exact SHA-256 verification, rejects path traversal (`..`, absolute paths), symlinks, hardlinks, and device nodes, stages into `files/web.staging`, writes `.ota_meta`, backs up the active bundle to `files/web.backup`, and swaps atomically.
  - HTML responses include `Cache-Control: no-cache, no-store, must-revalidate` so WebView immediately renders the new bundle.
  - `RuntimeInstaller.java` preserves any Web Hot-OTA bundle whose `base_app_version` matches the installed APK and whose version is newer than `STAMP_VERSION`.
- **Tier 2 — In-App APK 1-Tap Updater (`SaIsoECode-vX.Y.Z-arm64.apk`)**:
  - Downloads to `files/data/updates/` (160 MB cap) with strict SHA-256 verification before renaming from `.part`.
  - `ApkFileProvider` shares only canonical `.apk` files inside `files/data/updates/` read-only to Android's package installer.
  - On Android 8+, if `canRequestPackageInstalls()` is false, `MainActivity` opens the system permission screen and automatically resumes installation upon return.
- **Default Feed**: Pre-configured to `volvasight/saisoe-code` (resolves to GitHub Releases `latest/download/manifest.json`), overridable via `SAISOE_OTA_FEED_URL` or in **Settings → System → Updates**.

### 5. Security Boundaries
- Daemon binds strictly to `127.0.0.1:45207`.
- Every `/api/*` and `/ws/*` endpoint enforces a 256-bit random token (Bearer header, `HttpOnly; SameSite=Strict` cookie, or query token on initial bootstrap) plus `Host` / `Origin` checks against DNS rebinding and CSRF.
- Agents and terminals get a per-session `SAISOE_TOKEN` limited to the routes in `auth::agent_may_call`. It is not a sandbox, because all processes share the app's UID.
- The `SaisoeHost` Android JavaScript bridge requires a per-launch capability token (`__SAISOE_CAP__`).
- API keys are encrypted at rest with `AndroidKeyStore` (AES-256-GCM) and kept in daemon memory only while running.
