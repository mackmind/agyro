// 3-state Circuit Breaker (CLOSED -> OPEN -> HALF_OPEN) for agyro v3.0.
// Tracks both individual routes and shared provider pools so a single quota/429
// failure (e.g. opencode-hy4-flash-free) immediately shields the whole pool.
// Zero external dependencies, atomic persistence.
import fs from 'node:fs';
import path from 'node:path';

export const CB_STATES = Object.freeze({
  CLOSED: 'CLOSED',
  OPEN: 'OPEN',
  HALF_OPEN: 'HALF_OPEN',
});

const POOL_DEFAULTS = {
  failureThreshold: 3,
  openMs: 60_000,
  quotaOpenMs: 30 * 60_000,
  modelUnavailableOpenMs: 30 * 60_000,
  maxOpenMs: 60 * 60_000,
};

export function poolIdForRoute(route) {
  if (!route) return 'pool:unknown';
  if (route.poolId) return String(route.poolId);
  const id = String(route.id || '').toLowerCase();
  const engine = String(route.engine || (route.type === 'acp' ? 'commandcode' : 'rest')).toLowerCase();
  const model = String(route.model || '').toLowerCase();
  const tags = (route.tags || []).map((t) => String(t).toLowerCase());
  const isFree = tags.includes('free') || id.includes('-free') || model.includes(':free') || model.endsWith('-free');

  if (engine === 'opencode' && isFree) return 'pool:opencode-free';
  if ((id.includes('openrouter') || model.includes('openrouter') || route.apiKeyEnv === 'OPENROUTER_API_KEY') && isFree) {
    return 'pool:openrouter-free';
  }
  if (engine === 'dirac') return 'pool:dirac-gemini';
  if (engine === 'freebuff') return 'pool:freebuff';
  if (engine === 'perch') return 'pool:perch';
  if (engine === 'vibe') return 'pool:vibe';
  if (route.apiKeyEnv === 'DEEPSEEK_API_KEY' || (engine === 'commandcode' && id.includes('deepseek'))) {
    return 'pool:deepseek-direct';
  }
  if (route.apiKeyEnv === 'META_API_KEY' || (engine === 'commandcode' && (id.includes('muse') || id.includes('ember')))) {
    return 'pool:meta-api';
  }
  if (route.apiKeyEnv === 'SILICONFLOW_API_KEY' || id.startsWith('rest-siliconflow-')) {
    return 'pool:siliconflow';
  }
  return `pool:${engine}`;
}

