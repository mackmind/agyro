// Thin ACP stdio passthrough shim for Dirac Gemini Tier 1.
// Keeps smart-hybrid-router hot-reloadable without modifying server.mjs/acp-client.mjs.
// Zero external dependencies, clean Node ESM.

import { spawn } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { Readable } from 'node:stream';

// 1. Resolve paths from environment
const cliScript = process.env.DIRAC_CLI_SCRIPT || 'dirac-cli';

const diracDir = process.env.DIRAC_DIR ||
  path.join(os.homedir(), '.dirac-router');

// 2. Fail-fast: CLI script must exist
if (!fs.existsSync(cliScript)) {
  process.stderr.write(`[dirac-acp-shim] cli.mjs not found: ${cliScript}\n`);
  process.exit(127);
}

// 3. Fail-fast: DIRAC_API_KEY required when provider is gemini
if (process.env.DIRAC_PROVIDER === 'gemini' && !process.env.DIRAC_API_KEY) {
  process.stderr.write(
    '[dirac-acp-shim] Missing DIRAC_API_KEY (set GEMINI_API_KEY in user env)\n'
  );
  process.exit(78);
}

// 4. Auto-higiena: clean stale locks
function cleanStaleLocks(dir) {
  const logsDir = path.join(dir, 'data', 'logs');
  if (!fs.existsSync(logsDir)) return;

  for (const entry of fs.readdirSync(logsDir, { withFileTypes: true })) {
    if (!entry.name.endsWith('.lock')) continue;
    const lockDir = path.join(logsDir, entry.name);
    const ownerPath = path.join(lockDir, 'owner.json');

    let shouldRemove = false;

    if (!fs.existsSync(ownerPath)) {
      shouldRemove = true;
    } else {
      const stats = fs.statSync(ownerPath);
      if (stats.size === 0) {
        shouldRemove = true;
      } else {
        try {
          const owner = JSON.parse(fs.readFileSync(ownerPath, 'utf8'));
          const pid = owner && typeof owner.pid === 'number' ? owner.pid : null;
          if (pid === null || pid <= 0) {
            shouldRemove = true;
          } else {
            // Check if process is alive; EPERM means it exists, keep lock
            try {
              process.kill(pid, 0);
              // Process alive (no exception) -> do NOT remove
              continue;
            } catch (e) {
              if (e.code === 'ESRCH') {
                // Dead PID -> remove
                shouldRemove = true;
              } else if (e.code === 'EPERM') {
                // Process exists but we can't signal it -> keep lock
                continue;
              } else {
                // Other error -> non-fatal, try removal
                shouldRemove = true;
              }
            }
          }
        } catch (parseErr) {
          // Invalid JSON or no positive pid -> remove
          shouldRemove = true;
        }
      }
    }

    if (shouldRemove) {
      try {
        fs.rmSync(lockDir, { recursive: true, force: true });
      } catch (rmErr) {
        // Non-fatal: log and continue
        process.stderr.write(
          `[dirac-acp-shim] Warning: failed to remove stale lock ${lockDir}: ${rmErr.message}\n`
        );
      }
    }
  }
}

cleanStaleLocks(diracDir);

// 5. Ensure diracDir exists
fs.mkdirSync(diracDir, { recursive: true });

// 6. Prepare extra args (slice off first 2 args: node and script name; avoid duplicating '--acp')
const extraArgs = process.argv.slice(2);
const diracArgs = extraArgs.includes('--acp') ? [cliScript, ...extraArgs] : [cliScript, '--acp', ...extraArgs];

// 7. Localhost Gemini 4 schema & native-tools adapter (loopback 127.0.0.1:0 only).
// Strips FSM-exploding schema constraints (pattern/minimum/maximum/minItems/maxItems)
// that cause Gemini 4 HTTP 400 "too many states for serving", and enables Gemini-native
// server-side tools (urlContext, codeExecution) not yet wired upstream in dirac-cli.
const STRIP_SCHEMA_KEYS = new Set(['pattern', 'minimum', 'maximum', 'minItems', 'maxItems']);

function cleanSchema(node) {
  if (Array.isArray(node)) return node.map(cleanSchema);
  if (node && typeof node === 'object') {
    const out = {};
    for (const [k, v] of Object.entries(node)) {
      if (STRIP_SCHEMA_KEYS.has(k)) continue;
      out[k] = cleanSchema(v);
    }
    return out;
  }
  return node;
}

function parseExtraTools() {
  const raw = process.env.DIRAC_GEMINI_EXTRA_TOOLS ?? 'urlContext,codeExecution';
  return raw.split(',').map((s) => s.trim()).filter(Boolean);
}

