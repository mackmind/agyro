// ACP (Agent Client Protocol) JSON-RPC client for Command Code, with Return-and-Resume.
import { spawn } from 'node:child_process';
import path from 'node:path';
import os from 'node:os';
import { pathToFileURL } from 'node:url';
import { buildSanitizedEnv, isInside, isProtectedPath, loadImages, LIMIT_PATTERNS, LIMIT_TEXT_PATTERNS, classifyLimit, redactSecrets, collectSecretValues } from './config-loader.mjs';
import { buildAcpFileContext } from './context-pack.mjs';

// Shared safety rules (fail-open: the router must keep working when the file is absent).
let decideAcpPermission = null;
try {
  const agentsDir = process.env.AGYRO_AGENTS_DIR || process.env.SMART_ROUTER_AGENTS_DIR || path.join(os.homedir(), '.agents');
  const safetyRules = await import(pathToFileURL(path.join(agentsDir, 'tools', 'safety-rules.mjs')).href);
  if (typeof safetyRules.decideAcpPermission === 'function') decideAcpPermission = safetyRules.decideAcpPermission;
} catch { /* safety-rules.mjs not available on this host */ }

export { LIMIT_PATTERNS, LIMIT_TEXT_PATTERNS, classifyLimit, redactSecrets };

const KNOWN_SECRETS = new Set();
const MAX_KNOWN_SECRETS = 200;
function registerAcpSecrets(list) {
  for (const v of list || []) {
    if (KNOWN_SECRETS.size >= MAX_KNOWN_SECRETS) break;
    if (typeof v === 'string' && v.length >= 8) KNOWN_SECRETS.add(v);
  }
}
const log = (...a) => process.stderr.write('[acp] ' + redactSecrets(a.join(' '), [...KNOWN_SECRETS]) + '\n');
const MARKER = '[WYMAGANA DECYZJA SUBAGENTA]';
export const PERMISSION_POLICIES = ['turbo', 'edits_only', 'ask'];
const SAFE_KINDS = new Set(['read', 'edit', 'write', 'create', 'patch', 'delete', 'search', 'think', 'fetch', 'execute', 'shell', 'bash', 'command', 'terminal', 'other']);
const EDITS_ONLY_KINDS = new Set(['read', 'edit', 'write', 'create', 'patch', 'search', 'think', 'fetch']);
const READ_ONLY_KINDS = new Set(['read', 'search', 'think']);
const EXEC_KINDS = new Set(['execute', 'shell', 'bash', 'command', 'terminal', 'other']);
const FILE_SYNONYM_MAP = { create: 'edit', patch: 'edit' };
const CMD_SYNONYM_MAP = { shell: 'execute', bash: 'execute', command: 'execute', terminal: 'execute' };
const SECRET_READ_ALLOW = new Set(['.env.example', '.env.sample', '.env.template', '.env.dist']);
const TOS_READ_MARKERS = ['mcp_oauth_tokens.json', 'antigravity_csrf_token', 'appdata/local/programs/antigravity', 'app.asar'];
const DEFAULT_ACP_TIMEOUT_MS = 900000; // 15 min soft ceiling (auto-extended while active)
const DEFAULT_MONITOR_INTERVAL_MS = 120000; // 2 min heartbeat

function isSensitiveReadPath(absPath) {
  const norm = String(absPath || '').replace(/\\/g, '/').toLowerCase();
  if (TOS_READ_MARKERS.some((m) => norm.includes(m))) return true;
  if (norm.includes('/.ssh/') || norm.includes('/.aws/') || norm.endsWith('/.git-credentials')) return true;
  const base = norm.slice(norm.lastIndexOf('/') + 1);
  if (base === '.env' || (/^\.env\./.test(base) && !SECRET_READ_ALLOW.has(base))) return true;
  if (/(\.pem|\.key|id_rsa|id_ed25519)$/.test(base)) return true;
  return false;
}

function isSessionProgressPath(absPath, s, isReadOnlyKind = false) {
  if (!s?.progressPath) return false;
  const target = path.resolve(absPath).toLowerCase();
  const exact = path.resolve(s.progressPath).toLowerCase();
  if (target === exact) return true;
  if (isReadOnlyKind) {
    const dir = path.dirname(exact);
    if (target === dir || isInside(target, dir)) return true;
  }
  return false;
}

function normalizeSafetyParams(params) {
  const tc = params?.toolCall;
  if (!tc || typeof tc !== 'object') return params;
  const k = String(tc.kind || '').toLowerCase();
  const mapped = FILE_SYNONYM_MAP[k] || CMD_SYNONYM_MAP[k];
  if (!mapped) return params;
  return { ...params, toolCall: { ...tc, kind: mapped } };
}

function normalizePermissionPolicy(policy) {
  return PERMISSION_POLICIES.includes(policy) ? policy : 'turbo';
}

// A limit phrase only counts as a mid-run abort when it is the *point* of a short
// message, not a passing mention inside a long answer or a code block.
const LIMIT_ECHO_MAX_CHARS = 400;
const LIMIT_ECHO_TAIL_CHARS = 240;

export const EFFORT_LADDER = ['ultra', 'max', 'xhigh', 'high', 'medium', 'low'];

// Build the effort cascade: requested level first, then fallback-order levels below it, then remaining lower levels.
function effortCandidates(reasoningEffort, engine) {
  const order = engine.effortFallbackOrder || [];
  if (reasoningEffort === 'off') return ['off'];
  if (!reasoningEffort || reasoningEffort === 'max') return order.length ? order : ['max', 'xhigh', 'high'];
  const idx = EFFORT_LADDER.indexOf(reasoningEffort);
  if (idx < 0) return [reasoningEffort];
  const below = EFFORT_LADDER.slice(idx + 1);
  const preferred = order.filter((lv) => below.includes(lv));
  const remaining = below.filter((lv) => !preferred.includes(lv));
  return [reasoningEffort, ...preferred, ...remaining];
}

