// smart-hybrid-router: zero-dependency MCP stdio server (newline-delimited JSON-RPC 2.0) + MCP App UI.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { loadConfig, saveConfig, selectRoutes, TIER_NAMES, routeFamily, isProtectedPath, isImagePath, probeTcpPort, resolveAcpEngine, redactSecrets, secretValuesForConfig } from './config-loader.mjs';
import { runAcp, resumeAcpSession, cancelPausedSession, shutdownAllSessions, pausedSessions, probeAcpHandshake, PERMISSION_POLICIES } from './acp-client.mjs';
import { callRest, callRestHedged } from './rest-client.mjs';
import { recallSharedMemory, MEMORY_CAPTURE_INSTRUCTIONS, extractMemoryCandidates, dedupCandidates, rememberApprovedCandidates, resolveMnemonBin } from './memory-bridge.mjs';
import { runQualityGateAsync, getChangedFiles } from './quality-gate.mjs';
import { runDiffReview } from './diff-reviewer.mjs';
import { recordUsageEvent, readUsageSummary, readLedgerEntries, fetchExternalBalances, getCachedExternalBalances, getStaleOrCachedExternalBalances, computeExhaustedProviders, formatUsageMarkdown, estimateTokens, getAllCooldowns, clearRouteCooldown, clearAllCooldowns, computeMonthlyBudgetStatus, computeAllMonthlyCosts, computeRouteHealthMap, parseResetDelaySec, getCircuitBreakerSnapshot, getCircuitBreakerStore, computeAdaptiveRouteScores, rotateLedgerIfNeeded } from './usage-tracker.mjs';
import { MCP_PROFILES, DEFAULT_MCP_CANONICAL_PATH as MCP_CANONICAL_PATH, CREATIVE_MCP_HINT, FAST_MCP_HINT, buildMcpServersForProfile } from './mcp-profiles.mjs';
import { CONTEXT_MODES, normalizeContextMode, compressHandoffContext, hasLargeContextFiles } from './context-pack.mjs';
import { computePlanGuardrailsStatus, detectOptionalServices } from './plan-guardrails.mjs';
import { submitGeminiBatch, getGeminiBatchStatus, createGeminiCache, generateWithGeminiCache, deleteGeminiCache, runGeminiCliReadonly, recordColabCcuUsage } from './gemini-pro-tools.mjs';
import { buildCapabilitiesReport } from './capabilities.mjs';
import { classifyTaskComplexity } from './task-classifier.mjs';
import { createIsolatedWorktree, extractWorktreePatch, applyWorktreePatch, removeIsolatedWorktree, rollbackFromSnapshot } from './worktree-manager.mjs';
import { makeCacheKey, sharedResponseCache } from './response-cache.mjs';
import { newTraceId, newSpanId } from './otel-exporter.mjs';
import { acquireEngineLease, getBusyEnginesSnapshot, getActiveLeasesSnapshot } from './engine-lease.mjs';
import { REST_PATCH_INSTRUCTIONS, parsePatchBlocks, applyPatchBlocks } from './patch-applier.mjs';
import { runWorktreeTournament } from './tournament-runner.mjs';
import { inferTaskContext, computeBanditScores } from './bandit-router.mjs';
import { runVerifyCommand } from './verify-runner.mjs';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const execFileAsync = promisify(execFile);
const CONFIG_PATH = process.env.AGYRO_CONFIG || process.env.SMART_ROUTER_CONFIG || path.join(HERE, 'models.json');
const MARKER = '[WYMAGANA DECYZJA SUBAGENTA]';
const APP_URI = 'ui://agyro/app.html';
const CAPABILITIES_URI = 'agyro://capabilities';
const APP_MIME = 'text/html;profile=mcp-app';
const APP_HTML_PATH = process.env.AGYRO_APP_HTML || process.env.SMART_ROUTER_APP_HTML || path.join(HERE, 'app.html');
const AGYRO_ICON_DATA_URI = 'data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAxMjggMTI4IiBmaWxsPSJub25lIj4KICA8ZGVmcz4KICAgIDwhLS0gQW50aXF1ZSBicnVzaGVkIGJyYXNzIGdyYWRpZW50cyBmb3IgdGhlIGZ1bGwtc2l6ZSBneXJvc2NvcGUgLS0+CiAgICA8bGluZWFyR3JhZGllbnQgaWQ9ImJyYXNzLW91dGVyIiB4MT0iMTIiIHkxPSIyMiIgeDI9Ijg0IiB5Mj0iMTA2IiBncmFkaWVudFVuaXRzPSJ1c2VyU3BhY2VPblVzZSI+CiAgICAgIDxzdG9wIG9mZnNldD0iMCUiIHN0b3AtY29sb3I9IiNGOERFOUEiLz4KICAgICAgPHN0b3Agb2Zmc2V0PSIzMCUiIHN0b3AtY29sb3I9IiNDOTk3MzgiLz4KICAgICAgPHN0b3Agb2Zmc2V0PSI2NSUiIHN0b3AtY29sb3I9IiM3RDU2MTgiLz4KICAgICAgPHN0b3Agb2Zmc2V0PSIxMDAlIiBzdG9wLWNvbG9yPSIjRTVCOTVDIi8+CiAgICA8L2xpbmVhckdyYWRpZW50PgogICAgPGxpbmVhckdyYWRpZW50IGlkPSJicmFzcy1kaXNjIiB4MT0iMTYiIHkxPSI1MiIgeDI9IjgwIiB5Mj0iNzYiIGdyYWRpZW50VW5pdHM9InVzZXJTcGFjZU9uVXNlIj4KICAgICAgPHN0b3Agb2Zmc2V0PSIwJSIgc3RvcC1jb2xvcj0iIzhBNjAxQyIvPgogICAgICA8c3RvcCBvZmZzZXQ9IjI4JSIgc3RvcC1jb2xvcj0iI0Y4REU5QSIvPgogICAgICA8c3RvcCBvZmZzZXQ9IjU2JSIgc3RvcC1jb2xvcj0iI0M4OTMzMyIvPgogICAgICA8c3RvcCBvZmZzZXQ9IjgyJSIgc3RvcC1jb2xvcj0iIzZFNDkxMiIvPgogICAgICA8c3RvcCBvZmZzZXQ9IjEwMCUiIHN0b3AtY29sb3I9IiNERkIyNTQiLz4KICAgIDwvbGluZWFyR3JhZGllbnQ+CiAgICA8bGluZWFyR3JhZGllbnQgaWQ9ImJyYXNzLWF4bGUiIHgxPSI0NCIgeTE9IjE4IiB4Mj0iNTIiIHkyPSIxMTAiIGdyYWRpZW50VW5pdHM9InVzZXJTcGFjZU9uVXNlIj4KICAgICAgPHN0b3Agb2Zmc2V0PSIwJSIgc3RvcC1jb2xvcj0iI0Y4REU5QSIvPgogICAgICA8c3RvcCBvZmZzZXQ9IjUwJSIgc3RvcC1jb2xvcj0iI0I4ODYyRCIvPgogICAgICA8c3RvcCBvZmZzZXQ9IjEwMCUiIHN0b3AtY29sb3I9IiM3MDRCMTQiLz4KICAgIDwvbGluZWFyR3JhZGllbnQ+CiAgICA8IS0tIEFudGlncmF2aXR5IGJsdWUgd2l0aCBsb2NhbGl6ZWQgd2FybSByZWQgYWNjZW50IGZvciB0aGUgISBvbiB0aGUgcmlnaHQgLS0+CiAgICA8bGluZWFyR3JhZGllbnQgaWQ9ImFneS1ibHVlIiB4MT0iOTUiIHkxPSIxNiIgeDI9IjExMyIgeTI9IjExMiIgZ3JhZGllbnRVbml0cz0idXNlclNwYWNlT25Vc2UiPgogICAgICA8c3RvcCBvZmZzZXQ9IjAlIiBzdG9wLWNvbG9yPSIjNjBBNUZBIi8+CiAgICAgIDxzdG9wIG9mZnNldD0iNTAlIiBzdG9wLWNvbG9yPSIjMjU2M0VCIi8+CiAgICAgIDxzdG9wIG9mZnNldD0iMTAwJSIgc3RvcC1jb2xvcj0iIzFENEVEOCIvPgogICAgPC9saW5lYXJHcmFkaWVudD4KICAgIDxyYWRpYWxHcmFkaWVudCBpZD0iYWd5LXJlZC1iYXIiIGN4PSI3NiUiIGN5PSI4NCUiIHI9IjY4JSIgZng9Ijc2JSIgZnk9Ijg0JSI+CiAgICAgIDxzdG9wIG9mZnNldD0iMCUiIHN0b3AtY29sb3I9IiNFRjQ0NDQiIHN0b3Atb3BhY2l0eT0iMC45NiIvPgogICAgICA8c3RvcCBvZmZzZXQ9IjUyJSIgc3RvcC1jb2xvcj0iI0VBNDMzNSIgc3RvcC1vcGFjaXR5PSIwLjU4Ii8+CiAgICAgIDxzdG9wIG9mZnNldD0iMTAwJSIgc3RvcC1jb2xvcj0iIzI1NjNFQiIgc3RvcC1vcGFjaXR5PSIwIi8+CiAgICA8L3JhZGlhbEdyYWRpZW50PgogICAgPHJhZGlhbEdyYWRpZW50IGlkPSJhZ3ktcmVkLWRvdCIgY3g9IjcwJSIgY3k9IjcyJSIgcj0iNzIlIiBmeD0iNzAlIiBmeT0iNzIlIj4KICAgICAgPHN0b3Agb2Zmc2V0PSIwJSIgc3RvcC1jb2xvcj0iI0VGNDQ0NCIgc3RvcC1vcGFjaXR5PSIwLjk1Ii8+CiAgICAgIDxzdG9wIG9mZnNldD0iNTUlIiBzdG9wLWNvbG9yPSIjRUE0MzM1IiBzdG9wLW9wYWNpdHk9IjAuNTUiLz4KICAgICAgPHN0b3Agb2Zmc2V0PSIxMDAlIiBzdG9wLWNvbG9yPSIjMjU2M0VCIiBzdG9wLW9wYWNpdHk9IjAiLz4KICAgIDwvcmFkaWFsR3JhZGllbnQ+CiAgPC9kZWZzPgoKICA8IS0tIExhcmdlIHZpbnRhZ2UgYW50aXF1ZSBicmFzcyBtZWNoYW5pY2FsIGd5cm9zY29wZSAobGVmdCwgbmVhcmx5IGZ1bGwgaGVpZ2h0KSAtLT4KICA8Zz4KICAgIDwhLS0gVG9wIGFuZCBib3R0b20gdHJ1bm5pb24gYnJhY2tldHMgLS0+CiAgICA8cmVjdCB4PSI0Mi41IiB5PSIxNSIgd2lkdGg9IjExIiBoZWlnaHQ9IjExIiByeD0iMi44IiBmaWxsPSJ1cmwoI2JyYXNzLWF4bGUpIiBzdHJva2U9IiM1QTNCMEUiIHN0cm9rZS13aWR0aD0iMS4yIi8+CiAgICA8cmVjdCB4PSI0Mi41IiB5PSIxMDIiIHdpZHRoPSIxMSIgaGVpZ2h0PSIxMSIgcng9IjIuOCIgZmlsbD0idXJsKCNicmFzcy1heGxlKSIgc3Ryb2tlPSIjNUEzQjBFIiBzdHJva2Utd2lkdGg9IjEuMiIvPgogICAgPCEtLSBPdXRlciBtZXJpZGlhbiBnaW1iYWwgcmluZyAtLT4KICAgIDxjaXJjbGUgY3g9IjQ4IiBjeT0iNjQiIHI9IjM4IiBzdHJva2U9InVybCgjYnJhc3Mtb3V0ZXIpIiBzdHJva2Utd2lkdGg9IjcuNSIvPgogICAgPGNpcmNsZSBjeD0iNDgiIGN5PSI2NCIgcj0iMzgiIHN0cm9rZT0iIzVBM0IwRSIgc3Ryb2tlLW9wYWNpdHk9IjAuNDgiIHN0cm9rZS13aWR0aD0iMS4yIi8+CiAgICA8IS0tIFZlcnRpY2FsIHNwaW5uaW5nIHNwaW5kbGUgYXhsZSAtLT4KICAgIDxsaW5lIHgxPSI0OCIgeTE9IjI2IiB4Mj0iNDgiIHkyPSIxMDIiIHN0cm9rZT0idXJsKCNicmFzcy1heGxlKSIgc3Ryb2tlLXdpZHRoPSI2LjUiIHN0cm9rZS1saW5lY2FwPSJyb3VuZCIvPgogICAgPCEtLSBIZWF2eSBtYWNoaW5lZCBicmFzcyBmbHl3aGVlbCByb3RvciBkaXNjICh1bmRlcnNpZGUgYmV2ZWwgKyB0b3AgZmFjZSkgLS0+CiAgICA8ZWxsaXBzZSBjeD0iNDgiIGN5PSI2OC41IiByeD0iMzIiIHJ5PSIxMiIgdHJhbnNmb3JtPSJyb3RhdGUoLTE0IDQ4IDY4LjUpIiBmaWxsPSIjNUMzRDEwIi8+CiAgICA8ZWxsaXBzZSBjeD0iNDgiIGN5PSI2My41IiByeD0iMzIiIHJ5PSIxMiIgdHJhbnNmb3JtPSJyb3RhdGUoLTE0IDQ4IDYzLjUpIiBmaWxsPSJ1cmwoI2JyYXNzLWRpc2MpIiBzdHJva2U9IiM1QTNCMEUiIHN0cm9rZS13aWR0aD0iMS4yIi8+CiAgICA8IS0tIENvbmNlbnRyaWMgbGF0aGUgZ3Jvb3ZlIG9uIGZseXdoZWVsIC0tPgogICAgPGVsbGlwc2UgY3g9IjQ4IiBjeT0iNjMuNSIgcng9IjIwLjUiIHJ5PSI3LjQiIHRyYW5zZm9ybT0icm90YXRlKC0xNCA0OCA2My41KSIgc3Ryb2tlPSIjNkU0OTEyIiBzdHJva2Utb3BhY2l0eT0iMC41OCIgc3Ryb2tlLXdpZHRoPSIxLjQiLz4KICAgIDwhLS0gSHViIGNvbGxhciBhbmQgdXBwZXIgc3BpbmRsZSBjYXAgLS0+CiAgICA8ZWxsaXBzZSBjeD0iNDgiIGN5PSI2Mi4yIiByeD0iOC4yIiByeT0iNC4yIiB0cmFuc2Zvcm09InJvdGF0ZSgtMTQgNDggNjIuMikiIGZpbGw9IiNGOERFOUEiIHN0cm9rZT0iIzZFNDkxMiIgc3Ryb2tlLXdpZHRoPSIxLjEiLz4KICAgIDxjaXJjbGUgY3g9IjQ4IiBjeT0iMjcuNSIgcj0iNC42IiBmaWxsPSIjRjhERTlBIiBzdHJva2U9IiM2RTQ5MTIiIHN0cm9rZS13aWR0aD0iMS4xIi8+CiAgICA8Y2lyY2xlIGN4PSI0OCIgY3k9IjEwMC41IiByPSI0LjYiIGZpbGw9IiNFNUI5NUMiIHN0cm9rZT0iIzZFNDkxMiIgc3Ryb2tlLXdpZHRoPSIxLjEiLz4KICAgIDwhLS0gTGVmdCBhbmQgcmlnaHQgZ2ltYmFsIHBpdm90IHNjcmV3cyAtLT4KICAgIDxjaXJjbGUgY3g9IjEwIiBjeT0iNjQiIHI9IjQuNSIgZmlsbD0iI0Y1RDM4NCIgc3Ryb2tlPSIjNkU0OTEyIiBzdHJva2Utd2lkdGg9IjEuMSIvPgogICAgPGNpcmNsZSBjeD0iODYiIGN5PSI2NCIgcj0iNC41IiBmaWxsPSIjRjVEMzg0IiBzdHJva2U9IiM2RTQ5MTIiIHN0cm9rZS13aWR0aD0iMS4xIi8+CiAgPC9nPgoKICA8IS0tIENyaXNwIEFudGlncmF2aXR5IGV4Y2xhbWF0aW9uIG1hcmsgKCEpIGRpcmVjdGx5IHRvIHRoZSByaWdodCBvZiB0aGUgZ3lyb3Njb3BlIC0tPgogIDxnPgogICAgPHBhdGggZD0iTTk0LjUgMjUgQzk0LjUgMTkuNSA5OC41IDE2IDEwNCAxNiBDMTA5LjUgMTYgMTEzLjUgMTkuNSAxMTMuNSAyNSBMMTEwLjIgNzQgQzEwOS44IDc4LjggMTA3LjIgODIgMTA0IDgyIEMxMDAuOCA4MiA5OC4yIDc4LjggOTcuOCA3NCBaIiBmaWxsPSJ1cmwoI2FneS1ibHVlKSIvPgogICAgPHBhdGggZD0iTTk0LjUgMjUgQzk0LjUgMTkuNSA5OC41IDE2IDEwNCAxNiBDMTA5LjUgMTYgMTEzLjUgMTkuNSAxMTMuNSAyNSBMMTEwLjIgNzQgQzEwOS44IDc4LjggMTA3LjIgODIgMTA0IDgyIEMxMDAuOCA4MiA5OC4yIDc4LjggOTcuOCA3NCBaIiBmaWxsPSJ1cmwoI2FneS1yZWQtYmFyKSIvPgogICAgPHBhdGggZD0iTTk4LjUgMjUgQzk4LjUgMjEuOCAxMDAuNSAxOS44IDEwMyAxOS44IiBzdHJva2U9IiNEQkVBRkUiIHN0cm9rZS1vcGFjaXR5PSIwLjU4IiBzdHJva2Utd2lkdGg9IjEuOCIgc3Ryb2tlLWxpbmVjYXA9InJvdW5kIi8+CiAgICA8Y2lyY2xlIGN4PSIxMDQiIGN5PSIxMDIiIHI9IjkuNSIgZmlsbD0idXJsKCNhZ3ktYmx1ZSkiLz4KICAgIDxjaXJjbGUgY3g9IjEwNCIgY3k9IjEwMiIgcj0iOS41IiBmaWxsPSJ1cmwoI2FneS1yZWQtZG90KSIvPgogICAgPGNpcmNsZSBjeD0iMTAxLjIiIGN5PSI5OC44IiByPSIyLjIiIGZpbGw9IiNEQkVBRkUiIGZpbGwtb3BhY2l0eT0iMC42MiIvPgogIDwvZz4KPC9zdmc+Cg==';
const AGYRO_ICONS = [{ src: AGYRO_ICON_DATA_URI, mimeType: 'image/svg+xml', sizes: ['any'] }];
const log = (...a) => process.stderr.write('[router] ' + redactSecrets(a.join(' '), [...KNOWN_SECRETS]) + '\n');
const KNOWN_SECRETS = new Set();

// Shared safety boundaries prompt & deterministic predicates (fail-open).
let SAFETY_BOUNDARIES_PROMPT = '';
let safetyDecideFileTool = null;
let safetyDecideCommand = null;
try {
  const agentsDir = process.env.AGYRO_AGENTS_DIR || process.env.SMART_ROUTER_AGENTS_DIR || path.join(os.homedir(), '.agents');
  const safetyRules = await import(pathToFileURL(path.join(agentsDir, 'tools', 'safety-rules.mjs')).href);
  if (typeof safetyRules.SAFETY_BOUNDARIES_PROMPT === 'string') SAFETY_BOUNDARIES_PROMPT = safetyRules.SAFETY_BOUNDARIES_PROMPT;
  if (typeof safetyRules.decideFileTool === 'function') safetyDecideFileTool = safetyRules.decideFileTool;
  if (typeof safetyRules.decideCommand === 'function') safetyDecideCommand = safetyRules.decideCommand;
} catch { /* safety-rules.mjs not available on this host */ }
const MAX_KNOWN_SECRETS = 200;
function registerKnownSecrets(list) {
  for (const v of list || []) {
    if (KNOWN_SECRETS.size >= MAX_KNOWN_SECRETS) break;
    if (typeof v === 'string' && v.length >= 8) KNOWN_SECRETS.add(v);
  }
}

