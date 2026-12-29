// Unified usage & limit tracker for smart-hybrid-router.
// - Local JSONL ledger (runs/usage-ledger.jsonl) for 100% of router calls + saved AGY turns.
// - In-memory cooldown & auth-expired tracking per route.
// - On-demand official external balance/stats fetchers (OpenRouter, DeepSeek, SiliconFlow, OpenCode CLI stats).
// Zero external deps, zero raw secrets stored or returned, windowsHide: true.
import { execFile } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import { createCircuitBreakerStore, poolIdForRoute } from './circuit-breaker.mjs';
import { exportOtlpSpan } from './otel-exporter.mjs';
const execFileAsync = promisify(execFile);

const HERE = path.dirname(fileURLToPath(import.meta.url));
const RUNS_DIR = path.join(HERE, 'runs');
const DEFAULT_LEDGER_PATH = path.join(RUNS_DIR, 'usage-ledger.jsonl');
const getLedgerPath = () => process.env.AGYRO_LEDGER || process.env.SMART_ROUTER_LEDGER || DEFAULT_LEDGER_PATH;
export function getCooldownsPath() {
  return process.env.AGYRO_COOLDOWNS || path.join(path.dirname(getLedgerPath()), 'cooldowns.json');
}
const SUMMARY_PATH = path.join(RUNS_DIR, 'usage-summary.json');
const BALANCE_CACHE_TTL_MS = 5 * 60 * 1000;
const SILICONFLOW_PROBE_TTL_MS = 30 * 60 * 1000;

const cooldowns = new Map(); // routeId -> { untilMs, kind, reason, updatedAt }
const cbStore = createCircuitBreakerStore();
let activeCooldownsPath = null;
let lastEnvCooldownsPath = null;
let ledgerCache = { path: null, mtimeMs: -1, size: -1, entries: [] };
let balanceCache = { fetchedAt: 0, data: null };
let siliconflowProbeCache = { fetchedAt: 0, data: null };
let inFlightBalancePromise = null;

function cbPathForCooldownsPath(cdPath) {
  return path.join(path.dirname(cdPath || getCooldownsPath()), 'circuit-breakers.json');
}

export function getCircuitBreakerSnapshot(now = Date.now()) {
  syncCooldownsForEnv();
  return cbStore.snapshot(now);
}

export function getCircuitBreakerStore() {
  syncCooldownsForEnv();
  return cbStore;
}

function readCooldownsFile(p) {
  const map = new Map();
  let raw;
  try { raw = fs.readFileSync(p, 'utf8'); } catch { return map; }
  let parsed;
  try { parsed = JSON.parse(raw); } catch { return map; }
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return map;
  const now = Date.now();
  for (const [id, c] of Object.entries(parsed)) {
    if (!c || typeof c !== 'object') continue;
    if (c.untilMs && now > c.untilMs) continue;
    map.set(id, c);
  }
  return map;
}

function loadCooldownsFromPath(p) {
  cooldowns.clear();
  for (const [id, c] of readCooldownsFile(p)) cooldowns.set(id, c);
  cbStore.load(cbPathForCooldownsPath(p));
  activeCooldownsPath = p;
}

function persistCooldowns(p = activeCooldownsPath || getCooldownsPath()) {
  try {
    const now = Date.now();
    const out = {};
    for (const [id, c] of cooldowns) {
      if (c.untilMs && now > c.untilMs) continue;
      out[id] = c;
    }
    fs.mkdirSync(path.dirname(p), { recursive: true });
    const tmp = p + '.tmp';
    fs.writeFileSync(tmp, JSON.stringify(out, null, 2) + '\n', 'utf8');
    fs.renameSync(tmp, p);
  } catch { /* non-fatal */ }
}

function syncCooldownsForEnv() {
  const envPath = getCooldownsPath();
  if (activeCooldownsPath === null || lastEnvCooldownsPath !== envPath) {
    loadCooldownsFromPath(envPath);
    lastEnvCooldownsPath = envPath;
  }
}

function ensureCooldownsPathLoaded(p) {
  if (activeCooldownsPath !== p) loadCooldownsFromPath(p);
  lastEnvCooldownsPath = getCooldownsPath();
}

function cooldownsPathForLedger(ledgerPath) {
  if (process.env.AGYRO_COOLDOWNS) return process.env.AGYRO_COOLDOWNS;
  const envLedger = process.env.AGYRO_LEDGER || process.env.SMART_ROUTER_LEDGER;
  if (envLedger) return path.join(path.dirname(envLedger), 'cooldowns.json');
  return path.join(path.dirname(ledgerPath || getLedgerPath()), 'cooldowns.json');
}

export function reloadCooldownsForPath(cooldownsPath = getCooldownsPath()) {
  loadCooldownsFromPath(cooldownsPath);
  lastEnvCooldownsPath = getCooldownsPath();
  return getAllCooldowns();
}

export function estimateTokens(text) {
  const s = String(text || '');
  return s ? Math.max(1, Math.ceil(s.length / 4)) : 0;
}

export function getRouteCooldown(routeId) {
  syncCooldownsForEnv();
  const c = cooldowns.get(routeId);
  if (!c) return null;
  if (c.kind !== 'auth_expired' && c.untilMs && Date.now() > c.untilMs) {
    cooldowns.delete(routeId);
    persistCooldowns();
    return null;
  }
  return {
    ...c,
    remainingSec: c.untilMs ? Math.max(0, Math.round((c.untilMs - Date.now()) / 1000)) : null,
  };
}

export function clearRouteCooldown(routeId) {
  syncCooldownsForEnv();
  const deleted = cooldowns.delete(routeId);
  cbStore.clear(routeId);
  if (deleted) persistCooldowns();
  return deleted;
}

export function clearAllCooldowns({ kind = null } = {}) {
  syncCooldownsForEnv();
  let cleared = 0;
  for (const [id, c] of [...cooldowns.entries()]) {
    if (!kind || c.kind === kind) {
      cooldowns.delete(id);
      cbStore.clear(id);
      cleared++;
    }
  }
  if (!kind) cbStore.clear();
  if (cleared) persistCooldowns();
  return cleared;
}

export function getAllCooldowns() {
  syncCooldownsForEnv();
  const out = {};
  for (const id of [...cooldowns.keys()]) {
    const c = getRouteCooldown(id);
    if (c) out[id] = c;
  }
  return out;
}

