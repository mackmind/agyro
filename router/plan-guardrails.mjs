// Plan guardrails for agyro v2.4 — pure Node ESM, zero external deps.
// Tracks the free/low-cost Google AI plan allowances entirely from the local
// usage ledger: combined monthly Google credits (interactive + 50%-discounted
// batch + cache + Google Cloud), Gemini CLI rolling 24h calls, and Colab Pro
// monthly CCU. No network calls, no credential extraction, ToS-compliant.
import fs from 'node:fs';
import path from 'node:path';
import { readLedgerEntries } from './usage-tracker.mjs';
import { DEFAULT_MCP_CANONICAL_PATH } from './mcp-profiles.mjs';
import { resolveMnemonBin } from './memory-bridge.mjs';

export const DEFAULT_PLAN_LIMITS = {
  googleCredits: { monthlyLimitUsd: 10, warnAtPct: 80, softBlockAtPct: 100, plnRate: 4 },
  geminiCli: { enabled: true, dailyLimit: 1200, warnAtPct: 80, softBlockAtPct: 100, bin: 'gemini' },
  colabPro: { enabled: true, monthlyLimitCcu: 180, warnAtPct: 80, softBlockAtPct: 100 },
  geminiBatch: { enabled: true, discountFactor: 0.5 },
  geminiCache: { enabled: true, defaultTtlSeconds: 1800, maxTtlSeconds: 7200 },
  openrouterFree: { enabled: true, rpmLimit: 20, dailyLimit: 50, warnAtPct: 80, softBlockAtPct: 100 },
};

function isPlainObject(v) {
  return v !== null && typeof v === 'object' && !Array.isArray(v);
}

function cloneValue(v) {
  if (Array.isArray(v)) return v.map(cloneValue);
  if (isPlainObject(v)) {
    const out = {};
    for (const [k, val] of Object.entries(v)) out[k] = cloneValue(val);
    return out;
  }
  return v;
}

function mergePlain(base, over) {
  const out = cloneValue(isPlainObject(base) ? base : {});
  if (!isPlainObject(over)) return out;
  for (const [k, v] of Object.entries(over)) {
    if (v === undefined) continue;
    if (isPlainObject(v) && isPlainObject(out[k])) out[k] = mergePlain(out[k], v);
    else out[k] = cloneValue(v);
  }
  return out;
}

// Merge cfg.planLimits gently over DEFAULT_PLAN_LIMITS (user values win, missing
// nested keys fall back to defaults; original config is never mutated).
export function getPlanLimits(cfg) {
  return mergePlain(DEFAULT_PLAN_LIMITS, cfg?.planLimits);
}

function num(v, fallback = 0) {
  const n = Number(v);
  return Number.isFinite(n) ? n : fallback;
}

function monthBounds(now) {
  const d = new Date(now);
  const pad = (n) => String(n).padStart(2, '0');
  return {
    monthKey: `${d.getFullYear()}-${pad(d.getMonth() + 1)}`,
    monthStart: new Date(d.getFullYear(), d.getMonth(), 1).getTime(),
    monthEnd: new Date(d.getFullYear(), d.getMonth() + 1, 1).getTime(),
  };
}

function eventCostUsd(cfg, ev, { batchDiscount = 0.5, isBatch = false } = {}) {
  const recorded = ev?.costUsd ?? ev?.amountUsd ?? ev?.cost;
  if (recorded !== undefined && recorded !== null && Number.isFinite(Number(recorded))) {
    return Math.max(0, Number(recorded));
  }
  const pricing = cfg?.budgets?.gemini?.pricingPer1M || {};
  const price = pricing[ev?.model] || pricing._default || { input: 0, output: 0, cached: 0 };
  const inputTokens = Math.max(0, num(ev?.inputTokens));
  const rawCached = Math.max(0, num(ev?.cachedTokens));
  const cachedTokens = inputTokens > 0 ? Math.min(rawCached, inputTokens) : rawCached;
  const nonCachedInput = Math.max(0, inputTokens - cachedTokens);
  const outputTokens = num(ev?.outputTokens);
  const reasoningTokens = num(ev?.reasoningTokens);
  const base = (
    nonCachedInput * num(price.input)
    + cachedTokens * num(price.cached)
    + (outputTokens + reasoningTokens) * num(price.output)
  ) / 1_000_000;
  return Math.max(0, isBatch ? base * batchDiscount : base);
}