export function createCircuitBreakerStore({ filePath = null, cooldownsFallbackPath = null } = {}) {
  const entries = new Map(); // key -> { state, failures, openUntilMs, reason, kind, probeInFlight, openCount, updatedAt }
  let activePath = filePath;

  function load(targetPath = activePath) {
    activePath = targetPath;
    entries.clear();
    if (!targetPath) return;
    let parsed = null;
    if (fs.existsSync(targetPath)) {
      try {
        parsed = JSON.parse(fs.readFileSync(targetPath, 'utf8'));
      } catch { parsed = null; }
    } else if (cooldownsFallbackPath && fs.existsSync(cooldownsFallbackPath)) {
      // Backward-compatible migration from legacy cooldowns.json
      try {
        const legacy = JSON.parse(fs.readFileSync(cooldownsFallbackPath, 'utf8'));
        parsed = {};
        for (const [id, c] of Object.entries(legacy || {})) {
          if (!c || typeof c !== 'object') continue;
          parsed[`route:${id}`] = {
            state: CB_STATES.OPEN,
            failures: 1,
            openUntilMs: c.untilMs ?? null,
            reason: c.reason || c.kind || 'migrated cooldown',
            kind: c.kind || 'rate_limit',
            probeInFlight: false,
            openCount: 1,
            updatedAt: c.updatedAt || new Date().toISOString(),
          };
        }
      } catch { parsed = null; }
    }
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return;
    const now = Date.now();
    for (const [k, v] of Object.entries(parsed)) {
      if (!v || typeof v !== 'object') continue;
      if (v.state === CB_STATES.OPEN && v.openUntilMs && now > v.openUntilMs) {
        entries.set(k, { ...v, state: CB_STATES.HALF_OPEN, probeInFlight: false });
      } else {
        entries.set(k, { ...v, probeInFlight: false });
      }
    }
  }

  function persist() {
    if (!activePath) return;
    try {
      const out = {};
      for (const [k, v] of entries) {
        if (v.state === CB_STATES.CLOSED && !v.failures) continue;
        out[k] = { ...v, probeInFlight: false };
      }
      fs.mkdirSync(path.dirname(activePath), { recursive: true });
      const tmp = `${activePath}.tmp`;
      fs.writeFileSync(tmp, JSON.stringify(out, null, 2) + '\n', 'utf8');
      fs.renameSync(tmp, activePath);
    } catch { /* non-fatal */ }
  }

  function getEntry(key, now = Date.now()) {
    const e = entries.get(key);
    if (!e) return { state: CB_STATES.CLOSED, failures: 0, openUntilMs: null, probeInFlight: false, openCount: 0 };
    if (e.state === CB_STATES.OPEN && e.kind !== 'auth_expired' && e.openUntilMs && now >= e.openUntilMs) {
      e.state = CB_STATES.HALF_OPEN;
      e.probeInFlight = false;
      entries.set(key, e);
    }
    return { ...e };
  }

  function canExecute(routeOrId, { poolId = null, now = Date.now() } = {}) {
    const routeKey = `route:${typeof routeOrId === 'string' ? routeOrId : routeOrId?.id}`;
    const effPool = poolId || (typeof routeOrId === 'object' ? poolIdForRoute(routeOrId) : null);
    const poolKey = effPool ? `pool:${effPool.replace(/^pool:/, '')}` : null;

    const r = getEntry(routeKey, now);
    if (r.state === CB_STATES.OPEN) return { allowed: false, scope: 'route', state: r.state, kind: r.kind, openUntilMs: r.openUntilMs, reason: r.reason };
    if (r.state === CB_STATES.HALF_OPEN && r.probeInFlight) return { allowed: false, scope: 'route', state: r.state, reason: 'probe already in flight' };

    if (poolKey) {
      const p = getEntry(poolKey, now);
      if (p.state === CB_STATES.OPEN) return { allowed: false, scope: 'pool', poolId: effPool, state: p.state, kind: p.kind, openUntilMs: p.openUntilMs, reason: p.reason };
      if (p.state === CB_STATES.HALF_OPEN && p.probeInFlight) return { allowed: false, scope: 'pool', poolId: effPool, state: p.state, reason: 'pool probe already in flight' };
    }
    return { allowed: true, state: r.state === CB_STATES.HALF_OPEN ? CB_STATES.HALF_OPEN : CB_STATES.CLOSED };
  }

  function acquireProbe(routeOrId, { poolId = null, now = Date.now() } = {}) {
    const routeKey = `route:${typeof routeOrId === 'string' ? routeOrId : routeOrId?.id}`;
    const effPool = poolId || (typeof routeOrId === 'object' ? poolIdForRoute(routeOrId) : null);
    const poolKey = effPool ? `pool:${effPool.replace(/^pool:/, '')}` : null;
    const check = canExecute(routeOrId, { poolId: effPool, now });
    if (!check.allowed) return false;
    const r = entries.get(routeKey);
    if (r && r.state === CB_STATES.HALF_OPEN) { r.probeInFlight = true; entries.set(routeKey, r); }
    if (poolKey) {
      const p = entries.get(poolKey);
      if (p && p.state === CB_STATES.HALF_OPEN) { p.probeInFlight = true; entries.set(poolKey, p); }
    }
    return true;
  }

  function releaseProbe(routeOrId, { poolId = null } = {}) {
    const routeKey = `route:${typeof routeOrId === 'string' ? routeOrId : routeOrId?.id}`;
    const effPool = poolId || (typeof routeOrId === 'object' ? poolIdForRoute(routeOrId) : null);
    const poolKey = effPool ? `pool:${effPool.replace(/^pool:/, '')}` : null;
    const r = entries.get(routeKey);
    if (r && r.probeInFlight) { r.probeInFlight = false; entries.set(routeKey, r); }
    if (poolKey) {
      const p = entries.get(poolKey);
      if (p && p.probeInFlight) { p.probeInFlight = false; entries.set(poolKey, p); }
    }
  }

  function openKey(key, kind, reason, baseOpenMs, now) {
    const prev = entries.get(key) || { failures: 0, openCount: 0 };
    const openCount = (prev.openCount || 0) + 1;
    const backoff = Math.min(POOL_DEFAULTS.maxOpenMs, baseOpenMs * Math.pow(1.5, Math.min(openCount - 1, 4)));
    entries.set(key, {
      state: CB_STATES.OPEN,
      failures: (prev.failures || 0) + 1,
      openUntilMs: kind === 'auth_expired' ? null : now + Math.round(backoff),
      kind,
      reason: reason || kind,
      probeInFlight: false,
      openCount,
      updatedAt: new Date(now).toISOString(),
    });
  }

  function recordSuccess(routeOrId, { poolId = null, now = Date.now() } = {}) {
    const routeKey = `route:${typeof routeOrId === 'string' ? routeOrId : routeOrId?.id}`;
    const effPool = poolId || (typeof routeOrId === 'object' ? poolIdForRoute(routeOrId) : null);
    const poolKey = effPool ? `pool:${effPool.replace(/^pool:/, '')}` : null;
    let mutated = false;
    for (const k of [routeKey, poolKey].filter(Boolean)) {
      if (entries.has(k)) {
        entries.delete(k);
        mutated = true;
      }
    }
    if (mutated) persist();
    return { now };
  }

  function recordFailure(routeOrId, { poolId = null, kind = 'error', retryAfterMs = null, reason = '', now = Date.now() } = {}) {
    const routeKey = `route:${typeof routeOrId === 'string' ? routeOrId : routeOrId?.id}`;
    const effPool = poolId || (typeof routeOrId === 'object' ? poolIdForRoute(routeOrId) : null);
    const poolKey = effPool ? `pool:${effPool.replace(/^pool:/, '')}` : null;
    const prev = entries.get(routeKey) || { state: CB_STATES.CLOSED, failures: 0, openCount: 0 };
    const openDuration = retryAfterMs > 0
      ? retryAfterMs
      : (kind === 'quota' ? POOL_DEFAULTS.quotaOpenMs
        : kind === 'model_unavailable' ? POOL_DEFAULTS.modelUnavailableOpenMs
          : POOL_DEFAULTS.openMs);

    const immediateOpen = kind === 'quota' || kind === 'auth_expired' || kind === 'model_unavailable' || kind === 'rate_limit';
    if (immediateOpen || prev.state === CB_STATES.HALF_OPEN || prev.failures + 1 >= POOL_DEFAULTS.failureThreshold) {
      openKey(routeKey, kind, reason, openDuration, now);
    } else {
      entries.set(routeKey, {
        ...prev,
        state: CB_STATES.CLOSED,
        failures: (prev.failures || 0) + 1,
        probeInFlight: false,
        kind,
        reason: reason || kind,
        updatedAt: new Date(now).toISOString(),
      });
    }

    // Shared pool tripping: quota/429 on shared free pools immediately opens the pool CB.
    const isSharedPool = effPool && (effPool === 'pool:opencode-free' || effPool === 'pool:openrouter-free');
    if (poolKey && isSharedPool && (kind === 'quota' || kind === 'rate_limit')) {
      openKey(poolKey, kind, `shared pool ${effPool}: ${reason || kind}`, openDuration, now);
    }
    persist();
  }

  function snapshot(now = Date.now()) {
    const routes = {};
    const pools = {};
    for (const k of [...entries.keys()]) {
      const e = getEntry(k, now);
      if (e.state === CB_STATES.CLOSED && !e.failures) continue;
      if (k.startsWith('pool:')) pools[k.slice(5)] = e;
      else if (k.startsWith('route:')) routes[k.slice(6)] = e;
    }
    return { routes, pools };
  }

  function clear(key = null) {
    if (!key) {
      entries.clear();
      persist();
      return;
    }
    entries.delete(key);
    entries.delete(`route:${key}`);
    entries.delete(`pool:${key}`);
    persist();
  }

  if (filePath) load(filePath);
  return { load, persist, getEntry, canExecute, acquireProbe, releaseProbe, recordSuccess, recordFailure, snapshot, clear };
}