export function parseResetDelaySec(headers, now = Date.now()) {
  if (!headers || typeof headers !== 'object') return null;
  const tsNow = Number.isFinite(Number(now)) ? Number(now) : Date.now();
  const candidates = ['retry-after', 'x-ratelimit-reset-requests', 'x-ratelimit-reset', 'ratelimit-reset'];

  const lookup = (name) => {
    if (headers[name] !== undefined) return headers[name];
    for (const [k, v] of Object.entries(headers)) {
      if (String(k).toLowerCase() === name) return v;
    }
    return undefined;
  };

  const parseValue = (raw) => {
    if (raw === undefined || raw === null) return null;
    const s = String(raw).trim();
    if (!s) return null;

    if (/^\d+(?:\.\d+)?$/.test(s)) {
      const n = Number(s);
      if (!Number.isFinite(n)) return null;
      let sec;
      if (n >= 1e12) sec = (n - tsNow) / 1000;
      else if (n >= 1e9) sec = n - tsNow / 1000;
      else sec = n;
      return Math.min(300, Math.max(5, Math.ceil(sec)));
    }

    const durRe = /\s*(\d+(?:\.\d+)?)\s*(ms|h|m|s)\s*/gi;
    let totalSec = 0;
    let matchedLen = 0;
    let m;
    while ((m = durRe.exec(s)) !== null) {
      if (m.index !== matchedLen) { matchedLen = -1; break; }
      matchedLen = durRe.lastIndex;
      const val = Number(m[1]);
      if (!Number.isFinite(val)) { matchedLen = -1; break; }
      const unit = m[2].toLowerCase();
      if (unit === 'h') totalSec += val * 3600;
      else if (unit === 'm') totalSec += val * 60;
      else if (unit === 's') totalSec += val;
      else if (unit === 'ms') totalSec += val / 1000;
    }
    if (matchedLen === s.length && matchedLen > 0) {
      return Math.min(300, Math.max(5, Math.ceil(totalSec)));
    }

    const parsedDate = Date.parse(s);
    if (Number.isFinite(parsedDate)) {
      const sec = (parsedDate - tsNow) / 1000;
      return Math.min(300, Math.max(5, Math.ceil(sec)));
    }

    return null;
  };

  for (const name of candidates) {
    const val = lookup(name);
    const parsed = parseValue(val);
    if (parsed !== null) return parsed;
  }
  return null;
}

export function getCachedExternalBalances() {
  if (balanceCache.data && Date.now() - balanceCache.fetchedAt < BALANCE_CACHE_TTL_MS) {
    return { ...balanceCache.data, cached: true };
  }
  return null;
}

export function getStaleOrCachedExternalBalances() {
  if (!balanceCache.data) return { data: null, stale: true };
  const stale = Date.now() - balanceCache.fetchedAt >= BALANCE_CACHE_TTL_MS;
  return { data: { ...balanceCache.data, cached: true, stale }, stale };
}

// DeepSeek off-peak window: 16:30–00:30 UTC (50% discount on DeepSeek V4.1 Flash).
export function isDeepSeekOffPeakUtc(tsMs = Date.now()) {
  const d = new Date(tsMs);
  const mins = d.getUTCHours() * 60 + d.getUTCMinutes();
  return mins >= (16 * 60 + 30) || mins < 30;
}

export function computeExhaustedProviders(balances, guardrails = null) {
  const out = {};
  const ds = balances?.providers?.deepseek;
  if (ds?.ok && ds.isAvailable === false) {
    out.deepseek = 'DeepSeek API reports isAvailable=false';
  }
  const sf = balances?.providers?.siliconflow;
  if (sf?.ok) {
    const rawBal = sf.totalBalance ?? sf.balance;
    if (rawBal !== null && rawBal !== undefined && String(rawBal).trim() !== '') {
      const numBal = Number(rawBal);
      if (Number.isFinite(numBal) && numBal <= 0) {
        out.siliconflow = `SiliconFlow balance exhausted (${rawBal})`;
      }
    }
  }
  const or = balances?.providers?.openrouter;
  if (or?.ok) {
    const keyExhausted = typeof or.limitRemaining === 'number' && or.limitRemaining <= 0;
    if (keyExhausted) {
      out.openrouter_key_exhausted = `OpenRouter key limit remaining=${or.limitRemaining}`;
    }
    if (keyExhausted || (typeof or.remainingCredits === 'number' && or.remainingCredits <= 0 && !or.isFreeTier)) {
      out.openrouter_paid = keyExhausted
        ? `OpenRouter key limit remaining=${or.limitRemaining}`
        : `OpenRouter credits exhausted (remainingCredits=${or.remainingCredits})`;
    }
  }
  if (guardrails?.openrouterFree?.blocked === true) {
    out.openrouter_free = `OpenRouter :free guardrail blocked (${guardrails.openrouterFree.blockedBy || 'limit'})`;
  }
  return out;
}

function inferBillingMode(ev = {}) {
  if (ev.billingMode === 'free' || ev.billingMode === 'paid' || ev.billingMode === 'credits') {
    return ev.billingMode;
  }
  const id = String(ev.routeId || '').toLowerCase();
  const model = String(ev.model || '').toLowerCase();
  const eng = String(ev.engine || '').toLowerCase();
  if (id.includes('-free') || model.includes(':free') || model.endsWith('-free') || id.includes('promo-model')) return 'free';
  if (eng === 'opencode' && (id.includes('free') || model.includes('free') || id.includes('lightning'))) return 'free';
  if (eng === 'freebuff' || eng === 'perch' || eng === 'vibe') return 'free';
  if (eng === 'dirac') return 'credits';
  if (ev.apiKeyEnv === 'DEEPSEEK_API_KEY' || ev.apiKeyEnv === 'META_API_KEY' || ev.apiKeyEnv === 'SILICONFLOW_API_KEY') return 'paid';
  if (id.startsWith('rest-muse-') || id.startsWith('rest-deepseek-') || id.startsWith('rest-siliconflow-')) return 'paid';
  if (eng === 'commandcode' && (id.includes('deepseek') || id.includes('muse') || id.includes('ember'))) return 'paid';
  return 'credits';
}