const activeTasks = new Map(); // taskId -> { id, routeId, engine, model, label, startedAt, taskPreview, callerTag }
const inFlightRequests = new Map(); // rpcIdStr -> { abortController, taskId, startedAt, status }
const asyncTasks = new Map(); // taskId -> { id, status, startedAt, finishedAt, finishedAtMs, result, error, abortController }
const pausedMeta = new Map(); // sessionId -> resume context + expiresAtMs
const resourceSubscriptions = new Set(); // subscribed MCP resource URIs

function notifyResourceUpdated(uri) {
  if (!resourceSubscriptions.has(uri)) return;
  try {
    write({ jsonrpc: '2.0', method: 'notifications/resources/updated', params: { uri } });
  } catch { /* non-fatal */ }
}

function buildCompactBoardCard({ routeId, family, callerTag = null, changedFiles = [], w1Passed = null, w2BlockingCount = null, snapshotRef = null }) {
  const w1 = w1Passed === true ? 'PASS' : (w1Passed === false ? 'FAIL' : 'SKIP');
  const w2 = w2BlockingCount == null ? 'SKIP' : (w2BlockingCount === 0 ? 'NO_ISSUES' : `${w2BlockingCount} blocking`);
  const files = changedFiles?.length ? changedFiles.slice(0, 5).join(', ') + (changedFiles.length > 5 ? ` +${changedFiles.length - 5}` : '') : 'none';
  return [
    `**agyro card**${callerTag ? ` (${callerTag})` : ''}`,
    `- Route: \`${routeId}\` (family: \`${family || 'unknown'}\`)`,
    `- Files: ${files}`,
    `- W1 Gate: ${w1} · W2 Review: ${w2}`,
    `- Snapshot: ${snapshotRef ? `\`${snapshotRef}\`` : 'none'}`,
  ].join('\n');
}

function emitProgress(progressToken, progress, total, message) {
  if (progressToken === undefined || progressToken === null) return;
  try {
    write({
      jsonrpc: '2.0',
      method: 'notifications/progress',
      params: {
        progressToken,
        progress,
        ...(total !== undefined ? { total } : {}),
        ...(message ? { message } : {}),
      },
    });
  } catch { /* non-fatal */ }
}
const PAUSED_META_TTL_MS = 15 * 60 * 1000;
const ASYNC_TASK_TTL_MS = 30 * 60 * 1000;
const MAX_ASYNC_TASKS = 100;
const pausedMetaSweep = setInterval(() => {
  const now = Date.now();
  for (const [sid, meta] of pausedMeta) {
    if (meta.expiresAtMs && meta.expiresAtMs < now) {
      pausedMeta.delete(sid);
      cancelPausedSession(sid);
    }
  }
  for (const [tid, rec] of asyncTasks) {
    if (rec.status !== 'running' && rec.finishedAtMs && now - rec.finishedAtMs > ASYNC_TASK_TTL_MS) {
      asyncTasks.delete(tid);
    }
  }
  if (asyncTasks.size > MAX_ASYNC_TASKS) {
    const finished = [...asyncTasks.entries()].filter(([, r]) => r.status !== 'running').sort((a, b) => (a[1].finishedAtMs || 0) - (b[1].finishedAtMs || 0));
    while (asyncTasks.size > MAX_ASYNC_TASKS && finished.length) {
      asyncTasks.delete(finished.shift()[0]);
    }
  }
}, 60000);
pausedMetaSweep.unref?.();
const recentRuns = []; // newest-first, capped at 8
let activeSeq = 0;

const MNEMON_MCP_SCRIPT = process.env.MNEMON_MCP_SCRIPT || '';
function buildAdvancedMcpServers(memoryMode) {
  if (memoryMode === 'off') return [];
  const mnemonBin = resolveMnemonBin();
  if (!mnemonBin || !fs.existsSync(MNEMON_MCP_SCRIPT)) return [];
  return [{
    name: 'mnemon',
    command: process.execPath,
    args: [MNEMON_MCP_SCRIPT],
    env: [{ name: 'MNEMON_BIN', value: mnemonBin }],
  }];
}

// MCP profiles are resolved by ./mcp-profiles.mjs (canonical registry + creative auto-detection).

const TOOLS = [
  {
    name: 'delegate_smart_task',
    description:
      'Deleguj zadanie kodowania do taniego zewnętrznego agenta (agyro v3.2: tier-scoped adaptive/bandit routing + 3-state circuit breaker + engine slot leasing + worktree isolation/tournament + Fast-Apply REST patches + Bugbot W1+W2 + session reuse). ' +
      `Jeśli wynik zaczyna się od "${MARKER}", NIE zgaduj: podejmij decyzję i wywołaj to narzędzie ponownie z resume_session_id + decision_reply. ` +
      'Call get_router_capabilities once per session to see live healthy routes, plan-limit headroom, and optimal tier/tool recommendations.',
    annotations: { readOnlyHint: false, destructiveHint: false, idempotentHint: false, openWorldHint: true },
    outputSchema: {
      type: 'object',
      properties: {
        ok: { type: 'boolean' },
        routeId: { type: 'string' },
        engine: { type: 'string' },
        model: { type: 'string' },
        family: { type: 'string' },
        tier: { type: 'string' },
        text: { type: 'string' },
        changedFiles: { type: 'array', items: { type: 'string' } },
        w1Passed: { type: ['boolean', 'null'] },
        w2BlockingCount: { type: ['number', 'null'] },
        snapshotRef: { type: ['string', 'null'] },
        patch: { type: ['string', 'null'] },
        boardCard: { type: ['string', 'null'] },
        needsDecision: { type: 'boolean' },
        sessionId: { type: ['string', 'null'] },
        task_id: { type: 'string' },
        status: { type: 'string' },
        applyFailed: { type: 'boolean' },
      },
    },
    inputSchema: {
      type: 'object',
      properties: {
        task_description: { type: 'string', description: 'Pełny opis zadania (wymagany, chyba że wznawiasz sesję).' },
        working_directory: { type: 'string', description: 'Katalog roboczy (domyślnie CWD serwera).' },
        file_paths: { type: 'array', items: { type: 'string' }, description: 'Istotne pliki (względem working_directory).' },
        image_paths: { type: 'array', items: { type: 'string' }, description: 'Ścieżki do obrazów (.png/.jpg/.jpeg/.webp/.gif) dla modeli z vision.' },
        preferred_model: { type: 'string', description: 'Opcjonalnie: nazwa/alias/tag, np. "deepseek v4.1 flash", "muse-spark-1.3", "longcat-2.5", "fusion", "auto", "free".' },
        tier: { type: 'string', enum: ['auto', ...TIER_NAMES], description: 'Opcjonalny tier/kolejka modeli (neon, helium, advanced, reviewer, coder, routine, multimodal). Domyślnie auto (multimodal przy obrazach, inaczej cascade/coder).' },
        strict_tier: { type: 'boolean', description: 'Jeśli true, nie spada na fallbackTier po wyczerpaniu wybranego tieru.' },
        confidential_only: { type: 'boolean', description: 'Jeśli true, wyklucza modele stealth/logs_data (np. dla kodu komercyjnego).' },
        memory_mode: { type: 'string', enum: ['read_auto', 'read_only', 'off'], description: 'Wspólna pamięć mnemon: read_auto (recall + bramkowany auto-zapis bez AGY), read_only, off. Domyślnie read_auto.' },
        bugbot_mode: { type: 'string', enum: ['auto', 'gate_only', 'off'], description: 'Automatyczna weryfikacja Bugbot W1+W2 wewnątrz routera: auto (W1+W2+auto-fix), gate_only (tylko W1), off. Dotyczy wyłącznie tras ACP z allow_edits=true w repo git (trasy REST są tekstowe / read-only).' },
        max_fix_rounds: { type: 'number', description: 'Maksymalna liczba automatycznych rund naprawczych W1/W2 (domyślnie 2).' },
        mode: { type: 'string', enum: ['auto', 'acp_only', 'rest_only', 'tournament'], description: 'Domyślnie auto; tournament uruchamia Best-of-N w izolowanych worktree z różnych rodzin modeli.' },
        tournament_candidates: { type: 'number', description: 'Liczba równoległych kandydatów w mode=tournament (domyślnie 2, max 3).' },
        rest_apply_edits: { type: 'boolean', description: 'Gdy true, trasy REST generują bloki SEARCH/REPLACE aplikowane bezpiecznie na dysku i weryfikowane przez Bugbot W1+W2.' },
        response_format: { type: 'string', enum: ['markdown', 'json'], description: 'Format odpowiedzi: markdown (domyślny) lub json (strukturalny dla run_workflow).' },
        compact_board_card: { type: 'boolean', description: 'Gdy true, dodaje 5-liniową kartę statusu dla Swarm Board (Alt+S).' },
        caller_tag: { type: 'string', description: 'Opcjonalny tag wywołującego (np. nazwa workera /swarm lub kroku workflow).' },
        strict_model: { type: 'boolean', description: 'Tylko trasy pasujące do preferred_model (bez fallbacku).' },
        allow_edits: { type: 'boolean', description: 'Czy agent ACP może edytować pliki (domyślnie true). REST zwraca tylko kod/tekst.' },
        allow_protected_paths: { type: 'boolean', description: 'Zezwól na zapis w skonfigurowanych chronionych katalogach (blockedWritePaths / SAFETY_READONLY_DIRS) (tylko po zgodzie użytkownika).' },
        resume_session_id: { type: 'string', description: 'ID sesji z komunikatu ' + MARKER + '.' },
        decision_reply: { type: 'string', description: 'Odpowiedź/decyzja dla subagenta.' },
        reasoning_effort: { type: 'string', enum: ['max', 'ultra', 'xhigh', 'high', 'medium', 'low', 'off'], description: 'Poziom rozumowania (domyślnie max — wybiera najwyższy wspierany poziom).' },
        context_window: { type: 'string', enum: ['max', '1m', '200k'], description: 'Długość okna kontekstu (domyślnie max — np. 1m w Perch Roost).' },
        goal_mode: { type: 'boolean', description: 'Tryb autonomicznej pętli celu (dłuższy timeout + instrukcja iteracyjnej weryfikacji aż do spełnienia kryteriów).' },
        goal_timeout_ms: { type: 'number', description: 'Timeout dla goal_mode w ms (domyślnie 1800000 = 30 min; 0 = bez twardego limitu, tylko watchdog bezczynności + monitor).' },
        save_progress: { type: 'boolean', description: 'Domyślnie true — zapisuje plik postępu w smart-hybrid-router/runs/<timestamp>-<slug>.md.' },
        progress_file: { type: 'string', description: 'Opcjonalna ścieżka do istniejącego pliku postępu (do kontynuacji zadania).' },
        stall_timeout_ms: { type: 'number', description: 'Limit bezczynności ACP w ms przed automatycznym przełączeniem na kolejną trasę (domyślnie 90000; w trakcie wykonywania narzędzia/skryptu automatycznie wydłużany do min. 300000; 0 = wyłączony).' },
        checkpoint_every_chars: { type: 'number', description: 'Co ile znaków wyjścia zapisywać checkpoint do pliku postępu (domyślnie 2000, 0 = wyłączone).' },
        handoff_retry_limit: { type: 'boolean', description: 'Domyślnie true — po wykryciu rate-limit ponów tę samą trasę raz po krótkiej pauzie, zanim przejdziesz do kolejnej.' },
        mcp_profile: { type: 'string', enum: MCP_PROFILES, default: 'auto', description: 'Profil serwerów MCP przekazywanych trasom ACP: auto (automatycznie dołącza creative: artcraft+forma przy zadaniach graficznych/medialnych/PDF/biurowych/3D, mnemon na advanced, oraz fast przy dużych plikach na coder/advanced), none (bez MCP), core/lsp/rich/research/creative/rust/go/fast (z ~/.agents/mcp.canonical.json). Domyślnie auto.' },
        file_context_mode: { type: 'string', enum: CONTEXT_MODES, default: 'auto', description: 'Kompresja kontekstu plików dla tras REST i ACP: auto (próg wg tieru + outline dużych plików + zawężanie po context_length), full (surowe pliki), compact (kompaktowe białe znaki/base64), outline (sygnatury z @L), off (wyłączona). Domyślnie auto.' },
        pre_snapshot: { type: 'boolean', description: 'Domyślnie true przy allow_edits=true w repo git: 0-tokenowy snapshot refs/ przed edycją ACP (fail-open, bez wpływu na HEAD).' },
        isolation: { type: 'string', enum: ['none', 'worktree', 'worktree_patch'], description: 'Opcjonalna izolacja edycji ACP w tymczasowym git worktree: none, worktree (aplikuje patch), worktree_patch (zwraca diff bez zapisu do cwd).' },
        rollback_on_fail: { type: 'boolean', description: 'Jeśli true i utworzono pre-edit snapshot, przywróć drzewo robocze gdy uruchomienie zakończy się błędem.' },
        verify_command: { type: 'string', description: 'Opcjonalne polecenie weryfikacji po zakończeniu edycji.' },
        acceptance_criteria: { type: 'string', description: 'Opcjonalne kryteria akceptacji przekazywane do agenta i Bugbot W2.' },
        allow_progress_edit: { type: 'boolean', description: 'Domyślnie false — nie prosi agenta o edycję pliku postępu w runs/.' },
        async: { type: 'boolean', description: 'Jeśli true, zwraca natychmiast task_id do odpytywania przez get_task_status / anulowania przez cancel_task.' },
      },
    },
  },
  {
    name: 'get_task_status',
    description: 'Sprawdź status asynchronicznego zadania uruchomionego przez delegate_smart_task(async=true).',
    annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
    inputSchema: {
      type: 'object',
      required: ['task_id'],
      properties: {
        task_id: { type: 'string', description: 'ID zadania zwrócone przez delegate_smart_task(async=true).' },
      },
    },
  },
  {
    name: 'cancel_task',
    description: 'Anuluj aktywne zadanie asynchroniczne (wysyła AbortSignal i zamyka proces potomny ACP/REST).',
    annotations: { readOnlyHint: false, destructiveHint: false, idempotentHint: true, openWorldHint: false },
    inputSchema: {
      type: 'object',
      required: ['task_id'],
      properties: {
        task_id: { type: 'string', description: 'ID zadania do anulowania.' },
      },
    },
  },
  {
    name: 'list_router_models',
    description: 'Pokaż trasy z models.json: włączone/wyłączone, dostępność kluczy (tylko true/false) i lokalnych usług.',
    annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
    inputSchema: { type: 'object', properties: { include_ui_state: { type: 'boolean', description: 'Dołącz pełny stan GUI w structuredContent (domyślnie false dla oszczędności kontekstu).' } } },
    _meta: { ui: { resourceUri: APP_URI } },
  },
  {
    name: 'manage_router_models',
    description: 'Zmień models.json (z kopią .bak): add_route, remove_route, toggle_route, reorder_cascade, set_default_acp_model, reorder_tier, assign_tier_route, remove_tier_route, set_tier_fallback, clear_cooldown, set_permission_policy. Klucze podawaj WYŁĄCZNIE jako nazwę zmiennej środowiskowej (apiKeyEnv).',
    inputSchema: {
      type: 'object',
      properties: {
        action: { type: 'string', enum: ['add_route', 'remove_route', 'toggle_route', 'reorder_cascade', 'set_default_acp_model', 'reorder_tier', 'assign_tier_route', 'remove_tier_route', 'set_tier_fallback', 'clear_cooldown', 'set_permission_policy'] },
        route: { type: 'object', description: 'add_route: {id,type(acp|openai_chat),model,label?,baseUrl?,apiKeyEnv?,aliases?,tags?,timeoutMs?,localHealthCheck?}' },
        id: { type: 'string', description: 'remove_route / toggle_route / assign_tier_route / remove_tier_route / clear_cooldown: id trasy.' },
        kind: { type: 'string', enum: ['rate_limit', 'quota', 'auth_expired', 'model_unavailable'], description: 'clear_cooldown: opcjonalny typ cooldownu do wyczyszczenia.' },
        enabled: { type: 'boolean', description: 'toggle_route: nowy stan (domyślnie przełącz).' },
        order: { type: 'array', items: { type: 'string' }, description: 'reorder_cascade / reorder_tier: lista id w nowej kolejności.' },
        model_id: { type: 'string', description: 'set_default_acp_model: id trasy ACP lub model.' },
        tier: { type: 'string', enum: [...TIER_NAMES], description: 'Nazwa tieru dla akcji tierowych.' },
        fallbackTier: { type: 'string', description: 'set_tier_fallback: nazwa tieru fallbackowego (lub "" aby wyłączyć).' },
        policy: { type: 'string', enum: ['turbo', 'edits_only', 'ask', 'inherit'], description: 'set_permission_policy: polityka uprawnień ACP (turbo | edits_only | ask; inherit tylko przy podanym tier).' },
      },
      required: ['action'],
    },
  },
  {
    name: 'run_quality_gate',
    description: 'Warstwa 1 (0 tokenów): deterministyczna bramka jakości — Secret Gate (gitleaks + regex) -> lint/typecheck zmienionych plików (ruff, pyright, biome/eslint, PSScriptAnalyzer, shellcheck, rust, go) -> szybkie testy targetowane.',
    annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
    inputSchema: {
      type: 'object',
      properties: {
        working_directory: { type: 'string', description: 'Katalog repozytorium.' },
        base_ref: { type: 'string', description: 'Opcjonalny punkt odniesienia git (np. main, HEAD~1).' },
        paths: { type: 'array', items: { type: 'string' }, description: 'Opcjonalna jawna lista plików do sprawdzenia.' },
        mode: { type: 'string', enum: ['fast', 'lint_only', 'full'], description: 'Domyślnie fast.' },
      },
    },
  },
  {
    name: 'review_diff',
    description: 'Warstwa 2 (0 tokenów Google): tani cross-model Bugbot review na git diff -U8 z obowiązkowym Secret Gate i wykluczeniem rodziny autora. Tryb adversarial uruchamia równolegle 2 różne rodziny modeli (Red-Team dla /boost i /teamwork).',
    annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: false, openWorldHint: true },
    inputSchema: {
      type: 'object',
      properties: {
        working_directory: { type: 'string', description: 'Katalog repozytorium.' },
        base_ref: { type: 'string', description: 'Opcjonalny ref git.' },
        intent: { type: 'string', description: 'Krótki opis celu zmiany / specyfikacji.' },
        exclude_family: { type: 'string', description: 'Rodzina modelu autora do wykluczenia (np. deepseek, glm, gemini).' },
        preferred_model: { type: 'string', description: 'Opcjonalny preferowany model recenzenta.' },
        confidential_only: { type: 'boolean', description: 'Wyklucz modele stealth/logs_data.' },
        review_mode: { type: 'string', enum: ['standard', 'adversarial'], description: 'standard (domyślny) lub adversarial (2 równoległe rodziny Red-Team).' },
      },
    },
  },
  {
    name: 'get_router_usage',
    description: 'Zunifikowany raport zużycia i limitów Smart Hybrid Router (wywołania, tokeny, cooldowny, zaoszczędzone tury AGY + opcjonalnie oficjalne salda OpenRouter/DeepSeek/SiliconFlow/OpenCode).',
    annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: true },
    inputSchema: {
      type: 'object',
      properties: {
        period: { type: 'string', enum: ['today', '7d', '30d', 'all'], description: 'Okres raportu (domyślnie 7d).' },
        refresh_balances: { type: 'boolean', description: 'Czy odpytać oficjalne API sald i opencode stats (domyślnie false, cache 5 min).' },
        include_ui_state: { type: 'boolean', description: 'Dołącz pełny stan GUI w structuredContent (domyślnie false).' },
      },
    },
    _meta: { ui: { resourceUri: APP_URI } },
  },
  {
    name: 'open_router_panel',
    title: 'agyro',
    description: 'Otwiera interaktywny panel GUI Smart Hybrid Router: lista modeli, status kluczy i lokalnych usług, przełączniki kaskady.',
    inputSchema: { type: 'object', properties: {} },
    icons: AGYRO_ICONS,
    _meta: {
      ui: { resourceUri: APP_URI },
      'com.google.antigravity/ui': { entrypoints: [{ type: 'aux_pane', title: 'agyro' }, { type: 'global', title: 'agyro' }] },
    },
  },
  {
    name: 'app_router_action',
    title: 'Smart Router (akcje panelu)',
    description: 'Tylko dla panelu GUI: refresh, toggle, move, set_primary, add_route, remove_route, test_route, test_active, update_route, set_permission_policy.',
    inputSchema: {
      type: 'object',
      required: ['action'],
      properties: {
        action: { type: 'string', enum: ['refresh', 'toggle', 'move', 'set_primary', 'add_route', 'remove_route', 'test_route', 'test_active', 'update_route', 'tier_move', 'tier_primary', 'tier_assign', 'tier_remove', 'tier_fallback', 'get_usage', 'clear_cooldown', 'set_permission_policy', 'set_routing_strategy'] },
        strategy: { type: 'string', enum: ['bandit', 'adaptive', 'static'] },
        id: { type: 'string' },
        kind: { type: 'string' },
        tier: { type: 'string' },
        fallbackTier: { type: 'string' },
        policy: { type: 'string', enum: ['turbo', 'edits_only', 'ask', 'inherit'] },
        period: { type: 'string' },
        refreshBalances: { type: 'boolean' },
        enabled: { type: 'boolean' },
        direction: { type: 'string', enum: ['up', 'down'] },
        route: { type: 'object' },
        defaultEffort: { type: 'string', description: 'update_route: domyślny effort trasy ("" lub "auto" usuwa ustawienie).' },
        defaultContextWindow: { type: 'string', description: 'update_route: domyślne okno kontekstu trasy ("" lub "auto" usuwa ustawienie).' },
      },
    },
    _meta: { ui: { visibility: ['app'] } },
  },
  {
    name: 'get_router_capabilities',
    description:
      'Returns live operational capabilities of agyro: healthy ready routes per tier, cooldowns, plan-limit headroom (Google Pro credits, Gemini CLI 24h cap, Colab Pro CCU cap), optional Pro lanes (batch/cache/CLI/colab), and recommended workload routing matrix. Call once per session before delegating to choose the optimal route autonomously.',
    annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
    inputSchema: { type: 'object', properties: {} },
  },
  {
    name: 'gemini_pro_action',
    description:
      'Optional Google AI Pro helpers with hard plan-limit guardrails (gracefully returns unavailable when keys/CLIs are absent; zero mandatory Pro dependency). Actions: batch_submit, batch_status, cache_create, cache_generate, cache_delete, gemini_cli_qa, log_colab_ccu.',
    inputSchema: {
      type: 'object',
      required: ['action'],
      properties: {
        action: { type: 'string', enum: ['batch_submit', 'batch_status', 'cache_create', 'cache_generate', 'cache_delete', 'gemini_cli_qa', 'log_colab_ccu'] },
        model: { type: 'string' },
        requests: { type: 'array' },
        name: { type: 'string' },
        contents: { type: 'array' },
        systemInstruction: { type: 'object' },
        ttlSeconds: { type: 'number' },
        displayName: { type: 'string' },
        cachedContent: { type: 'string' },
        prompt: { type: 'string' },
        cwd: { type: 'string' },
        gpu: { type: 'string' },
        minutes: { type: 'number' },
        ccu: { type: 'number' },
        note: { type: 'string' },
      },
    },
  },
];

const text = (t, isError = false) => ({ content: [{ type: 'text', text: t }], ...(isError ? { isError: true } : {}) });
const withState = (summary, state, isError = false) => ({ content: [{ type: 'text', text: summary }], structuredContent: state, ...(isError ? { isError: true } : {}) });

const VALID_PERMISSION_POLICIES = new Set(PERMISSION_POLICIES);
function resolvePermissionPolicy(cfg, tierName = null) {
  const globalPolicy = VALID_PERMISSION_POLICIES.has(cfg?.acp?.permissionPolicy)
    ? cfg.acp.permissionPolicy
    : 'turbo';
  if (tierName && tierName !== 'auto') {
    const tierPolicy = cfg?.tiers?.[tierName]?.permissionPolicy;
    if (tierPolicy && tierPolicy !== 'inherit' && VALID_PERMISSION_POLICIES.has(tierPolicy)) {
      return tierPolicy;
    }
  }
  return globalPolicy;
}
function formatAcp(r, route) {
  if (r.status === 'needs_decision') return text(r.message);
  if (r.status === 'ok') {
    const note = r.modelApplied === false ? ' (uwaga: nie potwierdzono przełączenia modelu, użyto domyślnego modelu Command Code)' : '';
    return text(`### Wynik: ${route.label || route.id} [ACP]${note}\n\n${r.text}`);
  }
  return text(`Błąd sesji ACP: ${r.error}`, true);
}