async function startGeminiAdapter(upstreamBaseUrl) {
  const base = upstreamBaseUrl.replace(/\/+$/, '');
  const extraTools = parseExtraTools();
  const srv = http.createServer(async (req, res) => {
    try {
      const chunks = [];
      for await (const c of req) chunks.push(c);
      let body = Buffer.concat(chunks).toString('utf8');
      if (body && req.method === 'POST') {
        try {
          const j = JSON.parse(body);
          if (Array.isArray(j.tools)) {
            for (const t of j.tools) {
              if (Array.isArray(t.functionDeclarations)) {
                t.functionDeclarations = t.functionDeclarations.map((f) => ({
                  ...f,
                  ...(f.parameters ? { parameters: cleanSchema(f.parameters) } : {}),
                  ...(f.parametersJsonSchema ? { parametersJsonSchema: cleanSchema(f.parametersJsonSchema) } : {}),
                }));
              }
            }
            for (const toolName of extraTools) {
              if (!j.tools.some((t) => t && Object.prototype.hasOwnProperty.call(t, toolName))) {
                j.tools.push({ [toolName]: {} });
              }
            }
            if (extraTools.length) {
              j.toolConfig = j.toolConfig || {};
              j.toolConfig.includeServerSideToolInvocations = true;
            }
          }
          body = JSON.stringify(j);
        } catch { /* non-JSON body: pass through untouched */ }
      }
      const headers = { ...req.headers };
      delete headers.host;
      delete headers['content-length'];
      const ttfbMs = Number(process.env.DIRAC_UPSTREAM_TIMEOUT_MS) || 120000;
      const upstreamCtrl = new AbortController();
      const ttfbTimer = setTimeout(() => upstreamCtrl.abort(new Error(`TTFB timeout after ${ttfbMs}ms`)), ttfbMs);
      ttfbTimer.unref?.();
      let upstream;
      try {
        upstream = await fetch(base + req.url, {
          method: req.method,
          headers,
          body: body || undefined,
          signal: upstreamCtrl.signal,
        });
      } finally {
        clearTimeout(ttfbTimer);
      }
      const respHeaders = {};
      upstream.headers.forEach((v, k) => {
        if (k !== 'content-encoding' && k !== 'transfer-encoding' && k !== 'content-length') {
          respHeaders[k] = v;
        }
      });
      res.writeHead(upstream.status, respHeaders);
      if (upstream.body) {
        const nodeStream = Readable.fromWeb(upstream.body);
        nodeStream.on('error', (streamErr) => {
          try { if (!res.destroyed) res.destroy(streamErr); } catch { /* ignore */ }
        });
        res.on('error', () => {
          try { upstreamCtrl.abort(); } catch { /* ignore */ }
        });
        res.on('close', () => {
          if (!res.writableEnded) {
            try { upstreamCtrl.abort(); } catch { /* ignore */ }
          }
        });
        nodeStream.pipe(res);
      } else {
        res.end();
      }
    } catch (err) {
      if (!res.headersSent) res.writeHead(502, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ error: { code: 502, message: `[dirac-acp-shim] upstream error: ${err.message}` } }));
    }
  });
  await new Promise((resolve, reject) => {
    srv.once('error', reject);
    srv.listen(0, '127.0.0.1', resolve);
  });
  return { server: srv, url: `http://127.0.0.1:${srv.address().port}` };
}

// 8. Build environment for dirac CLI
const diracEnv = {
  ...process.env,
  DIRAC_DIR: diracDir,
  DIRAC_NO_AUTO_UPDATE: process.env.DIRAC_NO_AUTO_UPDATE || '1',
  DIRAC_NO_EMOJI: process.env.DIRAC_NO_EMOJI || '1',
};

let adapter = null;
const adapterDisabled = process.env.DIRAC_GEMINI_ADAPTER === '0';
if (process.env.DIRAC_PROVIDER === 'gemini' && !adapterDisabled) {
  const upstreamBase = process.env.DIRAC_BASE_URL || 'https://generativelanguage.googleapis.com';
  adapter = await startGeminiAdapter(upstreamBase);
  diracEnv.DIRAC_BASE_URL = adapter.url;
}

const closeAdapter = () => {
  try { adapter?.server?.close(); } catch { /* ignore */ }
};

// 9. Spawn dirac --acp with piped stdout (so we can mirror Proposed Plan tool_call
// payloads into agent_message_chunk when dirac runs in read-only 'plan' mode without
// emitting plain text), inherited stdin/stderr, and windowsHide.
const child = spawn(process.execPath, diracArgs, {
  stdio: ['pipe', 'pipe', 'inherit'],
  windowsHide: true,
  env: diracEnv,
});

child.stdin?.on('error', () => { /* ignore EPIPE on shutdown */ });
process.stdin.pipe(child.stdin);

