#!/usr/bin/env node
/**
 * freebuff-acp-shim.mjs — Clean ACP stdio adapter for smart-hybrid-router that wraps
 * the local `freebuff-mcp serve` (MCP stdio) so CLI-backend `result.output` is always
 * emitted as ACP `agent_message_chunk` updates (working around freebuff-mcp 0.2.8's
 * experimental `serve-acp` omitting `turn.result.output` in CLI PTY mode).
 *
 * Strictly one-way (Antigravity -> smart-hybrid-router -> freebuff-mcp -> local Freebuff CLI).
 * Inherits smart-hybrid-router's sanitized env (all GOOGLE_/GEMINI_/ANTIGRAVITY_/CLOUDSDK_ stripped).
 */
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";

const FREEBUFF_MCP_CLI =
  process.env.FREEBUFF_MCP_CLI ||
  "freebuff-mcp";
const NODE_EXE = process.execPath;

const child = spawn(NODE_EXE, [FREEBUFF_MCP_CLI, "serve"], {
  env: {
    ...process.env,
    FREEBUFF_MCP_CLI_MODE: process.env.FREEBUFF_MCP_CLI_MODE || "pty",
    ...(process.env.FREEBUFF_ISOLATED_HOME
      ? {
          USERPROFILE: process.env.FREEBUFF_ISOLATED_HOME,
          HOME: process.env.FREEBUFF_ISOLATED_HOME,
        }
      : {}),
  },
  windowsHide: true,
  stdio: ["pipe", "pipe", "pipe"],
});

child.stderr.on("data", (d) => {
  process.stderr.write("[freebuff-mcp] " + d.toString());
});

let mcpNextId = 1;
const mcpPending = new Map();
let mcpInitialized = null;
const sessions = new Map(); // acpSessionId -> { cwd, fbSessionId, activeTurnId }

const childRl = createInterface({ input: child.stdout, crlfDelay: Infinity });
childRl.on("line", (line) => {
  const s = line.trim();
  if (!s) return;
  let msg;
  try {
    msg = JSON.parse(s);
  } catch {
    return;
  }
  if (msg.id !== undefined && mcpPending.has(msg.id)) {
    const { res, rej } = mcpPending.get(msg.id);
    mcpPending.delete(msg.id);
    if (msg.error) rej(new Error(msg.error.message || JSON.stringify(msg.error)));
    else res(msg.result);
  }
});

child.on("exit", (code) => {
  for (const { rej } of mcpPending.values()) {
    rej(new Error(`freebuff-mcp exited (code ${code})`));
  }
  mcpPending.clear();
});

function mcpRequest(method, params) {
  const id = mcpNextId++;
  return new Promise((res, rej) => {
    mcpPending.set(id, { res, rej });
    try {
      child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
    } catch (e) {
      mcpPending.delete(id);
      rej(e);
    }
  });
}

function mcpNotify(method, params) {
  try {
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", method, params }) + "\n");
  } catch { /* ignore */ }
}

async function ensureMcpReady() {
  if (!mcpInitialized) {
    mcpInitialized = (async () => {
      await mcpRequest("initialize", {
        protocolVersion: "2025-03-26",
        capabilities: {},
        clientInfo: { name: "freebuff-acp-shim", version: "1.0.0" },
      });
      mcpNotify("notifications/initialized", {});
    })();
  }
  return mcpInitialized;
}

async function callTool(name, args) {
  await ensureMcpReady();
  const res = await mcpRequest("tools/call", { name, arguments: args });
  const text = (res?.content || [])
    .filter((c) => c?.type === "text" && typeof c.text === "string")
    .map((c) => c.text)
    .join("\n");
  let parsed = null;
  try {
    parsed = JSON.parse(text);
  } catch { /* non-JSON text */ }
  if (res?.isError || (parsed && parsed.ok === false)) {
    const errMsg =
      (parsed && (parsed.error || parsed.message || parsed.code)) ||
      text ||
      `freebuff tool ${name} failed`;
    throw new Error(errMsg);
  }
  return parsed ?? { output: text };
}

function emit(obj) {
  process.stdout.write(JSON.stringify(obj) + "\n");
}
function reply(id, result) {
  emit({ jsonrpc: "2.0", id, result });
}
function replyError(id, code, message) {
  emit({ jsonrpc: "2.0", id, error: { code, message } });
}
function sendChunk(sessionId, text) {
  if (!text) return;
  emit({
    jsonrpc: "2.0",
    method: "session/update",
    params: {
      sessionId,
      update: {
        sessionUpdate: "agent_message_chunk",
        content: { type: "text", text },
      },
    },
  });
}

