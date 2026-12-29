// Config + helpers for smart-hybrid-router (pure Node ESM, no deps).
import fs from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { getPlanLimits } from './plan-guardrails.mjs';
import { poolIdForRoute, CB_STATES } from './circuit-breaker.mjs';

export function normalizeKey(str) {
  return String(str ?? '').toLowerCase().replace(/[\s\-._\/\\:]+/g, '');
}

function isPlainObject(v) {
  return v !== null && typeof v === 'object' && !Array.isArray(v);
}

function mergeLocalOverlay(cfg, local) {
  if (isPlainObject(local.acp)) cfg.acp = { ...(isPlainObject(cfg.acp) ? cfg.acp : {}), ...local.acp };
  if (isPlainObject(local.acpEngines)) {
    if (!isPlainObject(cfg.acpEngines)) cfg.acpEngines = {};
    for (const [name, engineCfg] of Object.entries(local.acpEngines)) {
      if (!isPlainObject(engineCfg)) continue;
      cfg.acpEngines[name] = { ...(isPlainObject(cfg.acpEngines[name]) ? cfg.acpEngines[name] : {}), ...engineCfg };
    }
  }
  if (isPlainObject(local.rest)) cfg.rest = { ...(isPlainObject(cfg.rest) ? cfg.rest : {}), ...local.rest };
  if (isPlainObject(local.budgets)) {
    if (!isPlainObject(cfg.budgets)) cfg.budgets = {};
    for (const [family, familyCfg] of Object.entries(local.budgets)) {
      if (!isPlainObject(familyCfg)) continue;
      cfg.budgets[family] = { ...(isPlainObject(cfg.budgets[family]) ? cfg.budgets[family] : {}), ...familyCfg };
    }
  }
  if (isPlainObject(local.tiers)) {
    if (!isPlainObject(cfg.tiers)) cfg.tiers = {};
    for (const [tierName, tierCfg] of Object.entries(local.tiers)) {
      if (!isPlainObject(tierCfg)) continue;
      cfg.tiers[tierName] = { ...(isPlainObject(cfg.tiers[tierName]) ? cfg.tiers[tierName] : {}), ...tierCfg };
    }
  }
  if (isPlainObject(local.planLimits)) {
    if (!isPlainObject(cfg.planLimits)) cfg.planLimits = {};
    for (const [section, sectionCfg] of Object.entries(local.planLimits)) {
      if (!isPlainObject(sectionCfg)) continue;
      cfg.planLimits[section] = { ...(isPlainObject(cfg.planLimits[section]) ? cfg.planLimits[section] : {}), ...sectionCfg };
    }
  }
  if (Array.isArray(local.cascade)) {
    if (!Array.isArray(cfg.cascade)) cfg.cascade = [];
    for (const route of local.cascade) {
      if (!isPlainObject(route)) continue;
      const idx = route.id ? cfg.cascade.findIndex((r) => r && r.id === route.id) : -1;
      if (idx >= 0) cfg.cascade[idx] = { ...cfg.cascade[idx], ...route };
      else cfg.cascade.push(route);
    }
  }
}

const SKIP_INTERPOLATE_KEYS = new Set(['apiKeyEnv', 'passEnvMap']);

function interpolateConfig(node, vars) {
  if (typeof node === 'string') {
    return node.replace(/\$\{(HOME|HERE|NODE)\}/g, (m, key) => vars[key] ?? m);
  }
  if (Array.isArray(node)) {
    for (let i = 0; i < node.length; i++) node[i] = interpolateConfig(node[i], vars);
    return node;
  }
  if (isPlainObject(node)) {
    for (const key of Object.keys(node)) {
      if (SKIP_INTERPOLATE_KEYS.has(key)) continue;
      node[key] = interpolateConfig(node[key], vars);
    }
    return node;
  }
  return node;
}

const configCache = new Map(); // absConfigPath -> { mainSig, localSig, cfg }

function statSig(p) {
  try {
    const st = fs.statSync(p);
    return `${st.mtimeMs}:${st.size}`;
  } catch {
    return 'missing';
  }
}

