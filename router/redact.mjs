// redact.mjs - standalone secret-redaction helper for the zero-token quality gate.
// Extracted verbatim from the Antigravity smart-hybrid-router config-loader.mjs on
// 2026-12-17 so the gate carries no dependency on AGY code. Same patterns, same behaviour.

const REDACT_PATTERNS = [
  [/-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----/g, '[REDACTED_PRIVATE_KEY]'],
  [/\b(Bearer|Basic)\s+[A-Za-z0-9._~+/=-]{8,}/gi, '$1 [REDACTED]'],
  [/\bsk-or-v1-[A-Za-z0-9]{8,}/g, '[REDACTED_KEY]'],
  [/\b(?:sk|rk|pk)-[A-Za-z0-9_-]{8,}/g, '[REDACTED_KEY]'],
  [/\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{16,}/g, '[REDACTED_KEY]'],
  [/\bAIza[0-9A-Za-z_-]{20,}/g, '[REDACTED_KEY]'],
  [/\bxox[baprs]-[A-Za-z0-9-]{10,}/g, '[REDACTED_KEY]'],
  [/\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}/g, '[REDACTED_JWT]'],
  [
    /((?:api[_-]?key|apikey|access[_-]?token|auth[_-]?token|client[_-]?secret|secret|password|passwd)\s*["']?\s*[:=]\s*["']?)([^\s"',;}]{6,})/gi,
    (m, label, value) => (/^[A-Z][A-Z0-9_]{2,}$/.test(value) ? m : label + '[REDACTED]'),
  ],
];

// Values of the named env vars, only when long enough that replacing them cannot
// mangle ordinary prose.
export function collectSecretValues(names = []) {
  const out = [];
  for (const name of names) {
    if (!name) continue;
    const v = process.env[name];
    if (typeof v === 'string' && v.length >= 8) out.push(v);
  }
  return out;
}

// Every credential the config can reach: route apiKeyEnv values, passEnvMap
// source vars (e.g. GEMINI_API_KEY handed to dirac as DIRAC_API_KEY), plus
// literal secret-looking extraEnv values.
export function secretValuesForConfig(cfg) {
  const names = new Set();
  const literals = [];
  for (const r of cfg?.cascade || []) if (r?.apiKeyEnv) names.add(r.apiKeyEnv);
  const engines = [cfg?.acp, ...Object.values(cfg?.acpEngines || {})];
  for (const engine of engines) {
    for (const src of Object.values(engine?.passEnvMap || {})) if (typeof src === 'string' && src) names.add(src);
    for (const [k, v] of Object.entries(engine?.extraEnv || {})) {
      if (/KEY|TOKEN|SECRET|PASSWORD|CREDENTIAL/i.test(k) && typeof v === 'string' && v.length >= 8) literals.push(v);
    }
  }
  return [...collectSecretValues([...names]), ...literals];
}

export function redactSecrets(text, secretValues = []) {
  let out = String(text ?? '');
  if (!out) return out;
  for (const v of secretValues) {
    if (typeof v !== 'string' || v.length < 8) continue;
    if (out.includes(v)) out = out.split(v).join('[REDACTED]');
  }
  for (const [re, rep] of REDACT_PATTERNS) out = out.replace(re, rep);
  return out;
}