function isGoogleCreditsEvent(ev) {
  if (!ev || typeof ev !== 'object') return false;
  const kind = String(ev.kind || '').toLowerCase();
  const engine = String(ev.engine || '').toLowerCase();
  const routeId = String(ev.routeId || '').toLowerCase();
  const model = String(ev.model || '').toLowerCase();
  if (kind === 'gemini_cli' || engine === 'gemini-cli') return false;
  if (['gemini', 'dirac', 'gemini_batch', 'gemini_cache', 'google_cloud', 'google-cloud'].includes(kind)) return true;
  if (['gemini', 'dirac', 'gemini-batch', 'gemini-cache', 'google_cloud', 'google-cloud', 'google'].includes(engine)) return true;
  // Exclude third-party aggregators/harnesses even when serving a Gemini model
  if (['openrouter', 'opencode', 'siliconflow', 'perch', 'vibe', 'freebuff', 'longcat'].includes(engine)) return false;
  if (engine === 'commandcode' && !model.startsWith('google/') && !model.startsWith('gemini/')) return false;
  if (routeId.startsWith('rest-openrouter-') || routeId.startsWith('acp-openrouter-') || routeId.startsWith('opencode-') || routeId.startsWith('rest-siliconflow-') || routeId.startsWith('perch-') || routeId.startsWith('vibe-') || routeId.startsWith('rest-longcat-')) return false;
  return routeId.startsWith('dirac-') || routeId.startsWith('gemini-') || routeId.startsWith('google-');
}

function isBatchEvent(ev) {
  const kind = String(ev?.kind || '').toLowerCase();
  const engine = String(ev?.engine || '').toLowerCase();
  return kind === 'gemini_batch' || engine === 'gemini-batch';
}

function isOpenRouterFreeEvent(ev) {
  if (!ev || typeof ev !== 'object') return false;
  const hay = `${ev.routeId || ''} ${ev.model || ''} ${ev.engine || ''}`.toLowerCase();
  if (!hay.includes('openrouter')) return false;
  return hay.includes(':free') || hay.includes('openrouter/free') || hay.includes('-free');
}