const GOAL_INSTRUCTIONS =
  'TRYB CELU (goal mode): Pracuj autonomicznie i iteracyjnie aż do pełnego spełnienia kryteriów akceptacji.\n' +
  '1. Ustal konkretne kryteria akceptacji zadania.\n' +
  '2. Wykonaj implementację.\n' +
  '3. Uruchom testy/sprawdzenia (testy jednostkowe, typecheck, lint, build) i przeczytaj wyniki.\n' +
  '4. Napraw wszystkie błędy i powtarzaj kroki 3-4, aż wszystko przejdzie.\n' +
  '5. Dopiero gdy wszystkie kryteria są zweryfikowane, zwróć końcowe podsumowanie wraz z dowodami (wyniki testów).\n' +
  `Pauzuj wyłącznie przez Return-and-Resume (${MARKER}) gdy wymaganie jest naprawdę niejednoznaczne.\n\nZADANIE:\n`;

function applyGoalMode(task, goalMode) {
  if (goalMode !== true) return task;
  return GOAL_INSTRUCTIONS + task;
}

// ---- Progress checkpoint files (always under smart-hybrid-router/runs, never in project or protected dirs) ----
const RUNS_DIR = path.join(HERE, 'runs');
const RUNS_PRUNE_INTERVAL_MS = 60 * 60 * 1000;
let lastRunsPruneAt = 0;

// Delete only router-generated run logs (YYYYMMDD-HHMMSS-*.md); never ledger/summary/cooldown files.
export function pruneOldRuns(runsDir, { maxFiles = 50, maxAgeDays = 14 } = {}) {
  const result = { removed: [] };
  try {
    if (!fs.existsSync(runsDir)) return result;
    const entries = [];
    for (const name of fs.readdirSync(runsDir)) {
      if (!/^\d{8}-\d{6}-.*\.md$/.test(name)) continue;
      const full = path.join(runsDir, name);
      let st;
      try { st = fs.statSync(full); } catch { continue; }
      if (!st.isFile()) continue;
      entries.push({ name, full, mtimeMs: st.mtimeMs });
    }
    entries.sort((a, b) => b.mtimeMs - a.mtimeMs);
    const cutoff = maxAgeDays > 0 ? Date.now() - maxAgeDays * 24 * 3600 * 1000 : 0;
    const keep = [];
    const remove = (e) => {
      try { fs.unlinkSync(e.full); result.removed.push(e.name); } catch { /* ignore */ }
    };
    for (const e of entries) {
      if (cutoff && e.mtimeMs < cutoff) remove(e);
      else keep.push(e);
    }
    if (keep.length > maxFiles) {
      for (const e of keep.slice(maxFiles)) remove(e);
    }
  } catch { /* fail-open */ }
  return result;
}

function slugify(text, max = 32) {
  return String(text || 'run')
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, max) || 'run';
}

function timestampSlug() {
  const d = new Date();
  const p = (n) => String(n).padStart(2, '0');
  return `${d.getFullYear()}${p(d.getMonth() + 1)}${p(d.getDate())}-${p(d.getHours())}${p(d.getMinutes())}${p(d.getSeconds())}`;
}

function resolveProgressPath(args, cwd, cfg) {
  const requested = args.progress_file ? path.resolve(cwd, args.progress_file) : null;
  if (requested) {
    const blocked = isProtectedPath(requested, cfg.acp?.blockedWritePaths) && args.allow_protected_paths !== true;
    if (!blocked) {
      try { fs.mkdirSync(path.dirname(requested), { recursive: true }); return requested; }
      catch (e) { log('progress_file dir creation failed, falling back to runs/:', e.message); }
    } else {
      log('progress_file in protected path rejected, falling back to runs/:', requested);
    }
  }
  return path.join(RUNS_DIR, `${timestampSlug()}-${slugify(args.task_description)}.md`);
}

function initProgressLog(args, cwd, cfg) {
  if (args.save_progress === false) return null;
  const nowMs = Date.now();
  if (nowMs - lastRunsPruneAt >= RUNS_PRUNE_INTERVAL_MS) {
    lastRunsPruneAt = nowMs;
    try { pruneOldRuns(RUNS_DIR); } catch { /* fail-open */ }
  }
  const progressPath = resolveProgressPath(args, cwd, cfg);
  const isNew = !fs.existsSync(progressPath);
  try {
    fs.mkdirSync(path.dirname(progressPath), { recursive: true });
    if (isNew) {
      const content =
        '# Run Progress\n' +
        `- Started: ${new Date().toISOString()}\n` +
        `- Working directory: ${cwd}\n` +
        `- Task: ${redactSecrets(String(args.task_description || '').slice(0, 300), secretValuesForConfig(cfg))}\n\n` +
        '## Checklist (agent-maintained)\n' +
        '- [ ] Analyze & plan\n' +
        '- [ ] Implement changes\n' +
        '- [ ] Verify\n\n' +
        '## Execution log (router-maintained)\n';
      fs.writeFileSync(progressPath, content, 'utf8');
    }
    return progressPath;
  } catch (e) {
    log('progress log init failed:', e.message);
    return null;
  }
}

function appendProgress(progressPath, line) {
  if (!progressPath) return;
  try { fs.appendFileSync(progressPath, line.endsWith('\n') ? line : line + '\n', 'utf8'); } catch (e) { log('appendProgress failed:', e.message); }
}

// Progress files are plain text on disk: redact before anything is written.
function appendProgressSafe(progressPath, line, secrets) {
  appendProgress(progressPath, redactSecrets(line, secrets));
}

function stamp() {
  return new Date().toISOString();
}

// How much of the previous route's output the next route is shown. The tail is
// where the work stopped; the head is usually just a restatement of the task.
const HANDOFF_TAIL_CHARS = 1500;

// Rolling checkpoint: the agent's own words, so a handoff route can resume from
// real work instead of a blank slate.
function writeCheckpoint(progressPath, secrets, ev) {
  if (!progressPath || !ev?.tail) return;
  const body = redactSecrets(String(ev.tail), secrets).trim();
  if (!body) return;
  appendProgress(
    progressPath,
    `\n#### Checkpoint ${stamp()} (~${ev.chars} chars, ${ev.tools?.length || 0} tool calls)\n\`\`\`\n${body.slice(-1500)}\n\`\`\`\n`,
  );
}

async function gitStatusShort(cwd, maxLines = 30) {
  try {
    const { stdout } = await execFileAsync('git', ['status', '--short'], {
      cwd, windowsHide: true, timeout: 3000, encoding: 'utf8', maxBuffer: 512 * 1024,
    });
    const lines = String(stdout || '').trim().split(/\r?\n/).filter(Boolean);
    if (lines.length <= maxLines) return lines.join('\n');
    return [...lines.slice(0, maxLines), `... (+${lines.length - maxLines} more files)`].join('\n');
  } catch { return ''; }
}

// ---- 0-token Git shadow snapshot (refs/ only, never touches HEAD/index) ----
const GIT_SNAPSHOT_SCRIPTS = [
  path.join(os.homedir(), '.agents', 'scripts', 'git-snap.ps1'),
  path.join(os.homedir(), '.gemini', 'config', 'scripts', 'agy-snap.ps1'),
];

// Strictly fail-open: any missing repo/script/runtime yields null and the run continues.
async function createPreEditSnapshot(cwd, slug) {
  try {
    if (!cwd || !fs.existsSync(path.join(cwd, '.git'))) return null;
    const scriptPath = GIT_SNAPSHOT_SCRIPTS.find((p) => fs.existsSync(p));
    if (!scriptPath) return null;
    const label = 'router-' + slugify(slug || 'run', 40);
    const psArgs = ['-NoProfile', '-NonInteractive', '-File', scriptPath, '-RepoPath', cwd, '-Label', label];
    const opts = { windowsHide: true, timeout: 5000, encoding: 'utf8' };
    const run = async (bin) => execFileAsync(bin, psArgs, opts);
    let out;
    try {
      const r = await run('pwsh');
      out = `${r.stdout || ''}\n${r.stderr || ''}`;
    } catch (e) {
      if (e?.code === 'ETIMEDOUT' || e?.killed) return null;
      try {
        const r = await run('powershell');
        out = `${r.stdout || ''}\n${r.stderr || ''}`;
      } catch { return null; }
    }
    const match = out.match(/Snapshot\s+saved\s*:\s*(refs\/\S+)/);
    return match ? match[1] : null;
  } catch { return null; }
}

function progressNote(progressPath, allowProgressEdit = false) {
  if (!progressPath || !allowProgressEdit) return '';
  return `\n\nPlik postępu: ${progressPath}\nAktualizuj w nim sekcję "## Checklist" (zamieniaj "- [ ]" na "- [x]") po ukończeniu każdego większego kroku. Nie usuwaj istniejących wpisów.`;
}

function handoffNote(handoffContext, progressPath) {
  const hc = compressHandoffContext(handoffContext, { maxTailChars: HANDOFF_TAIL_CHARS });
  if (!hc) return '';
  const parts = [
    `\n\nHANDOFF (poprzednia trasa "${hc.routeId}" zakończyła się: ${hc.reasonType || 'error'}${hc.limitKind ? ' / ' + hc.limitKind : ''}${hc.error ? ' — ' + hc.error : ''}).`,
    progressPath ? `Kontynuuj na podstawie pliku postępu: ${progressPath}` : '',
    hc.tools?.length ? `Wykonane narzędzia: ${hc.tools.join(', ')}` : '',
    hc.gitStatus ? `Zmienione pliki (git status --short):\n${hc.gitStatus}` : '',
    hc.lastOutput ? `Ostatnie wyjście poprzedniego agenta (koniec, ostatnie ${HANDOFF_TAIL_CHARS} znaków):\n${hc.lastOutput}` : '',
    hc.attempts?.length > 1
      ? `Wcześniejsze trasy w tej kaskadzie:\n${hc.attempts.map((a) => `- ${a.routeId} [${a.reasonType}${a.limitKind ? '/' + a.limitKind : ''}]: ${a.error}`).join('\n')}`
      : '',
    'Kontynuuj od miejsca, w którym poprzedni agent zakończył. NIE powtarzaj już ukończonej pracy.',
  ];
  return '\n\n' + parts.filter(Boolean).join('\n');
}

