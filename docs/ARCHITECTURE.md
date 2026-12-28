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
ContextBoard                             saisoe-ctl (MCP 9 tools)
```

## Key Design Decisions

### 1. Pure Native ARM64 (Zero PRoot)
- `saisoe-daemon`, `saisoe-box`, and `saisoe-ctl` are cross-compiled for `aarch64-linux-android` with `-Wl,-z,max-page-size=16384` (16 KB page-size compatible for Android 15/16) and packaged under `lib/arm64-v8a/lib*.so` with `extractNativeLibs="true"`.
- `RuntimeInstaller.java` symlinks `saisoe-box` (`pkg`, `saisoe`) and `saisoe-ctl` into `$PREFIX/bin`.
- Bionic-native packages (`opencode`, `git`, `bash`, `dash`, `ssh`, etc.) are installed by `saisoe-box`, which rewrites the hardcoded Termux prefix `com.termux` to `id.volvasight.saisoecode` (or `id.volvasight.saisoecode.dev` for `--dev`) in text files and symlinks. Binary files keep their embedded strings because the longer package ID cannot be patched into ELF strings without shifting offsets; Bionic binaries use `/system/bin/linker64` plus `LD_LIBRARY_PATH`, and glibc binaries start through the loader wrapper. Engine installs need an on-device check.
- Official Linux ARM64 CLIs that depend on glibc (e.g., Claude Code) are launched directly via Termux's native `glibc` dynamic linker (`ld-linux-aarch64.so.1`) — zero PRoot syscall interception.
- `NetworkConfigWriter.java` registers a live Android `ConnectivityManager.NetworkCallback` to keep `$PREFIX/etc/resolv.conf` and `$PREFIX/glibc/etc/resolv.conf` synchronized across Wi-Fi / cellular switches.

### 2. Agent Execution & Inter-Agent Orchestration
- **Unified Engine Registry (`saisoe-box/src/engines.rs`)**: Tracks status, prerequisites, SHA-256 checksums, wrappers, and 1-tap installers for all **12 native CLI engines** via `/api/engines/status` and `/api/engines/:id/install`.
- **ACP v1 (`acp.rs`)**: Stdio JSON-RPC 2.0 client supporting persistent sessions, dynamic `configOptions` (model/mode switching), session resume, provider-aware auth hints, and permission routing. Used for **OpenCode**, **AGY CLI**, **Kilo Code**, **Qwen Code**, **Kimi Code**, **MiniMax Code**, **DeepSeek Harness**, **OpenClaw**, and **Hermes Agent**.
- **Claude Code (`claude_cli.rs`)**: Runs the unmodified official binary in structured streaming mode (`-p --output-format stream-json --verbose --include-partial-messages`) with `--resume` continuity and `--mcp-config`. Preserves OAuth credentials in `~/.claude/`.
- **Codex CLI (`codex_cli.rs`)**: Runs the official static musl binary via `codex exec --json` (and `resume`), preserving `~/.codex/auth.json`.
- **ZCode (`zcode_cli.rs`)**: Runs `@zcode/cli` (built natively via Node.js 24 LTS + `pnpm` from `zai-org/ZCode`) via `zcode --output-format stream-json --cwd <wt> [--resume <sid>] --prompt <text>`.
- **Direct LLM (`direct_llm.rs`)**: Built-in tool-calling loop supporting Anthropic, Gemini, OpenAI, OpenRouter, Ollama, and offline `mock` testing.
- **MCP Server (`saisoe-mcp` / `saisoe-ctl`)**: Registers 9 orchestration tools (`saisoe_session_list`, `saisoe_session_read`, `saisoe_spawn_worker`, `saisoe_handoff`, `saisoe_send_message`, `saisoe_wait`, `saisoe_board_read`, `saisoe_board_write`, `saisoe_git_diff`).
- **Context Board**: Project-scoped Markdown files under `.saisoe/context/{PLAN,DECISIONS,BOARD}.md`, guarded against path traversal.

### 3. Hybrid 2-Tier OTA System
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

### 4. Security Boundaries
- Daemon binds strictly to `127.0.0.1:45207`.
- Every `/api/*` and `/ws/*` endpoint enforces a 256-bit random token (Bearer header, `HttpOnly; SameSite=Strict` cookie, or query token on initial bootstrap) plus `Host` / `Origin` checks against DNS rebinding and CSRF.
- Agents and terminals get a per-session `SAISOE_TOKEN` limited to the routes in `auth::agent_may_call`. It is not a sandbox, because all processes share the app's UID.
- The `SaisoeHost` Android JavaScript bridge requires a per-launch capability token (`__SAISOE_CAP__`).
- API keys are encrypted at rest with `AndroidKeyStore` (AES-256-GCM) and kept in daemon memory only while running.