export function loadConfig(configPath) {
  const absConfigPath = path.resolve(configPath);
  const localPath = path.join(path.dirname(absConfigPath), 'models.local.json');
  const mainSig = statSig(absConfigPath);
  const localSig = statSig(localPath);
  const cached = configCache.get(absConfigPath);
  if (cached && cached.mainSig === mainSig && cached.localSig === localSig) {
    return structuredClone(cached.cfg);
  }
  const raw = fs.readFileSync(absConfigPath, 'utf8').replace(/^\uFEFF/, '');
  const cfg = JSON.parse(raw);
  if (!cfg || typeof cfg !== 'object') throw new Error('models.json: root must be an object');

  if (localSig !== 'missing') {
    const localRaw = fs.readFileSync(localPath, 'utf8').replace(/^\uFEFF/, '');
    const local = JSON.parse(localRaw);
    if (isPlainObject(local)) mergeLocalOverlay(cfg, local);
  }

  interpolateConfig(cfg, {
    HOME: os.homedir(),
    HERE: path.dirname(absConfigPath),
    NODE: process.execPath,
  });

  if (!cfg.acp || typeof cfg.acp !== 'object') throw new Error('models.json: missing "acp" section');
  if (!Array.isArray(cfg.cascade)) throw new Error('models.json: "cascade" must be an array');
  const ids = new Set();
  for (const r of cfg.cascade) {
    if (!r.id || !r.type || !r.model) throw new Error(`models.json: route needs id/type/model: ${JSON.stringify(r).slice(0, 80)}`);
    if (ids.has(r.id)) throw new Error(`models.json: duplicate route id ${r.id}`);
    ids.add(r.id);
    if (r.type === 'openai_chat' && (!r.baseUrl || !r.apiKeyEnv)) throw new Error(`models.json: route ${r.id} needs baseUrl + apiKeyEnv`);
  }
  // Validate passEnvMap (base acp + every engine): flat string->string of env var
  // NAMES only. Antigravity/ADC credentials and literal keys are hard errors.
  // A rejected value is never echoed into the message (it may be a literal key).
  const passEnvEntries = [
    ['acp', cfg.acp],
    ...Object.entries(cfg.acpEngines || {}).map(([n, e]) => [`acpEngines.${n}`, e]),
  ];
  for (const [ename, ecfg] of passEnvEntries) {
    const map = ecfg?.passEnvMap;
    if (map === undefined || map === null) continue;
    if (typeof map !== 'object' || Array.isArray(map)) {
      throw new Error(`models.json: ${ename}.passEnvMap must be a flat object { TARGET_VAR: "SOURCE_VAR" }`);
    }
    for (const [target, source] of Object.entries(map)) {
      if (typeof source !== 'string' || !source) {
        throw new Error(`models.json: ${ename}.passEnvMap["${target}"] must be an env var name (non-empty string)`);
      }
      const tUp = String(target).toUpperCase();
      const sUp = source.toUpperCase();
      const isForbidden = (n) => n.startsWith('ANTIGRAVITY_') || n === 'GOOGLE_APPLICATION_CREDENTIALS';
      if (isForbidden(sUp) || isForbidden(tUp)) {
        throw new Error(`models.json: ${ename}.passEnvMap must not reference Antigravity/ADC credentials (target "${target}")`);
      }
      const looksLiteral = /AIza[0-9A-Za-z_-]{8,}/.test(source)
        || /(?:^|[^A-Za-z0-9])(?:sk|rk|pk)-[A-Za-z0-9_-]{8,}/.test(source)
        || /ghp_[A-Za-z0-9]{16,}/.test(source)
        || !/^[A-Za-z_][A-Za-z0-9_]*$/.test(source);
      if (looksLiteral) {
        throw new Error(`models.json: ${ename}.passEnvMap["${target}"] must be an env var NAME, not a literal key/value`);
      }
    }
  }
  if (cfg.tiers && typeof cfg.tiers === 'object') {
    for (const [tName, tCfg] of Object.entries(cfg.tiers)) {
      for (const rid of tCfg?.routes || []) {
        if (!ids.has(rid)) process.stderr.write(`[router] warning: tier "${tName}" references unknown route "${rid}"\n`);
      }
      // Detect simple fallbackTier cycles
      const seen = new Set([tName]);
      let cur = tCfg?.fallbackTier || null;
      while (cur && cfg.tiers[cur]) {
        if (seen.has(cur)) {
          process.stderr.write(`[router] warning: fallbackTier cycle detected at "${tName}" -> "${cur}"\n`);
          break;
        }
        seen.add(cur);
        cur = cfg.tiers[cur]?.fallbackTier || null;
      }
    }
  }
  // Attach defaults gently: cfg.planLimits values win, missing nested keys filled.
  cfg.planLimits = getPlanLimits(cfg);
  configCache.set(absConfigPath, { mainSig, localSig, cfg: structuredClone(cfg) });
  return cfg;
}

