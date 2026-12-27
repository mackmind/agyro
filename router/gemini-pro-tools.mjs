// Official Gemini Pro tools for agyro v2.4 — pure Node ESM, zero external deps.
// Strictly official APIs / unmodified official CLI:
//   - Gemini Batch API (50% discount) via :batchGenerateContent
//   - Gemini Context Cache API via cachedContents
//   - Official `gemini` CLI in read-only mode
//   - Colab Pro CCU accounting only (never launches/scrapes Colab)
// Zero OAuth extraction, zero ANTIGRAVITY_* / GOOGLE_APPLICATION_CREDENTIALS
// leakage, graceful degradation when optional keys/CLIs are absent.
import { spawn as nodeSpawn, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { buildSanitizedEnv } from './config-loader.mjs';
import { recordUsageEvent, estimateTokens } from './usage-tracker.mjs';
import { checkGuardrailAllow, getPlanLimits } from './plan-guardrails.mjs';

const DEFAULT_BASE_URL = 'https://generativelanguage.googleapis.com';
const API_KEY_FALLBACK_HINT = 'Set GEMINI_API_KEY or use free/coder tier routes via delegate_smart_task.';
const ROUTER_FALLBACK_HINT = 'Use free/coder tier routes via delegate_smart_task.';
const GEMINI_CLI_FALLBACK_HINT = 'Install official Gemini CLI (gemini on PATH) or use free/coder tier routes via delegate_smart_task.';
const COLAB_GUIDANCE = 'Use official colab-mcp open_colab_browser_connection for interactive GPU notebooks.';

export const COLAB_CCU_PER_HOUR = {
  T4: 1.96,
  L4: 4.82,
  A100: 11.77,
  V100: 5.36,
  CPU: 0.08,
};

function trimBase(baseUrl) {
  return String(baseUrl || DEFAULT_BASE_URL).replace(/\/+$/, '');
}

function num(v, fallback = 0) {
  const n = Number(v);
  return Number.isFinite(n) ? n : fallback;
}

function modelPricing(cfg, model) {
  const pricing = cfg?.budgets?.gemini?.pricingPer1M || {};
  return pricing[model] || pricing._default || { input: 0, output: 0, cached: 0 };
}

function computeCostUsd(cfg, model, { inputTokens = 0, outputTokens = 0, cachedTokens = 0, reasoningTokens = 0 } = {}) {
  const price = modelPricing(cfg, model);
  const inTok = Math.max(0, num(inputTokens));
  const rawCached = Math.max(0, num(cachedTokens));
  const cachedTok = inTok > 0 ? Math.min(rawCached, inTok) : rawCached;
  const nonCachedIn = Math.max(0, inTok - cachedTok);
  const outTok = Math.max(0, num(outputTokens));
  const reasoningTok = Math.max(0, num(reasoningTokens));
  return (
    nonCachedIn * num(price.input)
    + cachedTok * num(price.cached)
    + (outTok + reasoningTok) * num(price.output)
  ) / 1_000_000;
}

function estimateBatchTokens(requests) {
  let inputTokens = 0;
  let outputTokens = 0;
  for (const req of Array.isArray(requests) ? requests : []) {
    let inTok;
    const explicitIn = Number(req?.inputTokens);
    if (Number.isFinite(explicitIn) && explicitIn > 0) {
      inTok = explicitIn;
    } else {
      const text = typeof req === 'string' ? req : JSON.stringify(req ?? '');
      inTok = estimateTokens(text);
    }
    let outTok;
    const explicitOut = Number(req?.outputTokens);
    const maxOut = Number(req?.maxOutputTokens);
    if (req && typeof req === 'object' && req.outputTokens !== undefined && Number.isFinite(explicitOut) && explicitOut >= 0) {
      outTok = explicitOut;
    } else if (Number.isFinite(maxOut) && maxOut > 0) {
      outTok = maxOut;
    } else {
      outTok = inTok; // worst-case: output as large as input
    }
    inputTokens += inTok;
    outputTokens += outTok;
  }
  return { inputTokens, outputTokens };
}

function refusalFromGuardrail(check, { includeFallback = ROUTER_FALLBACK_HINT, extra = {} } = {}) {
  return {
    ok: false,
    blocked: check.status === 'blocked',
    disabled: check.status === 'disabled',
    status: check.status,
    reason: check.reason,
    guardrail: check,
    fallbackHint: includeFallback,
    ...extra,
  };
}

async function readResponseBody(res) {
  let text = '';
  try { text = await res.text(); } catch { text = ''; }
  let data = null;
  try { data = text ? JSON.parse(text) : null; } catch { data = null; }
  return { text, data };
}

function errorMessageFrom(res, data, text) {
  return data?.error?.message
    || data?.message
    || (text || '').trim().slice(0, 500)
    || `HTTP ${res.status}`;
}

// ---- Gemini Batch API -------------------------------------------------------

export async function submitGeminiBatch({
  cfg,
  model = 'gemini-4-helium',
  requests = [],
  ledgerPath,
  fetchImpl = fetch,
  baseUrl = DEFAULT_BASE_URL,
} = {}) {
  const apiKey = process.env.GEMINI_API_KEY;
  if (!apiKey) return { ok: false, unavailable: true, fallbackHint: API_KEY_FALLBACK_HINT };

  const limits = getPlanLimits(cfg);
  if (limits.geminiBatch?.enabled === false) {
    return { ok: false, unavailable: true, disabled: true, reason: 'geminiBatch disabled by planLimits', fallbackHint: API_KEY_FALLBACK_HINT };
  }

  const discountFactor = num(limits.geminiBatch?.discountFactor, 0.5);
  const reqList = Array.isArray(requests) ? requests : [];
  const est = estimateBatchTokens(reqList);
  const baseCost = computeCostUsd(cfg, model, { inputTokens: est.inputTokens, outputTokens: est.outputTokens });
  const estimatedCostUsd = baseCost * discountFactor;

  const check = checkGuardrailAllow('googleCredits', cfg, { ledgerPath, estimatedCostUsd });
  if (!check.allowed) {
    return refusalFromGuardrail(check, { extra: { estimatedCostUsd } });
  }

  let res;
  let text;
  try {
    res = await fetchImpl(`${trimBase(baseUrl)}/v1beta/models/${model}:batchGenerateContent`, {
      method: 'POST',
      headers: { 'x-goog-api-key': apiKey, 'Content-Type': 'application/json' },
      body: JSON.stringify({ requests: reqList }),
      signal: AbortSignal.timeout(120000),
    });
    text = await res.text();
  } catch (e) {
    return { ok: false, error: e?.message || 'fetch failed' };
  }
  let data = null;
  try { data = text ? JSON.parse(text) : null; } catch { data = null; }
  if (!res.ok) {
    return { ok: false, status: res.status, error: errorMessageFrom(res, data, text), data };
  }

  const usage = data?.response?.usageMetadata || data?.usageMetadata || data?.usage || null;
  const actualIn = Number(usage?.promptTokenCount ?? usage?.inputTokens);
  const actualOut = Number(usage?.candidatesTokenCount ?? usage?.outputTokens);
  const cachedTokens = Math.max(0, num(usage?.cachedContentTokenCount ?? usage?.cachedTokens));
  const inputTokens = Number.isFinite(actualIn) && actualIn >= 0 ? actualIn : est.inputTokens;
  const outputTokens = Number.isFinite(actualOut) && actualOut >= 0 ? actualOut : est.outputTokens;
  const finalBase = usage
    ? computeCostUsd(cfg, model, { inputTokens, outputTokens, cachedTokens })
    : baseCost;
  const costUsd = finalBase * discountFactor;

  let entry = null;
  try {
    entry = recordUsageEvent({
      kind: 'gemini_batch',
      routeId: 'gemini-batch',
      engine: 'gemini-batch',
      model,
      status: 'ok',
      inputTokens,
      outputTokens,
      cachedTokens,
      costUsd,
      tokensEstimated: !usage,
      savedAgyTurn: true,
    }, { ledgerPath, skipCooldown: true });
  } catch { /* non-fatal */ }

  return {
    ok: true,
    name: data?.name || data?.response?.name || null,
    model,
    inputTokens,
    outputTokens,
    costUsd,
    discountFactor,
    guardrail: check,
    entry,
    data,
  };
}

export async function getGeminiBatchStatus({ name, fetchImpl = fetch, baseUrl = DEFAULT_BASE_URL } = {}) {
  const apiKey = process.env.GEMINI_API_KEY;
  if (!apiKey) return { ok: false, unavailable: true, fallbackHint: API_KEY_FALLBACK_HINT };
  if (!name) return { ok: false, error: 'name is required (e.g. "batches/123")' };
  const pathName = String(name).replace(/^\/+/, '');
  try {
    const res = await fetchImpl(`${trimBase(baseUrl)}/v1beta/${pathName}`, {
      method: 'GET',
      headers: { 'x-goog-api-key': apiKey },
      signal: AbortSignal.timeout(60000),
    });
    const { text, data } = await readResponseBody(res);
    if (!res.ok) {
      return { ok: false, status: res.status, error: errorMessageFrom(res, data, text), data };
    }
    return { ok: true, status: res.status, data };
  } catch (e) {
    return { ok: false, error: e?.message || 'fetch failed' };
  }
}

// ---- Gemini Context Cache API ----------------------------------------------

export async function createGeminiCache({
  cfg,
  model = 'gemini-4-helium',
  contents,
  systemInstruction,
  ttlSeconds,
  displayName,
  ledgerPath,
  fetchImpl = fetch,
  baseUrl = DEFAULT_BASE_URL,
} = {}) {
  const apiKey = process.env.GEMINI_API_KEY;
  if (!apiKey) return { ok: false, unavailable: true, fallbackHint: API_KEY_FALLBACK_HINT };

  const limits = getPlanLimits(cfg);
  if (limits.geminiCache?.enabled === false) {
    return { ok: false, unavailable: true, disabled: true, reason: 'geminiCache disabled by planLimits', fallbackHint: ROUTER_FALLBACK_HINT };
  }

  const check = checkGuardrailAllow('googleCredits', cfg, { ledgerPath });
  if (!check.allowed) return refusalFromGuardrail(check);

  const maxTtl = Math.max(60, num(limits.geminiCache?.maxTtlSeconds, 7200));
  const defaultTtl = Math.min(maxTtl, Math.max(60, num(limits.geminiCache?.defaultTtlSeconds, 1800)));
  const requested = Number(ttlSeconds);
  const ttl = Number.isFinite(requested) && requested > 0
    ? Math.min(maxTtl, Math.max(60, Math.floor(requested)))
    : defaultTtl;

  const cleanModel = String(model || 'gemini-4-helium').replace(/^models\//, '');
  const body = { model: `models/${cleanModel}`, contents, ttl: `${ttl}s` };
  if (systemInstruction !== undefined && systemInstruction !== null) body.systemInstruction = systemInstruction;
  if (displayName) body.displayName = String(displayName);

  let res;
  let text;
  try {
    res = await fetchImpl(`${trimBase(baseUrl)}/v1beta/cachedContents`, {
      method: 'POST',
      headers: { 'x-goog-api-key': apiKey, 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(60000),
    });
    text = await res.text();
  } catch (e) {
    return { ok: false, error: e?.message || 'fetch failed' };
  }
  let data = null;
  try { data = text ? JSON.parse(text) : null; } catch { data = null; }
  if (!res.ok) {
    return { ok: false, status: res.status, error: errorMessageFrom(res, data, text), data };
  }
  return {
    ok: true,
    name: data?.name || null,
    model,
    ttlSeconds: ttl,
    guardrail: check,
    data,
  };
}

export async function generateWithGeminiCache({
  cfg,
  model = 'gemini-4-helium',
  cachedContent,
  prompt,
  ledgerPath,
  fetchImpl = fetch,
  baseUrl = DEFAULT_BASE_URL,
} = {}) {
  const apiKey = process.env.GEMINI_API_KEY;
  if (!apiKey) return { ok: false, unavailable: true, fallbackHint: API_KEY_FALLBACK_HINT };

  const limits = getPlanLimits(cfg);
  if (limits.geminiCache?.enabled === false) {
    return { ok: false, unavailable: true, disabled: true, reason: 'geminiCache disabled by planLimits', fallbackHint: ROUTER_FALLBACK_HINT };
  }

  const check = checkGuardrailAllow('googleCredits', cfg, { ledgerPath });
  if (!check.allowed) return refusalFromGuardrail(check);

  const body = {
    contents: [{ role: 'user', parts: [{ text: String(prompt ?? '') }] }],
  };
  if (cachedContent) body.cachedContent = String(cachedContent);

  let res;
  let text;
  try {
    res = await fetchImpl(`${trimBase(baseUrl)}/v1beta/models/${model}:generateContent`, {
      method: 'POST',
      headers: { 'x-goog-api-key': apiKey, 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(120000),
    });
    text = await res.text();
  } catch (e) {
    return { ok: false, error: e?.message || 'fetch failed' };
  }
  let data = null;
  try { data = text ? JSON.parse(text) : null; } catch { data = null; }
  if (!res.ok) {
    return { ok: false, status: res.status, error: errorMessageFrom(res, data, text), data };
  }

  const candidateParts = data?.candidates?.[0]?.content?.parts;
  const outputText = Array.isArray(candidateParts)
    ? candidateParts.map((p) => p?.text || '').join('')
    : '';
  const usage = data?.usageMetadata || {};
  const inputTokens = num(usage.promptTokenCount, estimateTokens(prompt));
  const cachedTokens = Math.min(num(usage.cachedContentTokenCount, 0), inputTokens || 0);
  const outputTokens = num(usage.candidatesTokenCount, estimateTokens(outputText));
  const costUsd = computeCostUsd(cfg, model, { inputTokens, outputTokens, cachedTokens });

  let entry = null;
  try {
    entry = recordUsageEvent({
      kind: 'gemini_cache',
      routeId: 'gemini-cache',
      engine: 'gemini-cache',
      model,
      status: 'ok',
      inputTokens,
      outputTokens,
      cachedTokens,
      costUsd,
      tokensEstimated: !data?.usageMetadata,
      savedAgyTurn: true,
    }, { ledgerPath, skipCooldown: true });
  } catch { /* non-fatal */ }

  return {
    ok: true,
    text: outputText,
    cachedTokens,
    inputTokens,
    outputTokens,
    costUsd,
    usage,
    guardrail: check,
    entry,
    data,
  };
}

export async function deleteGeminiCache({ name, fetchImpl = fetch, baseUrl = DEFAULT_BASE_URL } = {}) {
  const apiKey = process.env.GEMINI_API_KEY;
  if (!apiKey) return { ok: false, unavailable: true, fallbackHint: API_KEY_FALLBACK_HINT };
  if (!name) return { ok: false, error: 'name is required (e.g. "cachedContents/abc")' };
  const pathName = String(name).replace(/^\/+/, '');
  try {
    const res = await fetchImpl(`${trimBase(baseUrl)}/v1beta/${pathName}`, {
      method: 'DELETE',
      headers: { 'x-goog-api-key': apiKey },
      signal: AbortSignal.timeout(60000),
    });
    const { text, data } = await readResponseBody(res);
    if (!res.ok) {
      return { ok: false, status: res.status, error: errorMessageFrom(res, data, text), data };
    }
    return { ok: true, status: res.status, deleted: true, data };
  } catch (e) {
    return { ok: false, error: e?.message || 'fetch failed' };
  }
}

// ---- Official Gemini CLI (read-only) ---------------------------------------

function parseCliJson(raw) {
  const trimmed = String(raw || '').trim();
  if (!trimmed) return { text: '', stats: null };
  let parsed;
  try {
    parsed = JSON.parse(trimmed);
  } catch {
    // Tolerate log noise before a JSON payload: look for the last JSON object line.
    const lines = trimmed.split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
    for (let i = lines.length - 1; i >= 0; i--) {
      if (!lines[i].startsWith('{') && !lines[i].startsWith('[')) continue;
      try { parsed = JSON.parse(lines[i]); break; } catch { /* try earlier line */ }
    }
    if (parsed === undefined) return { text: trimmed, stats: null };
  }
  if (Array.isArray(parsed)) {
    const parts = parsed
      .map((item) => (typeof item === 'string' ? item : (item?.response ?? item?.text ?? item?.content ?? '')))
      .filter(Boolean);
    return { text: parts.join('\n'), stats: parsed.stats || null };
  }
  if (parsed && typeof parsed === 'object') {
    let text = '';
    if (typeof parsed.response === 'string') text = parsed.response;
    else if (typeof parsed.text === 'string') text = parsed.text;
    else if (typeof parsed.output === 'string') text = parsed.output;
    else if (typeof parsed.content === 'string') text = parsed.content;
    else if (Array.isArray(parsed.candidates)) {
      text = (parsed.candidates[0]?.content?.parts || []).map((p) => p?.text || '').join('');
    }
    return {
      text,
      stats: parsed.stats || parsed.usage || parsed.usageMetadata || null,
    };
  }
  return { text: String(parsed), stats: null };
}

function resolveGeminiScriptOnWindows(bin) {
  if (process.platform !== 'win32') return null;
  let cmdPath = bin;
  if (!/\.(?:cmd|bat|exe)$/i.test(bin) && !/[\\/]/.test(bin)) {
    try {
      const probe = spawnSync('where.exe', [bin], { windowsHide: true, encoding: 'utf8', timeout: 3000 });
      if (probe.status === 0 && probe.stdout) {
        const lines = probe.stdout.split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
        cmdPath = lines.find((l) => /\.cmd$/i.test(l)) || lines.find((l) => /\.exe$/i.test(l)) || lines[0] || bin;
      }
    } catch { /* ignore */ }
  }
  if (!/\.(?:cmd|bat)$/i.test(cmdPath) || !fs.existsSync(cmdPath)) {
    return /\.exe$/i.test(cmdPath) && fs.existsSync(cmdPath) ? { cmd: cmdPath, prefixArgs: [] } : null;
  }
  try {
    const txt = fs.readFileSync(cmdPath, 'utf8');
    const dir = path.dirname(cmdPath);
    const m = txt.match(/"%dp0%\\([^"]+\.(?:m?js|cjs))"/i) || txt.match(/"%~dp0\\([^"]+\.(?:m?js|cjs))"/i);
    if (m) {
      const target = path.resolve(dir, m[1]);
      if (fs.existsSync(target)) return { cmd: process.execPath, prefixArgs: [target] };
    }
  } catch { /* ignore */ }
  return null;
}

export function runGeminiCliReadonly({
  cfg,
  prompt,
  cwd,
  timeoutMs = 120000,
  ledgerPath,
  spawnImpl = null,
} = {}) {
  const check = checkGuardrailAllow('geminiCli', cfg, { ledgerPath });
  if (!check.allowed) return refusalFromGuardrail(check);

  const env = buildSanitizedEnv(cfg?.acp || {});
  // Hard ToS fuse: never forward Antigravity/ADC credentials to the CLI, even
  // when cfg.acp did not list strip prefixes.
  for (const key of Object.keys(env)) {
    const up = key.toUpperCase();
    if (up.startsWith('ANTIGRAVITY_') || up === 'GOOGLE_APPLICATION_CREDENTIALS') delete env[key];
  }

  const limits = getPlanLimits(cfg);
  const bin = limits.geminiCli?.bin || 'gemini';
  const promptStr = String(prompt ?? '');
  const useStdin = !spawnImpl && (promptStr.length > 4000 || /[\r\n]/.test(promptStr));
  const args = useStdin
    ? ['-p', '', '--output-format', 'json']
    : ['-p', promptStr, '--output-format', 'json'];
  const spawnFn = spawnImpl || nodeSpawn;
  const startedAt = Date.now();

  return new Promise((resolve) => {
    let child;
    try {
      const direct = !spawnImpl ? resolveGeminiScriptOnWindows(bin) : null;
      let spawnCmd = bin;
      let spawnArgs = args;
      if (direct) {
        spawnCmd = direct.cmd;
        spawnArgs = [...direct.prefixArgs, ...args];
      } else {
        const useWinCmd = process.platform === 'win32' && !spawnImpl && (/\.(?:cmd|bat)$/i.test(bin) || (!/[\\/]/.test(bin) && !/\.exe$/i.test(bin)));
        if (useWinCmd) {
          spawnCmd = process.env.COMSPEC || 'cmd.exe';
          spawnArgs = ['/d', '/s', '/c', bin, ...args];
        }
      }
      child = spawnFn(spawnCmd, spawnArgs, {
        cwd: cwd || process.cwd(),
        env,
        windowsHide: true,
        stdio: [useStdin ? 'pipe' : 'ignore', 'pipe', 'pipe'],
      });
      if (useStdin && child?.stdin?.end) {
        try { child.stdin.end(promptStr, 'utf8'); } catch { /* ignore */ }
      }
    } catch (e) {
      const code = e?.code || '';
      if (code === 'ENOENT') {
        resolve({ ok: false, unavailable: true, error: String(e?.message || 'gemini not found'), fallbackHint: GEMINI_CLI_FALLBACK_HINT });
      } else {
        resolve({ ok: false, error: String(e?.message || 'failed to spawn gemini') });
      }
      return;
    }

    let stdout = '';
    let stderr = '';
    let settled = false;
    let timer = null;

    const finish = (payload) => {
      if (settled) return;
      settled = true;
      if (timer) clearTimeout(timer);
      resolve(payload);
    };

    if (child?.stdout?.on) child.stdout.on('data', (d) => { stdout += String(d); });
    if (child?.stderr?.on) child.stderr.on('data', (d) => { stderr += String(d); });

    if (child?.on) {
      child.on('error', (err) => {
        const code = err?.code || '';
        const msg = String(err?.message || 'gemini CLI error');
        if (code === 'ENOENT' || /not found|no such file/i.test(msg)) {
          finish({ ok: false, unavailable: true, error: msg, fallbackHint: GEMINI_CLI_FALLBACK_HINT });
        } else {
          finish({ ok: false, error: msg });
        }
      });
      child.on('close', (code) => {
        const durationMs = Date.now() - startedAt;
        if (code !== 0 && code !== null && code !== undefined) {
          finish({
            ok: false,
            status: code,
            error: (stderr || stdout || `gemini exited with code ${code}`).trim().slice(0, 2000),
            raw: stdout,
            stderr,
            durationMs,
          });
          return;
        }
        const parsed = parseCliJson(stdout);
        try {
          recordUsageEvent({
            kind: 'gemini_cli',
            routeId: 'gemini-cli',
            engine: 'gemini-cli',
            model: 'gemini-cli',
            status: 'ok',
            durationMs,
            inputTokens: estimateTokens(prompt),
            outputTokens: estimateTokens(parsed.text),
            tokensEstimated: true,
            savedAgyTurn: true,
          }, { ledgerPath, skipCooldown: true });
        } catch { /* non-fatal */ }
        finish({
          ok: true,
          text: parsed.text,
          stats: parsed.stats,
          raw: stdout,
          stderr,
          durationMs,
        });
      });
    } else {
      finish({ ok: false, error: 'spawn did not return a child process' });
      return;
    }

    if (timeoutMs > 0) {
      timer = setTimeout(() => {
        try { child?.kill?.(); } catch { /* ignore */ }
        finish({
          ok: false,
          error: `gemini CLI timed out after ${timeoutMs}ms`,
          raw: stdout,
          stderr,
        });
      }, timeoutMs);
      timer.unref?.();
    }
  });
}

// ---- Colab Pro CCU accounting (never launches/scrapes Colab) ---------------

export function recordColabCcuUsage({
  cfg,
  gpu = 'T4',
  minutes = 0,
  ccu = null,
  note = '',
  ledgerPath,
} = {}) {
  const gpuKey = String(gpu || 'T4').toUpperCase();
  const rate = COLAB_CCU_PER_HOUR[gpuKey] ?? COLAB_CCU_PER_HOUR.T4;
  const explicitCcu = ccu !== null && ccu !== undefined && Number.isFinite(Number(ccu));
  const ccuUsed = explicitCcu
    ? Math.max(0, Number(ccu))
    : rate * Math.max(0, num(minutes)) / 60;

  const check = checkGuardrailAllow('colabPro', cfg, { ledgerPath, estimatedCcu: ccuUsed });
  if (!check.allowed) {
    return {
      ...refusalFromGuardrail(check, { includeFallback: COLAB_GUIDANCE }),
      gpu: gpuKey,
      minutes: Math.max(0, num(minutes)),
      ccuUsed,
      guidance: COLAB_GUIDANCE,
    };
  }

  let entry = null;
  try {
    entry = recordUsageEvent({
      kind: 'colab_ccu',
      routeId: 'colab-pro',
      engine: 'colab-pro',
      model: gpuKey,
      status: 'ok',
      ccuUsed,
      note: note ? String(note) : undefined,
    }, { ledgerPath, skipCooldown: true });
  } catch { /* non-fatal */ }

  return {
    ok: true,
    gpu: gpuKey,
    minutes: Math.max(0, num(minutes)),
    ccuUsed,
    guardrail: check,
    entry,
    guidance: COLAB_GUIDANCE,
  };
}