export const pausedSessions = new Map(); // sessionId -> session
const allSessions = new Set();

const ttlTimer = setInterval(() => {
  const now = Date.now();
  for (const [id, s] of pausedSessions) {
    if (s.expiresAt && s.expiresAt < now) { log('session expired', id); pausedSessions.delete(id); kill(s); }
  }
}, 30000);
ttlTimer.unref();

function killTreeForce(pid) {
  if (!pid || pid <= 0) return;
  if (process.platform === 'win32') {
    try {
      const tk = spawn('taskkill', ['/PID', String(pid), '/T', '/F'], {
        windowsHide: true, stdio: 'ignore', detached: true,
      });
      tk.unref?.();
    } catch { /* process already exited */ }
  } else {
    try { process.kill(pid, 'SIGKILL'); } catch { /* ignore */ }
  }
}

function kill(s, { graceful = true } = {}) {
  if (s.killed) return;
  s.killed = true;
  if (s.keepAliveIdleTimer) { clearTimeout(s.keepAliveIdleTimer); s.keepAliveIdleTimer = null; }
  if (s.stallTimer) { clearTimeout(s.stallTimer); s.stallTimer = null; }
  if (s.monitorTimer) { clearInterval(s.monitorTimer); s.monitorTimer = null; }
  if (s.abortCleanup) { try { s.abortCleanup(); } catch { /* ignore */ } s.abortCleanup = null; }
  allSessions.delete(s);
  const child = s.child;
  if (!child || child.exitCode != null || child.signalCode != null) return;
  if (graceful && child.pid) {
    if (s.id) {
      try {
        child.stdin?.write?.(JSON.stringify({ jsonrpc: '2.0', method: 'session/cancel', params: { sessionId: s.id } }) + '\n');
      } catch { /* ignore */ }
    }
    try { child.stdin?.end?.(); } catch { /* ignore */ }
    const engineName = String(s.route?.engine || s.acpCfg?.engine || '').toLowerCase();
    const graceMs = engineName === 'freebuff' ? 2500 : 1500;
    const pid = child.pid;
    const forceTimer = setTimeout(() => {
      if (child.exitCode == null && child.signalCode == null) {
        killTreeForce(pid);
        try { child.kill(); } catch { /* ignore */ }
      }
    }, graceMs);
    forceTimer.unref?.();
    child.once?.('exit', () => clearTimeout(forceTimer));
  } else {
    try { child.stdin?.end?.(); } catch { /* ignore */ }
    killTreeForce(child.pid);
    try { child.kill(); } catch { /* ignore */ }
  }
}

// Every string that leaves this module goes through here first.
function safe(s, text) {
  return redactSecrets(text, s?.secrets || []);
}

export function cancelPausedSession(sessionId) {
  if (!sessionId) return false;
  const s = pausedSessions.get(sessionId);
  if (!s) return false;
  pausedSessions.delete(sessionId);
  kill(s);
  return true;
}

export function shutdownAllSessions() {
  for (const s of [...allSessions]) kill(s);
  pausedSessions.clear();
}

function send(s, obj) {
  try { s.child.stdin.write(JSON.stringify(obj) + '\n'); } catch (e) { log('write failed', e.message); }
}

function request(s, method, params) {
  const id = s.nextId++;
  return new Promise((res, rej) => {
    s.pending.set(id, { res, rej });
    send(s, { jsonrpc: '2.0', id, method, params });
  });
}

function armMonitor(s) {
  if (s.monitorTimer) { clearInterval(s.monitorTimer); s.monitorTimer = null; }
  const intervalMs = s.monitorIntervalMs;
  if (!intervalMs || intervalMs <= 0) return;
  s.monitorTimer = setInterval(() => {
    if (!s.started || s.pausedReq || s.settled) return;
    const now = Date.now();
    emitProgress(s, {
      type: 'monitor',
      elapsedMs: now - (s.startedAt || now),
      idleMs: now - (s.lastActivityAt || now),
      chars: s.text.length,
      toolsCount: s.tools.length,
      runningTools: s.runningTools ? s.runningTools.size : 0,
    });
  }, intervalMs);
  s.monitorTimer.unref?.();
}

function armOutcome(s, timeoutMs) {
  return new Promise((resolve) => {
    // Re-armed on resume: the session settles more than once by design.
    s.settled = false;
    s.settle = (r) => {
      if (s.settled) return;
      s.settled = true;
      if (s.timer) clearTimeout(s.timer);
      if (s.stallTimer) clearTimeout(s.stallTimer);
      if (s.monitorTimer) clearInterval(s.monitorTimer);
      s.timer = null; s.stallTimer = null; s.monitorTimer = null; s.settle = null;
      resolve(r);
    };
    const ms = Number(timeoutMs);
    if (!Number.isFinite(ms) || ms <= 0) return;
    const hardCapMs = Number(s.hardTimeoutCapMs) > 0
      ? Number(s.hardTimeoutCapMs)
      : (ms >= 5000 ? Math.max(ms * 2, 1800000) : ms);
    const armWindow = (windowMs) => {
      s.timer = setTimeout(() => {
        if (s.settled || s.pausedReq) return;
        const now = Date.now();
        const elapsedMs = now - (s.startedAt || now);
        const idleMs = now - (s.lastActivityAt || now);
        const activeWindowMs = Math.min(60000, s.stallTimeoutMs > 0 ? s.stallTimeoutMs : 60000);
        const isActivelyWorking = s.started && (
          (s.runningTools && s.runningTools.size > 0) || idleMs <= activeWindowMs
        );
        if (ms >= 5000 && isActivelyWorking && elapsedMs < hardCapMs) {
          const remainingMs = Math.max(1000, Math.min(ms, hardCapMs - elapsedMs));
          emitProgress(s, {
            type: 'monitor_extend',
            elapsedMs,
            idleMs,
            extendMs: remainingMs,
            hardCapMs,
            chars: s.text.length,
            toolsCount: s.tools.length,
          });
          armWindow(remainingMs);
          return;
        }
        s.settle?.({
          status: 'error', reasonType: 'timeout', error: `timeout after ${Math.round(elapsedMs)}ms (limit ${ms}ms)`,
          partialText: s.text.trim(), tools: [...s.tools],
        });
        pausedSessions.delete(s.id);
        kill(s);
      }, windowMs);
    };
    armWindow(ms);
  });
}

