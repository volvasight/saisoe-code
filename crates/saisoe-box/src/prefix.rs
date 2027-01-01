use anyhow::{anyhow, Result};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

/// Standard Termux Android package ID (exactly 10 bytes). Termux packages hardcode
/// `/data/data/com.termux/files/usr` as their prefix.
pub const TERMUX_PKG: &str = "com.termux";

/// SaIsoE Code Android package ID. It is longer than `com.termux`, so the old
/// zero-shift in-place ELF string rewrite cannot be used for it: text files and
/// symlinks are rewritten with the full package ID (length may change), while
/// binary files keep their embedded strings (see `rewrite_file_bytes`).
pub const DEFAULT_SAISOE_PKG: &str = "id.volvasight.saisoecode";

/// Removes a file, symlink, or directory tree; missing is fine. Plain
/// `remove_file` fails on a leftover directory, which then makes the
/// following rename/symlink die with EEXIST (Muse install, v1.4.17
/// phone report: 500 MB downloaded, then "File exists (os error 17)").
pub fn remove_path_any(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Err(_) => Ok(()),
        Ok(md) if md.is_dir() => Ok(std::fs::remove_dir_all(path)?),
        Ok(_) => Ok(std::fs::remove_file(path)?),
    }
}

/// Moves `src` onto `dest`, replacing whatever already sits there
/// (file, symlink, or non-empty directory). Atomic rename first; on
/// failure the destination is removed and the rename retried once.
pub fn replace_path(src: &Path, dest: &Path) -> Result<()> {
    if std::fs::rename(src, dest).is_ok() {
        return Ok(());
    }
    remove_path_any(dest)?;
    std::fs::rename(src, dest)?;
    Ok(())
}

/// `create_dir_all` that also clears a leftover file/symlink sitting
/// where the directory belongs instead of failing with EEXIST.
pub fn ensure_dir(path: &Path) -> Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    // A leftover file/broken symlink anywhere in the chain (not just
    // the leaf) makes create_dir_all die with EEXIST; clear blockers
    // top-down. A symlink TO a directory is fine and kept.
    let mut chain: Vec<&Path> = Vec::new();
    let mut cur = Some(path);
    while let Some(p) = cur {
        chain.push(p);
        cur = p.parent();
    }
    for p in chain.iter().rev() {
        if p.symlink_metadata().is_ok() && !p.is_dir() {
            remove_path_any(p)?;
        }
    }
    std::fs::create_dir_all(path)?;
    Ok(())
}

/// Shell snippet that puts the prefix libraries back on `LD_LIBRARY_PATH`.
///
/// The glibc engine wrappers must `unset LD_LIBRARY_PATH` before exec, or the
/// glibc loader picks up bionic libraries. But the shell those engines spawn
/// for their Bash tool is a bionic prefix binary (`$PREFIX/bin/bash`) that
/// needs `libandroid-support.so` from `$PREFIX/lib`; without this it dies
/// with `CANNOT LINK EXECUTABLE ... library "libandroid-support.so" not
/// found`. Sourcing this snippet in the spawned shell (Claude's
/// `CLAUDE_ENV_FILE`, bash's `BASH_ENV`, sh's `ENV`) restores it without
/// leaking the path into the glibc engine process itself. Idempotent: the
/// prefix lib dir is only prepended when it is not already present.
pub const LD_LIBRARY_PATH_SNIPPET: &str = "if [ -n \"${PREFIX:-}\" ] && [ -d \"$PREFIX/lib\" ]; then\n  case \":${LD_LIBRARY_PATH:-}:\" in\n    *\":$PREFIX/lib:\"*) ;;\n    *) export LD_LIBRARY_PATH=\"$PREFIX/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}\" ;;\n  esac\nfi\n";

/// Shell snippet pointing OpenSSL at the prefix config. Termux node/npm
/// binaries have `/data/data/com.termux/files/usr/etc/tls/openssl.cnf`
/// compiled in; on a SaIsoE install that is another app's private dir, so
/// node dies at startup with `OpenSSL configuration error: ... Permission
/// denied` (wrangler install, v1.4.13 phone report). `OPENSSL_CONF`
/// overrides the compiled-in path. Falls back to `/dev/null` (valid empty
/// config) when the prefix file is absent; never overrides a config the
/// caller already chose that is readable. Also points `SSL_CERT_FILE` at
/// the prefix CA bundle when present. Builtins only.
pub const OPENSSL_ENV_SNIPPET: &str = concat!(
    "if [ -n \"${PREFIX:-}\" ] && [ -r \"$PREFIX/etc/tls/openssl.cnf\" ]; then\n",
    "  export OPENSSL_CONF=\"$PREFIX/etc/tls/openssl.cnf\"\n",
    "elif [ -z \"${OPENSSL_CONF:-}\" ] || [ ! -r \"${OPENSSL_CONF:-}\" ]; then\n",
    "  export OPENSSL_CONF=/dev/null\n",
    "fi\n",
    "if [ -n \"${PREFIX:-}\" ] && [ -r \"$PREFIX/etc/tls/cert.pem\" ]; then\n",
    "  export SSL_CERT_FILE=\"$PREFIX/etc/tls/cert.pem\"\n",
    "  export GIT_SSL_CAINFO=\"$PREFIX/etc/tls/cert.pem\"\n",
    "  export CURL_CA_BUNDLE=\"$PREFIX/etc/tls/cert.pem\"\n",
    "  export REQUESTS_CA_BUNDLE=\"$PREFIX/etc/tls/cert.pem\"\n",
    "  export NODE_EXTRA_CA_CERTS=\"$PREFIX/etc/tls/cert.pem\"\n",
    "fi\n",
);

/// Ensures `$PREFIX/etc/tls/openssl.cnf` exists (minimal valid config,
/// created only when missing/empty; a package-provided file is kept) and
/// returns its path. See [`OPENSSL_ENV_SNIPPET`] for why this matters.
pub fn ensure_openssl_config(prefix: &Path) -> PathBuf {
    let path = prefix.join("etc/tls/openssl.cnf");
    let empty = std::fs::metadata(&path)
        .map(|m| m.len() == 0)
        .unwrap_or(true);
    if empty {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(
            &path,
            "# [SaIsoE Code] Minimal OpenSSL config; the compiled-in Termux\n             # path is unreachable from this app, so OPENSSL_CONF points here.\n",
        );
    }
    path
}

/// `OPENSSL_CONF`/`SSL_CERT_FILE` pairs for child processes that run
/// prefix node/npm/OpenSSL binaries directly (daemon env, MCP stdio,
/// wrangler install). Creates the minimal config when absent.
pub fn openssl_env(prefix: &Path) -> Vec<(String, String)> {
    let conf = ensure_openssl_config(prefix);
    // If the prefix config could not be created/read, /dev/null is a
    // valid empty config; pointing at a missing file would reproduce
    // the very startup failure this exists to prevent.
    let conf = if conf.is_file() {
        conf.to_string_lossy().to_string()
    } else {
        "/dev/null".to_string()
    };
    let mut env = vec![("OPENSSL_CONF".to_string(), conf)];
    let cert = prefix.join("etc/tls/cert.pem");
    if cert.is_file() {
        // git-remote-https/libcurl ignore SSL_CERT_FILE and fall back
        // to the compiled-in Termux bundle (another app's private dir:
        // "error adding trust anchors from file: /data/data/com.termux/
        // .../cert.pem", Hermes install v1.4.27 phone report). Pin the
        // CA bundle under every name the prefix tools actually read:
        // git (GIT_SSL_CAINFO), curl CLI (CURL_CA_BUNDLE), Python
        // requests (REQUESTS_CA_BUNDLE), node (NODE_EXTRA_CA_CERTS).
        let cert = cert.to_string_lossy().to_string();
        for key in [
            "SSL_CERT_FILE",
            "GIT_SSL_CAINFO",
            "CURL_CA_BUNDLE",
            "REQUESTS_CA_BUNDLE",
            "NODE_EXTRA_CA_CERTS",
        ] {
            env.push((key.to_string(), cert.clone()));
        }
    }
    env
}

