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

/// Content of `etc/shell-env.sh`, sourced by shells the glibc engines spawn.
pub const SHELL_ENV_SCRIPT: &str = concat!(
    "# [SaIsoE Code] Sourced via BASH_ENV/ENV by shells spawned from glibc engines.\n",
    "if [ -n \"${PREFIX:-}\" ] && [ -d \"$PREFIX/lib\" ]; then\n  case \":${LD_LIBRARY_PATH:-}:\" in\n    *\":$PREFIX/lib:\"*) ;;\n    *) export LD_LIBRARY_PATH=\"$PREFIX/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}\" ;;\n  esac\nfi\n"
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
        std::fs::create_dir_all(parent)?;
    }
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
    "if [ -d \"$PREFIX_DIR/lib\" ]; then\n",
    "  case \":${LD_LIBRARY_PATH:-}:\" in\n",
    "    *\":$PREFIX_DIR/lib:\"*) ;;\n",
    "    *) export LD_LIBRARY_PATH=\"$PREFIX_DIR/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}\" ;;\n",
    "  esac\n",
    "fi\n",
    "if [ -x \"$PREFIX_DIR/bin/bash.real\" ]; then\n",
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
    let bash_path = prefix.join("bin/saisoe/bash");
    for path in [&bash_path, &prefix.join("bin/saisoe-shell")] {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, SAISOE_SHELL_SCRIPT)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(bash_path)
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
    "if [ -d \"$PREFIX_DIR/lib\" ]; then\n",
    "  case \":${LD_LIBRARY_PATH:-}:\" in\n",
    "    *\":$PREFIX_DIR/lib:\"*) ;;\n",
    "    *) export LD_LIBRARY_PATH=\"$PREFIX_DIR/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}\" ;;\n",
    "  esac\n",
    "fi\n",
    "if [ -x \"$PREFIX_DIR/bin/bash.real\" ]; then\n",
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
    std::fs::write(&tmp, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Makes the shell startup files under `$PREFIX/etc` readable.
///
/// Termux bash reads `$PREFIX/etc/bash.bashrc` at startup; when the file
/// (or the `etc` directory itself) lands with restrictive modes from a
/// package extraction, every engine Bash session opens with
/// `bash.bashrc: Permission denied` noise. Idempotent: existing files are
/// only chmodded, never rewritten; a missing `bash.bashrc` gets a minimal
/// one that restores `LD_LIBRARY_PATH` (a later bash package install
/// overwrites it with its own). Called on daemon start and after package
/// installs via `ensure_bash_shim`.
pub fn ensure_shell_startup_readable(prefix: &Path) {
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
            "# [SaIsoE Code] Minimal bash startup; replaced when the bash package is installed.\n{LD_LIBRARY_PATH_SNIPPET}"
        );
        if std::fs::write(&bashrc, content).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&bashrc, std::fs::Permissions::from_mode(0o644));
            }
        }
    }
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
    std::fs::create_dir_all(&bin_dir)?;
    let bash = bin_dir.join("bash");
    let real = bin_dir.join("bash.real");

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
            if std::fs::rename(&bash, &real).is_err() {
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
        return Err(anyhow!("target package ID `{pkg}` is not a valid Android package ID"));
    }
    Ok(pkg.to_string())
}

/// Replaces every occurrence of `com.termux` in `buf` in place. Only possible
/// when `target_pkg` is also exactly 10 bytes, so ELF headers, section offsets
/// and string tables stay structurally valid. Returns 0 for other lengths.
pub fn rewrite_bytes_in_place(buf: &mut [u8], target_pkg: &str) -> usize {
    if target_pkg == TERMUX_PKG || target_pkg.len() != TERMUX_PKG.len() || buf.len() < TERMUX_PKG.len() {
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
        let mut buf = b"#!/data/data/com.termux/files/usr/bin/sh\0\x7fELF/data/data/com.termux/files/usr/lib".to_vec();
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
        std::fs::write(&script, "#!/data/data/com.termux/files/usr/bin/bash\necho hi\n").unwrap();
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
        std::fs::set_permissions(etc.join("bash.bashrc"), std::fs::Permissions::from_mode(0o000))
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
        // Existing content is never rewritten.
        assert_eq!(
            std::fs::read_to_string(etc.join("bash.bashrc")).unwrap(),
            "# user bashrc\n"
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

        let path_env = format!("{}:{}/bin:/usr/bin:/bin", fakebin.display(), prefix.display());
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
            assert!(stdout.contains("ARGS=-lc echo ok"), "{label}: {stdout}");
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
        assert_eq!(std::fs::read(bin.join("bash.real")).unwrap(), fake_bash_elf(1));
        let shim = std::fs::read_to_string(bin.join("bash")).unwrap();
        assert!(shim.starts_with("#!/system/bin/sh\n"));
        assert!(shim.contains(BASH_SHIM_MARKER));
        assert!(shim.contains("exec \"$PREFIX_DIR/bin/bash.real\" \"$@\""));
        assert_eq!(bash_shim_status(dir.path()), (true, true));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(bin.join("bash")).unwrap().permissions().mode() & 0o777,
                0o755
            );
        }

        // Idempotent: second run keeps the same real bash.
        assert!(ensure_bash_shim(dir.path()).unwrap());
        assert_eq!(std::fs::read(bin.join("bash.real")).unwrap(), fake_bash_elf(1));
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
        assert_eq!(std::fs::read(bin.join("bash.real")).unwrap(), fake_bash_elf(2));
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