export function rotateLedgerIfNeeded(ledgerPath = getLedgerPath(), { now = Date.now() } = {}) {
  try {
    if (!fs.existsSync(ledgerPath)) return { rotated: false, archived: 0 };
    const d = new Date(now);
    const pad = (n) => String(n).padStart(2, '0');
    const curMonth = `${d.getFullYear()}-${pad(d.getMonth() + 1)}`;
    const raw = fs.readFileSync(ledgerPath, 'utf8');
    const lines = raw.split(/\r?\n/).filter((l) => l.trim());
    if (!lines.length) return { rotated: false, archived: 0 };
    const currentLines = [];
    const archiveByMonth = new Map();
    for (const line of lines) {
      let ev;
      try { ev = JSON.parse(line); } catch { currentLines.push(line); continue; }
      const ts = String(ev?.ts || '');
      const month = /^\d{4}-\d{2}/.test(ts) ? ts.slice(0, 7) : curMonth;
      if (month < curMonth) {
        if (!archiveByMonth.has(month)) archiveByMonth.set(month, []);
        archiveByMonth.get(month).push(line);
      } else {
        currentLines.push(line);
      }
    }
    if (!archiveByMonth.size) return { rotated: false, archived: 0 };
    const archiveDir = path.join(path.dirname(ledgerPath), 'archive');
    fs.mkdirSync(archiveDir, { recursive: true });
    let archived = 0;
    for (const [month, mLines] of archiveByMonth) {
      const archPath = path.join(archiveDir, `usage-ledger-${month}.jsonl`);
      fs.appendFileSync(archPath, mLines.join('\n') + '\n', 'utf8');
      archived += mLines.length;
    }
    const tmp = `${ledgerPath}.tmp`;
    fs.writeFileSync(tmp, currentLines.length ? currentLines.join('\n') + '\n' : '', 'utf8');
    fs.renameSync(tmp, ledgerPath);
    ledgerCache = { path: null, mtimeMs: -1, size: -1, entries: [] };
    return { rotated: true, archived, months: [...archiveByMonth.keys()] };
  } catch {
    return { rotated: false, archived: 0 };
  }
}

export function recordUsageEvent(ev = {}, { ledgerPath = getLedgerPath(), skipCooldown = false } = {}) {
  const now = Date.now();
  const poolId = ev.poolId || poolIdForRoute({ id: ev.routeId, engine: ev.engine, model: ev.model, tags: ev.tags, apiKeyEnv: ev.apiKeyEnv });
  const entry = {
    ts: ev.ts || new Date(now).toISOString(),
    kind: ev.kind || 'delegate', // delegate | review | fix_loop | memory_verify | quality_gate | batch
    routeId: ev.routeId || 'unknown',
    engine: ev.engine || 'unknown',
    model: ev.model || 'unknown',
    family: ev.family || null,
    billingMode: inferBillingMode(ev),
    poolId,
    tier: ev.tier || 'default',
    status: ev.status || 'ok', // ok | error | needs_decision
    durationMs: Number(ev.durationMs) || 0,
    ttftMs: ev.ttftMs != null && Number.isFinite(Number(ev.ttftMs)) ? Number(ev.ttftMs) : null,
    reasonType: ev.reasonType || null,
    limitKind: ev.limitKind || null,
    inputTokens: Number(ev.inputTokens) || 0,
    outputTokens: Number(ev.outputTokens) || 0,
    reasoningTokens: Number(ev.reasoningTokens) || 0,
    cachedTokens: Number(ev.cachedTokens) || 0,
    tokensEstimated: Boolean(ev.tokensEstimated),
    savedAgyTurn: Boolean(ev.savedAgyTurn),
    rateLimitHeaders: ev.rateLimitHeaders || null,
    traceId: ev.traceId || null,
    spanId: ev.spanId || null,
    parentSpanId: ev.parentSpanId || null,
    w1Passed: typeof ev.w1Passed === 'boolean' ? ev.w1Passed : null,
    w2BlockingCount: ev.w2BlockingCount != null && Number.isFinite(Number(ev.w2BlockingCount)) ? Number(ev.w2BlockingCount) : null,
  };
  if (ev.costUsd !== undefined && ev.costUsd !== null && Number.isFinite(Number(ev.costUsd))) {
    entry.costUsd = Number(ev.costUsd);
  }
  if (ev.ccuUsed !== undefined && ev.ccuUsed !== null && Number.isFinite(Number(ev.ccuUsed))) {
    entry.ccuUsed = Number(ev.ccuUsed);
  }
  if (ev.note) entry.note = String(ev.note);

  let cdPath = null;
  let cdMutated = false;
  if (!skipCooldown && entry.routeId && entry.routeId !== 'unknown') {
    cdPath = cooldownsPathForLedger(ledgerPath);
    ensureCooldownsPathLoaded(cdPath);
    if (entry.status === 'ok') {
      cbStore.recordSuccess(entry.routeId, { poolId: entry.poolId, now });
      const rlHeaders = entry.rateLimitHeaders;
      const isExplicitZero = rlHeaders && ['x-ratelimit-remaining-requests', 'ratelimit-remaining', 'x-ratelimit-remaining-tokens'].some((k) => {
        const raw = rlHeaders[k];
        return raw != null && String(raw).trim() !== '' && Number(raw) === 0;
      });
      if (isExplicitZero) {
        const delaySec = parseResetDelaySec(rlHeaders, now) || 30;
        cooldowns.set(entry.routeId, {
          kind: 'rate_limit_proactive',
          untilMs: now + delaySec * 1000,
          reason: 'Proactive cooldown: rate-limit remaining=0 on HTTP 200',
          updatedAt: entry.ts,
        });
        cbStore.recordFailure(entry.routeId, {
          poolId: entry.poolId,
          kind: 'rate_limit',
          retryAfterMs: delaySec * 1000,
          reason: 'Proactive cooldown: rate-limit remaining=0 on HTTP 200',
          now,
        });
        cdMutated = true;
      } else if (cooldowns.delete(entry.routeId)) {
        cdMutated = true;
      }
    } else if (entry.limitKind === 'rate_limit') {
      const retrySec = parseResetDelaySec(entry.rateLimitHeaders, now) || 60;
      cooldowns.set(entry.routeId, {
        kind: 'rate_limit',
        untilMs: now + retrySec * 1000,
        reason: 'HTTP 429 / rate limit',
        updatedAt: entry.ts,
      });
      cbStore.recordFailure(entry.routeId, {
        poolId: entry.poolId,
        kind: 'rate_limit',
        retryAfterMs: retrySec * 1000,
        reason: 'HTTP 429 / rate limit',
        now,
      });
      cdMutated = true;
    } else if (entry.limitKind === 'quota') {
      cooldowns.set(entry.routeId, {
        kind: 'quota',
        untilMs: now + 30 * 60 * 1000,
        reason: 'Quota / credits exhausted',
        updatedAt: entry.ts,
      });
      cbStore.recordFailure(entry.routeId, {
        poolId: entry.poolId,
        kind: 'quota',
        retryAfterMs: 30 * 60 * 1000,
        reason: 'Quota / credits exhausted',
        now,
      });
      cdMutated = true;
    } else if (entry.limitKind === 'auth_expired') {
      cooldowns.set(entry.routeId, {
        kind: 'auth_expired',
        untilMs: null,
        reason: 'Session token expired — refresh login',
        updatedAt: entry.ts,
      });
      cbStore.recordFailure(entry.routeId, {
        poolId: entry.poolId,
        kind: 'auth_expired',
        reason: 'Session token expired — refresh login',
        now,
      });
      cdMutated = true;
    } else if (entry.limitKind === 'model_unavailable') {
      cooldowns.set(entry.routeId, {
        kind: 'model_unavailable',
        untilMs: now + 30 * 60 * 1000,
        reason: 'Model unavailable / retired (HTTP 404)',
        updatedAt: entry.ts,
      });
      cbStore.recordFailure(entry.routeId, {
        poolId: entry.poolId,
        kind: 'model_unavailable',
        retryAfterMs: 30 * 60 * 1000,
        reason: 'Model unavailable / retired (HTTP 404)',
        now,
      });
      cdMutated = true;
    } else if (entry.status === 'error') {
      cbStore.recordFailure(entry.routeId, {
        poolId: entry.poolId,
        kind: entry.reasonType || 'error',
        reason: entry.note || entry.reasonType || 'error',
        now,
      });
    }
  }
  if (cdMutated) persistCooldowns(cdPath);

  try {
    fs.mkdirSync(path.dirname(ledgerPath), { recursive: true });
    fs.appendFileSync(ledgerPath, JSON.stringify(entry) + '\n', 'utf8');
  } catch { /* non-fatal */ }

  if (process.env.AGYRO_OTLP_ENDPOINT) {
    exportOtlpSpan(entry).catch(() => {});
  }
  return entry;
}

