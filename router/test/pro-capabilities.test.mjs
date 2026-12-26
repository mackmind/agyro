// Tests for agyro v2.4 Phase 2: plan guardrails, Gemini Pro tools, health-aware
// routing, capabilities report (Pro-active + standalone), and ToS env hygiene.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { EventEmitter } from 'node:events';
import { fileURLToPath } from 'node:url';

import { loadConfig, selectRoutes } from '../config-loader.mjs';
import {
  recordUsageEvent,
  readLedgerEntries,
  computeRouteHealthMap,
  parseResetDelaySec,
  getRouteCooldown,
  clearAllCooldowns,
  computeExhaustedProviders,
} from '../usage-tracker.mjs';
import { callRest } from '../rest-client.mjs';
import {
  DEFAULT_PLAN_LIMITS,
  getPlanLimits,
  computePlanGuardrailsStatus,
  checkGuardrailAllow,
  detectOptionalServices,
} from '../plan-guardrails.mjs';
import {
  submitGeminiBatch,
  getGeminiBatchStatus,
  createGeminiCache,
  generateWithGeminiCache,
  deleteGeminiCache,
  runGeminiCliReadonly,
  recordColabCcuUsage,
} from '../gemini-pro-tools.mjs';
import { buildCapabilitiesReport } from '../capabilities.mjs';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const FIXTURE = loadConfig(path.join(HERE, 'fixtures', 'models.fixture.json'));

function mkTmp(prefix) {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

function rmTmp(dir) {
  try { fs.rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }); } catch { /* ignore */ }
}

function writeLines(p, entries) {
  fs.writeFileSync(p, entries.map((e) => JSON.stringify(e)).join('\n') + (entries.length ? '\n' : ''), 'utf8');
}

function appendLine(p, entry) {
  fs.appendFileSync(p, JSON.stringify(entry) + '\n', 'utf8');
}

function withEnv(vars, fn) {
  const saved = {};
  for (const k of Object.keys(vars)) {
    saved[k] = Object.prototype.hasOwnProperty.call(process.env, k) ? process.env[k] : undefined;
    if (vars[k] === undefined) delete process.env[k];
    else process.env[k] = vars[k];
  }
  const restore = () => {
    for (const k of Object.keys(vars)) {
      if (saved[k] === undefined) delete process.env[k];
      else process.env[k] = saved[k];
    }
  };
  try {
    const out = fn();
    if (out && typeof out.then === 'function') return out.finally(restore);
    restore();
    return out;
  } catch (e) {
    restore();
    throw e;
  }
}

function prevMonthIso(now) {
  const d = new Date(now);
  return new Date(d.getFullYear(), d.getMonth() - 1, 15).toISOString();
}

// ---------------------------------------------------------------------------

test('plan guardrails: combined $10/mo Google credit cap (interactive + 50% batch + cache + cloud) warn 80% / hard-block 100%', () => {
  const tmp = mkTmp('agyro-guard-credits-');
  const ledgerPath = path.join(tmp, 'usage-ledger.jsonl');
  try {
    const now = Date.now();
    const ts = new Date(now).toISOString();
    // $2.00 interactive + $1.50 * 0.5 batch + 1M cached @ $0.075/M + $2.00 Google Cloud = $4.825
    // Third-party aggregator serving a Gemini model must NOT count toward Google Pro credits
    writeLines(ledgerPath, [
      { ts, kind: 'delegate', routeId: 'dirac-gemini-4-helium', engine: 'dirac', model: 'gemini-4-helium', status: 'ok', costUsd: 2.0 },
      { ts, kind: 'delegate', routeId: 'rest-openrouter-gemini-free', engine: 'rest', model: 'google/gemini-4-helium:free', status: 'ok', costUsd: 5.0 },
      { ts, kind: 'delegate', routeId: 'opencode-gemini-free', engine: 'opencode', model: 'google/gemini-4-helium-free', status: 'ok', costUsd: 5.0 },
      { ts, kind: 'delegate', routeId: 'acp-openrouter-free', engine: 'commandcode', model: 'openrouter-byok/google/gemini-4-helium:free', status: 'ok', costUsd: 5.0 },
      { ts, kind: 'gemini_batch', routeId: 'gemini-batch', engine: 'gemini-batch', model: 'gemini-4-helium', status: 'ok', inputTokens: 1_000_000, outputTokens: 0 },
      { ts, kind: 'gemini_cache', routeId: 'gemini-cache', engine: 'gemini-cache', model: 'gemini-4-helium', status: 'ok', cachedTokens: 1_000_000 },
      { ts, kind: 'google_cloud', routeId: 'google-cloud', engine: 'google_cloud', status: 'ok', costUsd: 2.0 },
      { ts: prevMonthIso(now), kind: 'delegate', routeId: 'dirac-gemini-4-helium', engine: 'dirac', model: 'gemini-4-helium', status: 'ok', costUsd: 99 },
    ]);

    // getPlanLimits merges partial config over defaults without mutation
    const merged = getPlanLimits({ planLimits: { googleCredits: { monthlyLimitUsd: 25 } } });
    assert.equal(merged.googleCredits.monthlyLimitUsd, 25);
    assert.equal(merged.googleCredits.warnAtPct, 80);
    assert.equal(merged.geminiBatch.discountFactor, 0.5);
    assert.equal(DEFAULT_PLAN_LIMITS.googleCredits.monthlyLimitUsd, 10);

    let status = computePlanGuardrailsStatus(FIXTURE, { ledgerPath, now });
    assert.equal(status.googleCredits.calls, 4, 'previous-month event must be ignored');
    assert.ok(Math.abs(status.googleCredits.spentUsd - 4.825) < 1e-6, `expected $4.825, got ${status.googleCredits.spentUsd}`);
    assert.equal(status.googleCredits.limitUsd, 10);
    assert.equal(status.googleCredits.limitPln, 40);
    assert.ok(Math.abs(status.googleCredits.spentPln - status.googleCredits.spentUsd * 4) < 1e-6);
    assert.ok(Math.abs(status.googleCredits.remainingUsd - 5.175) < 1e-6);
    assert.equal(status.googleCredits.warn, false);
    assert.equal(status.googleCredits.blocked, false);
    let allow = checkGuardrailAllow('googleCredits', FIXTURE, { ledgerPath, now });
    assert.equal(allow.allowed, true);
    assert.equal(allow.status, 'ok');

    // +$3.50 -> $8.325 = 83.25% => warn
    appendLine(ledgerPath, { ts, kind: 'delegate', routeId: 'dirac-gemini-4-helium', engine: 'dirac', model: 'gemini-4-helium', status: 'ok', costUsd: 3.5 });
    status = computePlanGuardrailsStatus(FIXTURE, { ledgerPath, now });
    assert.ok(Math.abs(status.googleCredits.spentUsd - 8.325) < 1e-6);
    assert.equal(status.googleCredits.warn, true);
    assert.equal(status.googleCredits.blocked, false);
    allow = checkGuardrailAllow('googleCredits', FIXTURE, { ledgerPath, now });
    assert.equal(allow.status, 'warn');
    assert.equal(allow.allowed, true);
    assert.ok(Math.abs(allow.headroom - 1.675) < 1e-6);

    // Estimate pushes over the limit => hard block
    allow = checkGuardrailAllow('googleCredits', FIXTURE, { ledgerPath, now, estimatedCostUsd: 2.0 });
    assert.equal(allow.allowed, false);
    assert.equal(allow.status, 'blocked');
    assert.equal(allow.headroom, 0);

    // +$2.00 -> $10.325 = 103.25% => blocked
    appendLine(ledgerPath, { ts, kind: 'google_cloud', routeId: 'google-cloud', engine: 'google_cloud', status: 'ok', costUsd: 2.0 });
    status = computePlanGuardrailsStatus(FIXTURE, { ledgerPath, now });
    assert.ok(status.googleCredits.spentUsd > 10.3);
    assert.equal(status.googleCredits.warn, true);
    assert.equal(status.googleCredits.blocked, true);
    assert.equal(status.googleCredits.remainingUsd, 0);
    allow = checkGuardrailAllow('googleCredits', FIXTURE, { ledgerPath, now });
    assert.equal(allow.allowed, false);
    assert.equal(allow.status, 'blocked');
  } finally {
    rmTmp(tmp);
  }
});

