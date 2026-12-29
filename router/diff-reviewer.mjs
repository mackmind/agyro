// Layer 2 Cross-Model Diff Reviewer ("Pseudo-Bugbot") for smart-hybrid-router.
// - Hard secret gate BEFORE sending any diff to an external LLM.
// - Anti-echo routing: automatically excludes the author's model family.
// - Fast 1-shot REST preferred (100% read-only), with read-only ACP fallback.
// - Optional piggyback verification of MEMORY_CANDIDATES (zero extra AGY turns!).
import { selectRoutes, routeFamily, redactSecrets, resolveAcpEngine } from './config-loader.mjs';
import { callRest, callRestHedged } from './rest-client.mjs';
import { runAcp, cancelPausedSession } from './acp-client.mjs';
import { getDiffText, runSecretGate } from './quality-gate.mjs';
import { makeCacheKey, sharedResponseCache } from './response-cache.mjs';

const BUGBOT_SYSTEM_RULES = [
  'You are a strict, low-noise senior code reviewer (Bugbot Layer 2).',
  'Focus ONLY on real defects visible in the diff:',
  '  1. Correctness bugs (logic errors, off-by-one, wrong conditions, null/undefined derefs, broken error paths, race conditions).',
  '  2. Security defects (injection, unsafe deserialization, path traversal, leaked credentials, overly broad permissions).',
  '  3. Regressions (broken public signatures, silent exception swallowing, resource leaks, dropped behavior).',
  'RULES:',
  '- Do NOT comment on formatting, naming nitpicks, or lint style (Layer 1 already handles those).',
  '- NEVER guess or invent code outside the diff. If something depends on unseen context, mark it [Needs context] instead of Blocking.',
  '- Group findings strictly under headings: `## Blocking`, `## Should-fix`, `## Nit` (omit empty sections).',
  '- Format each finding as one concise bullet: `- \`file:line\` — problem -> concrete fix`.',
  '- If there are NO real issues, reply with exactly: `NO_ISSUES`.',
].join('\n');

const ADVERSARIAL_SYSTEM_RULES = [
  'You are an adversarial Red-Team Challenger (Bugbot Layer 2 Adversarial Mode).',
  'Your job is to BREAK the diff — do not summarize or praise it.',
  'Construct concrete counterexamples, race/interleaving scenarios, boundary inputs, error-path leaks, or violated invariants visible in the diff.',
  'RULES:',
  '- Do NOT comment on formatting, naming nitpicks, or lint style.',
  '- NEVER guess or invent code outside the diff. Mark unseen assumptions [Needs context].',
  '- Group findings strictly under headings: `## Blocking`, `## Should-fix`, `## Nit` (omit empty sections).',
  '- Format each finding as: `- \`file:line\` — attack/counterexample -> invariant broken -> concrete fix`.',
  '- Only if the diff truly withstands adversarial scrutiny, reply with exactly: `NO_ISSUES`.',
].join('\n');

export function buildReviewPrompt({ diff, intent = '', memoryCandidates = [], reviewMode = 'standard', customSystemRules = null }) {
  const parts = [customSystemRules || (reviewMode === 'adversarial' ? ADVERSARIAL_SYSTEM_RULES : BUGBOT_SYSTEM_RULES)];
  if (intent) parts.push(`\nTask / Spec Intent:\n${intent.trim()}`);
  parts.push(`\nGit Diff:\n\`\`\`diff\n${diff}\n\`\`\``);
  if (Array.isArray(memoryCandidates) && memoryCandidates.length) {
    parts.push(
      '\nAlso verify these proposed durable memory notes against the diff above. ' +
      'At the very end, output a section `## Memory Verdict` with one line per item: ' +
      '`1: APPROVE` or `1: REJECT (<short reason>)` (approve ONLY if factual, durable, non-trivial, and evidenced by the diff):\n' +
      memoryCandidates.map((c, i) => `${i + 1}. ${c}`).join('\n'),
    );
  }
  return parts.join('\n');
}