export function saveConfig(configPath, cfg) {
  const absConfigPath = path.resolve(configPath);
  try { fs.copyFileSync(configPath, configPath + '.bak'); } catch { /* first save */ }
  const tmp = configPath + '.tmp';
  fs.writeFileSync(tmp, JSON.stringify(cfg, null, 2) + '\n', 'utf8');
  fs.renameSync(tmp, configPath);
  configCache.delete(absConfigPath);
}

function routeMatches(route, p) {
  if (!p) return false;
  const fields = [route.id, route.model, route.label, ...(route.aliases || [])].map(normalizeKey).filter(Boolean);
  for (const f of fields) {
    if (f === p) return true;
    if (p.length >= 3 && (f.includes(p) || (f.length >= 3 && p.includes(f)))) return true;
  }
  return (route.tags || []).some((t) => normalizeKey(t) === p);
}

export const TIER_NAMES = ['neon', 'helium', 'advanced', 'reviewer', 'coder', 'routine', 'multimodal'];

export function routeFamily(route) {
  if (!route) return 'unknown';
  if (route.family) return normalizeKey(route.family);
  const hay = `${route.id || ''} ${route.model || ''} ${(route.tags || []).join(' ')}`.toLowerCase();
  if (/deepseek/.test(hay)) return 'deepseek';
  if (/\bglm\b|glm-/.test(hay)) return 'glm';
  if (/mistral/.test(hay)) return 'mistral';
  if (/longcat/.test(hay)) return 'longcat';
  if (/mimo/.test(hay)) return 'mimo';
  if (/iceman/.test(hay)) return 'iceman';
  if (/muse|meta-ai|meta\/|ember/.test(hay)) return 'meta';
  if (/subq|savant/.test(hay)) return 'subq';
  if (/nemotron|nvidia/.test(hay)) return 'nvidia';
  if (/\bhy4\b/.test(hay)) return 'hy4';
  if (/tinsel/.test(hay)) return 'tinsel';
  if (/flint/.test(hay)) return 'flint';
  if (/laguna/.test(hay)) return 'laguna';
  if (/promo-model/.test(hay)) return 'perch-promo';
  if (/roost/.test(hay)) return 'roost';
  if (/gemini/.test(hay)) return 'gemini';
  return normalizeKey(route.engine || route.id || 'other');
}

export function isConfidentialUnsafe(route) {
  const tags = (route?.tags || []).map((t) => normalizeKey(t));
  return tags.includes('stealth') || tags.includes('logsdata');
}

function isRouteExhausted(route, exhaustedProviders) {
  if (!route || !exhaustedProviders) return false;
  const id = String(route.id || '').toLowerCase();
  const model = String(route.model || '').toLowerCase();
  const engine = String(route.engine || (route.type === 'acp' ? 'commandcode' : '')).toLowerCase();
  const apiKeyEnv = String(route.apiKeyEnv || '');

  if (exhaustedProviders.deepseek) {
    const isDirectDeepseek = apiKeyEnv === 'DEEPSEEK_API_KEY'
      || ((id.includes('deepseek') || model.includes('deepseek'))
        && (engine === 'commandcode' || (route.type === 'openai_chat' && apiKeyEnv === 'DEEPSEEK_API_KEY')));
    if (isDirectDeepseek) return true;
  }

  if (exhaustedProviders.siliconflow) {
    if (apiKeyEnv === 'SILICONFLOW_API_KEY' || id.startsWith('rest-siliconflow-')) return true;
  }

  const isOpenRouter = apiKeyEnv === 'OPENROUTER_API_KEY' || id.includes('openrouter') || model.includes('openrouter');
  if (exhaustedProviders.openrouter_key_exhausted && (apiKeyEnv === 'OPENROUTER_API_KEY' || id.includes('openrouter'))) {
    return true;
  }
  if (isOpenRouter) {
    const isOrFree = model.includes(':free') || model.includes('openrouter/free') || id.includes('-free');
    if (isOrFree && exhaustedProviders.openrouter_free) return true;
    if (!isOrFree && exhaustedProviders.openrouter_paid) return true;
  }

  return false;
}

