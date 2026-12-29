// Contextual discounted Thompson Sampling bandit router (SOTA-4).
// Pure Node ESM, zero external dependencies.
import path from 'node:path';

const EXT_TO_FAMILY = {
  '.js': 'js_ts',
  '.mjs': 'js_ts',
  '.cjs': 'js_ts',
  '.jsx': 'js_ts',
  '.ts': 'js_ts',
  '.tsx': 'js_ts',
  '.py': 'python',
  '.pyi': 'python',
  '.rs': 'rust',
  '.go': 'go',
  '.gd': 'gdscript',
  '.cs': 'csharp',
};

export function inferTaskContext({ filePaths = [], kind = 'delegate' } = {}) {
  const counts = {};
  if (Array.isArray(filePaths)) {
    for (const fp of filePaths) {
      const ext = path.extname(String(fp || '')).toLowerCase();
      const fam = EXT_TO_FAMILY[ext];
      if (!fam) continue;
      counts[fam] = (counts[fam] || 0) + 1;
    }
  }

  let langFamily = 'other';
  let bestCount = 0;
  for (const [fam, count] of Object.entries(counts)) {
    if (count > bestCount) {
      bestCount = count;
      langFamily = fam;
    }
  }

  return { langFamily, kind: String(kind || 'delegate') };
}

function sampleNormal(rng) {
  let u1 = rng();
  while (u1 <= 1e-12) u1 = rng();
  const u2 = rng();
  return Math.sqrt(-2 * Math.log(u1)) * Math.cos(2 * Math.PI * u2);
}

// Marsaglia-Tsang Gamma(shape, 1) sampler using caller-supplied rng.
function sampleGamma(shape, rng) {
  if (shape <= 0) return 0;
  if (shape < 1) {
    let u = rng();
    while (u <= 1e-12) u = rng();
    return sampleGamma(shape + 1, rng) * Math.pow(u, 1 / shape);
  }
  const d = shape - 1 / 3;
  const c = 1 / Math.sqrt(9 * d);
  while (true) {
    let x;
    let v;
    do {
      x = sampleNormal(rng);
      v = 1 + c * x;
    } while (v <= 0);
    v = v * v * v;
    const u = rng();
    if (u < 1 - 0.0331 * x * x * x * x) return d * v;
    if (Math.log(Math.max(u, 1e-12)) < 0.5 * x * x + d * (1 - v + Math.log(v))) return d * v;
  }
}

function sampleBeta(alpha, beta, rng) {
  const x = sampleGamma(alpha, rng);
  const y = sampleGamma(beta, rng);
  const sum = x + y;
  if (sum <= 0) return alpha / (alpha + beta);
  return x / sum;
}

function entryRouteId(entry) {
  return String(entry?.routeId || entry?.route || entry?.id || entry?.model || '').trim();
}

function entryTimestamp(entry) {
  const raw = entry?.ts ?? entry?.timestamp ?? entry?.at ?? entry?.time;
  if (typeof raw === 'number' && Number.isFinite(raw)) return raw;
  if (typeof raw === 'string') {
    const parsed = Date.parse(raw);
    if (Number.isFinite(parsed)) return parsed;
  }
  return 0;
}

function computeReward(entry, routeId, costPenaltyByRoute) {
  if (entry?.status !== 'ok') return 0;
  const w1Passed = entry?.w1Passed;
  const durationMs = Math.max(0, Number(entry?.durationMs) || 0);
  const base = w1Passed === false
    ? 0.35
    : 0.75 + 0.25 * (1 / (1 + Math.min(180000, durationMs) / 60000));
  const penalty = Number(costPenaltyByRoute?.[routeId]) || 0;
  return Math.max(0.05, Math.min(1, base - penalty));
}

export function computeBanditScores({
  entries = [],
  langFamily = 'other',
  kind = 'delegate',
  gamma = 0.92,
  alpha0 = 1.5,
  beta0 = 1.0,
  costPenaltyByRoute = {},
  now = Date.now(),
  rng = Math.random,
} = {}) {
  const effGamma = Math.max(0.01, Math.min(1, Number(gamma) || 0.92));
  const effAlpha0 = Math.max(0.01, Number(alpha0) || 1.5);
  const effBeta0 = Math.max(0.01, Number(beta0) || 1.0);
  const effNow = Number.isFinite(now) ? now : Date.now();
  const targetLang = String(langFamily || 'other');
  const targetKind = String(kind || 'delegate');

  const ordered = Array.isArray(entries)
    ? entries
      .map((entry, idx) => ({ entry, idx, ts: entryTimestamp(entry) }))
      .filter((item) => item.ts <= effNow + 60000)
      .sort((a, b) => (a.ts !== b.ts ? a.ts - b.ts : a.idx - b.idx))
    : [];

  const stats = new Map();
  const ensure = (routeId) => {
    if (!stats.has(routeId)) {
      stats.set(routeId, { sG: 0, fG: 0, nG: 0, sC: 0, fC: 0, nC: 0 });
    }
    return stats.get(routeId);
  };

  for (const { entry } of ordered) {
    const routeId = entryRouteId(entry);
    if (!routeId) continue;

    const st = ensure(routeId);
    const reward = computeReward(entry, routeId, costPenaltyByRoute);
    st.sG = effGamma * st.sG + reward;
    st.fG = effGamma * st.fG + (1 - reward);
    st.nG += 1;

    const ctx = entry?.langFamily
      ? { langFamily: String(entry.langFamily), kind: String(entry.kind || 'delegate') }
      : inferTaskContext({ filePaths: entry?.filePaths || [], kind: entry?.kind || 'delegate' });

    if (ctx.langFamily === targetLang && ctx.kind === targetKind) {
      st.sC = effGamma * st.sC + reward;
      st.fC = effGamma * st.fC + (1 - reward);
      st.nC += 1;
    }
  }

  const out = {};
  for (const [routeId, st] of stats.entries()) {
    const alphaG = effAlpha0 + st.sG;
    const betaG = effBeta0 + st.fG;
    let alpha = alphaG;
    let beta = betaG;

    if (st.nC >= 3) {
      const alphaC = effAlpha0 + st.sC;
      const betaC = effBeta0 + st.fC;
      alpha = 0.6 * alphaC + 0.4 * alphaG;
      beta = 0.6 * betaC + 0.4 * betaG;
    }

    out[routeId] = {
      alpha,
      beta,
      samples: st.nG,
      contextSamples: st.nC,
      sampledScore: sampleBeta(alpha, beta, rng),
      meanScore: alpha / (alpha + beta),
    };
  }

  return out;
}
