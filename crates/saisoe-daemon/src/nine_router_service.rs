//! Built-in 9router service: install/start/stop inside SaIsoE Code so
//! the engines no longer depend on a Termux instance.
//!
//! The npm package is pinned; install uses `--ignore-scripts` (its
//! postinstall only warms optional SQLite/tray runtimes and cli.js
//! self-heals). The daemon owns the child process, binds 127.0.0.1
//! only, keeps data in `~/.9router` (DATA_DIR) so a Termux folder can
//! be copied over once, and generates JWT_SECRET / INITIAL_PASSWORD
//! once into a 0600 file next to the data — never the upstream default
//! password, never returned by the API or logged.

use serde::Serialize;
use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::Mutex;

pub const NINE_ROUTER_PINNED_VERSION: &str = "0.6.13";
pub const NINE_ROUTER_PORT: u16 = 20128;
pub const SETTING_AUTOSTART: &str = "nine_router_autostart";

#[derive(Debug, Clone, Serialize)]
pub struct NineRouterServiceStatus {
    pub installed: bool,
    pub version: Option<String>,
    pub running: bool,
    pub pid: Option<u32>,
    pub port: u16,
    pub dashboard_url: String,
    pub autostart: bool,
    pub log_tail: Vec<String>,
}

pub struct NineRouterService {
    child: Mutex<Option<tokio::process::Child>>,
    log: Mutex<VecDeque<String>>,
}

impl Default for NineRouterService {
    fn default() -> Self {
        Self::new()
    }
}

impl NineRouterService {
    pub fn new() -> Self {
        Self {
            child: Mutex::new(None),
            log: Mutex::new(VecDeque::new()),
        }
    }

    async fn push_log(&self, line: String) {
        let mut log = self.log.lock().await;
        if log.len() >= 40 {
            log.pop_front();
        }
        log.push_back(line.chars().take(300).collect());
    }
}

fn cli_js(prefix: &Path) -> PathBuf {
    prefix.join("lib/node_modules/9router/cli.js")
}