export function computeAdaptiveRouteScores({ ledgerPath = getLedgerPath(), gamma = 0.85, minSamples = 5, windowDays = 14, kind = null, now = Date.now() } = {}) {
  const cutoff = now - windowDays * 24 * 3600 * 1000;
  const g = Math.min(0.99, Math.max(0.1, Number(gamma) || 0.85));
  const byRouteAll = new Map();
  const byRouteKind = new Map();
  for (const ev of readLedgerEntries(ledgerPath)) {
    if (!ev?.routeId || ev.routeId === 'unknown') continue;
    const tsMs = Date.parse(ev.ts || '');
    if (!Number.isFinite(tsMs) || tsMs < cutoff || tsMs > now) continue;
    if (!byRouteAll.has(ev.routeId)) byRouteAll.set(ev.routeId, []);
    byRouteAll.get(ev.routeId).push({ tsMs, ev });
    if (kind && ev.kind === kind) {
      if (!byRouteKind.has(ev.routeId)) byRouteKind.set(ev.routeId, []);
      byRouteKind.get(ev.routeId).push({ tsMs, ev });
    }
  }
  const out = {};
  for (const [routeId, allItems] of byRouteAll) {
    const kindItems = kind ? (byRouteKind.get(routeId) || []) : [];
    const items = kindItems.length >= minSamples ? kindItems : allItems;
    items.sort((a, b) => a.tsMs - b.tsMs);
    let ewmaOk = 0.5;
    let ewmaLatencyMs = 15000;
    let ewmaW1 = 1.0;
    let samples = 0;
    let lastBillingMode = 'credits';
    for (const { ev } of items) {
      samples++;
      const okVal = ev.status === 'ok' ? 1 : 0;
      const lat = Math.min(180_000, Math.max(100, Number(ev.durationMs) || 15000));
      ewmaOk = g * ewmaOk + (1 - g) * okVal;
      ewmaLatencyMs = g * ewmaLatencyMs + (1 - g) * lat;
      if (typeof ev.w1Passed === 'boolean') {
        ewmaW1 = g * ewmaW1 + (1 - g) * (ev.w1Passed ? 1 : 0);
      }
      if (ev.billingMode) lastBillingMode = ev.billingMode;
    }
    const latencyFactor = 1 / (1 + ewmaLatencyMs / 60_000);
    const costPenalty = lastBillingMode === 'free' ? 0 : (lastBillingMode === 'paid' && routeId.includes('deepseek') && isDeepSeekOffPeakUtc(now) ? 0.02 : (lastBillingMode === 'paid' ? 0.05 : 0.04));
    const score = Number(Math.max(0, 0.65 * ewmaOk + 0.25 * latencyFactor + 0.10 * ewmaW1 - costPenalty).toFixed(4));
    out[routeId] = {
      samples,
      eligible: samples >= minSamples,
      ewmaOk: Number(ewmaOk.toFixed(3)),
      ewmaLatencyMs: Math.round(ewmaLatencyMs),
      ewmaW1: Number(ewmaW1.toFixed(3)),
      score,
    };
  }
  return out;
}

function periodCutoffMs(period) {
  const now = Date.now();
  if (period === 'today') {
    const d = new Date();
    d.setHours(0, 0, 0, 0);
    return d.getTime();
  }
  if (period === '7d') return now - 7 * 24 * 3600 * 1000;
  if (period === '30d') return now - 30 * 24 * 3600 * 1000;
  return 0; // 'all'
}

function emptyBucket(extra = {}) {
  return {
    ...extra,
    calls: 0,
    ok: 0,
    errors: 0,
    rateLimits: 0,
    quotas: 0,
    authExpired: 0,
    modelUnavailable: 0,
    inputTokens: 0,
    outputTokens: 0,
    reasoningTokens: 0,
    cachedTokens: 0,
    savedAgyTurns: 0,
    totalDurationMs: 0,
    avgDurationMs: 0,
  };
}

