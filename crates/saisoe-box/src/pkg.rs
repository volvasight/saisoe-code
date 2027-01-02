use crate::prefix::{
    ensure_bash_shim, ensure_dir, remove_path_any, rewrite_file_bytes, rewrite_symlink_target,
};
use anyhow::{anyhow, Context, Result};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Semaphore;

pub const DEFAULT_TERMUX_REPO: &str = "https://packages.termux.dev/apt/termux-main";
pub const DEFAULT_GLIBC_REPO: &str = "https://packages.termux.dev/apt/termux-glibc";
pub const PRESETS: &[(&str, &str)] = &[
    (
        "dash",
        "POSIX /bin/sh shell required by Termux wrapper scripts (opencode, git)",
    ),
    (
        "ca-certificates",
        "Mozilla TLS root CA bundle for HTTPS/git/curl",
    ),
    ("git", "Distributed version control for parallel worktrees"),
    ("ripgrep", "Fast regex code search engine (rg)"),
    ("bash", "GNU Bourne-Again shell"),
    (
        "opencode",
        "OpenCode CLI & ACP v1 coding agent (Bun + ripgrep)",
    ),
    (
        "glibc",
        "GNU C Library + ld-linux-aarch64.so.1 for Native Claude Code",
    ),
    ("nodejs", "Node.js JavaScript runtime for MCP/tooling"),
    ("nodejs-lts", "Node.js 24 LTS native Bionic runtime"),
    ("python", "Python 3 interpreter"),
    ("uv", "Fast Rust Python package installer"),
    ("bun", "Fast JavaScript/TypeScript runtime"),
    ("openssh", "SSH client for optional remote host sessions"),
    (
        "clang",
        "C/C++ compiler (clang + cc) for building native code on-device",
    ),
    (
        "npm",
        "Node package manager (uses installed nodejs-lts/nodejs)",
    ),
    ("jq", "Command-line JSON processor"),
    ("make", "GNU Make build tool"),
    ("sqlite", "SQLite database CLI (sqlite3)"),
    ("wget", "File downloader (HTTP/HTTPS/FTP)"),
    ("ffmpeg", "Audio/video converter and processor (large)"),
    (
        "llama-cpp",
        "llama.cpp inference (llama-server) for offline GGUF models",
    ),
    (
        "cloudflared",
        "Cloudflare Tunnel daemon (quick tunnels + named tunnels)",
    ),
];

/// Termux's clang package may not ship a `cc` driver name. After clang is
/// installed, link `cc -> clang` in `$PREFIX/bin` when `cc` is absent so
/// build scripts that call `cc` work. Never overwrites an existing `cc`.
/// Returns true when the symlink was created.
pub fn ensure_cc_symlink(prefix: &Path) -> Result<bool> {
    let bin = prefix.join("bin");
    let clang = bin.join("clang");
    let cc = bin.join("cc");
    if !clang.exists() || cc.symlink_metadata().is_ok() {
        return Ok(false);
    }
    ensure_dir(&bin)?;
    #[cfg(unix)]
    std::os::unix::fs::symlink("clang", &cc)?;
    #[cfg(not(unix))]
    std::fs::copy(&clang, &cc)?;
    Ok(true)
}

/// Payload files that must exist and be non-empty for a package to count
/// as installed. A record in installed.json alone is not proof: Kyra's
/// phone had cloudflared recorded while the binary was 0 bytes/missing,
/// so install said "already installed" and installed nothing (v1.4.13).
/// Any one candidate present and non-empty counts (symlinks followed).
fn package_payload_candidates(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "dash" => &["bin/dash"],
        "ca-certificates" => &["etc/tls/cert.pem"],
        "git" => &["bin/git"],
        "ripgrep" => &["bin/rg"],
        "bash" => &["bin/bash.real", "bin/bash"],
        "opencode" => &["bin/opencode"],
        "glibc" => &["glibc/lib/ld-linux-aarch64.so.1"],
        "nodejs" | "nodejs-lts" => &["bin/node"],
        "python" => &["bin/python3", "bin/python"],
        "uv" => &["bin/uv"],
        "bun" => &["bin/bun"],
        "openssh" => &["bin/ssh"],
        "clang" => &["bin/clang"],
        "npm" => &["bin/npm"],
        "jq" => &["bin/jq"],
        "make" => &["bin/make"],
        "sqlite" => &["bin/sqlite3"],
        "wget" => &["bin/wget"],
        "ffmpeg" => &["bin/ffmpeg"],
        "cloudflared" => &["bin/cloudflared"],
        "llama-cpp" => &["bin/llama-server"],
        _ => return None,
    })
}

/// A payload file counts only if it can really run on this phone:
/// non-empty, executable (for bin/ payloads), and either an aarch64
/// ELF or a shebang script. Kyra's cloudflared stayed "already
/// installed" over a >0-byte leftover that was not a runnable ARM64
/// binary, so size alone is not proof (v1.4.15). Text payloads under
/// etc/ (CA bundle) only need to exist non-empty.
fn payload_file_ok(path: &Path, rel: &str) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() == 0 {
        return false;
    }
    if rel.starts_with("etc/") {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 20];
    let n = f.read(&mut head).unwrap_or(0);
    if n >= 2 && &head[..2] == b"#!" {
        return true; // script payload (npm, wrappers)
    }
    // ELF64 little-endian, e_machine = EM_AARCH64 (183)
    n >= 20
        && head[..4] == [0x7f, b'E', b'L', b'F']
        && head[4] == 2
        && head[5] == 1
        && u16::from_le_bytes([head[18], head[19]]) == 183
}