/// Shell snippet pointing git at prefix/home config. Termux git has
/// `/data/data/com.termux/files/usr/etc/gitconfig` compiled in as the
/// system config; on a SaIsoE install that is another app's private
/// dir, so even `git init` dies with `unable to access ... Permission
/// denied` (Hermes install: uv building psutil from git, v1.4.23
/// phone report). `GIT_CONFIG_NOSYSTEM=1` skips the compiled-in
/// system file entirely; `GIT_CONFIG_SYSTEM`/`GIT_CONFIG_GLOBAL`
/// pin the files git does read to the prefix and the app home
/// (where the connector credential helper lives). Builtins only;
/// `$PREFIX`/`$HOME` must already be set by the caller.
pub const GIT_ENV_SNIPPET: &str = concat!(
    "export GIT_CONFIG_NOSYSTEM=1\n",
    "if [ -n \"${PREFIX:-}\" ]; then export GIT_CONFIG_SYSTEM=\"$PREFIX/etc/gitconfig\"; fi\n",
    "if [ -n \"${HOME:-}\" ]; then export GIT_CONFIG_GLOBAL=\"$HOME/.gitconfig\"; fi\n",
    "if [ -n \"${PREFIX:-}\" ]; then export GIT_EXEC_PATH=\"$PREFIX/libexec/git-core\"; export GIT_TEMPLATE_DIR=\"$PREFIX/share/git-core/templates\"; fi\n",
);

/// Ensures `$PREFIX/etc/gitconfig` exists (empty is valid; a
/// package-provided file is kept) and returns its path.
pub fn ensure_git_config(prefix: &Path) -> PathBuf {
    let path = prefix.join("etc/gitconfig");
    if !path.is_file() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&path, "# [SaIsoE Code] System git config (prefix-local).\n");
    }
    path
}

/// `GIT_CONFIG_*` pairs for child processes that may run prefix git
/// directly or transitively (uv/pip building from git, npm git deps,
/// engines, MCP servers, terminal). See [`GIT_ENV_SNIPPET`].
pub fn git_env(prefix: &Path) -> Vec<(String, String)> {
    let system = ensure_git_config(prefix);
    vec![
        ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
        (
            "GIT_CONFIG_SYSTEM".to_string(),
            system.to_string_lossy().to_string(),
        ),
        (
            "GIT_CONFIG_GLOBAL".to_string(),
            prefix.join("home/.gitconfig").to_string_lossy().to_string(),
        ),
        // Termux git also has its exec dir compiled in
        // (/data/data/com.termux/files/usr/libexec/git-core), so
        // without this every https remote dies with
        // "git: 'remote-https' is not a git command" even though
        // git-remote-https ships in the git package itself
        // (Hermes install: uv fetching psutil, v1.4.26 phone report).
        (
            "GIT_EXEC_PATH".to_string(),
            prefix.join("libexec/git-core").to_string_lossy().to_string(),
        ),
        (
            "GIT_TEMPLATE_DIR".to_string(),
            prefix
                .join("share/git-core/templates")
                .to_string_lossy()
                .to_string(),
        ),
    ]
}

/// Content of `etc/shell-env.sh`, sourced by shells the glibc engines spawn.
pub const SHELL_ENV_SCRIPT: &str = concat!(
    "# [SaIsoE Code] Sourced via BASH_ENV/ENV by shells spawned from glibc engines.\n",
    "if [ -n \"${PREFIX:-}\" ] && [ -d \"$PREFIX/lib\" ]; then\n  case \":${LD_LIBRARY_PATH:-}:\" in\n    *\":$PREFIX/lib:\"*) ;;\n    *) export LD_LIBRARY_PATH=\"$PREFIX/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}\" ;;\n  esac\nfi\n",
    "if [ -n \"${PREFIX:-}\" ] && [ -r \"$PREFIX/etc/tls/openssl.cnf\" ]; then\n  export OPENSSL_CONF=\"$PREFIX/etc/tls/openssl.cnf\"\nelif [ -z \"${OPENSSL_CONF:-}\" ] || [ ! -r \"${OPENSSL_CONF:-}\" ]; then\n  export OPENSSL_CONF=/dev/null\nfi\n",
    "if [ -n \"${PREFIX:-}\" ] && [ -r \"$PREFIX/etc/tls/cert.pem\" ]; then\n  export SSL_CERT_FILE=\"$PREFIX/etc/tls/cert.pem\"; export GIT_SSL_CAINFO=\"$PREFIX/etc/tls/cert.pem\"; export CURL_CA_BUNDLE=\"$PREFIX/etc/tls/cert.pem\"; export REQUESTS_CA_BUNDLE=\"$PREFIX/etc/tls/cert.pem\"; export NODE_EXTRA_CA_CERTS=\"$PREFIX/etc/tls/cert.pem\"\nfi\n",
    "export GIT_CONFIG_NOSYSTEM=1\n",
    "if [ -n \"${PREFIX:-}\" ]; then export GIT_CONFIG_SYSTEM=\"$PREFIX/etc/gitconfig\"; fi\n",
    "if [ -n \"${HOME:-}\" ]; then export GIT_CONFIG_GLOBAL=\"$HOME/.gitconfig\"; fi\n",
    "if [ -n \"${PREFIX:-}\" ]; then export GIT_EXEC_PATH=\"$PREFIX/libexec/git-core\"; export GIT_TEMPLATE_DIR=\"$PREFIX/share/git-core/templates\"; fi\n"
);

/// Shell snippet resolving `PREFIX_DIR` for a wrapper script living
/// `rel` below the prefix (e.g. `..` for `bin/<engine>`, `../../..` for
/// `home/.local/bin/<engine>`), using ONLY shell builtins and parameter
/// expansion. It must never call an external command (`dirname`,
/// `basename`, ...): these scripts run before `LD_LIBRARY_PATH` is
/// restored, so any prefix binary they spawn dies at load time with
/// `CANNOT LINK EXECUTABLE ... libandroid-support.so not found` — the
/// v1.4.4 shim bug, where `dirname` itself failed and the prefix
/// resolved wrong. `cd`/`pwd` are mksh builtins and are safe. A valid
/// `$PREFIX` from the environment wins; otherwise the script's own
/// location (`$0`, absolute or relative) is used.
pub fn prefix_dir_snippet(rel: &str) -> String {
    format!(
        "PREFIX_DIR=\"${{PREFIX:-}}\"\n\
         if [ -z \"$PREFIX_DIR\" ] || [ ! -d \"$PREFIX_DIR/bin\" ]; then\n\
         \x20 case \"$0\" in */*) _sd=${{0%/*}};; *) _sd=.;; esac\n\
         \x20 [ -n \"$_sd\" ] || _sd=/\n\
         \x20 PREFIX_DIR=$(cd \"$_sd/{rel}\" 2>/dev/null && pwd)\n\
         fi\n"
    )
}

/// Writes `etc/shell-env.sh` under the prefix, creating `etc/` if needed.
pub fn write_shell_env_script(prefix: &Path) -> Result<PathBuf> {
    let path = prefix.join("etc/shell-env.sh");
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    remove_path_any(&path)?;
    std::fs::write(&path, SHELL_ENV_SCRIPT)?;
    write_saisoe_shell_launcher(prefix)?;
    Ok(path)
}

