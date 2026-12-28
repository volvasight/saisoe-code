use saisoe_core::{BridgeConfig, BridgeKind};
use std::path::Path;

fn sanitize_session_id(raw: &str) -> Option<String> {
    let clean: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if clean.is_empty() || clean == "default" {
        None
    } else {
        Some(clean)
    }
}

/// Runs `resume` and falls back to `fresh` only when the agent itself reports a
/// failure. An agent stopped by a signal must stay stopped, not be replaced.
fn resume_or_fresh(resume: &str, fresh: &str) -> String {
    format!(
        "{resume} || {{ rc=$?; [ $rc -ge 128 ] && exit $rc; \
         echo '[SaIsoE Code] Could not resume the previous session. Starting a new one.'; \
         exec {fresh}; }}"
    )
}

/// Builds a direct native `glibc` (`ld-linux-aarch64.so.1`) launch command
/// for running Anthropic's official unmodified Linux ARM64 Claude Code binary.
/// When `resume_session_id` is supplied and `command` is `"claude"`, attempts
/// `claude --resume <id>` and falls back gracefully to a fresh TUI session.
pub fn build_native_glibc_claude_launch(
    prefix_dir: &Path,
    command: &str,
    resume_session_id: Option<&str>,
) -> (String, Vec<String>) {
    let cmd = if command.trim().is_empty() {
        "claude"
    } else {
        command.trim()
    };
    let prefix_str = prefix_dir.to_string_lossy();
    let exec_expr = match resume_session_id.and_then(sanitize_session_id) {
        Some(sid) if cmd == "claude" => resume_or_fresh(
            &format!("\"$TARGET_BIN\" --resume \"{sid}\" \"$@\""),
            "\"$TARGET_BIN\" \"$@\"",
        ),
        _ => "exec \"$TARGET_BIN\" \"$@\"".to_string(),
    };
    let script = format!(
        "PREFIX_DIR=\"${{PREFIX:-{prefix_str}}}\"; \
         HOME_DIR=\"${{HOME:-$PREFIX_DIR/home}}\"; \
         export PATH=\"$PREFIX_DIR/bin:$HOME_DIR/.local/bin:$PATH\"; \
         if [ \"{cmd}\" = \"claude\" ]; then \
           if [ -n \"$SAISOE_CLAUDE_SETTINGS\" ]; then set -- --settings \"$SAISOE_CLAUDE_SETTINGS\"; fi; \
           if [ -x \"$PREFIX_DIR/bin/claude\" ]; then \
             TARGET_BIN=\"$PREFIX_DIR/bin/claude\"; \
             {exec_expr}; \
           elif [ -x \"$HOME_DIR/.local/bin/claude\" ]; then \
             TARGET_BIN=\"$HOME_DIR/.local/bin/claude\"; \
             {exec_expr}; \
           else \
             echo '[SaIsoE Code] Official Claude Code native binary not installed.'; \
             echo 'Open Settings -> Engines -> Native Claude Code to install glibc + Claude Code.'; \
             if [ -x \"$PREFIX_DIR/bin/bash\" ]; then exec \"$PREFIX_DIR/bin/bash\" -l; else exec sh; fi; \
           fi; \
         elif command -v {cmd} >/dev/null 2>&1 || [ -x {cmd} ]; then \
           exec {cmd}; \
         else \
           echo '[SaIsoE Code] Command not found: {cmd}'; \
           echo 'Open Settings -> Engines -> Native Claude Code to set up.'; \
           if [ -x \"$PREFIX_DIR/bin/bash\" ]; then exec \"$PREFIX_DIR/bin/bash\" -l; else exec sh; fi; \
         fi"
    );
    ("sh".to_string(), vec!["-c".to_string(), script])
}