test('plan guardrails: Gemini CLI rolling 24h cap (warn at 80%, block at 100%, old events ignored)', () => {
  const tmp = mkTmp('agyro-guard-cli-');
  const ledgerPath = path.join(tmp, 'usage-ledger.jsonl');
  try {
    const now = Date.now();
    const ts = new Date(now).toISOString();
    const oldTs = new Date(now - 25 * 3600 * 1000).toISOString();
    const cfg = { ...FIXTURE, planLimits: { geminiCli: { dailyLimit: 10 } } };

    const entries = [];
    for (let i = 0; i < 4; i++) entries.push({ ts, kind: 'gemini_cli', engine: 'gemini-cli', status: 'ok' });
    for (let i = 0; i < 4; i++) entries.push({ ts, kind: 'delegate', engine: 'gemini-cli', status: 'ok' });
    entries.push({ ts: oldTs, kind: 'gemini_cli', engine: 'gemini-cli', status: 'ok' });
    entries.push({ ts, kind: 'delegate', engine: 'dirac', model: 'gemini-4-helium', status: 'ok' });
    writeLines(ledgerPath, entries);

    let status = computePlanGuardrailsStatus(cfg, { ledgerPath, now });
    assert.equal(status.geminiCli.used24h, 8);
    assert.equal(status.geminiCli.dailyLimit, 10);
    assert.equal(status.geminiCli.remaining24h, 2);
    assert.equal(status.geminiCli.pct, 80);
    assert.equal(status.geminiCli.warn, true);
    assert.equal(status.geminiCli.blocked, false);
    assert.equal(status.geminiCli.enabled, true);
    let allow = checkGuardrailAllow('geminiCli', cfg, { ledgerPath, now });
    assert.equal(allow.allowed, true);
    assert.equal(allow.status, 'warn');
    assert.equal(allow.headroom, 2);

    appendLine(ledgerPath, { ts, kind: 'gemini_cli', engine: 'gemini-cli', status: 'ok' });
    appendLine(ledgerPath, { ts, kind: 'gemini_cli', engine: 'gemini-cli', status: 'ok' });
    status = computePlanGuardrailsStatus(cfg, { ledgerPath, now });
    assert.equal(status.geminiCli.used24h, 10);
    assert.equal(status.geminiCli.remaining24h, 0);
    assert.equal(status.geminiCli.blocked, true);
    allow = checkGuardrailAllow('geminiCli', cfg, { ledgerPath, now });
    assert.equal(allow.allowed, false);
    assert.equal(allow.status, 'blocked');

    const disabled = checkGuardrailAllow('geminiCli', { ...FIXTURE, planLimits: { geminiCli: { enabled: false } } }, { ledgerPath, now });
    assert.equal(disabled.allowed, false);
    assert.equal(disabled.status, 'disabled');
  } finally {
    rmTmp(tmp);
  }
});

test('plan guardrails: Colab Pro monthly CCU cap + recordColabCcuUsage hard-block', () => {
  const tmp = mkTmp('agyro-guard-colab-');
  const ledgerPath = path.join(tmp, 'usage-ledger.jsonl');
  const ledger2 = path.join(tmp, 'usage-ledger-2.jsonl');
  try {
    const now = Date.now();
    const ts = new Date(now).toISOString();
    const cfg = { ...FIXTURE, planLimits: { colabPro: { monthlyLimitCcu: 10 } } };
    writeLines(ledgerPath, [
      { ts, kind: 'colab_ccu', engine: 'colab-pro', model: 'T4', ccuUsed: 4 },
      { ts, kind: 'colab_ccu', engine: 'colab-pro', model: 'L4', ccuUsed: 4 },
      { ts: prevMonthIso(now), kind: 'colab_ccu', engine: 'colab-pro', model: 'A100', ccuUsed: 50 },
      { ts, kind: 'delegate', engine: 'dirac', model: 'gemini-4-helium', status: 'ok' },
    ]);

    let status = computePlanGuardrailsStatus(cfg, { ledgerPath, now });
    assert.equal(status.colabPro.usedCcu, 8);
    assert.equal(status.colabPro.limitCcu, 10);
    assert.equal(status.colabPro.remainingCcu, 2);
    assert.equal(status.colabPro.pct, 80);
    assert.equal(status.colabPro.warn, true);
    assert.equal(status.colabPro.blocked, false);
    assert.equal(status.colabPro.enabled, true);
    let allow = checkGuardrailAllow('colabPro', cfg, { ledgerPath, now });
    assert.equal(allow.allowed, true);
    assert.equal(allow.status, 'warn');
    assert.equal(allow.headroom, 2);

    allow = checkGuardrailAllow('colabPro', cfg, { ledgerPath, now, estimatedCcu: 4 });
    assert.equal(allow.allowed, false);
    assert.equal(allow.status, 'blocked');

    appendLine(ledgerPath, { ts, kind: 'colab_ccu', engine: 'colab-pro', model: 'T4', ccuUsed: 3 });
    status = computePlanGuardrailsStatus(cfg, { ledgerPath, now });
    assert.equal(status.colabPro.usedCcu, 11);
    assert.equal(status.colabPro.blocked, true);
    assert.equal(status.colabPro.remainingCcu, 0);

    // recordColabCcuUsage: 30 min T4 = 1.96 * 0.5 = 0.98 CCU, guidance always present
    const r1 = recordColabCcuUsage({ cfg, gpu: 'T4', minutes: 30, ledgerPath: ledger2 });
    assert.equal(r1.ok, true);
    assert.ok(Math.abs(r1.ccuUsed - 0.98) < 1e-9);
    assert.match(r1.guidance, /colab-mcp open_colab_browser_connection/);
    assert.equal(readLedgerEntries(ledger2).length, 1);
    assert.equal(readLedgerEntries(ledger2)[0].kind, 'colab_ccu');
    assert.equal(readLedgerEntries(ledger2)[0].engine, 'colab-pro');
    assert.equal(readLedgerEntries(ledger2)[0].model, 'T4');

    // Explicit CCU over the limit is refused and never written
    const r2 = recordColabCcuUsage({ cfg, gpu: 'A100', ccu: 100, ledgerPath: ledger2 });
    assert.equal(r2.ok, false);
    assert.equal(r2.blocked, true);
    assert.equal(r2.status, 'blocked');
    assert.match(r2.guidance, /colab-mcp open_colab_browser_connection/);
    assert.equal(readLedgerEntries(ledger2).length, 1, 'blocked CCU usage must not be appended');
  } finally {
    rmTmp(tmp);
  }
});

