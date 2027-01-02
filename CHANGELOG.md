# Changelog

All notable changes to **SaIsoE Code** are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.4.34] - 2027-01-02

### Fixed
- AGY `call_mcp_tool` loop (phone log v1.4.33: `mcp_saisoe_*`
  declared present, `functionCall=yes`, but the Buddy model
  dispatched through `call_mcp_tool` almost every time and looped
  ~100 requests in 3 minutes): the Gemini proxy now rewrites a
  `call_mcp_tool` call with ServerName `saisoe` and a
  `browser_*`/`saisoe_*` ToolName into the direct eager
  `mcp_saisoe_<tool>` functionCall with its Arguments, whenever
  that eager name is declared. Argument spellings
  `ServerName`/`server_name`/`server`,
  `ToolName`/`tool_name`/`tool`, `Arguments`/`arguments`/`args`
  (object or JSON string) are all handled; lazy-only sessions
  and other servers keep `call_mcp_tool` untouched.
- Loop guard: the same tool call (name + arguments, either
  spelling) more than five times consecutively in one turn stops
  the turn locally with a clear error message instead of another
  upstream request burning quota.
- Tool-result pairing: DSML-converted (and other id-less)
  functionCalls get a stable deterministic id, and request
  histories are repaired before forwarding — functionResponses
  with a missing/mismatched id are paired with the oldest
  unmatched call and renamed to it, so results are not lost in
  the 9router translation.
- AGY diagnostics log: `call_mcp_tool` dispatches are recorded
  as ServerName/ToolName only; each functionResponse in a
  request history is summarised as `name:ok|error:<kind>` plus
  `id_match`/`id_mismatch`/`id_missing` (status and pairing
  only, never result content, chat, or tokens); loop-guard stops
  are recorded with tool and count. `saisoe_ctl_start` entries
  are retained ahead of request/response entries in both the
  ring and file rotation, so a request flood cannot push the
  SAISOE_TOKEN presence evidence out.

### Honesty
- Not yet phone-tested: whether AGY on the Poco now executes
  the browser tools and finishes the turn. Proven so far only
  by unit tests using the exact v1.4.33 phone-log pattern,
  cargo/web builds, and emulator install/launch/health.

## [1.4.33] - 2027-01-02

### Added
- Tahap 5 (AGY browser diagnostics + lazy MCP): Settings -> System
  gains "Log diagnostik AGY (browser)", a bounded rotating log
  (200 entries, 256 KB file, survives daemon restart, Refresh /
  Copy / Bersihkan) recording only: the tool names AGY declared in
  a Gemini request's `functionDeclarations` (proxy routes:
  9router/offline), whether any `mcp_saisoe_*` name and/or the
  lazy `call_mcp_tool` was among them, which instruction mode was
  applied, the response status and whether a `functionCall` came
  back (called tool names only), and each `saisoe-ctl mcp` start
  with `SAISOE_TOKEN` present-or-empty (never the value; likewise
  session-id/daemon-url presence and an allowlisted engine label).
  No chat content, tool arguments/results, tokens, or API keys are
  logged; tool names are sanitised/truncated. A report that the
  token was empty cannot itself be authenticated, so such reports
  are accepted loopback-only, marked unverified, and throttled;
  reading/clearing the log needs the host token. Blind spot, by
  construction: built-in-source AGY (agy login) does not pass the
  daemon proxy, so it produces no `gemini_request`/
  `gemini_response` entries — only `saisoe_ctl_start` — and the UI
  says so.
- Tahap 5 (lazy instruction): when a Gemini request declares no
  `mcp_saisoe_*` tool but does declare `call_mcp_tool` (AGY lazy
  MCP), the proxy appends a system instruction directing the
  model to `call_mcp_tool` with ServerName `"saisoe"` and ToolName
  set to the plain tool name (e.g. `"browser_status"`), using the
  argument field names from the declared schema when present.
  When `mcp_saisoe_*` names are declared the request is untouched
  and the exact-name instruction stands as before; when neither is
  declared the log records `none_declared`. The static engine
  instruction (GEMINI.md/preamble) and the saisoe-ctl MCP
  instructions now state the same conditional, covering the
  built-in-login route the proxy cannot see.
- Tahap 4 (AGY model source): Settings -> Models gains "Sumber
  model AGY" with two choices. "Bawaan AGY (agy login)" runs AGY on
  its own login and real model list: the 9router preset's
  `GOOGLE_GEMINI_BASE_URL`/`GEMINI_API_KEY` are not set for AGY
  (explicitly cleared from its process env, including a saved Gemini
  key, which is withheld from AGY but not deleted), only the
  app-written `settings.json` entries are cleaned (identified by the
  app's own key/label; login files and user settings/custom models
  are untouched), requests do not go through the daemon proxy, and
  the picker shows AGY's own advertised models. "9router (pilih
  model/combo)" keeps the previous behaviour, but the model/combo
  can now be picked specifically for AGY from the scanned 9router
  list without changing Claude/Codex/OpenCode/Direct (empty =
  follow the preset default model, so existing setups are
  unchanged). Switching source applies to new AGY sessions; a
  running session is not stopped or force-changed. AGY's ACP picker
  may still display a built-in Gemini label in 9router mode — that
  label is cosmetic, routing is decided by env/settings/proxy
  rewrite and never depends on the picker.
- Interaction with routing modes (tahap 1-3): the AGY source wins
  for AGY only. Built-in + offline routing = AGY stays online via
  its own login while every other engine stays pinned to the local
  GGUF model; built-in + combo = AGY goes straight to its login
  with no offline/9router fallback, other engines keep combo.
  9router source + offline/combo = AGY follows the routing mode
  like the other engines (offline GGUF / combo order), using its
  AGY-specific model on the 9router leg.

### Fixed
- Offline GGUF API key is now random per install (stored 0600 in the
  app prefix, passed to `llama-server --api-key`, shown in Settings ->
  Models for manual 9router registration); the old static key
  `offline` is rejected everywhere.
- Offline-only routing never falls back to NVIDIA/cloud, even when a
  backup is configured.
- When no fallback answers, 9router's original status and error
  message (e.g. 429 quota) are returned verbatim instead of a generic
  proxy 502.
- Direct API follows the routing mode (9router / offline / combo)
  through the daemon proxy; offline-only works without a 9router
  preset.
- Offline-only now really pins every engine (Claude, Codex, AGY,
  OpenCode) to the local GGUF model: engine configs/env point at the
  daemon proxy with the offline model, a model a session picked
  earlier (cloud combo, another OpenCode provider) is overridden for
  the turn without overwriting the saved session model, OpenCode's
  model picker is locked while offline, routing-setting changes
  rewrite engine configs, and offline mode without a model fails
  closed at the proxy instead of pointing back at 9router/cloud.
- Chat answers that actually came from the local GGUF model carry an
  "Offline" badge. The daemon proxy records only which upstream
  answered (route name, never keys or chat content); mixed or
  unattributed turns get no badge rather than a false one.
