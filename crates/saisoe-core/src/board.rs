use crate::models::BoardDoc;
use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use std::path::{Path, PathBuf};

pub const DEFAULT_DOCS: &[(&str, &str)] = &[
    (
        "PLAN.md",
        "# Project Plan\n\nShared architecture plan and milestone checklist updated by coordinator & worker agents.\n",
    ),
    (
        "DECISIONS.md",
        "# Architecture Decisions\n\nRecord key trade-offs and locked conventions here so every handed-off agent stays aligned.\n",
    ),
    (
        "BOARD.md",
        "# Shared Agent Board\n\nUse this board to coordinate active tasks, blockers, and review notes across parallel sessions.\n",
    ),
];

/// Whether a board document still holds only its initial template.
pub fn is_default_doc(name: &str, content: &str) -> bool {
    DEFAULT_DOCS
        .iter()
        .any(|(doc, template)| *doc == name && content.trim() == template.trim())
}

fn validate_doc_name(name: &str) -> Result<()> {
    if name.is_empty() || !name.ends_with(".md") {
        return Err(anyhow!("board doc name must end with .md"));
    }
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err(anyhow!("invalid board doc name: {name}"));
    }
    let valid_chars = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.');
    if !valid_chars {
        return Err(anyhow!("board doc name contains invalid characters"));
    }
    Ok(())
}

pub fn board_dir(project_root: &Path) -> PathBuf {
    project_root.join(".saisoe").join("context")
}

pub fn ensure_board_dir(project_root: &Path) -> Result<PathBuf> {
    let dir = board_dir(project_root);
    std::fs::create_dir_all(&dir)?;
    for (name, template) in DEFAULT_DOCS {
        let path = dir.join(name);
        if !path.exists() {
            std::fs::write(&path, template)?;
        }
    }
    Ok(dir)
}

pub fn list_board_docs(project_root: &Path) -> Result<Vec<BoardDoc>> {
    let dir = ensure_board_dir(project_root)?;
    let mut docs = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let content = std::fs::read_to_string(&path).unwrap_or_default();
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .map(DateTime::<Utc>::from)
            .unwrap_or_else(|_| Utc::now());
        docs.push(BoardDoc {
            name,
            content,
            updated_at: modified,
        });
    }
    docs.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(docs)
}

pub fn read_board_doc(project_root: &Path, name: &str) -> Result<BoardDoc> {
    validate_doc_name(name)?;
    let dir = ensure_board_dir(project_root)?;
    let path = dir.join(name);
    if !path.exists() {
        return Ok(BoardDoc {
            name: name.to_string(),
            content: String::new(),
            updated_at: Utc::now(),
        });
    }
    let content = std::fs::read_to_string(&path)?;
    let modified = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .map(DateTime::<Utc>::from)
        .unwrap_or_else(|_| Utc::now());
    Ok(BoardDoc {
        name: name.to_string(),
        content,
        updated_at: modified,
    })
}

pub fn write_board_doc(project_root: &Path, name: &str, content: &str) -> Result<BoardDoc> {
    validate_doc_name(name)?;
    let dir = ensure_board_dir(project_root)?;
    let path = dir.join(name);
    std::fs::write(&path, content)?;
    Ok(BoardDoc {
        name: name.to_string(),
        content: content.to_string(),
        updated_at: Utc::now(),
    })
}

pub fn append_board_entry(
    project_root: &Path,
    name: &str,
    author: &str,
    entry: &str,
) -> Result<BoardDoc> {
    let mut doc = read_board_doc(project_root, name)?;
    let ts = Utc::now().format("%Y-%m-%d %H:%M UTC");
    if !doc.content.ends_with('\n') && !doc.content.is_empty() {
        doc.content.push('\n');
    }
    doc.content
        .push_str(&format!("\n### [{ts}] {author}\n{entry}\n"));
    write_board_doc(project_root, name, &doc.content)
}
