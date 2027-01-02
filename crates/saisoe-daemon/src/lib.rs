pub mod agy_diag;
pub mod api;
pub mod auth;
pub mod browser;
pub mod claude_terminal;
pub mod connectors;
pub mod github;
pub mod handoff;
pub mod mcp_skills;
pub mod model_scan;
pub mod nine_router;
pub mod nine_router_service;
pub mod offline;
pub mod nvidia_proxy;
pub mod orchestrator;
pub mod ota;
pub mod preview;
pub mod state;
pub mod team;

pub use api::build_router;
pub use auth::AuthState;
pub use state::{AppState, WsBroadcast};

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use saisoe_core::{git, AgentKind, DbHandle, Project, Session, SessionStatus, Worktree};
    use saisoe_pty::PtyManager;
    use serde_json::json;
    use std::process::Command;

    async fn eventually(what: &str, check: impl Fn() -> bool) {
        for _ in 0..100 {
            if check() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("timed out waiting for {what}");
    }

    #[tokio::test]
    async fn end_to_end_connected_sessions_handoff_board_and_auth() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        git::init_repo(&repo).unwrap();
        Command::new("git")
            .args(["config", "user.email", "test@saisoe.dev"])
            .current_dir(&repo)
            .status()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "Saisoe Test"])
            .current_dir(&repo)
            .status()
            .unwrap();
        std::fs::write(repo.join("README.md"), "# Demo\n").unwrap();
        git::stage_and_commit(&repo, "init", None).unwrap();

        let web_dir = tmp.path().join("web");
        std::fs::create_dir_all(&web_dir).unwrap();
        std::fs::write(web_dir.join("index.html"), "<html>Saisoe</html>").unwrap();

        let db = DbHandle::open_in_memory().unwrap();
        let auth =
            AuthState::load_or_generate(None, Some("a".repeat(64)), "127.0.0.1".into()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let daemon_url = format!("http://127.0.0.1:{port}");

        let state = AppState::new(
            db.clone(),
            PtyManager::new(),
            auth,
            tmp.path().join("data"),
            tmp.path().join("prefix"),
            web_dir,
            "id.volvasight.saisoecode".to_string(),
            daemon_url.clone(),
            None,
            3,
        );

        let proj = db
            .insert_project(Project {
                id: "proj-1".into(),
                name: "Demo".into(),
                root_path: repo.to_string_lossy().to_string(),
                is_git: true,
                default_branch: "main".into(),
                created_at: Utc::now(),
            })
            .await
            .unwrap();
        let wt = db
            .insert_worktree(Worktree {
                id: "wt-1".into(),
                project_id: proj.id.clone(),
                name: "main".into(),
                path: repo.to_string_lossy().to_string(),
                branch: "main".into(),
                is_main: true,
                created_at: Utc::now(),
            })
            .await
            .unwrap();
        let coord = db
            .insert_session(Session {
                id: "sess-coord".into(),
                project_id: proj.id.clone(),
                worktree_id: wt.id.clone(),
                parent_session_id: None,
                handoff_from_session_id: None,
                title: "Coordinator".into(),
                agent_kind: AgentKind::DirectLlm,
                provider: "mock".into(),
                model: "mock-v1".into(),
                command: None,
                status: SessionStatus::Idle,
                unread: false,
                auto_approve: true,
                pty_id: None,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            })
            .await
            .unwrap();

        let app = build_router(state.clone());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let http = reqwest::Client::new();
        let tok = "a".repeat(64);

        // 1. Unauthenticated /api/projects returns 401
        let unauth = http
            .get(format!("{daemon_url}/api/projects"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), 401);

        // 2. Authenticated /api/info returns 200
        let info = http
            .get(format!("{daemon_url}/api/info"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap();
        assert_eq!(info.status(), 200);

        // 3. Spawn worker in isolated Git worktree running mock LLM
        let worker_resp = http
            .post(format!(
                "{daemon_url}/api/sessions/{}/spawn-worker",
                coord.id
            ))
            .bearer_auth(&tok)
            .json(&json!({
                "title": "Auth Worker",
                "agent_kind": "direct_llm",
                "provider": "mock",
                "model": "mock-v1",
                "create_worktree": true,
                "task_prompt": "Implement auth skeleton"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(worker_resp.status(), 201);
        let worker: Session = worker_resp.json().await.unwrap();
        assert_eq!(worker.parent_session_id.as_deref(), Some("sess-coord"));

        // Wait for worker completion
        let waited = orchestrator::wait_for_sessions(&state, &[worker.id.clone()], 10)
            .await
            .unwrap();
        assert_eq!(waited.len(), 1);
        assert!(matches!(
            waited[0].status,
            SessionStatus::Done | SessionStatus::Idle
        ));

        // 4. Handoff worker -> another mock session
        let handoff_resp = http
            .post(format!("{daemon_url}/api/sessions/{}/handoff", worker.id))
            .bearer_auth(&tok)
            .json(&json!({
                "target_agent_kind": "direct_llm",
                "target_provider": "mock",
                "target_model": "mock-v1",
                "goal": "Review auth diff",
                "summary": "Skeleton implemented",
                "decisions": ["Use HS256"],
                "next_instructions": "Run checks",
                "include_diff": true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(handoff_resp.status(), 201);
        let handoff_json: serde_json::Value = handoff_resp.json().await.unwrap();
        assert_eq!(handoff_json["handoff"]["goal"], "Review auth diff");
        let summary = handoff_json["handoff"]["summary"].as_str().unwrap();
        assert!(summary.starts_with("Skeleton implemented"));
        assert!(summary.contains("**Original request:** Implement auth skeleton"));
        let target_id = handoff_json["target_session"]["id"]
            .as_str()
            .unwrap()
            .to_string();

        // A short instruction alone still carries the context of the source session
        let short: serde_json::Value = http
            .post(format!("{daemon_url}/api/sessions/{}/handoff", worker.id))
            .bearer_auth(&tok)
            .json(&json!({
                "target_agent_kind": "direct_llm",
                "target_provider": "mock",
                "target_model": "mock-v1",
                "next_instructions": "Lanjutkan"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(short["handoff"]["goal"], "Implement auth skeleton");
        assert_eq!(short["handoff"]["next_instructions"], "Lanjutkan");
        let short_target = short["target_session"]["id"].as_str().unwrap().to_string();
        let packet = db
            .list_events(short_target, 20)
            .await
            .unwrap()
            .into_iter()
            .find_map(|e| match e.payload {
                saisoe_core::CanonicalEventKind::UserMessage { text } => Some(text),
                _ => None,
            })
            .unwrap();
        assert!(packet.contains("**Original request:** Implement auth skeleton"));
        assert!(packet.contains(&format!("`session_id`: `{}`", worker.id)));
        assert!(
            packet.contains("Auth Worker"),
            "edited BOARD.md is included"
        );
        assert!(
            !packet.contains("# Project Plan"),
            "untouched PLAN.md is left out"
        );

        // An existing session can take the worker's context along with a message
        let send = |body: serde_json::Value| {
            http.post(format!("{daemon_url}/api/sessions/sess-coord/turns"))
                .bearer_auth(&tok)
                .json(&body)
                .send()
        };
        let unknown = send(json!({ "prompt": "Lanjutkan", "context_from": "nope" }))
            .await
            .unwrap();
        assert_eq!(unknown.status(), 400);
        let sent = send(json!({ "prompt": "Lanjutkan", "context_from": worker.id }))
            .await
            .unwrap();
        assert_eq!(sent.status(), 200);
        orchestrator::wait_for_sessions(&state, &["sess-coord".into()], 10)
            .await
            .unwrap();
        let events = db.list_events("sess-coord".into(), 50).await.unwrap();
        let shown: Vec<_> = events
            .iter()
            .filter_map(|e| match &e.payload {
                saisoe_core::CanonicalEventKind::UserMessage { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(shown, ["Lanjutkan"]);
        assert!(events.iter().any(|e| matches!(&e.payload,
            saisoe_core::CanonicalEventKind::SystemNotice { text, .. }
                if text.contains(&worker.title))));
        assert!(events.iter().any(|e| matches!(&e.payload,
            saisoe_core::CanonicalEventKind::AssistantMessage { text, .. }
                if text.contains("Context From Another Session"))));

        // 5. Verify shared board updated when spawning worker
        let board_resp = http
            .get(format!(
                "{daemon_url}/api/projects/{}/board/BOARD.md",
                proj.id
            ))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap();
        assert_eq!(board_resp.status(), 200);
        let board_json: serde_json::Value = board_resp.json().await.unwrap();
        assert!(board_json["content"]
            .as_str()
            .unwrap()
            .contains("Auth Worker"));

        // 6. Verify HandoffNotice recorded in target session
        let events = db.list_events(target_id, 20).await.unwrap();
        assert!(events.iter().any(|e| matches!(
            e.payload,
            saisoe_core::CanonicalEventKind::HandoffNotice { .. }
        )));

        // 7. Static HTML root served with 200
        let html = http.get(format!("{daemon_url}/")).send().await.unwrap();
        assert_eq!(html.status(), 200);
        assert!(html.text().await.unwrap().contains("Saisoe"));

        server.abort();
    }

    #[tokio::test]
    async fn agent_tokens_open_only_the_agent_tools() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        git::init_repo(&repo).unwrap();
        for (key, value) in [
            ("user.email", "test@saisoe.dev"),
            ("user.name", "Saisoe Test"),
        ] {
            Command::new("git")
                .args(["config", key, value])
                .current_dir(&repo)
                .status()
                .unwrap();
        }
        std::fs::write(repo.join("README.md"), "# Demo\n").unwrap();
        git::stage_and_commit(&repo, "init", None).unwrap();

        let db = DbHandle::open_in_memory().unwrap();
        let host = "a".repeat(64);
        let auth =
            AuthState::load_or_generate(None, Some(host.clone()), "127.0.0.1".into()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let state = AppState::new(
            db.clone(),
            PtyManager::new(),
            auth,
            tmp.path().join("data"),
            tmp.path().join("prefix"),
            tmp.path().join("web"),
            "id.volvasight.saisoecode".to_string(),
            url.clone(),
            None,
            3,
        );
        db.insert_project(Project {
            id: "proj".into(),
            name: "Demo".into(),
            root_path: repo.to_string_lossy().to_string(),
            is_git: true,
            default_branch: "main".into(),
            created_at: Utc::now(),
        })
        .await
        .unwrap();
        db.insert_worktree(Worktree {
            id: "wt".into(),
            project_id: "proj".into(),
            name: "main".into(),
            path: repo.to_string_lossy().to_string(),
            branch: "main".into(),
            is_main: true,
            created_at: Utc::now(),
        })
        .await
        .unwrap();
        for (id, auto_approve) in [("asks", false), ("auto", true)] {
            db.insert_session(Session {
                id: id.into(),
                project_id: "proj".into(),
                worktree_id: "wt".into(),
                parent_session_id: None,
                handoff_from_session_id: None,
                title: id.into(),
                agent_kind: AgentKind::DirectLlm,
                provider: "mock".into(),
                model: "mock-v1".into(),
                command: None,
                status: SessionStatus::Idle,
                unread: false,
                auto_approve,
                pty_id: None,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            })
            .await
            .unwrap();
        }

        let asks = state.auth.agent_token("asks");
        let auto = state.auth.agent_token("auto");
        assert_eq!(asks, state.auth.agent_token("asks"));
        assert_ne!(asks, auto);
        assert_ne!(asks, host);

        let env = state
            .child_env(Some("asks"), state::KNOWN_SECRET_KEYS, None)
            .await;
        assert!(env.iter().any(|(k, v)| k == "SAISOE_TOKEN" && *v == asks));
        assert!(env.iter().all(|(_, v)| !v.contains(&host)));

        let app = build_router(state.clone());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let http = reqwest::Client::new();
        let call = |method: &str, path: &str, token: &str, body: serde_json::Value| {
            let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
            let req = http
                .request(method, format!("{url}{path}"))
                .bearer_auth(token)
                .json(&body);
            async move { req.send().await.unwrap() }
        };

        for (method, path, body) in [
            ("GET", "/api/sessions?project_id=proj", json!({})),
            ("GET", "/api/sessions/auto", json!({})),
            ("GET", "/api/sessions/auto/events", json!({})),
            ("GET", "/api/projects/proj/board/PLAN.md", json!({})),
            (
                "PUT",
                "/api/projects/proj/board/PLAN.md",
                json!({ "content": "# Plan" }),
            ),
            ("GET", "/api/worktrees/wt/diff", json!({})),
        ] {
            let res = call(method, path, &asks, body).await;
            assert_eq!(res.status(), 200, "{method} {path}");
        }

        for (method, path) in [
            ("GET", "/api/projects"),
            ("GET", "/api/secrets"),
            ("POST", "/api/approvals/x/resolve"),
            ("POST", "/api/pty"),
            ("GET", "/ws/pty/x"),
            ("GET", "/ws/events"),
            ("POST", "/api/sessions/asks/config"),
            ("POST", "/api/sessions/asks/turns"),
            ("DELETE", "/api/sessions/auto"),
            ("DELETE", "/api/sessions/wait"),
            ("POST", "/api/sessions//config"),
        ] {
            let res = call(method, path, &asks, json!({})).await;
            assert_eq!(res.status(), 403, "{method} {path}");
        }
        for path in ["/api/projects", "/api/approvals"] {
            let by_query = http
                .get(format!("{url}{path}?token={asks}"))
                .send()
                .await
                .unwrap();
            assert_eq!(by_query.status(), 403, "{path}");
            assert_eq!(
                call("GET", path, &host, json!({})).await.status(),
                200,
                "{path}"
            );
        }

        // Naming another session as the parent does not borrow its approval setting.
        for (token, expected) in [(&asks, false), (&auto, true), (&host, true)] {
            let body = json!({ "title": "w", "task_prompt": "hi", "agent_kind": "direct_llm",
                "provider": "mock", "model": "mock-v1", "create_worktree": false,
                "auto_approve": true });
            let res = call("POST", "/api/sessions/auto/spawn-worker", token, body).await;
            assert_eq!(res.status(), 201);
            let worker: serde_json::Value = res.json().await.unwrap();
            assert_eq!(worker["auto_approve"], expected);
        }

        assert_eq!(
            call("DELETE", "/api/sessions/asks", &host, json!({}))
                .await
                .status(),
            200
        );
        assert_eq!(
            call("GET", "/api/sessions", &asks, json!({}))
                .await
                .status(),
            401
        );
    }

    #[tokio::test]
    async fn agy_diagnostics_report_and_host_only_log() {
        let tmp = tempfile::tempdir().unwrap();
        let host = "a".repeat(64);
        let auth =
            AuthState::load_or_generate(None, Some(host.clone()), "127.0.0.1".into()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let state = AppState::new(
            DbHandle::open_in_memory().unwrap(),
            PtyManager::new(),
            auth,
            tmp.path().join("data"),
            tmp.path().join("prefix"),
            tmp.path().join("web"),
            "id.volvasight.saisoecode".to_string(),
            url.clone(),
            None,
            3,
        );
        let agent = state.auth.agent_token("sess-agy");
        let app = build_router(state.clone());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let http = reqwest::Client::new();

        // Empty-token report: no credentials at all (that is the
        // failure being reported), loopback only, marked unverified.
        let res = http
            .post(format!("{url}/api/diagnostics/agy/saisoe-ctl"))
            .json(&json!({
                "token_present": false,
                "session_id_present": false,
                "daemon_url_present": true,
                "engine": "agy"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        let body: serde_json::Value = res.json().await.unwrap();
        assert_eq!(body["recorded"], json!(true));
        assert_eq!(body["verified"], json!(false));

        // Agent-token report: verified, and the agent token still
        // cannot read or clear the log.
        let res = http
            .post(format!("{url}/api/diagnostics/agy/saisoe-ctl"))
            .bearer_auth(&agent)
            .json(&json!({
                "token_present": true,
                "session_id_present": true,
                "daemon_url_present": true,
                "engine": "agy"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        let body: serde_json::Value = res.json().await.unwrap();
        assert_eq!(body["verified"], json!(true));
        for method in [reqwest::Method::GET, reqwest::Method::DELETE] {
            let res = http
                .request(method, format!("{url}/api/diagnostics/agy"))
                .bearer_auth(&agent)
                .send()
                .await
                .unwrap();
            assert_eq!(res.status(), 403);
        }
        // Unauthenticated read is refused too.
        let res = http
            .get(format!("{url}/api/diagnostics/agy"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 401);

        // Host reads both entries; no token value anywhere.
        let res = http
            .get(format!("{url}/api/diagnostics/agy"))
            .bearer_auth(&host)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        let snap: serde_json::Value = res.json().await.unwrap();
        let entries = snap["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries[0]["line"]
            .as_str()
            .unwrap()
            .contains("SAISOE_TOKEN=EMPTY(unverified report)"));
        assert!(entries[1]["line"]
            .as_str()
            .unwrap()
            .contains("SAISOE_TOKEN=present(verified)"));
        assert!(!snap.to_string().contains(&agent));
        assert!(!snap.to_string().contains(&host));

        // Host can clear.
        let res = http
            .delete(format!("{url}/api/diagnostics/agy"))
            .bearer_auth(&host)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        let snap: serde_json::Value = http
            .get(format!("{url}/api/diagnostics/agy"))
            .bearer_auth(&host)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(snap["entries"].as_array().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn engines_get_only_the_api_keys_they_can_use() {
        let tmp = tempfile::tempdir().unwrap();
        let state = AppState::new(
            DbHandle::open_in_memory().unwrap(),
            PtyManager::new(),
            AuthState::load_or_generate(None, Some("a".repeat(64)), "127.0.0.1".into()).unwrap(),
            tmp.path().join("data"),
            tmp.path().join("prefix"),
            tmp.path().join("web"),
            "id.volvasight.saisoecode".to_string(),
            "http://127.0.0.1:1".into(),
            None,
            3,
        );
        for key in state::KNOWN_SECRET_KEYS {
            state
                .secrets
                .write()
                .await
                .insert(key.to_string(), format!("value-of-{key}"));
        }
        // Keep the 9router preset inactive for the plain scoping checks below;
        // it is switched on explicitly further down.
        state.secrets.write().await.insert(
            "NINEROUTER_BASE_URL".into(),
            "http://127.0.0.1:20128/v1/models".into(),
        );
        let all = state::KNOWN_SECRET_KEYS.len();
        let keys_in = |env: Vec<(String, String)>| -> Vec<String> {
            env.into_iter()
                .filter(|(_, v)| v.starts_with("value-of-"))
                .map(|(k, _)| k)
                .collect()
        };

        // Connector env (default access on for every engine) rides along
        // in child_env but never in secrets_for_turn.
        let connector_env_keys = [
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "CLOUDFLARE_API_TOKEN",
            "CLOUDFLARE_ACCOUNT_ID",
        ];
        for (kind, expected) in [
            (
                AgentKind::ClaudeBridge,
                vec!["ANTHROPIC_API_KEY", "ANTHROPIC_BASE_URL"],
            ),
            (AgentKind::AgyCli, vec!["GEMINI_API_KEY"]),
            (
                AgentKind::CodexCli,
                vec!["OPENAI_API_KEY", "NINEROUTER_API_KEY"],
            ),
            (AgentKind::RemovedCli, vec![]),
        ] {
            let env = state
                .child_env(None, state::engine_secret_keys(&kind), Some(&kind))
                .await;
            let mut got = keys_in(env);
            got.sort();
            let mut want: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
            if kind != AgentKind::RemovedCli {
                want.extend(connector_env_keys.iter().map(|s| s.to_string()));
            }
            want.sort();
            assert_eq!(got, want, "{kind:?}");
            let mut want: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
            want.sort();
            let turn = state.secrets_for_turn(&kind).await;
            let mut turn_keys: Vec<String> = turn.keys().cloned().collect();
            turn_keys.sort();
            assert_eq!(turn_keys, want, "{kind:?}");
        }
        // Multi-provider engines get every provider key plus the 9router key,
        // but not the preset address/model (their configs already carry those)
        // and never the NVIDIA backup keys/model (daemon proxy only).
        let multi = state.secrets_for_turn(&AgentKind::OpenCodeAcp).await;
        assert_eq!(multi.len(), all - 19);
        assert!(!multi.contains_key("NVIDIA_API_KEYS"));
        // Offline routing/context settings are daemon-only too.
        assert!(!multi.contains_key(crate::offline::KEY_OFFLINE_CTX));
        let generic = state.secrets_for_turn(&AgentKind::GenericAcp).await;
        assert!(!generic.contains_key("NINEROUTER_API_KEY"));
        assert!(!generic.contains_key("NVIDIA_API_KEYS"));
        assert_eq!(generic.len(), all - 20);

        // The daemon needs the key to call the provider, but the agent's commands do not.
        // Direct API gets everything except the two connector tokens
        // and the two daemon-only AGY routing keys, plus the
        // daemon-injected per-install offline key (routing).
        let direct_turn = state.secrets_for_turn(&AgentKind::DirectLlm).await;
        assert_eq!(direct_turn.len(), all - 3);
        assert!(!direct_turn.contains_key(crate::nine_router::KEY_AGY_SOURCE));
        assert!(!direct_turn.contains_key(crate::nine_router::KEY_AGY_MODEL));
        let offline_key = direct_turn
            .get(crate::offline::KEY_OFFLINE_API_KEY)
            .expect("offline key injected for Direct API");
        assert!(offline_key.len() >= 32 && offline_key != "offline");
        // Engines/terminal never see it.
        assert!(!multi.contains_key(crate::offline::KEY_OFFLINE_API_KEY));
        let direct = state::engine_secret_keys(&AgentKind::DirectLlm);
        assert!(keys_in(
            state
                .child_env(None, direct, Some(&AgentKind::DirectLlm))
                .await
        )
        .is_empty());

        // The user's terminal sees everything except the NVIDIA backup keys.
        assert_eq!(state::terminal_secret_keys("").len(), all - 17);
        assert_eq!(state::terminal_secret_keys("bash -l").len(), all - 17);
        assert!(!state::terminal_secret_keys("").contains(&"NVIDIA_API_KEYS"));
        assert_eq!(
            state::terminal_secret_keys("claude"),
            ["ANTHROPIC_API_KEY", "ANTHROPIC_BASE_URL"]
        );
        assert_eq!(
            state::terminal_secret_keys("dsh --profile tui").len(),
            all - 17
        );
        assert!(state::terminal_secret_keys("opencode").contains(&"NINEROUTER_API_KEY"));
        assert!(state::terminal_secret_keys("kimi").contains(&"NINEROUTER_API_KEY"));

        // With an active 9router preset, derived env overrides provider keys
        // for covered engines and never reaches the others.
        {
            let mut guard = state.secrets.write().await;
            guard.insert("NINEROUTER_BASE_URL".into(), "127.0.0.1:20128/v1".into());
            guard.insert("NINEROUTER_API_KEY".into(), "nine-key".into());
            guard.insert("NINEROUTER_MODEL".into(), "my-combo".into());
        }
        let env = state
            .child_env(
                None,
                state::engine_secret_keys(&AgentKind::ClaudeBridge),
                Some(&AgentKind::ClaudeBridge),
            )
            .await;
        // NVIDIA keys+model are present in this fixture, so Claude is routed
        // through the daemon proxy instead of straight at 9router.
        assert!(env.contains(&(
            "ANTHROPIC_BASE_URL".into(),
            "http://127.0.0.1:1/proxy".into()
        )));
        let opencode_env = state
            .child_env(
                None,
                state::engine_secret_keys(&AgentKind::OpenCodeAcp),
                Some(&AgentKind::OpenCodeAcp),
            )
            .await;
        assert!(opencode_env.contains(&("NINEROUTER_API_KEY".into(), "nine-key".into())));
        assert!(!opencode_env.iter().any(|(k, _)| k == "NVIDIA_API_KEYS"));
        assert!(env.contains(&("ANTHROPIC_AUTH_TOKEN".into(), "nine-key".into())));
        assert!(env.contains(&("ANTHROPIC_API_KEY".into(), String::new())));
        assert!(env.contains(&("ANTHROPIC_MODEL".into(), "my-combo".into())));
        let env = state
            .child_env(
                None,
                state::engine_secret_keys(&AgentKind::CodexCli),
                Some(&AgentKind::CodexCli),
            )
            .await;
        assert!(env.contains(&("NINEROUTER_API_KEY".into(), "nine-key".into())));
        assert!(env.contains(&("OPENAI_API_KEY".into(), String::new())));
        let env = state
            .child_env(
                None,
                state::engine_secret_keys(&AgentKind::RemovedCli),
                Some(&AgentKind::RemovedCli),
            )
            .await;
        assert!(env
            .iter()
            .all(|(k, v)| k != "NINEROUTER_API_KEY" && v != "nine-key"));

        // AGY source built-in: AGY env clears the preset endpoint/key
        // (empty = remove at spawn) and its turn secrets carry no
        // Gemini key, while Claude keeps the preset. The saved
        // Gemini key itself is not deleted.
        state
            .secrets
            .write()
            .await
            .insert(crate::nine_router::KEY_AGY_SOURCE.into(), "builtin".into());
        let env = state
            .child_env(
                None,
                state::engine_secret_keys(&AgentKind::AgyCli),
                Some(&AgentKind::AgyCli),
            )
            .await;
        assert!(env.contains(&("GOOGLE_GEMINI_BASE_URL".into(), String::new())));
        assert!(env.contains(&("GEMINI_API_KEY".into(), String::new())));
        assert!(!env.iter().any(|(_, v)| v == "nine-key"));
        let turn = state.secrets_for_turn(&AgentKind::AgyCli).await;
        assert!(!turn.contains_key("GEMINI_API_KEY"));
        assert!(state.secrets.read().await.contains_key("GEMINI_API_KEY"));
        // Back to 9router with an AGY-specific model: AGY env points
        // at the daemon proxy with the preset key again.
        {
            let mut guard = state.secrets.write().await;
            guard.insert(
                crate::nine_router::KEY_AGY_SOURCE.into(),
                "nine_router".into(),
            );
            guard.insert(crate::nine_router::KEY_AGY_MODEL.into(), "AgyCombo".into());
        }
        let env = state
            .child_env(
                None,
                state::engine_secret_keys(&AgentKind::AgyCli),
                Some(&AgentKind::AgyCli),
            )
            .await;
        assert!(env.contains(&(
            "GOOGLE_GEMINI_BASE_URL".into(),
            "http://127.0.0.1:1/proxy".into()
        )));
        assert!(env.contains(&("GEMINI_API_KEY".into(), "nine-key".into())));
        // AGY routing keys never reach engine/terminal environments.
        assert!(!env
            .iter()
            .any(|(k, _)| k == crate::nine_router::KEY_AGY_SOURCE
                || k == crate::nine_router::KEY_AGY_MODEL));
    }

    #[tokio::test]
    async fn acp_options_probe_and_switch_via_rest_api() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let web_dir = tmp.path().join("web");
        std::fs::create_dir_all(&web_dir).unwrap();
        std::fs::write(web_dir.join("index.html"), "<html>Saisoe 0.2</html>").unwrap();

        let mock_py = tmp.path().join("mock_acp.py");
        std::fs::write(
            &mock_py,
            r#"
import sys, json
state = {"model": "opencode/free-alpha", "mode": "build"}
def opts():
    return [
        {"id": "model", "name": "Model", "category": "model", "currentValue": state["model"],
         "options": [{"name": "Free Promo", "options": [
             {"value": "opencode/free-alpha", "name": "Free Alpha"},
             {"value": "opencode/free-beta", "name": "Free Beta"}
         ]}]},
        {"id": "mode", "name": "Mode", "category": "mode", "currentValue": state["mode"],
         "options": [{"value": "build", "name": "Build"}, {"value": "plan", "name": "Plan"}]}
    ]
for line in sys.stdin:
    msg = json.loads(line)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentInfo":{"name":"opencode"}}}), flush=True)
    elif m == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"oc-1","configOptions":opts()}}), flush=True)
    elif m == "session/set_config_option":
        state[msg["params"]["configId"]] = msg["params"]["value"]
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"configOptions":opts()}}), flush=True)
"#,
        )
        .unwrap();

        let db = DbHandle::open_in_memory().unwrap();
        let tok = "b".repeat(64);
        let auth =
            AuthState::load_or_generate(None, Some(tok.clone()), "127.0.0.1".into()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let daemon_url = format!("http://127.0.0.1:{port}");
        let state = AppState::new(
            db.clone(),
            PtyManager::new(),
            auth,
            tmp.path().join("data"),
            tmp.path().join("prefix"),
            web_dir,
            "id.volvasight.saisoecode".to_string(),
            daemon_url.clone(),
            None,
            3,
        );

        let proj = db
            .insert_project(Project {
                id: "p-acp".into(),
                name: "ACP Demo".into(),
                root_path: repo.to_string_lossy().to_string(),
                is_git: false,
                default_branch: "main".into(),
                created_at: Utc::now(),
            })
            .await
            .unwrap();
        let wt = db
            .insert_worktree(Worktree {
                id: "w-acp".into(),
                project_id: proj.id.clone(),
                name: "main".into(),
                path: repo.to_string_lossy().to_string(),
                branch: "main".into(),
                is_main: true,
                created_at: Utc::now(),
            })
            .await
            .unwrap();
        let sess = db
            .insert_session(Session {
                id: "s-acp".into(),
                project_id: proj.id.clone(),
                worktree_id: wt.id.clone(),
                parent_session_id: None,
                handoff_from_session_id: None,
                title: "OpenCode ACP".into(),
                agent_kind: AgentKind::OpenCodeAcp,
                provider: "opencode".into(),
                model: String::new(),
                command: Some(format!("python3 {}", mock_py.display())),
                status: SessionStatus::Idle,
                unread: false,
                auto_approve: true,
                pty_id: None,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            })
            .await
            .unwrap();

        let app = build_router(state.clone());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let http = reqwest::Client::new();

        // 1. /api/info includes v0.2.0 fields
        let info: serde_json::Value = http
            .get(format!("{daemon_url}/api/info"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(info["version"], ota::CURRENT_APP_VERSION);
        assert!(info.get("default_project_base").is_some());
        assert!(info.get("sh_available").is_some());
        assert!(info.get("proot").is_none());
        assert!(info.get("claude_native").is_some());
        assert!(info.get("agy_native").is_some());
        assert!(info.get("codex_native").is_some());

        // 2. GET /api/sessions/:id/acp/options probes mock ACP server and persists default model
        let opts_resp = http
            .get(format!("{daemon_url}/api/sessions/{}/acp/options", sess.id))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap();
        assert_eq!(opts_resp.status(), 200);
        let opts_json: serde_json::Value = opts_resp.json().await.unwrap();
        assert_eq!(
            opts_json["config_options"][0]["current_value"],
            "opencode/free-alpha"
        );
        let after_probe = db.get_session(sess.id.clone()).await.unwrap().unwrap();
        assert_eq!(after_probe.model, "opencode/free-alpha");

        // 3. POST /api/sessions/:id/acp/option switches model and mode
        let set_resp = http
            .post(format!("{daemon_url}/api/sessions/{}/acp/option", sess.id))
            .bearer_auth(&tok)
            .json(&json!({ "config_id": "model", "value": "opencode/free-beta" }))
            .send()
            .await
            .unwrap();
        assert_eq!(set_resp.status(), 200);
        let set_json: serde_json::Value = set_resp.json().await.unwrap();
        assert_eq!(
            set_json["config_options"][0]["current_value"],
            "opencode/free-beta"
        );
        let after_switch = db.get_session(sess.id.clone()).await.unwrap().unwrap();
        assert_eq!(after_switch.model, "opencode/free-beta");

        // 4. POST /api/sessions/:id/model updates direct session model/provider
        let model_resp = http
            .post(format!("{daemon_url}/api/sessions/{}/model", sess.id))
            .bearer_auth(&tok)
            .json(&json!({ "provider": "anthropic", "model": "claude-sonnet-4" }))
            .send()
            .await
            .unwrap();
        assert_eq!(model_resp.status(), 200);
        let updated_sess: Session = model_resp.json().await.unwrap();
        assert_eq!(updated_sess.provider, "anthropic");
        assert_eq!(updated_sess.model, "claude-sonnet-4");

        state.acp.close_session(&sess.id).await;
        server.abort();
    }

    #[tokio::test]
    async fn session_runs_only_one_claude_process() {
        use std::os::unix::fs::PermissionsExt;

        fn pids(file: &std::path::Path) -> Vec<i32> {
            std::fs::read_to_string(file)
                .unwrap_or_default()
                .lines()
                .filter_map(|l| l.trim().parse().ok())
                .collect()
        }
        fn alive(pids: &[i32]) -> usize {
            pids.iter()
                .filter(|pid| unsafe { libc::kill(**pid, 0) } == 0)
                .count()
        }
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path().join("prefix");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        std::fs::create_dir_all(prefix.join("home")).unwrap();
        std::fs::create_dir_all(&repo).unwrap();

        let mock_claude = prefix.join("bin/claude");
        let script = r#"#!/bin/sh
if [ "$1" != "-p" ]; then
  echo $$ >> "$PREFIX/tui.pids"
  # The terminal starts one conversation, then moves to another as /clear does.
  dir="$HOME/.claude/projects/one"; mkdir -p "$dir"
  say() { echo "{\"type\":\"user\",\"entrypoint\":\"$3\",\"message\":{\"content\":\"$2\"}}" >> "$dir/$1.jsonl"; }
  start() { echo "{\"session_id\":\"$1\",\"transcript_path\":\"$dir/$1.jsonl\",\"source\":\"$2\"}" >> "$SAISOE_CLAUDE_STARTS"; }
  start claude-sid-1 resume
  say claude-sid-1 "typed in terminal" cli
  start claude-sid-2 clear
  say claude-sid-2 "typed after clear" cli
  exec sleep 30
fi
prompt="$(cat)"
echo '{"type":"system","subtype":"init","session_id":"claude-sid-1","model":"claude-opus-5-6"}'
echo $$ >> "$PREFIX/chat.pids"
[ "$prompt" = "quick" ] || exec sleep 30
while [ $# -gt 0 ]; do [ "$1" = "--resume" ] && echo "$2" > "$HOME/resumed"; shift; done
echo '{"type":"result","subtype":"success","session_id":"claude-sid-1","is_error":false}'
"#;
        std::fs::write(&mock_claude, script).unwrap();
        std::fs::set_permissions(&mock_claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        let home = prefix.join("home");
        let chat_pids = prefix.join("chat.pids");
        let tui_pids = prefix.join("tui.pids");

        let db = DbHandle::open_in_memory().unwrap();
        let auth =
            AuthState::load_or_generate(None, Some("d".repeat(64)), "127.0.0.1".into()).unwrap();
        let state = AppState::new(
            db.clone(),
            PtyManager::new(),
            auth,
            tmp.path().join("data"),
            prefix,
            tmp.path().join("web"),
            "id.volvasight.saisoecode".to_string(),
            "http://127.0.0.1:0".into(),
            None,
            3,
        );
        db.insert_project(Project {
            id: "p-one".into(),
            name: "One".into(),
            root_path: repo.to_string_lossy().to_string(),
            is_git: false,
            default_branch: "main".into(),
            created_at: Utc::now(),
        })
        .await
        .unwrap();
        db.insert_worktree(Worktree {
            id: "w-one".into(),
            project_id: "p-one".into(),
            name: "main".into(),
            path: repo.to_string_lossy().to_string(),
            branch: "main".into(),
            is_main: true,
            created_at: Utc::now(),
        })
        .await
        .unwrap();
        let sid = "s-one".to_string();
        db.insert_session(Session {
            id: sid.clone(),
            project_id: "p-one".into(),
            worktree_id: "w-one".into(),
            parent_session_id: None,
            handoff_from_session_id: None,
            title: "One".into(),
            agent_kind: AgentKind::ClaudeBridge,
            provider: "claude-bridge".into(),
            model: String::new(),
            command: Some("native_glibc".into()),
            status: SessionStatus::Idle,
            unread: false,
            auto_approve: false,
            pty_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        })
        .await
        .unwrap();

        // Each message replaces the running turn, including the third one.
        for n in 1..=3 {
            orchestrator::start_turn(state.clone(), sid.clone(), format!("slow {n}"), true)
                .await
                .unwrap();
            eventually("chat process", || pids(&chat_pids).len() == n).await;
            eventually("previous process to exit", || alive(&pids(&chat_pids)) == 1).await;
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            assert_eq!(alive(&pids(&chat_pids)), 1);
            assert_eq!(state.active_turn_count(), 1);
            let status = db.get_session(sid.clone()).await.unwrap().unwrap().status;
            assert_eq!(status, SessionStatus::Working, "after message {n}");
        }

        // The terminal cannot resume the conversation while chat is using it.
        let err = orchestrator::attach_session_tui(&state, &sid)
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), orchestrator::AGENT_BUSY_IN_CHAT);
        assert!(pids(&tui_pids).is_empty());

        // Once chat stops, the terminal may take over.
        assert!(state.cancel_session(&sid));
        eventually("chat to stop", || state.active_turn_count() == 0).await;
        assert_eq!(alive(&pids(&chat_pids)), 0);
        let transcripts = home.join(".claude/projects/one");
        std::fs::create_dir_all(&transcripts).unwrap();
        std::fs::write(
            transcripts.join("claude-sid-1.jsonl"),
            r#"{"type":"user","entrypoint":"cli","message":{"content":"already imported"}}
"#,
        )
        .unwrap();
        orchestrator::attach_session_tui(&state, &sid)
            .await
            .unwrap();
        eventually("terminal process", || alive(&pids(&tui_pids)) == 1).await;
        eventually("terminal messages", || {
            transcripts.join("claude-sid-2.jsonl").exists()
        })
        .await;

        // A new chat message closes the terminal before it resumes, and nothing restarts it.
        orchestrator::start_turn(state.clone(), sid.clone(), "quick".into(), true)
            .await
            .unwrap();
        eventually("chat to finish", || state.active_turn_count() == 0).await;
        assert_eq!(pids(&chat_pids).len(), 4);
        assert_eq!(pids(&tui_pids).len(), 1);
        assert_eq!(alive(&pids(&tui_pids)), 0);
        assert_eq!(state.pty.active_count(), 0);

        // What was typed in the terminal is part of the session, before the new message.
        let messages: Vec<String> = db
            .list_user_messages(sid.clone())
            .await
            .unwrap()
            .into_iter()
            .filter_map(|event| match event.payload {
                saisoe_core::CanonicalEventKind::UserMessage { text } => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(
            messages,
            [
                "slow 1",
                "slow 2",
                "slow 3",
                "typed in terminal",
                "typed after clear",
                "quick"
            ]
        );
        // Chat continued the conversation the terminal had moved to.
        assert_eq!(
            std::fs::read_to_string(home.join("resumed"))
                .unwrap()
                .trim(),
            "claude-sid-2"
        );
    }

    #[tokio::test]
    async fn native_claude_chat_stream_and_resume_api() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path().join("prefix");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        std::fs::create_dir_all(prefix.join("home/.claude")).unwrap();
        std::fs::create_dir_all(&repo).unwrap();

        let mock_claude = prefix.join("bin/claude");
        let script = r#"#!/bin/sh
prompt="$(cat)"
resume_val=""
prev=""
for a in "$@"; do
  if [ "$prev" = "--resume" ]; then resume_val="$a"; fi
  prev="$a"
done
echo '{"type":"system","subtype":"init","session_id":"claude-sid-77","model":"claude-opus-5-6"}'
echo '{"type":"stream_event","event":{"type":"message_start"}}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"Thinking trace."}}}'
printf '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Reply to %s (resume=%s)"}}}\n' "$prompt" "$resume_val"
echo '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"tu-1","name":"Read","input":{"file_path":"main.rs"}}]}}'
echo '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tu-1","is_error":false,"content":"fn main() {}"}]}}'
echo '{"type":"result","subtype":"success","session_id":"claude-sid-77","is_error":false}'
"#;
        std::fs::write(&mock_claude, script).unwrap();
        let mut perms = std::fs::metadata(&mock_claude).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&mock_claude, perms).unwrap();

        let web_dir = tmp.path().join("web");
        std::fs::create_dir_all(&web_dir).unwrap();
        std::fs::write(web_dir.join("index.html"), "<html>Saisoe 0.5</html>").unwrap();

        let db = DbHandle::open_in_memory().unwrap();
        let tok = "c".repeat(64);
        let auth =
            AuthState::load_or_generate(None, Some(tok.clone()), "127.0.0.1".into()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let daemon_url = format!("http://127.0.0.1:{port}");
        let state = AppState::new(
            db.clone(),
            PtyManager::new(),
            auth,
            tmp.path().join("data"),
            prefix,
            web_dir,
            "id.volvasight.saisoecode".to_string(),
            daemon_url.clone(),
            None,
            3,
        );

        let proj = db
            .insert_project(Project {
                id: "p-native".into(),
                name: "Native Demo".into(),
                root_path: repo.to_string_lossy().to_string(),
                is_git: false,
                default_branch: "main".into(),
                created_at: Utc::now(),
            })
            .await
            .unwrap();
        db.insert_worktree(Worktree {
            id: "w-native".into(),
            project_id: proj.id.clone(),
            name: "main".into(),
            path: repo.to_string_lossy().to_string(),
            branch: "main".into(),
            is_main: true,
            created_at: Utc::now(),
        })
        .await
        .unwrap();

        let app = build_router(state.clone());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let http = reqwest::Client::new();

        // 1. /api/info returns version 0.5.0, claude_native present, NO proot
        let info: serde_json::Value = http
            .get(format!("{daemon_url}/api/info"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(info["version"], ota::CURRENT_APP_VERSION);
        assert!(info.get("proot").is_none());
        assert!(info.get("claude_native").is_some());
        assert!(info.get("agy_native").is_some());
        assert!(info.get("codex_native").is_some());

        // 2. /api/claude-native/status returns 200
        let native_resp = http
            .get(format!("{daemon_url}/api/claude-native/status"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap();
        assert_eq!(native_resp.status(), 200);

        // 3. Create native Claude Code session and send two turns
        let sess_resp = http
            .post(format!("{daemon_url}/api/sessions"))
            .bearer_auth(&tok)
            .json(&json!({
                "project_id": proj.id,
                "title": "Claude Native Test",
                "agent_kind": "claude_bridge",
                "provider": "claude-bridge",
                "command": "native_glibc"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(sess_resp.status(), 201);
        let sess: Session = sess_resp.json().await.unwrap();
        assert!(sess.pty_id.is_none());

        let turn1 = http
            .post(format!("{daemon_url}/api/sessions/{}/turns", sess.id))
            .bearer_auth(&tok)
            .json(&json!({ "prompt": "Hello1" }))
            .send()
            .await
            .unwrap();
        assert_eq!(turn1.status(), 200);
        let waited1 = orchestrator::wait_for_sessions(&state, &[sess.id.clone()], 10)
            .await
            .unwrap();
        assert_eq!(waited1[0].status, SessionStatus::Done);

        let turn2 = http
            .post(format!("{daemon_url}/api/sessions/{}/turns", sess.id))
            .bearer_auth(&tok)
            .json(&json!({ "prompt": "Hello2" }))
            .send()
            .await
            .unwrap();
        assert_eq!(turn2.status(), 200);
        let waited2 = orchestrator::wait_for_sessions(&state, &[sess.id.clone()], 10)
            .await
            .unwrap();
        assert_eq!(waited2[0].status, SessionStatus::Done);

        let events = db.list_events(sess.id.clone(), 50).await.unwrap();
        let mut assistant_texts = Vec::new();
        let mut saw_thinking = false;
        let mut saw_tool_call = false;
        let mut saw_tool_result = false;
        for ev in events {
            match ev.payload {
                saisoe_core::CanonicalEventKind::AssistantMessage { text, .. } => {
                    assistant_texts.push(text)
                }
                saisoe_core::CanonicalEventKind::Thinking { .. } => saw_thinking = true,
                saisoe_core::CanonicalEventKind::ToolCall { .. } => saw_tool_call = true,
                saisoe_core::CanonicalEventKind::ToolResult { .. } => saw_tool_result = true,
                saisoe_core::CanonicalEventKind::SystemNotice { text, .. } => {
                    assert!(
                        !text.contains("Sent input to PTY"),
                        "unexpected PTY fallback: {text}"
                    );
                }
                _ => {}
            }
        }
        assert!(saw_thinking);
        assert!(saw_tool_call);
        assert!(saw_tool_result);
        assert!(
            assistant_texts
                .iter()
                .any(|t| t.contains("Reply to Hello1 (resume=)")),
            "turn 1 missing: {assistant_texts:?}"
        );
        assert!(
            assistant_texts
                .iter()
                .any(|t| t.contains("Reply to Hello2 (resume=claude-sid-77)")),
            "turn 2 did not resume: {assistant_texts:?}"
        );

        // 4. Update title and claude_mode via /config and read via /claude-config
        let cfg_resp = http
            .post(format!("{daemon_url}/api/sessions/{}/config", sess.id))
            .bearer_auth(&tok)
            .json(&json!({ "title": "Renamed Claude", "claude_mode": "plan" }))
            .send()
            .await
            .unwrap();
        assert_eq!(cfg_resp.status(), 200);
        let renamed: Session = cfg_resp.json().await.unwrap();
        assert_eq!(renamed.title, "Renamed Claude");

        let cc_json: serde_json::Value = http
            .get(format!(
                "{daemon_url}/api/sessions/{}/claude-config",
                sess.id
            ))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cc_json["permission_mode"], "plan");
        assert_eq!(cc_json["claude_session_id"], "claude-sid-77");

        // 5. POST /api/host/open-url accepts https URL and rejects non-http scheme
        let open_ok = http
            .post(format!("{daemon_url}/api/host/open-url"))
            .bearer_auth(&tok)
            .json(&json!({ "url": "https://claude.ai/login" }))
            .send()
            .await
            .unwrap();
        assert_eq!(open_ok.status(), 200);

        let open_bad = http
            .post(format!("{daemon_url}/api/host/open-url"))
            .bearer_auth(&tok)
            .json(&json!({ "url": "file:///etc/passwd" }))
            .send()
            .await
            .unwrap();
        assert_eq!(open_bad.status(), 400);

        server.abort();
    }

    #[tokio::test]
    async fn handoff_model_reset_and_attach_tui_resumes_opencode_session() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path().join("prefix");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        std::fs::create_dir_all(&repo).unwrap();

        // Mock opencode executable that echoes its CLI args and exits shortly after staying alive briefly
        let mock_oc = prefix.join("bin/opencode");
        std::fs::write(&mock_oc, "#!/bin/sh\necho \"OC_ARGS:$*\"\nsleep 1\n").unwrap();
        let mut perms = std::fs::metadata(&mock_oc).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&mock_oc, perms).unwrap();

        // Mock ACP server returning ses_abc123 and opencode/deepseek-v4
        let mock_acp = tmp.path().join("mock_acp_resume.py");
        std::fs::write(
            &mock_acp,
            r#"
import sys, json
for line in sys.stdin:
    msg = json.loads(line)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentInfo":{"name":"opencode"}}}), flush=True)
    elif m == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{
            "sessionId":"ses_abc123",
            "configOptions":[
                {"id":"model","name":"Model","category":"model","currentValue":"opencode/deepseek-v4",
                 "options":[{"value":"opencode/deepseek-v4","name":"DeepSeek V4"}]}
            ]
        }}), flush=True)
    elif m == "session/resume":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"configOptions":[]}}), flush=True)
    elif m == "session/prompt":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}), flush=True)
"#,
        )
        .unwrap();

        let web_dir = tmp.path().join("web");
        std::fs::create_dir_all(&web_dir).unwrap();
        std::fs::write(web_dir.join("index.html"), "<html>Saisoe 0.6</html>").unwrap();

        let db = DbHandle::open_in_memory().unwrap();
        let tok = "d".repeat(64);
        let auth =
            AuthState::load_or_generate(None, Some(tok.clone()), "127.0.0.1".into()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let daemon_url = format!("http://127.0.0.1:{port}");
        let state = AppState::new(
            db.clone(),
            PtyManager::new(),
            auth,
            tmp.path().join("data"),
            prefix,
            web_dir,
            "id.volvasight.saisoecode".to_string(),
            daemon_url.clone(),
            None,
            3,
        );

        let proj = db
            .insert_project(Project {
                id: "p-ho".into(),
                name: "HO Demo".into(),
                root_path: repo.to_string_lossy().to_string(),
                is_git: false,
                default_branch: "main".into(),
                created_at: Utc::now(),
            })
            .await
            .unwrap();
        let wt = db
            .insert_worktree(Worktree {
                id: "w-ho".into(),
                project_id: proj.id.clone(),
                name: "main".into(),
                path: repo.to_string_lossy().to_string(),
                branch: "main".into(),
                is_main: true,
                created_at: Utc::now(),
            })
            .await
            .unwrap();
        let src = db
            .insert_session(Session {
                id: "s-claude-src".into(),
                project_id: proj.id.clone(),
                worktree_id: wt.id.clone(),
                parent_session_id: None,
                handoff_from_session_id: None,
                title: "Claude Source".into(),
                agent_kind: AgentKind::ClaudeBridge,
                provider: "claude-bridge".into(),
                model: "claude-opus-5-6".into(),
                command: Some("native_glibc".into()),
                status: SessionStatus::Done,
                unread: false,
                auto_approve: true,
                pty_id: None,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            })
            .await
            .unwrap();

        let app = build_router(state.clone());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let http = reqwest::Client::new();

        // 1. Handoff Claude Code -> OpenCode ACP with empty target_model
        let ho_resp = http
            .post(format!("{daemon_url}/api/sessions/{}/handoff", src.id))
            .bearer_auth(&tok)
            .json(&json!({
                "target_agent_kind": "open_code_acp",
                "target_command": format!("python3 {}", mock_acp.display()),
                "goal": "Continue with OpenCode",
                "summary": "Claude done",
                "next_instructions": "Verify",
                "include_diff": false
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(ho_resp.status(), 201);
        let ho_json: serde_json::Value = ho_resp.json().await.unwrap();
        let target_model_initial = ho_json["target_session"]["model"].as_str().unwrap_or("");
        assert_eq!(
            target_model_initial, "",
            "handoff across engines must NOT inherit claude-opus-5-6"
        );
        let target_id = ho_json["target_session"]["id"]
            .as_str()
            .unwrap()
            .to_string();

        // 2. Probe ACP options -> persists opencode_sid and syncs target model
        let probe_resp = http
            .get(format!("{daemon_url}/api/sessions/{target_id}/acp/options"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap();
        assert_eq!(probe_resp.status(), 200);
        let saved_sid = db
            .get_setting(format!("opencode_sid:{target_id}"))
            .await
            .unwrap();
        assert_eq!(saved_sid.as_deref(), Some("ses_abc123"));
        let synced = db.get_session(target_id.clone()).await.unwrap().unwrap();
        assert_eq!(synced.model, "opencode/deepseek-v4");

        // The terminal is refused until the turn started by the handoff has finished.
        eventually("handoff turn to finish", || state.active_turn_count() == 0).await;

        // 3. First attach-tui spawns mock opencode with --session ses_abc123
        let attach1: serde_json::Value = http
            .post(format!("{daemon_url}/api/sessions/{target_id}/attach-tui"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(attach1["reused"], false, "{attach1}");
        let pty_id = attach1["id"].as_str().unwrap().to_string();

        // Second attach-tui reuses the live PTY
        let attach2: serde_json::Value = http
            .post(format!("{daemon_url}/api/sessions/{target_id}/attach-tui"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(attach2["reused"], true);
        assert_eq!(attach2["id"], pty_id);

        eventually("mock opencode to receive --session ses_abc123", || {
            let snap = state.pty.snapshot(&pty_id).unwrap();
            String::from_utf8_lossy(&snap).contains("OC_ARGS:--session ses_abc123")
        })
        .await;

        // Wait for mock opencode to exit, then verify attach-tui respawns instead of reusing dead PTY
        let mut exited = false;
        for _ in 0..20 {
            if state.pty.info(&pty_id).map(|i| !i.alive).unwrap_or(true) {
                exited = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(exited, "expected mock opencode PTY to exit within 2s");

        let attach3: serde_json::Value = http
            .post(format!("{daemon_url}/api/sessions/{target_id}/attach-tui"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(attach3["reused"], false);
        let pty_id_3 = attach3["id"].as_str().unwrap().to_string();
        assert_ne!(pty_id_3, pty_id);

        let _ = state.pty.kill(&pty_id_3);
        server.abort();
    }

    #[tokio::test]
    async fn agy_acp_and_codex_cli_chat_resume_and_attach_tui() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path().join("prefix");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        std::fs::create_dir_all(prefix.join("home/.codex")).unwrap();
        std::fs::create_dir_all(&repo).unwrap();

        // Mock agy: handles `agy acp` (JSON-RPC) and TUI args otherwise
        let mock_agy = prefix.join("bin/agy");
        std::fs::write(
            &mock_agy,
            r#"#!/usr/bin/env python3
import sys, json, time
if len(sys.argv) > 1 and sys.argv[1] == "acp":
    for line in sys.stdin:
        msg = json.loads(line)
        mid = msg.get("id")
        m = msg.get("method")
        if m == "initialize":
            print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentInfo":{"name":"antigravity"}}}), flush=True)
        elif m == "session/new":
            print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{
                "sessionId":"agy-conv-9",
                "configOptions":[
                    {"id":"model","name":"Model","category":"model","currentValue":"gemini-3-pro",
                     "options":[{"value":"gemini-3-pro","name":"Gemini 3 Pro"}]}
                ]
            }}), flush=True)
        elif m == "session/resume":
            print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"agy-conv-9","configOptions":[]}}), flush=True)
        elif m == "session/prompt":
            sid = msg["params"]["sessionId"]
            for update in [
                {"sessionUpdate":"tool_call","toolCallId":"c1","title":"shell","status":"pending","rawInput":{}},
                {"sessionUpdate":"tool_call_update","toolCallId":"c1","title":"ls -la","status":"in_progress","rawInput":{"command":"ls -la"}},
                {"sessionUpdate":"tool_call_update","toolCallId":"c1","status":"in_progress","rawInput":{"cwd":"/repo"}},
                {"sessionUpdate":"tool_call_update","toolCallId":"c1","status":"completed","content":[{"type":"content","content":{"type":"text","text":"x" * 5000}}]},
            ]:
                print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":sid,"update":update}}), flush=True)
            print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":sid,"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"AGY reply ok"}}}}), flush=True)
            print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}), flush=True)
else:
    print("AGY_ARGS:" + " ".join(sys.argv[1:]), flush=True)
    time.sleep(1.0)
"#,
        )
        .unwrap();
        let mut p1 = std::fs::metadata(&mock_agy).unwrap().permissions();
        p1.set_mode(0o755);
        std::fs::set_permissions(&mock_agy, p1).unwrap();

        // Mock codex: handles `codex exec ...` (JSONL) and TUI args otherwise
        let mock_codex = prefix.join("bin/codex");
        std::fs::write(
            &mock_codex,
            r#"#!/usr/bin/env python3
import sys, json, time
args = sys.argv[1:]
if args and args[0] == "exec":
    prompt = sys.stdin.read().strip()
    has_resume = "resume" in args
    tid = ""
    if has_resume:
        idx = args.index("resume")
        for a in args[idx+1:]:
            if not a.startswith("-") and a != "-":
                tid = a
                break
    print(json.dumps({"type":"thread.started","thread_id":"thr-codex-42"}), flush=True)
    print(json.dumps({"type":"turn.started"}), flush=True)
    print(json.dumps({"type":"item.completed","item":{"id":"m1","type":"agent_message","text":f"Codex reply to {prompt} (resume={tid})"}}), flush=True)
    print(json.dumps({"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":2}}), flush=True)
else:
    print("CODEX_ARGS:" + " ".join(args), flush=True)
    time.sleep(1.0)
"#,
        )
        .unwrap();
        let mut p2 = std::fs::metadata(&mock_codex).unwrap().permissions();
        p2.set_mode(0o755);
        std::fs::set_permissions(&mock_codex, p2).unwrap();

        let web_dir = tmp.path().join("web");
        std::fs::create_dir_all(&web_dir).unwrap();
        std::fs::write(web_dir.join("index.html"), "<html>Saisoe 0.7</html>").unwrap();

        let db = DbHandle::open_in_memory().unwrap();
        let tok = "e".repeat(64);
        let auth =
            AuthState::load_or_generate(None, Some(tok.clone()), "127.0.0.1".into()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let daemon_url = format!("http://127.0.0.1:{port}");
        let state = AppState::new(
            db.clone(),
            PtyManager::new(),
            auth,
            tmp.path().join("data"),
            prefix,
            web_dir,
            "id.volvasight.saisoecode".to_string(),
            daemon_url.clone(),
            None,
            3,
        );

        let proj = db
            .insert_project(Project {
                id: "p-v7".into(),
                name: "V7 Demo".into(),
                root_path: repo.to_string_lossy().to_string(),
                is_git: false,
                default_branch: "main".into(),
                created_at: Utc::now(),
            })
            .await
            .unwrap();
        db.insert_worktree(Worktree {
            id: "w-v7".into(),
            project_id: proj.id.clone(),
            name: "main".into(),
            path: repo.to_string_lossy().to_string(),
            branch: "main".into(),
            is_main: true,
            created_at: Utc::now(),
        })
        .await
        .unwrap();

        let app = build_router(state.clone());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let http = reqwest::Client::new();

        // 1. Status endpoints return 200
        let agy_st = http
            .get(format!("{daemon_url}/api/agy-native/status"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap();
        assert_eq!(agy_st.status(), 200);
        let codex_st = http
            .get(format!("{daemon_url}/api/codex-native/status"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap();
        assert_eq!(codex_st.status(), 200);

        // 2. AGY CLI session: probe options, turn, attach-tui
        let agy_sess: Session = http
            .post(format!("{daemon_url}/api/sessions"))
            .bearer_auth(&tok)
            .json(&json!({
                "project_id": proj.id,
                "title": "AGY Test",
                "agent_kind": "agy_cli",
                "provider": "agy",
                "command": "agy acp"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        let probe_resp = http
            .get(format!(
                "{daemon_url}/api/sessions/{}/acp/options",
                agy_sess.id
            ))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap();
        assert_eq!(probe_resp.status(), 200);
        assert_eq!(
            db.get_setting(format!("agy_sid:{}", agy_sess.id))
                .await
                .unwrap()
                .as_deref(),
            Some("agy-conv-9")
        );

        let agy_turn = http
            .post(format!("{daemon_url}/api/sessions/{}/turns", agy_sess.id))
            .bearer_auth(&tok)
            .json(&json!({ "prompt": "Ping AGY" }))
            .send()
            .await
            .unwrap();
        assert_eq!(agy_turn.status(), 200);
        let agy_waited = orchestrator::wait_for_sessions(&state, &[agy_sess.id.clone()], 10)
            .await
            .unwrap();
        assert_eq!(agy_waited[0].status, SessionStatus::Done);
        let agy_events = db.list_events(agy_sess.id.clone(), 20).await.unwrap();
        assert!(agy_events.iter().any(|e| match &e.payload {
            saisoe_core::CanonicalEventKind::AssistantMessage { text, .. } =>
                text.contains("AGY reply ok"),
            _ => false,
        }));
        // Updates to a tool call extend the recorded event instead of adding more
        let calls: Vec<_> = agy_events
            .iter()
            .filter_map(|e| match &e.payload {
                saisoe_core::CanonicalEventKind::ToolCall {
                    tool_name, args, ..
                } => Some((tool_name.as_str(), args)),
                _ => None,
            })
            .collect();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].0, "ls -la");
        assert_eq!(calls[0].1["command"], "ls -la");
        assert_eq!(calls[0].1["cwd"], "/repo");

        // Agents reading the session get shortened tool output, or only the messages
        let read = |messages_only, max| {
            orchestrator::read_session_for_agent(&state, &agy_sess.id, 20, messages_only, max)
        };
        let output_len = |events: &[saisoe_core::CanonicalEvent]| {
            events.iter().find_map(|e| match &e.payload {
                saisoe_core::CanonicalEventKind::ToolResult { output, .. } => Some(output.len()),
                _ => None,
            })
        };
        assert!(output_len(&agy_events).unwrap() >= 5000);
        assert!(output_len(&read(false, 2000).await.unwrap()).unwrap() < 2100);
        let messages = read(true, 2000).await.unwrap();
        assert_eq!(messages.len(), 2, "{messages:?}");

        let agy_attach: serde_json::Value = http
            .post(format!(
                "{daemon_url}/api/sessions/{}/attach-tui",
                agy_sess.id
            ))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let agy_pty_id = agy_attach["id"].as_str().unwrap().to_string();
        let mut agy_out = String::new();
        for _ in 0..20 {
            agy_out =
                String::from_utf8_lossy(&state.pty.snapshot(&agy_pty_id).unwrap()).to_string();
            if agy_out.contains("AGY_ARGS:") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(
            agy_out.contains("AGY_ARGS:--conversation agy-conv-9"),
            "expected AGY attach-tui args, got: {agy_out:?} (info={:?})",
            state.pty.info(&agy_pty_id)
        );
        let _ = state.pty.kill(&agy_pty_id);

        // 3. Codex CLI session: turn 1, turn 2 resume, config, attach-tui
        let codex_sess: Session = http
            .post(format!("{daemon_url}/api/sessions"))
            .bearer_auth(&tok)
            .json(&json!({
                "project_id": proj.id,
                "title": "Codex Test",
                "agent_kind": "codex_cli",
                "provider": "codex",
                "command": "codex"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        let c_turn1 = http
            .post(format!("{daemon_url}/api/sessions/{}/turns", codex_sess.id))
            .bearer_auth(&tok)
            .json(&json!({ "prompt": "One" }))
            .send()
            .await
            .unwrap();
        assert_eq!(c_turn1.status(), 200);
        let c_w1 = orchestrator::wait_for_sessions(&state, &[codex_sess.id.clone()], 10)
            .await
            .unwrap();
        assert_eq!(c_w1[0].status, SessionStatus::Done);

        let c_turn2 = http
            .post(format!("{daemon_url}/api/sessions/{}/turns", codex_sess.id))
            .bearer_auth(&tok)
            .json(&json!({ "prompt": "Two" }))
            .send()
            .await
            .unwrap();
        assert_eq!(c_turn2.status(), 200);
        let c_w2 = orchestrator::wait_for_sessions(&state, &[codex_sess.id.clone()], 10)
            .await
            .unwrap();
        assert_eq!(c_w2[0].status, SessionStatus::Done);

        let codex_events = db.list_events(codex_sess.id.clone(), 40).await.unwrap();
        let codex_texts: Vec<String> = codex_events
            .into_iter()
            .filter_map(|e| match e.payload {
                saisoe_core::CanonicalEventKind::AssistantMessage { text, .. } => Some(text),
                _ => None,
            })
            .collect();
        assert!(
            codex_texts
                .iter()
                .any(|t| t.contains("Codex reply to") && t.contains("One (resume=)")),
            "codex turn 1 missing: {codex_texts:?}"
        );
        assert!(
            codex_texts
                .iter()
                .any(|t| t.contains("Codex reply to Two (resume=thr-codex-42)")),
            "codex turn 2 did not resume: {codex_texts:?}"
        );

        let cfg_resp = http
            .post(format!(
                "{daemon_url}/api/sessions/{}/config",
                codex_sess.id
            ))
            .bearer_auth(&tok)
            .json(&json!({ "codex_sandbox": "workspace-write", "codex_effort": "high" }))
            .send()
            .await
            .unwrap();
        assert_eq!(cfg_resp.status(), 200);
        let cx_cfg: serde_json::Value = http
            .get(format!(
                "{daemon_url}/api/sessions/{}/codex-config",
                codex_sess.id
            ))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cx_cfg["sandbox_mode"], "workspace-write");
        assert_eq!(cx_cfg["reasoning_effort"], "high");
        assert_eq!(cx_cfg["codex_session_id"], "thr-codex-42");

        let codex_attach: serde_json::Value = http
            .post(format!(
                "{daemon_url}/api/sessions/{}/attach-tui",
                codex_sess.id
            ))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let codex_pty_id = codex_attach["id"].as_str().unwrap().to_string();
        let mut codex_out = String::new();
        for _ in 0..20 {
            codex_out =
                String::from_utf8_lossy(&state.pty.snapshot(&codex_pty_id).unwrap()).to_string();
            if codex_out.contains("CODEX_ARGS:") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(
            codex_out.contains("CODEX_ARGS:resume thr-codex-42"),
            "expected Codex attach-tui args, got: {codex_out:?} (info={:?})",
            state.pty.info(&codex_pty_id)
        );
        let _ = state.pty.kill(&codex_pty_id);

        server.abort();
    }

    #[tokio::test]
    async fn ota_check_web_hot_update_rollback_and_apk_download() {
        use axum::routing::get;
        use axum::{Json as AxJson, Router};
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use sha2::{Digest, Sha256};
        use tar::{Builder, Header};

        let tmp = tempfile::tempdir().unwrap();
        let web_dir = tmp.path().join("web");
        std::fs::create_dir_all(&web_dir).unwrap();
        std::fs::write(web_dir.join("index.html"), "<html>Saisoe v1.2.1</html>").unwrap();

        // Build valid web hot-OTA tar.gz bundle for v99.0.1
        let new_html = b"<html>Saisoe Web OTA v99.0.1</html>";
        let mut tar_gz = Vec::new();
        {
            let enc = GzEncoder::new(&mut tar_gz, Compression::default());
            let mut tb = Builder::new(enc);
            let mut hdr = Header::new_gnu();
            hdr.set_size(new_html.len() as u64);
            hdr.set_mode(0o644);
            hdr.set_cksum();
            tb.append_data(&mut hdr, "index.html", &new_html[..])
                .unwrap();
            tb.finish().unwrap();
        }
        let web_sha = hex::encode(Sha256::digest(&tar_gz));

        let fake_apk = b"PK\x03\x04fake-saisoe-apk-v99.0.2".to_vec();
        let apk_sha = hex::encode(Sha256::digest(&fake_apk));

        let mock_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_port = mock_listener.local_addr().unwrap().port();
        let mock_base = format!("http://127.0.0.1:{mock_port}");

        let manifest_good = json!({
            "schema_version": 1,
            "published_at": "2026-12-27T00:00:00Z",
            "notes": "Hot-OTA UI polish",
            "web": {
                "version": "99.0.1",
                "bundle_url": "saisoe-web-v99.0.1.tar.gz",
                "bundle_sha256": web_sha,
                "bundle_size": tar_gz.len(),
                "min_app_version": ota::CURRENT_APP_VERSION
            },
            "app": {
                "version": "99.0.2",
                "version_code": 15,
                "apk_url": format!("{mock_base}/SaIsoECode-v99.0.2-arm64.apk"),
                "apk_sha256": apk_sha,
                "apk_size": fake_apk.len()
            }
        });

        let manifest_bad_sha = json!({
            "schema_version": 1,
            "web": {
                "version": "99.0.9",
                "bundle_url": "saisoe-web-v99.0.1.tar.gz",
                "bundle_sha256": "0".repeat(64)
            }
        });

        let tar_gz_c = tar_gz.clone();
        let apk_c = fake_apk.clone();
        let mock_app = Router::new()
            .route(
                "/manifest.json",
                get(move || {
                    let m = manifest_good.clone();
                    async move { AxJson(m) }
                }),
            )
            .route(
                "/manifest-bad.json",
                get(move || {
                    let m = manifest_bad_sha.clone();
                    async move { AxJson(m) }
                }),
            )
            .route(
                "/saisoe-web-v99.0.1.tar.gz",
                get(move || {
                    let b = tar_gz_c.clone();
                    async move { b }
                }),
            )
            .route(
                "/SaIsoECode-v99.0.2-arm64.apk",
                get(move || {
                    let b = apk_c.clone();
                    async move { b }
                }),
            );
        let mock_srv = tokio::spawn(async move {
            let _ = axum::serve(mock_listener, mock_app).await;
        });

        let db = DbHandle::open_in_memory().unwrap();
        let tok = "e".repeat(64);
        let auth =
            AuthState::load_or_generate(None, Some(tok.clone()), "127.0.0.1".into()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let daemon_url = format!("http://127.0.0.1:{port}");
        let state = AppState::new(
            db,
            PtyManager::new(),
            auth,
            tmp.path().join("data"),
            tmp.path().join("prefix"),
            web_dir.clone(),
            "id.volvasight.saisoecode".to_string(),
            daemon_url.clone(),
            None,
            3,
        );
        let app = build_router(state.clone());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let http = reqwest::Client::new();

        // 0. Verify out-of-the-box default feed points to volvasight/saisoe-code
        let default_status: serde_json::Value = http
            .get(format!("{daemon_url}/api/ota/status"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(default_status["feed_url"], "volvasight/saisoe-code");
        assert_eq!(
            default_status["resolved_feed_url"],
            "https://github.com/volvasight/saisoe-code/releases/latest/download/manifest.json"
        );

        // 1. Configure feed URL
        let cfg: serde_json::Value = http
            .post(format!("{daemon_url}/api/ota/config"))
            .bearer_auth(&tok)
            .json(&json!({ "feed_url": format!("{mock_base}/manifest.json"), "auto_check": true }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cfg["auto_check"], true);
        assert_eq!(
            cfg["resolved_feed_url"],
            format!("{mock_base}/manifest.json")
        );

        // 2. Check updates
        let check: serde_json::Value = http
            .post(format!("{daemon_url}/api/ota/check"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(check["web_update_available"], true);
        assert_eq!(check["app_update_available"], true);

        // 3. Apply Web Hot-OTA and verify updated HTML + no-cache header
        let apply: serde_json::Value = http
            .post(format!("{daemon_url}/api/ota/apply-web"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(apply["ok"], true);
        assert_eq!(apply["web_version"], "99.0.1");
        let html_resp = http.get(format!("{daemon_url}/")).send().await.unwrap();
        assert_eq!(html_resp.status(), 200);
        let cc = html_resp
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            cc.contains("no-cache"),
            "expected no-cache header, got: {cc}"
        );
        assert!(html_resp
            .text()
            .await
            .unwrap()
            .contains("Saisoe Web OTA v99.0.1"));

        // 4. Verify backup rollback reverts to original HTML
        let rb: serde_json::Value = http
            .post(format!("{daemon_url}/api/ota/rollback-web"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(rb["ok"], true);
        let html_after_rb = http
            .get(format!("{daemon_url}/"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(html_after_rb.contains("Saisoe v1.2.1"));

        // 5. Re-check good manifest and download APK with verified SHA-256
        let _ = http
            .post(format!("{daemon_url}/api/ota/check"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap();
        let dl: serde_json::Value = http
            .post(format!("{daemon_url}/api/ota/download-apk"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(dl["file_name"], "SaIsoECode-v99.0.2-arm64.apk");
        assert_eq!(dl["sha256"], apk_sha);
        assert!(tmp
            .path()
            .join("data/updates/SaIsoECode-v99.0.2-arm64.apk")
            .is_file());

        // 6. Verify SHA-256 mismatch is rejected
        let _ = http
            .post(format!("{daemon_url}/api/ota/check"))
            .bearer_auth(&tok)
            .json(&json!({ "feed_url": format!("{mock_base}/manifest-bad.json") }))
            .send()
            .await
            .unwrap();
        let bad_resp = http
            .post(format!("{daemon_url}/api/ota/apply-web"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap();
        assert_eq!(bad_resp.status(), 502);

        server.abort();
        mock_srv.abort();
    }

    #[tokio::test]
    async fn engines_status_lists_5_engines_and_removed_sessions_are_graceful() {
        let tmp = tempfile::tempdir().unwrap();
        let proj_dir = tmp.path().join("proj");
        let web_dir = tmp.path().join("web");
        std::fs::create_dir_all(&proj_dir).unwrap();
        std::fs::create_dir_all(&web_dir).unwrap();
        std::fs::write(web_dir.join("index.html"), "<html></html>").unwrap();

        let db = DbHandle::open_in_memory().unwrap();
        let tok = "f".repeat(64);
        let auth =
            AuthState::load_or_generate(None, Some(tok.clone()), "127.0.0.1".into()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let daemon_url = format!("http://127.0.0.1:{port}");
        let state = AppState::new(
            db,
            PtyManager::new(),
            auth,
            tmp.path().join("data"),
            tmp.path().join("prefix"),
            web_dir,
            "id.volvasight.saisoecode".to_string(),
            daemon_url.clone(),
            None,
            3,
        );
        let app = build_router(state.clone());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let http = reqwest::Client::new();
        let engines: serde_json::Value = http
            .get(format!("{daemon_url}/api/engines/status"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let ids: Vec<&str> = engines
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["claude", "opencode", "agy", "codex"]);

        let info: serde_json::Value = http
            .get(format!("{daemon_url}/api/info"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(info["engines"].as_array().unwrap().len(), 4);

        // Installing a removed engine is rejected like an unknown one.
        for gone in [
            "kilo", "qwen", "kimi", "minimax", "deepseek", "openclaw", "muse", "zcode", "hermes",
        ] {
            let bad_install = http
                .post(format!("{daemon_url}/api/engines/{gone}/install"))
                .bearer_auth(&tok)
                .send()
                .await
                .unwrap();
            assert_eq!(bad_install.status(), 400, "{gone}");
        }

        let proj: serde_json::Value = http
            .post(format!("{daemon_url}/api/projects"))
            .bearer_auth(&tok)
            .json(&json!({ "name": "engtest", "root_path": proj_dir.to_string_lossy(), "init_git": false }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let pid = proj["project"]["id"].as_str().unwrap().to_string();
        let wid = state.db.list_worktrees(Some(pid.clone())).await.unwrap()[0]
            .id
            .clone();

        // Creating a session for a removed engine is rejected.
        let bad_session = http
            .post(format!("{daemon_url}/api/sessions"))
            .bearer_auth(&tok)
            .json(&json!({
                "project_id": pid,
                "title": "Old engine",
                "agent_kind": "kilo_cli",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_session.status(), 400);

        // A pre-v1.4.12 session (stored kind parses to the tombstone) stays
        // readable, but turns and TUI attach fail gracefully, no crash.
        let now = Utc::now();
        let old = Session {
            id: "old-removed-session".into(),
            project_id: pid.clone(),
            worktree_id: wid,
            parent_session_id: None,
            handoff_from_session_id: None,
            title: "Kilo lama".into(),
            agent_kind: AgentKind::parse("kilo_cli"),
            provider: "kilo".into(),
            model: String::new(),
            command: Some("kilo acp".into()),
            status: SessionStatus::Idle,
            unread: false,
            auto_approve: false,
            pty_id: None,
            created_at: now,
            updated_at: now,
        };
        state.db.insert_session(old).await.unwrap();
        let got: serde_json::Value = http
            .get(format!("{daemon_url}/api/sessions/old-removed-session"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(got["agent_kind"], "removed_cli");
        assert_eq!(got["title"], "Kilo lama");
        let turn = http
            .post(format!(
                "{daemon_url}/api/sessions/old-removed-session/turns"
            ))
            .bearer_auth(&tok)
            .json(&json!({ "prompt": "hello" }))
            .send()
            .await
            .unwrap();
        assert_eq!(turn.status(), 400);
        let tui = http
            .post(format!(
                "{daemon_url}/api/sessions/old-removed-session/attach-tui"
            ))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap();
        assert!(!tui.status().is_success());

        server.abort();
    }

    #[tokio::test]
    async fn wave1_since_seq_permission_profile_and_event_wait() {
        let dir = std::env::temp_dir().join(format!("saisoe-wave1-{}", uuid::Uuid::new_v4()));
        let prefix = dir.join("prefix");
        let data = dir.join("data");
        let web = dir.join("web");
        let proj_dir = dir.join("proj");
        std::fs::create_dir_all(&prefix).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&web).unwrap();
        std::fs::create_dir_all(&proj_dir).unwrap();
        std::fs::write(web.join("index.html"), "<html></html>").unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let daemon_url = format!("http://{addr}");
        let tok = "wave1-token-0123456789abcdef0123456789abcdef".to_string();
        let db = DbHandle::open(&data.join("saisoe.db")).unwrap();
        let auth =
            AuthState::load_or_generate(None, Some(tok.clone()), "127.0.0.1".into()).unwrap();
        let state = AppState::new(
            db,
            PtyManager::new(),
            auth,
            data,
            prefix,
            web,
            saisoe_box::DEFAULT_SAISOE_PKG.to_string(),
            daemon_url.clone(),
            None,
            3,
        );
        let state_srv = state.clone();
        let server = tokio::spawn(async move {
            axum::serve(listener, build_router(state_srv))
                .await
                .unwrap();
        });

        let http = reqwest::Client::new();

        // 1. Default permission_profile is "workspace"
        let s0: serde_json::Value = http
            .get(format!("{daemon_url}/api/settings"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(s0["permission_profile"], "workspace");

        let proj: serde_json::Value = http
            .post(format!("{daemon_url}/api/projects"))
            .bearer_auth(&tok)
            .json(&json!({
                "name": "Wave1Proj",
                "root_path": proj_dir.to_string_lossy(),
                "init_git": false
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let pid = proj["project"]["id"].as_str().unwrap().to_string();

        // Workspace profile -> codex workspace-write, claude acceptEdits, auto_approve false
        let cx_ws: serde_json::Value = http
            .post(format!("{daemon_url}/api/sessions"))
            .bearer_auth(&tok)
            .json(&json!({ "project_id": pid, "title": "CodexWS", "agent_kind": "codex_cli" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cx_ws["auto_approve"], false);
        let cx_ws_cfg: serde_json::Value = http
            .get(format!(
                "{daemon_url}/api/sessions/{}/codex-config",
                cx_ws["id"].as_str().unwrap()
            ))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cx_ws_cfg["sandbox_mode"], "workspace-write");

        let cl_ws: serde_json::Value = http
            .post(format!("{daemon_url}/api/sessions"))
            .bearer_auth(&tok)
            .json(&json!({ "project_id": pid, "title": "ClaudeWS", "agent_kind": "claude_bridge" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let cl_ws_cfg: serde_json::Value = http
            .get(format!(
                "{daemon_url}/api/sessions/{}/claude-config",
                cl_ws["id"].as_str().unwrap()
            ))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cl_ws_cfg["permission_mode"], "acceptEdits");

        // 2. Switch to "ask" -> read-only / default
        let s_ask: serde_json::Value = http
            .post(format!("{daemon_url}/api/settings"))
            .bearer_auth(&tok)
            .json(&json!({ "permission_profile": "ask" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(s_ask["permission_profile"], "ask");
        let cx_ask_cfg: serde_json::Value = http
            .get(format!(
                "{daemon_url}/api/sessions/{}/codex-config",
                cx_ws["id"].as_str().unwrap()
            ))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cx_ask_cfg["sandbox_mode"], "read-only");
        let cl_ask_cfg: serde_json::Value = http
            .get(format!(
                "{daemon_url}/api/sessions/{}/claude-config",
                cl_ws["id"].as_str().unwrap()
            ))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cl_ask_cfg["permission_mode"], "default");

        // 3. Switch to "full_auto" -> new session gets auto_approve=true, danger-full-access / bypassPermissions
        http.post(format!("{daemon_url}/api/settings"))
            .bearer_auth(&tok)
            .json(&json!({ "permission_profile": "full_auto" }))
            .send()
            .await
            .unwrap();
        let cx_full: serde_json::Value = http
            .post(format!("{daemon_url}/api/sessions"))
            .bearer_auth(&tok)
            .json(&json!({ "project_id": pid, "title": "CodexFull", "agent_kind": "codex_cli" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cx_full["auto_approve"], true);
        let cx_full_cfg: serde_json::Value = http
            .get(format!(
                "{daemon_url}/api/sessions/{}/codex-config",
                cx_full["id"].as_str().unwrap()
            ))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cx_full_cfg["sandbox_mode"], "danger-full-access");

        // 4. Incremental since_seq replay
        let sid = cx_ws["id"].as_str().unwrap().to_string();
        let ev1 = state
            .db
            .append_event(
                sid.clone(),
                saisoe_core::CanonicalEventKind::UserMessage {
                    text: "first".into(),
                },
            )
            .await
            .unwrap();
        let ev2 = state
            .db
            .append_event(
                sid.clone(),
                saisoe_core::CanonicalEventKind::UserMessage {
                    text: "second".into(),
                },
            )
            .await
            .unwrap();
        let replayed: serde_json::Value = http
            .get(format!(
                "{daemon_url}/api/sessions/{sid}/events?since_seq={}",
                ev1.seq
            ))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let arr = replayed.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["seq"], ev2.seq);

        // 5. Event-driven wait_for_sessions wakes promptly on SessionUpdated (< 500ms vs 2s fallback)
        orchestrator::set_session_status(&state, &sid, saisoe_core::SessionStatus::Working, None)
            .await
            .unwrap();
        let st_wake = state.clone();
        let sid_wake = sid.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            let _ = orchestrator::set_session_status(
                &st_wake,
                &sid_wake,
                saisoe_core::SessionStatus::Done,
                Some(true),
            )
            .await;
        });
        let started = std::time::Instant::now();
        let waited = orchestrator::wait_for_sessions(&state, &[sid], 10)
            .await
            .unwrap();
        let elapsed = started.elapsed();
        assert_eq!(waited[0].status, saisoe_core::SessionStatus::Done);
        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "expected prompt event-driven wakeup, took {elapsed:?}"
        );

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn wave2_git_attachments_and_preview_proxy() {
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path().join("prefix");
        let data = dir.path().join("data");
        let web = dir.path().join("web");
        let proj_dir = dir.path().join("repo");
        std::fs::create_dir_all(&prefix).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&web).unwrap();
        std::fs::write(web.join("index.html"), "<html></html>").unwrap();

        git::init_repo(&proj_dir).unwrap();
        Command::new("git")
            .args(["config", "user.email", "test@saisoe.dev"])
            .current_dir(&proj_dir)
            .status()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "Saisoe Test"])
            .current_dir(&proj_dir)
            .status()
            .unwrap();
        std::fs::write(proj_dir.join("README.md"), "# wave2\n").unwrap();
        git::stage_and_commit(&proj_dir, "init", None).unwrap();

        // Start mock local dev server for preview proxy test
        let preview_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let preview_port = preview_listener.local_addr().unwrap().port();
        let preview_app = axum::Router::new().route(
            "/",
            axum::routing::get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "text/html")],
                    "<html><head><link href=\"/app.css\"></head><body><h1>Hello Preview</h1></body></html>",
                )
            }),
        );
        let preview_srv = tokio::spawn(async move {
            let _ = axum::serve(preview_listener, preview_app).await;
        });

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let daemon_addr = listener.local_addr().unwrap();
        let daemon_port = daemon_addr.port();
        let daemon_url = format!("http://{daemon_addr}");
        let tok = "wave2-token-0123456789abcdef0123456789abcdef".to_string();
        let db = DbHandle::open(&data.join("saisoe.db")).unwrap();
        let auth =
            AuthState::load_or_generate(None, Some(tok.clone()), "127.0.0.1".into()).unwrap();
        let state = AppState::new(
            db,
            PtyManager::new(),
            auth,
            data,
            prefix,
            web,
            saisoe_box::DEFAULT_SAISOE_PKG.to_string(),
            daemon_url.clone(),
            None,
            3,
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, build_router(state)).await.unwrap();
        });

        let http = reqwest::Client::new();
        let proj: serde_json::Value = http
            .post(format!("{daemon_url}/api/projects"))
            .bearer_auth(&tok)
            .json(&json!({ "name": "W2", "root_path": proj_dir.to_string_lossy(), "init_git": false }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let wt_id = proj["worktree"]["id"].as_str().unwrap().to_string();

        // 1. Stage/unstage/discard + draft-commit + staged_only commit + checkout
        std::fs::write(proj_dir.join("feat.txt"), "feature\n").unwrap();
        std::fs::write(proj_dir.join("scratch.txt"), "junk\n").unwrap();
        let draft: serde_json::Value = http
            .post(format!("{daemon_url}/api/worktrees/{wt_id}/draft-commit"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(draft["message"].as_str().unwrap().contains("feat.txt"));

        assert_eq!(
            http.post(format!("{daemon_url}/api/worktrees/{wt_id}/stage"))
                .bearer_auth(&tok)
                .json(&json!({ "path": "feat.txt" }))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(
            http.post(format!("{daemon_url}/api/worktrees/{wt_id}/unstage"))
                .bearer_auth(&tok)
                .json(&json!({ "path": "feat.txt" }))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(
            http.post(format!("{daemon_url}/api/worktrees/{wt_id}/stage"))
                .bearer_auth(&tok)
                .json(&json!({ "path": "feat.txt" }))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(
            http.post(format!("{daemon_url}/api/worktrees/{wt_id}/commit"))
                .bearer_auth(&tok)
                .json(&json!({ "message": "feat: add feat.txt", "staged_only": true }))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert!(
            proj_dir.join("scratch.txt").exists(),
            "staged_only commit must leave scratch.txt untouched"
        );

        assert_eq!(
            http.post(format!("{daemon_url}/api/worktrees/{wt_id}/discard"))
                .bearer_auth(&tok)
                .json(&json!({ "path": "scratch.txt" }))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert!(!proj_dir.join("scratch.txt").exists());

        let co: serde_json::Value = http
            .post(format!("{daemon_url}/api/worktrees/{wt_id}/checkout"))
            .bearer_auth(&tok)
            .json(&json!({ "branch": "feat/w2-branch", "create": true }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(co["branch"], "feat/w2-branch");

        let branches: serde_json::Value = http
            .get(format!("{daemon_url}/api/worktrees/{wt_id}/branches"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(branches["current"], "feat/w2-branch");

        // 2. Attachments round-trip + reject invalid extension & traversal
        let bad_ext = http
            .post(format!("{daemon_url}/api/attachments"))
            .bearer_auth(&tok)
            .json(&json!({ "filename": "evil.sh", "mime_type": "text/plain", "data_base64": "ZWNobyBoaQ==" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_ext.status(), 400);

        let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
        let up: serde_json::Value = http
            .post(format!("{daemon_url}/api/attachments"))
            .bearer_auth(&tok)
            .json(&json!({ "filename": "shot.png", "mime_type": "image/png", "data_base64": png_b64 }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let file_name = up["file_name"].as_str().unwrap();
        let fetched = http
            .get(format!("{daemon_url}/api/attachments/{file_name}"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap();
        assert_eq!(fetched.status(), 200);
        assert_eq!(fetched.headers().get("content-type").unwrap(), "image/png");
        assert!(!fetched.bytes().await.unwrap().is_empty());

        // 3. Preview proxy rewrites HTML and blocks self-port
        let bad_port = http
            .get(format!("{daemon_url}/api/preview/proxy/{daemon_port}/"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap();
        assert_eq!(bad_port.status(), 400);

        let proxied = http
            .get(format!("{daemon_url}/api/preview/proxy/{preview_port}/"))
            .bearer_auth(&tok)
            .send()
            .await
            .unwrap();
        assert_eq!(proxied.status(), 200);
        let body = proxied.text().await.unwrap();
        assert!(body.contains(&format!(
            "<base href=\"/api/preview/proxy/{preview_port}/\">"
        )));
        assert!(body.contains("saisoe:design-mode"));

        server.abort();
        preview_srv.abort();
    }
}