function extractProposedPlanText(u) {
  const isPlanTool = /proposed\s*plan/i.test(String(u?.title || ''))
    || (u?.rawInput && u.rawInput.tool === 'respond' && (u.rawInput.operation === 'plan' || u.rawInput.operation === 'complete'));
  if (!isPlanTool) return '';
  if (typeof u.rawInput?.text === 'string' && u.rawInput.text.trim()) return u.rawInput.text;
  if (Array.isArray(u.content)) {
    const parts = [];
    for (const item of u.content) {
      if (typeof item?.text === 'string' && item.text.trim()) parts.push(item.text);
      else if (typeof item?.content?.text === 'string' && item.content.text.trim()) parts.push(item.content.text);
    }
    if (parts.length) return parts.join('\n');
  }
  if (typeof u.rawOutput === 'string' && u.rawOutput.trim()) return u.rawOutput;
  if (typeof u.rawOutput?.text === 'string' && u.rawOutput.text.trim()) return u.rawOutput.text;
  return '';
}

let stdoutBuf = '';
let currentSessionId = null;
let turnAgentText = '';
let pendingPlanText = '';

function resetTurnState() {
  turnAgentText = '';
  pendingPlanText = '';
}

function flushPendingPlanIfNeeded(sessionId) {
  const plan = pendingPlanText.trim();
  if (!plan) return;
  const agent = turnAgentText.trim();
  if (agent && agent.includes(plan)) return;
  const textToEmit = agent ? `\n\n${pendingPlanText}` : pendingPlanText;
  const synthetic = {
    jsonrpc: '2.0',
    method: 'session/update',
    params: {
      sessionId: sessionId || currentSessionId,
      update: {
        sessionUpdate: 'agent_message_chunk',
        content: { type: 'text', text: textToEmit },
      },
    },
  };
  process.stdout.write(JSON.stringify(synthetic) + '\n');
}

function handleStdoutLine(line, withNewline) {
  const suffix = withNewline ? '\n' : '';
  const trimmed = line.trim();
  if (!trimmed) {
    process.stdout.write(line + suffix);
    return;
  }
  let msg = null;
  try {
    msg = JSON.parse(trimmed);
  } catch {
    process.stdout.write(line + suffix);
    return;
  }

  // Track sessionId from session/new response
  if (msg.id !== undefined && !msg.method && typeof msg.result?.sessionId === 'string') {
    currentSessionId = msg.result.sessionId;
  }

  // Turn completion response (session/prompt): emit any buffered Proposed Plan
  // right before forwarding the response, then reset per-turn state.
  if (msg.id !== undefined && !msg.method && msg.result && typeof msg.result === 'object' && 'stopReason' in msg.result) {
    flushPendingPlanIfNeeded(currentSessionId);
    process.stdout.write(line + suffix);
    resetTurnState();
    return;
  }

  // Error response to a request (e.g. failed session/prompt): reset turn state so next turn starts clean.
  if (msg.id !== undefined && !msg.method && msg.error) {
    process.stdout.write(line + suffix);
    resetTurnState();
    return;
  }

  process.stdout.write(line + suffix);

  if (msg.method === 'session/update' && msg.params?.update) {
    if (typeof msg.params.sessionId === 'string') currentSessionId = msg.params.sessionId;
    const u = msg.params.update;
    if (u.sessionUpdate === 'agent_message_chunk' && u.content?.type === 'text' && typeof u.content.text === 'string') {
      turnAgentText += u.content.text;
    } else if (u.sessionUpdate === 'tool_call' || u.sessionUpdate === 'tool_call_update') {
      const planText = extractProposedPlanText(u);
      if (planText) pendingPlanText = planText;
    }
  }
}

child.stdout.setEncoding('utf8');
child.stdout.on('data', (chunk) => {
  stdoutBuf += chunk;
  let nl;
  while ((nl = stdoutBuf.indexOf('\n')) >= 0) {
    const line = stdoutBuf.slice(0, nl);
    stdoutBuf = stdoutBuf.slice(nl + 1);
    handleStdoutLine(line, true);
  }
});
child.stdout.on('end', () => {
  if (stdoutBuf) {
    handleStdoutLine(stdoutBuf, false);
    stdoutBuf = '';
  }
});

let exiting = false;
const forward = (sig) => {
  if (exiting) return;
  exiting = true;
  if (child.exitCode === null && child.signalCode === null) {
    if (process.platform === 'win32' && child.pid) {
      try {
        const tk = spawn('taskkill', ['/PID', String(child.pid), '/T', '/F'], {
          windowsHide: true, stdio: 'ignore', detached: true,
        });
        tk.unref?.();
      } catch { /* ignore */ }
    }
    try { child.kill(sig); } catch { /* ignore */ }
  }
  closeAdapter();
};
process.stdin.on('end', () => forward('SIGTERM'));
process.stdin.on('close', () => forward('SIGTERM'));
process.on('SIGINT', () => forward('SIGINT'));
process.on('SIGTERM', () => forward('SIGTERM'));

child.on('error', (err) => {
  closeAdapter();
  process.stderr.write(`[dirac-acp-shim] Spawn failed: ${err.message}\n`);
  process.exit(1);
});

child.on('exit', (code, signal) => {
  closeAdapter();
  if (signal) process.exit(1);
  process.exit(code ?? 0);
});