function fold(bucket, ev) {
  bucket.calls++;
  if (ev.status === 'ok') bucket.ok++;
  else if (ev.status === 'error') bucket.errors++;
  if (ev.limitKind === 'rate_limit') bucket.rateLimits++;
  if (ev.limitKind === 'quota') bucket.quotas++;
  if (ev.limitKind === 'auth_expired') bucket.authExpired++;
  if (ev.limitKind === 'model_unavailable') bucket.modelUnavailable++;
  bucket.inputTokens += Number(ev.inputTokens) || 0;
  bucket.outputTokens += Number(ev.outputTokens) || 0;
  bucket.reasoningTokens += Number(ev.reasoningTokens) || 0;
  bucket.cachedTokens += Number(ev.cachedTokens) || 0;
  if (ev.savedAgyTurn) bucket.savedAgyTurns++;
  bucket.totalDurationMs += Number(ev.durationMs) || 0;
}

function finalize(bucket) {
  bucket.avgDurationMs = bucket.calls ? Math.round(bucket.totalDurationMs / bucket.calls) : 0;
  delete bucket.totalDurationMs;
  return bucket;
}

export function readLedgerEntries(ledgerPath = getLedgerPath()) {
  let stat;
  try { stat = fs.statSync(ledgerPath); } catch { return []; }
  if (ledgerCache.path === ledgerPath && ledgerCache.mtimeMs === stat.mtimeMs && ledgerCache.size === stat.size) {
    return ledgerCache.entries;
  }
  let raw;
  try { raw = fs.readFileSync(ledgerPath, 'utf8'); } catch { return []; }
  const entries = [];
  for (const line of raw.split(/\r?\n/)) {
    const t = line.trim();
    if (!t) continue;
    try { entries.push(JSON.parse(t)); } catch { continue; }
  }
  ledgerCache = { path: ledgerPath, mtimeMs: stat.mtimeMs, size: stat.size, entries };
  return entries;
}

export function computeRouteHealthMap({ ledgerPath = getLedgerPath(), windowHours = 24, now = Date.now() } = {}) {
  const tsNow = Number.isFinite(Number(now)) ? Number(now) : Date.now();
  const hours = Number.isFinite(Number(windowHours)) ? Number(windowHours) : 24;
  const cutoff = tsNow - hours * 3600 * 1000;

  const scoped = [];
  for (const ev of readLedgerEntries(ledgerPath)) {
    if (!ev || !ev.routeId) continue;
    const tsMs = Date.parse(ev.ts || '');
    if (!Number.isFinite(tsMs) || tsMs < cutoff || tsMs > tsNow) continue;
    scoped.push({ ev, tsMs });
  }
  scoped.sort((a, b) => a.tsMs - b.tsMs);

  const buckets = new Map();
  for (const { ev } of scoped) {
    let b = buckets.get(ev.routeId);
    if (!b) {
      b = { calls: 0, ok: 0, totalDurationMs: 0, consecutiveFailures: 0 };
      buckets.set(ev.routeId, b);
    }
    b.calls++;
    b.totalDurationMs += Number(ev.durationMs) || 0;
    if (ev.status === 'ok') {
      b.ok++;
      b.consecutiveFailures = 0;
    } else {
      b.consecutiveFailures++;
    }
  }

  const out = {};
  for (const [routeId, b] of buckets) {
    const okPct = b.calls ? (b.ok / b.calls) * 100 : 0;
    const degraded = b.consecutiveFailures >= 3 || (b.calls >= 4 && okPct < 25);
    out[routeId] = {
      calls: b.calls,
      ok: b.ok,
      okPct,
      avgDurationMs: b.calls ? Math.round(b.totalDurationMs / b.calls) : 0,
      consecutiveFailures: b.consecutiveFailures,
      degraded,
    };
  }
  return out;
}

export function readUsageSummary({ period = '7d', ledgerPath = getLedgerPath() } = {}) {
  const cutoff = periodCutoffMs(period);
  const totals = emptyBucket();
  const routeMap = new Map();
  const harnessMap = new Map();
  const tierMap = new Map();

  for (const ev of readLedgerEntries(ledgerPath)) {
    const tsMs = Date.parse(ev.ts || '');
    if (cutoff && (!Number.isFinite(tsMs) || tsMs < cutoff)) continue;

    fold(totals, ev);

    const rk = ev.routeId || 'unknown';
    if (!routeMap.has(rk)) routeMap.set(rk, emptyBucket({ routeId: rk, engine: ev.engine || 'unknown', model: ev.model || 'unknown' }));
    fold(routeMap.get(rk), ev);

    const hk = ev.engine || 'unknown';
    if (!harnessMap.has(hk)) harnessMap.set(hk, emptyBucket({ engine: hk }));
    fold(harnessMap.get(hk), ev);

    const tk = ev.tier || 'default';
    if (!tierMap.has(tk)) tierMap.set(tk, emptyBucket({ tier: tk }));
    fold(tierMap.get(tk), ev);
  }

  const byRoute = [...routeMap.values()]
    .map((b) => ({ ...finalize(b), cooldown: getRouteCooldown(b.routeId) }))
    .sort((a, b) => b.calls - a.calls);
  const byHarness = [...harnessMap.values()].map(finalize).sort((a, b) => b.calls - a.calls);
  const byTier = [...tierMap.values()].map(finalize).sort((a, b) => b.calls - a.calls);

  const summary = {
    period,
    updatedAt: new Date().toISOString(),
    totals: finalize(totals),
    byRoute,
    byHarness,
    byTier,
    activeCooldowns: getAllCooldowns(),
  };

  if (ledgerPath === DEFAULT_LEDGER_PATH) {
    try {
      fs.mkdirSync(RUNS_DIR, { recursive: true });
      fs.writeFileSync(SUMMARY_PATH, JSON.stringify(summary, null, 2) + '\n', 'utf8');
    } catch { /* non-fatal */ }
  }
  return summary;
}

async function safeJsonGet(url, headers, timeoutMs = 6000) {
  try {
    const res = await fetch(url, { headers, signal: AbortSignal.timeout(timeoutMs) });
    if (!res.ok) return { ok: false, status: res.status };
    return { ok: true, data: await res.json() };
  } catch (e) {
    return { ok: false, error: e?.message || 'fetch failed' };
  }
}