/// Builds a native Bionic ARM64 launch command for OpenCode TUI.
/// When `resume_session_id` is supplied (and not `"default"`), passes
/// `--session <id>` and falls back gracefully to a fresh TUI if the session is gone.
pub fn build_native_opencode_launch(
    prefix_dir: &Path,
    resume_session_id: Option<&str>,
) -> (String, Vec<String>) {
    let prefix_str = prefix_dir.to_string_lossy();
    let exec_expr = match resume_session_id.and_then(sanitize_session_id) {
        Some(sid) => resume_or_fresh(
            &format!("\"$TARGET_BIN\" --session \"{sid}\""),
            "\"$TARGET_BIN\"",
        ),
        None => "exec \"$TARGET_BIN\"".to_string(),
    };
    let script = format!(
        "PREFIX_DIR=\"${{PREFIX:-{prefix_str}}}\"; \
         HOME_DIR=\"${{HOME:-$PREFIX_DIR/home}}\"; \
         export PATH=\"$PREFIX_DIR/bin:$HOME_DIR/.local/bin:$PATH\"; \
         if [ -x \"$PREFIX_DIR/bin/opencode\" ]; then \
           TARGET_BIN=\"$PREFIX_DIR/bin/opencode\"; \
           {exec_expr}; \
         elif command -v opencode >/dev/null 2>&1; then \
           TARGET_BIN=\"$(command -v opencode)\"; \
           {exec_expr}; \
         else \
           echo '[SaIsoE Code] OpenCode is not installed.'; \
           echo 'Open Settings -> Engines -> OpenCode Native to install opencode.'; \
           if [ -x \"$PREFIX_DIR/bin/bash\" ]; then exec \"$PREFIX_DIR/bin/bash\" -l; else exec sh; fi; \
         fi"
    );
    ("sh".to_string(), vec!["-c".to_string(), script])
}

/// Builds a native Android Bionic launch command for Google Antigravity CLI (`agy`).
/// When `resume_session_id` is supplied, passes `--conversation <id>` and falls back
/// gracefully to a fresh TUI session if the conversation cannot be found.
pub fn build_native_agy_launch(
    prefix_dir: &Path,
    resume_session_id: Option<&str>,
) -> (String, Vec<String>) {
    let prefix_str = prefix_dir.to_string_lossy();
    let exec_expr = match resume_session_id.and_then(sanitize_session_id) {
        Some(sid) => resume_or_fresh(
            &format!("\"$TARGET_BIN\" --conversation \"{sid}\""),
            "\"$TARGET_BIN\"",
        ),
        None => "exec \"$TARGET_BIN\"".to_string(),
    };
    let script = format!(
        "PREFIX_DIR=\"${{PREFIX:-{prefix_str}}}\"; \
         HOME_DIR=\"${{HOME:-$PREFIX_DIR/home}}\"; \
         export PATH=\"$PREFIX_DIR/bin:$HOME_DIR/.local/bin:$PATH\"; \
         if [ -x \"$PREFIX_DIR/bin/agy\" ]; then \
           TARGET_BIN=\"$PREFIX_DIR/bin/agy\"; \
           {exec_expr}; \
         elif [ -x \"$HOME_DIR/.local/bin/agy\" ]; then \
           TARGET_BIN=\"$HOME_DIR/.local/bin/agy\"; \
           {exec_expr}; \
         elif command -v agy >/dev/null 2>&1; then \
           TARGET_BIN=\"$(command -v agy)\"; \
           {exec_expr}; \
         else \
           echo '[SaIsoE Code] AGY CLI is not installed.'; \
           echo 'Open Settings -> Engines -> AGY CLI to install.'; \
           if [ -x \"$PREFIX_DIR/bin/bash\" ]; then exec \"$PREFIX_DIR/bin/bash\" -l; else exec sh; fi; \
         fi"
    );
    ("sh".to_string(), vec!["-c".to_string(), script])
}