- Tahap 3 (context/performance): the llama-server context is no
  longer hard-coded to 4096 (Codex needed 8507 tokens and Claude
  Code 14782 on Kyra's phone). Settings -> Models -> Offline (GGUF)
  offers 4096/8192/16384/32768, defaulting to 16384 when the
  estimated RAM (model + KV cache + overhead) fits the available
  RAM the daemon reads from `/proc/meminfo`, stepping down when it
  does not. Each choice shows its estimate; starting with an
  estimate above available RAM warns clearly first and needs an
  explicit confirm, and a running server restarts when the context
  changes.
- Local inference timeouts are now phone-sized: the offline proxy
  route and Direct API local routes wait up to 30 minutes (first
  byte, body, and stream idle) instead of the cloud 120 s/180 s,
  which are unchanged for 9router/NVIDIA/cloud providers.
- AGY's Gemini route to the local model now really streams:
  llama-server is asked for a Chat Completions stream and each
  chunk is translated to a Gemini SSE event as it arrives (tool
  calls accumulated, DSML conversion kept), instead of buffering
  the whole reply into one event.
- Context-overflow errors from llama-server are translated into a
  clear message naming needed vs installed context tokens plus the
  fix (raise context in Settings and restart, or pick a smaller
  model), on the Anthropic/Responses/Chat, Gemini, and Direct API
  routes — no longer a generic "server is not running".
- Model pickers in offline mode list the downloaded GGUF models
  (selected first, with the real llama-server context) instead of
  the 9router/NVIDIA lists: Settings pickers, the Claude/Codex/
  Direct chat pickers, and the daemon's `/proxy/v1/models` +
  `/proxy/v1beta/models` catalogs. Combo modes show both.

### On-device status (honest)
- Phone-tested so far (on v1.4.32, before this build): `llama-cpp`
  installed, `llama-server` runs, and a request reached the local
  model — but it failed on the 4096 context limit (Codex needed
  8507 tokens, Claude Code 14782).
- Not yet phone-tested: everything else in this branch (per-engine
  offline routing incl. OpenCode, the Offline badge, error
  preservation, Direct API routing, all of tahap 3: 16384
  context on the 6 GB Poco, RAM estimate/warning accuracy, long
  local timeouts, AGY Gemini streaming, translated context errors,
  offline pickers, and all of tahap 4: AGY built-in login actually
  answering with its real model list, settings.json cleanup on a
  real AGY install, AGY-specific combo routing, source switching
  between sessions, and whether AGY's ACP picker shows the
  relabelled combo or keeps a built-in Gemini label, and all of
  tahap 5: whether AGY on the phone actually declares eager
  `mcp_saisoe_*` or lazy `call_mcp_tool`, whether the lazy
  instruction makes the combo model emit a real `call_mcp_tool`
  functionCall that AGY executes, whether `SAISOE_TOKEN` reaches
  saisoe-ctl through AGY's spawn, and the diagnostics log viewer
  on the phone) is verified by unit tests and builds only. In
  particular the AGY browser is NOT claimed fixed: tahap 5 adds
  the evidence (declared names, functionCall presence, token
  presence) and the lazy-mode instruction, but only a phone test
  can show AGY executing the browser tools. The
  RAM estimate is a conservative approximation, not a measurement
  of llama-server's real footprint on the phone.

## [1.4.32] - 2027-01-02

### Added
- **Offline AI models (GGUF)**: Settings -> Models gains an
  "Offline (GGUF)" section. Install llama.cpp once (new `llama-cpp`
  package preset, Termux build with `llama-server`), then either
  download a small catalog model from Hugging Face (Qwen2.5-Coder
  1.5B / Qwen2.5 1.5B / Qwen2.5-Coder 3B, Q4_K_M) with resumable
  Range downloads and SHA-256 verification, paste any Hugging Face
  `.gguf` URL, or register a GGUF file already on the phone without
  copying it. The daemon runs `llama-server` on 127.0.0.1:18080
  (OpenAI-compatible), shows RAM and download progress, and
  "Pakai di engine" points every engine at the local model through
  the existing daemon proxy — the saved 9router/Buddy preset is
  untouched and one tap returns to it. Honest limits: a 1.5-3B
  model on a 6 GB phone is slow and its tool-calling is weak; this
  is a no-network fallback, not a Buddy replacement.
  Test build note: this release is for on-device verification of
  the GGUF stage 1 path (install the `llama-cpp` package from
  Settings -> Packages on the phone); `llama-server` execution on
  a real ARM64 phone had not been proven when this was built.

## [1.4.31] - 2027-01-02

### Fixed
- **AGY wrote its intention and stopped without calling the tool**:
  with tool names finally correct (`mcp_saisoe_browser_status`),
  the 9router combo model sometimes replied only "Let me check the
  browser status now." / "Saya jalankan sekarang langsung." and
  ended the turn — no DSML, no functionCall, nothing for the proxy
  to convert, so AGY stopped and waited. For AGY requests that
  declare tools and ask for an action, the proxy now buffers the
  reply and, if it is intention-only text with no functionCall,
  automatically re-asks 9router (max 2 retries) with a firm
  instruction to emit the tool call now plus Gemini
  `toolConfig.functionCallingConfig.mode = "ANY"` (falling back to
  a plain retry if the upstream rejects toolConfig). A retry reply
  containing a functionCall replaces the stalled reply. Normal
  chat without tools or an action request still streams untouched
  and is never retried; replies that already call a tool are never
  retried. The retry instruction also tells the model to answer in
  one language instead of repeating itself in English+Indonesian.
  Trade-off: guarded action replies arrive buffered instead of
  token-streamed, which is what makes the retry possible.

## [1.4.30] - 2027-01-02

### Fixed
- **Update prompt never went away after installing v1.4.29**: the
  daemon's built-in version code was not bumped with the release
  (stayed 48 while the APK/manifest said 49), so the installed build
  always looked older than itself and kept offering the same update.
  Version code is now 50 everywhere, and the update check is hardened
  so it can never prompt for a version that is not strictly newer
  than the installed app: stale/cached manifests, pending check state
  recorded before an APK update, a leftover Web-OTA meta from an older
  APK, and a stale downloaded APK are all ignored/cleared instead of
  resurrecting an already-installed update. Manifest fetches bypass
  caches (`Cache-Control: no-cache`), and the web banner applies the
  same newer-than-installed guard.
- **AGY browser tools failed under PascalCase names** (`BrowserOpen`,
  `BrowserStatus`, `SaisoeSessionList` shown red in AGY, browser never
  opened): saisoe-ctl was registered with AGY through two paths at
  once (mcp_config.json plus the ACP `mcpServers` parameter), which
  namespaced its tools with an undocumented hash. It is now registered
  through one path only — `~/.gemini/config/mcp_config.json` with
  every tool eager, so AGY declares the documented
  `mcp_saisoe_browser_open` names — and engine instructions use those
  exact names. The proxy still repairs mangled names defensively
  (PascalCase/camelCase, spaces/dots, dropped hash) back to a declared
  name, no longer duplicates already-streamed prose with a converted
  tool call (cumulative-snapshot streams are delta-decoded), and no
  longer attaches `finishReason: STOP` to functionCall responses,
  which made AGY end the turn instead of executing the tool.
  saisoe-ctl also tolerates AGY's extra `toolSummary` argument.

## [1.4.29] - 2027-01-02

### Removed
- **Hermes Agent removed.** Its install kept failing on the phone
  (venv/git fetch errors on every attempt), so the engine is gone
  rather than left broken. Four engines remain: Claude Code, Codex
  CLI, AGY CLI, OpenCode. Old Hermes sessions stay readable as
  "Engine removed"; the leftover venv, `~/.hermes`, and Hermes
  launcher wrappers are deleted automatically at daemon start. No
  replacement engine was added.

### Fixed
- **AGY browser tool calls rejected over mangled names**: AGY
  namespaces MCP tools with a server hash
  (`saisoe_86a5a797_browser_status`), and combo models emit that
  name in DSML text with spaces/dots or dropped segments
  (`saisoe 86a5a797 browser status`, `86a5a797 browser status`,
  `saisoe 86a5a797.browser status`), so every call failed and the
  model looped retrying. The daemon proxy now maps the emitted name
  back to a tool AGY actually declared in the request (hash/space/
  dot variants, native functionCall parts too), extracts nested
  inline JSON arguments, and accepts unclosed/self-closing invoke
  tags instead of skipping them as unreadable.

## [1.4.28] - 2027-01-02

### Fixed
- **Hermes install died on git https trust anchors** (`error adding
  trust anchors from file: /data/data/com.termux/.../cert.pem`):
  git-remote-https/libcurl ignore `SSL_CERT_FILE` and fall back to
  the compiled-in Termux CA bundle. The prefix bundle is now pinned
  under every name the tools read — `GIT_SSL_CAINFO`,
  `CURL_CA_BUNDLE`, `REQUESTS_CA_BUNDLE`, `NODE_EXTRA_CA_CERTS`
  alongside `SSL_CERT_FILE` — on every spawn (daemon env, child env,
  engine/MCP/wrangler wrappers, shell shim/launcher/bashrc healed).
- **AGY never loaded the browser tools**: AGY reads MCP servers from
  `~/.gemini/config/mcp_config.json`, not from
  `antigravity-cli/settings.json` where they were being written, and
  the built-in saisoe-ctl only existed as an ACP parameter AGY
  ignores. MCP sync now writes the real file, always including the
  `saisoe` entry (env inherited from the AGY process, never on
  disk), cleans the stale settings.json entries, and omits `${VAR}`
  references AGY does not expand. Start a **new AGY session** after
  updating; sessions already running keep their old tool list.

## [1.4.27] - 2027-01-01

### Fixed
- **Hermes install died fetching psutil over https**
  (`git: 'remote-https' is not a git command`): Termux git has its
  exec dir compiled in as the Termux prefix, so it never looked in
  the SaIsoE prefix where `git-remote-https` actually ships (in the
  git package itself). `GIT_EXEC_PATH=$PREFIX/libexec/git-core` and
  `GIT_TEMPLATE_DIR` are now pinned on every spawn — daemon child
  env, engine/terminal sessions, Hermes/uv installer, MCP wrappers,
  9router service, wrangler, shell shim/launcher/bashrc (existing
  bashrc healed). The git package payload check also requires the
  https helper, so a git install missing it reinstalls for real.
  This fixes https clone/fetch for engines and the GitHub connector
  too, not just Hermes.
- **More broken DSML spellings**: missing closing quote with the tool
  name after a stray `>` (`name="mcp_servers> browser_status`),
  `mcp_servers__` prefix with inline JSON arguments, and broken
  `name="board":"instructions"` parameters now parse into real
  function calls. DSML that cannot be parsed at all becomes a short
  "(unreadable tool call skipped)" notice instead of raw markup.

### Added
- **Multi-tab agent browser**: Chrome-like tab strip (active tab,
  close, +), each tab its own WebView. `browser_open` gains
  `new_tab` (default reuses the active tab, unchanged for engines);
  text/snapshot/screenshot act on the active tab; status lists tabs.
- **Browser snapshot refs** (agent-browser pattern, no Electron):
  `browser_snapshot` lists interactive elements of the active tab
  as `@e1`, `@e2`, ... with role/text/selector; `browser_click` and
  `browser_type` accept a ref; `browser_screenshot` with
  `annotate=true` overlays numbered labels matching the refs.

## [1.4.26] - 2027-01-01

### Fixed
- **AGY DSML tool calls still leaked in other spellings**: the
  v1.4.25 rewrite only matched `<|DSML|tool_calls>` exactly, but
  the combo also emits `< | | DSML | | calls>` (double pipes,
  spaces, `calls` wrapper, sometimes no wrapper open tag) with
  bare tool names like `saisoe_board_read`. The proxy parser now
  scans invoke tags tolerantly — single/double ASCII or fullwidth
  pipes, flexible spacing, tool names with or without the
  `mcp__saisoe__`/`mcp__saisoe_` prefix (normalized to the bare
  MCP name AGY registers), `string="true"` parameters kept as
  literal strings — in both streaming and non-streaming replies,
  and streaming holds chunks that end mid-tag so a split marker
  cannot leak as prose.

## [1.4.25] - 2027-01-01

### Fixed
- **Hermes reinstall died with "virtual environment already
  exists"**: a failed first install left its venv behind and
  `uv venv` refused to touch it. The installer is now idempotent
  over leftovers — a valid venv (pyvenv.cfg + bin/python) is
  reused and only pip reruns, a half-made venv is replaced with
  `uv venv --clear`, and a file/symlink squatting on the venv or
  metadata path is cleared first.
- **Engine uninstall/cleanup leftovers**: uninstall and the
  removed-Muse cleanup now clear wrapper/store paths of any kind
  (file, symlink, or leftover directory) instead of silently
  skipping directories. Claude/Codex/AGY/OpenCode installers were
  audited for the same half-made-leftover pattern; they already
  clear-then-replace every destination.
- **Built-in browser never opened for engine commands**: the
  daemon broadcast `browser_command` over the WebSocket but the
  web UI ignored it, so `browser_open` sat in the queue until it
  timed out and the manually opened browser showed `about:blank`.
  The UI now brings the BrowserActivity forward on `browser_open`.
- **AGY tool calls leaked as DSML text**: combo models behind
  9router can emit DeepSeek-style DSML markup instead of Gemini
  `functionCall` parts, so AGY printed it and never ran the tool.
  The AGY Gemini proxy route now rewrites DSML text into real
  `functionCall` parts (streaming and non-streaming).
- **Browser headbar redesigned** Chrome-style: one slim dark row,
  round URL pill with lock/status icon, back/forward/reload icons,
  loading progress line, and a ⋮ menu (Minimize, 9router
  dashboard, Stop browser) instead of square text buttons.

## [1.4.24] - 2027-01-01

### Fixed
- **Hermes install died in `git init`** (`unable to access
  '/data/data/com.termux/files/usr/etc/gitconfig' Permission
  denied`, uv building psutil from git): prefix git has the Termux
  system gitconfig compiled in, unreachable from this app. Every
  spawn now pins git config to the prefix/home via a shared
  `git_env` helper (`GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_SYSTEM`,
  `GIT_CONFIG_GLOBAL`): daemon child env (engines, terminal), the
  daemon's own git, Hermes uv install, MCP stdio test and preset
  wrappers, built-in 9router service, wrangler install/wrapper,
  and the bash shim/launcher/shell-env/bashrc.
- **OpenCode chat spammed watcher errors** (`failed to watch
  directory` EACCES for `/` and `/storage`): the ACP spawn now
  sets upstream's `OPENCODE_EXPERIMENTAL_DISABLE_FILEWATCHER=true`
  (ACP chat does not consume watcher events), and that error class
  no longer surfaces in chat as a backstop for older binaries.

## [1.4.23] - 2027-01-01

### Fixed
- **Built-in 9router install died with an OpenSSL configuration
  error** (`fopen(/data/data/com.termux/files/usr/etc/tls/openssl.cnf)
  Permission denied`): the 9router service environment set
  `SSL_CERT_FILE` but not `OPENSSL_CONF`, so prefix node/npm fell
  back to the Termux path compiled into the binary. The service env
  (install and start) now sets both explicitly via the shared
  `openssl_env` helper, which creates the minimal prefix config on
  demand and falls back to `/dev/null`. The same audit hardened the
  MCP preset wrappers, the MCP stdio test spawn, and the Hermes uv
  install spawn — no node/npm spawn relies on inherited env anymore.

## [1.4.22] - 2027-01-01

### Added
- **Built-in 9router dashboard password button** (Settings -> Models):
  masked by default, Show/Copy on tap via an authenticated daemon
  endpoint. The password is never logged.
- **Import 9router data from shared storage**: Termux's private folder
  is unreadable by other apps, so copy it once in Termux to
  `~/storage/shared/9router-pindah`, then tap Import — no Terminal
  needed in SaIsoE Code. The import validates the 9router structure,
  backs up current data first, refuses while the service is running
  or on symlinks, and can delete the source copy afterwards (it
  contains provider keys).

## [1.4.21] - 2027-01-01

### Added
- **Hermes Agent engine** (Nous Research) replaces Muse Code as the
  fifth engine. Installed from a pinned upstream commit with the
  tested `[termux]` extra into a prefix venv (python + uv + git
  auto-installed); chat sessions run over ACP (`hermes-acp`), the TUI
  is `hermes`. The 9router preset writes the documented custom
  provider into `~/.hermes/config.yaml` (key via `key_env`, never in
  the file), MCP servers sync into the same file, and skills spread
  to `~/.hermes/skills`.
- **Built-in 9router** at the top of Settings -> Models: install the
  pinned npm package into the prefix, Start/Stop/Restart, status,
  optional auto-start, and Open dashboard in the built-in browser.
  Binds 127.0.0.1:20128 only, data in `~/.9router`, generated
  JWT/password (never the upstream default). No more Termux
  dependency: copy `~/.9router` from Termux once, stop the Termux
  instance, start the built-in one, and point the preset below at
  `http://localhost:20128`. A port conflict is a clear error.

### Removed
- **Muse Code engine**: its static binary is killed by Android's
  seccomp filter (SIGSYS) even after the rseq tunable. Old Muse
  sessions stay readable as removed-engine tombstones, and the
  ~500 MB artifact is cleaned up automatically on first start.

### Fixed
- **MCP presets Fetch/SQLite/Memory/Sequential Thinking failed on
  Android**: Fetch/SQLite via `uvx` built native deps (lxml,
  pydantic-core) from source and failed; Memory/Sequential Thinking
  via `npx` hit "Permission denied" on the npx cache bin. Fetch and
  SQLite are now a small built-in Node MCP server shipped with the
  daemon; Memory and Sequential Thinking install once into the prefix
  and run via `node` directly. Existing preset entries are migrated
  automatically.
- **Raw `[acp]` engine logs flooded the chat**: routine OpenCode/AGY
  log lines stay in the daemon log; an MCP server that fails to start
  becomes one short notice per server, and only real errors surface.

## [1.4.20] - 2027-01-01

### Fixed
- **AGY still ran Gemini 4 Neon instead of the 9router combo**: AGY's
  ACP server only advertises its 8 built-in Gemini model labels and
  ignores `customModelsConfig`, so the preset combo never appeared in
  the model picker. AGY now talks to the daemon proxy, which rewrites
  `/v1beta/models/<label>:...` to the preset combo before forwarding
  to 9router, and the picker shows `9router (<combo>)` as the selected
  model. All 8 ACP labels plus helper models are also mapped in
  settings for TUI use. AGY has no NVIDIA fallback (Gemini format is
  not translated).
- **OpenCode ACP "Standalone server exited before reporting
  readiness"**: OpenCode 2.x spawns a private server that takes its
  directory from `PWD` and writes state/db/logs under XDG dirs; the
  ACP spawn now pins `PWD` to the worktree, creates TMPDIR/XDG dirs
  (including `XDG_STATE_HOME`), and surfaces the server logs
  (`OPENCODE_PRINT_LOGS=1`) instead of swallowing them. A standalone
  startup-race failure (fresh-database migration race) is retried
  once with a fresh process.
- **Muse Code chat died with SIGSYS**: Android's app seccomp filter
  traps syscalls bionic never issues (rseq/openat2) with SIGSYS
  instead of ENOSYS, killing the static Linux binary; `--disable-sandbox`
  was already sent. The wrapper now asks glibc not to register rseq
  (`GLIBC_TUNABLES=glibc.pthread.rseq=0`), the prompt file moved from
  unwritable `/tmp` to the prefix tmp, a SIGSYS exit explains itself
  honestly, and the engine card marks Muse experimental on Android.
  `muse login` transport errors are direct-Meta DNS from the static
  binary; with the 9router preset on, no Meta login is needed.

## [1.4.19] - 2027-01-01

### Fixed
- **Muse Code install, again**: on a real phone `bin/saisoe` is the
  multicall symlink to `libsaisoe_box.so`, so writing the shell
  launcher under `bin/saisoe/` died with "File exists (os error 17)"
  after the cached ~500 MB artifact was reused. The launcher now
  skips that path when the symlink occupies it (engines fall back to
  the `bin/bash` shim) and never removes the symlink.
- **Codex CLI update**: a leftover tmp binary from a previous attempt
  made tar extraction fail with the same EEXIST after the 122 MB
  download. Extraction destinations, tmp archives, `current` links,
  wrappers and metadata in every engine installer (Muse, Codex,
  Claude, AGY) are now cleared/replaced safely, and errors name the
  step that failed instead of a raw OS error.
- **OpenCode install 404**: a stale Termux package index pointed at a
  rotated-away `.deb`. A 404 download now refreshes the index once,
  re-resolves, and retries automatically.

## [1.4.18] - 2027-01-01

### Fixed
- **Muse Code install**: a leftover file/directory where the binary or
  `current` link belongs made the install fail with "File exists
  (os error 17)" after the ~500 MB download, leaving status
  "Not installed". Destinations are now replaced safely, a completed
  download that verifies (size + SHA-256) is reused instead of
  downloading again, and a partial download resumes with HTTP Range.
  The same safe-replace pattern now covers the Claude/Codex/AGY
  native installers.

## [1.4.17] - 2027-01-01

### Fixed
- **AGY via 9router**: the preset wrote the combo as
  `"model": "gemini-api://<combo>"`, which AGY does not recognise, so
  it silently fell back to its built-in default `gemini-4-neon` and
  the combo was never requested (visible as a Gemini free-tier 429).
  The combo is now registered under
  `customModelsConfig.customModels` as `gemini-api://<combo>` and
  selected by key (`saisoe-9router`); AGY's known helper/default
  model names are mapped to the combo as well. `modelProvider:
  gemini` plus `GOOGLE_GEMINI_BASE_URL`/`GEMINI_API_KEY` env were
  already correct. Configs re-apply at daemon start, so updating is
  enough; start a new AGY session afterwards.

## [1.4.16] - 2026-12-31

### Fixed
- **Wrangler install**: workerd's postinstall rejects Node's android
  platform ("Unsupported platform: android arm64 LE"), so approving
  scripts could never work on-device. The install now runs
  `npm install -g --ignore-scripts wrangler@^4`, then installs the
  linux-arm64 binary packages explicitly
  (`@esbuild/linux-arm64`, `@cloudflare/workerd-linux-arm64`, versions
  matching the installed wrangler tree, `--os=linux --cpu=arm64
  --force`). Payloads must be aarch64 ELF. workerd is optional: if it
  is missing or unusable, `wrangler dev` is unavailable but
  `--version` and `deploy` still work. A half-failed install no
  longer reads as installed in Packages.

## [1.4.15] - 2026-12-31

### Changed
- **New app icon**: white S with `</>` on black, as adaptive icon
  (foreground/background/monochrome) plus legacy icons for every
  density, padded so the S is never clipped by circle or squircle
  masks. The same artwork is the README logo
  (`docs/assets/logo.png`).

### Fixed
- **Wrangler install**: npm 12 blocks dependency postinstall scripts
  unless approved (`allowScripts`), so esbuild/workerd payloads never
  landed. The install now runs
  `npm install -g --allow-scripts=esbuild,workerd wrangler@^4`,
  approving only those two scripts for that one command.
- **cloudflared "already installed"**: payload verification now
  requires a runnable payload (aarch64 ELF or shebang script, with
  the execute bit), not just >0 bytes, and the Packages Reinstall
  button force-reinstalls for real.

### Added
- **Uninstall buttons**: every installed Packages preset and every
  installed engine can be uninstalled after confirmation. Packages
  remove exactly their recorded files (shared dependencies stay);
  wrangler removes its wrappers and npm-global payload; engines
  remove binary + wrappers while config and old sessions stay, so
  reinstalling restores them as they were.

## [1.4.14] - 2026-12-31

### Added
- **Connectors tab** in Settings: GitHub personal access token and
  Cloudflare API token + Account ID, entered once and stored in
  AndroidKeyStore (masked, never shown again, never written to engine
  configs or `.gitconfig`). Test connection shows the GitHub username
  / Cloudflare account; status and last-test time are kept. Sessions
  and terminals receive `GH_TOKEN`/`GITHUB_TOKEN` (git https via an
  env-reading credential helper) and `CLOUDFLARE_API_TOKEN` /
  `CLOUDFLARE_ACCOUNT_ID`, so git clone/push and wrangler work
  without re-typing or a browser login. Deleting a connector clears
  the vault entries.

- **Multi-engine team**: New Session → Team mode — tick engines
  (Claude, Codex, AGY, OpenCode, Muse), optional area per engine,
  one brief. Each engine gets a connected session in its own git
  worktree/branch (grouped in the sidebar), a shared TEAM.md handoff
  board stating the brief, division of work and the rule not to edit
  another engine's area, and a starting prompt with the roster.
  Connector tokens follow the per-engine toggles. The parallel
  worker cap is respected, >2 engines warns about RAM, and Stop
  team in the sidebar cancels every member session.

### Fixed
- **Recorded-but-broken packages reinstall for real**: installed status
  now verifies the payload binary exists and is >0 bytes (cloudflared
  was recorded while its binary was 0 bytes/missing, so install said
  "already installed" and installed nothing). Broken records log a
  reinstall line, the Packages catalog no longer shows them installed,
  and a fresh extract whose payload is missing/0 bytes is never
  recorded. Applies to every preset, not just cloudflared.
- **Node/npm OpenSSL config**: prefix node has the Termux
  `etc/tls/openssl.cnf` path compiled in, which is another app's
  private directory here, so npm died with `OpenSSL configuration
  error: Permission denied` (wrangler install). `OPENSSL_CONF` now
  points at `$PREFIX/etc/tls/openssl.cnf` (minimal config created when
  absent, `/dev/null` fallback) and `SSL_CERT_FILE` at the prefix CA
  bundle, in the daemon child env, bash shim/launcher, shell-env,
  bashrc, MCP stdio test, and the wrangler install/wrapper.
- **`profilX: Permission denied` noise**: the embedded bash
  `SYS_BASHRC`/`SYS_PROFILE` paths are now patched to `/dev/null`
  instead of nonexistent names inside the inaccessible Termux
  directory (traversal there is denied before ENOENT). Binaries
  already patched to `bash.bashrX`/`profilX` by earlier versions heal
  on daemon start.

## [1.4.13] - 2026-12-31

### Added
- **cloudflared preset** in Settings → Packages (Termux aarch64 build,
  bionic binary, no dependencies): Cloudflare Tunnel daemon for quick
  tunnels and named tunnels, one tap to install.
- **Wrangler preset** in Settings → Packages. Wrangler is not a Termux
  package, so it installs via `npm install -g wrangler@^4` into the
  prefix after its dependencies (npm, glibc, ca-certificates). Its
  native helpers (workerd, esbuild) are glibc aarch64 binaries and run
  through the prefix glibc loader via `bin/saisoe-workerd` /
  `bin/saisoe-esbuild` wrappers, wired in with `MINIFLARE_WORKERD_PATH`
  and `ESBUILD_BINARY_PATH`. `wrangler deploy` is the supported path;
  `wrangler dev` is best-effort because stock workerd bundles tcmalloc,
  which assumes a 48-bit address space many Android kernels do not
  expose, so it may crash on-device.

- **Browser minimize**: the agent browser window now has Back and
  Minimize buttons that return to the main app without closing the
  page (own Android task; WebView, session and cookies stay alive).
  Reopening via the header globe shows the same page, status reports
  Open/Minimized/Closed, and only Stop (or `browser_close`) closes it.
- **Engines use the built-in browser first**: a standing browser-first
  rule is injected into every engine — daemon system preamble (Claude
  every turn; Codex/Muse/OpenCode/AGY first prompt), global instruction
  files (`~/.claude/CLAUDE.md`, `~/.codex/AGENTS.md`,
  `~/.config/opencode/AGENTS.md`, `~/.gemini/GEMINI.md`, managed marker
  block, user content preserved) for TUI sessions, and the saisoe-ctl
  MCP instructions/tool descriptions. External Chrome only when the
  user explicitly asks or the built-in browser fails.

### Fixed
- **Package installs can no longer succeed with a 0-byte payload**: a
  truncated or empty .deb download (size checked against the index),
  an extract that produces no files, a 0-byte `bin/<package>`, or an
  empty package-index download now fail with a clear error instead of
  being recorded as installed.

## [1.4.12] - 2026-12-28

### Removed
- **Eight engines removed** to slim the app down to five: Kilo Code,
  Qwen Code, Kimi Code, MiniMax Code, DeepSeek Harness, OpenClaw,
  Hermes Agent, and ZCode are gone — installers, wrappers, New Session
  and Engines entries, 9router/NVIDIA preset routing, MCP config sync,
  and skill spread for them, plus their API-key fields. Remaining:
  Claude Code, Codex CLI, AGY CLI, OpenCode, and Muse Code, with their
  9router preset, MCP sync (Claude/Codex/OpenCode/AGY), skill spread
  (Claude/Codex/OpenCode), browser agent, and shell shim unchanged.
  Sessions created by a removed engine stay readable and are labelled
  "Engine removed"; they can no longer run (turns and TUI attach are
  refused with an explanation instead of crashing). Config files and
  installed binaries of removed engines on the phone are left untouched.

## [1.4.11] - 2026-12-28

### Fixed
- **Header globe now opens the agent browser**: the globe icon in the
  top header was still wired to the old Live Preview pane, so tapping
  it never opened the agent browser window that engines drive through
  the `browser_*` tools. It now opens the same BrowserActivity as
  Settings → Browser → Open browser (agent page, URL bar, status line
  for manual takeover); outside the Android host it falls back to the
  Settings → Browser tab. Live Preview is unchanged and stays
  reachable via `/preview`, the command palette, and the split-view
  Preview tab.

## [1.4.10] - 2026-12-28

### Fixed
- **`bash.bashrc: Permission denied` at every Bash command**: the Termux
  bash binary has `SYS_BASHRC` compiled in as the Termux path, another
  app's private data directory here, so bash printed the error at every
  interactive start (chmodding our own `etc/bash.bashrc` never helped —
  bash never opened it). The `bin/bash` shim and the `bin/saisoe/bash`
  launcher now exec the real bash with
  `--rcfile $PREFIX/etc/bash.bashrc` unless the caller supplied its own
  `--rcfile`/`--init-file`/`--norc`/`--noprofile`, and the embedded
  Termux `SYS_BASHRC`/`SYS_PROFILE` strings in `bash.real` are patched
  in place to same-length nonexistent names (`--rcfile` alone does not
  suppress `SYS_BASHRC`; only `--norc` does, and it suppresses the
  rcfile too). `etc/bash.bashrc` is guaranteed present, readable, and
  carrying the `LD_LIBRARY_PATH` restore block. Emulator-verified with a
  fake `bash.real` recording its arguments; not yet phone-proven.

### Added
- **Packages presets** for common tools that were missing: `npm`,
  `jq`, `make`, `sqlite` (sqlite3 CLI), `wget`, and `ffmpeg`, with
  version and download size from the package index. Nothing installs
  automatically. The dependency resolver now honours alternative
  dependencies (`nodejs | nodejs-lts`), so installing `npm` no longer
  pulls `nodejs` over an installed `nodejs-lts`.

## [1.4.9] - 2026-12-28

### Added
- **Built-in agent browser**: a separate WebView (phone Chromium, own
  profile and cookies — not full Chrome; sites that block WebViews may
  refuse) driven by every engine through new saisoe-ctl MCP tools
  `browser_open`, `browser_text`, `browser_click`, `browser_type`,
  `browser_screenshot`, `browser_eval`, `browser_close`,
  `browser_status`. Settings → Browser shows the page the agent opened
  with Open/Stop; the browser window has its own URL bar for manual
  takeover. Only http/https opens; `file://`, credential URLs, and the
  daemon's loopback port are refused, other localhost ports work for
  dev-server previews; downloads never start; text and screenshots are
  size-capped; commands time out.
- **Popular MCP presets** in Settings → MCP, one click with automatic
  connection test: Context7, GitHub, Tavily (hosted; keys go to the
  vault), Fetch and SQLite via uvx, Sequential Thinking and Memory via
  npx, plus the built-in SaIsoE Browser. Presets needing a missing
  runtime say so and offer its package (`nodejs-lts` / `uv`). SQLite is
  the archived MCP reference server. No Filesystem preset: saisoe-ctl
  plus each engine's own file tools already cover it.

## [1.4.8] - 2026-12-28

### Fixed
- **Duplicate skill names no longer fail the whole install**: when a
  source contains more than one skill with the same name (e.g. two
  `banner-design` folders), the first copy installs, later duplicates
  are skipped, and the result message reports what was skipped and why
  (identical `SKILL.md` vs different content). Every other skill in
  the source still installs.
- **Skill descriptions from YAML block scalars**: frontmatter
  `description: >` / `|` (folded/literal, with `-`/`+`/indent
  indicators) and quoted values are now parsed, so the Skills tab
  shows the real description instead of a bare `>`. Already-installed
  and bundled skills heal on listing.

## [1.4.7] - 2026-12-28

### Added
- **Bundled ponytail + caveman skills**: 29 skills ship with the app
  (ponytail by DietrichGebert, MIT, `c018488`; caveman by Julius Brussee,
  Apache-2.0/MIT, `95227c7`; see `third_party/NOTICE.md`). They are seeded
  on daemon start and spread to supported engines like installed skills.
  Disabling or deleting a bundled skill survives updates; deleted ones
  only return via Settings → Skills → Restore bundled skills.

### Fixed
- **Multi-skill sources install**: skill install (GitHub repo/tree URL, zip,
  folder) now scans recursively for `SKILL.md` files. A repo bundling
  several skills under e.g. `skills/<name>/SKILL.md` (such as
  dietrichgebert/ponytail, which previously failed with "no SKILL.md
  found") installs all of them as separate skills and lists them in the
  UI; the optional name only applies when the source contains exactly one
  skill. GitHub "Download ZIP" archives with the `<repo>-main/` wrapper
  folder work too. The no-skill error now explains what was searched.
- **`bash.bashrc: Permission denied`** noise at the start of Claude Bash
  sessions: `$PREFIX/etc` and its startup files (`bash.bashrc`, `profile`)
  are made readable on daemon start and after package installs, and a
  minimal `bash.bashrc` is created when missing. Existing file contents
  are never rewritten.

## [1.4.6] - 2026-12-28

### Added
- **MCP Tab**: Settings gains an MCP tab (Engines, Models, MCP, Skills,
  Packages, System). Add an MCP server once — stdio (command/args/env) or
  HTTP/SSE (URL/headers) — test the connection from the daemon
  (initialize + tools/list, tool names shown), enable/disable, and it is
  merged into every supported engine's config: Claude Code
  (`~/.claude.json` mcpServers), Codex (`[mcp_servers.*]`), OpenCode and
  Kilo (`mcp`), Qwen and AGY (`mcpServers`), OpenClaw (`mcp.servers`),
  Hermes (`mcp_servers` in config.yaml). Your own config entries are
  preserved; disabling or deleting removes exactly the managed entries.
  Env/header values are stored in AndroidKeyStore and referenced by name
  in engine configs, never written in plain text where the engine
  supports references. Muse Code, Kimi, MiniMax, DeepSeek and ZCode
  have no proven MCP config format yet and are shown as not yet
  supported in the tab instead of being guessed. AGY's format follows
  the Gemini-family settings file and is not yet proven on a phone.
- **Skills Tab**: install a skill once from a GitHub URL (repo,
  /tree/branch/path, or raw SKILL.md), a zip file, or a folder on the
  phone. Skills are stored centrally (`~/.saisoe/skills`), validated
  (SKILL.md required, symlinks/traversal/oversized trees refused, scripts
  never executed), and spread to Claude Code, Codex, OpenCode, Qwen,
  OpenClaw and Hermes skills folders. Enable/disable/delete updates every
  engine; a folder you placed yourself is never overwritten. Kilo and
  AGY skills folders are not yet proven and are shown as not yet
  supported.
- MCP configs and skill spread are re-synced on every daemon start, so
  engines installed later pick them up. Tested in the emulator before
  release (daemon API: MCP add/test/sync, skill install/spread/disable,
  shell test); not yet tested on a phone with real engines.

## [1.4.5] - 2026-12-28

### Fixed
- **Bash Shim Prefix Resolution**: v1.4.4's shim resolved its own prefix
  with `dirname`, itself a prefix binary that cannot load before
  `LD_LIBRARY_PATH` is restored — on a real phone `dirname` failed with
  the same `libandroid-support.so` linker error, the prefix resolved
  wrong, and the shim fell back to `/system/bin/sh` where prefix binaries
  (`uname`, ...) still could not load. Every generated launcher/shim/
  wrapper script (bin/bash shim, bin/saisoe/bash, bin/saisoe-shell, all
  engine wrappers, the open-url wrapper) now resolves the prefix with
  shell parameter expansion and `cd`/`pwd` builtins only — no external
  command runs before `LD_LIBRARY_PATH` is set. Wrapper `mkdir` calls
  that ran after `unset LD_LIBRARY_PATH` now restore it inline.
- **Shell Diagnostic**: the Settings → System *Shell test* now runs with
  a clean environment (no `PREFIX`, no `LD_LIBRARY_PATH`) and PATH
  pointing at the prefix, and checks `uname`/`dirname` plus the restored
  `LD_LIBRARY_PATH`, exactly the conditions engines spawn under. Not yet
  re-tested on a phone.

## [1.4.4] - 2026-12-28

### Fixed
- **bin/bash Shim**: v1.4.3 still failed on a real phone in brand-new
  Claude and Codex sessions — Codex's own command log showed it spawning
  `$PREFIX/bin/bash -lc ...` directly, ignoring `SHELL` /
  `CLAUDE_CODE_SHELL`, and the real bash ELF cannot load without
  `LD_LIBRARY_PATH=$PREFIX/lib` (its embedded RUNPATH points at the Termux
  prefix). The fix no longer relies on environment variables: `$PREFIX/bin/bash`
  is now a small system-shell shim that restores the prefix libraries and
  execs the real bash, moved to `$PREFIX/bin/bash.real`. The daemon installs
  it on every start and after every package install (a bash package update
  extracting over the shim is re-shimmed), idempotently, without touching a
  foreign `bin/bash`. Children inherit the restored `LD_LIBRARY_PATH`, so
  other prefix binaries load too.
- **Shell Diagnostic**: Settings → System now shows the daemon version and
  a *Shell test* button that runs `bin/bash -lc 'echo ok; uname -a'` from
  the daemon exactly the way engines spawn it, reporting shim/real-bash
  status and output. Not yet re-tested on a phone.

## [1.4.3] - 2026-12-28

### Fixed
- **Bash Tool Shell Name**: v1.4.2's launcher was still rejected on a real
  phone — Claude Code only honours `$SHELL` / `CLAUDE_CODE_SHELL` when the
  basename is `bash` or `zsh`, so `bin/saisoe-shell` was ignored and the
  real `$PREFIX/bin/bash` was spawned directly, dying at load time
  (`libandroid-support.so not found`). The launcher now also lives at
  `$PREFIX/bin/saisoe/bash` (basename `bash`, same script, copy kept at
  `bin/saisoe-shell`), every engine wrapper points `SHELL` there, the
  Claude wrapper also sets `CLAUDE_CODE_SHELL`, and daemon-spawned
  terminals/sessions use it too. Existing installs heal on update — no
  engine/bootstrap reinstall — but sessions started before the update keep
  their old shell, so start a new session after updating. Not yet
  re-tested on a phone.

## [1.4.2] - 2026-12-28

### Added
- **Models Settings Tab**: Settings tabs are now Engines, Models, Packages,
  System. The 9router preset and NVIDIA NIM backup moved from Engines to the
  new Models tab, unchanged otherwise.
- **Scan Models**: both sections have a *Scan models* button that lists the
  models the entered key can actually use (`GET /v1/models` via the daemon;
  NVIDIA rotates through the pasted keys on 401/403/429). Results appear in a
  searchable picker — tap a model to fill the field, or keep typing manually.
  Saving a preset with a key also scans once automatically. Keys are never
  logged or shown back. Not yet tested on a phone against a real 9router /
  NVIDIA account.

- **Clang Package**: Packages tab now offers `clang` (Termux package with
  its dependencies, installed version/size shown when known); after install
  `cc` is linked to `clang` in `$PREFIX/bin` when missing, so build scripts
  calling `cc`/`gcc`-style names work. Not yet tested on a phone.

### Fixed
- **Bash Tool Still Broken (real fix)**: v1.4.1's `BASH_ENV`/`claude-env.sh`
  restore never ran, because engines spawn `$SHELL=$PREFIX/bin/bash`
  directly with `LD_LIBRARY_PATH` unset and bash died at load time
  (`libandroid-support.so not found`) before sourcing anything. A new
  `$PREFIX/bin/saisoe-shell` launcher (system `sh` shebang) now restores
  `$PREFIX/lib` and execs the real bash; all glibc engine wrappers
  (Claude, Codex, Kilo, Muse, AGY) point `SHELL` at it, the daemon rewrites
  the launcher on every start, and daemon-spawned terminals prefer it too.
  Existing installs heal on update — no engine/bootstrap reinstall. The
  same audit covered all 13 engines: npm engines (Qwen, Kimi, MiniMax,
  DeepSeek, OpenClaw, ZCode) and Hermes now also export
  `SHELL=$PREFIX/bin/saisoe-shell` (they already carried
  `LD_LIBRARY_PATH`), and every SaIsoE-written engine wrapper (Kilo, npm
  engines, Hermes, ZCode, AGY — previously only Claude/Codex/Kilo/Muse)
  refreshes on daemon start. Not yet re-tested on a phone.

## [1.4.1] - 2026-12-28

### Fixed
- **Bash Tool Library Path**: Claude/Codex Bash tools failed with
  `libandroid-support.so not found` because the engine wrappers unset
  `LD_LIBRARY_PATH`. `etc/claude-env.sh` and the new `etc/shell-env.sh`
  (wired via `BASH_ENV`/`ENV` in the Claude, Codex, Kilo and Muse
  wrappers) now restore `$PREFIX/lib` for spawned shells. Wrappers refresh
  on app update, so existing installs pick this up without reinstalling.
  Not yet re-tested on a phone.
- **Claude Tier Models**: the 9router preset now also sets
  `ANTHROPIC_DEFAULT_OPUS_MODEL`, `ANTHROPIC_DEFAULT_SONNET_MODEL`,
  `ANTHROPIC_DEFAULT_HAIKU_MODEL` and `ANTHROPIC_SMALL_FAST_MODEL` to the
  combo, so Claude Code no longer asks 9router for `claude-sonnet-5`-style
  names the combo does not know.

### Added
- **NVIDIA NIM Backup (multi-key auto-rotate)**: Settings → Engines →
  *NVIDIA NIM (backup 9router)* accepts many `nvapi-` keys (one per line)
  plus a model. When set, Claude Code, Codex, OpenCode, Kilo, Qwen,
  OpenClaw, Hermes, Muse Code and Direct API talk to a daemon proxy that
  tries 9router first and, on 429/5xx or connection failure, falls back to
  hosted NVIDIA NIM (Chat Completions) with round-robin key rotation and a
  60-second cooldown for rate-limited keys. Anthropic Messages and OpenAI
  Responses are translated both ways, including streaming and tool calls.
  Keys stay in AndroidKeyStore and are only used by the daemon proxy —
  never written to engine configs or engine/terminal environments. AGY is
  not proxied and keeps talking to 9router directly. **Not yet tested on a
  phone or against real NVIDIA endpoints.**
- **Muse Code Engine**: Meta's `muse` CLI as the 13th native engine.
  The installer downloads the official `aarch64_linux` artifact from
  Meta's stable channel manifest and verifies size + SHA-256 (large
  download, hundreds of MB; auto-update disabled). With the 9router preset
  on it runs through the daemon proxy (`--provider meta --base-url
  <proxy>/v1`, `META_API_KEY` = 9router key, `MUSE_MODEL` = combo), the
  proxy serves the proprietary `/muse-code/models` catalog, and the
  NVIDIA backup applies. Session invocations pass the official
  `--disable-sandbox` flag because bubblewrap namespaces are unavailable
  to Android apps. **Binary execution, sandbox behaviour and catalog
  acceptance are not yet tested on a phone.**

### Removed
- The About box in Settings → System (fork credit stays in README and
  this changelog).

## [1.4.0] - 2026-12-28

SaIsoE Code begins here: a fork based on Prabu Code v1.3.1 (entries below are
the upstream history). Rebranded throughout — package
`id.volvasight.saisoecode`, own icon, `.saisoe` context board, `saisoe-ctl`
MCP, `SAISOE_*` environment, OTA from `volvasight/saisoe-code` — with the
original MIT/Apache-2.0 copyright and license texts kept.

### Added
- **9router Preset**: one address + key + model/combo in Settings drives
  Claude Code, Codex, OpenCode, Kilo, Qwen, OpenClaw, Hermes, AGY and the
  Direct API **9router** provider. The address is canonicalised (endpoint
  suffixes stripped, reverse-proxy prefixes kept, unknown suffixes such as
  `/v1/models` rejected); localhost/Tailscale addresses are accepted. The key
  stays in AndroidKeyStore, reaches only those engines, and engine configs
  reference it by environment variable. AGY via 9router is not yet proven
  end-to-end.

### Fixed
- **Ollama Address**: Settings wrote `OLLAMA_HOST` while Direct API read
  `OLLAMA_BASE_URL`, so the saved address never took effect. Settings now
  writes `OLLAMA_BASE_URL` (bare host or `/v1` URL), the legacy value is
  migrated, and `ANTHROPIC_BASE_URL` is reachable from Settings too.

## [1.3.1] - 2026-12-27

### Added
- **Terminal Messages in Chat**: what you and Claude Code say in a session's Terminal tab now also appears in its chat, and is included in handoffs and in what other agents can read. After `/clear` or `/resume` in the terminal, chat continues that same conversation. Other engines will follow.

### Fixed
- **Better Context Suggestions**: the composer no longer suggests a session whose last turn failed, offers context again when your own message failed, and lets you tap the name to choose another session.
- **Repeated Tool Calls**: OpenCode, AGY and other ACP agents recorded the same tool call up to three times. Each call is now recorded once and updated as details arrive.
- **Reading Other Sessions**: `saisoe_session_read` shortens long tool input and output, and can return only the messages (`messages_only`), so agents spend fewer tokens on it.

## [1.3.0] - 2026-12-27

### Security
- **API Keys Only Where Needed**: every engine, installer and agent command received all saved API keys. Claude Code, AGY, Codex, Kimi, MiniMax, DeepSeek and ZCode now get only their own provider's key, and package installs and commands run by Direct LLM agents get none. Engines that work with many providers (OpenCode, Kilo, Qwen, OpenClaw, Hermes) and terminals you open yourself still get all of them.

### Added
- **Bring Context Into an Open Chat**: when work has moved on in another session of the project, the composer offers to send that session's context along with your next message.

### Fixed
- **Handoff Goal**: a short opening message such as "read this session" is no longer used as the goal when there is something more specific, and handoffs from long sessions list the main requests along the way.
- **Changed Files in Handoffs**: projects without Git now list files changed by shell commands too.
- **Last Terminal Row**: it is no longer cut off by the key bar, and symbols such as `⏵` in Claude Code's status line are shown instead of a box.

## [1.2.3] - 2026-12-27

### Security
- **Limited Tokens for Agents**: agents and terminals received the daemon's master token, which could also approve their own requests, delete sessions and replace saved API keys. Each session now gets its own token that only opens the `saisoe_*` tools and `saisoe-open-url`, and that stops working when the session is deleted or the app restarts.
- **Approval Setting Cannot Be Raised**: an agent that must ask for approval can no longer start a worker or handoff that runs without asking.

### Fixed
- **Terminal Says Why It Closed**: when chat takes over an agent, or refuses to open its terminal, the Terminal tab now explains it instead of showing `code ?`.
- **Terminal Right After a Turn**: opening the Terminal tab at the moment a turn finished could be refused as still working. It now waits briefly for the agent to exit.
- **Terminals That Never Ended**: a process started at the same moment could inherit another terminal's descriptors, leaving that terminal shown as live after its program had exited.
- **Handoffs Carry Context**: a short instruction such as "continue" was copied into the goal, summary and next steps, leaving the next agent without context. Handoffs now include the original request, the latest user messages, the previous agent's last reply, and files changed by any engine, and point to `saisoe_session_read` for the rest.
- **Untouched Board Templates**: `PLAN.md`, `DECISIONS.md` and `BOARD.md` are no longer sent to agents until someone edits them.
- **Crash on Long Non-ASCII Text**: shortening a diff, board document or file could panic when the cut fell inside a character such as `—`.

## [1.2.2] - 2026-12-27

### Fixed
- **Updates Found While the App Stays Open**: the update check ran only once at launch. It now runs again when you return to the app, at most once an hour.
- **Repeated Update Offer**: v1.2.1 kept offering itself as an update because the daemon still carried the previous build number. A test now keeps the version numbers in step.

## [1.2.1] - 2026-12-27

### Fixed
- **`grep` and `find` in Claude Code Sessions**: Claude's built-in replacements failed with exit code 127 under the glibc loader, so agents could mistake a failed search for no results. The launcher now restores the commands installed in the prefix, without modifying the official binary, and existing installations are updated when the app starts.
- **One Agent Process per Session**: a finished turn no longer drops the cancel handle of the turn that replaced it, so a third message or **Stop** always reaches the running agent. Each session now waits for its previous agent process to exit before resuming the conversation.
- **Terminal and Chat No Longer Compete**: opening the Terminal tab while chat is working is refused instead of starting a second `--resume` process, and a new chat message closes the agent terminal first. Agent terminals stopped by a signal are not replaced by a fresh agent.
- **`pkg` / `saisoe` / `saisoe-ctl` After APK Updates**: links in `$PREFIX/bin` that still point to the previous APK directory are now detected and replaced.

## [1.2.0] - 2026-12-27

### Added
- **Power Composer**: Slash command palette (`/`), `@file` workspace mention picker with keyboard navigation, image attachments (paste or Android file picker via `WebChromeClient.onShowFileChooser`), and native voice dictation (`RecognizerIntent`) with graceful fallback when unavailable.
- **Git, PR & Issues Inspector**: Per-file staging/unstaging checkboxes, discard confirmation, branch switcher and creation, Pull/Push/Merge/Delete Worktree controls, offline Conventional Commit message drafting, inline GitHub PR creation, Batch Diff Review queue (`Queue` + `Send Now`), and a GitHub Issues tab with one-tap **Work on Issue** worktree setup.
- **Lightweight Syntax Highlighting**: Zero-dependency monochrome-balanced code and diff line tokenizer across `MarkdownBody` and `DiffFilesPane`.
- **Embedded Live Preview & Design Mode**: Auto-discovery of local dev servers (`/proc/net/tcp`, `/proc/net/tcp6`, and PTY URLs), same-origin loopback proxy with CSP/XFO stripping, and a **Design Mode** visual element picker that quotes selectors, computed styles, and HTML directly into chat.
- **Tablet Split View & Command Palette**: Side-by-side Chat + Terminal/Preview split mode on tablet/desktop viewports (`>= 960px`) without remounting PTY or preview state, plus a global `Ctrl/Cmd+K` **Command Palette** across actions, sessions, projects, and files.

## [1.1.1] - 2026-12-27

### Added
- **Global Permission Profile** (`Ask` / `Workspace` / `Full Auto`, default `Workspace`) in **Settings → Runtime** and `GET/POST /api/settings` (`permission_profile`), setting safe defaults for new sessions, Claude Code permission modes, and Codex sandbox modes.
- **Native Android Background Approval Notifications**: IPC channel (`SAISOE_ANDROID_IPC=1`) from `saisoe-daemon` to `SaisoeService` delivers attention alerts and Approve / Deny notification actions (`PendingIntent.getForegroundService` on API 26+) when the app is backgrounded.
- **Incremental Event Replay**: Added `GET /api/sessions/:id/events?since_seq=<seq>` backed by `DbHandle::list_events_since` for zero-gap WebSocket reconnect recovery.

### Changed & Optimized
- **Process Hygiene & RAM Guard**: `PtyManager::kill` now terminates full Unix process groups (`SIGTERM` → `SIGKILL`) with `kill_all()` on shutdown; `AcpManager` enforces an LRU pool cap (default 3) and 10-minute idle TTL reaper via lock-free atomic activity tracking.
- **Event-Driven Orchestrator**: Replaced 120ms SQLite polling in `wait_for_sessions` with broadcast-driven `tokio::select!` (`SessionUpdated`) plus a 2s safety tick.
- **Smart Dynamic WakeLock & Resilient Supervisor**: `SaisoeService` acquires `PARTIAL_WAKE_LOCK` only while turns or PTYs are active (releasing 30s after idle, 30m safety timeout) and resets restart backoff after 60s of healthy uptime.
- **WebSocket & Rendering Performance**: Persistent global `/ws/events` connection (never disconnects on session switch) with exponential backoff (`500ms → 5s`), `requestAnimationFrame` delta batching, code-split `TerminalPane` (deferred mount) and `SettingsModal` via `React.lazy`, memoized `MarkdownBody` & `AssistantMessageBubble`, and long-line parser guards.

### Security
- **Loopback-Only Cleartext HTTP**: Replaced global `usesCleartextTraffic="true"` with `android/res/xml/network_security_config.xml` permitting cleartext strictly for `127.0.0.1` and `localhost`.
- **Safe Codex Default**: Changed default/fallback Codex sandbox mode from `danger-full-access` to `workspace-write`.
- **Secret Hygiene**: Applied `chmod 0600` + RAII deletion (`TempFileGuard`) on Claude CLI `saisoe-mcp-<sid>.json` temp files and stripped `?token=` from browser/WebView URLs after session auth.

## [1.1.0] - 2026-12-27

### Added
- **Expanded from 4 to 12 Native Android ARM64 CLI Engines** (zero PRoot):
  - **Kilo Code** (`kilo_cli`) — static ARM64 musl tarball from `Kilo-Org/kilocode` Releases with SHA-256 verification against `kilo-cli-SHA256SUMS`, ACP v1 (`kilo acp`), and TUI resume (`kilo --session <id>`).
  - **Qwen Code** (`qwen_cli`) — native Bionic Node 24 LTS (`@qwen-code/qwen-code`), ACP v1 (`qwen --acp`), and TUI resume (`qwen --resume <id>`).
  - **Kimi Code** (`kimi_cli`) — native Bionic Node 24 LTS (`@moonshot-ai/kimi-code`), ACP v1 (`kimi acp`), and TUI resume (`kimi --session <id>`).
  - **MiniMax Code** (`minimax_cli`) — native Bionic Node 24 LTS (`@minimax-ai/code`, bin `mcode`), ACP v1 (`mcode acp`), and TUI resume (`mcode --session <id>`).
  - **DeepSeek Harness** (`deepseek_cli`) — native Bionic Node 24 LTS (`@deepseek-ai/dsh`, bin `dsh`), ACP v1 (`dsh --profile acp`), and TUI (`dsh --profile tui`).
  - **OpenClaw** (`openclaw_cli`) — native Bionic Node 24 LTS (`openclaw`), ACP v1 (`openclaw acp`), and TUI resume (`openclaw tui --session <id>`).
  - **Hermes Agent** (`hermes_cli`) — native Bionic Python 3.14 + `uv` isolated venv (`hermes-agent` with git fallback), ACP v1 (`hermes acp`), and TUI resume (`hermes --resume <id>`).
  - **ZCode** (`zcode_cli`) — native Bionic Node 24 LTS + `pnpm` source build of `zai-org/ZCode` `@zcode/cli`, headless `stream-json` adapter (`zcode_cli.rs`), and TUI resume (`zcode --resume <id>`).
- **Unified Engine Registry & API**: Added `GET /api/engines/status`, `POST /api/engines/:id/install`, `"engines"` field in `GET /api/info`, `nodejs-lts` & `uv` package presets, and 6 new encrypted API key slots (`KILOCODE_API_KEY`, `DASHSCOPE_API_KEY`, `MOONSHOT_API_KEY`, `MINIMAX_API_KEY`, `DEEPSEEK_API_KEY`, `ZHIPU_API_KEY`).
- **Mobile-First 12-Engine UI**: Filter pills (`All` / `Installed` / `Not installed`) and `Terminal` buttons in Settings → Engines, collapsible extra API keys section, compact Home Canvas quick-pills with `More` bottom sheet, scrollable ready-first `NewSessionModal`, 12-engine `TerminalPane` launcher, and cross-engine `HandoffModal`.

## [1.0.0] - 2026-12-27

First public open-source release of SaIsoE Code.

### Added
- **Default Out-of-the-Box Auto-Update**: Pre-configured default OTA feed (`volvasight/saisoe-code`) resolving to GitHub Releases `latest/download/manifest.json` (overridable or disableable in **Settings → System → Updates**).
- **Hybrid 2-Tier OTA System**:
  - Instant SHA-256 verified **Web Hot-OTA** (`saisoe-web-vX.Y.Z.tar.gz`) with atomic swap, rollback backup (`files/web.backup`), archive traversal/symlink rejection, and `Cache-Control: no-cache` HTML headers.
  - In-app **1-Tap APK Updater** via pure-platform `ApkFileProvider` + `REQUEST_INSTALL_PACKAGES` and automatic unknown-sources permission resume.
  - Release packaging script (`scripts/build-ota.sh`) and automated GitHub Actions release workflow (`.github/workflows/release.yml`) with keystore guard.
- **Mobile-First Agent UI**: Single-row header, slide-over edge-swipe drawer & inspector sheet, Home Canvas with quick-agent switcher & Instant Start, grouped/humanized tool activity timeline, smart auto-scroll FAB, floating composer with BottomSheet pickers, `Dark | Light | System` themes, monochrome text wordmark, and native Android Back integration.
- **Unified Native CLI Engines**: Built-in support for **Claude Code** (native `glibc`), **OpenCode** (ACP v1 & TUI with free promo models), **AGY CLI** (Google Antigravity ACP v1 & TUI), **Codex CLI** (static musl), Direct API providers, and Remote SSH Hosts inside one consolidated `Engines` tab.
- **Connected Multi-Agent Orchestration**: Handoff packets, parallel Git worktree workers, shared Context Board (`.saisoe/context/{PLAN,DECISIONS,BOARD}.md`), and `saisoe-ctl` MCP server (9 tools).
- **Open-Source Community Setup**: CI workflow (`ci.yml`), `CONTRIBUTING.md`, `CODE_OF_CONDUCT.md`, `SECURITY.md`, `docs/ARCHITECTURE.md`, and Issue/PR templates.