async function delegate(args, { abortController = null, progressToken = null, externalTaskId = null } = {}) {
  const cfg = loadConfig(CONFIG_PATH);
  const effectiveAbort = abortController || new AbortController();
  const traceId = newTraceId();
  const rootSpanId = newSpanId();
  if (args.resume_session_id) {
    const meta = pausedMeta.get(args.resume_session_id) || null;
    pausedMeta.delete(args.resume_session_id);
    const r = await resumeAcpSession(args.resume_session_id, args.decision_reply);
    if (r.status === 'needs_decision' && meta) {
      pausedMeta.set(r.sessionId || args.resume_session_id, { ...meta, expiresAtMs: Date.now() + PAUSED_META_TTL_MS });
      return formatAcp(r, meta.route);
    }
    if (r.status === 'error' && meta) {
      const dur = Date.now() - (meta.startedAt || Date.now());
      recordUsageEvent({
        kind: 'delegate', routeId: meta.route.id, engine: meta.engineName, model: meta.route.model,
        family: routeFamily(meta.route),
        tier: meta.effectiveTier, status: 'error', durationMs: dur,
        reasonType: r.reasonType || 'error', limitKind: r.limitKind || null,
        inputTokens: 0, outputTokens: estimateTokens(r.partialText || ''), tokensEstimated: true,
        traceId: meta.traceId || traceId, spanId: newSpanId(), parentSpanId: meta.rootSpanId || rootSpanId,
        callerTag: meta.callerTag || null,
      });
    }
    if (r.status === 'ok' && meta) {
      const dur = Date.now() - (meta.startedAt || Date.now());
      const resSpanId = newSpanId();
      recordUsageEvent({
        kind: 'delegate', routeId: meta.route.id, engine: meta.engineName, model: meta.route.model,
        family: routeFamily(meta.route),
        tier: meta.effectiveTier, status: 'ok', durationMs: dur,
        inputTokens: r.usageUsed || estimateTokens(meta.intent || ''), outputTokens: estimateTokens(r.text), tokensEstimated: !r.usageUsed,
        traceId: meta.traceId || traceId, spanId: resSpanId, parentSpanId: meta.rootSpanId || rootSpanId,
        callerTag: meta.callerTag || null,
      });
      recentRuns.unshift({
        routeId: meta.route.id, engine: meta.engineName, model: meta.route.model, label: meta.route.label || meta.route.id,
        status: 'ok', durationMs: dur, finishedAt: new Date().toISOString(), taskPreview: meta.taskPreview || '(resumed)',
        appliedEffort: r.appliedEffort || null, appliedContextWindow: r.appliedContextWindow || null,
        reasonType: null, limitKind: null, progressPath: meta.progressPath || null, callerTag: meta.callerTag || null,
      });
      if (recentRuns.length > 8) recentRuns.length = 8;
      const post = await runPostCompletionPipeline({ ...meta, rawText: r.text, traceId: meta.traceId || traceId, parentSpanId: resSpanId });
      const md = header(meta.route, [], r, meta.progressPath) + post.text;
      return withState(md, {
        ok: true, routeId: meta.route.id, engine: meta.engineName, model: meta.route.model,
        family: routeFamily(meta.route), tier: meta.effectiveTier, text: md,
        changedFiles: post.changedFiles || [], w1Passed: post.w1Passed ?? null,
        w2BlockingCount: post.w2BlockingCount ?? null, snapshotRef: meta.snapshotRef || null,
        patch: null, boardCard: null,
      });
    }
    return formatAcp(r, meta?.route || { id: 'resumed-session', label: 'sesja wznowiona' });
  }
  if (!args.task_description) return text('Brak task_description.', true);
  const cwd = path.resolve(args.working_directory || process.cwd());
  if (!fs.existsSync(cwd)) return text(`working_directory nie istnieje: ${cwd}`, true);
  const allowEdits = args.allow_edits !== false;
  if (allowEdits && !args.allow_protected_paths && isProtectedPath(cwd, cfg.acp.blockedWritePaths)) {
    return text(`${MARKER}: Ścieżka robocza należy do chronionego katalogu (${cwd}). Potwierdź wyraźnie z użytkownikiem i przekaż allow_protected_paths=true lub użyj allow_edits=false.`);
  }
  // Split files vs images so binary images are never read as UTF-8 text.
  const rawFiles = Array.isArray(args.file_paths) ? args.file_paths : [];
  const filePaths = rawFiles.filter((p) => !isImagePath(p));
  const imagePaths = [
    ...(Array.isArray(args.image_paths) ? args.image_paths : []),
    ...rawFiles.filter((p) => isImagePath(p)),
  ];

  const goalMode = args.goal_mode === true;
  const callerTag = args.caller_tag ? String(args.caller_tag).trim().slice(0, 48) : null;
  const responseFormat = args.response_format === 'json' ? 'json' : 'markdown';
  const compactBoardCard = args.compact_board_card === true;
  const requestedTier = args.tier || (imagePaths.length ? 'multimodal' : 'auto');
  let classification = null;
  if (requestedTier === 'auto' && !imagePaths.length) {
    classification = classifyTaskComplexity({
      taskDescription: args.task_description,
      filePaths,
      imagePaths,
      cwd,
      allowEdits,
      goalMode,
    });
  }
  const effectiveTier = requestedTier === 'auto'
    ? (classification?.suggestedTier || 'auto')
    : requestedTier;
  const activeCooldowns = getAllCooldowns();
  const cbStore = getCircuitBreakerStore();
  const cbSnapshot = getCircuitBreakerSnapshot();
  const enginesAvailable = computeEnginesAvailable(cfg);
  const externalBalances = await fetchBalancesNonBlocking();
  const guardrails = computePlanGuardrailsStatus(cfg, { externalBalances });
  const exhaustedProviders = computeExhaustedProviders(externalBalances, guardrails);
  const routingStrategy = cfg.routing?.strategy || 'adaptive';
  const adaptiveScores = computeAdaptiveRouteScores({
    gamma: cfg.routing?.gamma ?? 0.85,
    minSamples: cfg.routing?.minSamples ?? 5,
    kind: 'delegate',
  });
  const taskCtx = inferTaskContext({ filePaths, kind: 'delegate' });
  const banditScores = routingStrategy === 'bandit'
    ? computeBanditScores({
      entries: readLedgerEntries(),
      langFamily: taskCtx.langFamily,
      kind: taskCtx.kind,
      gamma: cfg.routing?.banditGamma ?? 0.92,
    })
    : null;
  const activeLocks = getBusyEnginesSnapshot({ engineCaps: cfg.engineLimits || {} });
  const preflightOpts = {
    healthStats: computeRouteHealthMap(),
    checkKeys: true,
    enginesAvailable,
    exhaustedProviders,
    circuitBreakerSnapshot: cbSnapshot,
    adaptiveScores,
    banditScores,
    activeLocks,
    allowEdits: allowEdits && args.rest_apply_edits !== true,
    routingStrategy,
  };
  const routesWithoutCooldown = selectRoutes(cfg, {
    preferredModel: args.preferred_model,
    mode: args.mode || 'auto',
    strict: args.strict_model === true,
    tier: effectiveTier,
    strictTier: args.strict_tier === true,
    confidentialOnly: args.confidential_only === true,
    hasImages: imagePaths.length > 0,
    ...preflightOpts,
  });
  let routes = selectRoutes(cfg, {
    preferredModel: args.preferred_model,
    mode: args.mode || 'auto',
    strict: args.strict_model === true,
    tier: effectiveTier,
    strictTier: args.strict_tier === true,
    confidentialOnly: args.confidential_only === true,
    hasImages: imagePaths.length > 0,
    cooldowns: activeCooldowns,
    ...preflightOpts,
  });
  if (!routes.length) return text('Brak pasujących, włączonych tras w models.json.', true);

  // Gemini Tier 1 monthly budget guard (soft block): at/above the configured
  // threshold, paid gemini-family routes are skipped so the cascade falls back
  // (e.g. tier neon -> helium -> advanced) instead of burning the $10 budget. Strict
  // model selection bypasses the guard on purpose.
  const geminiBudget = cfg.budgets?.gemini ? computeMonthlyBudgetStatus(cfg, { family: 'gemini' }) : null;
  let budgetSkippedNote = null;
  if (geminiBudget?.blocked && args.strict_model !== true) {
    const kept = routes.filter((r) => routeFamily(r) !== 'gemini');
    if (kept.length && kept.length !== routes.length) {
      budgetSkippedNote = `- [budget] pominięto trasy Gemini Tier 1: przekroczono miękki limit $${geminiBudget.spentUsd.toFixed(2)}/$${geminiBudget.limitUsd.toFixed(2)} (~${geminiBudget.spentPln.toFixed(1)} zł)`;
      routes = kept;
    }
  }
  const geminiBudgetWarnNote = (geminiBudget?.warn && !geminiBudget.blocked)
    ? `⚠️ Budżet Gemini Tier 1: $${geminiBudget.spentUsd.toFixed(2)}/$${geminiBudget.limitUsd.toFixed(2)} (${geminiBudget.pct.toFixed(1)}%) — zbliża się miękka blokada.`
    : null;
  const skippedByCooldown = routesWithoutCooldown
    .filter((r) => activeCooldowns[r.id] && !routes.includes(r))
    .map((r) => `${r.id}(${activeCooldowns[r.id].kind})`);

  const goalTimeoutMs = goalMode ? (args.goal_timeout_ms === 0 ? 0 : (Number(args.goal_timeout_ms) > 0 ? Number(args.goal_timeout_ms) : 1800000)) : null;
  const memoryMode = args.memory_mode || 'read_auto';
  const mcpProfile = MCP_PROFILES.includes(args.mcp_profile) ? args.mcp_profile : 'auto';
  const fileContextMode = normalizeContextMode(args.file_context_mode || cfg.rest?.defaultFileContextMode, 'auto');
  const largeFiles = hasLargeContextFiles(filePaths, cwd);
  const bugbotMode = args.bugbot_mode || (allowEdits ? 'auto' : 'off');
  const maxFixRounds = Number.isFinite(Number(args.max_fix_rounds)) ? Math.max(0, Math.min(3, Number(args.max_fix_rounds))) : 2;

  let memContext = '';
  if (memoryMode !== 'off') {
    const rec = await recallSharedMemory({ cwd, taskDescription: args.task_description });
    if (rec.ok && rec.block) memContext = rec.block;
  }
  const acceptanceNote = args.acceptance_criteria
    ? `\n\nKryteria akceptacji:\n${String(args.acceptance_criteria).trim()}`
    : '';
  const baseTask = applyGoalMode(args.task_description, goalMode)
    + acceptanceNote
    + memContext
    + (memoryMode === 'read_auto' ? MEMORY_CAPTURE_INSTRUCTIONS : '');
  const task = baseTask;
  const maxFileChars = cfg.rest?.maxFileChars || 400000;

  const taskPreview = String(args.task_description).slice(0, 90);
  const taskId = externalTaskId || `run-${++activeSeq}-${Date.now()}`;
  let last = null; // { routeId, engine, model, label, status, startedAt, appliedEffort, appliedContextWindow }

  const registerActive = (route, engine, startedAtMs) => {
    activeTasks.set(taskId, {
      id: taskId, routeId: route.id, engine, model: route.model, label: route.label || route.id,
      startedAt: new Date(startedAtMs).toISOString(), taskPreview, note: null, callerTag,
    });
    notifyResourceUpdated(CAPABILITIES_URI);
  };

  // Live status for the GUI banner (rate-limit retry, handoff in progress).
  const emitActiveNote = (id, note) => {
    const t = activeTasks.get(id);
    if (t) t.note = note;
  };

  const stallTimeoutMs = args.stall_timeout_ms === 0 ? 0 : (Number(args.stall_timeout_ms) > 0 ? Number(args.stall_timeout_ms) : 90000);
  const checkpointEvery = args.checkpoint_every_chars === 0 ? 0 : (Number(args.checkpoint_every_chars) > 0 ? Number(args.checkpoint_every_chars) : 2000);
  const retryOnRateLimit = args.handoff_retry_limit !== false;
  const progressPath = initProgressLog(args, cwd, cfg);
  const secrets = secretValuesForConfig(cfg);
  registerKnownSecrets(secrets);
  let handoffContext = null;

  // One shadow snapshot before any ACP edit route can touch the working tree.
  const isolationMode = args.isolation === 'worktree_patch' ? 'worktree_patch' : (args.isolation === 'worktree' ? 'worktree' : 'none');
  const wantWorktree = allowEdits && isolationMode !== 'none' && routes.some((r) => r.type === 'acp' || args.rest_apply_edits === true);
  let snapshotRef = null;
  let worktreeInfo = null;
  let effectiveCwd = cwd;
  if (allowEdits && args.pre_snapshot !== false && (routes.some((r) => r.type === 'acp') || args.rest_apply_edits === true)) {
    snapshotRef = await createPreEditSnapshot(cwd, slugify(args.task_description));
    if (snapshotRef) appendProgressSafe(progressPath, `- [${stamp()}] SNAPSHOT ${snapshotRef} (pre-edit, 0 tokenów)`, secrets);
  }

  // SOTA-2: Competitive Best-of-N Worktree Tournament across distinct model families.
  if (args.mode === 'tournament' && allowEdits) {
    const tRes = await runWorktreeTournament({
      cfg, cwd, routes,
      maxCandidates: args.tournament_candidates || 2,
      snapshotRef, task, intent: String(args.task_description || '').slice(0, 400),
      filePaths, imagePaths, allowProtected: args.allow_protected_paths === true,
      verifyCommand: args.verify_command || null, decideCommandFn: safetyDecideCommand,
      secretValues: secrets, cooldowns: activeCooldowns, confidentialOnly: args.confidential_only === true,
      applyWinner: isolationMode !== 'worktree_patch',
      runCandidateFn: async ({ route: candRoute, worktreeDir, engineCfg, engineName }) => {
        if (candRoute.type === 'acp') {
          const lease = acquireEngineLease(engineName, { taskId: `${taskId}-t-${candRoute.id}`, cap: cfg.engineLimits?.[engineName] });
          try {
            const r = await runAcp({
              route: candRoute, acpCfg: engineCfg, task, cwd: worktreeDir,
              allowEdits: true, allowProtected: args.allow_protected_paths === true,
              filePaths, imagePaths, reasoningEffort: args.reasoning_effort || candRoute.defaultEffort || 'max',
              contextWindow: args.context_window || candRoute.defaultContextWindow || 'max',
              stallTimeoutMs, extraSecrets: secrets, permissionPolicy: resolvePermissionPolicy(cfg, effectiveTier),
              progressPath, fileContextMode, tier: effectiveTier, engineName, externalSignal: effectiveAbort.signal,
            });
            return { ok: r.status === 'ok', text: r.text, error: r.error };
          } finally { lease.release(); }
        }
        const restRes = await callRest({
          route: candRoute, task: task + REST_PATCH_INSTRUCTIONS, cwd: worktreeDir,
          filePaths, imagePaths, reasoningEffort: args.reasoning_effort || candRoute.defaultEffort || 'high',
          maxFileChars, stallTimeoutMs, fileContextMode, tier: effectiveTier, externalSignal: effectiveAbort.signal,
        });
        if (!restRes.ok) return { ok: false, error: restRes.reason };
        const blocks = parsePatchBlocks(restRes.text);
        if (!blocks.length) return { ok: false, error: 'no SEARCH/REPLACE blocks returned' };
        const applied = applyPatchBlocks({ blocks, cwd: worktreeDir, allowProtected: args.allow_protected_paths === true, blockedWritePaths: cfg.acp?.blockedWritePaths || [], decideFileToolFn: safetyDecideFileTool });
        return { ok: applied.ok, text: restRes.text, error: applied.ok ? null : `patch failed: ${applied.failedBlocks.map((b) => b.reason).join('; ')}` };
      },
    });
    if (tRes.ok && tRes.winner) {
      const w = tRes.winner;
      const card = buildCompactBoardCard({ routeId: w.route.id, family: w.family, callerTag, changedFiles: w.gate?.changedFiles || [], w1Passed: true, w2BlockingCount: 0, snapshotRef });
      const mdOut = `### Tournament Winner: ${w.route.label || w.route.id} (family: ${w.family})\n- Judge: ${tRes.judgeNote}\n- Applied: ${tRes.applied}\n\n${compactBoardCard ? card + '\n\n' : ''}${w.text}`;
      const payload = { ok: true, routeId: w.route.id, engine: w.route.engine || w.route.type, model: w.route.model, family: w.family, tier: effectiveTier, text: mdOut, changedFiles: w.gate?.changedFiles || [], w1Passed: true, w2BlockingCount: 0, snapshotRef, patch: isolationMode === 'worktree_patch' ? tRes.patch : null, boardCard: compactBoardCard ? card : null };
      return withState(responseFormat === 'json' ? JSON.stringify(payload, null, 2) : mdOut, payload);
    }
    const failPayload = { ok: false, routeId: 'tournament', engine: 'tournament', model: 'multi', family: 'multi', tier: effectiveTier, text: tRes.reason || 'tournament failed', changedFiles: [], w1Passed: false, w2BlockingCount: null, snapshotRef, patch: null, boardCard: null };
    return withState(responseFormat === 'json' ? JSON.stringify(failPayload, null, 2) : `Tournament nie powiódł się: ${tRes.reason}`, failPayload, true);
  }

  if (wantWorktree) {
    const wt = await createIsolatedWorktree(cwd, slugify(args.task_description), { baseRef: snapshotRef || 'HEAD' });
    if (wt?.ok && wt.worktreeDir) {
      worktreeInfo = wt;
      effectiveCwd = wt.worktreeDir;
      appendProgressSafe(progressPath, `- [${stamp()}] WORKTREE ${wt.worktreeDir} (isolated, mode=${isolationMode})`, secrets);
    }
  }

  const attempts = [];
  if (classification?.suggestedTier && requestedTier === 'auto') {
    attempts.push(`- [classifier] tier=auto -> ${effectiveTier} (${(classification.reasons || []).join(', ')})`);
  }
  if (budgetSkippedNote) attempts.push(budgetSkippedNote);
  if (skippedByCooldown.length) attempts.push(`- [cooldown] pominięto: ${skippedByCooldown.join(', ')}`);
  const failedRoutes = []; // cumulative, newest-last: what the next route is told
  const acpBrokenEngines = new Set();
  let sawContextOverflow = false;
  let progressStep = 0;

  // Fold one failed attempt into the handoff state the next route receives.
  const recordFailure = async (route, rType, error, extra = {}) => {
    const entry = { routeId: route.id, reasonType: rType, limitKind: extra.limitKind || null, error: redactSecrets(error || '', secrets) };
    failedRoutes.push(entry);
    const gStatus = extra.gitStatus !== undefined ? extra.gitStatus : await gitStatusShort(effectiveCwd);
    const lastOutput = extra.lastOutput ? redactSecrets(extra.lastOutput, secrets) : '';
    if (rType === 'limit' || rType === 'stall' || rType === 'timeout' || extra.tools?.length || lastOutput) {
      handoffContext = {
        routeId: route.id, reasonType: rType, limitKind: entry.limitKind, error: entry.error,
        tools: extra.tools || [], gitStatus: gStatus, lastOutput, attempts: [...failedRoutes],
      };
    }
    return entry;
  };
  let activeLiveSession = null;
  try {
    for (const route of routes) {
      if (effectiveAbort.signal.aborted) {
        attempts.push('- [cancelled] żądanie anulowane przez klienta MCP');
        break;
      }
      if (!args.strict_model && !cbStore.acquireProbe(route)) {
        attempts.push(`- ${route.id}: pominięto (CB probe in flight)`);
        continue;
      }
      const effectiveRoute = goalMode ? { ...route, timeoutMs: goalTimeoutMs, goalTimeoutMs } : route;
      const routeEffort = args.reasoning_effort || route.defaultEffort || 'max';
      const routeContext = args.context_window || route.defaultContextWindow || 'max';
      let routeTask = task + handoffNote(handoffContext, progressPath) + (route.type === 'acp' ? progressNote(progressPath, args.allow_progress_edit === true) : '');
      if (route.type === 'acp' && allowEdits && SAFETY_BOUNDARIES_PROMPT && !routeTask.includes(SAFETY_BOUNDARIES_PROMPT)) {
        routeTask += `\n\n${SAFETY_BOUNDARIES_PROMPT}`;
      }
      if (route.type === 'acp') {
        const engineName = route.engine || 'commandcode';
        if (acpBrokenEngines.has(engineName)) { cbStore.releaseProbe(route); attempts.push(`- ${route.id}: pominięto (ACP ${engineName} niedostępne)`); continue; }
        const engineCfg = resolveAcpEngine(cfg, engineName);
        if (!fs.existsSync(engineCfg.cliScript)) { cbStore.releaseProbe(route); acpBrokenEngines.add(engineName); attempts.push(`- ${route.id}: brak ${engineCfg.cliScript}`); continue; }
        const lease = acquireEngineLease(engineName, { taskId, cap: cfg.engineLimits?.[engineName] });
        if (!lease.acquired && routes.some((x) => x.id !== route.id && (x.engine || 'commandcode') !== engineName)) {
          cbStore.releaseProbe(route);
          attempts.push(`- ${route.id}: pominięto (silnik ${engineName} zajęty — engine lease)`);
          continue;
        }
        log('try ACP', engineName, route.id);
        progressStep++;
        emitProgress(progressToken, progressStep, routes.length, `START ACP ${route.id} (${engineName})`);
        appendProgressSafe(progressPath, `- [${stamp()}] START ACP ${route.id} (${engineName} · ${route.model})`, secrets);
        const startedAt = Date.now();
        const spanId = newSpanId();
        last = { routeId: route.id, engine: engineName, model: route.model, label: route.label || route.id, status: 'running', startedAt, callerTag };
        registerActive(route, engineName, startedAt);
        let checkpointAt = 0;
        const mcpServers = buildMcpServersForProfile(mcpProfile, {
          memoryMode, effectiveTier, engineName, canonicalPath: MCP_CANONICAL_PATH,
          taskDescription: args.task_description, filePaths, imagePaths,
          hasLargeFiles: largeFiles, fileContextMode,
          buildAdvancedServers: buildAdvancedMcpServers, log,
        });
        const effectiveMcpServers = engineCfg.supportsMcp === false ? [] : mcpServers;
        if (effectiveMcpServers.length) {
          appendProgressSafe(progressPath, `  - mcp(${mcpProfile}): ${effectiveMcpServers.map((s) => s.name).join(', ')}`, secrets);
          if (effectiveMcpServers.some((s) => s.name === 'artcraft') && !routeTask.includes(CREATIVE_MCP_HINT)) {
            routeTask += CREATIVE_MCP_HINT;
          }
          if (effectiveMcpServers.some((s) => s.name === 'fast') && !routeTask.includes(FAST_MCP_HINT)) {
            routeTask += FAST_MCP_HINT;
          }
        }
        const effectivePermissionPolicy = resolvePermissionPolicy(cfg, effectiveTier);
        const wantKeepAlive = allowEdits && bugbotMode !== 'off';
        const runOnce = () => runAcp({
          route: effectiveRoute, acpCfg: engineCfg, task: routeTask, cwd: effectiveCwd,
          allowEdits, allowProtected: args.allow_protected_paths === true, filePaths, imagePaths,
          reasoningEffort: routeEffort, contextWindow: routeContext, stallTimeoutMs,
          extraSecrets: secrets, mcpServers: effectiveMcpServers, permissionPolicy: effectivePermissionPolicy,
          progressPath, fileContextMode, tier: effectiveTier, engineName,
          externalSignal: effectiveAbort.signal, keepAlive: wantKeepAlive,
          onProgress: (ev) => {
            if (ev.type === 'tool') {
              appendProgressSafe(progressPath, `  - tool: ${ev.title}`, secrets);
              emitProgress(progressToken, progressStep, routes.length, `${route.id}: ${ev.title}`);
            } else if (ev.type === 'context_pack') {
              appendProgressSafe(progressPath, `  - context-pack(${ev.mode}): ${ev.outlinedFiles} large files outlined (${ev.rawChars} -> ${ev.packedChars} chars)`, secrets);
            } else if (ev.type === 'text') appendProgressSafe(progressPath, `  - output: ~${ev.chars} znaków`, secrets);
            else if (ev.type === 'checkpoint' && checkpointEvery > 0 && ev.chars - checkpointAt >= checkpointEvery) {
              checkpointAt = ev.chars;
              writeCheckpoint(progressPath, secrets, ev);
            } else if (ev.type === 'limit') {
              appendProgressSafe(progressPath, `  - limit: ${ev.limitKind || 'limit'} po ~${ev.chars} znakach`, secrets);
            } else if (ev.type === 'stall') {
              appendProgressSafe(progressPath, `  - stall: brak aktywności ${Math.round((ev.idleMs || 0) / 1000)} s`, secrets);
            } else if (ev.type === 'monitor') {
              const mins = (ev.elapsedMs / 60000).toFixed(1);
              appendProgressSafe(progressPath, `  - monitor: aktywna sesja (${mins} min, narzędzia: ${ev.toolsCount}, aktywne: ${ev.runningTools}, bezczynność: ${Math.round((ev.idleMs || 0) / 1000)} s)`, secrets);
              emitActiveNote(taskId, `aktywna (${mins} min, ${ev.toolsCount} narzędzi)`);
              emitProgress(progressToken, progressStep, routes.length, `${route.id}: aktywna (${mins} min)`);
            } else if (ev.type === 'monitor_extend') {
              const mins = (ev.elapsedMs / 60000).toFixed(1);
              const extMin = (ev.extendMs / 60000).toFixed(1);
              const capMin = (ev.hardCapMs / 60000).toFixed(1);
              appendProgressSafe(progressPath, `  - monitor: sesja nadal aktywna po ${mins} min — przedłużam okno (+${extMin} min, sufit ${capMin} min)`, secrets);
              emitActiveNote(taskId, `przedłużono okno (+${extMin} min, ${ev.toolsCount} narzędzi)`);
            }
          },
        });
        let r;
        try {
          r = await runOnce();
          // A rate limit is usually transient: one short pause beats losing the
          // session and re-briefing a fresh agent on the next route.
          if (!effectiveAbort.signal.aborted && retryOnRateLimit && r.status === 'error' && r.reasonType === 'limit' && r.limitKind === 'rate_limit') {
            const headerDelay = parseResetDelaySec(r.rateLimitHeaders);
            const backoffMs = headerDelay != null
              ? Math.min(30000, Math.max(2000, headerDelay * 1000))
              : Math.min(15000, 2000 * (1 + failedRoutes.length));
            appendProgressSafe(progressPath, `- [${stamp()}] RETRY ${route.id} po rate-limit (${backoffMs} ms)`, secrets);
            emitActiveNote(taskId, `rate-limit — ponawiam ${route.label || route.id} za ${Math.round(backoffMs / 1000)} s`);
            await new Promise((res2) => { const t = setTimeout(res2, backoffMs); t.unref?.(); });
            r = await runOnce();
          }
        } catch (err) {
          lease.release();
          cbStore.releaseProbe(route);
          throw err;
        }
        if (r.status === 'needs_decision') {
          cbStore.releaseProbe(route);
          lease.release();
          last.status = 'needs_decision';
          if (r.sessionId) {
            pausedMeta.set(r.sessionId, {
              cfg, cwd: effectiveCwd, route: effectiveRoute, engineCfg, engineName, allowEdits,
              allowProtected: args.allow_protected_paths === true,
              bugbotMode, maxFixRounds, memoryMode,
              confidentialOnly: args.confidential_only === true,
              intent: String(args.task_description || '').slice(0, 400),
              secrets, progressPath, effectiveTier, routeEffort, routeContext, stallTimeoutMs,
              startedAt, taskPreview, snapshotRef, traceId, rootSpanId, callerTag,
              expiresAtMs: Date.now() + PAUSED_META_TTL_MS,
            });
          }
          appendProgressSafe(progressPath, `- [${stamp()}] PAUSED (needs_decision) ${route.id}${r.pauseReason ? ` — ${r.pauseReason}` : ''}`, secrets);
          return text(r.message);
        }
        if (r.status === 'ok') {
          if (r.liveSession) activeLiveSession = r.liveSession;
          last = { ...last, status: 'ok', appliedEffort: r.appliedEffort, appliedContextWindow: r.appliedContextWindow };
          emitActiveNote(taskId, null);
          const pipelineCwd = worktreeInfo ? worktreeInfo.worktreeDir : cwd;
          let post;
          try {
            post = await runPostCompletionPipeline({
              cfg, cwd: pipelineCwd, route, engineCfg, engineName, rawText: r.text, allowEdits,
              allowProtected: args.allow_protected_paths === true,
              bugbotMode, maxFixRounds, memoryMode,
              confidentialOnly: args.confidential_only === true,
              intent: String(args.task_description || '').slice(0, 400),
              secrets, progressPath, effectiveTier, routeEffort, routeContext, stallTimeoutMs,
              snapshotRef: worktreeInfo ? (worktreeInfo.baseRef || 'HEAD') : snapshotRef,
              fallbackAcpRoutes: routes.filter((x) => x.type === 'acp' && x.id !== route.id),
              verifyCommand: args.verify_command || null,
              liveSession: r.liveSession || null,
              traceId, parentSpanId: spanId,
            });
          } finally {
            if (r.liveSession) { try { r.liveSession.close(); } catch { /* ignore */ } activeLiveSession = null; }
            lease.release();
            cbStore.releaseProbe(route);
          }
          recordUsageEvent({
            kind: 'delegate', routeId: route.id, engine: engineName, model: route.model, family: routeFamily(route),
            tier: effectiveTier, status: 'ok', durationMs: Date.now() - startedAt,
            inputTokens: r.usageUsed || estimateTokens(routeTask),
            outputTokens: estimateTokens(r.text),
            tokensEstimated: !r.usageUsed,
            traceId, spanId, parentSpanId: rootSpanId,
            w1Passed: post.w1Passed ?? null,
            w2BlockingCount: post.w2BlockingCount ?? null,
            callerTag,
          });
          appendProgressSafe(progressPath, `- [${stamp()}] DONE ${route.id} (${Date.now() - startedAt} ms)`, secrets);
          let outPatch = null;
          let worktreeApplyFailed = false;
          let worktreeApplyNote = '';
          if (worktreeInfo) {
            const patchRes = await extractWorktreePatch(worktreeInfo);
            outPatch = patchRes?.ok ? patchRes.patch : null;
            if (isolationMode === 'worktree' && outPatch?.trim()) {
              const applied = await applyWorktreePatch(cwd, outPatch);
              if (!applied?.ok) {
                worktreeApplyFailed = true;
                worktreeApplyNote = `\n\n⚠️ [worktree] Nie udało się automatycznie zaaplikować patcha do ${cwd} (${applied?.reason || 'conflict'}). Patch zachowany poniżej:\n\n\`\`\`diff\n${outPatch.slice(0, 24000)}\n\`\`\``;
                appendProgressSafe(progressPath, `- [${stamp()}] WORKTREE apply failed: ${applied?.reason || 'unknown'}`, secrets);
              } else {
                appendProgressSafe(progressPath, `- [${stamp()}] WORKTREE patch applied to ${cwd}`, secrets);
              }
            }
          }
          const boardCard = compactBoardCard
            ? buildCompactBoardCard({ routeId: route.id, family: routeFamily(route), callerTag, changedFiles: post.changedFiles || [], w1Passed: post.w1Passed ?? null, w2BlockingCount: post.w2BlockingCount ?? null, snapshotRef })
            : null;
          const mdOut = header(effectiveRoute, attempts, r, progressPath, snapshotRef)
            + (boardCard ? boardCard + '\n\n' : '')
            + post.text
            + worktreeApplyNote
            + (isolationMode === 'worktree_patch' && outPatch ? `\n\n\`\`\`diff\n${outPatch.slice(0, 24000)}\n\`\`\`` : '')
            + (r.modelApplied === false ? '\n\n(uwaga: nie potwierdzono przełączenia modelu ACP)' : '')
            + (routeFamily(route) === 'gemini' && geminiBudgetWarnNote ? `\n\n${geminiBudgetWarnNote}` : '');
          const payload = {
            ok: !worktreeApplyFailed,
            ...(worktreeApplyFailed ? { applyFailed: true } : {}),
            routeId: route.id, engine: engineName, model: route.model, family: routeFamily(route),
            tier: effectiveTier, text: mdOut, changedFiles: post.changedFiles || [],
            w1Passed: post.w1Passed ?? null, w2BlockingCount: post.w2BlockingCount ?? null,
            snapshotRef, patch: (isolationMode === 'worktree_patch' || worktreeApplyFailed) ? outPatch : null, boardCard,
          };
          return responseFormat === 'json'
            ? withState(JSON.stringify(payload, null, 2), payload, worktreeApplyFailed)
            : withState(mdOut, payload, worktreeApplyFailed);
        }
        lease.release();
        cbStore.releaseProbe(route);
        if (r.fatal) acpBrokenEngines.add(engineName);
        if (r.limitKind === 'context_length') sawContextOverflow = true;
        const rType = r.reasonType || 'error';
        recordUsageEvent({
          kind: 'delegate', routeId: route.id, engine: engineName, model: route.model, family: routeFamily(route),
          tier: effectiveTier, status: 'error', durationMs: Date.now() - startedAt, reasonType: rType, limitKind: r.limitKind || null,
          inputTokens: estimateTokens(routeTask), outputTokens: estimateTokens(r.partialText || ''), tokensEstimated: true,
          traceId, spanId, parentSpanId: rootSpanId,
        });
        attempts.push(`- ${route.id} [${rType}${r.limitKind ? '/' + r.limitKind : ''}]: ${r.error}`);
        last.status = 'error';
        last.reasonType = rType;
        last.limitKind = r.limitKind || null;
        const gStatus = await gitStatusShort(effectiveCwd);
        const lastOutput = r.partialText ? r.partialText.slice(-1500) : '';
        await recordFailure(route, rType, r.error, { limitKind: r.limitKind, tools: r.tools, gitStatus: gStatus, lastOutput });
        emitActiveNote(taskId, `handoff: ${route.label || route.id} → ${rType}${r.limitKind ? '/' + r.limitKind : ''}`);
        appendProgressSafe(progressPath, `- [${stamp()}] FAILED ${route.id} (${rType}${r.limitKind ? '/' + r.limitKind : ''}: ${r.error})`, secrets);
        appendProgressSafe(
          progressPath,
          `\n### Handoff after ${route.id} (${rType}${r.limitKind ? '/' + r.limitKind : ''}: ${r.error})\n` +
          (r.tools?.length ? `- Tools: ${r.tools.slice(-40).join(', ')}\n` : '') +
          (gStatus ? `- Git status:\n\`\`\`\n${gStatus}\n\`\`\`\n` : '') +
          (lastOutput ? `- Partial output:\n${lastOutput}\n` : ''),
          secrets,
        );
        log('ACP failed', route.id, rType, r.error);
      } else if (route.type === 'openai_chat') {
        log('try REST', route.id);
        progressStep++;
        emitProgress(progressToken, progressStep, routes.length, `START REST ${route.id}`);
        appendProgressSafe(progressPath, `- [${stamp()}] START REST ${route.id} (${route.model})`, secrets);
        const startedAt = Date.now();
        const spanId = newSpanId();
        last = { routeId: route.id, engine: 'rest', model: route.model, label: route.label || route.id, status: 'running', startedAt };
        registerActive(route, 'rest', startedAt);
        let checkpointAt = 0;
        const runRestOnce = () => callRest({
          route: effectiveRoute, task: routeTask, cwd: effectiveCwd, filePaths, imagePaths,
          reasoningEffort: routeEffort, maxFileChars, stallTimeoutMs,
          fileContextMode, tier: effectiveTier,
          compressThresholdChars: cfg.rest?.compressThresholdChars ?? null,
          targetFileChars: cfg.rest?.targetFileChars ?? null,
          forceTightContext: sawContextOverflow && fileContextMode === 'auto',
          externalSignal: effectiveAbort.signal,
          onProgress: (ev) => {
            if (ev.type === 'context_pack') {
              appendProgressSafe(progressPath, `  - context-pack(${ev.effectiveMode}${ev.forceTight ? '/tight' : ''}): ${ev.rawChars} -> ${ev.packedChars} chars (-${ev.savedPct}%, outline=${ev.filesOutlined})`, secrets);
            } else if (ev.type === 'text' && checkpointEvery > 0 && ev.chars - checkpointAt >= checkpointEvery) {
              checkpointAt = ev.chars;
              appendProgressSafe(progressPath, `  - stream: ~${ev.chars} znaków`, secrets);
            } else if (ev.type === 'checkpoint') {
              writeCheckpoint(progressPath, secrets, ev);
            }
          },
        });
        if (args.rest_apply_edits === true && allowEdits && !routeTask.includes('<<<<<<< SEARCH')) {
          routeTask += `\n\n${REST_PATCH_INSTRUCTIONS}`;
        }
        let r = await runRestOnce();
        // Same transient-rate-limit courtesy the ACP path gets: one short pause
        // before spending a different route's quota on the same request.
        if (!effectiveAbort.signal.aborted && retryOnRateLimit && !r.ok && r.reasonType === 'limit' && r.limitKind === 'rate_limit') {
          const headerDelay = parseResetDelaySec(r.rateLimitHeaders);
          const backoffMs = headerDelay != null
            ? Math.min(30000, Math.max(2000, headerDelay * 1000))
            : Math.min(15000, 2000 * (1 + failedRoutes.length));
          appendProgressSafe(progressPath, `- [${stamp()}] RETRY ${route.id} po rate-limit (${backoffMs} ms)`, secrets);
          emitActiveNote(taskId, `rate-limit — ponawiam ${route.label || route.id} za ${Math.round(backoffMs / 1000)} s`);
          await new Promise((res2) => { const t = setTimeout(res2, backoffMs); t.unref?.(); });
          r = await runRestOnce();
        }
        if (r.ok && r.needsDecision) {
          cbStore.releaseProbe(route);
          last.status = 'needs_decision';
          recordUsageEvent({
            kind: 'delegate', routeId: route.id, engine: 'rest', model: route.model, family: routeFamily(route),
            tier: effectiveTier, status: 'needs_decision', durationMs: Date.now() - startedAt, ttftMs: r.ttftMs || null,
            inputTokens: r.usage?.prompt_tokens || estimateTokens(routeTask),
            outputTokens: r.usage?.completion_tokens || estimateTokens(r.text),
            reasoningTokens: r.usage?.reasoning_tokens || 0,
            cachedTokens: r.usage?.cached_tokens || 0,
            tokensEstimated: !r.usage,
            rateLimitHeaders: r.rateLimitHeaders || null,
            traceId, spanId, parentSpanId: rootSpanId,
          });
          appendProgressSafe(progressPath, `- [${stamp()}] PAUSED (needs_decision) ${route.id}${r.pauseReason ? ` — ${r.pauseReason}` : ''}`, secrets);
          return text(r.text);
        }
        if (r.ok) {
          last = { ...last, status: 'ok', appliedEffort: null, appliedContextWindow: null };
          emitActiveNote(taskId, null);
          const pipelineCwd = worktreeInfo ? worktreeInfo.worktreeDir : cwd;
          let restAppliedFiles = [];
          let restPatchNote = '';
          let restEditsActive = false;
          if (args.rest_apply_edits === true && allowEdits) {
            const blocks = parsePatchBlocks(r.text);
            if (blocks.length) {
              const applied = applyPatchBlocks({
                blocks, cwd: pipelineCwd, allowProtected: args.allow_protected_paths === true,
                blockedWritePaths: cfg.acp?.blockedWritePaths || [], decideFileToolFn: safetyDecideFileTool,
              });
              restAppliedFiles = applied.appliedFiles || [];
              if (applied.ok && restAppliedFiles.length) {
                restEditsActive = true;
                restPatchNote = `\n\n> [fast-apply] Zaaplikowano bloki SEARCH/REPLACE do: ${restAppliedFiles.join(', ')}`;
                appendProgressSafe(progressPath, `- [${stamp()}] FAST-APPLY REST ${route.id}: ${restAppliedFiles.join(', ')}`, secrets);
              } else if (applied.failedBlocks?.length) {
                restPatchNote = `\n\n> [fast-apply] Nie udało się zaaplikować ${applied.failedBlocks.length} bloków: ${applied.failedBlocks.map((b) => `${b.file} (${b.reason})`).join('; ')}`;
              }
            }
          }
          let post;
          try {
            post = await runPostCompletionPipeline({
              cfg, cwd: pipelineCwd, route, engineCfg: null, engineName: 'rest', rawText: r.text + restPatchNote,
              allowEdits: restEditsActive, allowProtected: args.allow_protected_paths === true,
              bugbotMode: restEditsActive ? bugbotMode : 'off', maxFixRounds: restEditsActive ? 1 : 0, memoryMode,
              confidentialOnly: args.confidential_only === true,
              intent: String(args.task_description || '').slice(0, 400),
              secrets, progressPath, effectiveTier, routeEffort, routeContext, stallTimeoutMs,
              snapshotRef: worktreeInfo ? (worktreeInfo.baseRef || 'HEAD') : snapshotRef,
              verifyCommand: restEditsActive ? (args.verify_command || null) : null,
              traceId, parentSpanId: spanId,
            });
          } finally {
            cbStore.releaseProbe(route);
          }
          recordUsageEvent({
            kind: 'delegate', routeId: route.id, engine: 'rest', model: route.model, family: routeFamily(route),
            tier: effectiveTier, status: 'ok', durationMs: Date.now() - startedAt, ttftMs: r.ttftMs || null,
            inputTokens: r.usage?.prompt_tokens || estimateTokens(routeTask),
            outputTokens: r.usage?.completion_tokens || estimateTokens(r.text),
            reasoningTokens: r.usage?.reasoning_tokens || 0,
            cachedTokens: r.usage?.cached_tokens || 0,
            tokensEstimated: !r.usage,
            rateLimitHeaders: r.rateLimitHeaders || null,
            traceId, spanId, parentSpanId: rootSpanId,
            w1Passed: post.w1Passed ?? null,
            w2BlockingCount: post.w2BlockingCount ?? null,
            callerTag,
          });
          appendProgressSafe(progressPath, `- [${stamp()}] DONE ${route.id} (${Date.now() - startedAt} ms)`, secrets);
          let outPatch = null;
          let worktreeApplyFailed = false;
          let worktreeApplyNote = '';
          if (worktreeInfo && restEditsActive) {
            const patchRes = await extractWorktreePatch(worktreeInfo);
            outPatch = patchRes?.ok ? patchRes.patch : null;
            if (isolationMode === 'worktree' && outPatch?.trim()) {
              const applied = await applyWorktreePatch(cwd, outPatch);
              if (!applied?.ok) {
                worktreeApplyFailed = true;
                worktreeApplyNote = `\n\n⚠️ [worktree] Nie udało się automatycznie zaaplikować patcha do ${cwd} (${applied?.reason || 'conflict'}). Patch zachowany poniżej:\n\n\`\`\`diff\n${outPatch.slice(0, 24000)}\n\`\`\``;
                appendProgressSafe(progressPath, `- [${stamp()}] WORKTREE apply failed: ${applied?.reason || 'unknown'}`, secrets);
              } else {
                appendProgressSafe(progressPath, `- [${stamp()}] WORKTREE patch applied to ${cwd}`, secrets);
              }
            }
          }
          const boardCard = compactBoardCard
            ? buildCompactBoardCard({ routeId: route.id, family: routeFamily(route), callerTag, changedFiles: post.changedFiles || restAppliedFiles, w1Passed: post.w1Passed ?? null, w2BlockingCount: post.w2BlockingCount ?? null, snapshotRef })
            : null;
          const mdOut = header(effectiveRoute, attempts, {}, progressPath, snapshotRef) + (boardCard ? boardCard + '\n\n' : '') + post.text + worktreeApplyNote + (routeFamily(route) === 'gemini' && geminiBudgetWarnNote ? `\n\n${geminiBudgetWarnNote}` : '');
          const payload = {
            ok: !worktreeApplyFailed,
            ...(worktreeApplyFailed ? { applyFailed: true } : {}),
            routeId: route.id, engine: 'rest', model: route.model, family: routeFamily(route),
            tier: effectiveTier, text: mdOut, changedFiles: post.changedFiles || restAppliedFiles,
            w1Passed: post.w1Passed ?? null, w2BlockingCount: post.w2BlockingCount ?? null,
            snapshotRef, patch: (isolationMode === 'worktree_patch' || worktreeApplyFailed) ? outPatch : null, boardCard,
          };
          return responseFormat === 'json'
            ? withState(JSON.stringify(payload, null, 2), payload, worktreeApplyFailed)
            : withState(mdOut, payload, worktreeApplyFailed);
        }
        cbStore.releaseProbe(route);
        if (r.limitKind === 'context_length') sawContextOverflow = true;
        const rType = r.reasonType || (r.skipped ? 'skipped' : 'error');
        if (!r.skipped) {
          recordUsageEvent({
            kind: 'delegate', routeId: route.id, engine: 'rest', model: route.model, family: routeFamily(route),
            tier: effectiveTier, status: 'error', durationMs: Date.now() - startedAt, ttftMs: r.ttftMs || null,
            reasonType: rType, limitKind: r.limitKind || null,
            inputTokens: estimateTokens(routeTask), outputTokens: 0, tokensEstimated: true,
            rateLimitHeaders: r.rateLimitHeaders || null,
            traceId, spanId, parentSpanId: rootSpanId,
          });
        }
        attempts.push(`- ${route.id} [${rType}${r.limitKind ? '/' + r.limitKind : ''}]: ${r.skipped ? 'pominięto — ' : ''}${r.reason}`);
        last.status = 'error';
        last.reasonType = rType;
        last.limitKind = r.limitKind || null;
        const restLastOutput = r.partialText ? String(r.partialText).slice(-HANDOFF_TAIL_CHARS) : '';
        const restGStatus = '';
        await recordFailure(route, rType, r.reason, { limitKind: r.limitKind, lastOutput: r.partialText || '', gitStatus: '' });
        emitActiveNote(taskId, `handoff: ${route.label || route.id} → ${rType}${r.limitKind ? '/' + r.limitKind : ''}`);
        appendProgressSafe(progressPath, `- [${stamp()}] FAILED ${route.id} (${rType}${r.limitKind ? '/' + r.limitKind : ''}: ${r.reason})`, secrets);
        appendProgressSafe(
          progressPath,
          `\n### Handoff after ${route.id} (${rType}${r.limitKind ? '/' + r.limitKind : ''}: ${r.reason})\n` +
          (restGStatus ? `- Git status:\n\`\`\`\n${restGStatus}\n\`\`\`\n` : '') +
          (restLastOutput ? `- Partial output:\n${restLastOutput}\n` : ''),
          secrets,
        );
        log('REST failed', route.id, rType, r.reason);
      } else {
        cbStore.releaseProbe(route);
        attempts.push(`- ${route.id}: nieznany typ ${route.type}`);
      }
    }
    if (args.rollback_on_fail === true && snapshotRef && !worktreeInfo) {
      const rb = await rollbackFromSnapshot(cwd, snapshotRef);
      appendProgressSafe(progressPath, `- [${stamp()}] ROLLBACK ${snapshotRef}: ${rb?.ok ? 'OK' : rb?.error || 'failed'}`, secrets);
    }
    return text(`Wszystkie trasy zawiodły:\n${attempts.join('\n')}${progressPath ? `\n\nPlik postępu: ${progressPath}` : ''}\n\nUżyj natywnego subagenta fast-scout (flash) lub kontynuuj bezpośrednio w Antigravity.`, true);
  } finally {
    if (activeLiveSession) {
      try { activeLiveSession.close(); } catch { /* ignore */ }
      activeLiveSession = null;
    }
    if (worktreeInfo) {
      await removeIsolatedWorktree(cwd, worktreeInfo).catch(() => {});
    }
    activeTasks.delete(taskId);
    notifyResourceUpdated(CAPABILITIES_URI);
    if (last) {
      recentRuns.unshift({
        routeId: last.routeId, engine: last.engine, model: last.model, label: last.label,
        status: last.status === 'running' ? 'error' : last.status,
        durationMs: Date.now() - last.startedAt,
        finishedAt: new Date().toISOString(),
        taskPreview,
        appliedEffort: last.appliedEffort || null,
        appliedContextWindow: last.appliedContextWindow || null,
        reasonType: last.reasonType || null,
        limitKind: last.limitKind || null,
        progressPath: progressPath || null,
        callerTag: last.callerTag || callerTag || null,
      });
      if (recentRuns.length > 8) recentRuns.length = 8;
    }
  }
}