/// Builds a native static musl launch command for OpenAI Codex CLI (`codex`).
/// When `resume_session_id` is supplied, runs `codex resume <id>` and falls back
/// gracefully to a fresh TUI session if the thread is missing.
pub fn build_native_codex_launch(
    prefix_dir: &Path,
    resume_session_id: Option<&str>,
) -> (String, Vec<String>) {
    let prefix_str = prefix_dir.to_string_lossy();
    let exec_expr = match resume_session_id.and_then(sanitize_session_id) {
        Some(sid) => resume_or_fresh(
            &format!("\"$TARGET_BIN\" resume \"{sid}\""),
            "\"$TARGET_BIN\"",
        ),
        None => "exec \"$TARGET_BIN\"".to_string(),
    };
    let script = format!(
        "PREFIX_DIR=\"${{PREFIX:-{prefix_str}}}\"; \
         HOME_DIR=\"${{HOME:-$PREFIX_DIR/home}}\"; \
         export PATH=\"$PREFIX_DIR/bin:$HOME_DIR/.local/bin:$PATH\"; \
         if [ -x \"$PREFIX_DIR/bin/codex\" ]; then \
           TARGET_BIN=\"$PREFIX_DIR/bin/codex\"; \
           {exec_expr}; \
         elif [ -x \"$HOME_DIR/.local/bin/codex\" ]; then \
           TARGET_BIN=\"$HOME_DIR/.local/bin/codex\"; \
           {exec_expr}; \
         elif command -v codex >/dev/null 2>&1; then \
           TARGET_BIN=\"$(command -v codex)\"; \
           {exec_expr}; \
         else \
           echo '[SaIsoE Code] Codex CLI is not installed.'; \
           echo 'Open Settings -> Engines -> Codex CLI to install.'; \
           if [ -x \"$PREFIX_DIR/bin/bash\" ]; then exec \"$PREFIX_DIR/bin/bash\" -l; else exec sh; fi; \
         fi"
    );
    ("sh".to_string(), vec!["-c".to_string(), script])
}

/// Builds a native Android CLI TUI launch command with optional session resume flag.
pub fn build_native_cli_tui_launch(
    prefix_dir: &Path,
    bin_name: &str,
    display_name: &str,
    base_args: &[&str],
    resume_flag: Option<&str>,
    resume_session_id: Option<&str>,
) -> (String, Vec<String>) {
    let prefix_str = prefix_dir.to_string_lossy();
    let base_joined = base_args
        .iter()
        .map(|a| format!("\"{a}\""))
        .collect::<Vec<_>>()
        .join(" ");
    let base_suffix = if base_joined.is_empty() {
        String::new()
    } else {
        format!(" {base_joined}")
    };
    let exec_expr = match (resume_flag, resume_session_id.and_then(sanitize_session_id)) {
        (Some(flag), Some(sid)) => resume_or_fresh(
            &format!("\"$TARGET_BIN\"{base_suffix} {flag} \"{sid}\""),
            &format!("\"$TARGET_BIN\"{base_suffix}"),
        ),
        _ => format!("exec \"$TARGET_BIN\"{base_suffix}"),
    };
    let script = format!(
        "PREFIX_DIR=\"${{PREFIX:-{prefix_str}}}\"; \
         HOME_DIR=\"${{HOME:-$PREFIX_DIR/home}}\"; \
         export PATH=\"$PREFIX_DIR/bin:$HOME_DIR/.local/bin:$PATH\"; \
         if [ -x \"$PREFIX_DIR/bin/{bin_name}\" ]; then \
           TARGET_BIN=\"$PREFIX_DIR/bin/{bin_name}\"; \
           {exec_expr}; \
         elif [ -x \"$HOME_DIR/.local/bin/{bin_name}\" ]; then \
           TARGET_BIN=\"$HOME_DIR/.local/bin/{bin_name}\"; \
           {exec_expr}; \
         elif command -v {bin_name} >/dev/null 2>&1; then \
           TARGET_BIN=\"$(command -v {bin_name})\"; \
           {exec_expr}; \
         else \
           echo '[SaIsoE Code] {display_name} is not installed.'; \
           echo 'Open Settings -> Engines -> {display_name} to install.'; \
           if [ -x \"$PREFIX_DIR/bin/bash\" ]; then exec \"$PREFIX_DIR/bin/bash\" -l; else exec sh; fi; \
         fi"
    );
    ("sh".to_string(), vec!["-c".to_string(), script])
}

pub fn build_native_kilo_launch(
    prefix_dir: &Path,
    resume_session_id: Option<&str>,
) -> (String, Vec<String>) {
    build_native_cli_tui_launch(prefix_dir, "kilo", "Kilo Code", &[], Some("--session"), resume_session_id)
}

pub fn build_native_qwen_launch(
    prefix_dir: &Path,
    resume_session_id: Option<&str>,
) -> (String, Vec<String>) {
    build_native_cli_tui_launch(prefix_dir, "qwen", "Qwen Code", &[], Some("--resume"), resume_session_id)
}