export function selectRoutes(cfg, {
  preferredModel,
  mode = 'auto',
  strict = false,
  tier = null,
  strictTier = false,
  fallbackToCascade = false,
  confidentialOnly = false,
  excludeFamily = null,
  hasImages = false,
  cooldowns = null,
  healthStats = null,
  checkKeys = false,
  enginesAvailable = null,
  exhaustedProviders = null,
  routingStrategy = null,
  adaptiveScores = null,
  banditScores = null,
  activeLocks = null,
  allowEdits = false,
  circuitBreakerSnapshot = null,
} = {}) {
  const byId = new Map(cfg.cascade.map((r) => [r.id, r]));
  const tierBucket = new Map(); // route.id -> tier hop depth (0 = primary tier, 1 = first fallbackTier, ...)
  let effectiveTier = tier;
  if ((!effectiveTier || effectiveTier === 'auto') && hasImages && cfg.tiers?.multimodal) {
    effectiveTier = 'multimodal';
  }

  let routes;
  if (effectiveTier && effectiveTier !== 'auto' && cfg.tiers && cfg.tiers[effectiveTier]) {
    const picked = [];
    const seen = new Set();
    const visitedTiers = new Set();
    let cur = effectiveTier;
    let hop = 0;
    while (cur && cfg.tiers[cur] && !visitedTiers.has(cur)) {
      visitedTiers.add(cur);
      const tCfg = cfg.tiers[cur];
      for (const rid of tCfg.routes || []) {
        if (seen.has(rid)) continue;
        const r = byId.get(rid);
        if (r && r.enabled !== false) {
          seen.add(rid);
          tierBucket.set(r.id, hop);
          picked.push(r);
        }
      }
      if (strictTier) break;
      hop++;
      cur = tCfg.fallbackTier || null;
    }
    if (!strictTier && fallbackToCascade) {
      for (const r of cfg.cascade) {
        if (r.enabled !== false && !seen.has(r.id)) {
          seen.add(r.id);
          tierBucket.set(r.id, hop);
          picked.push(r);
        }
      }
    }
    routes = picked;
  } else {
    routes = cfg.cascade.filter((r) => r.enabled !== false);
    for (const r of routes) tierBucket.set(r.id, 0);
  }

  if (mode === 'acp_only') routes = routes.filter((r) => r.type === 'acp');
  if (mode === 'rest_only') routes = routes.filter((r) => r.type === 'openai_chat');
  if (confidentialOnly) routes = routes.filter((r) => !isConfidentialUnsafe(r));

  if (excludeFamily) {
    const ex = normalizeKey(excludeFamily);
    const diffFamily = routes.filter((r) => routeFamily(r) !== ex);
    if (diffFamily.length) routes = diffFamily;
  }

  if (checkKeys) {
    routes = routes.filter((r) => !(r.type === 'openai_chat' && r.apiKeyEnv && !process.env[r.apiKeyEnv]));
  }

  if (enginesAvailable && typeof enginesAvailable === 'object') {
    routes = routes.filter((r) => {
      if (r.type !== 'acp') return true;
      const eng = r.engine || 'commandcode';
      return enginesAvailable[eng] !== false;
    });
  }

  if (exhaustedProviders && typeof exhaustedProviders === 'object' && !preferredModel) {
    routes = routes.filter((r) => !isRouteExhausted(r, exhaustedProviders));
  }

  const p = normalizeKey(preferredModel);
  if (p) {
    const hit = routes.filter((r) => routeMatches(r, p));
    const exactId = hit.filter((r) => normalizeKey(r.id) === p);
    const orderedHit = exactId.length ? [...exactId, ...hit.filter((r) => !exactId.includes(r))] : hit;
    routes = strict ? orderedHit : [...orderedHit, ...routes.filter((r) => !hit.includes(r))];
  }

  if (cooldowns && typeof cooldowns === 'object' && Object.keys(cooldowns).length) {
    const healthy = [];
    const softCooled = [];
    const hardBlocked = [];
    for (const r of routes) {
      const cd = cooldowns[r.id];
      if (!cd) healthy.push(r);
      else if (cd.kind === 'auth_expired' || cd.kind === 'quota' || cd.kind === 'model_unavailable') hardBlocked.push(r);
      else softCooled.push(r);
    }
    // Prefer healthy first, then soft rate-limited; skip auth_expired/quota unless nothing else exists.
    routes = healthy.length || softCooled.length ? [...healthy, ...softCooled] : hardBlocked;
  }

  if (circuitBreakerSnapshot && typeof circuitBreakerSnapshot === 'object' && !strict) {
    const pools = circuitBreakerSnapshot.pools || {};
    const cbRoutes = circuitBreakerSnapshot.routes || {};
    const open = [];
    const usable = [];
    for (const r of routes) {
      const pid = poolIdForRoute(r).replace(/^pool:/, '');
      const pState = pools[pid];
      const rState = cbRoutes[r.id];
      if ((pState && pState.state === CB_STATES.OPEN) || (rState && rState.state === CB_STATES.OPEN)) {
        open.push(r);
      } else {
        usable.push(r);
      }
    }
    if (usable.length) routes = usable;
    else routes = open;
  }

  if (healthStats && typeof healthStats === 'object' && !preferredModel) {
    const degradedRank = (r) => {
      const st = healthStats[r.id];
      return (st?.degraded || (Number(st?.consecutiveFailures) || 0) >= 3) ? 1 : 0;
    };
    const indexMap = new Map(routes.map((r, i) => [r.id, i]));
    routes = [...routes].sort((a, b) => {
      const deg = degradedRank(a) - degradedRank(b);
      if (deg !== 0) return deg;
      const hopDiff = (tierBucket.get(a.id) ?? 0) - (tierBucket.get(b.id) ?? 0);
      if (hopDiff !== 0) return hopDiff;
      return (indexMap.get(a.id) ?? 0) - (indexMap.get(b.id) ?? 0);
    });
  }

  const effectiveStrategy = routingStrategy || cfg?.routing?.strategy || 'adaptive';
  if (effectiveStrategy === 'bandit' && !preferredModel && banditScores && typeof banditScores === 'object') {
    const indexMap = new Map(routes.map((r, i) => [r.id, i]));
    routes = [...routes].sort((a, b) => {
      const hopDiff = (tierBucket.get(a.id) ?? 0) - (tierBucket.get(b.id) ?? 0);
      if (hopDiff !== 0) return hopDiff;
      const sa = banditScores[a.id];
      const sb = banditScores[b.id];
      if (sa && sb && Math.abs((sb.sampledScore ?? 0) - (sa.sampledScore ?? 0)) > 0.001) {
        return (sb.sampledScore ?? 0) - (sa.sampledScore ?? 0);
      }
      return (indexMap.get(a.id) ?? 0) - (indexMap.get(b.id) ?? 0);
    });
  } else if (effectiveStrategy === 'adaptive' && !preferredModel && adaptiveScores && typeof adaptiveScores === 'object') {
    const indexMap = new Map(routes.map((r, i) => [r.id, i]));
    const minSamples = Number(cfg?.routing?.minSamples) || 5;
    routes = [...routes].sort((a, b) => {
      const hopDiff = (tierBucket.get(a.id) ?? 0) - (tierBucket.get(b.id) ?? 0);
      if (hopDiff !== 0) return hopDiff;
      const sa = adaptiveScores[a.id];
      const sb = adaptiveScores[b.id];
      const ea = sa && sa.eligible && sa.samples >= minSamples;
      const eb = sb && sb.eligible && sb.samples >= minSamples;
      if (ea && eb) {
        if (Math.abs(sb.score - sa.score) > 0.001) return sb.score - sa.score;
      }
      return (indexMap.get(a.id) ?? 0) - (indexMap.get(b.id) ?? 0);
    });
  }

  // O-6: Non-destructively demote routes whose singleton engine is currently at capacity (e.g. 1-slot freebuff).
  if (activeLocks && typeof activeLocks === 'object' && !strict && !preferredModel) {
    const free = [];
    const busy = [];
    for (const r of routes) {
      const eng = r.type === 'acp' ? (r.engine || 'commandcode') : null;
      if (eng && activeLocks[eng]) busy.push(r);
      else free.push(r);
    }
    if (free.length) routes = [...free, ...busy];
  }

  if (allowEdits && mode === 'auto' && !preferredModel) {
    const acp = routes.filter((r) => r.type === 'acp');
    const rest = routes.filter((r) => r.type !== 'acp');
    if (acp.length && rest.length) routes = [...acp, ...rest];
  }

  return routes;
}