export async function probeSiliconFlowBalance({
  apiKey = process.env.SILICONFLOW_API_KEY,
  fetchImpl = fetch,
  force = false,
  model = 'deepseek-ai/DeepSeek-V4.1-Flash',
  now = Date.now(),
} = {}) {
  if (!apiKey) return { ok: false, error: 'SILICONFLOW_API_KEY not set' };
  if (!force && siliconflowProbeCache.data && now - siliconflowProbeCache.fetchedAt < SILICONFLOW_PROBE_TTL_MS) {
    return { ...siliconflowProbeCache.data, cached: true };
  }
  const headers = { Authorization: `Bearer ${apiKey}` };
  let r;
  try {
    const resp = await fetchImpl('https://api.siliconflow.com/v1/user/info', { headers, signal: AbortSignal.timeout(6000) });
    r = { ok: resp.ok, status: resp.status, data: resp.ok ? await resp.json() : null };
  } catch (e) {
    return { ok: false, error: e?.message || 'fetch failed' };
  }
  if (r.ok && r.data?.data) {
    const d = r.data.data;
    const res = { ok: true, balance: d.balance ?? null, chargeBalance: d.chargeBalance ?? null, totalBalance: d.totalBalance ?? null };
    siliconflowProbeCache = { fetchedAt: now, data: res };
    return res;
  }
  if (r.status === 410) {
    try {
      const probe = await fetchImpl('https://api.siliconflow.com/v1/chat/completions', {
        method: 'POST',
        headers: { ...headers, 'Content-Type': 'application/json' },
        body: JSON.stringify({ model, messages: [{ role: 'user', content: 'hi' }], max_tokens: 1 }),
        signal: AbortSignal.timeout(8000),
      });
      if (probe.status === 402) {
        const res = {
          ok: true,
          balance: 0,
          totalBalance: 0,
          insufficientCredits: true,
          note: 'insufficient balance (HTTP 402; /user/info retired)',
        };
        siliconflowProbeCache = { fetchedAt: now, data: res };
        return res;
      }
      if (probe.ok) {
        const res = {
          ok: true,
          balance: null,
          totalBalance: null,
          insufficientCredits: false,
          note: 'active (HTTP 200; /user/info retired)',
        };
        siliconflowProbeCache = { fetchedAt: now, data: res };
        return res;
      }
      return { ok: false, error: `balance endpoint deprecated (HTTP 410), probe HTTP ${probe.status}` };
    } catch (e) {
      return { ok: false, error: `balance endpoint deprecated (HTTP 410), probe failed: ${e?.message || 'error'}` };
    }
  }
  try {
    const fb = await fetchImpl('https://api.siliconflow.cn/v1/user/info', { headers, signal: AbortSignal.timeout(6000) });
    if (fb.ok) {
      const d = (await fb.json())?.data;
      if (d) {
        const res = { ok: true, balance: d.balance ?? null, chargeBalance: d.chargeBalance ?? null, totalBalance: d.totalBalance ?? null };
        siliconflowProbeCache = { fetchedAt: now, data: res };
        return res;
      }
    }
  } catch { /* ignore */ }
  return { ok: false, error: r.status ? `balance endpoint unavailable (HTTP ${r.status})` : 'balance endpoint unavailable' };
}

export async function fetchExternalBalances({ force = false, opencodeBin = null } = {}) {
  if (!force && balanceCache.data && Date.now() - balanceCache.fetchedAt < BALANCE_CACHE_TTL_MS) {
    return { ...balanceCache.data, cached: true };
  }
  if (inFlightBalancePromise) return inFlightBalancePromise;
  inFlightBalancePromise = (async () => {
  const out = { fetchedAt: new Date().toISOString(), cached: false, providers: {} };

  const tasks = [];

  if (process.env.OPENROUTER_API_KEY) {
    tasks.push((async () => {
      const headers = {
        Authorization: `Bearer ${process.env.OPENROUTER_API_KEY}`,
      };
      const [k, c] = await Promise.all([
        safeJsonGet('https://openrouter.ai/api/v1/auth/key', headers),
        safeJsonGet('https://openrouter.ai/api/v1/credits', headers),
      ]);
      if (k.ok && k.data?.data) {
        const d = k.data.data;
        let totalCredits = null;
        let totalUsage = null;
        let remainingCredits = null;
        if (c.ok && c.data?.data) {
          const cd = c.data.data;
          totalCredits = cd.total_credits ?? cd.totalCredits ?? null;
          totalUsage = cd.total_usage ?? cd.totalUsage ?? null;
          if (typeof totalCredits === 'number' && typeof totalUsage === 'number') {
            remainingCredits = totalCredits - totalUsage;
          } else {
            remainingCredits = cd.remaining_credits ?? cd.remainingCredits ?? null;
          }
        }
        out.providers.openrouter = {
          ok: true,
          usage: d.usage ?? null,
          usageDaily: d.usage_daily ?? null,
          limit: d.limit ?? null,
          limitRemaining: d.limit_remaining ?? null,
          isFreeTier: Boolean(d.is_free_tier),
          rateLimit: d.rate_limit ?? null,
          totalCredits,
          totalUsage,
          remainingCredits,
        };
      } else {
        out.providers.openrouter = { ok: false, error: k.error || `HTTP ${k.status}` };
      }
    })());
  }

  if (process.env.DEEPSEEK_API_KEY) {
    tasks.push((async () => {
      const r = await safeJsonGet('https://api.deepseek.com/user/balance', {
        Authorization: `Bearer ${process.env.DEEPSEEK_API_KEY}`,
      });
      if (r.ok && r.data) {
        out.providers.deepseek = {
          ok: true,
          isAvailable: Boolean(r.data.is_available),
          balances: (r.data.balance_infos || []).map((b) => ({
            currency: b.currency,
            total: b.total_balance,
            granted: b.granted_balance,
            toppedUp: b.topped_up_balance,
          })),
        };
      } else {
        out.providers.deepseek = { ok: false, error: r.error || `HTTP ${r.status}` };
      }
    })());
  }

  if (process.env.SILICONFLOW_API_KEY) {
    tasks.push((async () => {
      out.providers.siliconflow = await probeSiliconFlowBalance({ apiKey: process.env.SILICONFLOW_API_KEY, force });
    })());
  }

  const ocBin = opencodeBin
    || process.env.OPENCODE_ACP_BIN
    || path.join(os.homedir(), 'AppData', 'Local', 'Programs', 'ai.opencode.desktop', 'resources', 'opencode-cli.exe');
  if (fs.existsSync(ocBin)) {
    tasks.push((async () => {
      try {
        const { stdout } = await execFileAsync(ocBin, ['stats', '--days', '30', '--models', '--cost', '--json'], {
          windowsHide: true, timeout: 6000, maxBuffer: 2 * 1024 * 1024,
        });
        if (stdout) {
          const j = JSON.parse(stdout);
          out.providers.opencode = {
            ok: true,
            sessions: j.sessions ?? 0,
            steps: j.steps ?? 0,
            cost: j.cost ?? 0,
            tokens: j.tokens || {},
            topModels: (j.models || []).slice(0, 6).map((m) => ({
              id: `${m.model?.providerID || ''}/${m.model?.id || ''}`,
              steps: m.steps ?? 0,
              input: m.tokens?.input ?? 0,
              output: m.tokens?.output ?? 0,
            })),
          };
        } else {
          out.providers.opencode = { ok: false, error: 'empty output' };
        }
      } catch (e) {
        const msg = String(e?.stderr || e?.message || 'exec failed').trim().slice(0, 120);
        out.providers.opencode = { ok: false, error: msg };
      }
    })());
  }

  await Promise.all(tasks);
  balanceCache = { fetchedAt: Date.now(), data: out };
  return out;
  })().finally(() => { inFlightBalancePromise = null; });
  return inFlightBalancePromise;
}