pub fn build_native_kimi_launch(
    prefix_dir: &Path,
    resume_session_id: Option<&str>,
) -> (String, Vec<String>) {
    build_native_cli_tui_launch(prefix_dir, "kimi", "Kimi Code", &[], Some("--session"), resume_session_id)
}

pub fn build_native_minimax_launch(
    prefix_dir: &Path,
    resume_session_id: Option<&str>,
) -> (String, Vec<String>) {
    build_native_cli_tui_launch(prefix_dir, "mcode", "MiniMax Code", &[], Some("--session"), resume_session_id)
}

pub fn build_native_deepseek_launch(
    prefix_dir: &Path,
    _resume_session_id: Option<&str>,
) -> (String, Vec<String>) {
    build_native_cli_tui_launch(prefix_dir, "dsh", "DeepSeek Harness", &["--profile", "tui"], None, None)
}

pub fn build_native_openclaw_launch(
    prefix_dir: &Path,
    resume_session_id: Option<&str>,
) -> (String, Vec<String>) {
    build_native_cli_tui_launch(prefix_dir, "openclaw", "OpenClaw", &["tui"], Some("--session"), resume_session_id)
}

pub fn build_native_hermes_launch(
    prefix_dir: &Path,
    resume_session_id: Option<&str>,
) -> (String, Vec<String>) {
    build_native_cli_tui_launch(prefix_dir, "hermes", "Hermes Agent", &[], Some("--resume"), resume_session_id)
}

pub fn build_native_zcode_launch(
    prefix_dir: &Path,
    resume_session_id: Option<&str>,
) -> (String, Vec<String>) {
    build_native_cli_tui_launch(prefix_dir, "zcode", "ZCode", &[], Some("--resume"), resume_session_id)
}

pub fn build_native_muse_launch(
    prefix_dir: &Path,
    resume_session_id: Option<&str>,
) -> (String, Vec<String>) {
    let prefix_str = prefix_dir.to_string_lossy();
    let exec_expr = match resume_session_id.and_then(sanitize_session_id) {
        Some(sid) => resume_or_fresh(
            &format!("\"$TARGET_BIN\" resume \"{sid}\""),
            "\"$TARGET_BIN\"",
        ),
        None => "exec \"$TARGET_BIN\"".to_string(),
    };
    let script = format!(
        "PREFIX_DIR=\"${{PREFIX:-{prefix_str}}}\"; \
         HOME_DIR=\"${{HOME:-$PREFIX_DIR/home}}\"; \
         export PATH=\"$PREFIX_DIR/bin:$HOME_DIR/.local/bin:$PATH\"; \
         if [ -x \"$PREFIX_DIR/bin/muse\" ]; then \
           TARGET_BIN=\"$PREFIX_DIR/bin/muse\"; \
           {exec_expr}; \
         elif command -v muse >/dev/null 2>&1; then \
           TARGET_BIN=\"$(command -v muse)\"; \
           {exec_expr}; \
         else \
           echo '[SaIsoE Code] Muse Code is not installed.'; \
           echo 'Open Settings -> Engines -> Muse Code to install (large download).'; \
           if [ -x \"$PREFIX_DIR/bin/bash\" ]; then exec \"$PREFIX_DIR/bin/bash\" -l; else exec sh; fi; \
         fi"
    );
    ("sh".to_string(), vec!["-c".to_string(), script])
}

/// Builds a ToS-safe terminal launch command for native glibc Claude Code,
/// an optional remote SSH host, or a custom local command.
pub fn build_bridge_launch_with_cwd(
    bridge: &BridgeConfig,
    _worktree_path: Option<&Path>,
) -> (String, Vec<String>) {
    match bridge.kind {
        BridgeKind::NativeGlibcClaude => {
            let prefix = std::env::var("PREFIX")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|_| std::path::PathBuf::from("/data/data/id.volvasight.saisoecode/files/usr"));
            build_native_glibc_claude_launch(&prefix, &bridge.command, None)
        }
        BridgeKind::SshHost => {
            let user_host = if bridge.username.trim().is_empty() {
                bridge.host.clone()
            } else {
                format!("{}@{}", bridge.username.trim(), bridge.host.trim())
            };
            let workdir = if bridge.remote_workdir.trim().is_empty() {
                "~"
            } else {
                bridge.remote_workdir.trim()
            };
            let cmd = if bridge.command.trim().is_empty() {
                "bash -l"
            } else {
                bridge.command.trim()
            };
            let remote = format!("cd {workdir} 2>/dev/null || true; exec {cmd}");
            (
                "ssh".to_string(),
                vec![
                    "-t".to_string(),
                    "-o".to_string(),
                    "StrictHostKeyChecking=accept-new".to_string(),
                    "-p".to_string(),
                    bridge.port.to_string(),
                    user_host,
                    remote,
                ],
            )
        }
        BridgeKind::CustomLocalCommand => {
            let cmd = if bridge.command.trim().is_empty() {
                "sh".to_string()
            } else {
                bridge.command.clone()
            };
            ("sh".to_string(), vec!["-lc".to_string(), cmd])
        }
    }
}