export function resolveAcpEngine(cfg, engineName = 'commandcode') {
  const base = cfg?.acp || {};
  const engines = cfg?.acpEngines;
  const engineCfg = engines && typeof engines === 'object' ? engines[engineName] : undefined;
  if (!engineCfg || typeof engineCfg !== 'object') return { engine: engineName, ...base };
  return { engine: engineName, ...base, ...engineCfg };
}

export function buildSanitizedEnv(acpCfg, route = null) {
  const env = { ...process.env };
  const exact = new Set((acpCfg.stripEnvExact || []).map((s) => s.toLowerCase()));
  const prefixes = (acpCfg.stripEnvPrefixes || []).map((s) => s.toLowerCase());
  for (const k of Object.keys(env)) {
    const lk = k.toLowerCase();
    if (exact.has(lk) || prefixes.some((p) => lk.startsWith(p))) delete env[k];
  }
  const caKey = Object.keys(env).find((k) => k.toUpperCase() === 'NODE_EXTRA_CA_CERTS');
  if (!caKey && acpCfg.defaultCaBundle && fs.existsSync(acpCfg.defaultCaBundle)) {
    env.NODE_EXTRA_CA_CERTS = acpCfg.defaultCaBundle;
  }
  for (const [k, v] of Object.entries(acpCfg.extraEnv || {})) env[k] = String(v);
  // Explicit passthrough: { TARGET_VAR: 'SOURCE_VAR' } read from the ORIGINAL
  // process.env (case-insensitive on Windows), so a stripped source (e.g.
  // GEMINI_API_KEY) can still be handed to exactly one engine under a new name.
  // Hard fuse: Antigravity/ADC sources are always refused, even if loadConfig
  // was bypassed. Values are never logged.
  for (const [targetKey, sourceKey] of Object.entries(acpCfg.passEnvMap || {})) {
    const src = String(sourceKey);
    const up = src.toUpperCase();
    if (up.startsWith('ANTIGRAVITY_') || up === 'GOOGLE_APPLICATION_CREDENTIALS') {
      process.stderr.write(`[router] warning: passEnvMap refused forbidden source "${src}" -> "${targetKey}"\n`);
      continue;
    }
    const actualKey = Object.keys(process.env).find((k) => k.toLowerCase() === src.toLowerCase());
    const val = actualKey ? process.env[actualKey] : undefined;
    if (typeof val === 'string' && val) env[targetKey] = val;
  }
  if (acpCfg.routeModelEnv) {
    const m = route?.model || acpCfg.defaultModel;
    if (m) env[acpCfg.routeModelEnv] = String(m);
  }
  for (const [k, v] of Object.entries(route?.extraEnv || {})) env[k] = String(v);
  return env;
}

