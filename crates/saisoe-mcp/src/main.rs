use anyhow::{anyhow, Result};
use saisoe_mcp::{handle_mcp_request, DaemonClient};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let client = DaemonClient::from_env();

    match args.first().map(String::as_str) {
        Some("mcp") => run_mcp_stdio(client).await,
        Some("sessions") => {
            let val = client.call_tool("saisoe_session_list", &json!({})).await?;
            println!("{}", serde_json::to_string_pretty(&val)?);
            Ok(())
        }
        Some("spawn") => {
            let title = args
                .get(1)
                .ok_or_else(|| anyhow!("usage: saisoe-ctl spawn <title> <prompt> [agent_kind]"))?;
            let prompt = args
                .get(2)
                .ok_or_else(|| anyhow!("usage: saisoe-ctl spawn <title> <prompt> [agent_kind]"))?;
            let agent_kind = args.get(3).map(String::as_str).unwrap_or("direct_llm");
            let val = client
                .call_tool(
                    "saisoe_spawn_worker",
                    &json!({
                        "title": title,
                        "task_prompt": prompt,
                        "agent_kind": agent_kind,
                        "create_worktree": true
                    }),
                )
                .await?;
            println!("{}", serde_json::to_string_pretty(&val)?);
            Ok(())
        }
        Some("handoff") => {
            let target = args
                .get(1)
                .ok_or_else(|| anyhow!("usage: saisoe-ctl handoff <target_agent_kind> <goal> <instructions>"))?;
            let goal = args.get(2).cloned().unwrap_or_else(|| "Continue task".into());
            let next = args.get(3).cloned().unwrap_or_else(|| goal.clone());
            let val = client
                .call_tool(
                    "saisoe_handoff",
                    &json!({
                        "target_agent_kind": target,
                        "goal": goal,
                        "summary": goal,
                        "next_instructions": next,
                        "include_diff": true
                    }),
                )
                .await?;
            println!("{}", serde_json::to_string_pretty(&val)?);
            Ok(())
        }
        Some("send") => {
            let to = args
                .get(1)
                .ok_or_else(|| anyhow!("usage: saisoe-ctl send <session_id> <message>"))?;
            let msg = args[2..].join(" ");
            let val = client
                .call_tool(
                    "saisoe_send_message",
                    &json!({ "to_session_id": to, "content": msg }),
                )
                .await?;
            println!("{}", serde_json::to_string_pretty(&val)?);
            Ok(())
        }
        Some("board") => {
            let doc = args.get(1).map(String::as_str).unwrap_or("BOARD.md");
            if let Some(content) = args.get(2) {
                let val = client
                    .call_tool(
                        "saisoe_board_write",
                        &json!({ "doc": doc, "content": content, "append": true }),
                    )
                    .await?;
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                let val = client
                    .call_tool("saisoe_board_read", &json!({ "doc": doc }))
                    .await?;
                println!("{}", serde_json::to_string_pretty(&val)?);
            }
            Ok(())
        }
        _ => {
            println!(
                "saisoe-ctl — SaIsoE Code inter-agent CLI & MCP stdio server\n\
                 Usage:\n\
                   saisoe-ctl mcp\n\
                   saisoe-ctl sessions\n\
                   saisoe-ctl spawn <title> <prompt> [agent_kind]\n\
                   saisoe-ctl handoff <target_agent_kind> <goal> <instructions>\n\
                   saisoe-ctl send <session_id> <message>\n\
                   saisoe-ctl board [DOC.md] [append_text]"
            );
            Ok(())
        }
    }
}

async fn run_mcp_stdio(client: DaemonClient) -> Result<()> {
    // AGY diagnostics: report token presence (never the value) so
    // Settings -> System -> Diagnostics can show whether
    // SAISOE_TOKEN survived the engine -> saisoe-ctl spawn. Spawned
    // so a slow/dead daemon never delays the MCP handshake.
    {
        let diag_client = client.clone();
        tokio::spawn(async move {
            diag_client.report_startup_diagnostics().await;
        });
    }
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("parse error: {e}") }
                });
                stdout
                    .write_all(format!("{err_resp}\n").as_bytes())
                    .await?;
                stdout.flush().await?;
                continue;
            }
        };
        if let Some(resp) = handle_mcp_request(&req, &client).await {
            stdout.write_all(format!("{resp}\n").as_bytes()).await?;
            stdout.flush().await?;
        }
    }
    Ok(())
}