test('health-aware selectRoutes: checkKeys, enginesAvailable, degraded demotion, preferredModel & opt-out preserved', () => {
  const cfg = {
    acp: {},
    cascade: [
      { id: 'rest-meta', enabled: true, type: 'openai_chat', baseUrl: 'https://example.invalid/v1', apiKeyEnv: 'AGYRO_TEST_ABSENT_KEY', model: 'm1', tags: ['rest'] },
      { id: 'rest-ds', enabled: true, type: 'openai_chat', baseUrl: 'https://example.invalid/v1', apiKeyEnv: 'AGYRO_TEST_PRESENT_KEY', model: 'm2', tags: ['rest'] },
      { id: 'acp-cmd', enabled: true, type: 'acp', model: 'm3', tags: ['acp'] },
      { id: 'acp-open', enabled: true, type: 'acp', engine: 'opencode', model: 'm4', tags: ['acp'] },
    ],
    tiers: {
      coder: { routes: ['rest-meta', 'rest-ds', 'acp-cmd', 'acp-open'], fallbackTier: null },
    },
  };

  withEnv({ AGYRO_TEST_PRESENT_KEY: '1', AGYRO_TEST_ABSENT_KEY: undefined }, () => {
    // Default opt-out: identical order, no filtering
    assert.deepEqual(
      selectRoutes(cfg, { tier: 'coder', strictTier: true }).map((r) => r.id),
      ['rest-meta', 'rest-ds', 'acp-cmd', 'acp-open'],
    );

    // skip unset-key REST routes
    assert.deepEqual(
      selectRoutes(cfg, { tier: 'coder', strictTier: true, checkKeys: true }).map((r) => r.id),
      ['rest-ds', 'acp-cmd', 'acp-open'],
    );

    // skip unavailable ACP engines (default engine is commandcode)
    assert.deepEqual(
      selectRoutes(cfg, { tier: 'coder', strictTier: true, enginesAvailable: { opencode: false } }).map((r) => r.id),
      ['rest-meta', 'rest-ds', 'acp-cmd'],
    );
    assert.deepEqual(
      selectRoutes(cfg, { tier: 'coder', strictTier: true, checkKeys: true, enginesAvailable: { opencode: false, commandcode: false } }).map((r) => r.id),
      ['rest-ds'],
    );

    // demote degraded routes (stable sort)
    const healthStats = { 'acp-cmd': { calls: 3, ok: 0, okPct: 0, avgDurationMs: 50, consecutiveFailures: 3, degraded: true } };
    assert.deepEqual(
      selectRoutes(cfg, { tier: 'coder', strictTier: true, healthStats }).map((r) => r.id),
      ['rest-meta', 'rest-ds', 'acp-open', 'acp-cmd'],
    );

    // preferredModel preserves precedence even for a degraded route
    assert.equal(
      selectRoutes(cfg, { healthStats, preferredModel: 'acp-cmd' })[0].id,
      'acp-cmd',
    );
  });

  // computeRouteHealthMap
  const tmp = mkTmp('agyro-health-');
  const ledgerPath = path.join(tmp, 'usage-ledger.jsonl');
  try {
    const now = Date.now();
    const ev = (routeId, status, offsetMs, durationMs = 100) => ({
      ts: new Date(now + offsetMs).toISOString(), kind: 'delegate', routeId, status, durationMs,
    });
    writeLines(ledgerPath, [
      // r-flaky: 3 consecutive failures
      ev('r-flaky', 'error', -3000), ev('r-flaky', 'error', -2000), ev('r-flaky', 'error', -1000),
      // r-recover: 3 failures then ok => streak resets, 1/4 = 25% (not degraded)
      ev('r-recover', 'error', -4000), ev('r-recover', 'error', -3500), ev('r-recover', 'error', -3000), ev('r-recover', 'ok', -2500, 200),
      // r-lowpct: 6 calls, 1 ok (16.7%), trailing streak 2 (<3) => degraded via okPct rule
      ev('r-lowpct', 'error', -5500), ev('r-lowpct', 'error', -5000),
      ev('r-lowpct', 'error', -4500), ev('r-lowpct', 'ok', -4000), ev('r-lowpct', 'error', -3500), ev('r-lowpct', 'error', -3000),
      // outside 24h window
      ev('r-old', 'error', -30 * 3600 * 1000),
    ]);

    const map = computeRouteHealthMap({ ledgerPath, windowHours: 24, now });
    assert.equal(map['r-old'], undefined);
    assert.equal(map['r-flaky'].calls, 3);
    assert.equal(map['r-flaky'].ok, 0);
    assert.equal(map['r-flaky'].okPct, 0);
    assert.equal(map['r-flaky'].avgDurationMs, 100);
    assert.equal(map['r-flaky'].consecutiveFailures, 3);
    assert.equal(map['r-flaky'].degraded, true);

    assert.equal(map['r-recover'].calls, 4);
    assert.equal(map['r-recover'].ok, 1);
    assert.equal(map['r-recover'].okPct, 25);
    assert.equal(map['r-recover'].avgDurationMs, 125);
    assert.equal(map['r-recover'].consecutiveFailures, 0);
    assert.equal(map['r-recover'].degraded, false);

    assert.equal(map['r-lowpct'].calls, 6);
    assert.equal(map['r-lowpct'].ok, 1);
    assert.ok(map['r-lowpct'].okPct < 25);
    assert.equal(map['r-lowpct'].consecutiveFailures, 2);
    assert.equal(map['r-lowpct'].degraded, true);
  } finally {
    rmTmp(tmp);
  }
});