/// Whether a recorded package's payload is really on disk and runnable.
/// `None` means no known payload to check (library/dependency
/// packages): trust the record.
pub fn package_payload_ok(prefix: &Path, name: &str) -> Option<bool> {
    if name == "bash" {
        // bin/bash is our shim script once installed (always >0, proves
        // nothing); the real payload is bash.real, or a freshly
        // extracted bash ELF not yet moved aside by ensure_bash_shim.
        return Some(
            payload_file_ok(&prefix.join("bin/bash.real"), "bin/bash.real")
                || payload_file_ok(&prefix.join("bin/bash"), "bin/bash")
                    && std::fs::read(prefix.join("bin/bash"))
                        .map(|b| b.len() > 4 && b[..4] == [0x7f, b'E', b'L', b'F'])
                        .unwrap_or(false),
        );
    }
    if name == "git" {
        // bin/git alone proves nothing for https remotes: the
        // git-remote-https helper (symlink to git-remote-http in the
        // same package) must be present and runnable, or every
        // clone/fetch over https dies (Hermes/uv psutil, v1.4.26).
        return Some(
            payload_file_ok(&prefix.join("bin/git"), "bin/git")
                && payload_file_ok(
                    &prefix.join("libexec/git-core/git-remote-https"),
                    "libexec/git-core/git-remote-https",
                ),
        );
    }
    if let Some(candidates) = package_payload_candidates(name) {
        return Some(
            candidates
                .iter()
                .any(|rel| payload_file_ok(&prefix.join(rel), rel)),
        );
    }
    // Unknown package: a broken bin/<name> is still proof of a broken
    // install; absence proves nothing (libraries ship no binary).
    let bin = prefix.join("bin").join(name);
    if bin.symlink_metadata().is_ok() {
        Some(payload_file_ok(&bin, &format!("bin/{name}")))
    } else {
        None
    }
}

/// Split recorded installs into (verified set, broken names). Broken =
/// recorded but payload missing/0 bytes; those must reinstall for real.
pub fn verified_installed_set(
    prefix: &Path,
    installed: &[InstalledPackage],
) -> (HashSet<String>, Vec<String>) {
    let mut ok = HashSet::new();
    let mut broken = Vec::new();
    for item in installed {
        match package_payload_ok(prefix, &item.package) {
            Some(false) => broken.push(item.package.clone()),
            _ => {
                ok.insert(item.package.clone());
            }
        }
    }
    (ok, broken)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageRecord {
    pub package: String,
    pub version: String,
    pub depends: Vec<String>,
    pub recommends: Vec<String>,
    pub filename: String,
    pub sha256: String,
    pub size: u64,
    pub description: String,
    #[serde(default)]
    pub repo_base: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledPackage {
    pub package: String,
    pub version: String,
    pub files_count: usize,
    pub installed_at: String,
    /// Relative paths extracted for this package, so uninstall removes
    /// exactly its own files and never shared dependencies. Empty for
    /// records written before v1.4.15 (uninstall then removes only the
    /// known payload candidates).
    #[serde(default)]
    pub files: Vec<String>,
}

/// Parses a Termux/Debian `Packages` index text into structured records.
pub fn parse_packages_index(text: &str) -> Vec<PackageRecord> {
    let mut records = Vec::new();
    for stanza in text.split("\n\n") {
        let trimmed = stanza.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut package = String::new();
        let mut version = String::new();
        let mut depends = Vec::new();
        let mut recommends = Vec::new();
        let mut filename = String::new();
        let mut sha256 = String::new();
        let mut size = 0u64;
        let mut description = String::new();
        let mut current_key = String::new();

        for line in trimmed.lines() {
            if line.starts_with(' ') || line.starts_with('\t') {
                if current_key == "Description" {
                    let cont = line.trim();
                    if cont != "." && description.len() < 400 {
                        if !description.is_empty() {
                            description.push(' ');
                        }
                        description.push_str(cont);
                    }
                }
                continue;
            }
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim();
                let val = v.trim();
                current_key = key.to_string();
                match key {
                    "Package" => package = val.to_string(),
                    "Version" => version = val.to_string(),
                    "Depends" | "Pre-Depends" => {
                        depends.extend(parse_dep_list(val));
                    }
                    "Recommends" => {
                        recommends.extend(parse_dep_list(val));
                    }
                    "Filename" => filename = val.to_string(),
                    "SHA256" => sha256 = val.to_ascii_lowercase(),
                    "Size" => size = val.parse().unwrap_or(0),
                    "Description" => {
                        description = val.to_string();
                    }
                    _ => {}
                }
            }
        }

        if !package.is_empty() && !filename.is_empty() {
            records.push(PackageRecord {
                package,
                version,
                depends,
                recommends,
                filename,
                sha256,
                size,
                description,
                repo_base: None,
            });
        }
    }
    records
}

fn parse_dep_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .filter_map(|item| {
            // Keep alternatives (`foo | bar`) joined with `|` so the
            // resolver can honour an already-installed alternative
            // instead of always pulling the first one (npm depends on
            // `nodejs | nodejs-lts`; pulling nodejs over an installed
            // nodejs-lts would replace the runtime engines rely on).
            let names: Vec<String> = item
                .split('|')
                .filter_map(|alt| {
                    // Strip version constraints like `libc++ (>= 26)`
                    let name = alt.trim().split_whitespace().next()?.trim();
                    // Strip `:any` multiarch suffix if present
                    let name = name.split(':').next()?.trim();
                    if name.is_empty() {
                        None
                    } else {
                        Some(name.to_string())
                    }
                })
                .collect();
            if names.is_empty() {
                None
            } else {
                Some(names.join("|"))
            }
        })
        .collect()
}

/// Resolves transitive dependencies in post-order (dependencies before dependents),
/// skipping cycles and already-installed packages.
pub fn resolve_dependencies(
    index: &HashMap<String, PackageRecord>,
    requested: &[String],
    installed: &HashSet<String>,
) -> Result<Vec<PackageRecord>> {
    let mut visiting = HashSet::new();
    let mut visited = HashSet::new();
    let mut order = Vec::new();

    fn dfs(
        name: &str,
        index: &HashMap<String, PackageRecord>,
        installed: &HashSet<String>,
        visiting: &mut HashSet<String>,
        visited: &mut HashSet<String>,
        order: &mut Vec<PackageRecord>,
        is_root: bool,
    ) -> Result<()> {
        // Alternative dependency `a|b`: satisfied by any installed or
        // already-resolved alternative; otherwise resolve the first
        // alternative present in the index.
        if name.contains('|') {
            let alts: Vec<&str> = name.split('|').collect();
            if alts
                .iter()
                .any(|a| installed.contains(*a) || visited.contains(*a))
            {
                return Ok(());
            }
            if let Some(first) = alts.iter().find(|a| index.contains_key(**a)) {
                return dfs(first, index, installed, visiting, visited, order, is_root);
            }
            return Ok(());
        }
        if visited.contains(name) || installed.contains(name) {
            return Ok(());
        }
        if visiting.contains(name) {
            return Ok(()); // Cycle-safe
        }
        let Some(rec) = index.get(name) else {
            if is_root {
                return Err(anyhow!(
                    "package `{name}` not found in index (try `pkg update`)"
                ));
            }
            return Ok(()); // Skip missing virtual/optional transitive deps
        };
        visiting.insert(name.to_string());
        for dep in &rec.depends {
            dfs(dep, index, installed, visiting, visited, order, false)?;
        }
        visiting.remove(name);
        visited.insert(name.to_string());
        order.push(rec.clone());
        Ok(())
    }

    for name in requested {
        dfs(
            name,
            index,
            installed,
            &mut visiting,
            &mut visited,
            &mut order,
            true,
        )?;
    }

    Ok(order)
}

