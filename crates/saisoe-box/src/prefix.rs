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

/// Writes `etc/shell-env.sh` under the prefix, creating `etc/` if needed.
pub fn write_shell_env_script(prefix: &Path) -> Result<PathBuf> {
    let path = prefix.join("etc/shell-env.sh");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, SHELL_ENV_SCRIPT)?;
    Ok(path)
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
}