/// Content of `bin/saisoe/bash` (and its copy `bin/saisoe-shell`), the shell
/// glibc engines spawn for their
/// Bash tool. The engine process itself runs with `LD_LIBRARY_PATH` unset
/// (bionic libraries would break the glibc loader), so a direct spawn of
/// `$PREFIX/bin/bash` dies at load time with `CANNOT LINK EXECUTABLE ...
/// library "libandroid-support.so" not found` — before any `BASH_ENV` /
/// `CLAUDE_ENV_FILE` snippet gets a chance to run. This launcher is started
/// by the system shell (always loadable), restores the prefix libraries,
/// then execs the real bash with the caller's arguments untouched.
///
/// The primary path MUST have basename `bash`: Claude Code only honours
/// `$SHELL` / `CLAUDE_CODE_SHELL` when the basename is `bash` or `zsh`, and
/// otherwise auto-detects `$PREFIX/bin/bash` from PATH — spawning the real
/// bash directly, without `LD_LIBRARY_PATH`, which is exactly the load-time
/// failure this launcher exists to prevent (v1.4.2's `bin/saisoe-shell`
/// name was rejected that way on a real phone).
pub const SAISOE_SHELL_SCRIPT: &str = concat!(
    "#!/system/bin/sh\n",
    "# [SaIsoE Code] Shell launcher for engine Bash tools: restores the\n",
    "# prefix libraries the glibc engine wrappers had to unset, then execs\n",
    "# the real bash. Do not edit; refreshed on every daemon start.\n",
    "# Resolve the prefix with builtins only: external commands such as\n",
    "# helpers are prefix binaries that cannot load before LD_LIBRARY_PATH\n",
    "# is restored (the v1.4.4 shim bug). cd/pwd are mksh builtins.\n",
    "PREFIX_DIR=\"${PREFIX:-}\"\n",
    "if [ -z \"$PREFIX_DIR\" ] || { [ ! -x \"$PREFIX_DIR/bin/bash.real\" ] && [ ! -x \"$PREFIX_DIR/bin/bash\" ]; }; then\n",
    "  case \"$0\" in */*) _sd=${0%/*};; *) _sd=.;; esac\n",
    "  [ -n \"$_sd\" ] || _sd=/\n",
    "  _d=$(cd \"$_sd\" 2>/dev/null && pwd)\n",
    "  PREFIX_DIR=\"\"\n",
    "  for _c in \"$_d/../..\" \"$_d/..\"; do\n",
    "    if [ -x \"$_c/bin/bash.real\" ] || [ -d \"$_c/lib\" ]; then PREFIX_DIR=$(cd \"$_c\" 2>/dev/null && pwd); break; fi\n",
    "  done\n",
    "fi\n",
    "export PREFIX=\"$PREFIX_DIR\"\n",
    "if [ -r \"$PREFIX_DIR/etc/tls/openssl.cnf\" ]; then export OPENSSL_CONF=\"$PREFIX_DIR/etc/tls/openssl.cnf\"; elif [ -z \"${OPENSSL_CONF:-}\" ] || [ ! -r \"${OPENSSL_CONF:-}\" ]; then export OPENSSL_CONF=/dev/null; fi\n",
    "if [ -r \"$PREFIX_DIR/etc/tls/cert.pem\" ]; then export SSL_CERT_FILE=\"$PREFIX_DIR/etc/tls/cert.pem\"; export GIT_SSL_CAINFO=\"$PREFIX_DIR/etc/tls/cert.pem\"; export CURL_CA_BUNDLE=\"$PREFIX_DIR/etc/tls/cert.pem\"; export REQUESTS_CA_BUNDLE=\"$PREFIX_DIR/etc/tls/cert.pem\"; export NODE_EXTRA_CA_CERTS=\"$PREFIX_DIR/etc/tls/cert.pem\"; fi\n",
    "export GIT_CONFIG_NOSYSTEM=1\n",
    "export GIT_CONFIG_SYSTEM=\"$PREFIX_DIR/etc/gitconfig\"\n",
    "if [ -n \"${HOME:-}\" ]; then export GIT_CONFIG_GLOBAL=\"$HOME/.gitconfig\"; fi\n",
    "export GIT_EXEC_PATH=\"$PREFIX_DIR/libexec/git-core\"\n",
    "export GIT_TEMPLATE_DIR=\"$PREFIX_DIR/share/git-core/templates\"\n",
    "if [ -d \"$PREFIX_DIR/lib\" ]; then\n",
    "  case \":${LD_LIBRARY_PATH:-}:\" in\n",
    "    *\":$PREFIX_DIR/lib:\"*) ;;\n",
    "    *) export LD_LIBRARY_PATH=\"$PREFIX_DIR/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}\" ;;\n",
    "  esac\n",
    "fi\n",
    "# Point bash at our etc/bash.bashrc: the Termux bash binary has\n",
    "# SYS_BASHRC compiled in as the Termux path, which is another app's\n",
    "# data dir here and prints 'bash.bashrc: Permission denied' at every\n",
    "# interactive start. --rcfile alone does not suppress SYS_BASHRC\n",
    "# (bash reads it first; only --norc suppresses both, including the\n",
    "# rcfile), so ensure_bash_shim also patches that embedded path in\n",
    "# bash.real to /dev/null (silent).\n",
    "# Respect a caller-supplied --rcfile/--init-file/--norc/--noprofile;\n",
    "# stop scanning at -c, --, or the first script operand.\n",
    "_rc=1\n",
    "for _a in \"$@\"; do\n",
    "  case \"$_a\" in\n",
    "    --) break;;\n",
    "    --rcfile|--rcfile=*|--init-file|--init-file=*|--norc|--noprofile) _rc=0; break;;\n",
    "    --*) ;;\n",
    "    -*c) break;;\n",
    "    -*) ;;\n",
    "    *) break;;\n",
    "  esac\n",
    "done\n",
    "if [ -x \"$PREFIX_DIR/bin/bash.real\" ]; then\n",
    "  if [ \"$_rc\" = 1 ] && [ -r \"$PREFIX_DIR/etc/bash.bashrc\" ]; then\n",
    "    exec \"$PREFIX_DIR/bin/bash.real\" --rcfile \"$PREFIX_DIR/etc/bash.bashrc\" \"$@\"\n",
    "  fi\n",
    "  exec \"$PREFIX_DIR/bin/bash.real\" \"$@\"\n",
    "fi\n",
    "if [ -x \"$PREFIX_DIR/bin/bash\" ]; then\n",
    "  exec \"$PREFIX_DIR/bin/bash\" \"$@\"\n",
    "fi\n",
    "exec /system/bin/sh \"$@\"\n",
);

/// Writes the shell launcher to `bin/saisoe/bash` (basename `bash`, the path
/// engine `SHELL` variables point at) plus a copy at `bin/saisoe-shell` for
/// the daemon terminal/orchestrator, both mode 0755. Called on daemon start
/// and whenever an engine wrapper is (re)written, so existing installs heal
/// without reinstalling anything. Returns the `bin/saisoe/bash` path.
pub fn write_saisoe_shell_launcher(prefix: &Path) -> Result<PathBuf> {
    // On a real phone `bin/saisoe` is the multicall symlink to
    // libsaisoe_box.so (RuntimeInstaller), NOT a directory, so
    // create_dir_all(bin/saisoe) dies with EEXIST and took every engine
    // install down with it (Muse v1.4.18 phone report: cache reused,
    // then "File exists (os error 17)"). Never remove that symlink;
    // when it occupies the name, only bin/saisoe-shell is written and
    // engines fall back to the bin/bash shim.
    let saisoe_entry = prefix.join("bin/saisoe");
    let bash_path = saisoe_entry.join("bash");
    let mut targets = vec![prefix.join("bin/saisoe-shell")];
    let entry_is_dir = saisoe_entry.is_dir() && !saisoe_entry.is_symlink();
    if entry_is_dir || saisoe_entry.symlink_metadata().is_err() {
        targets.push(bash_path.clone());
    }
    for path in &targets {
        if let Some(parent) = path.parent() {
            ensure_dir(parent)?;
        }
        remove_path_any(path)?;
        std::fs::write(path, SAISOE_SHELL_SCRIPT)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
        }
    }
    if targets.contains(&bash_path) {
        Ok(bash_path)
    } else {
        Ok(prefix.join("bin/saisoe-shell"))
    }
}

/// Marker identifying the `bin/bash` shim script written by
/// [`ensure_bash_shim`], so re-runs can tell it apart from the real bash ELF
/// a package install just extracted over it.
pub const BASH_SHIM_MARKER: &str = "[SaIsoE Code] bin/bash shim";