pub fn ensure_dns_files(prefix: &Path) -> Result<()> {
    for rel in ["etc", "glibc/etc"] {
        let dir = prefix.join(rel);
        ensure_dir(&dir)?;
        let resolv = dir.join("resolv.conf");
        let resolv_empty = std::fs::metadata(&resolv)
            .map(|m| m.len() == 0)
            .unwrap_or(true);
        if resolv_empty {
            remove_path_any(&resolv)?;
            std::fs::write(&resolv, "nameserver 1.1.1.1\nnameserver 8.8.8.8\n")?;
        }
        let hosts = dir.join("hosts");
        let hosts_empty = std::fs::metadata(&hosts)
            .map(|m| m.len() == 0)
            .unwrap_or(true);
        if hosts_empty {
            remove_path_any(&hosts)?;
            std::fs::write(&hosts, "127.0.0.1 localhost\n::1 ip6-localhost\n")?;
        }
        let nss = dir.join("nsswitch.conf");
        let nss_empty = std::fs::metadata(&nss)
            .map(|m| m.len() == 0)
            .unwrap_or(true);
        if nss_empty {
            remove_path_any(&nss)?;
            std::fs::write(&nss, "hosts: files dns\n")?;
        }
    }
    Ok(())
}

pub fn ensure_open_url_wrapper(prefix: &Path, target_pkg: &str) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let pkg_str = target_pkg;
        let shebang = if prefix.to_string_lossy().starts_with("/data/") {
            format!("#!/data/data/{pkg_str}/files/usr/bin/sh")
        } else {
            "#!/bin/sh".to_string()
        };
        let prefix_snippet = crate::prefix::prefix_dir_snippet("..");
        let script = format!(
            "{shebang}\n\
             URL=\"${{1:-}}\"\n\
             [ -n \"$URL\" ] || exit 0\n\
             {prefix_snippet}\
             if [ -x \"$PREFIX_DIR/bin/saisoe-box\" ]; then\n\
               exec \"$PREFIX_DIR/bin/saisoe-box\" open-url \"$URL\"\n\
             fi\n\
             echo \"$URL\"\n"
        );
        let bin_dir = prefix.join("bin");
        ensure_dir(&bin_dir)?;
        for name in ["saisoe-open-url", "xdg-open"] {
            let p = bin_dir.join(name);
            remove_path_any(&p)?;
            std::fs::write(&p, &script)?;
            let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755));
        }
    }
    Ok(())
}

pub fn bootstrap_prefix(prefix: &Path, target_pkg: &str) -> Result<()> {
    let dirs = [
        "bin",
        "lib",
        "etc",
        "glibc/etc",
        "share",
        "tmp",
        "home",
        "var/lib/saisoe-pkg",
        "var/cache/saisoe-pkg",
    ];
    for d in dirs {
        ensure_dir(&prefix.join(d))?;
    }
    let pkg_str = target_pkg;
    let profile = prefix.join("etc/profile");
    if profile.is_dir() {
        remove_path_any(&profile)?;
    }
    if !profile.exists() {
        std::fs::write(
            &profile,
            format!(
                "export PREFIX=\"/data/data/{pkg_str}/files/usr\"\n\
                 export PATH=\"$PREFIX/bin:$PATH\"\n\
                 export TMPDIR=\"$PREFIX/tmp\"\n"
            ),
        )?;
    }
    ensure_dns_files(prefix)?;
    #[cfg(unix)]
    {
        let sh_link = prefix.join("bin/sh");
        if sh_link.symlink_metadata().is_err() && Path::new("/system/bin/sh").exists() {
            let _ = std::os::unix::fs::symlink("/system/bin/sh", &sh_link);
        }
    }
    ensure_open_url_wrapper(prefix, target_pkg)?;
    Ok(())
}

/// Extracts a `.deb` archive (`ar` -> `data.tar.{xz,gz,zst}`) into `prefix` with
/// path remapping (`./data/data/com.termux/files/usr/...` -> `$PREFIX/...`) and
/// on-the-fly prefix rewriting (see `prefix::rewrite_file_bytes`).
pub fn extract_deb_bytes(deb_bytes: &[u8], prefix: &Path, target_pkg: &str) -> Result<usize> {
    Ok(extract_deb_bytes_files(deb_bytes, prefix, target_pkg)?.0)
}