export function isInside(target, base) {
  const t = path.resolve(target).toLowerCase();
  const b = path.resolve(base).toLowerCase();
  return t === b || t.startsWith(b.endsWith(path.sep) ? b : b + path.sep);
}

export function isProtectedPath(target, blocked = []) {
  return blocked.some((b) => isInside(target, b));
}

const IMAGE_MIME = {
  '.png': 'image/png',
  '.jpg': 'image/jpeg',
  '.jpeg': 'image/jpeg',
  '.webp': 'image/webp',
  '.gif': 'image/gif',
};
const MAX_IMAGE_BYTES = 10 * 1024 * 1024;
const MAX_TOTAL_IMAGE_BYTES = 20 * 1024 * 1024;

export function isImagePath(p) {
  return Object.prototype.hasOwnProperty.call(IMAGE_MIME, path.extname(String(p ?? '')).toLowerCase());
}

// Read image files as base64 with MIME detection and size caps (never decoded as UTF-8 text).
export function loadImages(imagePaths, cwd) {
  const images = [];
  const notes = [];
  if (!Array.isArray(imagePaths) || !imagePaths.length) return { images, notes };
  let total = 0;
  for (const p of imagePaths) {
    const abs = path.resolve(cwd || process.cwd(), p);
    const mimeType = IMAGE_MIME[path.extname(abs).toLowerCase()];
    if (!mimeType) { notes.push(`pominięto (nieobsługiwany format): ${abs}`); continue; }
    let buf;
    try { buf = fs.readFileSync(abs); } catch (e) { notes.push(`nie można odczytać ${abs}: ${e.code || e.message}`); continue; }
    if (buf.length > MAX_IMAGE_BYTES) { notes.push(`pominięto (${(buf.length / 1048576).toFixed(1)} MiB > 10 MiB): ${abs}`); continue; }
    if (total + buf.length > MAX_TOTAL_IMAGE_BYTES) { notes.push(`pominięto (limit łączny 20 MiB): ${abs}`); continue; }
    total += buf.length;
    images.push({ path: abs, mimeType, data: buf.toString('base64') });
  }
  return { images, notes };
}