/// Content of the `$PREFIX/bin/bash` shim. Engines demonstrably ignore
/// `SHELL`/`CLAUDE_CODE_SHELL` on a real phone and spawn `$PREFIX/bin/bash`
/// directly (Codex's own command log shows `usr/bin/bash -lc ...`), and the
/// real bash ELF cannot load without `LD_LIBRARY_PATH=$PREFIX/lib` because
/// its embedded RUNPATH still points at the Termux prefix (our package ID is
/// too long for the in-place ELF rewrite). So `bin/bash` itself is this
/// script, started by the always-loadable system shell: it restores the
/// prefix libraries, then execs the real bash at `bin/bash.real` with the
/// caller's arguments untouched (`-l`/`-c` pass through; a `-bash` argv0
/// login invocation loses argv0 through the shebang, which `-l` covers).
/// Children inherit the exported `LD_LIBRARY_PATH`, so every other prefix
/// binary the shell runs loads too.
pub const BASH_SHIM_SCRIPT: &str = concat!(
    "#!/system/bin/sh\n",
    "# [SaIsoE Code] bin/bash shim: restores prefix libraries, then execs\n",
    "# bin/bash.real. Do not edit; refreshed on daemon start and after\n",
    "# package installs. The real bash ELF lives at bin/bash.real.\n",
    "# Resolve the prefix with builtins only: external path helpers are\n",
    "# prefix binaries that cannot load before LD_LIBRARY_PATH is set; in\n",
    "# v1.4.4 it failed, the prefix resolved wrong, and the shim fell back\n",
    "# to /system/bin/sh where prefix binaries still could not load.\n",
    "case \"$0\" in */*) _sd=${0%/*};; *) _sd=\"\";; esac\n",
    "[ -n \"$_sd\" ] || _sd=/\n",
    "PREFIX_DIR=\"\"\n",
    "if [ \"$0\" != \"${0##*/}\" ]; then\n",
    "  PREFIX_DIR=$(cd \"$_sd/..\" 2>/dev/null && pwd)\n",
    "fi\n",
    "if [ -z \"$PREFIX_DIR\" ] || [ ! -x \"$PREFIX_DIR/bin/bash.real\" ]; then\n",
    "  if [ -n \"${PREFIX:-}\" ] && [ -x \"$PREFIX/bin/bash.real\" ]; then PREFIX_DIR=\"$PREFIX\"; fi\n",
    "fi\n",
    "export PREFIX=\"$PREFIX_DIR\"\n",
    "if [ -r \"$PREFIX_DIR/etc/tls/openssl.cnf\" ]; then export OPENSSL_CONF=\"$PREFIX_DIR/etc/tls/openssl.cnf\"; elif [ -z \"${OPENSSL_CONF:-}\" ] || [ ! -r \"${OPENSSL_CONF:-}\" ]; then export OPENSSL_CONF=/dev/null; fi\n",
    "if [ -r \"$PREFIX_DIR/etc/tls/cert.pem\" ]; then export SSL_CERT_FILE=\"$PREFIX_DIR/etc/tls/cert.pem\"; export GIT_SSL_CAINFO=\"$PREFIX_DIR/etc/tls/cert.pem\"; export CURL_CA_BUNDLE=\"$PREFIX_DIR/etc/tls/cert.pem\"; export REQUESTS_CA_BUNDLE=\"$PREFIX_DIR/etc/tls/cert.pem\"; export NODE_EXTRA_CA_CERTS=\"$PREFIX_DIR/etc/tls/cert.pem\"; fi\n",
    "export GIT_CONFIG_NOSYSTEM=1\n",
    "export GIT_CONFIG_SYSTEM=\"$PREFIX_DIR/etc/gitconfig\"\n",
    "if [ -n \"${HOME:-}\" ]; then export GIT_CONFIG_GLOBAL=\"$HOME/.gitconfig\"; fi\n",
    "export GIT_EXEC_PATH=\"$PREFIX_DIR/libexec/git-core\"\n",
    "export GIT_TEMPLATE_DIR=\"$PREFIX_DIR/share/git-core/templates\"\n",
    "if [ -d \"$PREFIX_DIR/lib\" ]; then\n",
    "  case \":${LD_LIBRARY_PATH:-}:\" in\n",
    "    *\":$PREFIX_DIR/lib:\"*) ;;\n",
    "    *) export LD_LIBRARY_PATH=\"$PREFIX_DIR/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}\" ;;\n",
    "  esac\n",
    "fi\n",
    "# Point bash at our etc/bash.bashrc: the Termux bash binary has\n",
    "# SYS_BASHRC compiled in as the Termux path, which is another app's\n",
    "# data dir here and prints 'bash.bashrc: Permission denied' at every\n",
    "# interactive start. --rcfile alone does not suppress SYS_BASHRC\n",
    "# (bash reads it first; only --norc suppresses both, including the\n",
    "# rcfile), so ensure_bash_shim also patches that embedded path in\n",
    "# bash.real to /dev/null (silent).\n",
    "# Respect a caller-supplied --rcfile/--init-file/--norc/--noprofile;\n",
    "# stop scanning at -c, --, or the first script operand.\n",
    "_rc=1\n",
    "for _a in \"$@\"; do\n",
    "  case \"$_a\" in\n",
    "    --) break;;\n",
    "    --rcfile|--rcfile=*|--init-file|--init-file=*|--norc|--noprofile) _rc=0; break;;\n",
    "    --*) ;;\n",
    "    -*c) break;;\n",
    "    -*) ;;\n",
    "    *) break;;\n",
    "  esac\n",
    "done\n",
    "if [ -x \"$PREFIX_DIR/bin/bash.real\" ]; then\n",
    "  if [ \"$_rc\" = 1 ] && [ -r \"$PREFIX_DIR/etc/bash.bashrc\" ]; then\n",
    "    exec \"$PREFIX_DIR/bin/bash.real\" --rcfile \"$PREFIX_DIR/etc/bash.bashrc\" \"$@\"\n",
    "  fi\n",
    "  exec \"$PREFIX_DIR/bin/bash.real\" \"$@\"\n",
    "fi\n",
    "exec /system/bin/sh \"$@\"\n",
);

fn is_elf_file(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 4];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok_and(|_| magic == [0x7f, b'E', b'L', b'F'])
}

fn is_bash_shim(path: &Path) -> bool {
    std::fs::read_to_string(path).is_ok_and(|text| text.contains(BASH_SHIM_MARKER))
}

fn write_executable_atomic(path: &Path, content: &str) -> Result<()> {
    let tmp = path.with_extension("saisoe-tmp");
    remove_path_any(&tmp)?;
    std::fs::write(&tmp, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    replace_path(&tmp, path)?;
    Ok(())
}

/// Marker for the LD_LIBRARY_PATH block we append to `etc/bash.bashrc`.
const BASHRC_LD_MARKER: &str = "# [SaIsoE Code] restore prefix libraries";
const BASHRC_OPENSSL_MARKER: &str = "# [SaIsoE Code] prefix OpenSSL config";

/// Makes the shell startup files under `$PREFIX/etc` readable and ensures
/// `etc/bash.bashrc` restores `LD_LIBRARY_PATH`.
///
/// The shim/launcher pass `--rcfile $PREFIX/etc/bash.bashrc` to the real
/// bash, so this file is the interactive startup file that actually runs.
/// Idempotent: existing content is kept (only chmodded, plus the marked
/// LD block appended once when absent — the stock Termux bash.bashrc has
/// no such block); a missing `bash.bashrc` gets a minimal one. Called on
/// daemon start and after package installs via `ensure_bash_shim`.
pub fn ensure_shell_startup_readable(prefix: &Path) {
    ensure_openssl_config(prefix);
    let etc = prefix.join("etc");
    if std::fs::create_dir_all(&etc).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&etc, std::fs::Permissions::from_mode(0o755));
        for name in ["bash.bashrc", "profile"] {
            let path = etc.join(name);
            if path.is_file() {
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644));
            }
        }
    }
    let bashrc = etc.join("bash.bashrc");
    if !bashrc.exists() {
        let content = format!(
            "# [SaIsoE Code] Minimal bash startup; replaced when the bash package is installed.\n{BASHRC_LD_MARKER}\n{LD_LIBRARY_PATH_SNIPPET}{BASHRC_OPENSSL_MARKER}\n{OPENSSL_ENV_SNIPPET}{GIT_ENV_SNIPPET}"
        );
        let _ = std::fs::write(&bashrc, content);
    } else if let Ok(existing) = std::fs::read_to_string(&bashrc) {
        let mut content = existing;
        let mut dirty = false;
        if !content.contains(BASHRC_LD_MARKER) {
            if !content.ends_with('\n') {
                content.push('\n');
            }
            content.push_str(&format!("\n{BASHRC_LD_MARKER}\n{LD_LIBRARY_PATH_SNIPPET}"));
            dirty = true;
        }
        if !content.contains(BASHRC_OPENSSL_MARKER) {
            if !content.ends_with('\n') {
                content.push('\n');
            }
            content.push_str(&format!("\n{BASHRC_OPENSSL_MARKER}\n{OPENSSL_ENV_SNIPPET}{GIT_ENV_SNIPPET}"));
            dirty = true;
        }
        if !content.contains("GIT_EXEC_PATH") {
            // Heal bashrc written before v1.4.27 (old snippet had no
            // exec path, so https remotes died in interactive shells
            // that bypass the shim/launcher exports).
            if !content.ends_with('\n') {
                content.push('\n');
            }
            content.push_str(&format!("\n{GIT_ENV_SNIPPET}"));
            dirty = true;
        }
        if !content.contains("GIT_SSL_CAINFO") {
            // Heal bashrc written before v1.4.28 (git/curl CA bundle
            // not pinned, https died on the compiled-in Termux cert).
            if !content.ends_with('\n') {
                content.push('\n');
            }
            content.push_str(&format!("\n{OPENSSL_ENV_SNIPPET}"));
            dirty = true;
        }
        if dirty {
            let _ = std::fs::write(&bashrc, content);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if bashrc.is_file() {
            let _ = std::fs::set_permissions(&bashrc, std::fs::Permissions::from_mode(0o644));
        }
    }
}