/// Like `extract_deb_bytes`, also returning the relative paths written.
pub fn extract_deb_bytes_files(
    deb_bytes: &[u8],
    prefix: &Path,
    target_pkg: &str,
) -> Result<(usize, Vec<String>)> {
    let mut archive = ar::Archive::new(Cursor::new(deb_bytes));
    let mut data_entry_name = String::new();
    let mut data_bytes = Vec::new();

    while let Some(entry_res) = archive.next_entry() {
        let mut entry = entry_res.context("read ar entry in .deb")?;
        let name = String::from_utf8_lossy(entry.header().identifier())
            .trim()
            .to_string();
        if name.starts_with("data.tar") {
            data_entry_name = name;
            entry.read_to_end(&mut data_bytes)?;
            break;
        }
    }

    if data_entry_name.is_empty() {
        return Err(anyhow!(".deb archive missing data.tar.* member"));
    }

    let tar_bytes: Vec<u8> = if data_entry_name.ends_with(".gz") {
        let mut dec = GzDecoder::new(Cursor::new(&data_bytes));
        let mut out = Vec::new();
        dec.read_to_end(&mut out)
            .context("decompress data.tar.gz")?;
        out
    } else if data_entry_name.ends_with(".xz") {
        let mut out = Vec::new();
        lzma_rs::xz_decompress(&mut Cursor::new(&data_bytes), &mut out)
            .map_err(|e| anyhow!("decompress data.tar.xz: {e}"))?;
        out
    } else if data_entry_name.ends_with(".zst") {
        let mut dec = ruzstd::StreamingDecoder::new(Cursor::new(&data_bytes))
            .map_err(|e| anyhow!("init zstd decoder: {e}"))?;
        let mut out = Vec::new();
        dec.read_to_end(&mut out)
            .context("decompress data.tar.zst")?;
        out
    } else if data_entry_name.ends_with(".tar") {
        data_bytes
    } else {
        return Err(anyhow!(
            "unsupported .deb data archive format: {data_entry_name}"
        ));
    };

    let mut tar_archive = tar::Archive::new(Cursor::new(&tar_bytes));
    let mut extracted_files = 0usize;
    let mut extracted_paths: Vec<String> = Vec::new();

    for item in tar_archive.entries().context("iterate tar entries")? {
        let mut entry = item.context("read tar entry")?;
        let raw_path = entry.path()?.to_string_lossy().to_string();
        let Some(rel_path) = remap_termux_usr_path(&raw_path) else {
            continue;
        };
        if rel_path.is_empty() {
            continue;
        }
        let dest = safe_join_rel(prefix, &rel_path)?;
        let entry_type = entry.header().entry_type();
        let mode = entry.header().mode().unwrap_or(0o644);

        if entry_type.is_dir() {
            ensure_dir(&dest)?;
            continue;
        }
        if let Some(parent) = dest.parent() {
            ensure_dir(parent)?;
        }

        if entry_type.is_symlink() {
            let link_name = entry
                .link_name()?
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            let (patched_link, _) = rewrite_symlink_target(&link_name, target_pkg);
            remove_path_any(&dest)?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(&patched_link, &dest)?;
            extracted_files += 1;
            extracted_paths.push(rel_path.clone());
            continue;
        }

        if entry_type.is_hard_link() {
            if let Some(link_target) = entry.link_name()? {
                let lt = link_target.to_string_lossy().to_string();
                if let Some(lt_rel) = remap_termux_usr_path(&lt) {
                    let lt_dest = safe_join_rel(prefix, &lt_rel)?;
                    remove_path_any(&dest)?;
                    if lt_dest.exists() {
                        let _ = std::fs::hard_link(&lt_dest, &dest);
                    }
                }
            }
            continue;
        }

        if entry_type.is_file() {
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf)?;
            let (buf, _) = rewrite_file_bytes(&buf, target_pkg);
            remove_path_any(&dest)?;
            std::fs::write(&dest, &buf).with_context(|| format!("write {}", dest.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ =
                    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(mode & 0o7777));
            }
            extracted_files += 1;
            extracted_paths.push(rel_path.clone());
        }
    }

    Ok((extracted_files, extracted_paths))
}

fn remap_termux_usr_path(raw: &str) -> Option<String> {
    let normalized = raw.trim_start_matches("./").trim_start_matches('/');
    const PREFIX_MARKER: &str = "data/data/com.termux/files/usr";
    if normalized == PREFIX_MARKER {
        return Some(String::new());
    }
    if let Some(rest) = normalized.strip_prefix("data/data/com.termux/files/usr/") {
        return Some(rest.to_string());
    }
    None
}

fn safe_join_rel(root: &Path, rel: &str) -> Result<PathBuf> {
    let p = Path::new(rel);
    for c in p.components() {
        if matches!(c, Component::ParentDir | Component::RootDir) {
            return Err(anyhow!("unsafe tar entry path: {rel}"));
        }
    }
    Ok(root.join(p))
}

#[derive(Clone)]
pub struct PkgManager {
    pub prefix: PathBuf,
    pub target_pkg: String,
    pub repo_url: String,
    pub glibc_repo_url: String,
    http: reqwest::Client,
}