// Inactivity watchdog: re-armed on every session/update, suspended while paused (Return-and-Resume).
// While a tool/script is actively executing (s.runningTools.size > 0), extends the stall window to
// at least 5 minutes so long-running builds/tests/scripts are not prematurely terminated.
function armStall(s) {
  if (s.stallTimer) { clearTimeout(s.stallTimer); s.stallTimer = null; }
  const baseMs = s.stallTimeoutMs;
  if (!baseMs || baseMs <= 0) return;
  const toolRunning = s.runningTools && s.runningTools.size > 0;
  const ms = toolRunning ? Math.max(baseMs * 3, 300000) : baseMs;
  s.stallTimer = setTimeout(() => {
    s.stallTimer = null;
    if (!s.started || s.pausedReq) return;
    const idleMs = Date.now() - (s.lastActivityAt || Date.now());
    emitProgress(s, { type: 'stall', idleMs, chars: s.text.length, tools: [...s.tools] });
    s.settle?.({
      status: 'error', reasonType: 'stall',
      error: `stall timeout (no activity for ${baseMs}ms${toolRunning ? `, tool/script execution window extended to ${ms}ms` : ''})`,
      partialText: s.text.trim(), tools: [...s.tools],
    });
    pausedSessions.delete(s.id);
    kill(s);
  }, ms);
  s.stallTimer.unref?.();
}

function emitProgress(s, event) {
  if (typeof s.onProgress !== 'function') return;
  try { s.onProgress(event); } catch (e) { log('onProgress failed:', e.message); }
}

function withProgress(s, result) {
  return { ...result, partialText: s.text.trim(), tools: [...s.tools] };
}

function toolPaths(params) {
  const tc = params.toolCall || {};
  const ri = tc.rawInput || {};
  const out = [];
  if (Array.isArray(tc.locations)) {
    for (const loc of tc.locations) {
      if (loc?.path) out.push(String(loc.path));
    }
  }
  for (const cand of [ri.file_path, ri.path, ri.filePath]) {
    if (cand && !out.includes(String(cand))) out.push(String(cand));
  }
  return out;
}

function toolPath(params) {
  return toolPaths(params)[0] || null;
}

function commandReferencesBlockedPath(params, blockedWritePaths = []) {
  if (!Array.isArray(blockedWritePaths) || !blockedWritePaths.length) return false;
  const rawCmd = `${params.toolCall?.title || ''} ${JSON.stringify(params.toolCall?.rawInput || '')}`.toLowerCase();
  const cmdNorm = rawCmd.replace(/\\\\/g, '/').replace(/\\/g, '/');
  const homeNorm = os.homedir().toLowerCase().replace(/\\/g, '/').replace(/\/+$/, '');
  for (const bp of blockedWritePaths) {
    const norm = String(bp || '').toLowerCase().replace(/\\/g, '/').replace(/\/+$/, '');
    if (!norm) continue;
    if (cmdNorm.includes(norm)) return true;
    if (homeNorm && norm.startsWith(homeNorm + '/')) {
      const rel = norm.slice(homeNorm.length + 1);
      if (rel && (cmdNorm.includes(`~/${rel}`) || cmdNorm.includes(`$home/${rel}`) || cmdNorm.includes(`%userprofile%/${rel}`))) {
        return true;
      }
    }
  }
  return false;
}

function formatPermission(params) {
  const tc = params.toolCall || {};
  const opts = (params.options || []).map((o) => `  - ${o.optionId} (${o.name}, ${o.kind})`).join('\n');
  const p = toolPath(params);
  return `Agent prosi o zgodę na akcję: ${tc.title || tc.kind || 'tool'}${p ? ` [ścieżka: ${p}]` : ''}.\nOpcje:\n${opts}\nOdpowiedz: "allow" / "reject" lub podaj optionId.`;
}

function formatQuestion(method, params) {
  const q = params.question ?? params.message ?? params.prompt ?? params.questions ?? params;
  let txt = typeof q === 'string' ? q : JSON.stringify(q);
  if (txt.length > 3000) txt = txt.slice(0, 3000) + '…';
  return `(${method}) ${txt}`;
}

function pause(s, msg, question, pauseReason = null) {
  if (!s.id) s.id = `pre-init-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`;
  s.pausedReq = msg;
  if (s.stallTimer) { clearTimeout(s.stallTimer); s.stallTimer = null; }
  if (s.monitorTimer) { clearInterval(s.monitorTimer); s.monitorTimer = null; }
  s.expiresAt = Date.now() + (s.acpCfg.sessionTtlMs || 900000);
  pausedSessions.set(s.id, s);
  emitProgress(s, { type: 'paused', reason: pauseReason || 'agent_request' });
  s.settle?.({
    status: 'needs_decision', sessionId: s.id, pauseReason: pauseReason || 'agent_request',
    message: `${MARKER}: (session_id: ${s.id}) ${question}\nAby kontynuować wywołaj delegate_smart_task z resume_session_id="${s.id}" i decision_reply=<decyzja>.`,
  });
}