// Estimated monthly budget guard for a paid family (default: Gemini Tier 1 via
// dirac). Cost is computed from the local ledger for the current calendar month
// only, priced by cfg.budgets[family].pricingPer1M[model] (fallback _default).
// Entries belong to the family when routeId/model mentions it or engine matches
// the family name (e.g. engine "dirac" for family "gemini").
export function computeMonthlyBudgetStatus(cfg, { family = 'gemini', ledgerPath = getLedgerPath(), now = Date.now() } = {}) {
  const fam = String(family || 'gemini');
  const famLc = fam.toLowerCase();
  const bCfg = cfg?.budgets?.[fam] || {};
  const limitUsd = Number(bCfg.monthlyLimitUsd) || 0;
  const plnRate = Number(bCfg.plnRate) || 4.0;
  const warnAtPct = Number.isFinite(Number(bCfg.warnAtPct)) ? Number(bCfg.warnAtPct) : 80;
  const softBlockAtPct = Number.isFinite(Number(bCfg.softBlockAtPct)) ? Number(bCfg.softBlockAtPct) : 100;
  const pricing = bCfg.pricingPer1M || {};
  const def = pricing._default || { input: 0, output: 0, cached: 0 };

  const d = new Date(now);
  const pad = (n) => String(n).padStart(2, '0');
  const monthKey = `${d.getFullYear()}-${pad(d.getMonth() + 1)}`;
  const monthStart = new Date(d.getFullYear(), d.getMonth(), 1).getTime();
  const monthEnd = new Date(d.getFullYear(), d.getMonth() + 1, 1).getTime();

  const isFreeEvent = (ev) => {
    if (ev.billingMode === 'free') return true;
    const id = String(ev.routeId || '').toLowerCase();
    const model = String(ev.model || '').toLowerCase();
    const eng = String(ev.engine || '').toLowerCase();
    if (id.includes('-free') || model.includes(':free') || model.endsWith('-free') || id.includes('promo-model')) return true;
    if (eng === 'opencode' || eng === 'freebuff' || eng === 'perch' || eng === 'vibe') return true;
    return false;
  };

  const belongs = (ev) => {
    const id = String(ev.routeId || '').toLowerCase();
    const model = String(ev.model || '').toLowerCase();
    const eng = String(ev.engine || '').toLowerCase();
    const hay = `${id} ${model}`;
    if (famLc === 'deepseek') {
      if (isFreeEvent(ev)) return false;
      return hay.includes('deepseek') && (eng === 'commandcode' || eng === 'rest' || eng === 'deepseek');
    }
    if (famLc === 'meta') {
      if (isFreeEvent(ev)) return false;
      return hay.includes('meta') || hay.includes('muse') || hay.includes('ember');
    }
    if (famLc === 'gemini') {
      if (isFreeEvent(ev)) return false;
      return eng === 'dirac' || eng === 'gemini' || (eng === 'rest' && hay.includes('gemini'));
    }
    if (hay.includes(famLc)) return true;
    return eng === famLc || eng.includes(famLc);
  };

  let calls = 0;
  let spentUsd = 0;
  let hasEstimatedEntries = false;
  for (const ev of readLedgerEntries(ledgerPath)) {
    const tsMs = Date.parse(ev.ts || '');
    if (!Number.isFinite(tsMs) || tsMs < monthStart || tsMs >= monthEnd) continue;
    if (!belongs(ev)) continue;
    calls++;
    if (ev.tokensEstimated) hasEstimatedEntries = true;
    const basePrice = pricing[ev.model] || def;
    const peakMap = bCfg.peakPricingPer1M || null;
    const usePeak = famLc === 'deepseek' && peakMap && !isDeepSeekOffPeakUtc(tsMs);
    const price = usePeak ? (peakMap[ev.model] || peakMap._default || basePrice) : basePrice;
    const inputTokens = Number(ev.inputTokens) || 0;
    const cachedTokens = Math.min(Number(ev.cachedTokens) || 0, inputTokens);
    const nonCachedInput = Math.max(0, inputTokens - cachedTokens);
    const outputTokens = Number(ev.outputTokens) || 0;
    const reasoningTokens = Number(ev.reasoningTokens) || 0;
    const batchDiscount = ev.kind === 'batch' ? 0.5 : 1.0;
    spentUsd += batchDiscount * (nonCachedInput * (Number(price.input) || 0)
      + cachedTokens * (Number(price.cached) || 0)
      + (outputTokens + reasoningTokens) * (Number(price.output) || 0)) / 1_000_000;
  }

  const pct = limitUsd > 0 ? (spentUsd / limitUsd) * 100 : 0;
  return {
    family: fam,
    monthKey,
    calls,
    spentUsd,
    spentPln: spentUsd * plnRate,
    limitUsd,
    limitPln: limitUsd * plnRate,
    pct,
    hasEstimatedEntries,
    warn: limitUsd > 0 && pct >= warnAtPct,
    blocked: limitUsd > 0 && pct >= softBlockAtPct,
  };
}

