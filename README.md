# SaIsoE Code

[![CI](https://github.com/volvasight/saisoe-code/actions/workflows/ci.yml/badge.svg)](https://github.com/volvasight/saisoe-code/actions/workflows/ci.yml)
[![Latest Release](https://img.shields.io/github/v/release/volvasight/saisoe-code)](https://github.com/volvasight/saisoe-code/releases/latest)
[![Platform](https://img.shields.io/badge/platform-Android%20ARM64-2ea44f)](https://github.com/volvasight/saisoe-code/releases/latest)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue)](LICENSE-MIT)

> **SaIsoE Code** is a fork based on **Prabu Code** v1.3.1
> ([suhendararyadi/prabu-code](https://github.com/suhendararyadi/prabu-code)),
> rebranded (package `id.volvasight.saisoecode`, own icon, `.saisoe` context
> board, `saisoe-ctl` MCP, `SAISOE_*` environment, OTA from this fork) and
> extended with a one-time **9router preset**. Original copyright and the
> MIT/Apache-2.0 license texts are kept unchanged; see [License](#license).

**SaIsoE Code** is a native Android ARM64 Multi-Agent Development Environment (ADE) that runs official coding agent CLIs directly on your phone or tablet — **zero PRoot, zero container emulation, zero Termux dependency**.

Orchestrate **12 native Android ARM64 coding agent CLIs** — **Claude Code**, **OpenCode**, **AGY CLI**, **Codex CLI**, **Kilo Code**, **Qwen Code**, **Kimi Code**, **MiniMax Code**, **DeepSeek Harness**, **OpenClaw**, **Hermes Agent**, and **ZCode** — plus Direct API models and remote SSH hosts inside a calm, mobile-first workspace with connected sessions, Git worktree isolation, an integrated terminal, and automatic Hybrid 2-Tier OTA updates.

---

## Highlights

- **100% Native Android ARM64 Runtime** — Runs Rust binaries directly on Android Bionic (compiled with 16 KB page alignment for Android 15/16), static ARM64 musl binaries, native Bionic Node.js 24 LTS & Python 3.14 + `uv`, plus a native `glibc` loader for unmodified Linux ARM64 CLIs. No PRoot overhead.
- **13 Unified Native Engines** — Install, filter, update, and launch all 13 CLI engines alongside BYOK **Direct API** providers and **Remote SSH Hosts** from a single `Engines` tab.
- **Connected Multi-Agent Sessions** — Hand off context, decisions, and git diffs between any of the 12 agents, spawn parallel child workers in isolated Git worktrees, inspect a shared Markdown Context Board (`.saisoe/context/{PLAN,DECISIONS,BOARD}.md`), and coordinate agents via the built-in `saisoe-ctl` MCP server (9 tools).
- **Mobile-First Agent UI & Power Composer** — Calm monochrome design with `Dark`, `Light`, and `System` themes, edge-swipe navigation drawer, single-row header, grouped/humanized tool activity timeline, `@file` mentions, `/` slash commands, image attachments, native voice dictation, lightweight syntax highlighting, Android native Back-button integration, global `Ctrl/Cmd+K` Command Palette, and a 1-tap toggle (or side-by-side Split View on tablets) to an interactive `@xterm/xterm` terminal with soft modifier keys (`Esc`, `Tab`, `S-Tab`, `Ctrl`, `Alt`, arrows, `^C`, `^D`).
- **Git, PR, Issues & Live Preview** — Full worktree Git inspector (stage/unstage, discard, branch switch/create, pull/push/merge, offline Conventional Commit draft, inline PR creation, batch diff review, GitHub Issues tab with **Work on Issue**), plus an embedded loopback Live Preview proxy with auto-discovered dev servers and **Design Mode** visual element picking.
- **Automatic Hybrid 2-Tier OTA Updates** — Out of the box, installs check [`volvasight/saisoe-code`](https://github.com/volvasight/saisoe-code/releases/latest) automatically:
  - **Web Hot-OTA** (~215 KB `.tar.gz`): SHA-256 verified, atomically swapped with automatic rollback backup, zero Android install prompt.
  - **In-App APK Updater**: SHA-256 verified download served via a pure-platform `ApkFileProvider` to trigger Android's 1-tap in-place update without losing sessions or installed engines.

---

## Supported Native Engines (12)

| Engine | Kind | Runtime | Chat Protocol | TUI Command |
| --- | --- | --- | --- | --- |
| **Claude Code** | `claude_bridge` | Native `glibc` | `stream-json` | `claude` |
| **OpenCode** | `open_code_acp` | Bionic pkg | ACP v1 | `opencode` |
| **AGY CLI** | `agy_cli` | Standalone Bionic | ACP v1 | `agy` |
| **Codex CLI** | `codex_cli` | Static musl | `exec --json` | `codex` |
| **Kilo Code** | `kilo_cli` | Static musl | ACP v1 | `kilo` |
| **Qwen Code** | `qwen_cli` | Node 24 LTS (Bionic) | ACP v1 | `qwen` |
| **Kimi Code** | `kimi_cli` | Node 24 LTS (Bionic) | ACP v1 | `kimi` |
| **MiniMax Code** | `minimax_cli` | Node 24 LTS (Bionic) | ACP v1 | `mcode` |
| **DeepSeek Harness** | `deepseek_cli` | Node 24 LTS (Bionic) | ACP v1 | `dsh --profile tui` |
| **OpenClaw** | `openclaw_cli` | Node 24 LTS (Bionic) | ACP v1 | `openclaw tui` |
| **Hermes Agent** | `hermes_cli` | Python 3.14 + `uv` | ACP v1 | `hermes` |
| **ZCode** | `zcode_cli` | Node 24 LTS + `pnpm` | `stream-json` | `zcode` |

---

## Download & Install

1. Grab the latest signed ARM64 APK from [**GitHub Releases**](https://github.com/volvasight/saisoe-code/releases/latest) (`SaIsoECode-vX.Y.Z-arm64.apk`).
2. Requires **Android 9.0+ (API 28+)** on an **ARM64 (`arm64-v8a`)** device.
3. Open **Settings → Engines** to install whichever native CLI engines you use (all official binaries are downloaded directly from upstream with checksum verification — never bundled or patched).
4. **Auto-updates** are enabled by default and point to `volvasight/saisoe-code`. You can override the feed URL (e.g., to your own fork or self-hosted `manifest.json`) or disable auto-check in **Settings → System → Updates**.

> **Note:** For reliable background sessions while switching apps, set Android's battery setting for SaIsoE Code to **Unrestricted**.

---

## Architecture

| Component | Path | Purpose |
| --- | --- | --- |
| Core DB, Git & Board | [`crates/saisoe-core`](crates/saisoe-core) | SQLite WAL store, Git worktree lifecycle (`diff`, `commit`, `merge`), shared Context Board |
| Bionic-Safe PTY | [`crates/saisoe-pty`](crates/saisoe-pty) | Pure POSIX PTY manager (`posix_openpt`), 2 MiB scrollback buffer, OSC 7501 status detection |
| Agent Drivers | [`crates/saisoe-agents`](crates/saisoe-agents) | ACP v1 stdio client, Claude stream-json driver, Codex JSONL driver, Direct LLM tool loop, SSH/TUI launcher |
| Package & Binary Manager | [`crates/saisoe-box`](crates/saisoe-box) | Termux prefix rewriter (text/symlinks get the full package ID; see note below), dual-repo `.deb` installer, verified CLI downloaders |
| MCP Orchestrator | [`crates/saisoe-mcp`](crates/saisoe-mcp) | `saisoe-ctl` MCP JSON-RPC 2.0 server & CLI exposing 9 inter-agent orchestration tools |
| Local Daemon & OTA | [`crates/saisoe-daemon`](crates/saisoe-daemon) | Loopback Axum REST/WS daemon (`127.0.0.1:45207`), auth/CSRF guards, Hybrid 2-Tier OTA engine |
| Mobile-First Web UI | [`web/`](web) | React 18, TypeScript, Vite, Vanilla CSS, `@xterm/xterm`, `react-markdown` |
| Thin Android Shell | [`android/`](android) | Pure platform Java (zero AndroidX), ForegroundService, `AndroidKeyStore` vault, DNS sync, `ApkFileProvider` |

See [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) for the full design deep dive.

---

## 9router Preset

**Settings → Models → 9router**: fill in the 9router address (localhost or
Tailscale host, with or without `/v1` — endpoint suffixes such as
`/v1/messages` are canonicalised away, a reverse-proxy prefix is kept), your
own 9router API key, and the default model/combo (it must support tool
calling). The preset then drives:

| Engine | How |
| --- | --- |
| Claude Code | `ANTHROPIC_BASE_URL` = root, `ANTHROPIC_AUTH_TOKEN` = 9router key, `ANTHROPIC_API_KEY` cleared, `ANTHROPIC_MODEL` = combo |
| Codex | `nine_router` provider in `~/.codex/config.toml`, `base_url` = root + `/v1`, `wire_api = "responses"`, key via `env_key` |
| OpenCode / Kilo | `@ai-sdk/openai-compatible` provider `nine-router`, `baseURL` = root + `/v1`, `apiKey` = `{env:NINEROUTER_API_KEY}` (Kilo: `~/.config/kilo/kilo.jsonc`) |
| Qwen | `modelProviders.openai[]` in `~/.qwen/settings.json`, `envKey` reference, `selectedType = "openai"` |
| OpenClaw | `models.providers.nine-router` in `~/.openclaw/openclaw.json`, `api = "openai-completions"`, key `${NINEROUTER_API_KEY}` |
| Hermes | `model.provider = custom` in `~/.hermes/config.yaml`, `key_env` reference |
| AGY | `modelProvider = "gemini"`, `GOOGLE_GEMINI_BASE_URL` = root, `GEMINI_API_KEY` = 9router key, custom model `gemini-api://<combo>` — **not yet proven end-to-end** |
| Direct API | Provider **9router** in the provider picker |

The key lives in AndroidKeyStore and is handed only to those engines'
processes; config files reference `NINEROUTER_API_KEY` instead of containing
it, are merged with your existing config (other providers/settings are
preserved; an unparseable file is left untouched and reported), and are
written with `0600` permissions. Clearing the preset removes only its own
entries.

### NVIDIA NIM backup

Settings → Models → **NVIDIA NIM (backup 9router)** takes many `nvapi-`
keys (one per line) and a hosted NIM model. When set, the preset engines
(Claude Code, Codex, OpenCode, Kilo, Qwen, OpenClaw, Hermes, Muse Code,
Direct API) go through a daemon proxy that tries 9router first and falls
back to NVIDIA NIM on 429/5xx or connection failure, rotating keys
round-robin with a 60-second cooldown for rate-limited keys. Anthropic
Messages and OpenAI Responses are translated to Chat Completions and back,
including streaming and tool calls. NVIDIA keys never reach engine configs
or environments. AGY is not proxied. Not yet tested on a phone.

### MCP servers & skills (shared by every engine)

**Settings → MCP**: add an MCP server once — stdio (command/args/env) or
HTTP/SSE (URL/headers) — test it from the daemon (initialize + tools/list),
and it is merged into Claude Code, Codex, OpenCode, Kilo, Qwen, OpenClaw,
Hermes and AGY configs, preserving your own entries. Env/header values live
in AndroidKeyStore and are referenced by name, not written in plain text
where the engine supports references. Muse Code, Kimi, MiniMax, DeepSeek
and ZCode have no proven MCP config format yet and are shown as not yet
supported; AGY's format is not yet proven on a phone.

**Settings → Skills**: install a skill once from a GitHub URL, a zip file,
or a folder on the phone. It is stored centrally (`~/.saisoe/skills`),
validated (SKILL.md required; symlinks, path traversal and oversized trees
refused; scripts never executed), and spread to the Claude Code, Codex,
OpenCode, Qwen, OpenClaw and Hermes skills folders. Kilo and AGY skills
folders are not yet proven. Disable/delete updates every engine, and a
folder you placed yourself is never overwritten.

### Muse Code

Meta's `muse` CLI is available as a native engine. Installing it downloads
the official ARM64 artifact (hundreds of MB) from Meta's stable channel
with SHA-256 verification; auto-update is disabled. With the 9router preset
on, it runs through the daemon proxy and the NVIDIA backup applies;
`--disable-sandbox` is passed because bubblewrap cannot run inside an
Android app. Not yet tested on a phone.

> **Package-ID note:** Termux packages hardcode `/data/data/com.termux/...`.
> The upstream 10-byte package ID allowed zero-shift in-place ELF string
> rewriting; `id.volvasight.saisoecode` is longer, so text files and symlinks
> are rewritten with the full ID while binary files keep their embedded
> strings. Bionic binaries use `/system/bin/linker64` and find prefix
> libraries via `LD_LIBRARY_PATH`, and glibc binaries start through the
> loader wrapper — but engine installs still need an on-device check.

## Building from Source

### Prerequisites

- **Rust** (stable) + `aarch64-linux-android` target (`rustup target add aarch64-linux-android`)
- **Node.js 22+** and `npm`
- **JDK 17** (compiles targeting Java 11 bytecode)
- **Android SDK** (`platforms;android-35`, `build-tools;35.0.0`) and **Android NDK** (set `ANDROID_HOME` and optionally `ANDROID_NDK_HOME`)

### Commands

```bash
# Run all Rust workspace tests
cargo test --workspace

# Typecheck and build the Web UI
bash scripts/build-web.sh

# Build signed ARM64 APK (package: id.volvasight.saisoecode)
bash scripts/build-apk.sh

# Build side-by-side dev APK (package: id.volvasight.saisoecode.dev)
bash scripts/build-apk.sh --dev

# Build full OTA release bundle (APK + web tar.gz + manifest.json)
bash scripts/build-ota.sh --repo <owner/repo>

# Build Web Hot-OTA bundle only (no APK rebuild)
bash scripts/build-ota.sh --repo <owner/repo> --skip-apk
```

Build outputs are written to `dist/` (git-ignored).

---

## Releasing & Self-Hosting OTA

Every push of a `v*` tag triggers [`.github/workflows/release.yml`](.github/workflows/release.yml), which builds `SaIsoECode-vX.Y.Z-arm64.apk`, `saisoe-web-vX.Y.Z.tar.gz`, and `manifest.json` and publishes them to **GitHub Releases**.

To keep in-place upgrades working seamlessly for all users, configure these **4 repository secrets** under **Settings → Secrets and variables → Actions** before pushing release tags:

- `SAISOE_KEYSTORE_BASE64` — base64-encoded RSA signing keystore (`.jks`)
- `SAISOE_KEY_ALIAS` — key alias inside the keystore
- `SAISOE_KEYSTORE_PASS` — keystore password
- `SAISOE_KEY_PASS` — key password

> The release workflow refuses to build APK releases if `SAISOE_KEYSTORE_BASE64` is missing, preventing accidental signature mismatches.

To host OTA updates from a fork or custom server, enter `owner/repo` or any full `https://.../manifest.json` URL in **Settings → System → Updates**.

---

## Contributing

Contributions, bug reports, and pull requests are welcome! Please read:

- [`CONTRIBUTING.md`](CONTRIBUTING.md) — workflow, coding conventions, and PR checklist
- [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md) — community guidelines
- [`CHANGELOG.md`](CHANGELOG.md) — release history

## Security

Please review [`SECURITY.md`](SECURITY.md) for responsible disclosure instructions and an overview of SaIsoE Code's security model.

## License

Dual-licensed under either of:

- **MIT License** ([`LICENSE-MIT`](LICENSE-MIT))
- **Apache License, Version 2.0** ([`LICENSE-APACHE`](LICENSE-APACHE))

at your option. SaIsoE Code is based on Prabu Code; the original copyright
notice in [`LICENSE-MIT`](LICENSE-MIT) and the Apache-2.0 text in
[`LICENSE-APACHE`](LICENSE-APACHE) are retained as-is.