function handleAgentRequest(s, msg) {
  const { method, params = {} } = msg;
  if (method === 'session/request_permission') {
    const opts = params.options || [];
    const policy = normalizePermissionPolicy(s.permissionPolicy);
    // Shared safety-rules run first and always win over the permission policy.
    const safety = decideAcpPermission ? decideAcpPermission(normalizeSafetyParams(params)) : { decision: 'allow' };
    if (safety.decision === 'deny') {
      // Hard block: reject in ACP immediately, never pause and never allow.
      const rejectOpt = opts.find((o) => o.kind === 'reject_once') || opts.find((o) => String(o.kind).startsWith('reject'));
      const result = rejectOpt
        ? { outcome: { outcome: 'selected', optionId: rejectOpt.optionId } }
        : { outcome: { outcome: 'cancelled' } };
      send(s, { jsonrpc: '2.0', id: msg.id, result });
      return;
    }
    if (safety.decision === 'force_ask') {
      return pause(s, msg, formatPermission(params) + '\n[safety-rules] ' + safety.reason, `safety-rules: ${safety.reason}`);
    }
    const allow = (s.allowEdits && policy === 'turbo')
      ? (opts.find((o) => o.kind === 'allow_always') || opts.find((o) => o.kind === 'allow_once'))
      : opts.find((o) => o.kind === 'allow_once');
    const rawKind = params.toolCall?.kind;
    const normKind = typeof rawKind === 'string' ? rawKind.trim().toLowerCase() : rawKind;
    // Vibe ACP sometimes omits toolCall.kind: treat it as 'other' in turbo edit mode so
    // normal in-cwd actions don't stall, while path/blocked-path checks stay enforced.
    const kind = (normKind === undefined || normKind === null || normKind === '')
      && s.allowEdits && policy === 'turbo' ? 'other' : normKind;
    let allowedKinds;
    if (!s.allowEdits) allowedKinds = READ_ONLY_KINDS;
    else if (policy === 'turbo') allowedKinds = SAFE_KINDS;
    else if (policy === 'edits_only') allowedKinds = EDITS_ONLY_KINDS;
    else allowedKinds = READ_ONLY_KINDS;
    let safe = Boolean(allow && allowedKinds.has(kind));
    let pauseReason = null;
    if (!allow) pauseReason = 'no_allow_option';
    else if (!allowedKinds.has(kind)) pauseReason = `disallowed_kind:${rawKind || 'empty'} (policy=${policy}, allowEdits=${s.allowEdits})`;
    if (safe) {
      const isReadOnlyKind = READ_ONLY_KINDS.has(kind);
      for (const p of toolPaths(params)) {
        const abs = path.resolve(s.cwd, p);
        if (!s.allowProtected && isProtectedPath(abs, s.acpCfg.blockedWritePaths)) {
          if (!(isReadOnlyKind && policy === 'turbo' && !isSensitiveReadPath(abs))) {
            safe = false; pauseReason = `protected_path:${p}`; break;
          }
        }
        if (isSessionProgressPath(abs, s, isReadOnlyKind)) continue;
        if (!isInside(abs, s.cwd)) {
          if (isReadOnlyKind && policy === 'turbo') {
            if (isSensitiveReadPath(abs)) { safe = false; pauseReason = `sensitive_read:${p}`; break; }
            continue;
          }
          safe = false; pauseReason = `outside_cwd:${p}`; break;
        }
      }
    }
    if (safe && !s.allowProtected && EXEC_KINDS.has(kind)) {
      if (commandReferencesBlockedPath(params, s.acpCfg.blockedWritePaths)) {
        safe = false;
        pauseReason = 'blocked_cmd_path';
      }
    }
    if (safe) {
      send(s, { jsonrpc: '2.0', id: msg.id, result: { outcome: { outcome: 'selected', optionId: allow.optionId } } });
      return;
    }
    const reasonSuffix = pauseReason ? `\n[powód: ${pauseReason}]` : '';
    return pause(s, msg, formatPermission(params) + reasonSuffix, pauseReason);
  }
  if (/ask|question|user|input|elicit/i.test(method)) return pause(s, msg, formatQuestion(method, params), `agent_question:${method}`);
  send(s, { jsonrpc: '2.0', id: msg.id, error: { code: -32601, message: `Method not supported: ${method}` } });
}

