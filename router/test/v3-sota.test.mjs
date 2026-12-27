// Comprehensive test suite for agyro v3.0 Waves 1-4 & SOTA S1-S7 upgrades.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

import { needsCreativeMcp } from '../mcp-profiles.mjs';
import { recallSharedMemory, dedupCandidates, rememberApprovedCandidates } from '../memory-bridge.mjs';
import { classifyTaskComplexity } from '../task-classifier.mjs';
import { makeCacheKey, createResponseCache } from '../response-cache.mjs';
import { buildGenAiOtlpSpan, newTraceId, newSpanId } from '../otel-exporter.mjs';
import { selectRoutes } from '../config-loader.mjs';
import {
  recordUsageEvent,
  computeMonthlyBudgetStatus,
  computeAdaptiveRouteScores,
  probeSiliconFlowBalance,
  computeExhaustedProviders,
  rotateLedgerIfNeeded,
} from '../usage-tracker.mjs';
import { callRestHedged } from '../rest-client.mjs';

test('W2-3: needsCreativeMcp avoids false positives on pure code tasks', () => {
  assert.equal(needsCreativeMcp({
    taskDescription: 'Fix texture render shader bug in mesh loader',
    filePaths: ['src/renderer.gd', 'src/mesh.py'],
  }), false);
  assert.equal(needsCreativeMcp({
    taskDescription: 'Update audio animation state machine',
    filePaths: ['player.ts'],
  }), false);
  // Real creative intent still triggers
  assert.equal(needsCreativeMcp({
    taskDescription: 'Wygeneruj ikonę logo dla aplikacji',
    filePaths: [],
  }), true);
  assert.equal(needsCreativeMcp({
    taskDescription: 'Resize this asset',
    filePaths: ['hero.png'],
  }), true);
  assert.equal(needsCreativeMcp({
    taskDescription: 'Use forma to model a gear bracket',
    filePaths: [],
  }), true);
});

test('W2-4: memory-bridge API is async and fail-open', async () => {
  const rec = await recallSharedMemory({ cwd: os.tmpdir(), taskDescription: 'test query', mnemonBin: 'C:\\nonexistent\\mnemon.exe' });
  assert.equal(typeof rec.ok, 'boolean');
  const dd = await dedupCandidates(['fact one alpha beta gamma delta epsilon'], { mnemonBin: 'C:\\nonexistent\\mnemon.exe' });
  assert.ok(Array.isArray(dd.accepted));
  const sv = await rememberApprovedCandidates(['dry run durable fact about repo structure'], { cwd: os.tmpdir(), dryRun: true });
  assert.equal(sv.saved.length, 1);
});

test('W3-3 / S3: classifyTaskComplexity routes deterministically', () => {
  assert.equal(classifyTaskComplexity({ taskDescription: 'Analyze screenshot UI', imagePaths: ['shot.png'] }).suggestedTier, 'multimodal');
  assert.equal(classifyTaskComplexity({ taskDescription: 'Summarize this short note', allowEdits: false }).suggestedTier, 'routine');
  assert.equal(classifyTaskComplexity({ taskDescription: 'Refactor architecture across multiple modules and migrate concurrency pool', filePaths: ['a.js', 'b.js', 'c.js', 'd.js'] }).suggestedTier, 'advanced');
  assert.equal(classifyTaskComplexity({ taskDescription: 'Implement helper function in parser.mjs', filePaths: ['parser.mjs'] }).suggestedTier, 'coder');
});

test('W3-5 / S6: response-cache LRU, TTL and secret-leak guard', () => {
  const cache = createResponseCache({ maxEntries: 2, ttlMs: 1000 });
  const k1 = makeCacheKey('ns', ['a', 'b']);
  const k2 = makeCacheKey('ns', ['a', 'b']);
  assert.equal(k1, k2);
  assert.equal(cache.set(k1, 'hello', { now: 100 }), true);
  assert.equal(cache.get(k1, 200), 'hello');
  assert.equal(cache.get(k1, 1500), undefined); // expired
  // Refuse caching secrets
  assert.equal(cache.set('k-secret', 'token=sk-1234567890abcdef1234567890', { now: 100 }), false);
  assert.equal(cache.get('k-secret', 100), undefined);
});

test('W4-2 / S7: buildGenAiOtlpSpan emits compliant GenAI OTLP span without prompt body', () => {
  const traceId = newTraceId();
  const spanId = newSpanId();
  const payload = buildGenAiOtlpSpan({
    traceId,
    spanId,
    routeId: 'rest-deepseek-v4.1-flash',
    family: 'deepseek',
    model: 'deepseek-chat',
    kind: 'delegate',
    status: 'ok',
    durationMs: 1234,
    ttftMs: 250,
    inputTokens: 100,
    outputTokens: 50,
    billingMode: 'paid',
    poolId: 'pool:deepseek-direct',
    prompt: 'MUST_NOT_LEAK',
  });
  const span = payload.resourceSpans[0].scopeSpans[0].spans[0];
  assert.equal(span.traceId, traceId);
  assert.equal(span.spanId, spanId);
  assert.equal(span.status.code, 1);
  assert.ok(!JSON.stringify(payload).includes('MUST_NOT_LEAK'));
  assert.ok(span.attributes.some((a) => a.key === 'gen_ai.usage.input_tokens' && a.value.intValue === '100'));
});

