//! Multi-engine team: pick engines, write one brief, get one connected
//! session per engine, each in its own git worktree/branch, sharing a
//! handoff board doc (TEAM.md on the project context board) that states
//! the brief, who owns which area, and the rule not to edit another
//! engine's area. Connector tokens follow the per-engine toggles via
//! `child_env`. The parallel-worker cap is respected; >2 engines
//! returns a RAM warning. Stop team cancels every member session.

use crate::orchestrator::{append_and_emit, start_turn};
use crate::state::{AppState, WsBroadcast};
use anyhow::{anyhow, Result};
use chrono::Utc;
use saisoe_core::{board, git, AgentKind, CanonicalEventKind, Session, SessionStatus, Worktree};
use serde::{Deserialize, Serialize};
use std::path::Path;
use uuid::Uuid;

pub const TEAM_ENGINES: &[(&str, AgentKind, &str)] = &[
    ("claude", AgentKind::ClaudeBridge, "Claude Code"),
    ("codex", AgentKind::CodexCli, "Codex CLI"),
    ("agy", AgentKind::AgyCli, "AGY CLI"),
    ("opencode", AgentKind::OpenCodeAcp, "OpenCode"),
];

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TeamMemberRequest {
    pub engine: String,
    #[serde(default)]
    pub area: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CreateTeamRequest {
    pub project_id: String,
    #[serde(default)]
    pub title: String,
    pub brief: String,
    pub members: Vec<TeamMemberRequest>,
    #[serde(default)]
    pub auto_approve: Option<bool>,
    /// Create sessions/worktrees/board without starting engine turns
    /// (used by tests and when Kyra wants to review before go).
    #[serde(default)]
    pub start: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamMember {
    pub engine: String,
    pub label: String,
    pub area: String,
    pub session_id: String,
    pub worktree_id: String,
    pub branch: String,
    #[serde(default)]
    pub start_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Team {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub brief: String,
    pub members: Vec<TeamMember>,
    pub board_doc: String,
    #[serde(default)]
    pub warning: Option<String>,
    #[serde(default)]
    pub stopped: bool,
    pub created_at: String,
}

fn team_key(id: &str) -> String {
    format!("team:{id}")
}

async fn save_team(state: &AppState, team: &Team) -> Result<()> {
    state
        .db
        .set_setting(team_key(&team.id), serde_json::to_string(team)?)
        .await?;
    let mut ids: Vec<String> = state
        .db
        .get_setting("teams:index".into())
        .await?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if !ids.contains(&team.id) {
        ids.push(team.id.clone());
        state
            .db
            .set_setting("teams:index".into(), serde_json::to_string(&ids)?)
            .await?;
    }
    Ok(())
}

pub async fn get_team(state: &AppState, id: &str) -> Result<Option<Team>> {
    Ok(state
        .db
        .get_setting(team_key(id))
        .await?
        .and_then(|s| serde_json::from_str(&s).ok()))
}

pub async fn list_teams(state: &AppState, project_id: Option<&str>) -> Result<Vec<Team>> {
    let ids: Vec<String> = state
        .db
        .get_setting("teams:index".into())
        .await?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let mut teams = Vec::new();
    for id in ids {
        if let Some(team) = get_team(state, &id).await? {
            if project_id.is_none_or(|p| p == team.project_id) {
                teams.push(team);
            }
        }
    }
    teams.reverse();
    Ok(teams)
}

pub fn validate_members(
    members: &[TeamMemberRequest],
    max_workers: usize,
) -> Result<Vec<(&'static str, AgentKind, &'static str, String)>> {
    if members.is_empty() {
        return Err(anyhow!("pick at least one engine for the team"));
    }
    if members.len() > max_workers {
        return Err(anyhow!(
            "team of {} exceeds the parallel worker cap ({max_workers}). Raise Max Parallel Workers in Settings or pick fewer engines.",
            members.len()
        ));
    }
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for m in members {
        let Some((id, kind, label)) = TEAM_ENGINES.iter().find(|(id, _, _)| *id == m.engine) else {
            return Err(anyhow!(
                "unknown team engine `{}`; choose claude, codex, agy, or opencode",
                m.engine
            ));
        };
        if seen.contains(id) {
            return Err(anyhow!("engine {label} picked twice"));
        }
        seen.push(id);
        out.push((*id, kind.clone(), *label, m.area.trim().to_string()));
    }
    Ok(out)
}

pub fn team_board_text(team_title: &str, brief: &str, members: &[TeamMember]) -> String {
    let mut text = format!("## Team: {team_title}\n\n### Brief\n{brief}\n\n### Division of work\n");
    for m in members {
        text.push_str(&format!(
            "- **{}** — area: {} — session `{}` — branch `{}`\n",
            m.label,
            if m.area.is_empty() {
                "own worktree/branch"
            } else {
                &m.area
            },
            m.session_id,
            m.branch
        ));
    }
    text.push_str(
        "\n### Rules\n\
         - Work only in your own worktree/branch and your own area.\n\
         - Do NOT edit files in another engine's area; coordinate here on the board instead.\n\
         - Post progress, blockers and handoffs to this board (TEAM.md).\n\
         - Connector tokens follow your per-engine access toggles; if a token is absent, it was not granted to you — do not ask another engine for it.\n",
    );
    text
}

pub fn member_prompt(
    team_title: &str,
    brief: &str,
    me: &TeamMember,
    members: &[TeamMember],
    board_path: &str,
) -> String {
    let roster = members
        .iter()
        .map(|m| {
            format!(
                "- {}: {} (branch {})",
                m.label,
                if m.area.is_empty() {
                    "own worktree/branch"
                } else {
                    &m.area
                },
                m.branch
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "You are part of a multi-engine team \"{team_title}\" working in parallel on this project.\n\n\
         Brief:\n{brief}\n\n\
         Team division:\n{roster}\n\n\
         Your area: {}\n\
         Your worktree/branch: {}\n\
         Shared handoff board: {board_path} (TEAM.md on the context board) — read it first, post progress/blockers/handoffs there.\n\n\
         Rules: work only in your own worktree and area. Do NOT edit files in another engine's area. \
         Coordinate through the board. Connector tokens (GitHub/Cloudflare) follow your per-engine \
         access toggles; if a token env var is absent it was not granted to you.\n\n\
         Start by reading the board, then do your part of the brief.",
        if me.area.is_empty() {
            "your own worktree/branch"
        } else {
            &me.area
        },
        me.branch
    )
}

pub async fn create_team(state: &AppState, req: CreateTeamRequest) -> Result<Team> {
    if req.brief.trim().is_empty() {
        return Err(anyhow!("write the team brief first"));
    }
    let max_workers = *state.max_workers.read().await;
    let picked = validate_members(&req.members, max_workers)?;
    let project = state
        .db
        .get_project(req.project_id.clone())
        .await?
        .ok_or_else(|| anyhow!("project {} not found", req.project_id))?;
    let title = if req.title.trim().is_empty() {
        "Team".to_string()
    } else {
        req.title.trim().to_string()
    };
    let warning = if picked.len() > 2 {
        Some(format!(
            "{} engines in parallel can be heavy on RAM (phone). Consider 2 at a time if it slows down.",
            picked.len()
        ))
    } else {
        None
    };
    let auto_approve = req.auto_approve.unwrap_or(false);
    let team_id = Uuid::new_v4().to_string();
    let short = &team_id[..6];

    // Worktree + session per engine. First member is the parent so the
    // sidebar trees the team together.
    let mut members: Vec<TeamMember> = Vec::new();
    let mut parent_id: Option<String> = None;
    for (engine_id, kind, label, area) in &picked {
        let worktree = if project.is_git {
            let wt_name = format!("team-{short}-{engine_id}");
            let branch = format!("saisoe/{wt_name}");
            let wt_path = state
                .data_dir
                .join("worktrees")
                .join(&project.id)
                .join(&wt_name);
            git::create_worktree(Path::new(&project.root_path), &wt_path, &branch, None)?;
            let wt = Worktree {
                id: Uuid::new_v4().to_string(),
                project_id: project.id.clone(),
                name: wt_name,
                path: wt_path.to_string_lossy().to_string(),
                branch,
                is_main: false,
                created_at: Utc::now(),
            };
            state.db.insert_worktree(wt).await?
        } else {
            state
                .db
                .list_worktrees(Some(project.id.clone()))
                .await?
                .into_iter()
                .next()
                .ok_or_else(|| anyhow!("no worktree found for project"))?
        };
        let now = Utc::now();
        let session = Session {
            id: Uuid::new_v4().to_string(),
            project_id: project.id.clone(),
            worktree_id: worktree.id.clone(),
            parent_session_id: parent_id.clone(),
            handoff_from_session_id: None,
            title: format!("[Team] {label} — {title}"),
            agent_kind: kind.clone(),
            provider: kind.default_provider().to_string(),
            model: String::new(),
            command: kind.default_command().map(String::from),
            status: SessionStatus::Idle,
            unread: false,
            auto_approve,
            pty_id: None,
            created_at: now,
            updated_at: now,
        };
        let session = state.db.insert_session(session).await?;
        if parent_id.is_none() {
            parent_id = Some(session.id.clone());
        }
        state.emit(WsBroadcast::SessionUpdated {
            session: session.clone(),
        });
        members.push(TeamMember {
            engine: engine_id.to_string(),
            label: label.to_string(),
            area: area.clone(),
            session_id: session.id,
            worktree_id: worktree.id,
            branch: worktree.branch,
            start_error: None,
        });
    }

    // Shared handoff board.
    let board_text = team_board_text(&title, req.brief.trim(), &members);
    let mut warning = warning;
    if let Err(e) = board::append_board_entry(
        Path::new(&project.root_path),
        "TEAM.md",
        &format!("Team started: {title}"),
        &board_text,
    ) {
        let msg = format!("handoff board TEAM.md could not be written: {e:#}");
        warning = Some(match warning {
            Some(w) => format!("{w} {msg}"),
            None => msg,
        });
    }
    state.emit(WsBroadcast::BoardUpdated {
        project_id: project.id.clone(),
        doc: "TEAM.md".into(),
    });
    let board_path = board::board_dir(Path::new(&project.root_path))
        .join("TEAM.md")
        .to_string_lossy()
        .to_string();

    let mut team = Team {
        id: team_id,
        project_id: project.id.clone(),
        title: title.clone(),
        brief: req.brief.trim().to_string(),
        members,
        board_doc: "TEAM.md".into(),
        warning,
        stopped: false,
        created_at: Utc::now().to_rfc3339(),
    };
    save_team(state, &team).await?;

    if req.start.unwrap_or(true) {
        let members_snapshot = team.members.clone();
        for member in team.members.iter_mut() {
            let prompt = member_prompt(&title, &team.brief, member, &members_snapshot, &board_path);
            if let Err(e) = start_turn(state.clone(), member.session_id.clone(), prompt, true).await
            {
                member.start_error = Some(format!("{e:#}"));
                let _ = append_and_emit(
                    state,
                    &member.session_id,
                    CanonicalEventKind::SystemNotice {
                        level: "warn".into(),
                        text: format!("Team brief recorded; engine did not start: {e:#}"),
                    },
                )
                .await;
            }
        }
        save_team(state, &team).await?;
    }
    Ok(team)
}

/// Cancel every member session (running turn + agent TUIs). Sessions
/// and worktrees stay for review; only the work stops.
pub async fn stop_team(state: &AppState, id: &str) -> Result<Team> {
    let mut team = get_team(state, id)
        .await?
        .ok_or_else(|| anyhow!("team {id} not found"))?;
    for member in &team.members {
        state.cancel_session(&member.session_id);
        state.close_agent_tuis(&member.session_id);
        state.acp.close_session(&member.session_id).await;
        let _ = append_and_emit(
            state,
            &member.session_id,
            CanonicalEventKind::SystemNotice {
                level: "info".into(),
                text: "Team stopped by user.".into(),
            },
        )
        .await;
    }
    team.stopped = true;
    save_team(state, &team).await?;
    Ok(team)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(engines: &[&str]) -> Vec<TeamMemberRequest> {
        engines
            .iter()
            .map(|e| TeamMemberRequest {
                engine: e.to_string(),
                area: String::new(),
            })
            .collect()
    }

    #[test]
    fn validate_members_cap_dupes_unknown() {
        assert!(validate_members(&req(&["claude", "codex"]), 4).is_ok());
        assert!(validate_members(&req(&["claude", "codex", "agy"]), 2)
            .unwrap_err()
            .to_string()
            .contains("cap"));
        assert!(validate_members(&req(&["claude", "claude"]), 4).is_err());
        assert!(validate_members(&req(&["opencode"]), 4).is_ok());
        assert!(validate_members(&req(&["hermes"]), 4).is_err());
        assert!(validate_members(&req(&["muse"]), 4).is_err());
        assert!(validate_members(&[], 4).is_err());
    }

    #[test]
    fn board_and_prompt_state_division_and_rules() {
        let members = vec![
            TeamMember {
                engine: "claude".into(),
                label: "Claude Code".into(),
                area: "backend/".into(),
                session_id: "s1".into(),
                worktree_id: "w1".into(),
                branch: "saisoe/team-x-claude".into(),
                start_error: None,
            },
            TeamMember {
                engine: "codex".into(),
                label: "Codex CLI".into(),
                area: "frontend/".into(),
                session_id: "s2".into(),
                worktree_id: "w2".into(),
                branch: "saisoe/team-x-codex".into(),
                start_error: None,
            },
        ];
        let board = team_board_text("Fitur X", "Bangun fitur X", &members);
        assert!(board.contains("Bangun fitur X"));
        assert!(board.contains("backend/") && board.contains("frontend/"));
        assert!(board.contains("Do NOT edit"));
        let prompt = member_prompt(
            "Fitur X",
            "Bangun fitur X",
            &members[0],
            &members,
            "/p/TEAM.md",
        );
        assert!(prompt.contains("Your area: backend/"));
        assert!(prompt.contains("Codex CLI: frontend/"));
        assert!(prompt.contains("Do NOT edit"));
    }
}
