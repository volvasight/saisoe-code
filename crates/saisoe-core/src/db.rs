use crate::models::{
    AgentKind, ApprovalItem, BridgeConfig, BridgeKind, CanonicalEvent, CanonicalEventKind,
    HandoffPacket, InterAgentMessage, Project, Session, SessionStatus, Worktree,
};
use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::thread;
use tokio::sync::{mpsc, oneshot};

type DbJob = Box<dyn FnOnce(&Connection) -> Result<()> + Send + 'static>;

#[derive(Clone)]
pub struct DbHandle {
    tx: mpsc::UnboundedSender<DbJob>,
}

impl DbHandle {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create db parent dir {}", parent.display()))?;
        }
        let path_buf = path.to_path_buf();
        let (init_tx, init_rx) = std::sync::mpsc::channel::<Result<()>>();
        let (tx, mut rx) = mpsc::unbounded_channel::<DbJob>();

        thread::Builder::new()
            .name("saisoe-sqlite-writer".to_string())
            .spawn(move || {
                let conn = match Connection::open(&path_buf) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = init_tx.send(Err(anyhow!("open sqlite: {e}")));
                        return;
                    }
                };
                if let Err(e) = init_schema(&conn) {
                    let _ = init_tx.send(Err(e));
                    return;
                }
                let _ = init_tx.send(Ok(()));

                while let Some(job) = rx.blocking_recv() {
                    if let Err(e) = job(&conn) {
                        tracing::error!("sqlite job failed: {e:#}");
                    }
                }
            })
            .context("spawn sqlite writer thread")?;

        init_rx
            .recv()
            .map_err(|e| anyhow!("sqlite init channel closed: {e}"))??;

        Ok(Self { tx })
    }

    pub fn open_in_memory() -> Result<Self> {
        let (init_tx, init_rx) = std::sync::mpsc::channel::<Result<()>>();
        let (tx, mut rx) = mpsc::unbounded_channel::<DbJob>();

        thread::Builder::new()
            .name("saisoe-sqlite-mem".to_string())
            .spawn(move || {
                let conn = match Connection::open_in_memory() {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = init_tx.send(Err(anyhow!("open in-memory sqlite: {e}")));
                        return;
                    }
                };
                if let Err(e) = init_schema(&conn) {
                    let _ = init_tx.send(Err(e));
                    return;
                }
                let _ = init_tx.send(Ok(()));
                while let Some(job) = rx.blocking_recv() {
                    let _ = job(&conn);
                }
            })?;

        init_rx.recv()??;
        Ok(Self { tx })
    }

    pub async fn run<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T> + Send + 'static,
    {
        let (resp_tx, resp_rx) = oneshot::channel();
        self.tx
            .send(Box::new(move |conn| {
                let res = f(conn);
                let _ = resp_tx.send(res);
                Ok(())
            }))
            .map_err(|_| anyhow!("sqlite writer thread stopped"))?;
        resp_rx
            .await
            .map_err(|_| anyhow!("sqlite writer dropped response"))?
    }

    // ---- Projects ----

    pub async fn insert_project(&self, p: Project) -> Result<Project> {
        self.run(move |conn| {
            conn.execute(
                "INSERT INTO projects (id, name, root_path, is_git, default_branch, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    p.id,
                    p.name,
                    p.root_path,
                    if p.is_git { 1 } else { 0 },
                    p.default_branch,
                    p.created_at.to_rfc3339()
                ],
            )?;
            Ok(p)
        })
        .await
    }

    pub async fn list_projects(&self) -> Result<Vec<Project>> {
        self.run(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, name, root_path, is_git, default_branch, created_at
                 FROM projects ORDER BY created_at DESC",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(Project {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    root_path: row.get(2)?,
                    is_git: row.get::<_, i64>(3)? != 0,
                    default_branch: row.get(4)?,
                    created_at: parse_dt(&row.get::<_, String>(5)?),
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        })
        .await
    }

    pub async fn get_project(&self, id: String) -> Result<Option<Project>> {
        self.run(move |conn| {
            conn.query_row(
                "SELECT id, name, root_path, is_git, default_branch, created_at
                 FROM projects WHERE id = ?1",
                params![id],
                |row| {
                    Ok(Project {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        root_path: row.get(2)?,
                        is_git: row.get::<_, i64>(3)? != 0,
                        default_branch: row.get(4)?,
                        created_at: parse_dt(&row.get::<_, String>(5)?),
                    })
                },
            )
            .optional()
            .map_err(Into::into)
        })
        .await
    }

    pub async fn delete_project(&self, id: String) -> Result<()> {
        self.run(move |conn| {
            conn.execute("DELETE FROM projects WHERE id = ?1", params![id])?;
            Ok(())
        })
        .await
    }

    // ---- Worktrees ----

    pub async fn insert_worktree(&self, w: Worktree) -> Result<Worktree> {
        self.run(move |conn| {
            conn.execute(
                "INSERT INTO worktrees (id, project_id, name, path, branch, is_main, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    w.id,
                    w.project_id,
                    w.name,
                    w.path,
                    w.branch,
                    if w.is_main { 1 } else { 0 },
                    w.created_at.to_rfc3339()
                ],
            )?;
            Ok(w)
        })
        .await
    }

    pub async fn list_worktrees(&self, project_id: Option<String>) -> Result<Vec<Worktree>> {
        self.run(move |conn| {
            let mut out = Vec::new();
            if let Some(pid) = project_id {
                let mut stmt = conn.prepare(
                    "SELECT id, project_id, name, path, branch, is_main, created_at
                     FROM worktrees WHERE project_id = ?1 ORDER BY is_main DESC, created_at ASC",
                )?;
                let rows = stmt.query_map(params![pid], map_worktree)?;
                for r in rows {
                    out.push(r?);
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT id, project_id, name, path, branch, is_main, created_at
                     FROM worktrees ORDER BY is_main DESC, created_at ASC",
                )?;
                let rows = stmt.query_map([], map_worktree)?;
                for r in rows {
                    out.push(r?);
                }
            }
            Ok(out)
        })
        .await
    }

    pub async fn get_worktree(&self, id: String) -> Result<Option<Worktree>> {
        self.run(move |conn| {
            conn.query_row(
                "SELECT id, project_id, name, path, branch, is_main, created_at
                 FROM worktrees WHERE id = ?1",
                params![id],
                map_worktree,
            )
            .optional()
            .map_err(Into::into)
        })
        .await
    }

    pub async fn delete_worktree(&self, id: String) -> Result<()> {
        self.run(move |conn| {
            conn.execute("DELETE FROM worktrees WHERE id = ?1", params![id])?;
            Ok(())
        })
        .await
    }

    pub async fn update_worktree_branch(
        &self,
        id: String,
        branch: String,
    ) -> Result<Option<Worktree>> {
        self.run(move |conn| {
            conn.execute(
                "UPDATE worktrees SET branch = ?1 WHERE id = ?2",
                params![branch, id],
            )?;
            conn.query_row(
                "SELECT id, project_id, name, path, branch, is_main, created_at
                 FROM worktrees WHERE id = ?1",
                params![id],
                map_worktree,
            )
            .optional()
            .map_err(Into::into)
        })
        .await
    }

    // ---- Sessions ----

    pub async fn insert_session(&self, s: Session) -> Result<Session> {
        self.run(move |conn| {
            conn.execute(
                "INSERT INTO sessions (
                    id, project_id, worktree_id, parent_session_id, handoff_from_session_id,
                    title, agent_kind, provider, model, command, status, unread, auto_approve,
                    pty_id, created_at, updated_at
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
                params![
                    s.id,
                    s.project_id,
                    s.worktree_id,
                    s.parent_session_id,
                    s.handoff_from_session_id,
                    s.title,
                    s.agent_kind.as_str(),
                    s.provider,
                    s.model,
                    s.command,
                    s.status.as_str(),
                    if s.unread { 1 } else { 0 },
                    if s.auto_approve { 1 } else { 0 },
                    s.pty_id,
                    s.created_at.to_rfc3339(),
                    s.updated_at.to_rfc3339()
                ],
            )?;
            Ok(s)
        })
        .await
    }

    pub async fn list_sessions(&self, project_id: Option<String>) -> Result<Vec<Session>> {
        self.run(move |conn| {
            let mut out = Vec::new();
            let base = "SELECT id, project_id, worktree_id, parent_session_id, handoff_from_session_id,
                        title, agent_kind, provider, model, command, status, unread, auto_approve,
                        pty_id, created_at, updated_at FROM sessions";
            if let Some(pid) = project_id {
                let sql = format!("{base} WHERE project_id = ?1 ORDER BY updated_at DESC");
                let mut stmt = conn.prepare(&sql)?;
                for r in stmt.query_map(params![pid], map_session)? {
                    out.push(r?);
                }
            } else {
                let sql = format!("{base} ORDER BY updated_at DESC");
                let mut stmt = conn.prepare(&sql)?;
                for r in stmt.query_map([], map_session)? {
                    out.push(r?);
                }
            }
            Ok(out)
        })
        .await
    }

    pub async fn get_session(&self, id: String) -> Result<Option<Session>> {
        self.run(move |conn| {
            conn.query_row(
                "SELECT id, project_id, worktree_id, parent_session_id, handoff_from_session_id,
                        title, agent_kind, provider, model, command, status, unread, auto_approve,
                        pty_id, created_at, updated_at
                 FROM sessions WHERE id = ?1",
                params![id],
                map_session,
            )
            .optional()
            .map_err(Into::into)
        })
        .await
    }

    pub async fn update_session_status(
        &self,
        id: String,
        status: SessionStatus,
        unread: Option<bool>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.run(move |conn| {
            if let Some(u) = unread {
                conn.execute(
                    "UPDATE sessions SET status = ?1, unread = ?2, updated_at = ?3 WHERE id = ?4",
                    params![status.as_str(), if u { 1 } else { 0 }, now, id],
                )?;
            } else {
                conn.execute(
                    "UPDATE sessions SET status = ?1, updated_at = ?2 WHERE id = ?3",
                    params![status.as_str(), now, id],
                )?;
            }
            Ok(())
        })
        .await
    }

    pub async fn update_session_pty(&self, id: String, pty_id: Option<String>) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.run(move |conn| {
            conn.execute(
                "UPDATE sessions SET pty_id = ?1, updated_at = ?2 WHERE id = ?3",
                params![pty_id, now, id],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn update_session_model(
        &self,
        id: String,
        provider: Option<String>,
        model: String,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.run(move |conn| {
            if let Some(p) = provider {
                conn.execute(
                    "UPDATE sessions SET provider = ?1, model = ?2, updated_at = ?3 WHERE id = ?4",
                    params![p, model, now, id],
                )?;
            } else {
                conn.execute(
                    "UPDATE sessions SET model = ?1, updated_at = ?2 WHERE id = ?3",
                    params![model, now, id],
                )?;
            }
            Ok(())
        })
        .await
    }

    pub async fn update_session_title(&self, id: String, title: String) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.run(move |conn| {
            conn.execute(
                "UPDATE sessions SET title = ?1, updated_at = ?2 WHERE id = ?3",
                params![title, now, id],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn update_session_auto_approve(
        &self,
        id: String,
        auto_approve: bool,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.run(move |conn| {
            conn.execute(
                "UPDATE sessions SET auto_approve = ?1, updated_at = ?2 WHERE id = ?3",
                params![if auto_approve { 1 } else { 0 }, now, id],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn mark_session_read(&self, id: String) -> Result<()> {
        self.run(move |conn| {
            conn.execute(
                "UPDATE sessions SET unread = 0 WHERE id = ?1",
                params![id],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn delete_session(&self, id: String) -> Result<()> {
        self.run(move |conn| {
            conn.execute("DELETE FROM sessions WHERE id = ?1", params![id])?;
            Ok(())
        })
        .await
    }

    // ---- Events ----

    pub async fn append_event(
        &self,
        session_id: String,
        payload: CanonicalEventKind,
    ) -> Result<CanonicalEvent> {
        let id = uuid::Uuid::new_v4().to_string();
        let created_at = Utc::now();
        let payload_json = serde_json::to_string(&payload)?;
        let ts = created_at.to_rfc3339();
        self.run(move |conn| {
            let next_seq: i64 = conn.query_row(
                "SELECT COALESCE(MAX(seq), 0) + 1 FROM events WHERE session_id = ?1",
                params![session_id],
                |r| r.get(0),
            )?;
            conn.execute(
                "INSERT INTO events (id, session_id, seq, payload_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, session_id, next_seq, payload_json, ts],
            )?;
            conn.execute(
                "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
                params![ts, session_id],
            )?;
            Ok(CanonicalEvent {
                id,
                session_id,
                seq: next_seq,
                payload,
                created_at,
            })
        })
        .await
    }

    pub async fn list_events(&self, session_id: String, limit: usize) -> Result<Vec<CanonicalEvent>> {
        self.run(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id, session_id, seq, payload_json, created_at
                 FROM events WHERE session_id = ?1 ORDER BY seq DESC LIMIT ?2",
            )?;
            let mut rows = stmt
                .query_map(params![session_id, limit as i64], event_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows.reverse();
            Ok(rows)
        })
        .await
    }

    pub async fn list_user_messages(&self, session_id: String) -> Result<Vec<CanonicalEvent>> {
        self.run(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id, session_id, seq, payload_json, created_at FROM events
                 WHERE session_id = ?1 AND json_extract(payload_json, '$.type') = 'user_message'
                 ORDER BY seq ASC",
            )?;
            let rows = stmt
                .query_map(params![session_id], event_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await
    }

    /// The latest messages between the user and the agent, without tool activity.
    pub async fn list_messages(
        &self,
        session_id: String,
        limit: usize,
    ) -> Result<Vec<CanonicalEvent>> {
        self.run(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id, session_id, seq, payload_json, created_at FROM events
                 WHERE session_id = ?1
                   AND json_extract(payload_json, '$.type') IN ('user_message', 'assistant_message')
                 ORDER BY seq DESC LIMIT ?2",
            )?;
            let mut rows = stmt
                .query_map(params![session_id, limit as i64], event_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows.reverse();
            Ok(rows)
        })
        .await
    }

    pub async fn update_event(&self, event: CanonicalEvent) -> Result<()> {
        let payload_json = serde_json::to_string(&event.payload)?;
        self.run(move |conn| {
            conn.execute(
                "UPDATE events SET payload_json = ?1 WHERE id = ?2",
                params![payload_json, event.id],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn list_events_since(
        &self,
        session_id: String,
        since_seq: i64,
        limit: usize,
    ) -> Result<Vec<CanonicalEvent>> {
        self.run(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id, session_id, seq, payload_json, created_at
                 FROM events WHERE session_id = ?1 AND seq > ?2 ORDER BY seq ASC LIMIT ?3",
            )?;
            let rows = stmt
                .query_map(params![session_id, since_seq, limit as i64], event_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await
    }

    // ---- Approvals ----

    pub async fn insert_approval(&self, a: ApprovalItem) -> Result<ApprovalItem> {
        let args_json = serde_json::to_string(&a.args)?;
        self.run(move |conn| {
            conn.execute(
                "INSERT INTO approvals (id, session_id, tool_name, summary, args_json, status, created_at, resolved_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    a.id,
                    a.session_id,
                    a.tool_name,
                    a.summary,
                    args_json,
                    a.status,
                    a.created_at.to_rfc3339(),
                    a.resolved_at.map(|d| d.to_rfc3339())
                ],
            )?;
            Ok(a)
        })
        .await
    }

    pub async fn list_approvals(&self, pending_only: bool) -> Result<Vec<ApprovalItem>> {
        self.run(move |conn| {
            let sql = if pending_only {
                "SELECT id, session_id, tool_name, summary, args_json, status, created_at, resolved_at
                 FROM approvals WHERE status = 'pending' ORDER BY created_at ASC"
            } else {
                "SELECT id, session_id, tool_name, summary, args_json, status, created_at, resolved_at
                 FROM approvals ORDER BY created_at DESC LIMIT 200"
            };
            let mut stmt = conn.prepare(sql)?;
            let rows = stmt.query_map([], |row| {
                let args_str: String = row.get(4)?;
                let resolved_str: Option<String> = row.get(7)?;
                Ok(ApprovalItem {
                    id: row.get(0)?,
                    session_id: row.get(1)?,
                    tool_name: row.get(2)?,
                    summary: row.get(3)?,
                    args: serde_json::from_str(&args_str).unwrap_or(serde_json::Value::Null),
                    status: row.get(5)?,
                    created_at: parse_dt(&row.get::<_, String>(6)?),
                    resolved_at: resolved_str.map(|s| parse_dt(&s)),
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        })
        .await
    }

    pub async fn resolve_approval(&self, id: String, approved: bool) -> Result<Option<ApprovalItem>> {
        let now = Utc::now();
        let status = if approved { "approved" } else { "rejected" }.to_string();
        self.run(move |conn| {
            conn.execute(
                "UPDATE approvals SET status = ?1, resolved_at = ?2 WHERE id = ?3",
                params![status, now.to_rfc3339(), id],
            )?;
            conn.query_row(
                "SELECT id, session_id, tool_name, summary, args_json, status, created_at, resolved_at
                 FROM approvals WHERE id = ?1",
                params![id],
                |row| {
                    let args_str: String = row.get(4)?;
                    let resolved_str: Option<String> = row.get(7)?;
                    Ok(ApprovalItem {
                        id: row.get(0)?,
                        session_id: row.get(1)?,
                        tool_name: row.get(2)?,
                        summary: row.get(3)?,
                        args: serde_json::from_str(&args_str).unwrap_or(serde_json::Value::Null),
                        status: row.get(5)?,
                        created_at: parse_dt(&row.get::<_, String>(6)?),
                        resolved_at: resolved_str.map(|s| parse_dt(&s)),
                    })
                },
            )
            .optional()
            .map_err(Into::into)
        })
        .await
    }

    // ---- Handoffs ----

    pub async fn insert_handoff(&self, h: HandoffPacket) -> Result<HandoffPacket> {
        let json = serde_json::to_string(&h)?;
        self.run(move |conn| {
            conn.execute(
                "INSERT INTO handoffs (id, source_session_id, target_session_id, packet_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    h.id,
                    h.source_session_id,
                    h.target_session_id,
                    json,
                    h.created_at.to_rfc3339()
                ],
            )?;
            Ok(h)
        })
        .await
    }

    pub async fn list_handoffs(&self, session_id: String) -> Result<Vec<HandoffPacket>> {
        self.run(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT packet_json FROM handoffs
                 WHERE source_session_id = ?1 OR target_session_id = ?1
                 ORDER BY created_at DESC",
            )?;
            let rows = stmt.query_map(params![session_id], |row| {
                let s: String = row.get(0)?;
                Ok(s)
            })?;
            let mut out = Vec::new();
            for r in rows {
                if let Ok(pkt) = serde_json::from_str::<HandoffPacket>(&r?) {
                    out.push(pkt);
                }
            }
            Ok(out)
        })
        .await
    }

    // ---- Inter-agent messages ----

    pub async fn insert_agent_message(&self, m: InterAgentMessage) -> Result<InterAgentMessage> {
        self.run(move |conn| {
            conn.execute(
                "INSERT INTO agent_messages (id, from_session_id, to_session_id, content, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    m.id,
                    m.from_session_id,
                    m.to_session_id,
                    m.content,
                    m.created_at.to_rfc3339()
                ],
            )?;
            Ok(m)
        })
        .await
    }

    // ---- Bridges ----

    pub async fn upsert_bridge(&self, b: BridgeConfig) -> Result<BridgeConfig> {
        self.run(move |conn| {
            conn.execute(
                "INSERT INTO bridges (id, name, kind, host, port, username, distro, remote_workdir, command, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(id) DO UPDATE SET
                   name=excluded.name, kind=excluded.kind, host=excluded.host, port=excluded.port,
                   username=excluded.username, distro=excluded.distro,
                   remote_workdir=excluded.remote_workdir, command=excluded.command",
                params![
                    b.id,
                    b.name,
                    b.kind.as_str(),
                    b.host,
                    b.port as i64,
                    b.username,
                    b.distro,
                    b.remote_workdir,
                    b.command,
                    b.created_at.to_rfc3339()
                ],
            )?;
            Ok(b)
        })
        .await
    }

    pub async fn list_bridges(&self) -> Result<Vec<BridgeConfig>> {
        self.run(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, name, kind, host, port, username, distro, remote_workdir, command, created_at
                 FROM bridges ORDER BY created_at ASC",
            )?;
            let rows = stmt.query_map([], map_bridge)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        })
        .await
    }

    pub async fn get_bridge(&self, id: String) -> Result<Option<BridgeConfig>> {
        self.run(move |conn| {
            conn.query_row(
                "SELECT id, name, kind, host, port, username, distro, remote_workdir, command, created_at
                 FROM bridges WHERE id = ?1",
                params![id],
                map_bridge,
            )
            .optional()
            .map_err(Into::into)
        })
        .await
    }

    pub async fn delete_bridge(&self, id: String) -> Result<()> {
        self.run(move |conn| {
            conn.execute("DELETE FROM bridges WHERE id = ?1", params![id])?;
            Ok(())
        })
        .await
    }

    // ---- Settings ----

    pub async fn set_setting(&self, key: String, value: String) -> Result<()> {
        self.run(move |conn| {
            conn.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                params![key, value],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn get_setting(&self, key: String) -> Result<Option<String>> {
        self.run(move |conn| {
            conn.query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
        })
        .await
    }
}

fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;

         CREATE TABLE IF NOT EXISTS projects (
             id TEXT PRIMARY KEY,
             name TEXT NOT NULL,
             root_path TEXT NOT NULL,
             is_git INTEGER NOT NULL DEFAULT 0,
             default_branch TEXT NOT NULL DEFAULT 'main',
             created_at TEXT NOT NULL
         );

         CREATE TABLE IF NOT EXISTS worktrees (
             id TEXT PRIMARY KEY,
             project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
             name TEXT NOT NULL,
             path TEXT NOT NULL,
             branch TEXT NOT NULL,
             is_main INTEGER NOT NULL DEFAULT 0,
             created_at TEXT NOT NULL
         );

         CREATE TABLE IF NOT EXISTS sessions (
             id TEXT PRIMARY KEY,
             project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
             worktree_id TEXT NOT NULL REFERENCES worktrees(id) ON DELETE CASCADE,
             parent_session_id TEXT,
             handoff_from_session_id TEXT,
             title TEXT NOT NULL,
             agent_kind TEXT NOT NULL,
             provider TEXT NOT NULL DEFAULT '',
             model TEXT NOT NULL DEFAULT '',
             command TEXT,
             status TEXT NOT NULL DEFAULT 'idle',
             unread INTEGER NOT NULL DEFAULT 0,
             auto_approve INTEGER NOT NULL DEFAULT 0,
             pty_id TEXT,
             created_at TEXT NOT NULL,
             updated_at TEXT NOT NULL
         );

         CREATE INDEX IF NOT EXISTS idx_sessions_project ON sessions(project_id);
         CREATE INDEX IF NOT EXISTS idx_sessions_parent ON sessions(parent_session_id);

         CREATE TABLE IF NOT EXISTS events (
             id TEXT PRIMARY KEY,
             session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
             seq INTEGER NOT NULL,
             payload_json TEXT NOT NULL,
             created_at TEXT NOT NULL
         );

         CREATE INDEX IF NOT EXISTS idx_events_session_seq ON events(session_id, seq);

         CREATE TABLE IF NOT EXISTS approvals (
             id TEXT PRIMARY KEY,
             session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
             tool_name TEXT NOT NULL,
             summary TEXT NOT NULL,
             args_json TEXT NOT NULL,
             status TEXT NOT NULL DEFAULT 'pending',
             created_at TEXT NOT NULL,
             resolved_at TEXT
         );

         CREATE TABLE IF NOT EXISTS handoffs (
             id TEXT PRIMARY KEY,
             source_session_id TEXT NOT NULL,
             target_session_id TEXT NOT NULL,
             packet_json TEXT NOT NULL,
             created_at TEXT NOT NULL
         );

         CREATE TABLE IF NOT EXISTS agent_messages (
             id TEXT PRIMARY KEY,
             from_session_id TEXT NOT NULL,
             to_session_id TEXT NOT NULL,
             content TEXT NOT NULL,
             created_at TEXT NOT NULL
         );

         CREATE TABLE IF NOT EXISTS bridges (
             id TEXT PRIMARY KEY,
             name TEXT NOT NULL,
             kind TEXT NOT NULL,
             host TEXT NOT NULL DEFAULT '127.0.0.1',
             port INTEGER NOT NULL DEFAULT 8022,
             username TEXT NOT NULL DEFAULT '',
             distro TEXT NOT NULL DEFAULT 'ubuntu',
             remote_workdir TEXT NOT NULL DEFAULT '~',
             command TEXT NOT NULL DEFAULT 'claude',
             created_at TEXT NOT NULL
         );

         CREATE TABLE IF NOT EXISTS settings (
             key TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );",
    )?;
    Ok(())
}

fn event_from_row(row: &rusqlite::Row) -> rusqlite::Result<CanonicalEvent> {
    let payload_str: String = row.get(3)?;
    let payload = serde_json::from_str(&payload_str).unwrap_or(CanonicalEventKind::SystemNotice {
        level: "error".into(),
        text: format!("corrupt event payload: {payload_str}"),
    });
    Ok(CanonicalEvent {
        id: row.get(0)?,
        session_id: row.get(1)?,
        seq: row.get(2)?,
        payload,
        created_at: parse_dt(&row.get::<_, String>(4)?),
    })
}

fn parse_dt(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

fn map_worktree(row: &rusqlite::Row<'_>) -> rusqlite::Result<Worktree> {
    Ok(Worktree {
        id: row.get(0)?,
        project_id: row.get(1)?,
        name: row.get(2)?,
        path: row.get(3)?,
        branch: row.get(4)?,
        is_main: row.get::<_, i64>(5)? != 0,
        created_at: parse_dt(&row.get::<_, String>(6)?),
    })
}

fn map_session(row: &rusqlite::Row<'_>) -> rusqlite::Result<Session> {
    Ok(Session {
        id: row.get(0)?,
        project_id: row.get(1)?,
        worktree_id: row.get(2)?,
        parent_session_id: row.get(3)?,
        handoff_from_session_id: row.get(4)?,
        title: row.get(5)?,
        agent_kind: AgentKind::parse(&row.get::<_, String>(6)?),
        provider: row.get(7)?,
        model: row.get(8)?,
        command: row.get(9)?,
        status: SessionStatus::parse(&row.get::<_, String>(10)?),
        unread: row.get::<_, i64>(11)? != 0,
        auto_approve: row.get::<_, i64>(12)? != 0,
        pty_id: row.get(13)?,
        created_at: parse_dt(&row.get::<_, String>(14)?),
        updated_at: parse_dt(&row.get::<_, String>(15)?),
    })
}

fn map_bridge(row: &rusqlite::Row<'_>) -> rusqlite::Result<BridgeConfig> {
    Ok(BridgeConfig {
        id: row.get(0)?,
        name: row.get(1)?,
        kind: BridgeKind::parse(&row.get::<_, String>(2)?),
        host: row.get(3)?,
        port: row.get::<_, i64>(4)? as u16,
        username: row.get(5)?,
        distro: row.get(6)?,
        remote_workdir: row.get(7)?,
        command: row.get(8)?,
        created_at: parse_dt(&row.get::<_, String>(9)?),
    })
}