async function verifyMemoryCandidatesViaRoutine(cfg, candidates, cwd, secretValues, { confidentialOnly = false } = {}) {
  if (!candidates.length) return [];
  const cacheKey = makeCacheKey('memory_verify', candidates);
  const cached = sharedResponseCache.get(cacheKey);
  if (cached) return cached;
  const cds = getAllCooldowns();
  const routineRest = selectRoutes(cfg, {
    tier: 'routine',
    mode: 'rest_only',
    confidentialOnly,
    cooldowns: cds,
    checkKeys: true,
  });
  const nonOrFallback = selectRoutes(cfg, {
    tier: 'reviewer',
    mode: 'rest_only',
    confidentialOnly,
    cooldowns: cds,
    checkKeys: true,
  }).filter((r) => !/openrouter/i.test(r.id) && !routineRest.includes(r));
  const routes = [...routineRest.slice(0, 3), ...nonOrFallback.slice(0, 2)];
  if (!routes.length) return [];
  const prompt =
    'Verify each proposed repository memory note. Reply with one line per item: `1: APPROVE` or `1: REJECT (<reason>)`. ' +
    'Approve ONLY concrete, durable, non-trivial technical facts/traps (reject generic chatter or guesses):\n' +
    candidates.map((c, i) => `${i + 1}. ${c}`).join('\n');
  if (routes.length >= 2) {
    const t0 = Date.now();
    const h = await callRestHedged({
      routes: routes.slice(0, 2).map((rt) => ({ ...rt, timeoutMs: 25000 })),
      task: prompt, cwd, filePaths: [], reasoningEffort: 'low', maxFileChars: 10000, hedgeDelayMs: 4000,
    });
    if (h?.ok && h.route) {
      recordUsageEvent({
        kind: 'memory_verify', routeId: h.route.id, engine: 'rest', model: h.route.model, tier: 'routine',
        status: 'ok', durationMs: Date.now() - t0, ttftMs: h.ttftMs || null,
        inputTokens: h.usage?.prompt_tokens || estimateTokens(prompt),
        outputTokens: h.usage?.completion_tokens || estimateTokens(h.text || ''),
        tokensEstimated: !h.usage, savedAgyTurn: true,
      }, { skipCooldown: true });
      const approved = [];
      for (let i = 0; i < candidates.length; i++) {
        const re = new RegExp(`^\\s*(?:[-*]\\s*)?${i + 1}\\s*[:.)-]?\\s*APPROVE\\b`, 'im');
        if (re.test(h.text)) approved.push(candidates[i]);
      }
      sharedResponseCache.set(cacheKey, approved);
      return approved;
    }
  }
  for (const route of routes) {
    const t0 = Date.now();
    const r = await callRest({ route: { ...route, timeoutMs: 25000 }, task: prompt, cwd, filePaths: [], reasoningEffort: 'low', maxFileChars: 10000 });
    recordUsageEvent({
      kind: 'memory_verify', routeId: route.id, engine: 'rest', model: route.model, tier: 'routine',
      status: r.ok ? 'ok' : 'error', durationMs: Date.now() - t0, ttftMs: r.ttftMs || null,
      inputTokens: r.usage?.prompt_tokens || estimateTokens(prompt),
      outputTokens: r.usage?.completion_tokens || estimateTokens(r.text || ''),
      tokensEstimated: !r.usage, savedAgyTurn: true,
    }, { skipCooldown: true });
    if (r.ok) {
      const approved = [];
      for (let i = 0; i < candidates.length; i++) {
        const re = new RegExp(`^\\s*(?:[-*]\\s*)?${i + 1}\\s*[:.)-]?\\s*APPROVE\\b`, 'im');
        if (re.test(r.text)) approved.push(candidates[i]);
      }
      sharedResponseCache.set(cacheKey, approved);
      return approved;
    }
  }
  return [];
}

