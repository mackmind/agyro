// OpenAI-compatible REST client (Node built-in fetch).
import { probeTcpPort, loadImages, classifyLimit, redactSecrets, MODEL_UNAVAILABLE_PATTERNS } from './config-loader.mjs';
import { packRestFiles } from './context-pack.mjs';

export const DECISION_MARKER = '[WYMAGANA DECYZJA SUBAGENTA]';

// Inactivity budget for a streaming completion: if no token arrives for this long
// the route is considered stalled and the cascade moves on.
const DEFAULT_STALL_MS = 90000;
// How much stream growth between content checkpoints handed to the caller.
const CHECKPOINT_EVERY_CHARS = 2000;

// Body-level limit signal: a provider often returns 200/400 with the real reason in prose.
const LIMIT_BODY_PATTERNS = /\b(429|402|rate[\s_-]*limit(?:ed|ing)?|quota|credit|too many requests|overloaded|context[\s_-]*(?:length|window)|maximum context|prompt is too long|token limit)\b/i;

const SYSTEM_PROMPT =
  'You are a senior software engineer acting as a delegated sub-agent. Return complete, ready-to-apply code (or unified diffs / full files) or a concise analysis. ' +
  'Do not invent file contents you were not given. If a critical requirement is genuinely ambiguous and you cannot proceed safely, reply ONLY with: ' +
  `"${DECISION_MARKER}: <your precise question and options>".`;

function mapReasoningEffort(effort, route) {
  if (!effort || effort === 'off') return null;
  if (Array.isArray(route?.supportedEfforts) && route.supportedEfforts.includes(effort)) return effort;
  if (effort === 'max' || effort === 'ultra' || effort === 'xhigh' || effort === 'high') return 'high';
  return effort;
}

function createSseState() {
  return { sawEvent: false, text: '', usage: null };
}

function consumeSseLine(line, state) {
  if (!line.startsWith('data:')) return;
  const payload = line.slice(5).trim();
  if (!payload || payload === '[DONE]') return;
  let ev;
  try { ev = JSON.parse(payload); } catch { return; }
  state.sawEvent = true;
  const delta = ev?.choices?.[0]?.delta?.content ?? ev?.choices?.[0]?.message?.content;
  if (typeof delta === 'string') state.text += delta;
  if (ev?.usage && typeof ev.usage === 'object') state.usage = ev.usage;
}

// Pull the assistant text and optional usage object out of an SSE stream.
function readSseStream(raw) {
  const state = createSseState();
  for (const line of raw.split(/\r?\n/)) consumeSseLine(line, state);
  return { text: state.sawEvent ? state.text : null, usage: state.usage };
}

function readSseText(raw) {
  return readSseStream(raw).text;
}

function extractRateLimitHeaders(headers) {
  if (!headers) return null;
  const out = {};
  for (const k of [
    'retry-after',
    'x-ratelimit-limit-requests',
    'x-ratelimit-remaining-requests',
    'x-ratelimit-reset-requests',
    'x-ratelimit-limit-tokens',
    'x-ratelimit-remaining-tokens',
    'x-ratelimit-reset-tokens',
    'x-ratelimit-reset',
    'ratelimit-remaining',
    'ratelimit-reset',
    'ratelimit-limit',
  ]) {
    const v = headers.get(k);
    if (v != null && v !== '') out[k] = v;
  }
  return Object.keys(out).length ? out : null;
}