pub fn installed_version(prefix: &Path) -> Option<String> {
    let text = std::fs::read_to_string(prefix.join("lib/node_modules/9router/package.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    v.get("version")?.as_str().map(str::to_string)
}

pub fn is_installed(prefix: &Path) -> bool {
    cli_js(prefix).is_file() && installed_version(prefix).is_some()
}

fn service_env(prefix: &Path) -> Vec<(String, String)> {
    let home = prefix.join("home");
    // OPENSSL_CONF must be set explicitly: prefix node/npm have the
    // Termux openssl.cnf path compiled in, unreachable from this app,
    // so npm dies at startup with "OpenSSL configuration error ...
    // Permission denied" (v1.4.22 phone report, 9router install).
    // openssl_env creates the minimal prefix config (fallback
    // /dev/null) and adds SSL_CERT_FILE when the CA bundle exists.
    let mut env = vec![
        ("HOME".into(), home.to_string_lossy().to_string()),
        ("PREFIX".into(), prefix.to_string_lossy().to_string()),
        (
            "LD_LIBRARY_PATH".into(),
            prefix.join("lib").to_string_lossy().to_string(),
        ),
        (
            "PATH".into(),
            format!(
                "{}:{}",
                prefix.join("bin").display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        ),
        ("TMPDIR".into(), prefix.join("tmp").to_string_lossy().to_string()),
    ];
    env.extend(saisoe_box::openssl_env(prefix));
    env.extend(saisoe_box::git_env(prefix));
    env
}

/// Installs the pinned 9router into the prefix with npm.
pub async fn install(prefix: &Path) -> Result<String, String> {
    let npm = prefix.join("bin/npm");
    if !npm.is_file() {
        return Err(
            "npm is not installed yet. Install the Node.js package in Settings -> Packages first."
                .into(),
        );
    }
    let mut cmd = tokio::process::Command::new(&npm);
    cmd.args([
        "install",
        "-g",
        "--ignore-scripts",
        "--no-audit",
        "--no-fund",
        &format!("9router@{NINE_ROUTER_PINNED_VERSION}"),
    ])
    .envs(service_env(prefix))
    .env("npm_config_prefix", prefix)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let out = cmd
        .output()
        .await
        .map_err(|e| format!("run npm install 9router: {e}"))?;
    if !out.status.success() {
        let tail: String = String::from_utf8_lossy(&out.stderr)
            .lines()
            .rev()
            .take(5)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        return Err(format!("npm install 9router failed: {tail}"));
    }
    match installed_version(prefix) {
        Some(v) if v == NINE_ROUTER_PINNED_VERSION && cli_js(prefix).is_file() => Ok(v),
        other => Err(format!(
            "9router install finished but payload check failed (version {other:?})"
        )),
    }
}

fn random_hex(bytes: usize) -> Result<String, String> {
    let mut buf = vec![0u8; bytes];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .map_err(|e| format!("read /dev/urandom: {e}"))?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Generated service secrets, created once in a 0600 file inside the
/// data dir. Values are never returned to callers of the status API.
fn ensure_secrets(data_dir: &Path) -> Result<(String, String), String> {
    let path = data_dir.join(".saisoe-secrets.json");
    if let Ok(text) = std::fs::read_to_string(&path) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
            if let (Some(j), Some(p)) = (
                v.get("jwt_secret").and_then(|x| x.as_str()),
                v.get("initial_password").and_then(|x| x.as_str()),
            ) {
                if !j.is_empty() && !p.is_empty() {
                    return Ok((j.to_string(), p.to_string()));
                }
            }
        }
    }
    std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
    let jwt = random_hex(32)?;
    let password = random_hex(12)?;
    let body = serde_json::json!({ "jwt_secret": jwt, "initial_password": password });
    crate::nine_router::write_private_file(&path, &body.to_string())?;
    Ok((jwt, password))
}

pub async fn status(
    svc: &NineRouterService,
    prefix: &Path,
    autostart: bool,
) -> NineRouterServiceStatus {
    let mut guard = svc.child.lock().await;
    let mut running = false;
    let mut pid = None;
    if let Some(child) = guard.as_mut() {
        match child.try_wait() {
            Ok(None) => {
                running = true;
                pid = child.id();
            }
            _ => {
                *guard = None;
            }
        }
    }
    NineRouterServiceStatus {
        installed: is_installed(prefix),
        version: installed_version(prefix),
        running,
        pid,
        port: NINE_ROUTER_PORT,
        dashboard_url: format!("http://127.0.0.1:{NINE_ROUTER_PORT}"),
        autostart,
        log_tail: svc.log.lock().await.iter().cloned().collect(),
    }
}

pub async fn start(svc: &std::sync::Arc<NineRouterService>, prefix: &Path) -> Result<(), String> {
    {
        let mut guard = svc.child.lock().await;
        if let Some(child) = guard.as_mut() {
            if matches!(child.try_wait(), Ok(None)) {
                return Ok(());
            }
            *guard = None;
        }
    }
    if !is_installed(prefix) {
        return Err("9router is not installed yet. Tap Install first.".into());
    }
    // Port conflict (e.g. the Termux instance still running) is a clear
    // error, not a crash loop.
    match std::net::TcpListener::bind(("127.0.0.1", NINE_ROUTER_PORT)) {
        Ok(listener) => drop(listener),
        Err(_) => {
            return Err(format!(
                "Port {NINE_ROUTER_PORT} is already in use — 9router in Termux may still be running. Stop it first, then start the built-in one."
            ))
        }
    }
    let home = prefix.join("home");
    let data_dir = home.join(".9router");
    std::fs::create_dir_all(&data_dir).map_err(|e| e.to_string())?;
    let (jwt, password) = ensure_secrets(&data_dir)?;
    let node = prefix.join("bin/node");
    let mut cmd = tokio::process::Command::new(&node);
    cmd.arg(cli_js(prefix))
        .args([
            "--host",
            "127.0.0.1",
            "--port",
            &NINE_ROUTER_PORT.to_string(),
            "--no-browser",
            "--skip-update",
        ])
        .envs(service_env(prefix))
        .env("DATA_DIR", &data_dir)
        .env("JWT_SECRET", jwt)
        .env("INITIAL_PASSWORD", password)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(false);
    // Own process group: cli.js spawns a next-server child, and Stop
    // must take the whole tree down or the port stays held.
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn().map_err(|e| format!("start 9router: {e}"))?;
    for stream in [child.stdout.take().map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
                   child.stderr.take().map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Unpin + Send>)]
    .into_iter()
    .flatten()
    {
        let svc2 = svc.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stream).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if !line.trim().is_empty() {
                    svc2.push_log(line).await;
                }
            }
        });
    }
    *svc.child.lock().await = Some(child);
    // Wait for the port to accept, or the child to die.
    for _ in 0..120 {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        {
            let mut guard = svc.child.lock().await;
            if let Some(child) = guard.as_mut() {
                if let Ok(Some(exit)) = child.try_wait() {
                    *guard = None;
                    let tail = svc
                        .log
                        .lock()
                        .await
                        .iter()
                        .rev()
                        .take(3)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(" | ");
                    return Err(format!("9router exited early ({exit}). {tail}"));
                }
            }
        }
        if tokio::net::TcpStream::connect(("127.0.0.1", NINE_ROUTER_PORT))
            .await
            .is_ok()
        {
            svc.push_log(format!("9router listening on 127.0.0.1:{NINE_ROUTER_PORT}"))
                .await;
            return Ok(());
        }
    }
    Err("9router did not open its port within 60 seconds; check the log below.".into())
}