export function computeAllMonthlyCosts(cfg, opts = {}) {
  const families = Object.keys(cfg?.budgets || { gemini: {} });
  const out = {};
  for (const family of families) {
    out[family] = computeMonthlyBudgetStatus(cfg, { ...opts, family });
  }
  return out;
}

export function formatUsageMarkdown(summary, balances = null, budgets = null) {
  const t = summary.totals;
  const lines = [
    `### agyro — Zużycie i Limity (${summary.period})`,
    `- Wywołania: **${t.calls}** (OK: ${t.ok}, błędy: ${t.errors}, rate-limit: ${t.rateLimits}, quota: ${t.quotas}, auth_expired: ${t.authExpired}, model_unavailable: ${t.modelUnavailable})`,
    `- Tokeny (router): in **${t.inputTokens.toLocaleString()}** · out **${t.outputTokens.toLocaleString()}**${t.reasoningTokens ? ` · reasoning ${t.reasoningTokens.toLocaleString()}` : ''}`,
    `- Zaoszczędzone tury AGY (mikro-pętla / Bugbot W1+W2 / pamięć): **${t.savedAgyTurns}**`,
    '',
  ];

  if (summary.byRoute.length) {
    lines.push('#### Per trasa', '| Trasa | Silnik | Wywołania | OK% | Limity | Śr. czas | Cooldown |', '|---|---|---|---|---|---|---|');
    for (const r of summary.byRoute.slice(0, 15)) {
      const pct = r.calls ? Math.round((r.ok / r.calls) * 100) + '%' : '—';
      const lim = [r.rateLimits && `429:${r.rateLimits}`, r.quotas && `quota:${r.quotas}`, r.authExpired && `auth:${r.authExpired}`, r.modelUnavailable && `model_unavailable:${r.modelUnavailable}`].filter(Boolean).join(' ') || '—';
      const cd = r.cooldown ? `${r.cooldown.kind}${r.cooldown.remainingSec != null ? ` (${r.cooldown.remainingSec}s)` : ''}` : 'OK';
      lines.push(`| ${r.routeId} | ${r.engine} | ${r.calls} | ${pct} | ${lim} | ${(r.avgDurationMs / 1000).toFixed(1)}s | ${cd} |`);
    }
    lines.push('');
  }

  if (balances?.providers && Object.keys(balances.providers).length) {
    lines.push('#### Oficjalne salda i statystyki zewnętrzne');
    for (const [name, info] of Object.entries(balances.providers)) {
      if (!info.ok) {
        lines.push(`- **${name}**: niedostępne (${info.error})`);
        continue;
      }
      if (name === 'openrouter') {
        let line = `- **OpenRouter**: usage=$${info.usage ?? '?'}, remaining=${info.limitRemaining != null ? '$' + info.limitRemaining : 'bez limitu'}, freeTier=${info.isFreeTier}`;
        if (info.totalCredits != null || info.totalUsage != null || info.remainingCredits != null) {
          line += `, credits=${info.remainingCredits ?? '?'} (total=${info.totalCredits ?? '?'}, used=${info.totalUsage ?? '?'})`;
        }
        lines.push(line);
      } else if (name === 'deepseek') {
        const b = (info.balances || []).map((x) => `${x.total} ${x.currency}`).join(', ') || 'brak';
        lines.push(`- **DeepSeek**: saldo=${b} (available=${info.isAvailable})`);
      } else if (name === 'siliconflow') {
        lines.push(`- **SiliconFlow**: totalBalance=${info.totalBalance ?? info.balance ?? '?'}`);
      } else if (name === 'opencode') {
        lines.push(`- **OpenCode (30d lokalnie)**: sesje=${info.sessions}, kroki=${info.steps}, tokeny in=${info.tokens?.input ?? 0} / out=${info.tokens?.output ?? 0}, koszt=$${info.cost ?? 0}`);
      }
    }
  }

  const gem = budgets?.gemini;
  const gemLimitUsd = Number(gem?.limitUsd) || 0;
  if (gem && gemLimitUsd > 0) {
    const pctTxt = Number.isFinite(gem.pct) ? gem.pct.toFixed(1) + '%' : '?%';
    const state = gem.blocked ? '⛔ miękka blokada aktywna (trasy Gemini pomijane)' : (gem.warn ? '⚠️ próg ostrzeżenia przekroczony' : 'OK');
    lines.push('', '#### Szacowany budżet miesięczny (Gemini Tier 1)',
      `- Miesiąc: **${gem.monthKey}** · wywołania: **${gem.calls}** · stan: ${state}`,
      `- Wydano (szacunek lokalny): **$${Number(gem.spentUsd || 0).toFixed(2)} / $${Number(gem.limitUsd || 0).toFixed(2)}** (~${Number(gem.spentPln || 0).toFixed(2)} zł / ${Number(gem.limitPln || 0).toFixed(2)} zł) · **${pctTxt}**`,
      `- (szacunek lokalny — dokładne saldo sprawdzaj w Google AI Studio / Cloud Billing)${gem.hasEstimatedEntries ? ' · część wpisów z estymowanymi tokenami' : ''}`);
  }

  const otherBudgets = Object.entries(budgets || {})
    .filter(([fam, b]) => b && !(fam === 'gemini' && gemLimitUsd > 0))
    .filter(([, b]) => (Number(b.calls) || 0) > 0 || (Number(b.limitUsd) || 0) > 0);
  if (otherBudgets.length) {
    lines.push('', '#### Koszty rodzin modeli (szacunek lokalny)');
    for (const [fam, b] of otherBudgets) {
      const lim = Number(b.limitUsd) || 0;
      const usd = `$${Number(b.spentUsd || 0).toFixed(2)}${lim > 0 ? ` / $${lim.toFixed(2)}` : ''}`;
      const pln = `~${Number(b.spentPln || 0).toFixed(2)} zł${lim > 0 ? ` / ${Number(b.limitPln || 0).toFixed(2)} zł` : ''}`;
      const pct = lim > 0 && Number.isFinite(b.pct) ? ` · ${b.pct.toFixed(1)}%` : '';
      lines.push(`- **${fam}**: ${usd} (${pln}) · wywołania: **${Number(b.calls) || 0}**${pct}`);
    }
  }
  return lines.join('\n');
}