async function runPostCompletionPipeline({
  cfg, cwd, route, engineCfg, engineName, rawText, allowEdits, allowProtected,
  bugbotMode, maxFixRounds, memoryMode, confidentialOnly, intent,
  secrets, progressPath, effectiveTier, routeEffort, routeContext, stallTimeoutMs,
  snapshotRef = null, fallbackAcpRoutes = [], verifyCommand = null, liveSession = null,
  traceId = null, parentSpanId = null,
}) {
  const { candidates, strippedText } = memoryMode === 'read_auto'
    ? extractMemoryCandidates(rawText, secrets)
    : { candidates: [], strippedText: rawText };
  const deduped = candidates.length ? (await dedupCandidates(candidates)).accepted : [];

  const isGitRepo = fs.existsSync(path.join(cwd, '.git'));
  const baseRef = snapshotRef || null;
  const changed = isGitRepo && allowEdits ? getChangedFiles(cwd, { baseRef }) : [];
  const shouldRunBugbot = bugbotMode !== 'off' && allowEdits && isGitRepo && changed.length > 0;

  if (!shouldRunBugbot) {
    let memNote = '';
    if (deduped.length) {
      const approved = await verifyMemoryCandidatesViaRoutine(cfg, deduped, cwd, secrets, { confidentialOnly });
      if (approved.length) {
        const saved = await rememberApprovedCandidates(approved, { cwd, secretValues: secrets, changedFiles: changed });
        if (saved.saved.length) {
          memNote = `\n\n> [mnemon] Zapisano automatycznie ${saved.saved.length} zweryfikowanych faktów (importance=2, 0 tur AGY).`;
          appendProgressSafe(progressPath, `- [${stamp()}] MNEMON saved ${saved.saved.length} insights`, secrets);
        }
      }
    }
    return { text: strippedText + memNote, changedFiles: changed, w1Passed: null, w2BlockingCount: null };
  }

  const notes = [];
  const effectivePermissionPolicy = resolvePermissionPolicy(cfg, effectiveTier);
  let fixRoundsUsed = 0;
  let gate = await runQualityGateAsync({ cwd, baseRef, secretValues: secrets });
  let verifySummary = '';
  const maybeRunVerify = async () => {
    if (!verifyCommand) return { ok: true, skipped: true };
    const vr = await runVerifyCommand(verifyCommand, { cwd, decideCommandFn: safetyDecideCommand });
    if (!vr.allowed) {
      verifySummary = `\n> [verify_command] Pominięto (spoza allowlisty: ${vr.reason || 'blocked'}): \`${verifyCommand}\``;
      return { ok: true, skipped: true };
    }
    if (vr.ok) {
      verifySummary = `\n- **verify_command** [✅ PASS]: \`${verifyCommand}\` (${vr.durationMs} ms)`;
      return { ok: true, skipped: false };
    }
    verifySummary = `\n- **verify_command** [❌ FAIL]: \`${verifyCommand}\` (exit ${vr.exitCode})\n${(vr.stderr || vr.stdout || '').slice(0, 1500)}`;
    gate = { ...gate, ok: false, summary: `${gate.summary}${verifySummary}` };
    return { ok: false, skipped: false };
  };
  if (gate.ok && !gate.secretBlocked && verifyCommand) await maybeRunVerify();
  appendProgressSafe(progressPath, `- [${stamp()}] BUGBOT W1 (${gate.ok ? 'PASS' : 'FAIL'}, ${gate.changedFiles.length} files${baseRef ? ', scoped to snapshot' : ''})`, secrets);

  const runFixOnRoute = async (fixPrompt) => {
    // O-1: Reuse the live ACP session first (warm prefix cache + loaded AST/LSP/MCP).
    if (liveSession && typeof liveSession.promptFollowUp === 'function') {
      const t0 = Date.now();
      const reused = await liveSession.promptFollowUp(fixPrompt, { stallTimeoutMs });
      recordUsageEvent({
        kind: 'fix_loop', routeId: route.id, engine: engineName, model: route.model,
        family: routeFamily(route), tier: effectiveTier,
        status: reused.status === 'ok' ? 'ok' : 'error', durationMs: Date.now() - t0,
        inputTokens: estimateTokens(fixPrompt), outputTokens: estimateTokens(reused.text || ''),
        tokensEstimated: true, savedAgyTurn: true,
        traceId, spanId: newSpanId(), parentSpanId,
      });
      if (reused.status === 'needs_decision') {
        try { cancelPausedSession(reused.sessionId || liveSession.sessionId); } catch { /* ignore */ }
        try { liveSession.close?.(); } catch { /* ignore */ }
      }
      if (reused.status === 'ok') return reused;
    }
    // REST Fast-Apply 1-shot fix round when engineCfg is null (SOTA-1).
    if (!engineCfg && engineName === 'rest') {
      const t0 = Date.now();
      const rr = await callRest({
        route, task: `${fixPrompt}\n\n${REST_PATCH_INSTRUCTIONS}`, cwd,
        filePaths: gate.changedFiles.slice(0, 10), reasoningEffort: 'high', maxFileChars: 120000,
      });
      if (rr.ok) {
        const blks = parsePatchBlocks(rr.text);
        if (blks.length) {
          const ap = applyPatchBlocks({ blocks: blks, cwd, allowProtected, blockedWritePaths: cfg.acp?.blockedWritePaths || [], decideFileToolFn: safetyDecideFileTool });
          recordUsageEvent({
            kind: 'fix_loop', routeId: route.id, engine: 'rest', model: route.model,
            family: routeFamily(route), tier: effectiveTier,
            status: ap.ok ? 'ok' : 'error', durationMs: Date.now() - t0,
            inputTokens: rr.usage?.prompt_tokens || estimateTokens(fixPrompt),
            outputTokens: rr.usage?.completion_tokens || estimateTokens(rr.text || ''),
            tokensEstimated: !rr.usage, savedAgyTurn: true, traceId, spanId: newSpanId(), parentSpanId,
          });
          if (ap.ok) return { status: 'ok', text: rr.text };
        }
      }
      return { status: 'error' };
    }
    const candidatesFix = [{ route, acpCfg: engineCfg, engineName }];
    for (const fb of fallbackAcpRoutes.slice(0, 1)) {
      const fbEng = fb.engine || 'commandcode';
      const fbCfg = resolveAcpEngine(cfg, fbEng);
      if (fbCfg?.cliScript && fs.existsSync(fbCfg.cliScript)) {
        candidatesFix.push({ route: fb, acpCfg: fbCfg, engineName: fbEng });
      }
    }
    for (const cand of candidatesFix) {
      const t0 = Date.now();
      const fixRes = await runAcp({
        route: cand.route, acpCfg: cand.acpCfg, task: fixPrompt, cwd,
        allowEdits: true, allowProtected, filePaths: gate.changedFiles.slice(0, 15),
        reasoningEffort: routeEffort, contextWindow: routeContext, stallTimeoutMs,
        extraSecrets: secrets, permissionPolicy: effectivePermissionPolicy, progressPath,
      });
      if (fixRes.status === 'needs_decision') {
        cancelPausedSession(fixRes.sessionId);
        appendProgressSafe(progressPath, `- [${stamp()}] BUGBOT auto-fix paused for permission on ${cand.route.id} (cancelled)`, secrets);
        continue;
      }
      recordUsageEvent({
        kind: 'fix_loop', routeId: cand.route.id, engine: cand.engineName, model: cand.route.model,
        family: routeFamily(cand.route), tier: effectiveTier,
        status: fixRes.status === 'ok' ? 'ok' : 'error', durationMs: Date.now() - t0,
        inputTokens: estimateTokens(fixPrompt), outputTokens: estimateTokens(fixRes.text || ''),
        tokensEstimated: true, savedAgyTurn: true,
        traceId, spanId: newSpanId(), parentSpanId,
      });
      if (fixRes.status === 'ok') return fixRes;
    }
    return { status: 'error' };
  };

  // Auto-fix loop for Layer 1 failures (0 AGY turns!)
  while (!gate.ok && !gate.secretBlocked && (engineCfg || engineName === 'rest') && fixRoundsUsed < maxFixRounds) {
    fixRoundsUsed++;
    const fixPrompt =
      `Warstwa 1 (deterministyczna bramka jakości) wykryła błędy w Twoich zmianach. Napraw je i nie ruszaj niepowiązanych plików:\n\n${gate.summary}`;
    appendProgressSafe(progressPath, `- [${stamp()}] BUGBOT W1 auto-fix round ${fixRoundsUsed} on ${route.id}`, secrets);
    const fixRes = await runFixOnRoute(fixPrompt);
    if (fixRes.status !== 'ok') break;
    gate = await runQualityGateAsync({ cwd, baseRef, secretValues: secrets });
    if (gate.ok && !gate.secretBlocked && verifyCommand) await maybeRunVerify();
    appendProgressSafe(progressPath, `- [${stamp()}] BUGBOT W1 re-check after round ${fixRoundsUsed}: ${gate.ok ? 'PASS' : 'FAIL'}`, secrets);
  }

  notes.push(gate.summary + (verifySummary && !gate.summary.includes(verifySummary) ? verifySummary : ''));

  let review = null;
  let memSavedCount = 0;
  let w2FixRan = false;
  if (bugbotMode === 'auto' && gate.ok && !gate.secretBlocked) {
    review = await runDiffReview({
      cfg, cwd, baseRef, intent, authorRoute: route, confidentialOnly,
      memoryCandidates: deduped, secretValues: secrets,
      cooldowns: getAllCooldowns(),
      healthStats: computeRouteHealthMap(),
      enginesAvailable: computeEnginesAvailable(cfg),
      onUsage: (ev) => recordUsageEvent({ ...ev, traceId, spanId: newSpanId(), parentSpanId, w1Passed: gate.ok }),
    });
    appendProgressSafe(progressPath, `- [${stamp()}] BUGBOT W2 (${review.routeId || 'skip'}: blocking=${review.blocking?.length || 0}, shouldFix=${review.shouldFix?.length || 0})`, secrets);

    if (review.memoryApproved?.length) {
      const saved = await rememberApprovedCandidates(review.memoryApproved, { cwd, secretValues: secrets, changedFiles: gate.changedFiles });
      memSavedCount = saved.saved.length;
      if (memSavedCount) appendProgressSafe(progressPath, `- [${stamp()}] MNEMON saved ${memSavedCount} W2-verified insights`, secrets);
    }

    // 1 auto-fix round for W2 Blocking findings + re-run W1 (0 AGY turns!)
    if (review.ok && !review.skipped && review.blocking?.length && (engineCfg || engineName === 'rest') && fixRoundsUsed < maxFixRounds) {
      fixRoundsUsed++;
      const fixPrompt =
        `Warstwa 2 (cross-model Bugbot: ${review.routeId}) znalazła błędy Blocking w Twoim diffie. Napraw wyłącznie poniższe problemy:\n\n` +
        review.blocking.map((b) => `- ${b}`).join('\n');
      appendProgressSafe(progressPath, `- [${stamp()}] BUGBOT W2 auto-fix round ${fixRoundsUsed} on ${route.id}`, secrets);
      const fixRes = await runFixOnRoute(fixPrompt);
      if (fixRes.status === 'ok') {
        w2FixRan = true;
        gate = await runQualityGateAsync({ cwd, baseRef, secretValues: secrets });
        if (gate.ok && !gate.secretBlocked && verifyCommand) await maybeRunVerify();
        notes.push(
          `\n### Ponowna Warstwa 1 po poprawce W2 (${gate.ok ? 'PASS' : 'FAIL — WYMAGA UWAGI AGY'})\n${gate.summary}`,
        );
      }
    }

    if (review.ok && !review.skipped) {
      const sameFamWarn = review.sameFamilyFallback ? ' · ⚠️ FALLBACK NA RODZINĘ AUTORA' : '';
      const fixNote = w2FixRan ? ' *(wykonano automatyczną rundę naprawczą po tym przeglądzie)*' : '';
      const cacheNote = review.cached ? ' · cache' : (review.hedged ? ' · hedged' : '');
      notes.push(
        `\n### Warstwa 2 — Cross-Model Review (${review.routeId} · rodzina: ${review.family}, wykluczono: ${review.excludedFamily || 'brak'}${sameFamWarn}${cacheNote}, ${review.durationMs} ms)${fixNote}\n` +
        (review.noIssues ? '✅ `NO_ISSUES`' : review.reviewBody),
      );
    } else if (!review.ok) {
      notes.push(`\n### Warstwa 2 — Pominięto/Błąd\n${review.reason}`);
    }
  } else if (gate.ok && !gate.secretBlocked && deduped.length) {
    // Only verify & save memory candidates when Layer 1 passed (never persist notes from broken runs)
    const approved = await verifyMemoryCandidatesViaRoutine(cfg, deduped, cwd, secrets, { confidentialOnly });
    if (approved.length) memSavedCount = (await rememberApprovedCandidates(approved, { cwd, secretValues: secrets, changedFiles: gate.changedFiles })).saved.length;
  }

  if (memSavedCount) {
    notes.push(`\n> [mnemon] Zapisano automatycznie ${memSavedCount} zweryfikowanych faktów (importance=2, 0 tur AGY).`);
  }
  if (fixRoundsUsed) {
    notes.push(`> [bugbot] Wykonano ${fixRoundsUsed} automatycznych rund naprawczych wewnątrz routera (0 dodatkowych tur AGY).`);
  }

  return {
    text: `${strippedText}\n\n---\n${notes.join('\n')}`,
    changedFiles: gate.changedFiles || changed,
    w1Passed: gate.ok,
    w2BlockingCount: review?.ok ? (review.blocking?.length || 0) : null,
  };
}