pub async fn stop(svc: &NineRouterService) -> Result<(), String> {
    let mut guard = svc.child.lock().await;
    if let Some(mut child) = guard.take() {
        #[cfg(unix)]
        if let Some(pid) = child.id() {
            // Negative pid = the child's process group (cli.js +
            // next-server). SIGTERM first, then force.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGTERM);
            }
            tokio::time::sleep(std::time::Duration::from_millis(800)).await;
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
    Ok(())
}

/// Dashboard password for the authenticated UI (show/copy button).
/// Generated on first use if the service never started. Never logged.
pub fn dashboard_password(prefix: &Path) -> Result<String, String> {
    let data_dir = prefix.join("home/.9router");
    let (_jwt, password) = ensure_secrets(&data_dir)?;
    Ok(password)
}

#[derive(Debug, Clone, Serialize)]
pub struct NineRouterImportResult {
    pub files: usize,
    pub backup: Option<String>,
    pub source_deleted: bool,
}

fn looks_like_nine_router_data(dir: &Path) -> bool {
    dir.join("db/data.sqlite").is_file()
        || dir.join("db.json").is_file()
        || dir.join("api-keys.json").is_file()
}

fn copy_tree(src: &Path, dst: &Path, files: &mut usize) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in std::fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        let name = entry.file_name();
        if name == ".saisoe-secrets.json" {
            continue; // keep this app's own generated secrets
        }
        if ft.is_symlink() {
            return Err(format!(
                "Import refused: {} is a symlink. Copy real files from Termux instead.",
                entry.path().display()
            ));
        }
        let target = dst.join(&name);
        if ft.is_dir() {
            copy_tree(&entry.path(), &target, files)?;
        } else if ft.is_file() {
            std::fs::copy(entry.path(), &target).map_err(|e| e.to_string())?;
            *files += 1;
            if *files > 20_000 {
                return Err("Import refused: more than 20000 files.".into());
            }
        }
    }
    Ok(())
}

