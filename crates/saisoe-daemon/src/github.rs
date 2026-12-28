use anyhow::{anyhow, Context, Result};
use saisoe_core::git;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tokio::process::Command;

pub fn resolve_gh_binary(prefix_dir: &Path) -> Option<PathBuf> {
    let prefix_bin = prefix_dir.join("bin/gh");
    if prefix_bin.is_file() {
        return Some(prefix_bin);
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("gh");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Generates a deterministic Conventional Commit message draft offline from git status & diff stat.
pub fn draft_commit_message(worktree_path: &Path) -> Result<String> {
    let all_files = git::status_files(worktree_path)?;
    if all_files.is_empty() {
        return Err(anyhow!("no uncommitted changes to draft a commit message for"));
    }
    let staged: Vec<_> = all_files.iter().filter(|f| f.staged).cloned().collect();
    let files = if !staged.is_empty() {
        staged
    } else {
        let user_files: Vec<_> = all_files
            .iter()
            .filter(|f| !f.path.starts_with(".saisoe/"))
            .cloned()
            .collect();
        if user_files.is_empty() {
            all_files
        } else {
            user_files
        }
    };

    let mut docs_only = true;
    let mut tests_only = true;
    let mut added = 0usize;
    let mut deleted = 0usize;
    let mut scopes: Vec<String> = Vec::new();
    let mut basenames: Vec<String> = Vec::new();

    for f in &files {
        let low = f.path.to_ascii_lowercase();
        let is_doc = low.ends_with(".md") || low.starts_with("docs/") || low.ends_with(".txt");
        let is_test = low.contains("test") || low.contains("spec");
        if !is_doc {
            docs_only = false;
        }
        if !is_test {
            tests_only = false;
        }
        if f.status == "added" || f.status == "untracked" {
            added += 1;
        } else if f.status == "deleted" {
            deleted += 1;
        }

        let mut parts = f.path.split('/');
        if let Some(first) = parts.next() {
            if let Some(second) = parts.next() {
                let scope = if first == "crates" {
                    second.trim_start_matches("saisoe-").to_string()
                } else {
                    first.to_string()
                };
                if !scope.is_empty() && !scopes.contains(&scope) {
                    scopes.push(scope);
                }
            }
        }

        if let Some(name) = Path::new(&f.path).file_name().and_then(|n| n.to_str()) {
            if !basenames.contains(&name.to_string()) && basenames.len() < 3 {
                basenames.push(name.to_string());
            }
        }
    }

    let kind = if docs_only {
        "docs"
    } else if tests_only {
        "test"
    } else if added > 0 && added >= files.len().saturating_sub(added) {
        "feat"
    } else if deleted == files.len() {
        "chore"
    } else {
        "chore"
    };

    let scope_part = if scopes.len() == 1 {
        format!("({})", scopes[0])
    } else {
        String::new()
    };

    let summary = if files.len() == 1 {
        let verb = match files[0].status.as_str() {
            "added" | "untracked" => "add",
            "deleted" => "remove",
            _ => "update",
        };
        format!("{verb} {}", basenames[0])
    } else if files.len() <= 3 {
        let verb = if added > 0 && added == files.len() {
            "add"
        } else if deleted == files.len() {
            "remove"
        } else {
            "update"
        };
        format!("{verb} {}", basenames.join(", "))
    } else {
        let extra = files.len() - basenames.len().min(2);
        let head = basenames.iter().take(2).cloned().collect::<Vec<_>>().join(", ");
        format!("update {head} and {extra} more files")
    };

    let stat = git::diff_stat(worktree_path).unwrap_or_default();
    let _ = stat; // reserved for future AI/body summary enrichment
    Ok(format!("{kind}{scope_part}: {summary}"))
}

pub async fn list_github_issues(
    worktree_path: &Path,
    prefix_dir: &Path,
    env: &[(String, String)],
) -> Value {
    let Some(gh) = resolve_gh_binary(prefix_dir) else {
        return json!({
            "available": false,
            "reason": "gh CLI is not installed. Install GitHub CLI in Settings -> Packages (or terminal) and run 'gh auth login'.",
            "issues": []
        });
    };

    let mut cmd = Command::new(&gh);
    cmd.args([
        "issue",
        "list",
        "--limit",
        "25",
        "--state",
        "open",
        "--json",
        "number,title,state,labels,url,author,body",
    ])
    .current_dir(worktree_path);
    for (k, v) in env {
        if !v.is_empty() {
            cmd.env(k, v);
        }
    }

    match cmd.output().await {
        Ok(out) if out.status.success() => {
            let parsed: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| json!([]));
            json!({
                "available": true,
                "issues": parsed
            })
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let reason = if stderr.is_empty() {
                format!("gh issue list exited with {:?}", out.status.code())
            } else {
                stderr
            };
            json!({
                "available": false,
                "reason": reason,
                "issues": []
            })
        }
        Err(e) => json!({
            "available": false,
            "reason": format!("failed executing gh CLI: {e}"),
            "issues": []
        }),
    }
}

pub async fn create_github_pr(
    worktree_path: &Path,
    prefix_dir: &Path,
    env: &[(String, String)],
    title: &str,
    body: &str,
    base: Option<&str>,
    draft: bool,
) -> Result<Value> {
    let gh = resolve_gh_binary(prefix_dir)
        .ok_or_else(|| anyhow!("gh CLI is not installed. Install GitHub CLI and run 'gh auth login' first."))?;

    if title.trim().is_empty() {
        return Err(anyhow!("PR title cannot be empty"));
    }

    let mut cmd = Command::new(&gh);
    cmd.args(["pr", "create", "--title", title.trim(), "--body", body]);
    if let Some(b) = base.map(str::trim).filter(|s| !s.is_empty()) {
        git::validate_branch_name(b)?;
        cmd.args(["--base", b]);
    }
    if draft {
        cmd.arg("--draft");
    }
    cmd.current_dir(worktree_path);
    for (k, v) in env {
        if !v.is_empty() {
            cmd.env(k, v);
        }
    }

    let out = cmd
        .output()
        .await
        .with_context(|| "failed running gh pr create")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        return Err(anyhow!(
            "gh pr create failed: {}{}",
            stderr.trim(),
            if stdout.trim().is_empty() {
                String::new()
            } else {
                format!(" | {}", stdout.trim())
            }
        ));
    }
    let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok(json!({ "ok": true, "url": url }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as StdCommand;

    #[test]
    fn drafts_conventional_commit_offline() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        git::init_repo(&repo).unwrap();
        StdCommand::new("git")
            .args(["config", "user.email", "test@saisoe.dev"])
            .current_dir(&repo)
            .status()
            .unwrap();
        StdCommand::new("git")
            .args(["config", "user.name", "Saisoe Test"])
            .current_dir(&repo)
            .status()
            .unwrap();
        std::fs::write(repo.join("README.md"), "# demo\n").unwrap();
        git::stage_and_commit(&repo, "init", None).unwrap();

        std::fs::create_dir_all(repo.join("web/src")).unwrap();
        std::fs::write(repo.join("web/src/App.tsx"), "export {};\n").unwrap();
        let draft = draft_commit_message(&repo).unwrap();
        assert!(draft.starts_with("feat(web): add App.tsx"), "got: {draft}");

        std::fs::write(repo.join("README.md"), "# demo updated\n").unwrap();
        std::fs::remove_file(repo.join("web/src/App.tsx")).unwrap();
        let doc_draft = draft_commit_message(&repo).unwrap();
        assert!(doc_draft.starts_with("docs: update README.md"), "got: {doc_draft}");
    }
}