export function computePlanGuardrailsStatus(cfg, { ledgerPath, now = Date.now(), externalBalances = null } = {}) {
  const limits = getPlanLimits(cfg);
  const entries = readLedgerEntries(ledgerPath);
  const tsNow = num(now, Date.now());
  const { monthKey, monthStart, monthEnd } = monthBounds(tsNow);
  const minCutoff = tsNow - 60 * 1000;
  const dayCutoff = tsNow - 24 * 3600 * 1000;
  const batchDiscount = num(limits.geminiBatch.discountFactor, 0.5);

  let spentUsd = 0;
  let creditsCalls = 0;
  let geminiCli24h = 0;
  let colabCcu = 0;
  let orFree1m = 0;
  let orFree24h = 0;

  for (const ev of entries) {
    if (!ev || typeof ev !== 'object') continue;
    const tsMs = Date.parse(ev.ts || '');
    if (!Number.isFinite(tsMs)) continue;
    const inMonth = tsMs >= monthStart && tsMs < monthEnd;

    if (inMonth && isGoogleCreditsEvent(ev)) {
      creditsCalls++;
      spentUsd += eventCostUsd(cfg, ev, { batchDiscount, isBatch: isBatchEvent(ev) });
    }

    const isCliEvent = String(ev.kind || '').toLowerCase() === 'gemini_cli'
      || String(ev.engine || '').toLowerCase() === 'gemini-cli';
    if (isCliEvent && tsMs >= dayCutoff && tsMs <= tsNow) geminiCli24h++;

    if (inMonth && String(ev.kind || '').toLowerCase() === 'colab_ccu') {
      colabCcu += Math.max(0, num(ev.ccuUsed));
    }

    if (tsMs <= tsNow && isOpenRouterFreeEvent(ev)) {
      if (tsMs >= minCutoff) orFree1m++;
      if (tsMs >= dayCutoff) orFree24h++;
    }
  }

  // --- googleCredits -------------------------------------------------------
  const gc = limits.googleCredits || {};
  const gcLimitUsd = Math.max(0, num(gc.monthlyLimitUsd, 10));
  const gcWarnAt = num(gc.warnAtPct, 80);
  const gcBlockAt = num(gc.softBlockAtPct, 100);
  const gcPlnRate = num(gc.plnRate, 4);
  const gcPct = gcLimitUsd > 0 ? (spentUsd / gcLimitUsd) * 100 : 0;
  const googleCredits = {
    spentUsd,
    spentPln: spentUsd * gcPlnRate,
    limitUsd: gcLimitUsd,
    limitPln: gcLimitUsd * gcPlnRate,
    remainingUsd: Math.max(0, gcLimitUsd - spentUsd),
    pct: gcPct,
    warn: gcLimitUsd > 0 && gcPct >= gcWarnAt,
    blocked: gcLimitUsd > 0 && gcPct >= gcBlockAt,
    calls: creditsCalls,
  };

  // --- geminiCli (rolling 24h) --------------------------------------------
  const cli = limits.geminiCli || {};
  const cliEnabled = cli.enabled !== false;
  const cliLimit = Math.max(0, num(cli.dailyLimit, 1200));
  const cliWarnAt = num(cli.warnAtPct, 80);
  const cliBlockAt = num(cli.softBlockAtPct, 100);
  const cliPct = cliLimit > 0 ? (geminiCli24h / cliLimit) * 100 : 0;
  const geminiCli = {
    used24h: geminiCli24h,
    dailyLimit: cliLimit,
    remaining24h: Math.max(0, cliLimit - geminiCli24h),
    pct: cliPct,
    warn: cliEnabled && cliLimit > 0 && cliPct >= cliWarnAt,
    blocked: cliEnabled && cliLimit > 0 && cliPct >= cliBlockAt,
    enabled: cliEnabled,
  };

  // --- colabPro (monthly CCU) ---------------------------------------------
  const colab = limits.colabPro || {};
  const colabEnabled = colab.enabled !== false;
  const colabLimit = Math.max(0, num(colab.monthlyLimitCcu, 180));
  const colabWarnAt = num(colab.warnAtPct, 80);
  const colabBlockAt = num(colab.softBlockAtPct, 100);
  const colabPct = colabLimit > 0 ? (colabCcu / colabLimit) * 100 : 0;
  const colabPro = {
    usedCcu: colabCcu,
    limitCcu: colabLimit,
    remainingCcu: Math.max(0, colabLimit - colabCcu),
    pct: colabPct,
    warn: colabEnabled && colabLimit > 0 && colabPct >= colabWarnAt,
    blocked: colabEnabled && colabLimit > 0 && colabPct >= colabBlockAt,
    enabled: colabEnabled,
  };

  // --- openrouterFree (rolling 60s RPM & rolling 24h RPD) ----------------
  const orf = limits.openrouterFree || {};
  const orfEnabled = orf.enabled !== false;
  const rpmLimit = Math.max(0, num(orf.rpmLimit, 20));
  const dailyLimit = Math.max(0, num(orf.dailyLimit, 50));
  const orTotalCredits = Number(externalBalances?.providers?.openrouter?.totalCredits);
  const effectiveDailyLimit = (Number.isFinite(orTotalCredits) && orTotalCredits >= 10)
    ? Math.max(dailyLimit, 1000)
    : dailyLimit;
  const orfWarnAt = num(orf.warnAtPct, 80);
  const orfBlockAt = num(orf.softBlockAtPct, 100);
  const rpmPct = rpmLimit > 0 ? (orFree1m / rpmLimit) * 100 : 0;
  const dailyPct = effectiveDailyLimit > 0 ? (orFree24h / effectiveDailyLimit) * 100 : 0;
  const orfPct = Math.max(rpmPct, dailyPct);
  const rpmBlocked = orfEnabled && rpmLimit > 0 && rpmPct >= orfBlockAt;
  const dailyBlocked = orfEnabled && effectiveDailyLimit > 0 && dailyPct >= orfBlockAt;
  const openrouterFree = {
    used1m: orFree1m,
    rpmLimit,
    remaining1m: Math.max(0, rpmLimit - orFree1m),
    used24h: orFree24h,
    dailyLimit: effectiveDailyLimit,
    remaining24h: Math.max(0, effectiveDailyLimit - orFree24h),
    pct: orfPct,
    warn: orfEnabled && orfPct >= orfWarnAt,
    blocked: rpmBlocked || dailyBlocked,
    blockedBy: dailyBlocked ? 'daily' : (rpmBlocked ? 'rpm' : null),
    enabled: orfEnabled,
  };

  return { monthKey, googleCredits, geminiCli, colabPro, openrouterFree };
}