async function handleMessage(msg) {
  const { id, method, params = {} } = msg;

  if (method === "initialize") {
    await ensureMcpReady();
    return reply(id, {
      protocolVersion: 1,
      agentInfo: { name: "freebuff-acp-shim", version: "1.0.0" },
      agentCapabilities: {
        promptCapabilities: { image: false, audio: false, embeddedContext: false },
        loadSession: false,
      },
    });
  }

  if (method === "session/new") {
    const cwd = params.cwd || process.cwd();
    const created = await callTool("create_thread", { cwd });
    const sid = created.sessionId;
    if (!sid) throw new Error("create_thread returned no sessionId");
    sessions.set(sid, { cwd, fbSessionId: sid, activeTurnId: null });
    return reply(id, { sessionId: sid });
  }

  if (method === "session/set_model" || method === "session/set_mode" || method === "session/set_config_option") {
    // Freebuff uses the user's signed-in CLI session & selected model; politely report unsupported.
    return replyError(id, -32601, `${method} not supported by Freebuff bridge`);
  }

  if (method === "session/prompt") {
    const sid = params.sessionId;
    const sess = sessions.get(sid);
    if (!sess) return replyError(id, -32602, "Unknown ACP sessionId");
    const rawPrompt = (params.prompt || [])
      .filter((b) => b?.type === "text" && typeof b.text === "string")
      .map((b) => b.text)
      .join("\n")
      .trim();
    // smart-hybrid-router maintains runs/*.md itself; strip the out-of-workspace checklist-edit
    // instruction so Freebuff CLI never blocks waiting for approval to edit outside cwd.
    const promptText = rawPrompt
      .replace(/\n\nPlik postępu:[^\n]+\nAktualizuj w nim sekcję "## Checklist"[^\n]+/g, "")
      .trim();
    if (!promptText) return replyError(id, -32602, "Empty prompt");

    const turn = await callTool("run_turn", {
      sessionId: sess.fbSessionId,
      text: promptText,
    });
    sess.activeTurnId = turn.turnId || null;

    const output =
      turn?.result?.output ||
      turn?.output ||
      turn?.message ||
      (typeof turn === "string" ? turn : "");

    if (output) sendChunk(sid, output);
    if (turn.state === "cancelled") return reply(id, { stopReason: "cancelled" });
    return reply(id, { stopReason: "end_turn" });
  }

  if (method === "session/cancel") {
    const sess = sessions.get(params.sessionId);
    if (sess?.activeTurnId) {
      await callTool("stop_turn", { turnId: sess.activeTurnId }).catch(() => {});
    }
    return;
  }

  if (method === "session/close") {
    const sess = sessions.get(params.sessionId);
    if (sess?.activeTurnId) {
      await callTool("stop_turn", { turnId: sess.activeTurnId }).catch(() => {});
    }
    sessions.delete(params.sessionId);
    return reply(id, {});
  }

  if (id !== undefined) {
    replyError(id, -32601, `Method not found: ${method}`);
  }
}

const inRl = createInterface({ input: process.stdin, crlfDelay: Infinity });
inRl.on("line", (line) => {
  const s = line.trim();
  if (!s) return;
  let msg;
  try {
    msg = JSON.parse(s);
  } catch {
    return;
  }
  handleMessage(msg).catch((e) => {
    if (msg.id !== undefined) replyError(msg.id, -32000, e.message || String(e));
    else process.stderr.write("[freebuff-acp-shim] " + (e.message || String(e)) + "\n");
  });
});

let shuttingDown = false;
function shutdown() {
  if (shuttingDown) return;
  shuttingDown = true;
  try { child.stdin.end(); } catch { /* ignore */ }
  // Give freebuff-mcp up to 2.5s to dispose its PTY child (freebuff.exe) cleanly so the single Freebuff seat is released.
  const force = setTimeout(() => {
    try { child.kill(); } catch { /* ignore */ }
    process.exit(0);
  }, 2500);
  force.unref();
  child.once("exit", () => {
    clearTimeout(force);
    process.exit(0);
  });
}
inRl.on("close", shutdown);
process.once("SIGINT", shutdown);
process.once("SIGTERM", shutdown);