function header(route, attempts, r = {}, progressPath = null, snapshotRef = null) {
  const kind = route.type === 'acp' ? `ACP${route.engine ? ' · ' + route.engine : ''}` : 'REST';
  let h = `### Wynik: ${route.label || route.id} [${kind} · ${route.model}]\n`;
  const applied = [];
  if (r.appliedEffort) applied.push(`effort: ${r.appliedEffort}`);
  if (r.appliedContextWindow) applied.push(`kontekst: ${r.appliedContextWindow}`);
  if (applied.length) h += `Ustawienia: ${applied.join(' · ')}\n`;
  if (route.goalTimeoutMs) h += `Goal mode: timeout ${route.goalTimeoutMs} ms\n`;
  if (r.limitKind) h += `Wykryty limit: ${r.limitKind}\n`;
  if (snapshotRef) h += `> Pre-edit snapshot: ${snapshotRef}\n`;
  if (progressPath) h += `Plik postępu: ${progressPath}\n`;
  if (attempts.length) h += `Wcześniejsze próby:\n${attempts.join('\n')}\n`;
  return h + '\n';
}

function computeEnginesAvailable(cfg) {
  const enginesAvailable = {};
  for (const name of Object.keys(cfg.acpEngines || { commandcode: cfg.acp })) {
    const engine = resolveAcpEngine(cfg, name);
    enginesAvailable[name] = Boolean(engine.cliScript && fs.existsSync(engine.cliScript));
  }
  if (!Object.keys(enginesAvailable).length) {
    enginesAvailable.commandcode = Boolean(cfg.acp?.cliScript && fs.existsSync(cfg.acp.cliScript));
  }
  return enginesAvailable;
}

// O-3: Stale-While-Revalidate (0ms when stale data exists; short cold-start cap).
async function fetchBalancesNonBlocking(timeoutMs = 600) {
  const { data, stale } = getStaleOrCachedExternalBalances();
  if (data) {
    if (stale) fetchExternalBalances({ force: false }).catch(() => {});
    return data;
  }
  let timer = null;
  try {
    return await Promise.race([
      fetchExternalBalances({ force: false }),
      new Promise((resolve) => {
        timer = setTimeout(() => resolve(getCachedExternalBalances()), timeoutMs);
        timer.unref?.();
      }),
    ]);
  } catch {
    return getCachedExternalBalances();
  } finally {
    if (timer) clearTimeout(timer);
  }
}

// Secret-free snapshot (only env var NAMES + booleans).
async function buildRouterState() {
  const cfg = loadConfig(CONFIG_PATH);
  const healthChecks = await Promise.all(
    cfg.cascade.map((r) => (r.localHealthCheck ? probeTcpPort(r.baseUrl, 800) : Promise.resolve(null))),
  );
  const routes = [];
  let rank = 1;
  for (let i = 0; i < cfg.cascade.length; i++) {
    const r = cfg.cascade[i];
    routes.push({
      rank: rank++, id: r.id, enabled: r.enabled !== false, type: r.type, engine: r.engine || (r.type === 'acp' ? 'commandcode' : 'rest'),
      label: r.label || r.id, model: r.model,
      baseUrl: r.baseUrl || null, apiKeyEnv: r.apiKeyEnv || null,
      keySet: r.type === 'openai_chat' ? Boolean(process.env[r.apiKeyEnv]) : null,
      localHealthCheck: Boolean(r.localHealthCheck),
      localOnline: r.localHealthCheck ? healthChecks[i] : null,
      aliases: r.aliases || [], tags: r.tags || [], timeoutMs: r.timeoutMs || 60000,
      defaultEffort: r.defaultEffort || null,
      defaultContextWindow: r.defaultContextWindow || null,
    });
  }
  const enginesAvailable = computeEnginesAvailable(cfg);
  const tiers = {};
  for (const name of TIER_NAMES) {
    const t = cfg.tiers?.[name];
    tiers[name] = {
      name,
      label: t?.label || name,
      description: t?.description || '',
      fallbackTier: t?.fallbackTier || null,
      permissionPolicy: (t?.permissionPolicy && VALID_PERMISSION_POLICIES.has(t.permissionPolicy)) ? t.permissionPolicy : 'inherit',
      routes: Array.isArray(t?.routes) ? t.routes.filter((id) => routes.some((r) => r.id === id)) : [],
    };
  }
  const usageToday = readUsageSummary({ period: 'today' });
  const svc = detectOptionalServices(cfg);
  const proMode = (svc.geminiApiKey && svc.geminiCli) ? 'active' : ((svc.geminiApiKey || svc.geminiCli || svc.colabMcp || svc.gcloud || svc.firebase) ? 'partial' : 'standalone');
  const recentTracesMap = new Map();
  for (const ev of readLedgerEntries().slice(-60).reverse()) {
    if (!ev?.traceId) continue;
    if (!recentTracesMap.has(ev.traceId)) recentTracesMap.set(ev.traceId, []);
    recentTracesMap.get(ev.traceId).push({
      routeId: ev.routeId, kind: ev.kind, engine: ev.engine, status: ev.status,
      durationMs: ev.durationMs, ttftMs: ev.ttftMs ?? null, limitKind: ev.limitKind ?? null, ts: ev.ts,
    });
    if (recentTracesMap.size >= 12) break;
  }
  const recentTraces = [...recentTracesMap.entries()].map(([traceId, spans]) => ({ traceId, spans: spans.reverse() }));
  return {
    version: '3.2.0',
    routingStrategy: cfg.routing?.strategy || 'adaptive',
    engineLeases: getActiveLeasesSnapshot(),
    configPath: CONFIG_PATH,
    configFileUri: 'file:///' + CONFIG_PATH.replace(/\\/g, '/'),
    cliScript: cfg.acp.cliScript,
    cliAvailable: fs.existsSync(cfg.acp.cliScript),
    acpPermissionPolicy: resolvePermissionPolicy(cfg, null),
    enginesAvailable,
    pausedSessionsCount: pausedSessions.size,
    updatedAt: new Date().toISOString(),
    locale: process.env.AGY_LOCALE || process.env.LC_ALL || process.env.LANG || Intl.DateTimeFormat().resolvedOptions().locale || 'en',
    activeTasks: [...activeTasks.values()],
    recentRuns: [...recentRuns],
    routes,
    tiers,
    cooldowns: getAllCooldowns(),
    circuitBreakers: getCircuitBreakerSnapshot(),
    adaptiveScores: computeAdaptiveRouteScores({ gamma: cfg.routing?.gamma ?? 0.85, minSamples: cfg.routing?.minSamples ?? 5 }),
    recentTraces,
    usageToday: usageToday.totals,
    budgets: computeAllMonthlyCosts(cfg),
    planGuardrails: computePlanGuardrailsStatus(cfg, { externalBalances: getCachedExternalBalances() }),
    proServices: svc,
    proMode,
  };
}

async function handleGeminiProAction(a) {
  const cfg = loadConfig(CONFIG_PATH);
  const action = String(a?.action || '').trim();
  let res;
  try {
    switch (action) {
      case 'batch_submit':
        res = await submitGeminiBatch({ cfg, model: a.model, requests: a.requests });
        break;
      case 'batch_status':
        res = await getGeminiBatchStatus({ name: a.name });
        break;
      case 'cache_create':
        res = await createGeminiCache({
          cfg,
          model: a.model,
          contents: a.contents,
          systemInstruction: a.systemInstruction,
          ttlSeconds: a.ttlSeconds,
          displayName: a.displayName,
        });
        break;
      case 'cache_generate':
        res = await generateWithGeminiCache({
          cfg,
          model: a.model,
          cachedContent: a.cachedContent,
          prompt: a.prompt,
        });
        break;
      case 'cache_delete':
        res = await deleteGeminiCache({ name: a.name });
        break;
      case 'gemini_cli_qa':
        if (a.cwd && !fs.existsSync(a.cwd)) {
          res = { ok: false, error: `cwd does not exist: ${a.cwd}` };
        } else {
          res = await runGeminiCliReadonly({ cfg, prompt: a.prompt, cwd: a.cwd });
        }
        break;
      case 'log_colab_ccu':
        res = recordColabCcuUsage({ cfg, gpu: a.gpu, minutes: a.minutes, ccu: a.ccu, note: a.note });
        break;
      default:
        res = { ok: false, error: `Unknown gemini_pro_action: ${action}` };
    }
  } catch (e) {
    res = { ok: false, error: e?.message || String(e) };
  }
  const statusTag = res?.ok ? 'OK' : (res?.unavailable ? 'UNAVAILABLE' : (res?.blocked ? 'BLOCKED' : (res?.disabled ? 'DISABLED' : 'ERROR')));
  const detail = res?.reason || res?.error || res?.fallbackHint || res?.name || (res?.text ? String(res.text).slice(0, 240) : '');
  const summary = `gemini_pro_action(${action}): ${statusTag}${detail ? ` — ${detail}` : ''}`;
  const isError = Boolean(!res?.ok && !res?.unavailable && !res?.blocked && !res?.disabled);
  const safeJson = redactSecrets(JSON.stringify(res, null, 2), secretValuesForConfig(cfg));
  return withState(`${summary}\n\n${safeJson}`, res, isError);
}

async function listModels() {
  const st = await buildRouterState();
  const engineLine = Object.entries(st.enginesAvailable).map(([n, ok]) => `${n}: ${ok ? 'OK' : 'BRAK'}`).join(' · ');
  const lines = [`Config: ${st.configPath}`, `Command Code CLI: ${st.cliAvailable ? 'OK' : 'BRAK'} (${st.cliScript})`, `Silniki ACP: ${engineLine}`, `Uprawnienia ACP: ${st.acpPermissionPolicy}`, ''];
  lines.push('| # | id | typ | silnik | model | enabled | klucz (env) | lokalna usługa |', '|---|----|-----|--------|-------|---------|-------------|----------------|');
  for (const r of st.routes) {
    const key = r.type === 'openai_chat' ? `${r.apiKeyEnv}=${r.keySet ? 'ustawiony' : 'BRAK'}` : '— (BYOK)';
    const local = r.localHealthCheck ? (r.localOnline ? 'online' : 'offline') : '—';
    lines.push(`| ${r.rank} | ${r.id} | ${r.type} | ${r.engine} | ${r.model} | ${r.enabled} | ${key} | ${local} |`);
  }
  return withState(lines.join('\n'), st);
}

const ENV_NAME = /^[A-Z][A-Z0-9_]{2,}$/;

function manage(args) {
  const cfg = loadConfig(CONFIG_PATH);
  const find = (id) => cfg.cascade.find((r) => r.id === id);
  switch (args.action) {
    case 'add_route': {
      const r = args.route;
      if (!r || !r.id || !r.type || !r.model) return text('route wymaga id, type, model.', true);
      if (!['acp', 'openai_chat'].includes(r.type)) return text('type: acp | openai_chat.', true);
      if (find(r.id)) return text(`Trasa ${r.id} już istnieje.`, true);
      if (r.type === 'openai_chat') {
        if (!r.baseUrl || !r.apiKeyEnv) return text('openai_chat wymaga baseUrl i apiKeyEnv.', true);
        if (!ENV_NAME.test(r.apiKeyEnv)) return text('apiKeyEnv musi być NAZWĄ zmiennej środowiskowej (np. MY_API_KEY), nie samym kluczem.', true);
      }
      cfg.cascade.push({ enabled: true, aliases: [], tags: [], timeoutMs: 60000, ...r });
      break;
    }
    case 'remove_route': {
      const i = cfg.cascade.findIndex((r) => r.id === args.id);
      if (i < 0) return text(`Brak trasy ${args.id}.`, true);
      cfg.cascade.splice(i, 1);
      if (cfg.tiers && typeof cfg.tiers === 'object') {
        for (const t of Object.values(cfg.tiers)) {
          if (Array.isArray(t?.routes)) t.routes = t.routes.filter((id) => id !== args.id);
        }
      }
      break;
    }
    case 'toggle_route': {
      const r = find(args.id);
      if (!r) return text(`Brak trasy ${args.id}.`, true);
      r.enabled = typeof args.enabled === 'boolean' ? args.enabled : r.enabled === false;
      break;
    }
    case 'reorder_cascade': {
      const order = args.order || [];
      const picked = order.map(find).filter(Boolean);
      cfg.cascade = [...picked, ...cfg.cascade.filter((r) => !picked.includes(r))];
      break;
    }
    case 'set_default_acp_model': {
      const r = cfg.cascade.find((x) => x.type === 'acp' && (x.id === args.model_id || x.model === args.model_id));
      if (!r) return text(`Brak trasy ACP: ${args.model_id}.`, true);
      cfg.cascade = [r, ...cfg.cascade.filter((x) => x !== r)];
      break;
    }
    case 'reorder_tier': {
      const tName = args.tier;
      if (!tName || !cfg.tiers?.[tName]) return text(`Nieznany tier: ${tName}.`, true);
      const valid = (args.order || []).filter((id) => Boolean(find(id)));
      const existing = cfg.tiers[tName].routes || [];
      cfg.tiers[tName].routes = [...valid, ...existing.filter((id) => !valid.includes(id))];
      break;
    }
    case 'assign_tier_route': {
      const tName = args.tier;
      if (!tName || !cfg.tiers?.[tName]) return text(`Nieznany tier: ${tName}.`, true);
      if (!find(args.id)) return text(`Brak trasy ${args.id}.`, true);
      const list = cfg.tiers[tName].routes || (cfg.tiers[tName].routes = []);
      if (!list.includes(args.id)) list.push(args.id);
      break;
    }
    case 'remove_tier_route': {
      const tName = args.tier;
      if (!tName || !cfg.tiers?.[tName]) return text(`Nieznany tier: ${tName}.`, true);
      cfg.tiers[tName].routes = (cfg.tiers[tName].routes || []).filter((id) => id !== args.id);
      break;
    }
    case 'set_tier_fallback': {
      const tName = args.tier;
      if (!tName || !cfg.tiers?.[tName]) return text(`Nieznany tier: ${tName}.`, true);
      const fb = String(args.fallbackTier || '').trim();
      if (fb && !cfg.tiers[fb]) return text(`Nieznany fallbackTier: ${fb}.`, true);
      if (fb === tName) return text('fallbackTier nie może wskazywać na ten sam tier.', true);
      cfg.tiers[tName].fallbackTier = fb || null;
      break;
    }
    case 'clear_cooldown': {
      if (args.id) {
        const cleared = clearRouteCooldown(args.id);
        return text(cleared ? `Wyczyszczono cooldown dla ${args.id}.` : `Brak aktywnego cooldownu dla ${args.id}.`);
      }
      const n = clearAllCooldowns({ kind: args.kind || null });
      return text(`Wyczyszczono cooldowny (${n}${args.kind ? `, typ: ${args.kind}` : ''}).`);
    }
    case 'set_permission_policy': {
      const policy = String(args.policy || '').trim();
      const tName = args.tier ? String(args.tier).trim() : '';
      if (tName) {
        if (!cfg.tiers?.[tName]) return text(`Nieznany tier: ${tName}.`, true);
        if (policy === 'inherit' || policy === '') {
          delete cfg.tiers[tName].permissionPolicy;
        } else if (VALID_PERMISSION_POLICIES.has(policy)) {
          cfg.tiers[tName].permissionPolicy = policy;
        } else {
          return text(`Nieznana polityka uprawnień: ${policy} (dozwolone: turbo, edits_only, ask, inherit).`, true);
        }
      } else {
        if (policy === 'inherit') {
          return text('Polityka "inherit" jest dozwolona tylko przy wskazaniu konkretnego tieru (tier).', true);
        }
        if (!VALID_PERMISSION_POLICIES.has(policy)) {
          return text(`Nieznana polityka uprawnień: ${policy} (dozwolone: turbo, edits_only, ask).`, true);
        }
        cfg.acp.permissionPolicy = policy;
      }
      saveConfig(CONFIG_PATH, cfg);
      return text(`OK: set_permission_policy (${tName ? `tier ${tName}` : 'global'} -> ${tName && (policy === 'inherit' || policy === '') ? 'inherit' : policy}).`);
    }
    case 'set_routing_strategy': {
      const strategy = String(args.strategy || '').trim();
      if (!['bandit', 'adaptive', 'static'].includes(strategy)) {
        return text(`Nieznana strategia: ${strategy} (dozwolone: bandit, adaptive, static).`, true);
      }
      cfg.routing = { ...(cfg.routing || {}), strategy };
      saveConfig(CONFIG_PATH, cfg);
      return text(`OK: set_routing_strategy (${strategy}).`);
    }
    default:
      return text(`Nieznana akcja: ${args.action}`, true);
  }
  saveConfig(CONFIG_PATH, cfg);
  return text(`OK: ${args.action}. Kolejność: ${cfg.cascade.map((r) => r.id + (r.enabled === false ? '(off)' : '')).join(' > ')}`);
}