function decision(status, reason, headroom) {
  return {
    allowed: status === 'ok' || status === 'warn',
    status,
    reason,
    headroom,
  };
}

function fmtUsd(n) {
  return `$${Number(n || 0).toFixed(2)}`;
}

export function checkGuardrailAllow(service, cfg, opts = {}) {
  const status = computePlanGuardrailsStatus(cfg, {
    ledgerPath: opts.ledgerPath,
    now: opts.now ?? Date.now(),
    externalBalances: opts.externalBalances ?? null,
  });
  const limits = getPlanLimits(cfg);

  if (service === 'googleCredits') {
    const gcCfg = limits.googleCredits || {};
    const g = status.googleCredits;
    if (gcCfg.enabled === false) return decision('disabled', 'Google credits guardrail disabled by planLimits', 0);
    const estimate = Math.max(0, num(opts.estimatedCostUsd));
    const projected = g.spentUsd + estimate;
    const limit = g.limitUsd;
    const projectedPct = limit > 0 ? (projected / limit) * 100 : 0;
    const warnAt = num(gcCfg.warnAtPct, 80);
    const blockAt = num(gcCfg.softBlockAtPct, 100);
    const headroom = limit > 0 ? Math.max(0, limit - projected) : 0;

    if (limit > 0 && (g.pct >= blockAt || projectedPct >= blockAt || projected > limit + 1e-9)) {
      return decision('blocked', `Google credits guardrail: projected ${fmtUsd(projected)} would exceed ${fmtUsd(limit)} monthly limit (${projectedPct.toFixed(1)}%)`, headroom);
    }
    if (limit > 0 && (g.pct >= warnAt || projectedPct >= warnAt)) {
      return decision('warn', `Google credits usage at ${projectedPct.toFixed(1)}% of ${fmtUsd(limit)} monthly limit (warn at ${warnAt}%)`, headroom);
    }
    if (limit <= 0) return decision('ok', 'Google credits guardrail has no monthly limit configured', 0);
    return decision('ok', `Google credits OK: ${fmtUsd(projected)} / ${fmtUsd(limit)} (${projectedPct.toFixed(1)}%)`, headroom);
  }

  if (service === 'geminiCli') {
    const cliCfg = limits.geminiCli || {};
    const c = status.geminiCli;
    if (cliCfg.enabled === false) return decision('disabled', 'Gemini CLI guardrail disabled by planLimits', 0);
    const estimate = Math.max(0, num(opts.estimatedCalls));
    const projected = c.used24h + estimate;
    const limit = c.dailyLimit;
    const projectedPct = limit > 0 ? (projected / limit) * 100 : 0;
    const warnAt = num(cliCfg.warnAtPct, 80);
    const blockAt = num(cliCfg.softBlockAtPct, 100);
    const headroom = limit > 0 ? Math.max(0, limit - projected) : 0;

    if (limit > 0 && (c.pct >= blockAt || projectedPct >= blockAt || projected > limit)) {
      return decision('blocked', `Gemini CLI guardrail: projected ${projected}/${limit} calls in rolling 24h would exceed daily limit`, headroom);
    }
    if (limit > 0 && (c.pct >= warnAt || projectedPct >= warnAt)) {
      return decision('warn', `Gemini CLI usage at ${projectedPct.toFixed(1)}% of ${limit} daily calls (warn at ${warnAt}%)`, headroom);
    }
    if (limit <= 0) return decision('ok', 'Gemini CLI guardrail has no daily limit configured', 0);
    return decision('ok', `Gemini CLI OK: ${projected}/${limit} calls in rolling 24h (${projectedPct.toFixed(1)}%)`, headroom);
  }

  if (service === 'colabPro') {
    const colabCfg = limits.colabPro || {};
    const c = status.colabPro;
    if (colabCfg.enabled === false) return decision('disabled', 'Colab Pro guardrail disabled by planLimits', 0);
    const estimate = Math.max(0, num(opts.estimatedCcu));
    const projected = c.usedCcu + estimate;
    const limit = c.limitCcu;
    const projectedPct = limit > 0 ? (projected / limit) * 100 : 0;
    const warnAt = num(colabCfg.warnAtPct, 80);
    const blockAt = num(colabCfg.softBlockAtPct, 100);
    const headroom = limit > 0 ? Math.max(0, limit - projected) : 0;

    if (limit > 0 && (c.pct >= blockAt || projectedPct >= blockAt || projected > limit + 1e-9)) {
      return decision('blocked', `Colab Pro guardrail: projected ${projected.toFixed(2)} CCU would exceed ${limit} CCU monthly limit`, headroom);
    }
    if (limit > 0 && (c.pct >= warnAt || projectedPct >= warnAt)) {
      return decision('warn', `Colab Pro usage at ${projectedPct.toFixed(1)}% of ${limit} CCU monthly limit (warn at ${warnAt}%)`, headroom);
    }
    if (limit <= 0) return decision('ok', 'Colab Pro guardrail has no monthly CCU limit configured', 0);
    return decision('ok', `Colab Pro OK: ${projected.toFixed(2)} / ${limit} CCU (${projectedPct.toFixed(1)}%)`, headroom);
  }

  if (service === 'openrouterFree') {
    const orfCfg = limits.openrouterFree || {};
    const o = status.openrouterFree;
    if (orfCfg.enabled === false) return decision('disabled', 'OpenRouter :free guardrail disabled by planLimits', 0);
    const estimate = Math.max(0, num(opts.estimatedCalls));
    const projected1m = o.used1m + estimate;
    const projected24h = o.used24h + estimate;
    const rpmPct = o.rpmLimit > 0 ? (projected1m / o.rpmLimit) * 100 : 0;
    const dailyPct = o.dailyLimit > 0 ? (projected24h / o.dailyLimit) * 100 : 0;
    const projectedPct = Math.max(rpmPct, dailyPct);
    const warnAt = num(orfCfg.warnAtPct, 80);
    const blockAt = num(orfCfg.softBlockAtPct, 100);
    const rem1m = o.rpmLimit > 0 ? Math.max(0, o.rpmLimit - projected1m) : Infinity;
    const rem24h = o.dailyLimit > 0 ? Math.max(0, o.dailyLimit - projected24h) : Infinity;
    const rawHeadroom = Math.min(rem1m, rem24h);
    const headroom = Number.isFinite(rawHeadroom) ? rawHeadroom : 0;

    if (o.blocked || (o.rpmLimit > 0 && (rpmPct >= blockAt || projected1m > o.rpmLimit)) || (o.dailyLimit > 0 && (dailyPct >= blockAt || projected24h > o.dailyLimit))) {
      return decision('blocked', `OpenRouter :free guardrail: ${projected1m}/${o.rpmLimit} RPM, ${projected24h}/${o.dailyLimit} 24h (${projectedPct.toFixed(1)}%)`, headroom);
    }
    if (o.warn || projectedPct >= warnAt) {
      return decision('warn', `OpenRouter :free usage at ${projectedPct.toFixed(1)}% (${projected1m}/${o.rpmLimit} RPM, ${projected24h}/${o.dailyLimit} 24h, warn at ${warnAt}%)`, headroom);
    }
    if (o.rpmLimit <= 0 && o.dailyLimit <= 0) return decision('ok', 'OpenRouter :free guardrail has no RPM/daily limits configured', 0);
    return decision('ok', `OpenRouter :free OK: ${projected1m}/${o.rpmLimit} RPM, ${projected24h}/${o.dailyLimit} 24h (${projectedPct.toFixed(1)}%)`, headroom);
  }

  return decision('blocked', `Unknown guardrail service "${service}"`, 0);
}

