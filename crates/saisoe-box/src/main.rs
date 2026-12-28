use anyhow::{anyhow, Result};
use saisoe_box::{
    bootstrap_prefix, fix_tree_paths, install_official_claude_native, parse_target_pkg, PkgManager,
    DEFAULT_SAISOE_PKG, PRESETS,
};
use std::path::PathBuf;

fn default_prefix(target_pkg: &str) -> PathBuf {
    if let Ok(p) = std::env::var("PREFIX") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    let pkg = target_pkg;
    PathBuf::from(format!("/data/data/{pkg}/files/usr"))
}

fn default_target_pkg() -> String {
    if let Ok(p) = std::env::var("SAISOE_PKG_ID") {
        if let Ok(parsed) = parse_target_pkg(p.trim()) {
            return parsed;
        }
    }
    DEFAULT_SAISOE_PKG.to_string()
}

#[tokio::main]
async fn main() -> Result<()> {
    let argv: Vec<String> = std::env::args().collect();
    let prog = argv
        .first()
        .and_then(|s| std::path::Path::new(s).file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("saisoe-box");

    // Support multicall invocation via `pkg` symlink.
    let args: Vec<String> = if prog == "pkg" {
        argv[1..].to_vec()
    } else if argv.len() > 1 && argv[1] == "pkg" {
        argv[2..].to_vec()
    } else if argv.len() > 1 {
        return handle_non_pkg(&argv[1..]).await;
    } else {
        print_usage();
        return Ok(());
    };

    if args.is_empty() {
        print_usage();
        return Ok(());
    }

    let mut target_pkg = default_target_pkg();
    let mut prefix = default_prefix(&target_pkg);
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--prefix" => {
                i += 1;
                if i < args.len() {
                    prefix = PathBuf::from(&args[i]);
                }
            }
            "--pkg" => {
                i += 1;
                if i < args.len() {
                    target_pkg = parse_target_pkg(&args[i])?;
                }
            }
            other => rest.push(other.to_string()),
        }
        i += 1;
    }

    let mgr = PkgManager::new(prefix, target_pkg, std::env::var("SAISOE_TERMUX_REPO").ok());
    let sub = rest.first().map(String::as_str).unwrap_or("help");

    match sub {
        "update" => {
            let count = mgr.update().await?;
            println!("Updated index: {count} aarch64 packages available.");
        }
        "search" => {
            let q = rest.get(1).map(String::as_str).unwrap_or("");
            for rec in mgr.search(q)? {
                println!("{:<22} {:<16} {}", rec.package, rec.version, rec.description);
            }
        }
        "install" => {
            let pkgs: Vec<String> = rest[1..].to_vec();
            if pkgs.is_empty() {
                return Err(anyhow!("usage: pkg install <pkg...>"));
            }
            mgr.install(&pkgs, |line| println!("{line}")).await?;
        }
        "list" => {
            for item in mgr.list_installed() {
                println!(
                    "{:<22} {:<16} ({} files)",
                    item.package, item.version, item.files_count
                );
            }
        }
        "presets" => {
            for (name, desc) in PRESETS {
                println!("{:<12} {desc}", name);
            }
        }
        _ => print_usage(),
    }
    Ok(())
}

async fn handle_non_pkg(args: &[String]) -> Result<()> {
    let mut target_pkg = default_target_pkg();
    let mut prefix = default_prefix(&target_pkg);
    let mut positional = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--pkg" && i + 1 < args.len() {
            i += 1;
            target_pkg = parse_target_pkg(&args[i])?;
        } else if args[i] == "--prefix" && i + 1 < args.len() {
            i += 1;
            prefix = PathBuf::from(&args[i]);
        } else {
            positional.push(args[i].clone());
        }
        i += 1;
    }
    match positional.first().map(String::as_str) {
        Some("fix-paths") => {
            let dir = positional
                .get(1)
                .ok_or_else(|| anyhow!("usage: saisoe-box fix-paths <dir> [--pkg id.volvasight.saisoecode]"))?;
            let stats = fix_tree_paths(std::path::Path::new(dir), &target_pkg)?;
            println!(
                "Scanned {} files; patched {} files, {} symlinks ({} replacements).",
                stats.files_scanned, stats.files_patched, stats.symlinks_patched, stats.replacements
            );
            Ok(())
        }
        Some("bootstrap") => {
            let dir = positional
                .get(1)
                .ok_or_else(|| anyhow!("usage: saisoe-box bootstrap <prefix> [--pkg id.volvasight.saisoecode]"))?;
            bootstrap_prefix(std::path::Path::new(dir), &target_pkg)?;
            println!("Bootstrapped prefix at {dir}");
            Ok(())
        }
        Some("claude-install") => {
            let res = install_official_claude_native(&prefix, &target_pkg, None, None, |line| {
                println!("{line}");
            })
            .await?;
            println!(
                "Ready! Claude Code {} ({}) -> {}",
                res.version, res.platform, res.wrapper_path
            );
            Ok(())
        }
        Some("open-url") => {
            let url = positional
                .get(1)
                .ok_or_else(|| anyhow!("usage: saisoe-box open-url <url>"))?;
            if let (Ok(daemon_url), Ok(token)) = (
                std::env::var("SAISOE_DAEMON_URL"),
                std::env::var("SAISOE_TOKEN"),
            ) {
                let endpoint = format!("{}/api/host/open-url", daemon_url.trim_end_matches('/'));
                let http = reqwest::Client::new();
                let resp = http
                    .post(endpoint)
                    .bearer_auth(token)
                    .json(&serde_json::json!({ "url": url }))
                    .send()
                    .await;
                if let Ok(r) = resp {
                    if r.status().is_success() {
                        return Ok(());
                    }
                }
            }
            println!("{url}");
            Ok(())
        }
        _ => {
            print_usage();
            Ok(())
        }
    }
}

fn print_usage() {
    println!(
        "saisoe-box — Pure-Rust Bionic package manager & prefix rewriter\n\
         Usage:\n\
           saisoe-box pkg update\n\
           saisoe-box pkg search <query>\n\
           saisoe-box pkg install <pkg...>\n\
           saisoe-box pkg list\n\
           saisoe-box pkg presets\n\
           saisoe-box claude-install [--prefix <dir>] [--pkg id.volvasight.saisoecode]\n\
           saisoe-box open-url <url>\n\
           saisoe-box fix-paths <dir> [--pkg id.volvasight.saisoecode]\n\
           saisoe-box bootstrap <prefix> [--pkg id.volvasight.saisoecode]"
    );
}