export function parseReviewResponse(rawText, memoryCandidates = []) {
  // Some ACP harnesses (e.g. Vibe) prepend a connector warning banner with no trailing newline before `## Blocking`.
  const text = String(rawText || '')
    .replace(/([^\r\n])(##\s*(?:Blocking|Should[- ]?fix|Nits?|Memory\s+Verdict)\b)/gi, '$1\n$2')
    .trim();
  const memoryApproved = [];
  const memoryRejected = [];

  let reviewBody = text;
  const memIdx = text.search(/^##\s*Memory\s+Verdict/im);
  if (memIdx >= 0) {
    reviewBody = text.slice(0, memIdx).trim();
    const verdictBlock = text.slice(memIdx);
    for (let i = 0; i < memoryCandidates.length; i++) {
      const re = new RegExp(`^\\s*(?:[-*]\\s*)?${i + 1}\\s*[:.)-]?\\s*(APPROVE|REJECT)`, 'im');
      const m = verdictBlock.match(re);
      if (m && m[1].toUpperCase() === 'APPROVE') memoryApproved.push(memoryCandidates[i]);
      else memoryRejected.push(memoryCandidates[i]);
    }
  }

  const noIssues = /\bNO_ISSUES\b/i.test(reviewBody) && !/^##\s*Blocking/im.test(reviewBody);
  const extractSection = (name) => {
    const headingRe = new RegExp(`(?:^|\\r?\\n)##\\s*${name}\\b[^\\r\\n]*\\r?\\n([\\s\\S]*?)(?=\\r?\\n##\\s|$)`, 'i');
    const m = reviewBody.match(headingRe);
    if (!m) return [];
    return m[1]
      .split(/\r?\n/)
      .map((l) => l.trim())
      .filter((l) => /^[-*•]\s+/.test(l))
      .map((l) => l.replace(/^[-*•]\s+/, '').trim());
  };

  const blocking = noIssues ? [] : extractSection('Blocking');
  const shouldFix = noIssues ? [] : extractSection('Should-fix');
  const nits = noIssues ? [] : extractSection('Nit');

  return {
    noIssues: blocking.length === 0 && shouldFix.length === 0 && nits.length === 0,
    blocking,
    shouldFix,
    nits,
    reviewBody,
    memoryApproved,
    memoryRejected,
  };
}

export async function runDiffReview({
  cfg,
  cwd,
  baseRef = null,
  diffText = null,
  intent = '',
  authorRoute = null,
  excludeFamily = null,
  excludeFamilies = null,
  customSystemRules = null,
  preferredModel = null,
  confidentialOnly = false,
  memoryCandidates = [],
  secretValues = [],
  cooldowns = null,
  healthStats = null,
  enginesAvailable = null,
  exhaustedProviders = null,
  checkKeys = true,
  onUsage = null,
  useCache = true,
  reviewMode = 'standard',
} = {}) {
  const started = Date.now();
  const diffObj = diffText !== null
    ? { diff: diffText, totalChars: diffText.length, truncated: false }
    : getDiffText(cwd, { baseRef, contextLines: 8, maxChars: 48000 });

  if (!diffObj.diff.trim()) {
    return {
      ok: true,
      skipped: true,
      reason: 'brak zmian w git diff',
      blocking: [],
      shouldFix: [],
      nits: [],
      memoryApproved: [],
      memoryRejected: memoryCandidates,
      durationMs: Date.now() - started,
    };
  }

  // Mandatory Secret Gate before sending any code to an external model
  const secretGate = runSecretGate(cwd, { diffText: diffObj.diff, secretValues });
  if (secretGate.status === 'FAIL') {
    return {
      ok: false,
      secretBlocked: true,
      reason: secretGate.detail,
      findings: secretGate.findings,
      blocking: [`secret-gate: ${secretGate.detail}`],
      shouldFix: [],
      nits: [],
      memoryApproved: [],
      memoryRejected: memoryCandidates,
      durationMs: Date.now() - started,
    };
  }

  const sanitizedDiff = redactSecrets(diffObj.diff, secretValues);
  const effectiveExclude = excludeFamily || (authorRoute ? routeFamily(authorRoute) : null);
  const excludedSet = new Set([effectiveExclude, ...(Array.isArray(excludeFamilies) ? excludeFamilies : [])].filter(Boolean));

  const cacheKey = (useCache && !preferredModel && (!memoryCandidates || !memoryCandidates.length))
    ? makeCacheKey('diff_review', [reviewMode, sanitizedDiff, intent, [...excludedSet].sort().join(','), customSystemRules || ''])
    : null;
  if (cacheKey) {
    const hit = sharedResponseCache.get(cacheKey);
    if (hit) return { ...hit, cached: true, durationMs: Date.now() - started };
  }

  // When preferredModel is explicitly requested, honor it across BOTH REST and ACP first.
  // Otherwise, prefer healthy REST routes ahead of healthy ACP routes (never placing hardBlocked REST before healthy ACP).
  const selectOpts = {
    tier: 'reviewer',
    confidentialOnly,
    excludeFamily: effectiveExclude,
    cooldowns,
    healthStats,
    enginesAvailable,
    exhaustedProviders,
    checkKeys,
  };
  let routes;
  if (preferredModel) {
    routes = selectRoutes(cfg, { ...selectOpts, preferredModel });
  } else {
    const all = selectRoutes(cfg, selectOpts);
    const filteredAll = excludedSet.size > 1
      ? all.filter((r) => !excludedSet.has(routeFamily(r)))
      : all;
    const pool = filteredAll.length ? filteredAll : all;
    const isHard = (r) => {
      const cd = cooldowns?.[r.id];
      return Boolean(cd && (cd.kind === 'auth_expired' || cd.kind === 'quota' || cd.kind === 'model_unavailable'));
    };
    const healthyRest = pool.filter((r) => r.type === 'openai_chat' && !isHard(r));
    const healthyAcp = pool.filter((r) => r.type === 'acp' && !isHard(r));
    const blocked = pool.filter((r) => isHard(r));
    routes = [...healthyRest, ...healthyAcp, ...blocked];
  }
  if (!routes.length) {
    return { ok: false, reason: 'Brak dostępnych tras w tierze reviewer.', blocking: [], shouldFix: [], nits: [], memoryApproved: [], memoryRejected: memoryCandidates };
  }

  const prompt = buildReviewPrompt({ diff: sanitizedDiff, intent, memoryCandidates, reviewMode, customSystemRules });
  const errors = [];

  // 2.6: Adversarial Red-Team mode runs up to 2 DISTINCT non-author model families in parallel and merges findings.
  if (reviewMode === 'adversarial' && !preferredModel) {
    const picked = [];
    const seenFams = new Set();
    for (const r of routes) {
      const f = routeFamily(r);
      if (effectiveExclude && f === effectiveExclude) continue;
      if (seenFams.has(f)) continue;
      seenFams.add(f);
      picked.push(r);
      if (picked.length >= 2) break;
    }
    if (picked.length >= 1) {
      const runOneAdv = async (rt) => {
        const t0 = Date.now();
        if (rt.type === 'openai_chat') {
          const res = await callRest({
            route: { ...rt, timeoutMs: Math.min(rt.timeoutMs || 60000, 60000) },
            task: prompt, cwd, filePaths: [], reasoningEffort: 'high', maxFileChars: 100000,
          });
          onUsage?.({
            kind: 'review', routeId: rt.id, engine: 'rest', model: rt.model, tier: 'reviewer',
            status: res.ok ? 'ok' : 'error', durationMs: Date.now() - t0,
            inputTokens: res.usage?.prompt_tokens || 0, outputTokens: res.usage?.completion_tokens || 0,
            tokensEstimated: !res.usage, savedAgyTurn: true,
          });
          if (!res.ok) return { ok: false, route: rt, error: res.reason };
          return { ok: true, route: rt, family: routeFamily(rt), parsed: parseReviewResponse(res.text, memoryCandidates) };
        }
        const eng = rt.engine || 'commandcode';
        const res = await runAcp({
          route: { ...rt, timeoutMs: 90000 }, acpCfg: resolveAcpEngine(cfg, eng),
          task: prompt, cwd, allowEdits: false, allowProtected: false, filePaths: [],
          reasoningEffort: 'high', extraSecrets: secretValues,
        });
        if (res.status === 'needs_decision') {
          cancelPausedSession(res.sessionId);
          return { ok: false, route: rt, error: 'paused in read-only adversarial review' };
        }
        onUsage?.({
          kind: 'review', routeId: rt.id, engine: eng, model: rt.model, tier: 'reviewer',
          status: res.status === 'ok' ? 'ok' : 'error', durationMs: Date.now() - t0,
          inputTokens: Math.ceil(prompt.length / 4), outputTokens: Math.ceil((res.text || '').length / 4),
          tokensEstimated: true, savedAgyTurn: true,
        });
        if (res.status !== 'ok') return { ok: false, route: rt, error: res.error };
        return { ok: true, route: rt, family: routeFamily(rt), parsed: parseReviewResponse(res.text, memoryCandidates) };
      };

      const advResults = await Promise.all(picked.map(runOneAdv));
      const winners = advResults.filter((x) => x.ok);
      if (winners.length) {
        const dedupeList = (lists) => {
          const seen = new Set();
          const out = [];
          for (const item of lists) {
            const key = item.text.toLowerCase().replace(/[^a-z0-9]+/g, ' ').trim().slice(0, 80);
            if (!key || seen.has(key)) continue;
            seen.add(key);
            out.push(`[${item.family}/${item.routeId}] ${item.text}`);
          }
          return out;
        };
        const blocking = dedupeList(winners.flatMap((w) => (w.parsed.blocking || []).map((t) => ({ family: w.family, routeId: w.route.id, text: t }))));
        const shouldFix = dedupeList(winners.flatMap((w) => (w.parsed.shouldFix || []).map((t) => ({ family: w.family, routeId: w.route.id, text: t }))));
        const nits = dedupeList(winners.flatMap((w) => (w.parsed.nits || []).map((t) => ({ family: w.family, routeId: w.route.id, text: t }))));
        const bodyParts = [];
        if (blocking.length) bodyParts.push(`## Blocking\n${blocking.map((b) => `- ${b}`).join('\n')}`);
        if (shouldFix.length) bodyParts.push(`## Should-fix\n${shouldFix.map((b) => `- ${b}`).join('\n')}`);
        if (nits.length) bodyParts.push(`## Nit\n${nits.map((b) => `- ${b}`).join('\n')}`);
        const noIssues = blocking.length === 0 && shouldFix.length === 0 && nits.length === 0;
        const result = {
          ok: true,
          reviewMode: 'adversarial',
          routeId: winners.map((w) => w.route.id).join(' + '),
          model: winners.map((w) => w.route.model).join(' + '),
          family: winners.map((w) => w.family).join(' + '),
          excludedFamily: effectiveExclude,
          sameFamilyFallback: false,
          truncated: diffObj.truncated,
          durationMs: Date.now() - started,
          noIssues,
          blocking,
          shouldFix,
          nits,
          reviewBody: noIssues ? 'NO_ISSUES' : bodyParts.join('\n\n'),
          memoryApproved: winners[0].parsed.memoryApproved || [],
          memoryRejected: winners[0].parsed.memoryRejected || [],
        };
        if (cacheKey) sharedResponseCache.set(cacheKey, result, { secretValues });
        return result;
      }
      for (const f of advResults) errors.push(`adv:${f.route.id}: ${f.error}`);
    }
  }

  // Hedged fast-path when >= 2 healthy REST routes exist and no preferredModel was forced
  const restRoutes = routes.filter((r) => r.type === 'openai_chat');
  if (!preferredModel && restRoutes.length >= 2) {
    const t0 = Date.now();
    const h = await callRestHedged({
      routes: restRoutes.slice(0, 2).map((rt) => ({ ...rt, timeoutMs: Math.min(rt.timeoutMs || 60000, 60000) })),
      task: prompt,
      cwd,
      filePaths: [],
      reasoningEffort: 'high',
      maxFileChars: 100000,
      hedgeDelayMs: 10000,
    });
    const dur = Date.now() - t0;
    if (h?.ok && h.route) {
      onUsage?.({
        kind: 'review',
        routeId: h.route.id,
        engine: 'rest',
        model: h.route.model,
        tier: 'reviewer',
        status: 'ok',
        durationMs: dur,
        ttftMs: h.ttftMs || null,
        inputTokens: h.usage?.prompt_tokens || 0,
        outputTokens: h.usage?.completion_tokens || 0,
        reasoningTokens: h.usage?.reasoning_tokens || 0,
        tokensEstimated: !h.usage,
        savedAgyTurn: true,
        rateLimitHeaders: h.rateLimitHeaders || null,
      });
      const parsed = parseReviewResponse(h.text, memoryCandidates);
      const fam = routeFamily(h.route);
      const result = {
        ok: true,
        routeId: h.route.id,
        model: h.route.model,
        family: fam,
        excludedFamily: effectiveExclude,
        sameFamilyFallback: Boolean(effectiveExclude && fam === effectiveExclude),
        hedged: Boolean(h.hedged),
        truncated: diffObj.truncated,
        durationMs: dur,
        ...parsed,
      };
      if (cacheKey) sharedResponseCache.set(cacheKey, result, { secretValues });
      return result;
    }
    if (h?.reason) errors.push(`hedged-rest: ${h.reason}`);
  }

  for (const route of routes.slice(0, 4)) {
    const t0 = Date.now();
    if (route.type === 'openai_chat') {
      const r = await callRest({
        route: { ...route, timeoutMs: Math.min(route.timeoutMs || 60000, 60000) },
        task: prompt,
        cwd,
        filePaths: [],
        reasoningEffort: 'high',
        maxFileChars: 100000,
      });
      const dur = Date.now() - t0;
      onUsage?.({
        kind: 'review',
        routeId: route.id,
        engine: 'rest',
        model: route.model,
        tier: 'reviewer',
        status: r.ok ? 'ok' : 'error',
        durationMs: dur,
        reasonType: r.reasonType || null,
        limitKind: r.limitKind || null,
        inputTokens: r.usage?.prompt_tokens || 0,
        outputTokens: r.usage?.completion_tokens || 0,
        reasoningTokens: r.usage?.reasoning_tokens || 0,
        tokensEstimated: !r.usage,
        savedAgyTurn: true,
        rateLimitHeaders: r.rateLimitHeaders || null,
      });
      if (r.ok) {
        const parsed = parseReviewResponse(r.text, memoryCandidates);
        const fam = routeFamily(route);
        const sameFamilyFallback = Boolean(effectiveExclude && fam === effectiveExclude);
        const result = {
          ok: true,
          routeId: route.id,
          model: route.model,
          family: fam,
          excludedFamily: effectiveExclude,
          sameFamilyFallback,
          truncated: diffObj.truncated,
          durationMs: dur,
          ...parsed,
        };
        if (cacheKey) sharedResponseCache.set(cacheKey, result, { secretValues });
        return result;
      }
      errors.push(`${route.id}: ${r.reason}`);
    } else if (route.type === 'acp') {
      const engineName = route.engine || 'commandcode';
      const engineCfg = resolveAcpEngine(cfg, engineName);
      const r = await runAcp({
        route: { ...route, timeoutMs: 90000 },
        acpCfg: engineCfg,
        task: prompt,
        cwd,
        allowEdits: false,
        allowProtected: false,
        filePaths: [],
        reasoningEffort: 'high',
        extraSecrets: secretValues,
      });
      if (r.status === 'needs_decision') {
        cancelPausedSession(r.sessionId);
        errors.push(`${route.id}: paused for permission (cancelled in read-only review)`);
        continue;
      }
      const dur = Date.now() - t0;
      onUsage?.({
        kind: 'review',
        routeId: route.id,
        engine: engineName,
        model: route.model,
        tier: 'reviewer',
        status: r.status === 'ok' ? 'ok' : 'error',
        durationMs: dur,
        reasonType: r.reasonType || null,
        limitKind: r.limitKind || null,
        inputTokens: Math.ceil(prompt.length / 4),
        outputTokens: Math.ceil((r.text || '').length / 4),
        tokensEstimated: true,
        savedAgyTurn: true,
      });
      if (r.status === 'ok') {
        const parsed = parseReviewResponse(r.text, memoryCandidates);
        const fam = routeFamily(route);
        const sameFamilyFallback = Boolean(effectiveExclude && fam === effectiveExclude);
        const result = {
          ok: true,
          routeId: route.id,
          model: route.model,
          family: fam,
          excludedFamily: effectiveExclude,
          sameFamilyFallback,
          truncated: diffObj.truncated,
          durationMs: dur,
          ...parsed,
        };
        if (cacheKey) sharedResponseCache.set(cacheKey, result, { secretValues });
        return result;
      }
      errors.push(`${route.id}: ${r.error}`);
    }
  }

  return {
    ok: false,
    reason: `Wszystkie trasy reviewer zawiodły: ${errors.join(' | ')}`,
    blocking: [],
    shouldFix: [],
    nits: [],
    memoryApproved: [],
    memoryRejected: memoryCandidates,
    durationMs: Date.now() - started,
  };
}