test('Gemini Batch & Cache against mock HTTP server: headers, 50% batch discount ledger, pre-flight refusal, unavailable key', async () => {
  const tmp = mkTmp('agyro-gemini-mock-');
  const ledgerPath = path.join(tmp, 'usage-ledger.jsonl');
  const blockedLedger = path.join(tmp, 'blocked-ledger.jsonl');
  const requests = [];

  const server = http.createServer((req, res) => {
    let body = '';
    req.on('data', (c) => { body += c; });
    req.on('end', () => {
      requests.push({ method: req.method, url: req.url, headers: req.headers, body });
      const send = (code, obj) => {
        res.writeHead(code, { 'content-type': 'application/json' });
        res.end(JSON.stringify(obj));
      };
      if (req.method === 'POST' && req.url === '/v1beta/models/gemini-4-helium:batchGenerateContent') {
        return send(200, { name: 'batches/batch-1' });
      }
      if (req.method === 'GET' && req.url === '/v1beta/batches/batch-1') {
        return send(200, { name: 'batches/batch-1', state: 'SUCCEEDED' });
      }
      if (req.method === 'POST' && req.url === '/v1beta/cachedContents') {
        return send(200, { name: 'cachedContents/cache-1', ttl: '1800s' });
      }
      if (req.method === 'POST' && req.url === '/v1beta/models/gemini-4-helium:generateContent') {
        return send(200, {
          candidates: [{ content: { parts: [{ text: 'hello cached' }] } }],
          usageMetadata: { promptTokenCount: 1000, cachedContentTokenCount: 600, candidatesTokenCount: 100 },
        });
      }
      if (req.method === 'DELETE' && req.url === '/v1beta/cachedContents/cache-1') {
        return send(200, {});
      }
      return send(404, { error: { message: 'not found' } });
    });
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const baseUrl = `http://127.0.0.1:${server.address().port}`;

  try {
    // --- GEMINI_API_KEY absent: clean unavailable, zero network calls ---
    await withEnv({ GEMINI_API_KEY: undefined }, async () => {
      const batch = await submitGeminiBatch({ cfg: FIXTURE, requests: [{ inputTokens: 100, outputTokens: 10 }], ledgerPath, baseUrl });
      assert.equal(batch.ok, false);
      assert.equal(batch.unavailable, true);
      assert.equal(batch.fallbackHint, 'Set GEMINI_API_KEY or use free/coder tier routes via delegate_smart_task.');
      const cache = await createGeminiCache({ cfg: FIXTURE, contents: [], ledgerPath, baseUrl });
      assert.equal(cache.ok, false);
      assert.equal(cache.unavailable, true);
      assert.equal(requests.length, 0);
    });

    await withEnv({ GEMINI_API_KEY: 'test-gemini-key' }, async () => {
      // --- Pre-flight budget refusal: $0.75 estimate > $0.50 limit ---
      const blockedCfg = { ...FIXTURE, planLimits: { googleCredits: { monthlyLimitUsd: 0.5 } } };
      const refused = await submitGeminiBatch({
        cfg: blockedCfg,
        requests: [{ inputTokens: 1_000_000, outputTokens: 0 }],
        ledgerPath: blockedLedger,
        baseUrl,
      });
      assert.equal(refused.ok, false);
      assert.equal(refused.blocked, true);
      assert.equal(refused.status, 'blocked');
      assert.ok(refused.estimatedCostUsd > 0.7 && refused.estimatedCostUsd < 0.8, `expected ~$0.75, got ${refused.estimatedCostUsd}`);
      assert.equal(requests.length, 0, 'blocked pre-flight must not call the API');
      assert.equal(readLedgerEntries(blockedLedger).length, 0, 'blocked pre-flight must not record ledger');

      // --- Batch success: header + 50% discount ledger ---
      const batch = await submitGeminiBatch({
        cfg: FIXTURE,
        model: 'gemini-4-helium',
        requests: [{ inputTokens: 1_000_000, outputTokens: 0 }],
        ledgerPath,
        baseUrl,
      });
      assert.equal(batch.ok, true);
      assert.equal(batch.name, 'batches/batch-1');
      assert.ok(Math.abs(batch.costUsd - 0.75) < 1e-6, `expected $0.75, got ${batch.costUsd}`);
      assert.equal(requests.length, 1);
      const batchReq = requests[0];
      assert.equal(batchReq.method, 'POST');
      assert.equal(batchReq.url, '/v1beta/models/gemini-4-helium:batchGenerateContent');
      assert.equal(batchReq.headers['x-goog-api-key'], 'test-gemini-key');
      assert.match(batchReq.headers['content-type'], /application\/json/);
      assert.equal(JSON.parse(batchReq.body).requests.length, 1);

      const entriesAfterBatch = readLedgerEntries(ledgerPath);
      assert.equal(entriesAfterBatch.length, 1);
      const ev = entriesAfterBatch[0];
      assert.equal(ev.kind, 'gemini_batch');
      assert.equal(ev.engine, 'gemini-batch');
      assert.equal(ev.model, 'gemini-4-helium');
      assert.equal(ev.inputTokens, 1_000_000);
      assert.equal(ev.outputTokens, 0);
      assert.ok(Math.abs(ev.costUsd - 0.75) < 1e-6);
      assert.equal(ev.savedAgyTurn, true);

      // --- Batch status GET ---
      const st = await getGeminiBatchStatus({ name: 'batches/batch-1', baseUrl });
      assert.equal(st.ok, true);
      assert.equal(st.data.state, 'SUCCEEDED');
      assert.equal(requests[1].method, 'GET');
      assert.equal(requests[1].url, '/v1beta/batches/batch-1');
      assert.equal(requests[1].headers['x-goog-api-key'], 'test-gemini-key');

      // --- Cache create: TTL clamped to max 7200s, header set ---
      const created = await createGeminiCache({
        cfg: FIXTURE,
        model: 'gemini-4-helium',
        contents: [{ role: 'user', parts: [{ text: 'big context' }] }],
        systemInstruction: { parts: [{ text: 'sys' }] },
        ttlSeconds: 999999,
        displayName: 'test-cache',
        ledgerPath,
        baseUrl,
      });
      assert.equal(created.ok, true);
      assert.equal(created.name, 'cachedContents/cache-1');
      assert.equal(created.ttlSeconds, 7200);
      const cacheReq = requests[2];
      assert.equal(cacheReq.method, 'POST');
      assert.equal(cacheReq.url, '/v1beta/cachedContents');
      assert.equal(cacheReq.headers['x-goog-api-key'], 'test-gemini-key');
      const cacheBody = JSON.parse(cacheReq.body);
      assert.equal(cacheBody.ttl, '7200s');
      assert.equal(cacheBody.model, 'models/gemini-4-helium');
      assert.equal(cacheBody.displayName, 'test-cache');

      // --- Cache generate: cachedTokens ledger + x-goog-api-key ---
      const gen = await generateWithGeminiCache({
        cfg: FIXTURE,
        model: 'gemini-4-helium',
        cachedContent: 'cachedContents/cache-1',
        prompt: 'question about cached doc',
        ledgerPath,
        baseUrl,
      });
      assert.equal(gen.ok, true);
      assert.equal(gen.text, 'hello cached');
      assert.equal(gen.cachedTokens, 600);
      const genReq = requests[3];
      assert.equal(genReq.url, '/v1beta/models/gemini-4-helium:generateContent');
      assert.equal(genReq.headers['x-goog-api-key'], 'test-gemini-key');
      assert.equal(JSON.parse(genReq.body).cachedContent, 'cachedContents/cache-1');

      const entriesAfterGen = readLedgerEntries(ledgerPath);
      assert.equal(entriesAfterGen.length, 2);
      const cacheEv = entriesAfterGen[1];
      assert.equal(cacheEv.kind, 'gemini_cache');
      assert.equal(cacheEv.engine, 'gemini-cache');
      assert.equal(cacheEv.cachedTokens, 600);
      assert.equal(cacheEv.savedAgyTurn, true);
      assert.ok(cacheEv.costUsd > 0);

      // --- Cache delete DELETE ---
      const del = await deleteGeminiCache({ name: 'cachedContents/cache-1', baseUrl });
      assert.equal(del.ok, true);
      assert.equal(del.deleted, true);
      assert.equal(requests[4].method, 'DELETE');
      assert.equal(requests[4].url, '/v1beta/cachedContents/cache-1');
      assert.equal(requests[4].headers['x-goog-api-key'], 'test-gemini-key');
    });
  } finally {
    await new Promise((resolve) => server.close(resolve));
    rmTmp(tmp);
  }
});

test('buildCapabilitiesReport: valid routing matrix in Pro-active, standalone, and budget-blocked modes', () => {
  const tmp = mkTmp('agyro-caps-');
  const ledgerPath = path.join(tmp, 'usage-ledger.jsonl');
  const blockedLedger = path.join(tmp, 'blocked-ledger.jsonl');
  const matrixKeys = [
    'quick_edit', 'multi_file_code', 'deep_architecture', 'bulk_batch_audit',
    'large_context_cached_qa', 'readonly_code_qa', 'vision_multimodal',
    'code_review', 'gpu_ml_compute',
  ];
  const proServices = {
    geminiApiKey: true, geminiCli: true, gcloud: true, firebase: false,
    gitleaks: false, mnemon: false, colabMcp: true,
  };
  const noneServices = {
    geminiApiKey: false, geminiCli: false, gcloud: false, firebase: false,
    gitleaks: false, mnemon: false, colabMcp: false,
  };
  try {
    const now = Date.now();

    // --- Pro-active ---
    const pro = buildCapabilitiesReport(FIXTURE, { ledgerPath, optionalServices: proServices, now });
    assert.equal(pro.summary.proMode, 'active');
    for (const cap of ['gemini_batch', 'gemini_cache', 'gemini_cli', 'colab_pro', 'cloud_deploy']) {
      assert.equal(pro.proCapabilities[cap].available, true, `${cap} should be available in Pro-active mode`);
    }
    assert.equal(pro.proCapabilities.jules.status, 'deprecated');
    assert.match(pro.proCapabilities.jules.note, /December 31, 2026/);
    for (const key of matrixKeys) {
      assert.ok(pro.routingMatrix[key], `missing routingMatrix.${key}`);
      assert.equal(typeof pro.routingMatrix[key].primary, 'string');
      assert.equal(typeof pro.routingMatrix[key].fallback, 'string');
      assert.ok(pro.routingMatrix[key].primary.length > 0);
      assert.ok(pro.routingMatrix[key].fallback.length > 0);
    }
    assert.match(pro.routingMatrix.bulk_batch_audit.primary, /gemini_batch/);
    assert.match(pro.routingMatrix.large_context_cached_qa.primary, /gemini_cache/);
    assert.match(pro.routingMatrix.readonly_code_qa.primary, /gemini_cli/);
    assert.match(pro.routingMatrix.gpu_ml_compute.primary, /colab/i);
    assert.match(pro.markdown, /active/);
    assert.match(pro.markdown, /Jules/);

    // --- Standalone (no Pro keys/CLIs, zero errors) ---
    const standalone = buildCapabilitiesReport(FIXTURE, { ledgerPath, optionalServices: noneServices, now });
    assert.equal(standalone.summary.proMode, 'standalone');
    for (const cap of ['gemini_batch', 'gemini_cache', 'gemini_cli', 'colab_pro', 'cloud_deploy']) {
      assert.equal(standalone.proCapabilities[cap].available, false, `${cap} must be unavailable in standalone mode`);
    }
    assert.equal(standalone.proCapabilities.jules.status, 'deprecated');
    for (const key of matrixKeys) {
      assert.ok(standalone.routingMatrix[key], `missing routingMatrix.${key} in standalone`);
      assert.equal(typeof standalone.routingMatrix[key].primary, 'string');
      assert.equal(typeof standalone.routingMatrix[key].fallback, 'string');
      assert.ok(standalone.routingMatrix[key].primary.length > 0);
      assert.ok(standalone.routingMatrix[key].fallback.length > 0);
    }
    assert.doesNotMatch(standalone.routingMatrix.bulk_batch_audit.primary, /gemini_batch/);
    assert.doesNotMatch(standalone.routingMatrix.large_context_cached_qa.primary, /gemini_cache/);
    assert.doesNotMatch(standalone.routingMatrix.readonly_code_qa.primary, /gemini_cli/);
    assert.doesNotMatch(standalone.routingMatrix.gpu_ml_compute.primary, /colab_pro/);
    assert.match(standalone.markdown, /standalone/);

    // --- Partial mode ---
    const partial = buildCapabilitiesReport(FIXTURE, {
      ledgerPath,
      optionalServices: { ...noneServices, geminiApiKey: true },
      now,
    });
    assert.equal(partial.summary.proMode, 'partial');

    // --- Budget-blocked Pro ---
    writeLines(blockedLedger, [
      { ts: new Date(now).toISOString(), kind: 'google_cloud', routeId: 'google-cloud', engine: 'google_cloud', status: 'ok', costUsd: 20 },
    ]);
    const blocked = buildCapabilitiesReport(FIXTURE, { ledgerPath: blockedLedger, optionalServices: proServices, now });
    assert.equal(blocked.planGuardrails.googleCredits.blocked, true);
    assert.equal(blocked.proCapabilities.gemini_batch.available, false);
    assert.equal(blocked.proCapabilities.gemini_cache.available, false);
    assert.doesNotMatch(blocked.routingMatrix.bulk_batch_audit.primary, /gemini_batch/);
    assert.doesNotMatch(blocked.routingMatrix.large_context_cached_qa.primary, /gemini_cache/);
    for (const key of matrixKeys) {
      assert.ok(blocked.routingMatrix[key].primary.length > 0);
      assert.ok(blocked.routingMatrix[key].fallback.length > 0);
    }

    // --- detectOptionalServices shape (never throws) ---
    const detected = detectOptionalServices({}, { force: true });
    for (const key of ['geminiApiKey', 'geminiCli', 'gcloud', 'firebase', 'gitleaks', 'mnemon', 'colabMcp']) {
      assert.equal(typeof detected[key], 'boolean', `${key} must be boolean`);
    }
  } finally {
    rmTmp(tmp);
  }
});

test('ToS: runGeminiCliReadonly strips ANTIGRAVITY_*/GOOGLE_APPLICATION_CREDENTIALS, parses JSON, records ledger, respects guardrail & availability', async () => {
  const tmp = mkTmp('agyro-cli-tos-');
  const ledgerPath = path.join(tmp, 'usage-ledger.jsonl');
  try {
    await withEnv({
      ANTIGRAVITY_CSRF_TOKEN: 'ag-secret-token',
      ANTIGRAVITY_API_KEY: 'ag-secret-key',
      GOOGLE_APPLICATION_CREDENTIALS: 'C:/secret-adc.json',
    }, async () => {
      const cfg = {
        acp: {},
        budgets: FIXTURE.budgets,
        planLimits: { geminiCli: { dailyLimit: 2 } },
        cascade: [],
        tiers: {},
      };

      let captured = null;
      const spawnImpl = (cmd, args, opts) => {
        captured = { cmd, args, opts };
        const child = new EventEmitter();
        child.stdout = new EventEmitter();
        child.stderr = new EventEmitter();
        child.kill = () => {};
        setImmediate(() => {
          child.stdout.emit('data', Buffer.from(JSON.stringify({ response: 'pong', stats: { tokens: 7 } })));
          child.emit('close', 0);
        });
        return child;
      };

      const res = await runGeminiCliReadonly({
        cfg, prompt: 'say hi', cwd: tmp, timeoutMs: 5000, ledgerPath, spawnImpl,
      });
      assert.equal(res.ok, true);
      assert.equal(res.text, 'pong');
      assert.deepEqual(res.stats, { tokens: 7 });
      assert.deepEqual(captured.args, ['-p', 'say hi', '--output-format', 'json']);
      assert.equal(captured.opts.windowsHide, true);
      assert.equal(captured.opts.cwd, tmp);
      const envKeys = Object.keys(captured.opts.env || {});
      assert.equal(envKeys.some((k) => k.toUpperCase().startsWith('ANTIGRAVITY_')), false, 'ANTIGRAVITY_* must never reach gemini CLI');
      assert.equal(envKeys.some((k) => k.toUpperCase() === 'GOOGLE_APPLICATION_CREDENTIALS'), false, 'ADC credentials must never reach gemini CLI');

      const entries = readLedgerEntries(ledgerPath);
      assert.equal(entries.length, 1);
      assert.equal(entries[0].kind, 'gemini_cli');
      assert.equal(entries[0].engine, 'gemini-cli');
      assert.equal(entries[0].savedAgyTurn, true);

      // Binary missing -> unavailable, no ledger entry
      const enoentSpawn = () => {
        const child = new EventEmitter();
        child.stdout = new EventEmitter();
        child.stderr = new EventEmitter();
        child.kill = () => {};
        setImmediate(() => {
          const err = new Error('spawn gemini ENOENT');
          err.code = 'ENOENT';
          child.emit('error', err);
        });
        return child;
      };
      const unavailable = await runGeminiCliReadonly({ cfg, prompt: 'x', cwd: tmp, timeoutMs: 5000, ledgerPath, spawnImpl: enoentSpawn });
      assert.equal(unavailable.ok, false);
      assert.equal(unavailable.unavailable, true);
      assert.ok(unavailable.fallbackHint);
      assert.equal(readLedgerEntries(ledgerPath).length, 1, 'unavailable spawn must not record ledger');

      // Add a second call (dailyLimit 2) => 2/2 blocked => spawn must not run
      recordUsageEvent({
        kind: 'gemini_cli', routeId: 'gemini-cli', engine: 'gemini-cli', model: 'gemini-cli',
        status: 'ok', savedAgyTurn: true,
      }, { ledgerPath, skipCooldown: true });

      let spawnCalls = 0;
      const countingSpawn = (...args) => { spawnCalls++; return enoentSpawn(...args); };
      const blocked = await runGeminiCliReadonly({ cfg, prompt: 'x', cwd: tmp, timeoutMs: 5000, ledgerPath, spawnImpl: countingSpawn });
      assert.equal(blocked.ok, false);
      assert.equal(blocked.blocked, true);
      assert.equal(blocked.status, 'blocked');
      assert.equal(spawnCalls, 0, 'blocked guardrail must prevent spawning gemini CLI');
    });
  } finally {
    rmTmp(tmp);
  }
});

test('v2.4.1 rate-limit headers: parseResetDelaySec, callRest capture & proactive cooldown on HTTP 200 remaining=0', async () => {
  const now = 1_760_000_000_000;
  assert.equal(parseResetDelaySec({ 'retry-after': '45' }, now), 45);
  assert.equal(parseResetDelaySec({ 'x-ratelimit-reset-requests': '1m15s' }, now), 75);
  assert.equal(parseResetDelaySec({ 'x-ratelimit-reset': '500ms' }, now), 5); // clamped [5, 300]
  assert.equal(parseResetDelaySec({ 'ratelimit-reset': '9999' }, now), 300); // clamped [5, 300]
  assert.equal(parseResetDelaySec({ 'x-ratelimit-reset': String(Math.floor(now / 1000) + 42) }, now), 42);
  assert.equal(parseResetDelaySec({ 'ratelimit-reset': String(now + 88_000) }, now), 88);
  assert.equal(parseResetDelaySec({ 'retry-after': new Date(now + 37_000).toUTCString() }, now), 37);
  assert.equal(parseResetDelaySec({ 'retry-after': 'garbage-value' }, now), null);
  assert.equal(parseResetDelaySec(null, now), null);

  const tmp = mkTmp('agyro-proactive-rl-');
  const ledgerPath = path.join(tmp, 'usage-ledger.jsonl');
  const cooldownsPath = path.join(tmp, 'cooldowns.json');

  const server = http.createServer((req, res) => {
    res.writeHead(200, {
      'content-type': 'application/json',
      'x-ratelimit-remaining-requests': '0',
      'x-ratelimit-reset': '25',
      'ratelimit-remaining': '0',
      'ratelimit-reset': '25',
      'ratelimit-limit': '60',
    });
    res.end(JSON.stringify({ choices: [{ message: { content: 'ok-header-test' } }] }));
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const baseUrl = `http://127.0.0.1:${server.address().port}`;

  try {
    await withEnv({ AGYRO_TEST_RL_KEY: 'test-rl-key', AGYRO_COOLDOWNS: cooldownsPath }, async () => {
      const r = await callRest({
        route: { baseUrl, apiKeyEnv: 'AGYRO_TEST_RL_KEY', model: 'm' },
        task: 'hi',
        cwd: tmp,
        filePaths: [],
      });
      assert.equal(r.ok, true);
      assert.equal(r.rateLimitHeaders['x-ratelimit-reset'], '25');
      assert.equal(r.rateLimitHeaders['ratelimit-remaining'], '0');
      assert.equal(r.rateLimitHeaders['ratelimit-reset'], '25');
      assert.equal(r.rateLimitHeaders['ratelimit-limit'], '60');

      clearAllCooldowns();
      recordUsageEvent({
        kind: 'delegate',
        routeId: 'rest-test-rl',
        engine: 'rest',
        model: 'm',
        status: 'ok',
        rateLimitHeaders: r.rateLimitHeaders,
      }, { ledgerPath });
      const cd = getRouteCooldown('rest-test-rl');
      assert.ok(cd, 'proactive cooldown must be set on HTTP 200 with remaining=0');
      assert.equal(cd.kind, 'rate_limit_proactive');
      assert.match(cd.reason, /remaining=0/);
      assert.ok(cd.remainingSec >= 20 && cd.remainingSec <= 30, `expected ~25s, got ${cd.remainingSec}`);

      // Next OK call with remaining > 0 clears the proactive cooldown
      recordUsageEvent({
        kind: 'delegate',
        routeId: 'rest-test-rl',
        engine: 'rest',
        model: 'm',
        status: 'ok',
        rateLimitHeaders: { 'x-ratelimit-remaining-requests': '5' },
      }, { ledgerPath });
      assert.equal(getRouteCooldown('rest-test-rl'), null);

      // 429 rate_limit uses parseResetDelaySec (e.g. 12s)
      recordUsageEvent({
        kind: 'delegate',
        routeId: 'rest-test-rl',
        engine: 'rest',
        model: 'm',
        status: 'error',
        limitKind: 'rate_limit',
        rateLimitHeaders: { 'x-ratelimit-reset': '12s' },
      }, { ledgerPath });
      const cd429 = getRouteCooldown('rest-test-rl');
      assert.equal(cd429.kind, 'rate_limit');
      assert.ok(cd429.remainingSec >= 10 && cd429.remainingSec <= 13, `expected ~12s, got ${cd429.remainingSec}`);
    });
  } finally {
    await new Promise((resolve) => server.close(resolve));
    rmTmp(tmp);
  }
});

test('v2.4.1 OpenRouter :free guardrails: 20 RPM & 50/day default, auto-raised to 1000/day when totalCredits >= 10', () => {
  const tmp = mkTmp('agyro-or-free-');
  const ledgerPath = path.join(tmp, 'usage-ledger.jsonl');
  try {
    const now = Date.now();
    const entries = [];
    // 20 calls within last 60s -> hits RPM=20 limit
    for (let i = 0; i < 20; i++) {
      entries.push({
        ts: new Date(now - i * 1000).toISOString(),
        kind: 'delegate',
        routeId: 'rest-openrouter-nemotron-3.5-lightning-free',
        engine: 'rest',
        model: 'nvidia/nemotron-3.5-lightning:free',
        status: 'ok',
      });
    }
    // Plus a non-OpenRouter free event that must NOT be counted
    entries.push({
      ts: new Date(now - 500).toISOString(),
      kind: 'delegate',
      routeId: 'opencode-hy4-flash-free',
      engine: 'opencode',
      model: 'opencode/hy4-flash-free',
      status: 'ok',
    });
    writeLines(ledgerPath, entries);

    let st = computePlanGuardrailsStatus(FIXTURE, { ledgerPath, now });
    assert.equal(st.openrouterFree.used1m, 20);
    assert.equal(st.openrouterFree.rpmLimit, 20);
    assert.equal(st.openrouterFree.remaining1m, 0);
    assert.equal(st.openrouterFree.used24h, 20);
    assert.equal(st.openrouterFree.dailyLimit, 50);
    assert.equal(st.openrouterFree.blocked, true);
    assert.equal(st.openrouterFree.blockedBy, 'rpm');
    let allow = checkGuardrailAllow('openrouterFree', FIXTURE, { ledgerPath, now });
    assert.equal(allow.allowed, false);
    assert.equal(allow.status, 'blocked');

    // Spread 50 calls across 24h (outside 60s window) -> hits default 50/day RPD
    const dailyEntries = [];
    for (let i = 0; i < 50; i++) {
      dailyEntries.push({
        ts: new Date(now - (120 + i * 60) * 1000).toISOString(),
        kind: 'delegate',
        routeId: 'acp-openrouter-free',
        engine: 'commandcode',
        model: 'openrouter-byok/openrouter/free',
        status: 'ok',
      });
    }
    writeLines(ledgerPath, dailyEntries);

    st = computePlanGuardrailsStatus(FIXTURE, { ledgerPath, now });
    assert.equal(st.openrouterFree.used1m, 0);
    assert.equal(st.openrouterFree.used24h, 50);
    assert.equal(st.openrouterFree.dailyLimit, 50);
    assert.equal(st.openrouterFree.blocked, true);
    assert.equal(st.openrouterFree.blockedBy, 'daily');

    // With OpenRouter totalCredits >= 10, effectiveDailyLimit auto-raises to 1000
    const paidAccountBalances = { providers: { openrouter: { ok: true, totalCredits: 12.5, remainingCredits: 10.0 } } };
    st = computePlanGuardrailsStatus(FIXTURE, { ledgerPath, now, externalBalances: paidAccountBalances });
    assert.equal(st.openrouterFree.dailyLimit, 1000);
    assert.equal(st.openrouterFree.remaining24h, 950);
    assert.equal(st.openrouterFree.blocked, false);
    assert.equal(st.openrouterFree.blockedBy, null);
    allow = checkGuardrailAllow('openrouterFree', FIXTURE, { ledgerPath, now, externalBalances: paidAccountBalances });
    assert.equal(allow.allowed, true);
    assert.equal(allow.status, 'ok');
    assert.equal(allow.headroom, 20);
  } finally {
    rmTmp(tmp);
  }
});

test('v2.4.1 computeExhaustedProviders + selectRoutes({ exhaustedProviders }) + capabilities providerLimits', () => {
  const balances = {
    fetchedAt: '2026-12-26T00:00:00.000Z',
    providers: {
      deepseek: { ok: true, isAvailable: false, balances: [{ currency: 'USD', total: '0.00' }] },
      siliconflow: { ok: true, balance: '0', totalBalance: '0.00' },
      openrouter: { ok: true, limitRemaining: 0, remainingCredits: 0, totalCredits: 5, isFreeTier: false },
    },
  };
  const guardrails = { openrouterFree: { blocked: true, blockedBy: 'daily', used1m: 0, rpmLimit: 20, used24h: 50, dailyLimit: 50, pct: 100 } };

  const exhausted = computeExhaustedProviders(balances, guardrails);
  assert.ok(exhausted.deepseek);
  assert.ok(exhausted.siliconflow);
  assert.ok(exhausted.openrouter_key_exhausted);
  assert.ok(exhausted.openrouter_paid);
  assert.ok(exhausted.openrouter_free);

  // Also test openrouter_paid when limitRemaining is null but remainingCredits <= 0 & !isFreeTier
  const paidOnlyExhausted = computeExhaustedProviders({
    providers: { openrouter: { ok: true, limitRemaining: null, remainingCredits: 0, isFreeTier: false } },
  }, { openrouterFree: { blocked: false } });
  assert.equal(paidOnlyExhausted.openrouter_key_exhausted, undefined);
  assert.ok(paidOnlyExhausted.openrouter_paid);
  assert.equal(paidOnlyExhausted.openrouter_free, undefined);

  const cfg = {
    acp: {},
    cascade: [
      { id: 'rest-deepseek-v4.1-flash', enabled: true, type: 'openai_chat', baseUrl: 'https://api.deepseek.com/v1', apiKeyEnv: 'DEEPSEEK_API_KEY', model: 'deepseek-flash' },
      { id: 'acp-deepseek-v4.1-flash', enabled: true, type: 'acp', model: 'deepseek-direct/deepseek-flash' },
      { id: 'opencode-deepseek-v4.1-flash-free', enabled: true, type: 'acp', engine: 'opencode', model: 'opencode/deepseek-v4.1-flash-free' },
      { id: 'perch-deepseek-v4.1-flash', enabled: true, type: 'acp', engine: 'perch', model: 'deepseek-v4.1-flash-1017' },
      { id: 'rest-siliconflow-deepseek-v4.1-flash', enabled: true, type: 'openai_chat', baseUrl: 'https://api.siliconflow.com/v1', apiKeyEnv: 'SILICONFLOW_API_KEY', model: 'deepseek-ai/DeepSeek-V4.1-Flash' },
      { id: 'rest-openrouter-free', enabled: true, type: 'openai_chat', baseUrl: 'https://openrouter.ai/api/v1', apiKeyEnv: 'OPENROUTER_API_KEY', model: 'openrouter/free' },
      { id: 'rest-openrouter-paid', enabled: true, type: 'openai_chat', baseUrl: 'https://openrouter.ai/api/v1', apiKeyEnv: 'OPENROUTER_API_KEY', model: 'anthropic/claude-3.5-sonnet' },
      { id: 'acp-openrouter-free', enabled: true, type: 'acp', model: 'openrouter-byok/openrouter/free' },
    ],
    tiers: {},
  };

  // Without exhaustedProviders -> all 8 routes kept
  assert.equal(selectRoutes(cfg).length, 8);

  // With exhaustedProviders -> skips direct DeepSeek, SiliconFlow, and OpenRouter, preserves OpenCode & Perch DeepSeek
  const filtered = selectRoutes(cfg, { exhaustedProviders: exhausted }).map((r) => r.id);
  assert.deepEqual(filtered, ['opencode-deepseek-v4.1-flash-free', 'perch-deepseek-v4.1-flash']);

  // Selective openrouter_paid only keeps :free OpenRouter routes
  const paidOnlyFiltered = selectRoutes(cfg, { exhaustedProviders: paidOnlyExhausted }).map((r) => r.id);
  assert.ok(paidOnlyFiltered.includes('rest-openrouter-free'));
  assert.ok(paidOnlyFiltered.includes('acp-openrouter-free'));
  assert.equal(paidOnlyFiltered.includes('rest-openrouter-paid'), false);

  // Explicit preferredModel bypasses exhaustedProviders gating
  const preferred = selectRoutes(cfg, { preferredModel: 'rest-deepseek-v4.1-flash', strict: true, exhaustedProviders: exhausted });
  assert.deepEqual(preferred.map((r) => r.id), ['rest-deepseek-v4.1-flash']);

  // buildCapabilitiesReport includes providerLimits JSON & Markdown summary
  const tmp = mkTmp('agyro-caps-pl-');
  const ledgerPath = path.join(tmp, 'usage-ledger.jsonl');
  try {
    const rep = buildCapabilitiesReport(FIXTURE, { ledgerPath, externalBalances: balances });
    assert.ok(rep.providerLimits);
    assert.equal(rep.providerLimits.deepseek.isAvailable, false);
    assert.equal(rep.providerLimits.siliconflow.totalBalance, '0.00');
    assert.equal(rep.providerLimits.openrouter.credits.remainingCredits, 0);
    assert.equal(rep.providerLimits.openrouter.free.rpmLimit, 20);
    assert.ok(rep.providerLimits.exhaustedProviders.deepseek);
    assert.match(rep.markdown, /## Provider limits/);
    assert.match(rep.markdown, /DeepSeek/);
    assert.match(rep.markdown, /OpenRouter/);
    assert.match(rep.markdown, /SiliconFlow/);
  } finally {
    rmTmp(tmp);
  }
});