// Read the body while watching for inactivity. Resolves with the text, or with
// a stall marker when the provider goes quiet for longer than the budget.
async function readBody(res, stallMs, onProgress, abortController = null, { startTime = Date.now(), hardCapMs = 0 } = {}) {
  const streaming = /text\/event-stream/i.test(res.headers.get('content-type') || '');
  if (!streaming || !res.body) {
    const raw = await res.text();
    const ttftMs = Date.now() - startTime;
    // Sniff mislabeled SSE responses (HTTP 200 application/json containing "data: {...}").
    if (/^\s*data:\s*\{/m.test(raw)) {
      const parsed = readSseStream(raw);
      return { raw, streaming: true, sseText: parsed.text, sseUsage: parsed.usage, stallMs: 0, ttftMs };
    }
    return { raw, streaming: false, sseText: null, sseUsage: null, stallMs: 0, ttftMs };
  }
  const reader = res.body.getReader();
  const decoder = new TextDecoder();
  let raw = '';
  let stalled = false;
  let hardTimedOut = false;
  let lastCheckpoint = 0;
  let sseBuf = '';
  let ttftMs = null;
  const sseState = createSseState();
  const effectiveStallMs = stallMs > 0 ? stallMs : DEFAULT_STALL_MS;
  try {
    while (true) {
      if (hardCapMs > 0 && Date.now() - startTime >= hardCapMs) {
        hardTimedOut = true;
        break;
      }
      const remainingHard = hardCapMs > 0 ? Math.max(100, hardCapMs - (Date.now() - startTime)) : effectiveStallMs;
      const waitMs = Math.min(effectiveStallMs, remainingHard);
      // The read must be raced against the clock: a silent server leaves
      // reader.read() pending forever, so a flag alone would never be seen.
      let timer = null;
      const timeout = new Promise((resolve) => {
        timer = setTimeout(() => resolve({ __stall: true }), waitMs);
        timer.unref?.();
      });
      let chunk;
      try {
        chunk = await Promise.race([reader.read(), timeout]);
      } finally {
        if (timer) clearTimeout(timer);
      }
      if (chunk?.__stall) {
        if (hardCapMs > 0 && Date.now() - startTime >= hardCapMs) hardTimedOut = true;
        else stalled = true;
        break;
      }
      if (chunk.done) break;
      const piece = decoder.decode(chunk.value, { stream: true });
      raw += piece;
      sseBuf += piece;
      let nl;
      while ((nl = sseBuf.indexOf('\n')) >= 0) {
        const line = sseBuf.slice(0, nl).replace(/\r$/, '');
        sseBuf = sseBuf.slice(nl + 1);
        consumeSseLine(line, sseState);
        if (ttftMs === null && sseState.text.length > 0) ttftMs = Date.now() - startTime;
      }
      if (typeof onProgress === 'function') {
        try { onProgress({ type: 'text', chars: raw.length, ttftMs }); } catch { /* ignore */ }
        // Rolling content checkpoint: the partial answer itself, so a stall or a
        // handoff on this route does not throw away what the model already wrote.
        if (raw.length - lastCheckpoint >= CHECKPOINT_EVERY_CHARS) {
          lastCheckpoint = raw.length;
          const sofar = sseState.sawEvent ? sseState.text : '';
          try { onProgress({ type: 'checkpoint', chars: sofar.length, tail: sofar.slice(-1500) }); } catch { /* ignore */ }
        }
      }
    }
    if (sseBuf) consumeSseLine(sseBuf.replace(/\r$/, ''), sseState);
    if (ttftMs === null) ttftMs = Date.now() - startTime;
  } finally {
    if (stalled || hardTimedOut) {
      try { abortController?.abort(); } catch { /* ignore */ }
      try { await reader.cancel(); } catch { /* ignore */ }
    }
  }
  return {
    raw,
    streaming: true,
    sseText: sseState.sawEvent ? sseState.text : null,
    sseUsage: sseState.usage,
    stallMs: stalled ? effectiveStallMs : 0,
    hardTimedOut,
    ttftMs,
  };
}

export async function callRest({
  route, task, cwd, filePaths, imagePaths = [], reasoningEffort = 'max', maxFileChars = 400000,
  fileContextMode = 'auto', tier = 'auto', compressThresholdChars = null, targetFileChars = null,
  forceTightContext = false, stallTimeoutMs = DEFAULT_STALL_MS, onProgress = null,
  externalSignal = null, prefixSystem = null,
}) {
  const key = process.env[route.apiKeyEnv];
  if (!key) return { ok: false, skipped: true, reason: `Missing env var ${route.apiKeyEnv}` };
  const secrets = key.length >= 8 ? [key] : [];
  const clean = (t) => redactSecrets(t, secrets);
  if (route.localHealthCheck) {
    const up = await probeTcpPort(route.baseUrl, 1000);
    if (!up) return { ok: false, skipped: true, reason: `Local service offline at ${route.baseUrl}` };
  }
  const mappedEffort = mapReasoningEffort(reasoningEffort, route);
  const { images, notes } = loadImages(imagePaths, cwd);
  const noteText = notes.length ? `\n\n(Uwagi o obrazach: ${notes.join('; ')})` : '';
  const packed = packRestFiles({
    filePaths, cwd, maxFileChars, mode: fileContextMode, tier,
    thresholdChars: compressThresholdChars, targetChars: targetFileChars,
    forceTight: forceTightContext, taskQuery: task,
  });
  if (packed.stats.savedChars > 0 && typeof onProgress === 'function') {
    try { onProgress({ type: 'context_pack', ...packed.stats }); } catch { /* ignore */ }
  }
  // Prompt-prefix caching hygiene (W3-5): keep static system prompt + stable file context
  // at the start of the conversation so provider prefix caches stay warm across turns.
  const systemText = prefixSystem ? `${SYSTEM_PROMPT}\n\n${prefixSystem}` : SYSTEM_PROMPT;
  const userPrefix = packed.text ? `${packed.text.trimStart()}\n\n` : '';
  const userText = `${userPrefix}${task}${noteText}`;
  const systemMsg = route.cacheControl
    ? { role: 'system', content: [{ type: 'text', text: systemText, cache_control: { type: 'ephemeral' } }] }
    : { role: 'system', content: systemText };
  const content = images.length
    ? [
      { type: 'text', text: userText },
      ...images.map((img) => ({ type: 'image_url', image_url: { url: 'data:' + img.mimeType + ';base64,' + img.data } })),
    ]
    : userText;
  const wantStream = route.disableStream !== true;
  const body = {
    model: route.model,
    messages: [
      systemMsg,
      { role: 'user', content },
    ],
    ...(wantStream ? { stream: true, stream_options: { include_usage: true } } : {}),
    ...(mappedEffort ? { reasoning_effort: mappedEffort } : {}),
  };
  const abortController = new AbortController();
  const startedAt = Date.now();
  const ttfbTimeoutMs = Number(route.ttfbTimeoutMs) > 0
    ? Number(route.ttfbTimeoutMs)
    : Math.min(Number(route.timeoutMs) || 90000, 90000);
  const hardCapMs = Number(route.hardCapMs) > 0
    ? Number(route.hardCapMs)
    : Math.max(Number(route.timeoutMs) || 180000, 300000);
  const buildFetchSignal = () => {
    const signals = [abortController.signal, AbortSignal.timeout(ttfbTimeoutMs)];
    if (externalSignal) signals.push(externalSignal);
    return AbortSignal.any(signals);
  };
  const rawSend = (payload) => fetch(route.baseUrl.replace(/\/+$/, '') + '/chat/completions', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${key}`, ...(route.extraHeaders || {}) },
    body: JSON.stringify(payload),
    signal: buildFetchSignal(),
  });
  const TRANSIENT_NET_CODES = new Set(['ECONNRESET', 'ETIMEDOUT', 'UND_ERR_SOCKET']);
  const send = async (payload) => {
    try {
      let r = await rawSend(payload);
      if (r.status === 502 || r.status === 503) {
        try { await r.body?.cancel(); } catch { /* ignore */ }
        await new Promise((resolve) => setTimeout(resolve, 1500));
        r = await rawSend(payload);
      }
      return r;
    } catch (e) {
      const code = e?.cause?.code || e?.code;
      if (TRANSIENT_NET_CODES.has(code)) {
        await new Promise((resolve) => setTimeout(resolve, 1500));
        return await rawSend(payload);
      }
      throw e;
    }
  };
  let res;
  const FATAL_400_RE = /\b(model[\s_-]*not[\s_-]*found|invalid[\s_-]*api[\s_-]*key|authentication|unauthorized|context[\s_-]*(?:length|window)|maximum context)\b/i;
  try {
    let payload = { ...body };
    res = await send(payload);
    // Strip reasoning_effort FIRST (so providers rejecting reasoning_effort keep stream_options.include_usage).
    for (let attempt = 0; attempt < 3 && (res.status === 400 || res.status === 422); attempt++) {
      let errText = '';
      try { errText = await res.text(); } catch { /* drain */ }
      if (FATAL_400_RE.test(errText)) {
        // Re-wrap error body so downstream error handling reports exact message without wasted retries
        res = new Response(errText, { status: res.status, headers: res.headers });
        break;
      }
      const mentionsStreamOpts = /stream_options|include_usage/i.test(errText);
      const mentionsStream = /\bstream\b/i.test(errText) && !mentionsStreamOpts;
      if (mentionsStreamOpts && payload.stream_options) {
        delete payload.stream_options;
      } else if (mentionsStream && payload.stream) {
        delete payload.stream;
        delete payload.stream_options;
      } else if (payload.reasoning_effort) {
        delete payload.reasoning_effort;
      } else if (payload.stream_options) {
        delete payload.stream_options;
      } else if (payload.stream) {
        delete payload.stream;
      } else {
        res = new Response(errText, { status: res.status, headers: res.headers });
        break;
      }
      res = await send(payload);
    }
  } catch (e) {
    if (externalSignal?.aborted) {
      return { ok: false, reasonType: 'cancelled', reason: 'cancelled by caller' };
    }
    const timedOut = e?.name === 'TimeoutError' || e?.name === 'AbortError';
    return {
      ok: false, reasonType: timedOut ? 'timeout' : 'error',
      reason: timedOut ? `TTFB timeout after ${ttfbTimeoutMs}ms` : `network error: ${clean(e?.cause?.code || e?.message)}`,
    };
  }
  const rateLimitHeaders = extractRateLimitHeaders(res.headers);
  if (!res.ok) {
    let snippet = '';
    try { snippet = (await res.text()).slice(0, 200).replace(/\s+/g, ' '); } catch { /* ignore */ }
    if (res.status === 401) {
      return {
        ok: false,
        reasonType: 'limit',
        limitKind: 'auth_expired',
        rateLimitHeaders,
        reason: clean(`HTTP 401${snippet ? ': ' + snippet : ''}`),
      };
    }
    if (res.status === 404 || MODEL_UNAVAILABLE_PATTERNS.test(snippet)) {
      return {
        ok: false,
        reasonType: 'limit',
        limitKind: 'model_unavailable',
        rateLimitHeaders,
        reason: clean(`HTTP ${res.status}${snippet ? ': ' + snippet : ''}`),
      };
    }
    const isLimit = res.status === 429 || res.status === 402 || LIMIT_BODY_PATTERNS.test(snippet);
    const kind = isLimit
      ? (res.status === 402 ? 'quota' : res.status === 429 ? 'rate_limit' : classifyLimit(snippet) || 'limit')
      : null;
    return {
      ok: false,
      reasonType: kind ? 'limit' : 'error',
      limitKind: kind || undefined,
      rateLimitHeaders,
      reason: clean(`HTTP ${res.status}${snippet ? ': ' + snippet : ''}`),
    };
  }
  let raw;
  let sseUsage = null;
  let wasStreaming = false;
  let ttftMs = null;
  try {
    const body2 = await readBody(res, stallTimeoutMs, onProgress, abortController, { startTime: startedAt, hardCapMs });
    ttftMs = body2.ttftMs ?? null;
    if (body2.hardTimedOut) {
      return {
        ok: false, reasonType: 'timeout', ttftMs,
        reason: `stream hard cap reached after ${Math.round(hardCapMs / 1000)}s (${body2.raw.length} chars received)`,
        partialText: clean(body2.sseText ?? readSseText(body2.raw) ?? ''),
      };
    }
    if (body2.stallMs) {
      return {
        ok: false, reasonType: 'stall', ttftMs,
        reason: `stream stalled: no data for ${Math.round(body2.stallMs / 1000)}s (${body2.raw.length} chars received)`,
        partialText: clean(body2.sseText ?? readSseText(body2.raw) ?? ''),
      };
    }
    wasStreaming = Boolean(body2.streaming);
    if (wasStreaming) {
      raw = body2.sseText ?? '';
      sseUsage = body2.sseUsage ?? null;
    } else {
      raw = body2.raw;
    }
  } catch (e) {
    if (externalSignal?.aborted) {
      return { ok: false, reasonType: 'cancelled', ttftMs, reason: 'cancelled by caller' };
    }
    const timedOut = e?.name === 'TimeoutError' || e?.name === 'AbortError';
    return { ok: false, reasonType: timedOut ? 'timeout' : 'error', ttftMs, reason: clean(`body read failed: ${e?.message}`) };
  }
  let text;
  let usage = sseUsage;
  // Only parse OpenAI JSON envelope for non-streaming responses; streaming replies may legitimately be JSON text.
  if (!wasStreaming && (raw.trim().startsWith('{') || raw.trim().startsWith('['))) {
    try {
      const json = JSON.parse(raw);
      text = json?.choices?.[0]?.message?.content;
      if (json?.usage && typeof json.usage === 'object') usage = json.usage;
    } catch { return { ok: false, reason: 'invalid JSON response' }; }
  } else {
    text = raw;
  }
  if (typeof text !== 'string' || !text.trim()) {
    const kind = classifyLimit(raw.slice(0, 400), { strict: true });
    if (kind) return { ok: false, reasonType: 'limit', limitKind: kind, rateLimitHeaders, reason: clean(`${kind} in empty completion: ${raw.slice(0, 200)}`) };
    return { ok: false, reason: 'empty completion', rateLimitHeaders };
  }
  const normalizedUsage = usage ? {
    prompt_tokens: Number(usage.prompt_tokens ?? usage.input_tokens) || 0,
    completion_tokens: Number(usage.completion_tokens ?? usage.output_tokens) || 0,
    reasoning_tokens: Number(usage.completion_tokens_details?.reasoning_tokens ?? usage.reasoning_tokens) || 0,
    cached_tokens: Number(usage.prompt_tokens_details?.cached_tokens ?? usage.cached_tokens) || 0,
  } : null;
  if (text.trim().startsWith(DECISION_MARKER)) {
    return {
      ok: true, needsDecision: true, usage: normalizedUsage, rateLimitHeaders, ttftMs,
      text: text.trim() + '\n(Trasa REST nie ma sesji: wywołaj ponownie delegate_smart_task z rozszerzonym task_description zawierającym Twoją decyzję.)',
    };
  }
  return { ok: true, text: text.trim(), usage: normalizedUsage, rateLimitHeaders, ttftMs, contextStats: packed.stats };
}

// W3-4 (S5): Staggered Hedged Requests for idempotent read-only REST calls.
// Launches routes[0]; if no TTFB arrives before hedgeAfterMs, launches routes[1] in parallel.
// The first successful response wins and immediately aborts the slower request.
export async function callRestHedged({
  routes = [],
  hedgeAfterMs = 4000,
  externalSignal = null,
  ...restOpts
} = {}) {
  const candidates = (Array.isArray(routes) ? routes : []).filter((r) => r && r.type === 'openai_chat');
  if (!candidates.length) return { ok: false, reason: 'No REST routes for hedged call' };
  if (candidates.length === 1 || !Number.isFinite(Number(hedgeAfterMs)) || Number(hedgeAfterMs) <= 0) {
    const r = await callRest({ ...restOpts, route: candidates[0], externalSignal });
    return { ...r, route: candidates[0] };
  }
  const primary = candidates[0];
  const secondary = candidates[1];
  const c1 = new AbortController();
  const c2 = new AbortController();
  let won = false;
  let hedgeStarted = false;
  let primarySawFirstByte = false;
  let hedgeTimer = null;

  const abortBoth = () => {
    try { c1.abort(); } catch { /* ignore */ }
    try { c2.abort(); } catch { /* ignore */ }
  };
  if (externalSignal) {
    if (externalSignal.aborted) return { ok: false, reasonType: 'cancelled', reason: 'cancelled by caller', route: primary };
    externalSignal.addEventListener('abort', abortBoth, { once: true });
  }

  return new Promise((resolve) => {
    let firstErr = null;
    let remaining = 1;
    const finishWin = (res, route, hedged) => {
      if (won) return;
      won = true;
      if (hedgeTimer) { clearTimeout(hedgeTimer); hedgeTimer = null; }
      if (externalSignal) externalSignal.removeEventListener('abort', abortBoth);
      if (route === primary) { try { c2.abort(); } catch { /* ignore */ } }
      else { try { c1.abort(); } catch { /* ignore */ } }
      resolve({ ...res, route, hedged });
    };
    const finishLoss = (res, route) => {
      if (won) return;
      if (!firstErr) firstErr = { ...res, route };
      remaining--;
      if (remaining <= 0 && hedgeStarted) {
        if (hedgeTimer) { clearTimeout(hedgeTimer); hedgeTimer = null; }
        if (externalSignal) externalSignal.removeEventListener('abort', abortBoth);
        resolve(firstErr);
      } else if (remaining <= 0 && !hedgeStarted) {
        startSecondary();
      }
    };
    const startSecondary = () => {
      if (won || hedgeStarted) return;
      hedgeStarted = true;
      remaining++;
      callRest({
        ...restOpts,
        route: secondary,
        externalSignal: c2.signal,
      }).then((res) => {
        if (res.ok) finishWin(res, secondary, true);
        else finishLoss(res, secondary);
      }).catch((e) => finishLoss({ ok: false, reason: e?.message || 'hedge error' }, secondary));
    };

    hedgeTimer = setTimeout(() => {
      if (!won && !primarySawFirstByte) startSecondary();
    }, Number(hedgeAfterMs));
    hedgeTimer.unref?.();

    const origProgress = restOpts.onProgress;
    callRest({
      ...restOpts,
      route: primary,
      externalSignal: c1.signal,
      onProgress: (ev) => {
        if (ev?.type === 'text' && ev.chars > 0) primarySawFirstByte = true;
        if (typeof origProgress === 'function') origProgress(ev);
      },
    }).then((res) => {
      if (res.ok) finishWin(res, primary, hedgeStarted);
      else finishLoss(res, primary);
    }).catch((e) => finishLoss({ ok: false, reason: e?.message || 'primary error' }, primary));
  });
}