// ---- Optional service detection (read-only, cached 60s, never throws) ----

const DETECT_TTL_MS = 60 * 1000;
let detectCache = { at: 0, value: null };

function pathDirs() {
  const raw = String(process.env.PATH || process.env.Path || '');
  return raw.split(path.delimiter).map((s) => s.trim().replace(/^"|"$/g, '')).filter(Boolean);
}

function pathExts() {
  if (process.platform !== 'win32') return [''];
  const raw = String(process.env.PATHEXT || '.EXE;.CMD;.BAT;.COM');
  return ['', ...raw.split(';').map((s) => s.trim()).filter(Boolean)];
}

function findBinaryOnPath(name) {
  if (!name) return false;
  const dirs = pathDirs();
  const exts = pathExts();
  for (const dir of dirs) {
    for (const ext of exts) {
      try {
        if (fs.existsSync(path.join(dir, `${name}${ext}`))) return true;
      } catch { /* ignore inaccessible PATH entries */ }
    }
  }
  return false;
}

function colabMcpInCanonical() {
  try {
    const canonicalPath = process.env.AGYRO_MCP_CANONICAL
      || process.env.SMART_ROUTER_MCP_CANONICAL
      || DEFAULT_MCP_CANONICAL_PATH;
    if (!canonicalPath || !fs.existsSync(canonicalPath)) return false;
    const raw = fs.readFileSync(canonicalPath, 'utf8');
    const parsed = JSON.parse(raw);
    const servers = parsed?.mcpServers;
    if (!servers || typeof servers !== 'object') return false;
    return Object.entries(servers).some(([key, val]) => /colab/i.test(key) && val && typeof val === 'object');
  } catch {
    return false;
  }
}

export function detectOptionalServices(cfg, { force = false } = {}) {
  const now = Date.now();
  if (!force && detectCache.value && now - detectCache.at < DETECT_TTL_MS) {
    return { ...detectCache.value };
  }
  const result = {
    geminiApiKey: Boolean(process.env.GEMINI_API_KEY),
    geminiCli: false,
    gcloud: false,
    firebase: false,
    gitleaks: false,
    mnemon: false,
    colabMcp: false,
  };
  try { result.geminiCli = findBinaryOnPath('gemini'); } catch { result.geminiCli = false; }
  try { result.gcloud = findBinaryOnPath('gcloud'); } catch { result.gcloud = false; }
  try { result.firebase = findBinaryOnPath('firebase'); } catch { result.firebase = false; }
  try { result.gitleaks = findBinaryOnPath('gitleaks'); } catch { result.gitleaks = false; }
  try { result.mnemon = Boolean(resolveMnemonBin()) || findBinaryOnPath('mnemon'); } catch { result.mnemon = false; }
  try { result.colabMcp = colabMcpInCanonical() || findBinaryOnPath('colab-mcp'); } catch { result.colabMcp = false; }
  detectCache = { at: now, value: result };
  return { ...result };
}