// App-only actions used by the GUI. Always returns fresh structuredContent.
async function appAction(args) {
  const fresh = async (extra = {}) => ({ ...(await buildRouterState()), ...extra });
  const bad = async (m) => withState(m, await fresh({ error: m }), true);
  const done = async (m, extra = {}) => withState(m, await fresh({ notice: m, ...extra }));
  switch (args.action) {
    case 'refresh':
      return done('Odświeżono.');
    case 'toggle': {
      const r = manage({ action: 'toggle_route', id: args.id, enabled: args.enabled });
      return r.isError ? bad(r.content[0].text) : done(`Przełączono ${args.id}.`);
    }
    case 'add_route': {
      const r = manage({ action: 'add_route', route: args.route });
      return r.isError ? bad(r.content[0].text) : done(`Dodano trasę ${args.route.id}.`);
    }
    case 'remove_route': {
      const r = manage({ action: 'remove_route', id: args.id });
      return r.isError ? bad(r.content[0].text) : done(`Usunięto ${args.id}.`);
    }
    case 'move':
    case 'set_primary': {
      const cfg = loadConfig(CONFIG_PATH);
      const i = cfg.cascade.findIndex((r) => r.id === args.id);
      if (i < 0) return bad(`Brak trasy ${args.id}.`);
      if (args.action === 'set_primary') {
        const [r] = cfg.cascade.splice(i, 1);
        cfg.cascade.unshift(r);
      } else {
        const j = i + (args.direction === 'up' ? -1 : 1);
        if (j < 0 || j >= cfg.cascade.length) return bad('Nie można przesunąć dalej.');
        [cfg.cascade[i], cfg.cascade[j]] = [cfg.cascade[j], cfg.cascade[i]];
      }
      saveConfig(CONFIG_PATH, cfg);
      return done(args.action === 'set_primary' ? `${args.id} ustawiono jako #1.` : `Przesunięto ${args.id}.`);
    }
    case 'test_route': {
      const cfg = loadConfig(CONFIG_PATH);
      const r = cfg.cascade.find((x) => x.id === args.id);
      if (!r) return bad(`Brak trasy ${args.id}.`);
      const t0 = Date.now();
      let res;
      if (r.type === 'openai_chat') {
        const q = await callRest({ route: { ...r, timeoutMs: 20000 }, task: 'Reply with exactly: OK', cwd: process.cwd(), filePaths: [], maxFileChars: cfg.rest?.maxFileChars || 400000 });
        res = { ok: q.ok, detail: q.ok ? String(q.text).slice(0, 80) : q.reason };
      } else {
        res = await probeAcpHandshake(resolveAcpEngine(cfg, r.engine || 'commandcode'), 15000, r);
      }
      const testResult = { id: r.id, ok: Boolean(res.ok), latencyMs: Date.now() - t0, detail: res.detail || '' };
      if (testResult.ok) clearRouteCooldown(r.id);
      return done(`Test ${r.id}: ${testResult.ok ? 'OK' : 'BŁĄD'} (${testResult.latencyMs} ms)`, { testResult });
    }
    case 'test_active': {
      const cfg = loadConfig(CONFIG_PATH);
      const active = cfg.cascade.filter((r) => r.enabled !== false);
      const testOne = async (r) => {
        const t0 = Date.now();
        let res;
        if (r.type === 'openai_chat') {
          const q = await callRest({ route: { ...r, timeoutMs: 20000 }, task: 'Reply with exactly: OK', cwd: process.cwd(), filePaths: [], maxFileChars: cfg.rest?.maxFileChars || 400000 });
          res = { ok: q.ok, detail: q.ok ? String(q.text).slice(0, 80) : q.reason };
        } else {
          res = await probeAcpHandshake(resolveAcpEngine(cfg, r.engine || 'commandcode'), 15000, r);
        }
        const testResult = { id: r.id, ok: Boolean(res.ok), latencyMs: Date.now() - t0, detail: res.detail || '' };
        if (testResult.ok) clearRouteCooldown(r.id);
        return testResult;
      };
      const testResults = {};
      let idx = 0;
      const workers = Array.from({ length: Math.min(4, active.length) }, async () => {
        while (idx < active.length) {
          const r = active[idx++];
          const tr = await testOne(r);
          testResults[r.id] = tr;
        }
      });
      await Promise.all(workers);
      return done('Przetestowano aktywne trasy.', { testResults });
    }
    case 'update_route': {
      const cfg = loadConfig(CONFIG_PATH);
      const r = cfg.cascade.find((x) => x.id === args.id);
      if (!r) return bad(`Brak trasy ${args.id}.`);
      const applyField = (field, val) => {
        if (val === undefined || val === null) return;
        const v = String(val).trim();
        if (v === '' || v === 'auto') delete r[field];
        else r[field] = v;
      };
      applyField('defaultEffort', args.defaultEffort);
      applyField('defaultContextWindow', args.defaultContextWindow);
      saveConfig(CONFIG_PATH, cfg);
      return done(`Zaktualizowano ${args.id}.`);
    }
    case 'tier_move':
    case 'tier_primary': {
      const cfg = loadConfig(CONFIG_PATH);
      const t = cfg.tiers?.[args.tier];
      if (!t) return bad(`Nieznany tier: ${args.tier}.`);
      const list = t.routes || [];
      const i = list.indexOf(args.id);
      if (i < 0) return bad(`Trasa ${args.id} nie należy do tieru ${args.tier}.`);
      if (args.action === 'tier_primary') {
        const [id] = list.splice(i, 1);
        list.unshift(id);
      } else {
        const j = i + (args.direction === 'up' ? -1 : 1);
        if (j < 0 || j >= list.length) return bad('Nie można przesunąć dalej.');
        [list[i], list[j]] = [list[j], list[i]];
      }
      t.routes = list;
      saveConfig(CONFIG_PATH, cfg);
      return done(`Zaktualizowano kolejność tieru ${args.tier}.`);
    }
    case 'tier_assign': {
      const r = manage({ action: 'assign_tier_route', tier: args.tier, id: args.id });
      return r.isError ? bad(r.content[0].text) : done(`Dodano ${args.id} do tieru ${args.tier}.`);
    }
    case 'tier_remove': {
      const r = manage({ action: 'remove_tier_route', tier: args.tier, id: args.id });
      return r.isError ? bad(r.content[0].text) : done(`Usunięto ${args.id} z tieru ${args.tier}.`);
    }
    case 'tier_fallback': {
      const r = manage({ action: 'set_tier_fallback', tier: args.tier, fallbackTier: args.fallbackTier });
      return r.isError ? bad(r.content[0].text) : done(`Ustawiono fallback tieru ${args.tier}.`);
    }
    case 'get_usage': {
      const period = args.period || '7d';
      const summary = readUsageSummary({ period });
      const balances = args.refreshBalances ? await fetchExternalBalances({ force: true }) : null;
      return done(`Załadowano statystyki (${period}).`, { usageReport: summary, externalBalances: balances });
    }
    case 'clear_cooldown': {
      const n = args.id ? (clearRouteCooldown(args.id) ? 1 : 0) : clearAllCooldowns({ kind: args.kind || null });
      return done(`Odblokowano trasy (${n}).`);
    }
    case 'set_permission_policy': {
      const r = manage({ action: 'set_permission_policy', policy: args.policy, tier: args.tier });
      if (r.isError) return bad(r.content[0].text);
      const target = args.tier ? `tieru ${args.tier}` : 'globalne ACP';
      const label = args.policy === 'inherit' ? 'dziedziczenie globalne' : args.policy;
      return done(`Ustawiono uprawnienia ${target}: ${label}.`);
    }
    case 'set_routing_strategy': {
      const r = manage({ action: 'set_routing_strategy', strategy: args.strategy });
      if (r.isError) return bad(r.content[0].text);
      return done(`Ustawiono strategię routingu: ${args.strategy}.`);
    }
    default:
      return bad(`Nieznana akcja: ${args.action}`);
  }
}

async function handle(msg) {
  const { id, method, params = {} } = msg;
  const reply = (result) => id !== undefined && write({ jsonrpc: '2.0', id, result });
  const fail = (code, message) => id !== undefined && write({ jsonrpc: '2.0', id, error: { code, message } });
  try {
    switch (method) {
      case 'initialize':
        return reply({ protocolVersion: params.protocolVersion || '2025-03-26', capabilities: { tools: {}, resources: { subscribe: true } }, serverInfo: { name: 'agyro', version: '3.2.0', icons: AGYRO_ICONS } });
      case 'notifications/initialized':
        return;
      case 'notifications/cancelled': {
        const reqKey = params.requestId !== undefined ? String(params.requestId) : null;
        if (reqKey && inFlightRequests.has(reqKey)) {
          const entry = inFlightRequests.get(reqKey);
          entry.status = 'cancelled';
          entry.abortController.abort(new Error(params.reason || 'cancelled by MCP client'));
          log('cancelled request', reqKey);
        }
        return;
      }
      case 'ping':
        return reply({});
      case 'resources/list':
        return reply({
          resources: [
            { uri: APP_URI, name: 'agyro UI', description: 'Panel GUI do podglądu, testowania i zarządzania modelami Smart Hybrid Router.', mimeType: APP_MIME, icons: AGYRO_ICONS, _meta: { ui: { prefersBorder: false } } },
            { uri: CAPABILITIES_URI, name: 'agyro capabilities', description: 'Live operational capabilities, healthy routes per tier, plan-limit guardrails, optional Pro tools, and routing matrix.', mimeType: 'application/json', icons: AGYRO_ICONS },
          ],
        });
      case 'resources/subscribe':
        if (params.uri) resourceSubscriptions.add(String(params.uri));
        return reply({});
      case 'resources/unsubscribe':
        if (params.uri) resourceSubscriptions.delete(String(params.uri));
        return reply({});
      case 'resources/templates/list':
        return reply({ resourceTemplates: [] });
      case 'resources/read': {
        if (params.uri === APP_URI) {
          const html = fs.readFileSync(APP_HTML_PATH, 'utf8');
          return reply({ contents: [{ uri: APP_URI, mimeType: APP_MIME, text: html, _meta: { ui: { prefersBorder: false } } }] });
        }
        if (params.uri === CAPABILITIES_URI) {
          const cfg = loadConfig(CONFIG_PATH);
          const externalBalances = await fetchBalancesNonBlocking();
          const report = buildCapabilitiesReport(cfg, {
            enginesAvailable: computeEnginesAvailable(cfg),
            cooldowns: getAllCooldowns(),
            healthStats: computeRouteHealthMap(),
            externalBalances,
            circuitBreakerSnapshot: getCircuitBreakerSnapshot(),
            adaptiveScores: computeAdaptiveRouteScores({ gamma: cfg.routing?.gamma ?? 0.85, minSamples: cfg.routing?.minSamples ?? 5, kind: 'delegate' }),
            activeLocks: getBusyEnginesSnapshot({ engineCaps: cfg.engineLimits || {} }),
            routingStrategy: cfg.routing?.strategy || 'adaptive',
          });
          return reply({ contents: [{ uri: CAPABILITIES_URI, mimeType: 'application/json', text: JSON.stringify(report, null, 2) }] });
        }
        return fail(-32602, `Unknown resource: ${params.uri}`);
      }
      case 'tools/list':
        return reply({ tools: TOOLS });
      case 'tools/call': {
        const a = params.arguments || {};
        if (params.name === 'delegate_smart_task') {
          if (a.async === true) {
            const taskId = `async-${++activeSeq}-${Date.now()}`;
            const ac = new AbortController();
            const rec = { id: taskId, status: 'running', startedAt: new Date().toISOString(), finishedAt: null, finishedAtMs: null, result: null, error: null, abortController: ac };
            asyncTasks.set(taskId, rec);
            delegate(a, { abortController: ac, externalTaskId: taskId })
              .then((res) => {
                rec.status = ac.signal.aborted ? 'cancelled' : (res?.isError ? 'error' : 'completed');
                rec.result = res;
                rec.finishedAt = new Date().toISOString();
                rec.finishedAtMs = Date.now();
              })
              .catch((err) => {
                rec.status = 'error';
                rec.error = err?.message || String(err);
                rec.finishedAt = new Date().toISOString();
                rec.finishedAtMs = Date.now();
              });
            return reply(withState(`Uruchomiono asynchroniczne zadanie: ${taskId}`, { ok: true, task_id: taskId, status: 'running' }));
          }
          const ac = new AbortController();
          const reqKey = id !== undefined ? String(id) : null;
          if (reqKey) inFlightRequests.set(reqKey, { abortController: ac, startedAt: Date.now(), status: 'running' });
          try {
            const res = await delegate(a, { abortController: ac, progressToken: params._meta?.progressToken ?? null });
            if (res && !res.isError && !res.structuredContent) {
              const txt = res.content?.[0]?.text || '';
              const isPause = txt.startsWith(MARKER);
              res.structuredContent = { ok: !isPause, needsDecision: isPause, text: txt };
            }
            return reply(res);
          } finally {
            if (reqKey) inFlightRequests.delete(reqKey);
          }
        }
        if (params.name === 'get_task_status') {
          const rec = asyncTasks.get(a.task_id);
          if (!rec) return reply(text(`Nie znaleziono zadania: ${a.task_id}`, true));
          const summary = `Zadanie ${rec.id}: ${rec.status}${rec.finishedAt ? ` (zakończono: ${rec.finishedAt})` : ''}`;
          return reply(withState(summary, {
            task_id: rec.id, status: rec.status, startedAt: rec.startedAt, finishedAt: rec.finishedAt,
            error: rec.error, text: rec.result?.content?.[0]?.text || null,
          }));
        }
        if (params.name === 'cancel_task') {
          const rec = asyncTasks.get(a.task_id);
          if (!rec) return reply(text(`Nie znaleziono zadania: ${a.task_id}`, true));
          if (rec.status === 'running') {
            rec.abortController.abort(new Error('cancelled via cancel_task'));
            rec.status = 'cancelled';
            rec.finishedAt = new Date().toISOString();
            return reply(withState(`Anulowano zadanie: ${rec.id}`, { task_id: rec.id, status: 'cancelled' }));
          }
          return reply(withState(`Zadanie ${rec.id} już zakończone (${rec.status}).`, { task_id: rec.id, status: rec.status }));
        }
        if (params.name === 'list_router_models') {
          const full = await listModels();
          if (a.include_ui_state === true) return reply(full);
          const sc = full.structuredContent || {};
          return reply(withState(full.content[0].text, {
            version: sc.version, proMode: sc.proMode, routingStrategy: sc.routingStrategy,
            acpPermissionPolicy: sc.acpPermissionPolicy,
            routeCount: sc.routes?.length || 0, activeCooldownsCount: Object.keys(sc.cooldowns || {}).length,
          }));
        }
        if (params.name === 'open_router_panel') return reply(await listModels());
        if (params.name === 'manage_router_models') {
          const r = manage(a);
          if ((a.action === 'set_permission_policy' || a.action === 'set_routing_strategy') && !r.isError) {
            return reply(withState(r.content[0].text, await buildRouterState()));
          }
          return reply(r);
        }
        if (params.name === 'app_router_action') return reply(await appAction(a));
        if (params.name === 'run_quality_gate') {
          const cfg = loadConfig(CONFIG_PATH);
          const res = await runQualityGateAsync({
            cwd: a.working_directory || process.cwd(),
            baseRef: a.base_ref || null,
            paths: a.paths || null,
            mode: a.mode || 'fast',
            secretValues: secretValuesForConfig(cfg),
          });
          return reply(text(res.summary, !res.ok));
        }
        if (params.name === 'review_diff') {
          const cfg = loadConfig(CONFIG_PATH);
          const res = await runDiffReview({
            cfg,
            cwd: a.working_directory || process.cwd(),
            baseRef: a.base_ref || null,
            intent: a.intent || '',
            excludeFamily: a.exclude_family || null,
            preferredModel: a.preferred_model || null,
            confidentialOnly: a.confidential_only === true,
            reviewMode: a.review_mode === 'adversarial' ? 'adversarial' : 'standard',
            secretValues: secretValuesForConfig(cfg),
            cooldowns: getAllCooldowns(),
            onUsage: (ev) => recordUsageEvent(ev),
          });
          if (!res.ok) return reply(text(`Warstwa 2 (review_diff) błąd: ${res.reason}`, true));
          if (res.skipped) return reply(text(`Warstwa 2 (review_diff): pominięto (${res.reason}).`));
          const sameFamWarn = res.sameFamilyFallback ? ' · ⚠️ FALLBACK NA RODZINĘ AUTORA' : '';
          const modeLabel = res.reviewMode === 'adversarial' ? ' · RED-TEAM ADVERSARIAL' : '';
          const out =
            `### Warstwa 2 — Cross-Model Review (${res.routeId} · rodzina: ${res.family}, wykluczono: ${res.excludedFamily || 'brak'}${sameFamWarn}${modeLabel}, ${res.durationMs} ms)\n\n` +
            (res.noIssues ? '✅ `NO_ISSUES`' : res.reviewBody);
          return reply(text(out));
        }
        if (params.name === 'get_router_usage') {
          const period = a.period || '7d';
          const summary = readUsageSummary({ period });
          const balances = a.refresh_balances ? await fetchExternalBalances({ force: false }) : null;
          const st = await buildRouterState();
          const md = formatUsageMarkdown(summary, balances, st.budgets);
          if (a.include_ui_state === true) {
            return reply(withState(md, { ...st, usageReport: summary, externalBalances: balances }));
          }
          return reply(withState(md, {
            version: st.version, period, totals: summary.totals,
            activeCooldownsCount: Object.keys(st.cooldowns || {}).length,
          }));
        }
        if (params.name === 'get_router_capabilities') {
          const cfg = loadConfig(CONFIG_PATH);
          const externalBalances = await fetchBalancesNonBlocking();
          const report = buildCapabilitiesReport(cfg, {
            enginesAvailable: computeEnginesAvailable(cfg),
            cooldowns: getAllCooldowns(),
            healthStats: computeRouteHealthMap(),
            externalBalances,
            circuitBreakerSnapshot: getCircuitBreakerSnapshot(),
            adaptiveScores: computeAdaptiveRouteScores({ gamma: cfg.routing?.gamma ?? 0.85, minSamples: cfg.routing?.minSamples ?? 5, kind: 'delegate' }),
            activeLocks: getBusyEnginesSnapshot({ engineCaps: cfg.engineLimits || {} }),
            routingStrategy: cfg.routing?.strategy || 'adaptive',
          });
          return reply(withState(report.markdown, report));
        }
        if (params.name === 'gemini_pro_action') {
          return reply(await handleGeminiProAction(a));
        }
        return fail(-32602, `Unknown tool: ${params.name}`);
      }
      default:
        return fail(-32601, `Method not found: ${method}`);
    }
  } catch (e) {
    log('error', method, e?.stack || e);
    if (method === 'tools/call') return reply(text(`Błąd serwera: ${e?.message || e}`, true));
    return fail(-32603, String(e?.message || e));
  }
}

function write(obj) { process.stdout.write(JSON.stringify(obj) + '\n'); }

const IS_MAIN = (() => {
  try {
    return Boolean(process.argv[1]) && path.resolve(process.argv[1]).toLowerCase() === fileURLToPath(import.meta.url).toLowerCase();
  } catch { return false; }
})();

if (IS_MAIN) {
  let buf = '';
  process.stdin.setEncoding('utf8');
  process.stdin.on('data', (d) => {
    buf += d;
    let i;
    while ((i = buf.indexOf('\n')) >= 0) {
      const line = buf.slice(0, i).trim();
      buf = buf.slice(i + 1);
      if (!line) continue;
      let msg;
      try { msg = JSON.parse(line); } catch { log('bad JSON on stdin'); continue; }
      handle(msg);
    }
  });
  const bye = () => { shutdownAllSessions(); process.exit(0); };
  process.stdin.on('end', bye);
  process.stdin.on('close', bye);
  process.on('SIGINT', bye);
  process.on('SIGTERM', bye);
  try {
    const rot = rotateLedgerIfNeeded();
    if (rot.rotated) log(`rotated ledger: archived ${rot.archived} entries (${rot.months.join(', ')})`);
  } catch { /* non-fatal */ }
  log(`ready v3.2.0 (config: ${CONFIG_PATH})`);
}