test('EXT-SF: SiliconFlow 410 -> 402 probe accurately sets insufficientCredits and exhausts provider', async () => {
  const mockFetch = async (url) => {
    if (String(url).includes('/v1/user/info')) {
      return { ok: false, status: 410, json: async () => ({ code: 20092 }) };
    }
    return { ok: false, status: 402, json: async () => ({ code: 30001, message: 'insufficient balance' }) };
  };
  const sf = await probeSiliconFlowBalance({ apiKey: 'test-sf-key', fetchImpl: mockFetch, force: true });
  assert.equal(sf.ok, true);
  assert.equal(sf.balance, 0);
  assert.equal(sf.insufficientCredits, true);
  const exhausted = computeExhaustedProviders({ providers: { siliconflow: sf } });
  assert.ok(exhausted.siliconflow);
});

test('W2-5 / F6: computeMonthlyBudgetStatus excludes free DeepSeek and bills rest-muse-spark-1.3', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'agyro-bud-'));
  try {
    const ledger = path.join(tmp, 'usage-ledger.jsonl');
    const nowIso = new Date().toISOString();
    recordUsageEvent({
      ts: nowIso, routeId: 'opencode-deepseek-v4.1-flash-free', engine: 'opencode',
      model: 'opencode/deepseek-v4.1-flash-free', status: 'ok', inputTokens: 1_000_000, outputTokens: 1_000_000,
    }, { ledgerPath: ledger, skipCooldown: true });
    recordUsageEvent({
      ts: nowIso, routeId: 'rest-deepseek-v4.1-flash', engine: 'rest',
      model: 'deepseek-chat', apiKeyEnv: 'DEEPSEEK_API_KEY', status: 'ok', inputTokens: 1_000_000, outputTokens: 0,
    }, { ledgerPath: ledger, skipCooldown: true });
    recordUsageEvent({
      ts: nowIso, routeId: 'rest-muse-spark-1.3', engine: 'rest',
      model: 'muse-spark-1.3', apiKeyEnv: 'META_API_KEY', status: 'ok', inputTokens: 1_000_000, outputTokens: 0,
    }, { ledgerPath: ledger, skipCooldown: true });
    const cfg = {
      budgets: {
        deepseek: { pricingPer1M: { _default: { input: 1.0, output: 2.0, cached: 0.1 } } },
        meta: { pricingPer1M: { _default: { input: 3.0, output: 6.0, cached: 0.3 } } },
      },
    };
    const ds = computeMonthlyBudgetStatus(cfg, { family: 'deepseek', ledgerPath: ledger });
    assert.equal(ds.calls, 1, 'free opencode deepseek must not count toward paid deepseek budget');
    assert.ok(Math.abs(ds.spentUsd - 1.0) < 0.001);

    const meta = computeMonthlyBudgetStatus(cfg, { family: 'meta', ledgerPath: ledger });
    assert.equal(meta.calls, 1, 'rest-muse-spark-1.3 must count toward meta budget');
    assert.ok(Math.abs(meta.spentUsd - 3.0) < 0.001);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('W3-2 / S2: EWMA adaptive scores rank reliable route ahead only when minSamples reached', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'agyro-ewma-'));
  try {
    const ledger = path.join(tmp, 'usage-ledger.jsonl');
    const now = Date.now();
    for (let i = 0; i < 6; i++) {
      recordUsageEvent({ ts: new Date(now - i * 1000).toISOString(), routeId: 'r-slow-bad', engine: 'rest', model: 'm1', status: 'error', durationMs: 60000 }, { ledgerPath: ledger, skipCooldown: true });
      recordUsageEvent({ ts: new Date(now - i * 1000).toISOString(), routeId: 'r-fast-good', engine: 'rest', model: 'm2', status: 'ok', durationMs: 1200 }, { ledgerPath: ledger, skipCooldown: true });
    }
    const scores = computeAdaptiveRouteScores({ ledgerPath: ledger, gamma: 0.85, minSamples: 5, now });
    assert.equal(scores['r-fast-good'].eligible, true);
    assert.ok(scores['r-fast-good'].score > scores['r-slow-bad'].score);

    const cfg = {
      routing: { strategy: 'adaptive', minSamples: 5 },
      cascade: [
        { id: 'r-slow-bad', enabled: true, type: 'openai_chat', baseUrl: 'https://x/v1', apiKeyEnv: 'K', model: 'm1' },
        { id: 'r-fast-good', enabled: true, type: 'openai_chat', baseUrl: 'https://x/v1', apiKeyEnv: 'K', model: 'm2' },
      ],
    };
    const ranked = selectRoutes(cfg, { adaptiveScores: scores });
    assert.equal(ranked[0].id, 'r-fast-good');
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('W2-5 / O5: rotateLedgerIfNeeded archives prior months cleanly', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'agyro-rot-'));
  try {
    const ledger = path.join(tmp, 'usage-ledger.jsonl');
    const now = new Date();
    const curIso = now.toISOString();
    fs.writeFileSync(ledger, [
      JSON.stringify({ ts: '2025-01-15T10:00:00.000Z', routeId: 'old', status: 'ok' }),
      JSON.stringify({ ts: curIso, routeId: 'cur', status: 'ok' }),
    ].join('\n') + '\n');
    const res = rotateLedgerIfNeeded(ledger, { now: now.getTime() });
    assert.equal(res.rotated, true);
    assert.equal(res.archived, 1);
    assert.ok(fs.existsSync(path.join(tmp, 'archive', 'usage-ledger-2025-01.jsonl')));
    const remaining = fs.readFileSync(ledger, 'utf8').trim().split('\n');
    assert.equal(remaining.length, 1);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('W3-4 / S5: callRestHedged export is callable', () => {
  assert.equal(typeof callRestHedged, 'function');
});
