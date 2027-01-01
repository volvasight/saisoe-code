// [SaIsoE Code] Built-in MCP stdio servers for the Fetch and SQLite
// presets. The official Python reference servers cannot install on
// Android (native deps lxml/pydantic-core have no Android wheels and
// fail to build from source in the prefix), so SaIsoE Code ships this
// small Node implementation instead. Protocol: newline-delimited
// JSON-RPC 2.0 on stdio (initialize, tools/list, tools/call).
"use strict";
const readline = require("readline");
const { execFile } = require("child_process");

const mode = process.argv[2] || "fetch";
const args = process.argv.slice(3);

function send(obj) {
  process.stdout.write(JSON.stringify(obj) + "\n");
}
function reply(id, result) {
  send({ jsonrpc: "2.0", id, result });
}
function replyError(id, code, message) {
  send({ jsonrpc: "2.0", id, error: { code, message } });
}
function textResult(text, isError) {
  return { content: [{ type: "text", text }], isError: !!isError };
}

// ---------- Fetch ----------
function htmlToText(html) {
  return html
    .replace(/<script[\s\S]*?<\/script>/gi, " ")
    .replace(/<style[\s\S]*?<\/style>/gi, " ")
    .replace(/<noscript[\s\S]*?<\/noscript>/gi, " ")
    .replace(/<\/(p|div|li|h[1-6]|tr|section|article|header|footer)>/gi, "\n")
    .replace(/<br\s*\/?>/gi, "\n")
    .replace(/<[^>]+>/g, " ")
    .replace(/&nbsp;/g, " ")
    .replace(/&amp;/g, "&")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&quot;/g, '"')
    .replace(/&#39;|&apos;/g, "'")
    .replace(/[ \t]+/g, " ")
    .replace(/\n\s*\n\s*\n+/g, "\n\n")
    .trim();
}

async function toolFetch(a) {
  const url = String(a.url || "");
  if (!/^https?:\/\//i.test(url)) return textResult("url must start with http:// or https://", true);
  const maxLength = Math.min(Math.max(parseInt(a.max_length, 10) || 5000, 1), 100000);
  const startIndex = Math.max(parseInt(a.start_index, 10) || 0, 0);
  const resp = await fetch(url, {
    headers: { "user-agent": "SaIsoECode-MCP-Fetch/1.0", accept: "text/html,application/xhtml+xml,text/plain,*/*" },
    redirect: "follow",
    signal: AbortSignal.timeout(30000),
  });
  const body = await resp.text();
  if (!resp.ok) return textResult(`Fetch failed: HTTP ${resp.status} for ${url}`, true);
  const type = resp.headers.get("content-type") || "";
  let text = a.raw || !/html/i.test(type) ? body : htmlToText(body);
  const total = text.length;
  text = text.slice(startIndex, startIndex + maxLength);
  if (startIndex + maxLength < total) {
    text += `\n\n[truncated: ${total} chars total, continue with start_index=${startIndex + maxLength}]`;
  }
  return textResult(text || "(empty response)");
}

// ---------- SQLite ----------
let dbPath = "saisoe.db";
for (let i = 0; i < args.length; i++) {
  if (args[i] === "--db-path" && args[i + 1]) dbPath = args[++i];
}
function sqlite(query, json) {
  return new Promise((resolve) => {
    const cliArgs = json ? ["-json", dbPath, query] : [dbPath, query];
    execFile("sqlite3", cliArgs, { timeout: 30000, maxBuffer: 8 * 1024 * 1024 }, (err, stdout, stderr) => {
      if (err && err.code === "ENOENT") {
        resolve(textResult("sqlite3 CLI not found: install the sqlite package in Settings -> Packages.", true));
      } else if (err) {
        resolve(textResult(`sqlite error: ${(stderr || err.message || "").trim()}`, true));
      } else {
        resolve(textResult(stdout.trim() || "(no rows)"));
      }
    });
  });
}
const TOOLS = {
  fetch: [
    {
      name: "fetch",
      description: "Fetch a URL and return its content as readable text.",
      inputSchema: {
        type: "object",
        properties: {
          url: { type: "string", description: "URL to fetch" },
          max_length: { type: "integer", description: "Maximum characters to return (default 5000)" },
          start_index: { type: "integer", description: "Character offset to start from (default 0)" },
          raw: { type: "boolean", description: "Return raw response instead of extracted text" },
        },
        required: ["url"],
      },
    },
  ],
  sqlite: [
    {
      name: "list_tables",
      description: "List tables in the SQLite database.",
      inputSchema: { type: "object", properties: {} },
    },
    {
      name: "describe_table",
      description: "Show the schema of a table.",
      inputSchema: {
        type: "object",
        properties: { table_name: { type: "string" } },
        required: ["table_name"],
      },
    },
    {
      name: "read_query",
      description: "Run a read-only SELECT query.",
      inputSchema: {
        type: "object",
        properties: { query: { type: "string" } },
        required: ["query"],
      },
    },
    {
      name: "write_query",
      description: "Run an INSERT/UPDATE/DELETE/DDL statement.",
      inputSchema: {
        type: "object",
        properties: { query: { type: "string" } },
        required: ["query"],
      },
    },
  ],
};

async function callTool(name, a) {
  if (mode === "fetch" && name === "fetch") return toolFetch(a || {});
  if (mode === "sqlite") {
    if (name === "list_tables")
      return sqlite("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name;", true);
    if (name === "describe_table") {
      const t = String((a || {}).table_name || "").replace(/[^A-Za-z0-9_]/g, "");
      if (!t) return textResult("table_name is required", true);
      return sqlite(`PRAGMA table_info("${t}");`, true);
    }
    if (name === "read_query") {
      const q = String((a || {}).query || "").trim();
      if (!/^(select|with|pragma)\b/i.test(q)) return textResult("read_query only accepts SELECT/WITH/PRAGMA", true);
      return sqlite(q, true);
    }
    if (name === "write_query") {
      const q = String((a || {}).query || "").trim();
      if (!q) return textResult("query is required", true);
      return sqlite(q, false);
    }
  }
  return textResult(`unknown tool ${name}`, true);
}

const rl = readline.createInterface({ input: process.stdin });
rl.on("line", async (line) => {
  if (!line.trim()) return;
  let msg;
  try {
    msg = JSON.parse(line);
  } catch {
    return;
  }
  const { id, method, params } = msg;
  if (method === "initialize") {
    reply(id, {
      protocolVersion: (params && params.protocolVersion) || "2024-11-05",
      capabilities: { tools: {} },
      serverInfo: { name: `saisoe-mcp-${mode}`, version: "1.0.0" },
    });
  } else if (method === "tools/list") {
    reply(id, { tools: TOOLS[mode] || [] });
  } else if (method === "tools/call") {
    try {
      reply(id, await callTool(params && params.name, params && params.arguments));
    } catch (e) {
      reply(id, textResult(String((e && e.message) || e), true));
    }
  } else if (method === "ping") {
    reply(id, {});
  } else if (id !== undefined && !String(method || "").startsWith("notifications/")) {
    replyError(id, -32601, `method not found: ${method}`);
  }
});