/// Embedded startup paths in the Termux bash binary. `SYS_BASHRC` and
/// `SYS_PROFILE` are compiled in as the Termux prefix, which is another
/// app's private data directory on a SaIsoE install: bash prints
/// `bash.bashrc: Permission denied` at every interactive start (seen on a
/// real phone through v1.4.9; chmodding our own etc/bash.bashrc cannot
/// help because bash never opens our file). `--rcfile` does not suppress
/// `SYS_BASHRC` — bash reads it first, and only `--norc` suppresses it,
/// which also suppresses the rcfile — so the embedded strings are
/// patched in place to `/dev/null` (early NUL, rest zeroed): bash reads
/// an empty accessible file silently and then our `--rcfile`. A
/// same-length nonexistent name inside the Termux dir (v1.4.10-1.4.13)
/// still printed `profilX: Permission denied`, because traversing
/// another app's private dir is denied before ENOENT can happen.
/// Same length, NUL-terminated exact matches only, idempotent; a bash
/// package update extracts a fresh ELF over the shim and the next
/// `ensure_bash_shim` re-patches it.
const BASH_SYS_STARTUP_PATHS: &[&[u8]] = &[
    b"/data/data/com.termux/files/usr/etc/bash.bashrc\0",
    b"/data/data/com.termux/files/usr/etc/profile\0",
    // Already patched by v1.4.10-1.4.13 to nonexistent names in the same
    // inaccessible directory; heal those binaries too.
    b"/data/data/com.termux/files/usr/etc/bash.bashrX\0",
    b"/data/data/com.termux/files/usr/etc/profilX\0",
];

/// Patches the embedded Termux `SYS_BASHRC`/`SYS_PROFILE` paths in the
/// real bash ELF at `real` to `/dev/null` (same byte length, early NUL,
/// remainder zeroed). Returns true when bytes changed.
pub fn patch_bash_sys_startup_paths(real: &Path) -> bool {
    if !is_elf_file(real) {
        return false;
    }
    let Ok(mut bytes) = std::fs::read(real) else {
        return false;
    };
    let mut changed = false;
    for from in BASH_SYS_STARTUP_PATHS {
        let mut to = vec![0u8; from.len()];
        to[..9].copy_from_slice(b"/dev/null");
        let mut i = 0;
        while i + from.len() <= bytes.len() {
            if &bytes[i..i + from.len()] == *from {
                bytes[i..i + to.len()].copy_from_slice(&to);
                changed = true;
                i += to.len();
            } else {
                i += 1;
            }
        }
    }
    if changed {
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(real).map(|m| m.permissions().mode()).ok()
        };
        if std::fs::write(real, &bytes).is_err() {
            return false;
        }
        #[cfg(unix)]
        if let Some(mode) = mode {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(real, std::fs::Permissions::from_mode(mode));
        }
    }
    changed
}

/// Makes `$PREFIX/bin/bash` the shim script above, moving the real bash ELF
/// to `bin/bash.real`. Idempotent and safe to run on every daemon start and
/// after every package install:
///
/// - `bin/bash` is an ELF (fresh install, or `pkg` just extracted a bash
///   update over the shim): it is moved to `bin/bash.real`, replacing any
///   older copy — the ELF just extracted is the newest bash we have.
/// - `bin/bash` is already the shim: it is rewritten in place (atomic
///   rename), `bash.real` untouched.
/// - `bin/bash` is a symlink to `bash.real` or another bash: the link is
///   replaced by the shim. A symlink to something else (e.g. dash) is left
///   alone and reported as not shimmed.
/// - `bin/bash` is missing: the shim is written anyway; it falls back to
///   `/system/bin/sh` until a real bash is installed, and the next package
///   install + this call turns that ELF into `bash.real`.
///
/// Returns true when `bin/bash` is the shim afterwards.
pub fn ensure_bash_shim(prefix: &Path) -> Result<bool> {
    ensure_shell_startup_readable(prefix);
    let bin_dir = prefix.join("bin");
    ensure_dir(&bin_dir)?;
    let bash = bin_dir.join("bash");
    let real = bin_dir.join("bash.real");
    // Heal an already-moved bash.real from an older install.
    patch_bash_sys_startup_paths(&real);

    match std::fs::symlink_metadata(&bash) {
        Ok(meta) if meta.file_type().is_symlink() => {
            let target = std::fs::read_link(&bash).unwrap_or_default();
            let target_name = target
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            if target_name != "bash" && target_name != "bash.real" {
                return Ok(false);
            }
            std::fs::remove_file(&bash)?;
        }
        Ok(_) if is_elf_file(&bash) => {
            // Move the real bash aside. Rename within the same directory;
            // fall back to copy+remove if the filesystem refuses.
            if replace_path(&bash, &real).is_err() {
                remove_path_any(&real)?;
                std::fs::copy(&bash, &real)?;
                std::fs::remove_file(&bash)?;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755));
            }
        }
        Ok(_) if !is_bash_shim(&bash) => {
            // Some other script/binary we do not recognise: do not clobber.
            return Ok(false);
        }
        _ => {}
    }
    // A fresh ELF may just have been moved aside above.
    patch_bash_sys_startup_paths(&real);
    write_executable_atomic(&bash, BASH_SHIM_SCRIPT)?;
    Ok(true)
}

/// Whether `$PREFIX/bin/bash` is currently the shim and the real bash ELF
/// sits beside it — for the Settings shell diagnostic.
pub fn bash_shim_status(prefix: &Path) -> (bool, bool) {
    (
        is_bash_shim(&prefix.join("bin/bash")),
        is_elf_file(&prefix.join("bin/bash.real")),
    )
}

/// Maximum file size eligible for in-memory prefix rewriting (256 MiB).
const MAX_REWRITE_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Default, Clone)]
pub struct FixStats {
    pub files_scanned: usize,
    pub files_patched: usize,
    pub symlinks_patched: usize,
    pub replacements: usize,
}

/// Parses and validates an Android package ID (dot-separated segments, each
/// starting with a letter). Any length is accepted.
pub fn parse_target_pkg(pkg: &str) -> Result<String> {
    let pkg = pkg.trim();
    let segments: Vec<&str> = pkg.split('.').collect();
    let valid = segments.len() >= 2
        && pkg.len() <= 255
        && segments.iter().all(|seg| {
            !seg.is_empty()
                && seg.as_bytes()[0].is_ascii_alphabetic()
                && seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        });
    if !valid {
        return Err(anyhow!(
            "target package ID `{pkg}` is not a valid Android package ID"
        ));
    }
    Ok(pkg.to_string())
}

/// Replaces every occurrence of `com.termux` in `buf` in place. Only possible
/// when `target_pkg` is also exactly 10 bytes, so ELF headers, section offsets
/// and string tables stay structurally valid. Returns 0 for other lengths.
pub fn rewrite_bytes_in_place(buf: &mut [u8], target_pkg: &str) -> usize {
    if target_pkg == TERMUX_PKG
        || target_pkg.len() != TERMUX_PKG.len()
        || buf.len() < TERMUX_PKG.len()
    {
        return 0;
    }
    let needle = TERMUX_PKG.as_bytes();
    let mut count = 0usize;
    let mut i = 0usize;
    let end = buf.len() - needle.len();
    while i <= end {
        if &buf[i..i + needle.len()] == needle {
            buf[i..i + needle.len()].copy_from_slice(target_pkg.as_bytes());
            count += 1;
            i += needle.len();
        } else {
            i += 1;
        }
    }
    count
}

