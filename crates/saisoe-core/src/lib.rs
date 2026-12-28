pub mod board;
pub mod db;
pub mod git;
pub mod models;
pub mod nine_router;

pub use db::DbHandle;
pub use models::*;

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use std::process::Command;

    #[tokio::test]
    async fn db_lineage_handoff_and_approval_flow() {
        let db = DbHandle::open_in_memory().unwrap();
        let proj = db
            .insert_project(Project {
                id: "p1".into(),
                name: "Demo".into(),
                root_path: "/tmp/demo".into(),
                is_git: true,
                default_branch: "main".into(),
                created_at: Utc::now(),
            })
            .await
            .unwrap();

        let wt = db
            .insert_worktree(Worktree {
                id: "w1".into(),
                project_id: proj.id.clone(),
                name: "main".into(),
                path: "/tmp/demo".into(),
                branch: "main".into(),
                is_main: true,
                created_at: Utc::now(),
            })
            .await
            .unwrap();

        let parent = db
            .insert_session(Session {
                id: "s1".into(),
                project_id: proj.id.clone(),
                worktree_id: wt.id.clone(),
                parent_session_id: None,
                handoff_from_session_id: None,
                title: "Coordinator".into(),
                agent_kind: AgentKind::DirectLlm,
                provider: "anthropic".into(),
                model: "claude".into(),
                command: None,
                status: SessionStatus::Working,
                unread: false,
                auto_approve: false,
                pty_id: None,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            })
            .await
            .unwrap();

        let child = db
            .insert_session(Session {
                id: "s2".into(),
                project_id: proj.id.clone(),
                worktree_id: wt.id.clone(),
                parent_session_id: Some(parent.id.clone()),
                handoff_from_session_id: Some(parent.id.clone()),
                title: "Worker".into(),
                agent_kind: AgentKind::OpenCodeAcp,
                provider: "opencode".into(),
                model: "default".into(),
                command: None,
                status: SessionStatus::Idle,
                unread: true,
                auto_approve: false,
                pty_id: None,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            })
            .await
            .unwrap();

        let ev1 = db
            .append_event(
                parent.id.clone(),
                CanonicalEventKind::UserMessage {
                    text: "Plan auth".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(ev1.seq, 1);

        let pkt = HandoffPacket {
            id: "h1".into(),
            source_session_id: parent.id.clone(),
            target_session_id: child.id.clone(),
            source_agent: "direct_llm".into(),
            target_agent: "open_code_acp".into(),
            goal: "Implement auth".into(),
            summary: "JWT chosen".into(),
            decisions: vec!["Use HS256".into()],
            touched_files: vec!["src/auth.rs".into()],
            git_diff_excerpt: String::new(),
            next_instructions: "Write middleware".into(),
            created_at: Utc::now(),
        };
        db.insert_handoff(pkt).await.unwrap();
        let listed = db.list_handoffs(child.id.clone()).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].goal, "Implement auth");

        let ap = db
            .insert_approval(ApprovalItem {
                id: "a1".into(),
                session_id: child.id.clone(),
                tool_name: "run_shell".into(),
                summary: "cargo test".into(),
                args: serde_json::json!({"command": "cargo test"}),
                status: "pending".into(),
                created_at: Utc::now(),
                resolved_at: None,
            })
            .await
            .unwrap();
        assert_eq!(db.list_approvals(true).await.unwrap().len(), 1);
        let resolved = db.resolve_approval(ap.id, true).await.unwrap().unwrap();
        assert_eq!(resolved.status, "approved");
        assert!(db.list_approvals(true).await.unwrap().is_empty());
    }

    #[test]
    fn git_worktree_diff_commit_merge_lifecycle() {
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
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        git::stage_and_commit(&repo, "init", None).unwrap();
        assert!(git::is_git_repo(&repo));

        let wt_dir = tmp.path().join("wt-feat");
        git::create_worktree(&repo, &wt_dir, "feat/test", None).unwrap();
        std::fs::write(wt_dir.join("README.md"), "hello world\n").unwrap();
        let diff = git::unified_diff(&wt_dir, None).unwrap();
        assert!(diff.contains("+hello world"));

        let status = git::status_files(&wt_dir).unwrap();
        assert_eq!(status.len(), 1);
        assert_eq!(status[0].path, "README.md");

        Command::new("git")
            .args(["config", "user.email", "test@saisoe.dev"])
            .current_dir(&wt_dir)
            .status()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "Saisoe Test"])
            .current_dir(&wt_dir)
            .status()
            .unwrap();
        git::stage_and_commit(&wt_dir, "update readme", None).unwrap();
        git::merge_branch(&repo, "feat/test").unwrap();
        let merged = std::fs::read_to_string(repo.join("README.md")).unwrap();
        assert_eq!(merged, "hello world\n");

        git::remove_worktree(&repo, &wt_dir, false).unwrap();
        assert!(!wt_dir.exists());
    }

    #[test]
    fn git_stage_unstage_discard_and_branch_checkout() {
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
        std::fs::write(repo.join("a.txt"), "base-a\n").unwrap();
        std::fs::write(repo.join("b.txt"), "base-b\n").unwrap();
        git::stage_and_commit(&repo, "init", None).unwrap();

        // Modify tracked a.txt & b.txt, create untracked c.txt
        std::fs::write(repo.join("a.txt"), "mod-a\n").unwrap();
        std::fs::write(repo.join("b.txt"), "mod-b\n").unwrap();
        std::fs::write(repo.join("c.txt"), "new-c\n").unwrap();

        git::stage_file(&repo, "a.txt").unwrap();
        let st = git::status_files(&repo).unwrap();
        assert!(st.iter().any(|f| f.path == "a.txt" && f.staged));
        assert!(st.iter().any(|f| f.path == "b.txt" && !f.staged));

        // Unstage a.txt
        git::unstage_file(&repo, "a.txt").unwrap();
        let st2 = git::status_files(&repo).unwrap();
        assert!(st2.iter().any(|f| f.path == "a.txt" && !f.staged));

        // Discard tracked b.txt and untracked c.txt
        git::discard_file(&repo, "b.txt").unwrap();
        git::discard_file(&repo, "c.txt").unwrap();
        assert_eq!(std::fs::read_to_string(repo.join("b.txt")).unwrap(), "base-b\n");
        assert!(!repo.join("c.txt").exists());

        // Stage a.txt and commit staged_only
        git::stage_file(&repo, "a.txt").unwrap();
        std::fs::write(repo.join("d.txt"), "untracked-d\n").unwrap();
        git::commit_changes(&repo, "feat: update a", None, true).unwrap();
        let st3 = git::status_files(&repo).unwrap();
        assert_eq!(st3.len(), 1);
        assert_eq!(st3[0].path, "d.txt");
        git::discard_file(&repo, "d.txt").unwrap();

        // Branch validation & checkout
        assert!(git::validate_branch_name("../bad").is_err());
        assert!(git::validate_branch_name("-flag").is_err());
        git::checkout_branch(&repo, "feat/wave2", true).unwrap();
        assert_eq!(git::current_branch(&repo).unwrap(), "feat/wave2");
        git::checkout_branch(&repo, "main", false).unwrap();
        assert_eq!(git::current_branch(&repo).unwrap(), "main");
    }

    #[test]
    fn board_read_write_and_traversal_guard() {
        let tmp = tempfile::tempdir().unwrap();
        let docs = board::list_board_docs(tmp.path()).unwrap();
        assert_eq!(docs.len(), 3);

        let updated = board::append_board_entry(tmp.path(), "BOARD.md", "Planner", "Start API task")
            .unwrap();
        assert!(updated.content.contains("Start API task"));

        assert!(board::read_board_doc(tmp.path(), "../secret.md").is_err());
        assert!(board::write_board_doc(tmp.path(), "evil.sh", "rm -rf /").is_err());
    }

    #[test]
    fn agent_kind_round_trip_and_helpers() {
        let all = [
            AgentKind::OpenCodeAcp,
            AgentKind::GenericAcp,
            AgentKind::DirectLlm,
            AgentKind::PtyTerminal,
            AgentKind::ClaudeBridge,
            AgentKind::AgyCli,
            AgentKind::CodexCli,
            AgentKind::KiloCli,
            AgentKind::QwenCli,
            AgentKind::KimiCli,
            AgentKind::MiniMaxCli,
            AgentKind::DeepSeekCli,
            AgentKind::OpenClawCli,
            AgentKind::HermesCli,
            AgentKind::ZCodeCli,
        ];
        assert_eq!(all.len(), 15);
        for kind in &all {
            assert_eq!(AgentKind::parse(kind.as_str()), *kind);
            assert!(!kind.display_name().is_empty());
            assert!(!kind.default_provider().is_empty());
        }
        assert_eq!(AgentKind::parse("kilocode"), AgentKind::KiloCli);
        assert_eq!(AgentKind::parse("mcode"), AgentKind::MiniMaxCli);
        assert_eq!(AgentKind::parse("dsh"), AgentKind::DeepSeekCli);
        assert_eq!(AgentKind::parse("hermes_agent"), AgentKind::HermesCli);
        assert_eq!(AgentKind::parse("zcode"), AgentKind::ZCodeCli);

        assert!(AgentKind::KiloCli.is_acp());
        assert!(AgentKind::QwenCli.is_acp());
        assert!(AgentKind::KimiCli.is_acp());
        assert!(AgentKind::MiniMaxCli.is_acp());
        assert!(AgentKind::DeepSeekCli.is_acp());
        assert!(AgentKind::OpenClawCli.is_acp());
        assert!(AgentKind::HermesCli.is_acp());
        assert!(!AgentKind::ZCodeCli.is_acp());
        assert!(!AgentKind::CodexCli.is_acp());
        assert!(!AgentKind::ClaudeBridge.is_acp());

        assert_eq!(AgentKind::KiloCli.session_id_setting_prefix(), Some("kilo_sid"));
        assert_eq!(AgentKind::ZCodeCli.session_id_setting_prefix(), Some("zcode_sid"));
        assert_eq!(AgentKind::DirectLlm.session_id_setting_prefix(), None);
        assert_eq!(AgentKind::DeepSeekCli.default_command(), Some("dsh --profile acp"));
        assert_eq!(AgentKind::QwenCli.default_command(), Some("qwen --acp"));
        assert_eq!(AgentKind::MiniMaxCli.default_command(), Some("mcode acp"));
        assert_eq!(AgentKind::ZCodeCli.default_command(), Some("zcode"));
    }

    #[tokio::test]
    async fn list_events_since_returns_strictly_newer_ascending() {
        let db = DbHandle::open_in_memory().unwrap();
        let proj = Project {
            id: "p-seq".into(),
            name: "SeqProj".into(),
            root_path: "/tmp/seq".into(),
            is_git: true,
            default_branch: "main".into(),
            created_at: Utc::now(),
        };
        db.insert_project(proj).await.unwrap();
        let wt = Worktree {
            id: "w-seq".into(),
            project_id: "p-seq".into(),
            name: "main".into(),
            branch: "main".into(),
            path: "/tmp/seq".into(),
            is_main: true,
            created_at: Utc::now(),
        };
        db.insert_worktree(wt).await.unwrap();
        let sess = Session {
            id: "s-seq".into(),
            project_id: "p-seq".into(),
            worktree_id: "w-seq".into(),
            parent_session_id: None,
            handoff_from_session_id: None,
            title: "Seq".into(),
            agent_kind: AgentKind::DirectLlm,
            provider: "anthropic".into(),
            model: "test".into(),
            command: None,
            status: SessionStatus::Idle,
            unread: false,
            auto_approve: false,
            pty_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        db.insert_session(sess).await.unwrap();

        let e1 = db
            .append_event("s-seq".into(), CanonicalEventKind::UserMessage { text: "one".into() })
            .await
            .unwrap();
        let e2 = db
            .append_event("s-seq".into(), CanonicalEventKind::UserMessage { text: "two".into() })
            .await
            .unwrap();
        let e3 = db
            .append_event("s-seq".into(), CanonicalEventKind::UserMessage { text: "three".into() })
            .await
            .unwrap();

        let newer = db.list_events_since("s-seq".into(), e1.seq, 50).await.unwrap();
        assert_eq!(newer.len(), 2);
        assert_eq!(newer[0].seq, e2.seq);
        assert_eq!(newer[1].seq, e3.seq);

        let none = db.list_events_since("s-seq".into(), e3.seq, 50).await.unwrap();
        assert!(none.is_empty());
    }
}