impl PkgManager {
    pub fn new(prefix: PathBuf, target_pkg: String, repo_url: Option<String>) -> Self {
        let http = reqwest::Client::builder()
            .user_agent("saisoe-box/0.4.0 (Android ARM64)")
            .build()
            .unwrap_or_default();
        let glibc_repo_url = std::env::var("SAISOE_GLIBC_REPO")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_GLIBC_REPO.to_string())
            .trim_end_matches('/')
            .to_string();
        Self {
            prefix,
            target_pkg,
            repo_url: repo_url
                .unwrap_or_else(|| DEFAULT_TERMUX_REPO.to_string())
                .trim_end_matches('/')
                .to_string(),
            glibc_repo_url,
            http,
        }
    }

    fn state_dir(&self) -> PathBuf {
        self.prefix.join("var/lib/saisoe-pkg")
    }

    fn index_path(&self) -> PathBuf {
        self.state_dir().join("Packages")
    }

    fn glibc_index_path(&self) -> PathBuf {
        self.state_dir().join("Packages.glibc")
    }

    fn installed_path(&self) -> PathBuf {
        self.state_dir().join("installed.json")
    }

    pub async fn update(&self) -> Result<usize> {
        bootstrap_prefix(&self.prefix, &self.target_pkg)?;
        let url = format!(
            "{}/dists/stable/main/binary-aarch64/Packages.gz",
            self.repo_url
        );
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .with_context(|| format!("fetch {url}"))?;
        if !resp.status().is_success() {
            return Err(anyhow!(
                "APT index returned HTTP {} for {url}",
                resp.status()
            ));
        }
        let gz_bytes = resp.bytes().await?;
        if gz_bytes.is_empty() {
            return Err(anyhow!(
                "APT index download returned 0 bytes; keeping the previous index"
            ));
        }
        let mut decoder = GzDecoder::new(Cursor::new(&gz_bytes));
        let mut text = String::new();
        decoder
            .read_to_string(&mut text)
            .context("gunzip Packages.gz")?;
        if parse_packages_index(&text).is_empty() {
            return Err(anyhow!(
                "APT index parsed to 0 packages; keeping the previous index"
            ));
        }
        remove_path_any(&self.index_path())?;
        std::fs::write(self.index_path(), &text).context("write package index")?;
        let mut count = parse_packages_index(&text).len();

        let glibc_url = format!(
            "{}/dists/glibc/stable/binary-aarch64/Packages.gz",
            self.glibc_repo_url
        );
        if let Ok(gresp) = self.http.get(&glibc_url).send().await {
            if gresp.status().is_success() {
                if let Ok(gbytes) = gresp.bytes().await {
                    let mut gdec = GzDecoder::new(Cursor::new(&gbytes));
                    let mut gtext = String::new();
                    if gdec.read_to_string(&mut gtext).is_ok() {
                        let _ = remove_path_any(&self.glibc_index_path());
                        if std::fs::write(self.glibc_index_path(), &gtext).is_ok() {
                            count += parse_packages_index(&gtext).len();
                        }
                    }
                }
            }
        }
        Ok(count)
    }

    pub fn load_index_map(&self) -> Result<HashMap<String, PackageRecord>> {
        let path = self.index_path();
        if !path.exists() {
            return Err(anyhow!(
                "Package index not found at {}. Run `pkg update` first.",
                path.display()
            ));
        }
        let text = std::fs::read_to_string(path)?;
        let mut map = HashMap::new();
        for mut rec in parse_packages_index(&text) {
            rec.repo_base = Some(self.repo_url.clone());
            map.insert(rec.package.clone(), rec);
        }
        let glibc_path = self.glibc_index_path();
        if glibc_path.exists() {
            if let Ok(gtext) = std::fs::read_to_string(glibc_path) {
                for mut rec in parse_packages_index(&gtext) {
                    rec.repo_base = Some(self.glibc_repo_url.clone());
                    map.entry(rec.package.clone()).or_insert(rec);
                }
            }
        }
        Ok(map)
    }

    pub fn search(&self, query: &str) -> Result<Vec<PackageRecord>> {
        let map = self.load_index_map()?;
        let q = query.trim().to_ascii_lowercase();
        let mut matches: Vec<PackageRecord> = map
            .into_values()
            .filter(|r| {
                q.is_empty()
                    || r.package.to_ascii_lowercase().contains(&q)
                    || r.description.to_ascii_lowercase().contains(&q)
            })
            .collect();
        matches.sort_by(|a, b| {
            let a_exact = a.package.eq_ignore_ascii_case(&q);
            let b_exact = b.package.eq_ignore_ascii_case(&q);
            b_exact
                .cmp(&a_exact)
                .then_with(|| a.package.cmp(&b.package))
        });
        matches.truncate(100);
        Ok(matches)
    }

    pub fn list_installed(&self) -> Vec<InstalledPackage> {
        let path = self.installed_path();
        if !path.exists() {
            return Vec::new();
        }
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    /// Recorded installs whose payload is verified on disk (catalog UI
    /// must not show a 0-byte/missing binary as installed).
    pub fn verified_installed(&self) -> Vec<InstalledPackage> {
        let list = self.list_installed();
        let (ok, _) = verified_installed_set(&self.prefix, &list);
        list.into_iter()
            .filter(|i| ok.contains(&i.package))
            .collect()
    }

    fn save_installed(&self, items: &[InstalledPackage]) -> Result<()> {
        ensure_dir(&self.state_dir())?;
        let json = serde_json::to_string_pretty(items)?;
        remove_path_any(&self.installed_path())?;
        std::fs::write(self.installed_path(), json).context("write installed.json")?;
        Ok(())
    }

    pub async fn install<F>(&self, names: &[String], on_log: F) -> Result<Vec<InstalledPackage>>
    where
        F: FnMut(String) + Send,
    {
        self.install_force(names, &[], on_log).await
    }

    /// Install, force-reinstalling `force` names even when recorded and
    /// payload-verified (the Packages "Reinstall" button must really
    /// reinstall, never report "already installed").
    pub async fn install_force<F>(
        &self,
        names: &[String],
        force: &[String],
        mut on_log: F,
    ) -> Result<Vec<InstalledPackage>>
    where
        F: FnMut(String) + Send,
    {
        bootstrap_prefix(&self.prefix, &self.target_pkg)?;
        let needs_glibc_index = names.iter().any(|n| n == "glibc" || n.ends_with("-glibc"))
            && !self.glibc_index_path().exists();
        if !self.index_path().exists() || needs_glibc_index {
            on_log("Refreshing Termux package index (main + glibc)...".to_string());
            let total = self.update().await?;
            on_log(format!("Indexed {total} aarch64 packages."));
        }

        let index = self.load_index_map()?;
        let mut installed_list = self.list_installed();
        // A record alone is not installed: payload must exist and be
        // >0 bytes, otherwise reinstall for real instead of reporting
        // "already installed" over a missing/0-byte binary.
        let (mut installed_set, broken) = verified_installed_set(&self.prefix, &installed_list);
        for name in &broken {
            on_log(format!(
                "{name} is recorded as installed but its binary is missing, 0 bytes, or not a runnable ARM64 payload; reinstalling."
            ));
        }
        for name in force {
            if installed_set.remove(name) {
                on_log(format!("Force-reinstalling {name} as requested."));
            }
        }

        let mut effective_names: Vec<String> = Vec::new();
        for essential in ["dash", "ca-certificates"] {
            if index.contains_key(essential)
                && !installed_set.contains(essential)
                && !names.iter().any(|n| n == essential)
            {
                effective_names.push(essential.to_string());
            }
        }
        effective_names.extend(names.iter().cloned());

        let plan = resolve_dependencies(&index, &effective_names, &installed_set)?;
        if plan.is_empty() {
            if names.iter().any(|n| n == "clang") {
                let _ = ensure_cc_symlink(&self.prefix);
            }
            let _ = ensure_bash_shim(&self.prefix);
            on_log("All requested packages are already installed.".to_string());
            return Ok(Vec::new());
        }

        on_log(format!(
            "Installing {} package(s): {}",
            plan.len(),
            plan.iter()
                .map(|p| p.package.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));

        // A stale index points at .deb files the repo already rotated
        // away (opencode 404 on Kyra's phone: index had an old version,
        // pool only carries the current one). On 404, refresh the index
        // once, re-resolve, and retry instead of failing the install.
        let mut plan = plan;
        let downloaded = match self.download_plan(&plan, &mut on_log).await {
            Ok(d) => d,
            Err(e) if e.to_string().contains("HTTP 404") => {
                on_log(format!(
                    "Download hit a stale package index ({e}); refreshing index and retrying once..."
                ));
                self.update().await?;
                let fresh = self.load_index_map()?;
                plan = resolve_dependencies(&fresh, &effective_names, &installed_set)?;
                if plan.is_empty() {
                    on_log("All requested packages are already installed.".to_string());
                    return Ok(Vec::new());
                }
                on_log(format!(
                    "Installing {} package(s): {}",
                    plan.len(),
                    plan.iter()
                        .map(|p| p.package.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
                self.download_plan(&plan, &mut on_log).await?
            }
            Err(e) => return Err(e),
        };
        let mut downloaded = downloaded;

        // Extract sequentially in dependency order.
        let mut newly_installed = Vec::new();
        for rec in plan {
            let bytes = downloaded
                .remove(&rec.package)
                .ok_or_else(|| anyhow!("missing downloaded bytes for {}", rec.package))?;
            let (count, files) = extract_deb_bytes_files(&bytes, &self.prefix, &self.target_pkg)
                .with_context(|| format!("extract {}", rec.package))?;
            if count == 0 {
                return Err(anyhow!(
                    "extract {} produced no files; package not recorded as installed",
                    rec.package
                ));
            }
            // Known payload must be on disk and non-empty afterwards;
            // never record a missing/0-byte binary as installed.
            if package_payload_ok(&self.prefix, &rec.package) == Some(false) {
                return Err(anyhow!(
                    "installed {} but its binary is missing or 0 bytes under {}; package not recorded as installed, reinstall it",
                    rec.package,
                    self.prefix.join("bin").display()
                ));
            }
            on_log(format!(
                "Installed {} {} ({count} entries, prefix rewritten)",
                rec.package, rec.version
            ));
            let entry = InstalledPackage {
                package: rec.package.clone(),
                version: rec.version.clone(),
                files_count: count,
                installed_at: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs().to_string())
                    .unwrap_or_default(),
                files,
            };
            installed_list.retain(|i| i.package != entry.package);
            installed_list.push(entry.clone());
            newly_installed.push(entry);
        }

        if installed_list.iter().any(|i| i.package == "clang") {
            match ensure_cc_symlink(&self.prefix) {
                Ok(true) => on_log("Linked cc -> clang in $PREFIX/bin.".to_string()),
                Ok(false) => {}
                Err(e) => on_log(format!("Could not link cc -> clang: {e}")),
            }
        }
        let _ = ensure_dns_files(&self.prefix);
        let _ = ensure_open_url_wrapper(&self.prefix, &self.target_pkg);
        // A bash package extracted above overwrote the bin/bash shim with
        // the real ELF; move it to bash.real and restore the shim.
        match ensure_bash_shim(&self.prefix) {
            Ok(true) => {}
            Ok(false) => on_log("bin/bash left as found (not shimmed).".to_string()),
            Err(e) => on_log(format!("Could not restore bin/bash shim: {e}")),
        }
        self.save_installed(&installed_list)?;
        Ok(newly_installed)
    }

    /// Downloads every .deb in `plan` (up to 4 concurrently), verifying
    /// size + SHA-256 from the index.
    async fn download_plan<F>(
        &self,
        plan: &[PackageRecord],
        on_log: &mut F,
    ) -> Result<HashMap<String, Vec<u8>>>
    where
        F: FnMut(String) + Send,
    {
        // Download up to 4 .deb packages concurrently.
        let sem = Arc::new(Semaphore::new(4));
        let mut tasks = Vec::new();
        for rec in plan {
            let sem_c = sem.clone();
            let http_c = self.http.clone();
            let repo_base = rec.repo_base.as_deref().unwrap_or(&self.repo_url);
            let url = format!("{repo_base}/{}", rec.filename);
            let pkg_name = rec.package.clone();
            let expected_sha = rec.sha256.clone();
            let expected_size = rec.size;
            tasks.push(tokio::spawn(async move {
            let _permit = sem_c.acquire().await.map_err(|e| anyhow!("{e}"))?;
            let resp = http_c
                .get(&url)
                .send()
                .await
                .with_context(|| format!("download {pkg_name}"))?;
            if !resp.status().is_success() {
                return Err(anyhow!(
                    "download {pkg_name} failed: HTTP {}",
                    resp.status()
                ));
            }
            let bytes = resp.bytes().await?.to_vec();
            // A truncated/empty download must be a loud error, never a
            // 0-byte "installed" binary (Kyra's cloudflared report).
            if bytes.is_empty() {
                return Err(anyhow!(
                    "download {pkg_name} returned 0 bytes; nothing installed, check connection and retry"
                ));
            }
            if expected_size > 0 && bytes.len() as u64 != expected_size {
                return Err(anyhow!(
                    "download {pkg_name} size mismatch: index says {expected_size} bytes, got {} bytes; nothing installed, retry",
                    bytes.len()
                ));
            }
            if !expected_sha.is_empty() {
                let digest = hex::encode(Sha256::digest(&bytes));
                if digest != expected_sha {
                    return Err(anyhow!(
                        "SHA-256 mismatch for {pkg_name}: expected {expected_sha}, got {digest}"
                    ));
                }
            }
            Ok::<(String, Vec<u8>), anyhow::Error>((pkg_name, bytes))
        }));
        }

        let mut downloaded: HashMap<String, Vec<u8>> = HashMap::new();
        for t in tasks {
            let (name, bytes) = t.await.context("download task join")??;
            on_log(format!(
                "Downloaded & verified {name} ({} KB)",
                bytes.len() / 1024
            ));
            downloaded.insert(name, bytes);
        }

        Ok(downloaded)
    }

    /// Uninstall one package: delete exactly the files recorded for it
    /// (pre-v1.4.15 records: only the known payload candidates), then
    /// drop its record. Shared dependencies are never touched.
    /// Returns how many files were removed.
    pub fn uninstall(&self, name: &str) -> Result<usize> {
        let mut installed_list = self.list_installed();
        let record = installed_list.iter().find(|i| i.package == name).cloned();
        let mut targets: Vec<String> = record.as_ref().map(|r| r.files.clone()).unwrap_or_default();
        if targets.is_empty() {
            if let Some(candidates) = package_payload_candidates(name) {
                targets = candidates.iter().map(|s| s.to_string()).collect();
            } else {
                targets = vec![format!("bin/{name}")];
            }
        }
        let mut removed = 0usize;
        for rel in &targets {
            let dest = safe_join_rel(&self.prefix, rel)?;
            if dest.symlink_metadata().is_ok() && !dest.is_dir() {
                if std::fs::remove_file(&dest).is_ok() {
                    removed += 1;
                }
            }
        }
        if name == "clang" {
            // cc symlink we created points at the now-gone clang.
            let cc = self.prefix.join("bin/cc");
            if std::fs::read_link(&cc).is_ok_and(|t| t == Path::new("clang")) {
                let _ = std::fs::remove_file(&cc);
            }
        }
        if record.is_none() && removed == 0 {
            return Err(anyhow!("{name} is not installed"));
        }
        installed_list.retain(|i| i.package != name);
        self.save_installed(&installed_list)?;
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;

    const SAMPLE_PACKAGES: &str = "\
Package: ripgrep
Version: 14.1.0
Depends: libc++ (>= 26), pcre2 | regex
Filename: pool/main/r/ripgrep/ripgrep_14.1.0_aarch64.deb
Size: 123456
SHA256: abcdef
Description: Fast line-oriented search tool
 written in Rust.

Package: libc++
Version: 27c
Filename: pool/main/l/libc++/libc++_27c_aarch64.deb
Size: 654321
SHA256: 123456
Description: C++ Standard Library

Package: pcre2
Version: 10.44
Depends: cyclic-pkg
Filename: pool/main/p/pcre2/pcre2_10.44_aarch64.deb
Size: 111
SHA256: 222
Description: Perl Compatible Regular Expressions

Package: cyclic-pkg
Version: 1.0
Depends: pcre2
Filename: pool/main/c/cyclic/cyclic_1.0_aarch64.deb
Size: 10
SHA256: 333
Description: Cycle test
";

    #[test]
    fn parses_stanzas_and_resolves_deps_safely() {
        let recs = parse_packages_index(SAMPLE_PACKAGES);
        assert_eq!(recs.len(), 4);
        let map: HashMap<_, _> = recs.into_iter().map(|r| (r.package.clone(), r)).collect();
        let rg = map.get("ripgrep").unwrap();
        assert_eq!(rg.depends, vec!["libc++", "pcre2|regex"]);
        assert!(rg.description.contains("written in Rust."));

        let order = resolve_dependencies(&map, &["ripgrep".into()], &HashSet::new()).unwrap();
        let names: Vec<_> = order.iter().map(|r| r.package.as_str()).collect();
        assert_eq!(names.last().copied(), Some("ripgrep"));
        assert!(names.contains(&"libc++"));
        assert!(names.contains(&"pcre2"));
    }

    #[test]
    fn extracts_deb_and_rewrites_prefix() {
        let mut tar_buf = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_buf);
            let payload = b"#!/data/data/com.termux/files/usr/bin/sh\necho ok\n";
            let mut header = tar::Header::new_gnu();
            header
                .set_path("data/data/com.termux/files/usr/bin/demo")
                .unwrap();
            header.set_size(payload.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append(&header, &payload[..]).unwrap();
            builder.finish().unwrap();
        }
        let mut gz_buf = Vec::new();
        {
            let mut enc = GzEncoder::new(&mut gz_buf, Compression::default());
            std::io::Write::write_all(&mut enc, &tar_buf).unwrap();
            enc.finish().unwrap();
        }
        let mut deb_buf = Vec::new();
        {
            let mut ar_builder = ar::Builder::new(&mut deb_buf);
            let mut h = ar::Header::new(b"data.tar.gz".to_vec(), gz_buf.len() as u64);
            h.set_mode(0o644);
            ar_builder.append(&h, Cursor::new(&gz_buf)).unwrap();
        }

        let tmp = tempfile::tempdir().unwrap();
        let count = extract_deb_bytes(&deb_buf, tmp.path(), "id.volvasight.saisoecode").unwrap();
        assert_eq!(count, 1);
        let out = std::fs::read_to_string(tmp.path().join("bin/demo")).unwrap();
        assert!(out.contains("/data/data/id.volvasight.saisoecode/files/usr/bin/sh"));
    }

    #[test]
    fn common_tool_presets_present() {
        for name in [
            "npm",
            "jq",
            "make",
            "sqlite",
            "wget",
            "ffmpeg",
            "cloudflared",
        ] {
            assert!(
                PRESETS.iter().any(|(n, _)| *n == name),
                "missing preset {name}"
            );
        }
    }

    #[test]
    fn alternative_dependency_honours_installed_alternative() {
        // npm depends on `nodejs | nodejs-lts`: with nodejs-lts already
        // installed the resolver must not pull nodejs over it.
        let index_text = "Package: npm\nVersion: 1\nDepends: nodejs | nodejs-lts\nFilename: pool/npm.deb\nSize: 1\nSHA256: aa\nDescription: npm\n\nPackage: nodejs\nVersion: 26\nFilename: pool/nodejs.deb\nSize: 1\nSHA256: bb\nDescription: node\n\nPackage: nodejs-lts\nVersion: 24\nFilename: pool/nodejs-lts.deb\nSize: 1\nSHA256: cc\nDescription: node lts\n";
        let recs = parse_packages_index(index_text);
        let map: HashMap<_, _> = recs.into_iter().map(|r| (r.package.clone(), r)).collect();
        assert_eq!(map["npm"].depends, vec!["nodejs|nodejs-lts"]);
        let installed: HashSet<String> = ["nodejs-lts".to_string()].into_iter().collect();
        let order = resolve_dependencies(&map, &["npm".into()], &installed).unwrap();
        let names: Vec<_> = order.iter().map(|r| r.package.as_str()).collect();
        assert_eq!(names, vec!["npm"]);
        // Nothing installed: first alternative wins.
        let order = resolve_dependencies(&map, &["npm".into()], &HashSet::new()).unwrap();
        let names: Vec<_> = order.iter().map(|r| r.package.as_str()).collect();
        assert_eq!(names, vec!["nodejs", "npm"]);
    }

    fn fake_aarch64_elf() -> Vec<u8> {
        let mut b = vec![0u8; 64];
        b[..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
        b[4] = 2; // ELF64
        b[5] = 1; // little-endian
        b[18..20].copy_from_slice(&183u16.to_le_bytes()); // EM_AARCH64
        b
    }

    fn write_exec(path: &Path, bytes: &[u8]) {
        std::fs::write(path, bytes).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn recorded_but_missing_or_zero_binary_is_not_installed() {
        // Kyra's cloudflared: recorded, binary 0 bytes -> broken, must
        // reinstall; missing binary likewise; real binary verified;
        // library package without known payload trusts the record.
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("cloudflared"), b"").unwrap();
        write_exec(&bin.join("jq"), &fake_aarch64_elf());
        let rec = |name: &str| InstalledPackage {
            package: name.into(),
            version: "1".into(),
            files_count: 1,
            installed_at: "0".into(),
            files: Vec::new(),
        };
        let list = vec![rec("cloudflared"), rec("ffmpeg"), rec("jq"), rec("libc++")];
        let (ok, broken) = verified_installed_set(dir.path(), &list);
        assert_eq!(
            broken,
            vec!["cloudflared".to_string(), "ffmpeg".to_string()]
        );
        assert!(ok.contains("jq") && ok.contains("libc++"));
        assert_eq!(package_payload_ok(dir.path(), "cloudflared"), Some(false));
        write_exec(&bin.join("cloudflared"), &fake_aarch64_elf());
        assert_eq!(package_payload_ok(dir.path(), "cloudflared"), Some(true));
        // Resolver with the verified set plans a real reinstall.
        let index_text = "Package: cloudflared\nVersion: 1\nFilename: pool/c.deb\nSize: 1\nSHA256: aa\nDescription: tunnel\n";
        let recs = parse_packages_index(index_text);
        let map: HashMap<_, _> = recs.into_iter().map(|r| (r.package.clone(), r)).collect();
        let (ok2, _) = verified_installed_set(dir.path(), &[rec("cloudflared")]);
        assert!(resolve_dependencies(&map, &["cloudflared".into()], &ok2)
            .unwrap()
            .is_empty());
        std::fs::write(bin.join("cloudflared"), b"").unwrap();
        let (ok3, broken3) = verified_installed_set(dir.path(), &[rec("cloudflared")]);
        assert_eq!(broken3.len(), 1);
        assert_eq!(
            resolve_dependencies(&map, &["cloudflared".into()], &ok3)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn clang_preset_and_cc_symlink() {
        assert!(PRESETS.iter().any(|(n, _)| *n == "clang"));
        let dir = tempfile::tempdir().unwrap();
        // No clang yet: nothing created.
        assert!(!ensure_cc_symlink(dir.path()).unwrap());
        std::fs::create_dir_all(dir.path().join("bin")).unwrap();
        std::fs::write(dir.path().join("bin/clang"), "#!/bin/sh\n").unwrap();
        assert!(ensure_cc_symlink(dir.path()).unwrap());
        let cc = dir.path().join("bin/cc");
        assert!(cc.exists());
        #[cfg(unix)]
        assert_eq!(std::fs::read_link(&cc).unwrap(), PathBuf::from("clang"));
        // Second call keeps the existing cc untouched.
        assert!(!ensure_cc_symlink(dir.path()).unwrap());
    }

    #[test]
    fn garbage_or_wrong_arch_binary_is_not_installed() {
        // Kyra v1.4.14: cloudflared binary existed >0 bytes but was not
        // runnable; payload check must reject garbage, x86_64 ELF, and
        // non-executable files, and accept aarch64 ELF + shebang.
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        write_exec(&bin.join("cloudflared"), b"not a binary at all, just text");
        assert_eq!(package_payload_ok(dir.path(), "cloudflared"), Some(false));
        let mut x86 = fake_aarch64_elf();
        x86[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
        write_exec(&bin.join("cloudflared"), &x86);
        assert_eq!(package_payload_ok(dir.path(), "cloudflared"), Some(false));
        std::fs::write(bin.join("cloudflared"), fake_aarch64_elf()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                bin.join("cloudflared"),
                std::fs::Permissions::from_mode(0o644),
            )
            .unwrap();
            assert_eq!(package_payload_ok(dir.path(), "cloudflared"), Some(false));
        }
        write_exec(&bin.join("cloudflared"), &fake_aarch64_elf());
        assert_eq!(package_payload_ok(dir.path(), "cloudflared"), Some(true));
        write_exec(&bin.join("npm"), b"#!/usr/bin/env node\n");
        assert_eq!(package_payload_ok(dir.path(), "npm"), Some(true));
        // git without its https helper is a broken install (v1.4.26
        // Hermes report): bin/git alone must not count.
        write_exec(&bin.join("git"), &fake_aarch64_elf());
        assert_eq!(package_payload_ok(dir.path(), "git"), Some(false));
        let core = dir.path().join("libexec/git-core");
        std::fs::create_dir_all(&core).unwrap();
        write_exec(&core.join("git-remote-http"), &fake_aarch64_elf());
        #[cfg(unix)]
        std::os::unix::fs::symlink("git-remote-http", core.join("git-remote-https")).unwrap();
        #[cfg(not(unix))]
        write_exec(&core.join("git-remote-https"), &fake_aarch64_elf());
        assert_eq!(package_payload_ok(dir.path(), "git"), Some(true));
    }

    #[test]
    fn uninstall_removes_only_own_files_and_record() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = PkgManager::new(
            dir.path().to_path_buf(),
            "id.volvasight.saisoecode".into(),
            None,
        );
        std::fs::create_dir_all(dir.path().join("bin")).unwrap();
        std::fs::create_dir_all(dir.path().join("lib")).unwrap();
        write_exec(&dir.path().join("bin/cloudflared"), &fake_aarch64_elf());
        std::fs::write(dir.path().join("lib/libshared.so"), b"shared").unwrap();
        mgr.save_installed(&[InstalledPackage {
            package: "cloudflared".into(),
            version: "1".into(),
            files_count: 1,
            installed_at: "0".into(),
            files: vec!["bin/cloudflared".into()],
        }])
        .unwrap();
        assert_eq!(mgr.uninstall("cloudflared").unwrap(), 1);
        assert!(!dir.path().join("bin/cloudflared").exists());
        assert!(dir.path().join("lib/libshared.so").exists());
        assert!(mgr.list_installed().is_empty());
        assert!(mgr.uninstall("cloudflared").is_err());
        // After uninstall the resolver plans a fresh install again.
        let index_text = "Package: cloudflared\nVersion: 1\nFilename: pool/c.deb\nSize: 1\nSHA256: aa\nDescription: tunnel\n";
        let recs = parse_packages_index(index_text);
        let map: HashMap<_, _> = recs.into_iter().map(|r| (r.package.clone(), r)).collect();
        assert_eq!(
            resolve_dependencies(&map, &["cloudflared".into()], &HashSet::new())
                .unwrap()
                .len(),
            1
        );
    }
}