pub fn build_bridge_launch(bridge: &BridgeConfig) -> (String, Vec<String>) {
    build_bridge_launch_with_cwd(bridge, None)
}

/// Writes a handoff packet Markdown file into `.saisoe/context/HANDOFF.md` so native
/// Claude Code or remote SSH/terminal sessions can inspect it cleanly.
pub fn write_bridge_handoff_file(project_root: &Path, markdown: &str) -> std::io::Result<String> {
    let dir = project_root.join(".saisoe").join("context");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("HANDOFF.md");
    std::fs::write(&path, markdown)?;
    Ok(path.to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[test]
    fn builds_native_glibc_claude_launch_with_and_without_resume() {
        let prefix = Path::new("/data/data/id.volvasight.saisoecode/files/usr");
        let (bin, args) = build_native_glibc_claude_launch(prefix, "claude", None);
        assert_eq!(bin, "sh");
        assert_eq!(args[0], "-c");
        let s = &args[1];
        assert!(s.contains("$PREFIX_DIR/bin/claude"));
        assert!(s.contains("$HOME_DIR/.local/bin/claude"));
        assert!(s.contains("Settings -> Engines -> Native Claude Code"));
        assert!(!s.contains("--resume"));

        let (_, resumed_args) =
            build_native_glibc_claude_launch(prefix, "claude", Some("sess_abc-123"));
        assert!(resumed_args[1].contains("--resume \"sess_abc-123\""));
        assert!(resumed_args[1].contains("exec \"$TARGET_BIN\" \"$@\"; }"));

        let cfg = BridgeConfig {
            id: "b-native".into(),
            name: "Native glibc".into(),
            kind: BridgeKind::NativeGlibcClaude,
            host: String::new(),
            port: 0,
            username: String::new(),
            distro: String::new(),
            remote_workdir: String::new(),
            command: "claude".into(),
            created_at: Utc::now(),
        };
        let (b2, a2) = build_bridge_launch_with_cwd(&cfg, None);
        assert_eq!(b2, "sh");
        assert_eq!(a2[0], "-c");
        assert!(a2[1].contains("TARGET_BIN"));
    }

    #[test]
    fn builds_native_opencode_launch_with_and_without_session() {
        let prefix = Path::new("/data/data/id.volvasight.saisoecode/files/usr");
        let (bin, args) = build_native_opencode_launch(prefix, None);
        assert_eq!(bin, "sh");
        assert_eq!(args[0], "-c");
        assert!(!args[1].contains("--session"));
        assert!(args[1].contains("Settings -> Engines -> OpenCode Native"));

        let (_, def_args) = build_native_opencode_launch(prefix, Some("default"));
        assert!(!def_args[1].contains("--session"));

        let (_, ses_args) = build_native_opencode_launch(prefix, Some("ses_4f2a1c"));
        assert!(ses_args[1].contains("--session \"ses_4f2a1c\""));
        assert!(ses_args[1].contains("exec \"$TARGET_BIN\"; }"));
    }

    #[test]
    fn builds_native_agy_launch_with_and_without_conversation() {
        let prefix = Path::new("/data/data/id.volvasight.saisoecode/files/usr");
        let (bin, args) = build_native_agy_launch(prefix, None);
        assert_eq!(bin, "sh");
        assert_eq!(args[0], "-c");
        assert!(!args[1].contains("--conversation"));
        assert!(args[1].contains("Settings -> Engines -> AGY CLI"));

        let (_, res_args) = build_native_agy_launch(prefix, Some("conv_9a8b"));
        assert!(res_args[1].contains("--conversation \"conv_9a8b\""));
        assert!(res_args[1].contains("exec \"$TARGET_BIN\"; }"));
    }

    #[test]
    fn builds_native_codex_launch_with_and_without_resume() {
        let prefix = Path::new("/data/data/id.volvasight.saisoecode/files/usr");
        let (bin, args) = build_native_codex_launch(prefix, None);
        assert_eq!(bin, "sh");
        assert_eq!(args[0], "-c");
        assert!(!args[1].contains("resume \""));
        assert!(args[1].contains("Settings -> Engines -> Codex CLI"));

        let (_, res_args) = build_native_codex_launch(prefix, Some("thr_123-xy"));
        assert!(res_args[1].contains("resume \"thr_123-xy\""));
        assert!(res_args[1].contains("exec \"$TARGET_BIN\"; }"));
    }

    #[test]
    fn builds_ssh_host_and_custom_local_command() {
        let ssh_cfg = BridgeConfig {
            id: "b-ssh".into(),
            name: "Dev Server".into(),
            kind: BridgeKind::SshHost,
            host: "dev.example.com".into(),
            port: 2222,
            username: "dev".into(),
            distro: String::new(),
            remote_workdir: "~/repo".into(),
            command: "claude".into(),
            created_at: Utc::now(),
        };
        let (bin, args) = build_bridge_launch(&ssh_cfg);
        assert_eq!(bin, "ssh");
        assert!(args.contains(&"2222".to_string()));
        assert!(args.contains(&"dev@dev.example.com".to_string()));
        assert!(args.last().unwrap().contains("exec claude"));

        let custom_cfg = BridgeConfig {
            id: "b-custom".into(),
            name: "Custom Shell".into(),
            kind: BridgeKind::CustomLocalCommand,
            host: String::new(),
            port: 0,
            username: String::new(),
            distro: String::new(),
            remote_workdir: String::new(),
            command: "echo hi".into(),
            created_at: Utc::now(),
        };
        let (c_bin, c_args) = build_bridge_launch(&custom_cfg);
        assert_eq!(c_bin, "sh");
        assert_eq!(c_args, vec!["-lc".to_string(), "echo hi".to_string()]);
    }

    #[test]
    fn builds_eight_new_native_tui_launchers() {
        let prefix = Path::new("/data/data/id.volvasight.saisoecode/files/usr");
        let (_, k0) = build_native_kilo_launch(prefix, None);
        assert!(k0[1].contains("$PREFIX_DIR/bin/kilo") && !k0[1].contains("--session"));
        let (_, k1) = build_native_kilo_launch(prefix, Some("kl_1"));
        assert!(k1[1].contains("--session \"kl_1\""));

        let (_, q1) = build_native_qwen_launch(prefix, Some("qw_2"));
        assert!(q1[1].contains("$PREFIX_DIR/bin/qwen") && q1[1].contains("--resume \"qw_2\""));

        let (_, km1) = build_native_kimi_launch(prefix, Some("km_3"));
        assert!(km1[1].contains("$PREFIX_DIR/bin/kimi") && km1[1].contains("--session \"km_3\""));

        let (_, mm1) = build_native_minimax_launch(prefix, Some("mm_4"));
        assert!(mm1[1].contains("$PREFIX_DIR/bin/mcode") && mm1[1].contains("--session \"mm_4\""));

        let (_, ds0) = build_native_deepseek_launch(prefix, Some("ignored"));
        assert!(ds0[1].contains("$PREFIX_DIR/bin/dsh") && ds0[1].contains("\"--profile\" \"tui\""));

        let (_, oc1) = build_native_openclaw_launch(prefix, Some("oc_5"));
        assert!(oc1[1].contains("$PREFIX_DIR/bin/openclaw") && oc1[1].contains("\"tui\" --session \"oc_5\""));

        let (_, hm1) = build_native_hermes_launch(prefix, Some("hm_6"));
        assert!(hm1[1].contains("$PREFIX_DIR/bin/hermes") && hm1[1].contains("--resume \"hm_6\""));

        let (_, zc1) = build_native_zcode_launch(prefix, Some("zc_7"));
        assert!(zc1[1].contains("$PREFIX_DIR/bin/zcode") && zc1[1].contains("--resume \"zc_7\""));
    }
}