/// Import a copied `~/.9router` folder from shared storage (Termux's
/// private folder is unreadable by other apps, so the user copies it
/// to ~/storage/shared first). Validates structure, backs up current
/// data, refuses while running, optionally deletes the source copy
/// (it contains provider keys).
pub async fn import_data(
    svc: &NineRouterService,
    prefix: &Path,
    source: &Path,
    delete_source: bool,
) -> Result<NineRouterImportResult, String> {
    {
        let mut guard = svc.child.lock().await;
        if let Some(child) = guard.as_mut() {
            if matches!(child.try_wait(), Ok(None)) {
                return Err(
                    "Built-in 9router is running. Stop it first, then import.".into(),
                );
            }
            *guard = None;
        }
    }
    let src = source
        .canonicalize()
        .map_err(|_| format!("Folder not found: {}", source.display()))?;
    let home = prefix.join("home");
    let shared_roots = [Path::new("/sdcard"), Path::new("/storage/emulated/0")];
    let allowed = shared_roots.iter().any(|r| {
        r.canonicalize()
            .map(|c| src.starts_with(&c))
            .unwrap_or(false)
    }) || src.starts_with(&home);
    if !allowed {
        return Err(
            "Import source must be in shared storage (e.g. /sdcard/9router-pindah).".into(),
        );
    }
    // Accept either the contents or a folder containing `.9router/`.
    let root = if looks_like_nine_router_data(&src) {
        src.clone()
    } else if looks_like_nine_router_data(&src.join(".9router")) {
        src.join(".9router")
    } else {
        return Err(
            "That folder does not look like 9router data (no db/data.sqlite, db.json, or api-keys.json). In Termux run: mkdir -p ~/storage/shared/9router-pindah && cp -r ~/.9router/. ~/storage/shared/9router-pindah/"
                .into(),
        );
    };
    let data_dir = home.join(".9router");
    if src == data_dir.canonicalize().unwrap_or_default() {
        return Err("Source is already the built-in 9router data folder.".into());
    }
    let staging = home.join(".9router.importing");
    let _ = std::fs::remove_dir_all(&staging);
    let mut files = 0usize;
    let copied = copy_tree(&root, &staging, &mut files);
    if let Err(e) = copied {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    if files == 0 {
        let _ = std::fs::remove_dir_all(&staging);
        return Err("Import folder is empty.".into());
    }
    // Preserve this app's generated secrets so the password button and
    // the service env stay in sync after import.
    let secrets = data_dir.join(".saisoe-secrets.json");
    if secrets.is_file() {
        let _ = std::fs::copy(&secrets, staging.join(".saisoe-secrets.json"));
    }
    let mut backup = None;
    if data_dir.exists() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let dest = home.join(format!(".9router.backup-{stamp}"));
        std::fs::rename(&data_dir, &dest).map_err(|e| format!("backup current data: {e}"))?;
        backup = Some(dest.to_string_lossy().to_string());
    }
    std::fs::rename(&staging, &data_dir).map_err(|e| format!("activate imported data: {e}"))?;
    let mut source_deleted = false;
    if delete_source && shared_roots.iter().any(|r| src.starts_with(r)) {
        source_deleted = std::fs::remove_dir_all(&src).is_ok();
    }
    Ok(NineRouterImportResult {
        files,
        backup,
        source_deleted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_generated_once_and_private() {
        let tmp = tempfile::tempdir().unwrap();
        let (j1, p1) = ensure_secrets(tmp.path()).unwrap();
        let (j2, p2) = ensure_secrets(tmp.path()).unwrap();
        assert_eq!(j1, j2);
        assert_eq!(p1, p2);
        assert!(j1.len() >= 32 && p1.len() >= 16);
        assert_ne!(p1, "123456");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(tmp.path().join(".saisoe-secrets.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[tokio::test]
    async fn import_validates_backs_up_and_preserves_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path();
        let home = prefix.join("home");
        // current data + generated secrets
        let cur = home.join(".9router/db");
        std::fs::create_dir_all(&cur).unwrap();
        std::fs::write(cur.join("data.sqlite"), b"old").unwrap();
        let pw = dashboard_password(prefix).unwrap();
        // source under home (allowed root in tests)
        let src = home.join("9router-pindah/db");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("data.sqlite"), b"new-combos").unwrap();
        std::fs::write(home.join("9router-pindah/api-keys.json"), b"{}").unwrap();
        let svc = NineRouterService::new();
        let r = import_data(&svc, prefix, &home.join("9router-pindah"), true)
            .await
            .unwrap();
        assert_eq!(r.files, 2);
        assert!(r.backup.is_some());
        assert!(!r.source_deleted, "home source is never auto-deleted");
        assert_eq!(
            std::fs::read(home.join(".9router/db/data.sqlite")).unwrap(),
            b"new-combos"
        );
        assert_eq!(dashboard_password(prefix).unwrap(), pw);
        // invalid folder rejected, current data untouched
        let bad = home.join("bukan-9router");
        std::fs::create_dir_all(&bad).unwrap();
        assert!(import_data(&svc, prefix, &bad, false).await.is_err());
        assert_eq!(
            std::fs::read(home.join(".9router/db/data.sqlite")).unwrap(),
            b"new-combos"
        );
    }

    #[test]
    fn service_env_sets_openssl_conf_explicitly() {
        let tmp = tempfile::tempdir().unwrap();
        let env = service_env(tmp.path());
        let conf = env
            .iter()
            .find(|(k, _)| k == "OPENSSL_CONF")
            .map(|(_, v)| v.clone())
            .expect("OPENSSL_CONF must be set, not inherited");
        assert!(conf.ends_with("etc/tls/openssl.cnf"), "{conf}");
        assert!(Path::new(&conf).is_file(), "config created on demand");
        assert!(env
            .iter()
            .any(|(k, v)| k == "GIT_CONFIG_NOSYSTEM" && v == "1"));
    }

    #[test]
    fn installed_check_reads_payload() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!is_installed(tmp.path()));
        let dir = tmp.path().join("lib/node_modules/9router");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cli.js"), "// x").unwrap();
        std::fs::write(
            dir.join("package.json"),
            format!("{{\"version\":\"{NINE_ROUTER_PINNED_VERSION}\"}}"),
        )
        .unwrap();
        assert!(is_installed(tmp.path()));
        assert_eq!(
            installed_version(tmp.path()).as_deref(),
            Some(NINE_ROUTER_PINNED_VERSION)
        );
    }
}