/// Rewrites `com.termux` to `target_pkg` in one file's bytes.
///
/// Text files (no NUL byte: scripts, configs, shebangs) are rewritten with the
/// full package ID even when its length differs. Binary files (ELF etc.) can
/// only be patched in place when the package ID is exactly 10 bytes; for a
/// longer ID their embedded `/data/data/com.termux/...` strings are left as
/// is, because extending them would shift ELF offsets. Bionic binaries use
/// `/system/bin/linker64` as interpreter and find prefix libraries through
/// `LD_LIBRARY_PATH`; glibc binaries are started through the loader wrapper.
pub fn rewrite_file_bytes(buf: &[u8], target_pkg: &str) -> (Vec<u8>, usize) {
    if target_pkg == TERMUX_PKG {
        return (buf.to_vec(), 0);
    }
    if buf.contains(&0) {
        let mut out = buf.to_vec();
        let count = rewrite_bytes_in_place(&mut out, target_pkg);
        return (out, count);
    }
    let needle = TERMUX_PKG.as_bytes();
    let mut out = Vec::with_capacity(buf.len());
    let mut count = 0usize;
    let mut i = 0usize;
    while i < buf.len() {
        if buf[i..].starts_with(needle) {
            out.extend_from_slice(target_pkg.as_bytes());
            i += needle.len();
            count += 1;
        } else {
            out.push(buf[i]);
            i += 1;
        }
    }
    (out, count)
}

/// Rewrites `com.termux` inside a UTF-8 symlink target string.
pub fn rewrite_symlink_target(target: &str, target_pkg: &str) -> (String, usize) {
    let count = target.matches(TERMUX_PKG).count();
    if count == 0 {
        return (target.to_string(), 0);
    }
    (target.replace(TERMUX_PKG, target_pkg), count)
}

