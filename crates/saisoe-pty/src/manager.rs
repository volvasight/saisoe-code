use crate::osc7501::Osc7501Parser;
use anyhow::{anyhow, Context, Result};
use saisoe_core::SessionStatus;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::ffi::CStr;
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use tokio::sync::broadcast;

const RING_CAPACITY: usize = 2 * 1024 * 1024; // 2 MiB scrollback replay buffer

fn ptsname_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Pure POSIX Bionic-safe PTY pair allocation (no `-lutil` / `openpty()` dependency).
fn open_pty_pair(rows: u16, cols: u16) -> Result<(RawFd, RawFd)> {
    unsafe {
        let master = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
        if master < 0 {
            return Err(anyhow!(
                "posix_openpt failed: {}",
                std::io::Error::last_os_error()
            ));
        }

        if libc::grantpt(master) != 0 {
            let err = std::io::Error::last_os_error();
            libc::close(master);
            return Err(anyhow!("grantpt failed: {err}"));
        }
        if libc::unlockpt(master) != 0 {
            let err = std::io::Error::last_os_error();
            libc::close(master);
            return Err(anyhow!("unlockpt failed: {err}"));
        }

        let slave_path = {
            let _guard = ptsname_lock().lock().unwrap();
            let ptr = libc::ptsname(master);
            if ptr.is_null() {
                let err = std::io::Error::last_os_error();
                libc::close(master);
                return Err(anyhow!("ptsname failed: {err}"));
            }
            CStr::from_ptr(ptr).to_owned()
        };

        let slave = libc::open(
            slave_path.as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
        );
        if slave < 0 {
            let err = std::io::Error::last_os_error();
            libc::close(master);
            return Err(anyhow!("open slave pty failed: {err}"));
        }

        let ws = libc::winsize {
            ws_row: rows.max(1),
            ws_col: cols.max(1),
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        libc::ioctl(master, libc::TIOCSWINSZ, &ws);
        Ok((master, slave))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PtyInfo {
    pub id: String,
    pub command: String,
    pub cwd: String,
    pub rows: u16,
    pub cols: u16,
    pub alive: bool,
    pub status: SessionStatus,
}

#[derive(Debug, Clone)]
pub enum PtyBroadcast {
    Output(Vec<u8>),
    Status(SessionStatus),
    Exit(Option<i32>),
}

struct PtyInstance {
    info: Mutex<PtyInfo>,
    master_fd: RawFd,
    writer: Mutex<File>,
    ring: Mutex<VecDeque<u8>>,
    tx: broadcast::Sender<PtyBroadcast>,
    child: Mutex<Child>,
}

impl PtyInstance {
    fn append_ring(&self, chunk: &[u8]) {
        let mut ring = self.ring.lock().unwrap();
        if chunk.len() >= RING_CAPACITY {
            ring.clear();
            let start = chunk.len() - RING_CAPACITY;
            ring.extend(&chunk[start..]);
            return;
        }
        let overflow = (ring.len() + chunk.len()).saturating_sub(RING_CAPACITY);
        for _ in 0..overflow {
            ring.pop_front();
        }
        ring.extend(chunk);
    }

    fn snapshot(&self) -> Vec<u8> {
        let ring = self.ring.lock().unwrap();
        ring.iter().copied().collect()
    }
}

impl Drop for PtyInstance {
    fn drop(&mut self) {
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub type StatusCallback = Arc<dyn Fn(String, SessionStatus) + Send + Sync + 'static>;

#[derive(Clone)]
pub struct PtyManager {
    instances: Arc<Mutex<HashMap<String, Arc<PtyInstance>>>>,
    status_cb: Arc<Mutex<Option<StatusCallback>>>,
}

impl Default for PtyManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PtyManager {
    pub fn new() -> Self {
        Self {
            instances: Arc::new(Mutex::new(HashMap::new())),
            status_cb: Arc::new(Mutex::new(None)),
        }
    }

    pub fn set_status_callback(&self, cb: StatusCallback) {
        *self.status_cb.lock().unwrap() = Some(cb);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        &self,
        id: String,
        cmd: &str,
        args: &[String],
        cwd: &Path,
        env: &[(String, String)],
        rows: u16,
        cols: u16,
    ) -> Result<PtyInfo> {
        let (master_fd, slave_fd) = open_pty_pair(rows, cols)?;

        // Dup master for independent read and write File handles.
        let read_fd = unsafe { libc::fcntl(master_fd, libc::F_DUPFD_CLOEXEC, 0) };
        if read_fd < 0 {
            let err = std::io::Error::last_os_error();
            unsafe {
                libc::close(master_fd);
                libc::close(slave_fd);
            }
            return Err(anyhow!("dup master pty failed: {err}"));
        }

        let mut command = Command::new(cmd);
        command.args(args);
        if cwd.exists() {
            command.current_dir(cwd);
        }
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        for (k, v) in env {
            // Empty value = explicitly remove from the child env
            // (e.g. built-in AGY clearing the preset Gemini
            // endpoint/key so its own login wins).
            if v.is_empty() {
                command.env_remove(k);
            } else {
                command.env(k, v);
            }
        }

        command.stdin(Stdio::null());
        command.stdout(Stdio::null());
        command.stderr(Stdio::null());

        let slave_for_child = slave_fd;
        let master_for_close = master_fd;
        let read_for_close = read_fd;
        unsafe {
            command.pre_exec(move || {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::ioctl(slave_for_child, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                libc::dup2(slave_for_child, 0);
                libc::dup2(slave_for_child, 1);
                libc::dup2(slave_for_child, 2);
                if slave_for_child > 2 {
                    libc::close(slave_for_child);
                }
                libc::close(master_for_close);
                libc::close(read_for_close);
                Ok(())
            });
        }

        let child = match command.spawn() {
            Ok(c) => c,
            Err(e) => {
                unsafe {
                    libc::close(slave_fd);
                    libc::close(master_fd);
                    libc::close(read_fd);
                }
                return Err(e).with_context(|| format!("failed to spawn pty command `{cmd}`"));
            }
        };

        // Parent closes slave fd immediately so EOF fires when child exits.
        unsafe {
            libc::close(slave_fd);
        }

        let writer = unsafe { File::from_raw_fd(master_fd) };
        let mut reader = unsafe { File::from_raw_fd(read_fd) };
        let (tx, _) = broadcast::channel(512);

        let info = PtyInfo {
            id: id.clone(),
            command: if args.is_empty() {
                cmd.to_string()
            } else {
                format!("{cmd} {}", args.join(" "))
            },
            cwd: cwd.to_string_lossy().to_string(),
            rows: rows.max(1),
            cols: cols.max(1),
            alive: true,
            status: SessionStatus::Idle,
        };

        let instance = Arc::new(PtyInstance {
            info: Mutex::new(info.clone()),
            master_fd: writer.as_raw_fd(),
            writer: Mutex::new(writer),
            ring: Mutex::new(VecDeque::with_capacity(64 * 1024)),
            tx,
            child: Mutex::new(child),
        });

        self.instances.lock().unwrap().insert(id.clone(), instance.clone());

        let status_cb_ref = self.status_cb.clone();
        let reader_id = id.clone();
        thread::Builder::new()
            .name(format!("saisoe-pty-{}", &id[..id.len().min(8)]))
            .spawn(move || {
                let mut parser = Osc7501Parser::new();
                let mut buf = [0u8; 8192];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let slice = &buf[..n];
                            instance.append_ring(slice);
                            let _ = instance.tx.send(PtyBroadcast::Output(slice.to_vec()));
                            let updates = parser.feed(slice);
                            for status in updates {
                                {
                                    let mut inf = instance.info.lock().unwrap();
                                    inf.status = status;
                                }
                                let _ = instance.tx.send(PtyBroadcast::Status(status));
                                if let Some(cb) = status_cb_ref.lock().unwrap().clone() {
                                    cb(reader_id.clone(), status);
                                }
                            }
                        }
                        Err(e) if e.raw_os_error() == Some(libc::EIO) => break,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => {
                            tracing::debug!("pty read error for {reader_id}: {e}");
                            break;
                        }
                    }
                }
                let exit_code = instance
                    .child
                    .lock()
                    .ok()
                    .and_then(|mut c| c.wait().ok())
                    .and_then(|s| s.code());
                {
                    let mut inf = instance.info.lock().unwrap();
                    inf.alive = false;
                }
                let _ = instance.tx.send(PtyBroadcast::Exit(exit_code));
            })?;

        Ok(info)
    }

    pub fn write(&self, id: &str, data: &[u8]) -> Result<()> {
        let inst = self.get_instance(id)?;
        let mut w = inst.writer.lock().unwrap();
        w.write_all(data)?;
        w.flush()?;
        Ok(())
    }

    pub fn resize(&self, id: &str, rows: u16, cols: u16) -> Result<()> {
        let inst = self.get_instance(id)?;
        let ws = libc::winsize {
            ws_row: rows.max(1),
            ws_col: cols.max(1),
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let rc = unsafe { libc::ioctl(inst.master_fd, libc::TIOCSWINSZ, &ws) };
        if rc != 0 {
            return Err(anyhow!(
                "TIOCSWINSZ failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let mut inf = inst.info.lock().unwrap();
        inf.rows = rows.max(1);
        inf.cols = cols.max(1);
        Ok(())
    }

    pub fn snapshot(&self, id: &str) -> Result<Vec<u8>> {
        Ok(self.get_instance(id)?.snapshot())
    }

    pub fn subscribe(&self, id: &str) -> Result<broadcast::Receiver<PtyBroadcast>> {
        Ok(self.get_instance(id)?.tx.subscribe())
    }

    pub fn info(&self, id: &str) -> Result<PtyInfo> {
        Ok(self.get_instance(id)?.info.lock().unwrap().clone())
    }

    pub fn list(&self) -> Vec<PtyInfo> {
        self.instances
            .lock()
            .unwrap()
            .values()
            .map(|i| i.info.lock().unwrap().clone())
            .collect()
    }

    pub fn active_count(&self) -> usize {
        self.instances
            .lock()
            .unwrap()
            .values()
            .filter(|i| i.info.lock().unwrap().alive)
            .count()
    }

    pub fn kill(&self, id: &str) -> Result<()> {
        let inst = self
            .instances
            .lock()
            .unwrap()
            .remove(id)
            .ok_or_else(|| anyhow!("pty {id} not found"))?;
        Self::terminate_instance(&inst);
        Ok(())
    }

    pub fn kill_all(&self) {
        let all: Vec<Arc<PtyInstance>> = {
            let mut map = self.instances.lock().unwrap();
            map.drain().map(|(_, v)| v).collect()
        };
        for inst in all {
            Self::terminate_instance(&inst);
        }
    }

    fn terminate_instance(inst: &Arc<PtyInstance>) {
        let pid = inst.child.lock().ok().map(|c| c.id());
        if let Some(pid) = pid {
            terminate_process_group(pid);
        }
        if let Ok(mut child) = inst.child.lock() {
            let _ = child.kill();
        }
    }

    fn get_instance(&self, id: &str) -> Result<Arc<PtyInstance>> {
        self.instances
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow!("pty {id} not found"))
    }
}

#[cfg(unix)]
fn terminate_process_group(pid: u32) {
    if pid == 0 {
        return;
    }
    let pgid = -(pid as libc::pid_t);
    unsafe {
        let _ = libc::kill(pgid, libc::SIGTERM);
    }
    thread::sleep(std::time::Duration::from_millis(60));
    unsafe {
        let _ = libc::kill(pgid, libc::SIGKILL);
    }
}

#[cfg(not(unix))]
fn terminate_process_group(_pid: u32) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    #[test]
    fn spawns_bionic_safe_pty_and_detects_osc7501() {
        let mgr = PtyManager::new();
        let saw_working = Arc::new(AtomicBool::new(false));
        let flag = saw_working.clone();
        mgr.set_status_callback(Arc::new(move |_id, status| {
            if status == SessionStatus::Working {
                flag.store(true, Ordering::SeqCst);
            }
        }));

        let args = vec![
            "-c".to_string(),
            "printf '\\033]7501;working\\007hello-pty\\n'".to_string(),
        ];
        mgr.spawn(
            "test-pty-1".into(),
            "/bin/sh",
            &args,
            Path::new("/tmp"),
            &[],
            24,
            80,
        )
        .unwrap();

        let mut ok = false;
        for _ in 0..40 {
            let snap = mgr.snapshot("test-pty-1").unwrap();
            let text = String::from_utf8_lossy(&snap);
            if text.contains("hello-pty") && saw_working.load(Ordering::SeqCst) {
                ok = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(ok, "expected hello-pty output and OSC 7501 Working status");
        let _ = mgr.kill("test-pty-1");
    }

    /// A terminal only ends once every copy of its descriptors is closed.
    #[test]
    fn other_processes_do_not_inherit_terminals() {
        let mgr = PtyManager::new();
        let args = ["-c".to_string(), "sleep 30".to_string()];
        mgr.spawn("test-fd-1".into(), "/bin/sh", &args, Path::new("/"), &[], 24, 80)
            .unwrap();
        let (master, slave) = open_pty_pair(24, 80).unwrap();
        let slave_path = std::fs::read_link(format!("/proc/self/fd/{slave}")).unwrap();

        let mut other = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let inherited: Vec<_> = std::fs::read_dir(format!("/proc/{}/fd", other.id()))
            .unwrap()
            .flatten()
            .filter_map(|fd| std::fs::read_link(fd.path()).ok())
            .filter(|path| *path == slave_path || path.ends_with("ptmx"))
            .collect();

        let _ = other.kill();
        let _ = other.wait();
        unsafe {
            libc::close(master);
            libc::close(slave);
        }
        mgr.kill("test-fd-1").unwrap();
        assert!(inherited.is_empty(), "inherited {inherited:?}");
    }

    #[cfg(unix)]
    #[test]
    fn kill_terminates_process_group_grandchildren() {
        let mgr = PtyManager::new();
        let args = vec![
            "-c".to_string(),
            "sleep 30 & echo CHILD_PID=$!; wait".to_string(),
        ];
        mgr.spawn(
            "test-pgid-1".into(),
            "/bin/sh",
            &args,
            Path::new("/tmp"),
            &[],
            24,
            80,
        )
        .unwrap();
        assert_eq!(mgr.active_count(), 1);

        let mut child_pid: Option<libc::pid_t> = None;
        for _ in 0..40 {
            let snap = mgr.snapshot("test-pgid-1").unwrap();
            let text = String::from_utf8_lossy(&snap);
            if let Some(pos) = text.find("CHILD_PID=") {
                let digits: String = text[pos + 10..]
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if let Ok(p) = digits.parse::<libc::pid_t>() {
                    if p > 0 {
                        child_pid = Some(p);
                        break;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let pid = child_pid.expect("expected grandchild pid from PTY output");
        assert_eq!(unsafe { libc::kill(pid, 0) }, 0, "grandchild should be alive before kill");

        mgr.kill("test-pgid-1").unwrap();
        assert_eq!(mgr.active_count(), 0);

        let mut gone = false;
        for _ in 0..30 {
            if unsafe { libc::kill(pid, 0) } != 0 {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(gone, "grandchild pid {pid} should be terminated with its process group");
    }
}