// ---- Secret redaction -------------------------------------------------------
// Canonical implementation lives in ~/.agents/scripts/redact.mjs (consolidated 2026-12-17).
import { collectSecretValues, secretValuesForConfig, redactSecrets } from './redact.mjs';
export { collectSecretValues, secretValuesForConfig, redactSecrets };

// ---- Provider limit classification -----------------------------------------
// Split so a handoff can say *why* a route stopped: a rate limit clears in
// seconds, an exhausted quota does not, and a context overflow needs a
// different task, not a different route.
export const RATE_LIMIT_PATTERNS = /\b(429|rate[\s_-]*limit(?:ed|ing)?|too many requests|throttl(?:ed|ing)|overloaded|capacity[\s_-]*limit|temporarily unavailable|service unavailable|503)\b/i;
// Stricter variant for prose. In stderr a bare mention of "rate limit" is a
// diagnostic; in an agent's answer it is usually just the subject of a sentence
// ("the rate limit config lives in line 42"), so it needs a failure word too.
// A false positive here aborts a healthy run and burns a handoff.
export const RATE_LIMIT_TEXT_PATTERNS = /\b(429|rate[\s_-]*limit(?:ed|ing)\b|rate[\s_-]*limit[\s_-]*(?:exceeded|reached|hit|error|surpassed)|too many requests|throttl(?:ed|ing)|overloaded|capacity[\s_-]*limit|temporarily unavailable|service unavailable|503)\b/i;
export const QUOTA_PATTERNS = /\b(quota[\s_-]*(?:exceeded|exhausted|reached|depleted|used[\s_-]*up)|insufficient[\s_-]*(?:quota|credits?|balance)|out of credits?|credit[\s_-]*balance|billing[\s_-]*(?:limit|hard[\s_-]*limit)|usage[\s_-]*limit[\s_-]*(?:reached|exceeded)|(?:monthly|daily|weekly|plan)[\s_-]*(?:limit|quota)|(?:exceeded|exhausted|reached|depleted)[\s_-]*(?:your|the|my)?[\s_-]*(?:monthly|daily|weekly|plan)?[\s_-]*(?:quota|credits?|allowance)|payment required|402)\b/i;
export const AUTH_EXPIRED_PATTERNS = /\b(not signed in|run [`'"]?perch login[`'"]?|session[\s_-]*expired|token[\s_-]*expired|authentication[\s_-]*(?:required|expired|failed)|invalid_grant|401\s+unauthorized)\b/i;
export const CONTEXT_PATTERNS = /\b(context[\s_-]*(?:length|window)[\s_-]*(?:exceeded|limit)|maximum context|too many tokens|token[\s_-]*limit[\s_-]*exceeded)\b/i;
export const MODEL_UNAVAILABLE_PATTERNS = /\b(model[\s_-]*not[\s_-]*found|unknown[\s_-]*model|no[\s_-]*provider[\s_-]*serves|is no longer available|weekend has ended)\b/i;
export const LIMIT_PATTERNS = new RegExp(
  [CONTEXT_PATTERNS.source, AUTH_EXPIRED_PATTERNS.source, QUOTA_PATTERNS.source, MODEL_UNAVAILABLE_PATTERNS.source, RATE_LIMIT_PATTERNS.source].join('|'),
  'i',
);

// Broad set used for stderr, HTTP bodies and error strings.
export const LIMIT_TEXT_PATTERNS = new RegExp(
  [CONTEXT_PATTERNS.source, AUTH_EXPIRED_PATTERNS.source, QUOTA_PATTERNS.source, MODEL_UNAVAILABLE_PATTERNS.source, RATE_LIMIT_TEXT_PATTERNS.source].join('|'),
  'i',
);

// 'context_length' | 'auth_expired' | 'quota' | 'model_unavailable' | 'rate_limit' | null — most specific first.
// opts.strict: judge prose (an agent's answer) rather than a diagnostic channel.
// In prose the phrase must *open* the message, after at most one short error
// label: a provider echo is the whole message ("429 Too Many Requests"), while
// "I fixed the quota exceeded handler in billing.js" is an agent describing work.
const STRICT_PREFIX_RE = /^(?:perch\s+error|error|api\s*error|http\s*error|http|status|response|provider\s*error|upstream\s*error|exception)\s*[:=-]?\s*/i;
const anchored = (re) => new RegExp('^(?:' + re.source + ')', re.flags.replace(/[gy]/g, ''));
const CONTEXT_ANCHORED = anchored(CONTEXT_PATTERNS);
const AUTH_ANCHORED = anchored(AUTH_EXPIRED_PATTERNS);
const QUOTA_ANCHORED = anchored(QUOTA_PATTERNS);
const MODEL_UNAVAILABLE_ANCHORED = anchored(MODEL_UNAVAILABLE_PATTERNS);
const RATE_TEXT_ANCHORED = anchored(RATE_LIMIT_TEXT_PATTERNS);

export function classifyLimit(text, opts = {}) {
  const t = String(text || '');
  if (!t) return null;
  if (!opts.strict) {
    if (CONTEXT_PATTERNS.test(t)) return 'context_length';
    if (AUTH_EXPIRED_PATTERNS.test(t)) return 'auth_expired';
    if (QUOTA_PATTERNS.test(t)) return 'quota';
    if (MODEL_UNAVAILABLE_PATTERNS.test(t)) return 'model_unavailable';
    if (RATE_LIMIT_PATTERNS.test(t)) return 'rate_limit';
    return null;
  }
  const body = t.trimStart().replace(STRICT_PREFIX_RE, '').trimStart();
  if (CONTEXT_ANCHORED.test(body)) return 'context_length';
  if (AUTH_ANCHORED.test(body)) return 'auth_expired';
  if (QUOTA_ANCHORED.test(body)) return 'quota';
  if (MODEL_UNAVAILABLE_ANCHORED.test(body)) return 'model_unavailable';
  if (RATE_TEXT_ANCHORED.test(body)) return 'rate_limit';
  return null;
}

export function probeTcpPort(urlStr, timeoutMs = 1000) {
  return new Promise((resolve) => {
    let u;
    try { u = new URL(urlStr); } catch { return resolve(false); }
    const port = Number(u.port) || (u.protocol === 'https:' ? 443 : 80);
    const sock = net.connect({ host: u.hostname, port });
    const done = (ok) => { sock.destroy(); resolve(ok); };
    sock.setTimeout(timeoutMs, () => done(false));
    sock.once('connect', () => done(true));
    sock.once('error', () => done(false));
  });
}