/// Walks an extracted directory tree and patches both symlinks and file contents.
pub fn fix_tree_paths(root: &Path, target_pkg: &str) -> Result<FixStats> {
    let mut stats = FixStats::default();
    if target_pkg == TERMUX_PKG || !root.exists() {
        return Ok(stats);
    }

    for entry in WalkDir::new(root).follow_links(false) {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        let path = entry.path();
        let ft = entry.file_type();

        if ft.is_symlink() {
            if let Ok(target) = std::fs::read_link(path) {
                let target_str = target.to_string_lossy();
                let (patched, count) = rewrite_symlink_target(&target_str, target_pkg);
                if count > 0 {
                    #[cfg(unix)]
                    {
                        let _ = std::fs::remove_file(path);
                        let _ = std::os::unix::fs::symlink(&patched, path);
                    }
                    stats.symlinks_patched += 1;
                    stats.replacements += count;
                }
            }
            continue;
        }

        if !ft.is_file() {
            continue;
        }
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.len() > MAX_REWRITE_BYTES || meta.len() < TERMUX_PKG.len() as u64 {
            continue;
        }

        stats.files_scanned += 1;
        if let Ok(data) = std::fs::read(path) {
            let (patched, count) = rewrite_file_bytes(&data, target_pkg);
            if count > 0 {
                let perms = meta.permissions();
                // Ensure writable briefly if read-only package file needs patching.
                #[cfg(unix)]
                let was_readonly = {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = perms.mode();
                    if mode & 0o200 == 0 {
                        let mut wp = perms.clone();
                        wp.set_mode(mode | 0o200);
                        let _ = std::fs::set_permissions(path, wp);
                        true
                    } else {
                        false
                    }
                };
                std::fs::write(path, &patched)?;
                #[cfg(unix)]
                if was_readonly {
                    let _ = std::fs::set_permissions(path, perms);
                }
                stats.files_patched += 1;
                stats.replacements += count;
            }
        }
    }

    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_exact_10_byte_prefix_without_shifting_offsets() {
        let mut buf =
            b"#!/data/data/com.termux/files/usr/bin/sh\0\x7fELF/data/data/com.termux/files/usr/lib"
                .to_vec();
        let orig_len = buf.len();
        let count = rewrite_bytes_in_place(&mut buf, "id.saisoe.x");
        assert_eq!(count, 0, "11-byte id cannot be patched in place");
        let count = rewrite_bytes_in_place(&mut buf, "id.saisoex");
        assert_eq!(count, 2);
        assert_eq!(buf.len(), orig_len);
        assert_eq!(
            &buf,
            b"#!/data/data/id.saisoex/files/usr/bin/sh\0\x7fELF/data/data/id.saisoex/files/usr/lib"
        );
    }

    #[test]
    fn text_files_get_full_long_package_id_binary_files_untouched() {
        let script = b"#!/data/data/com.termux/files/usr/bin/sh\nexec /data/data/com.termux/files/usr/bin/node\n";
        let (out, count) = rewrite_file_bytes(script, DEFAULT_SAISOE_PKG);
        assert_eq!(count, 2);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "#!/data/data/id.volvasight.saisoecode/files/usr/bin/sh\nexec /data/data/id.volvasight.saisoecode/files/usr/bin/node\n"
        );

        let elf = b"\x7fELF\0/data/data/com.termux/files/usr/lib\0";
        let (out, count) = rewrite_file_bytes(elf, DEFAULT_SAISOE_PKG);
        assert_eq!(count, 0);
        assert_eq!(out, elf.to_vec());
    }

    #[test]
    fn parses_package_ids_of_any_length() {
        assert_eq!(
            parse_target_pkg("id.volvasight.saisoecode").unwrap(),
            "id.volvasight.saisoecode"
        );
        assert!(parse_target_pkg("id.volvasight.saisoecode.dev").is_ok());
        assert!(parse_target_pkg("com.example.too.long").is_ok());
        assert!(parse_target_pkg("nodots").is_err());
        assert!(parse_target_pkg("com.1bad").is_err());
        assert!(parse_target_pkg("com..a").is_err());
        assert!(parse_target_pkg("").is_err());
    }

    #[test]
    fn patches_directory_files_and_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("hello.sh");
        std::fs::write(
            &script,
            "#!/data/data/com.termux/files/usr/bin/bash\necho hi\n",
        )
        .unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            "/data/data/com.termux/files/usr/bin/bash",
            tmp.path().join("sh-link"),
        )
        .unwrap();

        let stats = fix_tree_paths(tmp.path(), "id.volvasight.saisoecode.dev").unwrap();
        assert_eq!(stats.files_patched, 1);
        let text = std::fs::read_to_string(&script).unwrap();
        assert!(text.contains("/data/data/id.volvasight.saisoecode.dev/files/usr/bin/bash"));
        #[cfg(unix)]
        {
            assert_eq!(stats.symlinks_patched, 1);
            let target = std::fs::read_link(tmp.path().join("sh-link")).unwrap();
            assert_eq!(
                target.to_string_lossy(),
                "/data/data/id.volvasight.saisoecode.dev/files/usr/bin/bash"
            );
        }
    }

    #[test]
    fn saisoe_shell_launcher_restores_prefix_libs_before_bash() {
        assert!(SAISOE_SHELL_SCRIPT.starts_with("#!/system/bin/sh\n"));
        assert!(SAISOE_SHELL_SCRIPT.contains("export LD_LIBRARY_PATH="));
        assert!(SAISOE_SHELL_SCRIPT.contains("$PREFIX_DIR/lib"));
        assert!(SAISOE_SHELL_SCRIPT.contains("exec \"$PREFIX_DIR/bin/bash\" \"$@\""));
        assert!(SAISOE_SHELL_SCRIPT.contains("exec /system/bin/sh \"$@\""));
        let dir = tempfile::tempdir().unwrap();
        let path = write_saisoe_shell_launcher(dir.path()).unwrap();
        assert_eq!(path, dir.path().join("bin/saisoe/bash"));
        assert_eq!(path.file_name().unwrap(), "bash");
        assert!(dir.path().join("bin/saisoe-shell").exists());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SAISOE_SHELL_SCRIPT);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }
        // Refresh path: writing the shell env also (re)writes the launcher.
        std::fs::remove_file(&path).unwrap();
        write_shell_env_script(dir.path()).unwrap();
        assert!(path.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }
    }

    #[cfg(unix)]
    #[test]
    fn shell_launcher_survives_multicall_saisoe_symlink() {
        // Real phone: bin/saisoe -> libsaisoe_box.so (RuntimeInstaller).
        // create_dir_all(bin/saisoe) died EEXIST and killed Muse install
        // after cache reuse (v1.4.18). Launcher must skip bin/saisoe/bash,
        // keep the symlink, and still write bin/saisoe-shell.
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path();
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        std::fs::write(prefix.join("bin/libsaisoe_box.so"), b"elf").unwrap();
        std::os::unix::fs::symlink("libsaisoe_box.so", prefix.join("bin/saisoe")).unwrap();
        // Leftover directory where saisoe-shell belongs, too.
        std::fs::create_dir_all(prefix.join("bin/saisoe-shell/junk")).unwrap();
        let path = write_saisoe_shell_launcher(prefix).unwrap();
        assert_eq!(path, prefix.join("bin/saisoe-shell"));
        assert!(prefix.join("bin/saisoe-shell").is_file());
        assert_eq!(
            std::fs::read_link(prefix.join("bin/saisoe")).unwrap(),
            Path::new("libsaisoe_box.so")
        );
        write_shell_env_script(prefix).unwrap();
        assert!(prefix.join("etc/shell-env.sh").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn shell_startup_files_made_readable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path();
        let etc = prefix.join("etc");
        std::fs::create_dir_all(&etc).unwrap();
        // Package extraction landed restrictive modes: bash prints
        // "bash.bashrc: Permission denied" at every session start.
        std::fs::write(etc.join("bash.bashrc"), "# user bashrc\n").unwrap();
        std::fs::set_permissions(&etc, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(
            etc.join("bash.bashrc"),
            std::fs::Permissions::from_mode(0o000),
        )
        .unwrap();
        ensure_shell_startup_readable(prefix);
        assert_eq!(
            std::fs::metadata(&etc).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(
            std::fs::metadata(etc.join("bash.bashrc"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o644
        );
        // Existing content is kept; the LD block is appended once.
        let content = std::fs::read_to_string(etc.join("bash.bashrc")).unwrap();
        assert!(content.starts_with("# user bashrc\n"), "{content}");
        assert!(content.contains(BASHRC_LD_MARKER), "{content}");
        assert!(content.contains("LD_LIBRARY_PATH"), "{content}");
        ensure_shell_startup_readable(prefix);
        assert_eq!(
            std::fs::read_to_string(etc.join("bash.bashrc")).unwrap(),
            content
        );
        // Missing bash.bashrc gets a minimal readable one; idempotent.
        let dir2 = tempfile::tempdir().unwrap();
        ensure_shell_startup_readable(dir2.path());
        let created = dir2.path().join("etc/bash.bashrc");
        assert!(created.exists());
        assert_eq!(
            std::fs::metadata(&created).unwrap().permissions().mode() & 0o777,
            0o644
        );
        ensure_shell_startup_readable(dir2.path());
    }

    #[test]
    fn launcher_scripts_use_no_external_commands_before_ld_is_set() {
        // Regression (v1.4.4 on a real phone): the shim resolved its prefix
        // with `dirname`, itself a prefix binary that cannot load before
        // LD_LIBRARY_PATH is restored, so the prefix resolved wrong and
        // the shim fell back to /system/bin/sh. No generated launcher,
        // shim, wrapper snippet, or env script may call external path
        // helpers; resolution is parameter expansion + cd/pwd builtins.
        for script in [
            BASH_SHIM_SCRIPT,
            SAISOE_SHELL_SCRIPT,
            SHELL_ENV_SCRIPT,
            LD_LIBRARY_PATH_SNIPPET,
        ] {
            assert!(!script.contains("dirname"), "{script}");
            assert!(!script.contains("basename"), "{script}");
        }
        for rel in ["..", "../../.."] {
            let snippet = prefix_dir_snippet(rel);
            assert!(!snippet.contains("dirname"), "{snippet}");
            assert!(!snippet.contains("basename"), "{snippet}");
            assert!(snippet.contains("${0%/*}"), "{snippet}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn shim_resolves_prefix_even_when_dirname_cannot_load() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path();
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        std::fs::create_dir_all(prefix.join("lib")).unwrap();
        // Fake real bash: reports what the shim handed it.
        let real = prefix.join("bin/bash.real");
        std::fs::write(
            &real,
            "#!/bin/sh\necho \"PREFIX=$PREFIX\"\necho \"LD=$LD_LIBRARY_PATH\"\necho \"ARGS=$*\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755)).unwrap();
        // A dirname that fails the way an unloadable prefix binary does,
        // first on PATH — the shim must not depend on it.
        let fakebin = prefix.join("fakebin");
        std::fs::create_dir_all(&fakebin).unwrap();
        let bad = fakebin.join("dirname");
        std::fs::write(&bad, "#!/bin/sh\necho CANNOT LINK >&2\nexit 1\n").unwrap();
        std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o755)).unwrap();
        write_saisoe_shell_launcher(prefix).unwrap();
        ensure_bash_shim(prefix).unwrap();

        let path_env = format!(
            "{}:{}/bin:/usr/bin:/bin",
            fakebin.display(),
            prefix.display()
        );
        for (label, script) in [
            ("shim absolute", prefix.join("bin/bash")),
            ("launcher saisoe/bash", prefix.join("bin/saisoe/bash")),
            ("launcher saisoe-shell", prefix.join("bin/saisoe-shell")),
        ] {
            let out = std::process::Command::new("/bin/sh")
                .arg(&script)
                .args(["-lc", "echo ok"])
                .env_clear()
                .env("PATH", &path_env)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success(), "{label}: {stdout}");
            assert!(
                stdout.contains(&format!("PREFIX={}", prefix.display())),
                "{label}: {stdout}"
            );
            assert!(
                stdout.contains(&format!("LD={}/lib", prefix.display())),
                "{label}: {stdout}"
            );
            assert!(
                stdout.contains(&format!(
                    "ARGS=--rcfile {}/etc/bash.bashrc -lc echo ok",
                    prefix.display()
                )),
                "{label}: {stdout}"
            );
        }
        // Relative $0, the way a shell in the prefix spawns bin/bash.
        let out = std::process::Command::new("/bin/sh")
            .args(["bin/bash", "-lc", "echo ok"])
            .current_dir(prefix)
            .env_clear()
            .env("PATH", &path_env)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "relative: {stdout}");
        assert!(
            stdout.contains(&format!("LD={}/lib", prefix.display())),
            "relative: {stdout}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn shim_rcfile_argument_rules() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path();
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        std::fs::create_dir_all(prefix.join("lib")).unwrap();
        let real = prefix.join("bin/bash.real");
        std::fs::write(&real, "#!/bin/sh\necho \"ARGS=$*\"\n").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755)).unwrap();
        ensure_bash_shim(prefix).unwrap();
        let shim = prefix.join("bin/bash");
        let rc = format!("--rcfile {}/etc/bash.bashrc", prefix.display());
        let run = |args: &[&str]| {
            let out = std::process::Command::new("/bin/sh")
                .arg(&shim)
                .args(args)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        // Engine spawns and interactive: our rcfile is injected first.
        assert_eq!(run(&["-lc", "echo ok"]), format!("ARGS={rc} -lc echo ok"));
        assert_eq!(run(&["-c", "echo ok"]), format!("ARGS={rc} -c echo ok"));
        assert_eq!(run(&["-i"]), format!("ARGS={rc} -i"));
        assert_eq!(run(&[]), format!("ARGS={rc}"));
        assert_eq!(run(&["-l"]), format!("ARGS={rc} -l"));
        // Caller choices are never overridden.
        assert_eq!(
            run(&["--rcfile", "/tmp/mine", "-i"]),
            "ARGS=--rcfile /tmp/mine -i"
        );
        assert_eq!(
            run(&["--rcfile=/tmp/mine", "-i"]),
            "ARGS=--rcfile=/tmp/mine -i"
        );
        assert_eq!(
            run(&["--init-file", "/tmp/mine"]),
            "ARGS=--init-file /tmp/mine"
        );
        assert_eq!(run(&["--norc", "-i"]), "ARGS=--norc -i");
        assert_eq!(run(&["--noprofile", "-l"]), "ARGS=--noprofile -l");
        // A --rcfile inside the -c command string or after a script
        // operand is not a bash option: ours is still injected.
        assert_eq!(
            run(&["-lc", "echo --rcfile"]),
            format!("ARGS={rc} -lc echo --rcfile")
        );
        assert_eq!(
            run(&["script.sh", "--rcfile"]),
            format!("ARGS={rc} script.sh --rcfile")
        );
    }

    #[test]
    fn patch_bash_sys_startup_paths_to_dev_null_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("bash.real");
        let mut bytes = b"\x7fELF".to_vec();
        bytes.extend_from_slice(b"pad\0/data/data/com.termux/files/usr/etc/bash.bashrc\0mid\0");
        bytes.extend_from_slice(b"/data/data/com.termux/files/usr/etc/profile\0");
        bytes.extend_from_slice(b"/data/data/com.termux/files/usr/lib\0");
        std::fs::write(&real, &bytes).unwrap();
        assert!(patch_bash_sys_startup_paths(&real));
        let patched = std::fs::read(&real).unwrap();
        assert_eq!(patched.len(), bytes.len());
        let text = String::from_utf8_lossy(&patched);
        assert_eq!(text.matches("/dev/null").count(), 2, "{text}");
        assert!(!text.contains("bash.bashr"), "{text}");
        assert!(!text.contains("profil"), "{text}");
        // Other embedded Termux paths are untouched.
        assert!(
            text.contains("/data/data/com.termux/files/usr/lib"),
            "{text}"
        );
        // Idempotent, and non-ELF files are left alone.
        assert!(!patch_bash_sys_startup_paths(&real));
        assert_eq!(std::fs::read(&real).unwrap(), patched);
        let script = dir.path().join("bash");
        std::fs::write(&script, "#!/bin/sh\n").unwrap();
        assert!(!patch_bash_sys_startup_paths(&script));
    }

    #[test]
    fn patch_heals_v1413_profilx_and_openssl_config_created() {
        // Binary already patched by v1.4.10-1.4.13 (profilX/bash.bashrX
        // inside the inaccessible Termux dir) must heal to /dev/null.
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("bash.real");
        let mut bytes = b"\x7fELF".to_vec();
        bytes.extend_from_slice(b"pad\0/data/data/com.termux/files/usr/etc/bash.bashrX\0");
        bytes.extend_from_slice(b"/data/data/com.termux/files/usr/etc/profilX\0");
        std::fs::write(&real, &bytes).unwrap();
        assert!(patch_bash_sys_startup_paths(&real));
        let patched = std::fs::read(&real).unwrap();
        assert_eq!(patched.len(), bytes.len());
        let text = String::from_utf8_lossy(&patched);
        assert_eq!(text.matches("/dev/null").count(), 2, "{text}");
        assert!(!text.contains("profilX"), "{text}");
        assert!(!patch_bash_sys_startup_paths(&real));

        // Minimal openssl.cnf is created once and never clobbered.
        let conf = ensure_openssl_config(dir.path());
        assert!(conf.is_file() && std::fs::metadata(&conf).unwrap().len() > 0);
        std::fs::write(&conf, "# user config\n").unwrap();
        ensure_openssl_config(dir.path());
        assert_eq!(std::fs::read_to_string(&conf).unwrap(), "# user config\n");
        let env = openssl_env(dir.path());
        assert!(env
            .iter()
            .any(|(k, v)| k == "OPENSSL_CONF" && v.ends_with("etc/tls/openssl.cnf")));
        // CA bundle pinned under every name prefix tools read (git
        // ignores SSL_CERT_FILE; its compiled-in bundle is Termux's).
        std::fs::create_dir_all(dir.path().join("etc/tls")).unwrap();
        std::fs::write(dir.path().join("etc/tls/cert.pem"), "ca").unwrap();
        let env = openssl_env(dir.path());
        for key in ["SSL_CERT_FILE", "GIT_SSL_CAINFO", "CURL_CA_BUNDLE", "REQUESTS_CA_BUNDLE", "NODE_EXTRA_CA_CERTS"] {
            assert!(
                env.iter().any(|(k, v)| k == key && v.ends_with("etc/tls/cert.pem")),
                "{key} missing from openssl_env"
            );
        }
        for script in [BASH_SHIM_SCRIPT, SAISOE_SHELL_SCRIPT, SHELL_ENV_SCRIPT, OPENSSL_ENV_SNIPPET] {
            assert!(script.contains("GIT_SSL_CAINFO"), "{script}");
            assert!(script.contains("CURL_CA_BUNDLE"), "{script}");
        }
        assert!(BASH_SHIM_SCRIPT.contains("OPENSSL_CONF"));
        assert!(SAISOE_SHELL_SCRIPT.contains("OPENSSL_CONF"));
        assert!(SHELL_ENV_SCRIPT.contains("OPENSSL_CONF"));
        // Git config pinned to prefix/home, never Termux system file.
        let genv = git_env(dir.path());
        assert!(genv.iter().any(|(k, v)| k == "GIT_CONFIG_NOSYSTEM" && v == "1"));
        assert!(genv
            .iter()
            .any(|(k, v)| k == "GIT_CONFIG_SYSTEM" && v.ends_with("etc/gitconfig")));
        assert!(genv
            .iter()
            .any(|(k, v)| k == "GIT_CONFIG_GLOBAL" && v.ends_with("home/.gitconfig")));
        assert!(dir.path().join("etc/gitconfig").is_file());
        assert!(genv
            .iter()
            .any(|(k, v)| k == "GIT_EXEC_PATH" && v.ends_with("libexec/git-core")));
        assert!(genv
            .iter()
            .any(|(k, v)| k == "GIT_TEMPLATE_DIR" && v.ends_with("share/git-core/templates")));
        assert!(GIT_ENV_SNIPPET.contains("GIT_EXEC_PATH"));
        assert!(BASH_SHIM_SCRIPT.contains("GIT_EXEC_PATH"));
        assert!(SAISOE_SHELL_SCRIPT.contains("GIT_EXEC_PATH"));
        assert!(SHELL_ENV_SCRIPT.contains("GIT_EXEC_PATH"));
        assert!(BASH_SHIM_SCRIPT.contains("GIT_CONFIG_NOSYSTEM"));
        assert!(SAISOE_SHELL_SCRIPT.contains("GIT_CONFIG_NOSYSTEM"));
        assert!(SHELL_ENV_SCRIPT.contains("GIT_CONFIG_NOSYSTEM"));
    }

    fn fake_bash_elf(tag: u8) -> Vec<u8> {
        let mut v = b"\x7fELF".to_vec();
        v.extend_from_slice(&[tag; 64]);
        v
    }

    #[test]
    fn bash_shim_moves_elf_aside_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("bash"), fake_bash_elf(1)).unwrap();

        assert!(ensure_bash_shim(dir.path()).unwrap());
        assert_eq!(
            std::fs::read(bin.join("bash.real")).unwrap(),
            fake_bash_elf(1)
        );
        let shim = std::fs::read_to_string(bin.join("bash")).unwrap();
        assert!(shim.starts_with("#!/system/bin/sh\n"));
        assert!(shim.contains(BASH_SHIM_MARKER));
        assert!(shim.contains("exec \"$PREFIX_DIR/bin/bash.real\" \"$@\""));
        assert_eq!(bash_shim_status(dir.path()), (true, true));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(bin.join("bash"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o755
            );
        }

        // Idempotent: second run keeps the same real bash.
        assert!(ensure_bash_shim(dir.path()).unwrap());
        assert_eq!(
            std::fs::read(bin.join("bash.real")).unwrap(),
            fake_bash_elf(1)
        );
    }

    #[test]
    fn bash_shim_recovers_after_pkg_overwrites_bash_with_new_elf() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("bash"), fake_bash_elf(1)).unwrap();
        assert!(ensure_bash_shim(dir.path()).unwrap());

        // pkg reinstall/update extracts a newer bash ELF over the shim.
        std::fs::write(bin.join("bash"), fake_bash_elf(2)).unwrap();
        assert!(ensure_bash_shim(dir.path()).unwrap());
        assert_eq!(
            std::fs::read(bin.join("bash.real")).unwrap(),
            fake_bash_elf(2)
        );
        assert!(is_bash_shim(&bin.join("bash")));
    }

    #[test]
    fn bash_shim_written_when_bash_missing_and_foreign_files_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        assert!(ensure_bash_shim(dir.path()).unwrap());
        assert_eq!(bash_shim_status(dir.path()), (true, false));

        let dir2 = tempfile::tempdir().unwrap();
        let bin2 = dir2.path().join("bin");
        std::fs::create_dir_all(&bin2).unwrap();
        std::fs::write(bin2.join("bash"), "#!/bin/sh\necho custom\n").unwrap();
        assert!(!ensure_bash_shim(dir2.path()).unwrap());
        assert_eq!(
            std::fs::read_to_string(bin2.join("bash")).unwrap(),
            "#!/bin/sh\necho custom\n"
        );
    }
}