function extractPlanToolText(u) {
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

function collect(s, msg) {
  const u = msg.params?.update;
  if (!u) return;
  switch (u.sessionUpdate) {
    case 'heartbeat':
      // Liveness signal from non-streaming shims (Perch, Freebuff): resets stall watchdog without polluting output text.
      s.lastActivityAt = Date.now();
      break;
    case 'agent_thought_chunk':
      s.runningTools.clear();
      break;
    case 'agent_message_chunk':
      s.runningTools.clear();
      if (u.content?.type === 'text' && typeof u.content.text === 'string') {
        const before = s.text.length;
        s.text += u.content.text;
        const crossed = Math.floor(before / 2000) < Math.floor(s.text.length / 2000);
        if (crossed) {
          emitProgress(s, { type: 'text', chars: s.text.length });
          // Rolling checkpoint so a crash or handoff never loses the agent's output.
          emitProgress(s, { type: 'checkpoint', chars: s.text.length, tail: s.text.slice(-1500), tools: [...s.tools] });
        }
        // A provider limit reported as chat text instead of an error: stop now
        // rather than burn the whole stall window waiting on a dead stream.
        // Judged strictly — the agent's own prose mentions limits all the time.
        if (s.text.length <= LIMIT_ECHO_MAX_CHARS) {
          const kind = classifyLimit(s.text.slice(-LIMIT_ECHO_TAIL_CHARS), { strict: true });
          if (kind) {
            emitProgress(s, { type: 'limit', limitKind: kind, chars: s.text.length });
            s.settle?.(withProgress(s, {
              status: 'error', reasonType: 'limit', limitKind: kind,
              error: `${kind} reported in agent output: ${safe(s, s.text.trim().slice(-240))}`,
            }));
            pausedSessions.delete(s.id);
            kill(s);
          }
        }
      }
      break;
    case 'tool_call': {
      const tid = u.toolCallId || `tool-${s.tools.length + 1}`;
      if (u.status === 'completed' || u.status === 'failed') s.runningTools.delete(tid);
      else s.runningTools.add(tid);
      s.tools.push(u.title || u.kind || 'tool');
      const planText = extractPlanToolText(u);
      if (planText) s.planFallbackText = planText;
      emitProgress(s, { type: 'tool', title: u.title || u.kind || 'tool' });
      break;
    }
    case 'tool_call_update': {
      const tid = u.toolCallId;
      if (tid) {
        if (u.status === 'completed' || u.status === 'failed') s.runningTools.delete(tid);
        else if (u.status === 'in_progress' || u.status === 'pending') s.runningTools.add(tid);
      }
      const planText = extractPlanToolText(u);
      if (planText) s.planFallbackText = planText;
      break;
    }
    case 'usage_update': {
      if (Number.isFinite(Number(u.used))) s.usageUsed = Number(u.used);
      if (Number.isFinite(Number(u.size))) s.usageSize = Number(u.size);
      break;
    }
    default:
  }
}

function onLine(s, line) {
  const t = line.trim();
  if (!t) return;
  let msg;
  try { msg = JSON.parse(t); } catch { log('non-JSON stdout:', t.slice(0, 120)); return; }
  if (msg.id !== undefined && typeof msg.method === 'string') return handleAgentRequest(s, msg);
  if (msg.id !== undefined) {
    const p = s.pending.get(msg.id);
    if (!p) return;
    s.pending.delete(msg.id);
    if (msg.error) p.rej(new Error(msg.error.message || JSON.stringify(msg.error)));
    else p.res(msg.result);
    return;
  }
  if (msg.method === 'session/update') { s.lastActivityAt = Date.now(); collect(s, msg); armStall(s); }
}

function pickMode(ns, wanted) {
  const avail = ns?.modes?.availableModes || [];
  const w = String(wanted || '').toLowerCase();
  const hit = avail.find((m) => String(m.id).toLowerCase() === w) ||
    avail.find((m) => String(m.id).toLowerCase().includes(w.includes('plan') ? 'plan' : 'accept'));
  return hit?.id || wanted;
}

function spawnArgs(engineCfg) {
  const rest = Array.isArray(engineCfg.args)
    ? engineCfg.args
    : (engineCfg.extraArgs ? ['acp', ...engineCfg.extraArgs] : []);
  return [engineCfg.cliScript, ...rest];
}

export function runAcp({
  route, acpCfg, engineCfg, task, cwd, allowEdits, allowProtected, filePaths, imagePaths = [],
  reasoningEffort = 'max', contextWindow = 'max', stallTimeoutMs = 90000, onProgress = null,
  extraSecrets = [], mcpServers = [], permissionPolicy = null, progressPath = null,
  fileContextMode = 'auto', tier = 'auto', engineName = '',
  monitorIntervalMs = DEFAULT_MONITOR_INTERVAL_MS, hardTimeoutCapMs = null,
  externalSignal = null, keepAlive = false,
}) {
  const engine = engineCfg || acpCfg;
  const rawPolicy = (permissionPolicy && permissionPolicy !== 'inherit')
    ? permissionPolicy
    : ((engine?.permissionPolicy && engine.permissionPolicy !== 'inherit')
      ? engine.permissionPolicy
      : acpCfg?.permissionPolicy);
  const effectivePermissionPolicy = normalizePermissionPolicy(rawPolicy);
  const rawTimeout = route.timeoutMs !== undefined ? route.timeoutMs : (engine.timeoutMs !== undefined ? engine.timeoutMs : DEFAULT_ACP_TIMEOUT_MS);
  const timeoutMs = Number(rawTimeout);
  const effectiveStallMs = stallTimeoutMs === 0 ? 0 : Math.max(stallTimeoutMs, Number(engine.stallTimeoutMs) || 0);
  let child;
  try {
    child = spawn(engine.nodePath, spawnArgs(engine), {
      cwd, env: buildSanitizedEnv(engine, route), windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'],
    });
  } catch (e) {
    return Promise.resolve({ status: 'error', fatal: true, error: `spawn failed: ${e.message}`, partialText: '', tools: [] });
  }
  const s = {
    id: null, child, nextId: 1, pending: new Map(), buf: '', text: '', planFallbackText: '', tools: [], runningTools: new Set(), route, cwd, acpCfg: engine,
    allowEdits, allowProtected, permissionPolicy: effectivePermissionPolicy, progressPath: progressPath ? path.resolve(progressPath) : null,
    settle: null, timer: null, pausedReq: null, expiresAt: 0, keepAliveIdleTimer: null,
    started: false, startedAt: Date.now(), stderr: '', modelApplied: false, timeoutMs,
    hardTimeoutCapMs: Number(hardTimeoutCapMs) > 0 ? Number(hardTimeoutCapMs) : (Number(route.hardTimeoutCapMs) || Number(engine.hardTimeoutCapMs) || null),
    stallTimeoutMs: effectiveStallMs, monitorIntervalMs: Number(monitorIntervalMs) >= 0 ? Number(monitorIntervalMs) : DEFAULT_MONITOR_INTERVAL_MS,
    onProgress, stallTimer: null, monitorTimer: null, lastActivityAt: Date.now(),
    secrets: [...new Set([...collectSecretValues([...(engine.stripSecrets || []), ...(acpCfg.stripSecrets || []), ...Object.values(engine.passEnvMap || {}), ...Object.values(acpCfg.passEnvMap || {})]), ...(extraSecrets || [])])],
  };
  registerAcpSecrets(s.secrets);
  allSessions.add(s);
  if (externalSignal) {
    const onAbort = () => {
      if (s.settled) return;
      s.settle?.(withProgress(s, { status: 'error', reasonType: 'cancelled', error: 'cancelled by caller' }));
      pausedSessions.delete(s.id);
      kill(s, { graceful: true });
    };
    if (externalSignal.aborted) {
      onAbort();
      return Promise.resolve({ status: 'error', reasonType: 'cancelled', error: 'cancelled by caller', partialText: '', tools: [] });
    }
    externalSignal.addEventListener('abort', onAbort, { once: true });
    s.abortCleanup = () => externalSignal.removeEventListener('abort', onAbort);
  }
  child.stdout.setEncoding('utf8');
  child.stdout.on('data', (d) => {
    s.buf += d;
    let i;
    while ((i = s.buf.indexOf('\n')) >= 0) { const line = s.buf.slice(0, i); s.buf = s.buf.slice(i + 1); onLine(s, line); }
  });
  child.stderr.setEncoding('utf8');
  child.stderr.on('data', (d) => {
    const chunk = String(d);
    s.stderr = (s.stderr + chunk).slice(-1500);
    if (!LIMIT_PATTERNS.test(chunk)) return;
    if (!s.started || s.pausedReq) return;
    const kind = classifyLimit(chunk) || 'limit';
    const snippet = safe(s, chunk.replace(/\s+/g, ' ').trim().slice(-300));
    emitProgress(s, { type: 'limit', limitKind: kind, chars: s.text.length });
    s.settle?.(withProgress(s, { status: 'error', reasonType: 'limit', limitKind: kind, error: `limit/quota detected in stderr: ${snippet}` }));
    pausedSessions.delete(s.id);
    kill(s);
  });
  child.on('error', (e) => s.settle?.(withProgress(s, { status: 'error', fatal: true, error: `spawn error: ${safe(s, e.message)}` })));
  child.on('exit', (code) => {
    allSessions.delete(s);
    for (const p of s.pending.values()) p.rej(new Error('ACP process exited'));
    s.pending.clear();
    pausedSessions.delete(s.id);
    if (s.settled) return;
    const tail = safe(s, s.stderr.trim().slice(-300));
    const reasonType = LIMIT_PATTERNS.test(tail) ? 'limit' : 'error';
    const limitKind = reasonType === 'limit' ? (classifyLimit(tail) || 'limit') : undefined;
    s.settle?.(withProgress(s, { status: 'error', fatal: !s.started, reasonType, limitKind, error: `ACP process exited (code ${code}). ${tail}` }));
  });

  const outcome = armOutcome(s, timeoutMs);
  (async () => {
    try {
      await request(s, 'initialize', { protocolVersion: 1, clientCapabilities: {}, clientInfo: { name: 'agyro', version: '3.2.0' } });
      let ns;
      const desiredMcp = engine.supportsMcp === false ? [] : (Array.isArray(mcpServers) && mcpServers.length ? mcpServers : []);
      try {
        ns = await request(s, 'session/new', { cwd, mcpServers: desiredMcp });
      } catch (eMcp) {
        if (s.settled) return;
        if (desiredMcp.length) {
          log('session/new with mcpServers failed, retrying with []:', eMcp.message);
          ns = await request(s, 'session/new', { cwd, mcpServers: [] });
        } else {
          throw eMcp;
        }
      }
      s.id = ns.sessionId;
      try { await request(s, 'session/set_config_option', { sessionId: s.id, configId: 'model', value: route.model }); s.modelApplied = true; }
      catch (e1) {
        try { await request(s, 'session/set_model', { sessionId: s.id, modelId: route.model }); s.modelApplied = true; }
        catch (e2) { log('model select unsupported:', e1.message, '|', e2.message); }
      }
      const modeId = pickMode(ns, allowEdits ? engine.defaultPermissionMode : engine.readOnlyPermissionMode);
      try { await request(s, 'session/set_mode', { sessionId: s.id, modeId }); } catch (e) { log('set_mode non-fatal:', e.message); }
      let appliedEffort = null;
      if (engine.effortConfigId) {
        const candidates = effortCandidates(reasoningEffort, engine);
        for (const value of candidates) {
          try {
            await request(s, 'session/set_config_option', { sessionId: s.id, configId: engine.effortConfigId, value });
            appliedEffort = value;
            break;
          } catch (e) { log('effort', value, 'unsupported:', e.message); }
        }
        if (!appliedEffort) log('effort: no supported level from', candidates.join(','));
      }
      let appliedContextWindow = null;
      if (engine.contextWindowConfigId) {
        const value = contextWindow === 'max' ? (engine.defaultContextWindow || '1m') : contextWindow;
        try {
          await request(s, 'session/set_config_option', { sessionId: s.id, configId: engine.contextWindowConfigId, value });
          appliedContextWindow = value;
        } catch (e) { log('context window', value, 'non-fatal:', e.message); }
      }
      s.appliedEffort = appliedEffort;
      s.appliedContextWindow = appliedContextWindow;
      s.started = true;
      s.startedAt = Date.now();
      s.lastActivityAt = Date.now();
      armStall(s);
      armMonitor(s);
      const acpFiles = buildAcpFileContext({
        filePaths, cwd, mode: fileContextMode, tier, engineName: engineName || route?.engine || '',
      });
      if (acpFiles.stats.outlinedFiles > 0) {
        emitProgress(s, { type: 'context_pack', ...acpFiles.stats });
      }
      const files = acpFiles.text;
      const { images, notes } = loadImages(imagePaths, cwd);
      const noteText = notes.length ? `\n\n(Uwagi o obrazach: ${notes.join('; ')})` : '';
      const promptText = task + files + noteText;
      let prompt;
      if (images.length && engine.engine !== 'perch') {
        prompt = [
          { type: 'text', text: promptText },
          ...images.map((img) => ({ type: 'image', mimeType: img.mimeType, data: img.data })),
        ];
      } else if (images.length && engine.engine === 'perch') {
        prompt = [{ type: 'text', text: promptText + `\n\n(Obrazy: ${images.map((i) => i.path).join(', ')} — shim Perch jest tekstowy; potraktuj te ścieżki jako referencje.)` }];
      } else {
        prompt = [{ type: 'text', text: promptText }];
      }
      request(s, 'session/prompt', { sessionId: s.id, prompt })
        .then(() => {
          const trimmedText = s.text.trim();
          const trimmedPlan = s.planFallbackText.trim();
          const trimmed = trimmedText
            ? (trimmedPlan && !trimmedText.includes(trimmedPlan) ? `${trimmedText}\n\n${trimmedPlan}` : trimmedText)
            : trimmedPlan;
          const text = trimmed || (s.tools.length ? `(brak tekstu; wykonane narzędzia: ${s.tools.join(', ')})` : '');
          pausedSessions.delete(s.id);
          if (!text) {
            const isLimitish = trimmed.length < 400 && LIMIT_PATTERNS.test(trimmed);
            const limitKind = isLimitish ? (classifyLimit(trimmed, { strict: true }) || 'limit') : undefined;
            s.settle?.(withProgress(s, isLimitish
              ? { status: 'error', reasonType: 'limit', limitKind, error: `${limitKind} detected in output: ${safe(s, trimmed.slice(-300))}` }
              : { status: 'error', error: 'empty ACP response' }));
            return kill(s);
          }
          if (keepAlive && s.id && child.exitCode == null && child.signalCode == null) {
            const idleTimer = setTimeout(() => { if (!s.killed) kill(s, { graceful: true }); }, 120_000);
            idleTimer.unref?.();
            s.keepAliveIdleTimer = idleTimer;
            const liveSession = {
              sessionId: s.id,
              promptFollowUp: (followUpText, opts = {}) => promptExistingAcpSession(s, followUpText, opts),
              close: ({ graceful = true } = {}) => {
                if (s.keepAliveIdleTimer) { clearTimeout(s.keepAliveIdleTimer); s.keepAliveIdleTimer = null; }
                kill(s, { graceful });
              },
            };
            s.settle?.({ status: 'ok', text, modelApplied: s.modelApplied, appliedEffort: s.appliedEffort, appliedContextWindow: s.appliedContextWindow, usageUsed: s.usageUsed || 0, usageSize: s.usageSize || 0, partialText: trimmed, tools: [...s.tools], liveSession });
            return;
          }
          s.settle?.({ status: 'ok', text, modelApplied: s.modelApplied, appliedEffort: s.appliedEffort, appliedContextWindow: s.appliedContextWindow, usageUsed: s.usageUsed || 0, usageSize: s.usageSize || 0, partialText: trimmed, tools: [...s.tools] });
          kill(s);
        })
        .catch((e) => {
          const msg = safe(s, e.message);
          const reasonType = LIMIT_PATTERNS.test(msg) ? 'limit' : 'error';
          const limitKind = reasonType === 'limit' ? (classifyLimit(msg) || 'limit') : undefined;
          s.settle?.(withProgress(s, { status: 'error', reasonType, limitKind, error: `prompt failed: ${msg}` }));
          kill(s);
        });
    } catch (e) {
      s.settle?.(withProgress(s, { status: 'error', fatal: true, error: `handshake failed: ${safe(s, e.message)}` }));
      kill(s);
    }
  })();
  return outcome;
}

function mapReply(req, reply) {
  const r = String(reply ?? '').trim();
  if (req.method === 'session/request_permission') {
    const opts = req.params?.options || [];
    const lc = r.toLowerCase();
    let opt = opts.find((o) => o.optionId === r || String(o.name).toLowerCase() === lc);
    if (!opt && /^(allow|yes|tak|approve|ok|zgoda)/.test(lc)) opt = opts.find((o) => o.kind === 'allow_once') || opts.find((o) => String(o.kind).startsWith('allow'));
    if (!opt && /^(reject|deny|no|nie|odrzu)/.test(lc)) opt = opts.find((o) => o.kind === 'reject_once') || opts.find((o) => String(o.kind).startsWith('reject'));
    return opt ? { outcome: { outcome: 'selected', optionId: opt.optionId } } : { outcome: { outcome: 'cancelled' } };
  }
  return { answer: r, response: r, text: r };
}

export function promptExistingAcpSession(s, followUpText, { timeoutMs = 180_000, stallTimeoutMs = 90_000 } = {}) {
  if (!s || s.killed || !s.id || s.child?.exitCode != null || s.child?.signalCode != null) {
    return Promise.resolve({ status: 'error', error: 'ACP live session is no longer active' });
  }
  if (s.keepAliveIdleTimer) { clearTimeout(s.keepAliveIdleTimer); s.keepAliveIdleTimer = null; }
  s.text = '';
  s.planFallbackText = '';
  s.tools = [];
  s.runningTools.clear();
  s.pausedReq = null;
  s.started = true;
  s.startedAt = Date.now();
  s.lastActivityAt = Date.now();
  if (stallTimeoutMs !== undefined) s.stallTimeoutMs = stallTimeoutMs;
  const outcome = armOutcome(s, timeoutMs);
  armStall(s);
  armMonitor(s);
  request(s, 'session/prompt', { sessionId: s.id, prompt: [{ type: 'text', text: String(followUpText || '') }] })
    .then(() => {
      const trimmedText = s.text.trim();
      const trimmedPlan = s.planFallbackText.trim();
      const trimmed = trimmedText
        ? (trimmedPlan && !trimmedText.includes(trimmedPlan) ? `${trimmedText}\n\n${trimmedPlan}` : trimmedText)
        : trimmedPlan;
      const text = trimmed || (s.tools.length ? `(brak tekstu; wykonane narzędzia: ${s.tools.join(', ')})` : '');
      if (!text) {
        s.settle?.(withProgress(s, { status: 'error', error: 'empty ACP follow-up response' }));
        return;
      }
      const idleTimer = setTimeout(() => { if (!s.killed) kill(s, { graceful: true }); }, 120_000);
      idleTimer.unref?.();
      s.keepAliveIdleTimer = idleTimer;
      s.settle?.({ status: 'ok', text, reusedSession: true, usageUsed: s.usageUsed || 0, usageSize: s.usageSize || 0, partialText: trimmed, tools: [...s.tools] });
    })
    .catch((e) => {
      const msg = safe(s, e.message);
      const reasonType = LIMIT_PATTERNS.test(msg) ? 'limit' : 'error';
      const limitKind = reasonType === 'limit' ? (classifyLimit(msg) || 'limit') : undefined;
      s.settle?.(withProgress(s, { status: 'error', reasonType, limitKind, error: `follow-up prompt failed: ${msg}` }));
    });
  return outcome;
}

export function resumeAcpSession(sessionId, decisionReply, timeoutMs) {
  const s = pausedSessions.get(sessionId);
  if (!s) return Promise.resolve({ status: 'error', error: `Brak wstrzymanej sesji ${sessionId} (wygasła lub została zakończona). Uruchom zadanie ponownie.` });
  pausedSessions.delete(sessionId);
  const req = s.pausedReq;
  s.pausedReq = null;
  const outcome = armOutcome(s, timeoutMs !== undefined ? timeoutMs : (s.timeoutMs !== undefined ? s.timeoutMs : DEFAULT_ACP_TIMEOUT_MS));
  armStall(s);
  armMonitor(s);
  send(s, { jsonrpc: '2.0', id: req.id, result: mapReply(req, decisionReply) });
  return outcome;
}

// ---- Lightweight handshake probe for the GUI "test" button (no prompt, no tokens spent) ----
import fs from 'node:fs';

export function probeAcpHandshake(acpCfg, timeoutMs = 15000, route = null) {
  return new Promise((resolve) => {
    if (!fs.existsSync(acpCfg.cliScript)) return resolve({ ok: false, detail: `brak ${acpCfg.cliScript}` });
    let child;
    try {
      child = spawn(acpCfg.nodePath, spawnArgs(acpCfg), {
        cwd: process.cwd(), env: buildSanitizedEnv(acpCfg, route), windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'],
      });
    } catch (e) { return resolve({ ok: false, detail: `spawn failed: ${e.message}` }); }
    let finished = false;
    let buf = '';
    const finish = (r) => {
      if (finished) return;
      finished = true;
      clearTimeout(timer);
      try { child.stdin.end(); } catch { /* ignore */ }
      killTreeForce(child.pid);
      try { child.kill(); } catch { /* ignore */ }
      resolve(r);
    };
    const timer = setTimeout(() => finish({ ok: false, detail: `timeout ${timeoutMs}ms` }), timeoutMs);
    const wr = (o) => { try { child.stdin.write(JSON.stringify(o) + '\n'); } catch { /* ignore */ } };
    child.on('error', (e) => finish({ ok: false, detail: e.message }));
    child.on('exit', (c) => finish({ ok: false, detail: `process exited (${c})` }));
    child.stdout.setEncoding('utf8');
    child.stdout.on('data', (d) => {
      buf += d;
      let i;
      while ((i = buf.indexOf('\n')) >= 0) {
        const line = buf.slice(0, i); buf = buf.slice(i + 1);
        let m; try { m = JSON.parse(line); } catch { continue; }
        if (m.method || m.id === undefined) continue;
        if (m.error) return finish({ ok: false, detail: m.error.message });
        if (m.id === 1) {
          if (acpCfg.engine === 'freebuff') return finish({ ok: true, detail: 'initialize OK (freebuff lightweight probe)' });
          wr({ jsonrpc: '2.0', id: 2, method: 'session/new', params: { cwd: process.cwd(), mcpServers: [] } });
        }
        if (m.id === 2) finish({ ok: Boolean(m.result?.sessionId), detail: 'initialize + session/new OK' });
      }
    });
    wr({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: 1, clientCapabilities: {}, clientInfo: { name: 'agyro', version: '3.2.0' } } });
  });
}
