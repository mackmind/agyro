#!/usr/bin/env node
// env-http-bridge: stdio <-> Streamable HTTP MCP bridge that injects credentials from
// environment variables at runtime, so no secret is ever stored in mcp_config.json.
//
// Config (env):
//   MCP_TARGET_URL            required, remote MCP endpoint
//   MCP_QUERY_TOKEN_PARAM     optional, query param name (e.g. "token")
//   MCP_QUERY_TOKEN_ENV       optional, NAME of env var holding that token
//   MCP_AUTH_HEADER_NAME      optional, header name (e.g. "Authorization")
//   MCP_AUTH_PREFIX           optional, value prefix (e.g. "Bearer ")
//   MCP_AUTH_ENV              optional, NAME of env var holding the header secret
import readline from "node:readline";

const base = process.env.MCP_TARGET_URL;
if (!base) {
  process.stderr.write("[env-http-bridge] MCP_TARGET_URL is required\n");
  process.exit(2);
}

function buildUrl() {
  const u = new URL(base);
  const p = process.env.MCP_QUERY_TOKEN_PARAM;
  const e = process.env.MCP_QUERY_TOKEN_ENV;
  if (p && e) {
    const v = process.env[e];
    if (!v) {
      process.stderr.write(`[env-http-bridge] env var ${e} is not set\n`);
    } else {
      u.searchParams.set(p, v);
    }
  }
  return u.toString();
}

function baseHeaders() {
  const h = {
    "Content-Type": "application/json",
    Accept: "application/json, text/event-stream",
  };
  const n = process.env.MCP_AUTH_HEADER_NAME;
  const e = process.env.MCP_AUTH_ENV;
  if (n && e) {
    const v = process.env[e];
    if (!v) process.stderr.write(`[env-http-bridge] env var ${e} is not set\n`);
    else h[n] = (process.env.MCP_AUTH_PREFIX || "") + v;
  }
  return h;
}

const url = buildUrl();
let sessionId = null;
let protocolVersion = null;

function emit(obj) {
  process.stdout.write(JSON.stringify(obj) + "\n");
}

function errorFor(id, message) {
  if (id === undefined || id === null) return;
  emit({ jsonrpc: "2.0", id, error: { code: -32000, message } });
}

function parseSse(text) {
  const out = [];
  for (const block of text.split(/\r?\n\r?\n/)) {
    const data = block
      .split(/\r?\n/)
      .filter((l) => l.startsWith("data:"))
      .map((l) => l.slice(5).replace(/^ /, ""))
      .join("\n");
    if (!data) continue;
    try {
      out.push(JSON.parse(data));
    } catch {
      /* ignore non-JSON events */
    }
  }
  return out;
}

async function forward(msg) {
  const headers = baseHeaders();
  if (sessionId) headers["Mcp-Session-Id"] = sessionId;
  if (protocolVersion) headers["MCP-Protocol-Version"] = protocolVersion;
  let res;
  try {
    res = await fetch(url, { method: "POST", headers, body: JSON.stringify(msg) });
  } catch (e) {
    process.stderr.write(`[env-http-bridge] fetch failed: ${e.message}\n`);
    return errorFor(msg.id, `network error: ${e.message}`);
  }
  const sid = res.headers.get("mcp-session-id");
  if (sid) sessionId = sid;
  if (msg.method === "initialize" && res.ok) {
    // protocol version negotiated below from the response body
  }
  if (res.status === 202 || res.status === 204) return;
  let text = "";
  try {
    text = await res.text();
  } catch (e) {
    if (res.ok) return errorFor(msg.id, `body read failed: ${e.message}`);
  }
  if (!res.ok) {
    process.stderr.write(`[env-http-bridge] HTTP ${res.status}: ${text.slice(0, 200)}\n`);
    return errorFor(msg.id, `HTTP ${res.status}`);
  }
  const ctype = (res.headers.get("content-type") || "").toLowerCase();
  let msgs = [];
  if (ctype.includes("text/event-stream")) msgs = parseSse(text);
  else {
    try {
      const j = JSON.parse(text);
      msgs = Array.isArray(j) ? j : [j];
    } catch {
      return errorFor(msg.id, "invalid JSON response");
    }
  }
  for (const m of msgs) {
    if (msg.method === "initialize" && m && m.result && m.result.protocolVersion) {
      protocolVersion = m.result.protocolVersion;
    }
    emit(m);
  }
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
let chain = Promise.resolve();
rl.on("line", (line) => {
  const s = line.trim();
  if (!s) return;
  let msg;
  try {
    msg = JSON.parse(s);
  } catch {
    return;
  }
  // keep ordering (initialize must finish before later requests)
  chain = chain.then(() => forward(msg)).catch((e) => {
    process.stderr.write(`[env-http-bridge] ${e.message}\n`);
    errorFor(msg.id, e.message);
  });
});
rl.on("close", () => {
  chain.finally(async () => {
    if (sessionId) {
      try {
        await fetch(url, { method: "DELETE", headers: { ...baseHeaders(), "Mcp-Session-Id": sessionId } });
      } catch {
        /* ignore */
      }
    }
    process.exit(0);
  });
});
