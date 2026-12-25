// Comprehensive unit & regression tests for smart-hybrid-router v2.2:
// B1-B4 (streaming JSON, read-only ACP, diff-reviewer preferredModel ACP, auth_expired clear_cooldown),
// S1-S4 (isolated ledger, 400 retry order, secret gate lossless dedup, cooldown skipping),
// T0.1-T4.2 (real mnemon.exe --data-dir, perch-acp-shim error path, remove_route tier pruning,
// Python/JS mapped tests, runAcp mcpServers fail-open retry, sameFamilyFallback).
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { execFileSync, spawn, spawnSync } from 'node:child_process';
import { fileURLToPath, pathToFileURL } from 'node:url';

import { loadConfig, selectRoutes, routeFamily, classifyLimit, isConfidentialUnsafe, buildSanitizedEnv, secretValuesForConfig, redactSecrets, resolveAcpEngine } from '../config-loader.mjs';
import { callRest } from '../rest-client.mjs';
import { runAcp, cancelPausedSession, pausedSessions, probeAcpHandshake } from '../acp-client.mjs';
import { buildRecallQuery, extractMemoryCandidates, resolveMnemonBin } from '../memory-bridge.mjs';
import { scanTextForSecrets, runSecretGate, runQualityGate, findNearestManifestRoots } from '../quality-gate.mjs';
import { buildReviewPrompt, parseReviewResponse, runDiffReview } from '../diff-reviewer.mjs';
import { recordUsageEvent, readUsageSummary, getRouteCooldown, clearRouteCooldown, clearAllCooldowns, formatUsageMarkdown, computeMonthlyBudgetStatus } from '../usage-tracker.mjs';
import { MCP_PROFILES } from '../mcp-profiles.mjs';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, '..');
const AGENTS_DIR = process.env.SMART_ROUTER_AGENTS_DIR || path.join(os.homedir(), '.agents');
const SAFETY_RULES_PATH = path.join(AGENTS_DIR, 'tools', 'safety-rules.mjs');
const CFG = loadConfig(path.join(ROOT, 'models.example.json'));

test('tiers: selection, fallback chain, confidentialOnly, cooldown skipping', () => {
  const routine = selectRoutes(CFG, { tier: 'routine', strictTier: true });
  assert.ok(routine.length >= 3);
  assert.equal(routine[0].id, 'opencode-hy4-flash-free');

  const mmAuto = selectRoutes(CFG, { tier: 'auto', hasImages: true, strictTier: true });
  assert.equal(mmAuto[0].id, 'opencode-nemotron-3.5-super-vl-free');

  const advConf = selectRoutes(CFG, { tier: 'advanced', strictTier: true, confidentialOnly: true });
  assert.ok(!advConf.some((r) => isConfidentialUnsafe(r)));
  assert.ok(!advConf.some((r) => r.id === 'opencode-iceman-free'));

  const cdRoutes = selectRoutes(CFG, {
    tier: 'reviewer',
    excludeFamily: 'deepseek',
    cooldowns: {
      'rest-muse-spark-1.3': { kind: 'quota', remainingSec: 1200 },
      'rest-longcat-2.5': { kind: 'auth_expired', remainingSec: null },
    },
  });
  assert.ok(!cdRoutes.some((r) => r.id === 'rest-muse-spark-1.3'));
  assert.ok(!cdRoutes.some((r) => r.id === 'rest-longcat-2.5'));
  assert.ok(cdRoutes.every((r) => routeFamily(r) !== 'deepseek'));

  // Retired routes must be gone from the cascade entirely.
  assert.ok(!CFG.cascade.some((r) => /contributor|savant|tinsel|perch-promo-ember|laguna|flint-v1\.0/.test(r.id)));

  const coderIds = selectRoutes(CFG, { tier: 'coder', strictTier: true }).map((r) => r.id);
  for (const id of ['acp-muse-ember-1.1', 'rest-muse-ember-1.1', 'opencode-deepseek-v4.1-flash-free', 'opencode-muse-ember-1.1-free', 'opencode-mimo-v2.6-flash-free', 'opencode-flint-v1.1-free']) {
    assert.ok(coderIds.includes(id), `coder tier must include ${id}`);
  }

  const routineIds = selectRoutes(CFG, { tier: 'routine', strictTier: true }).map((r) => r.id);
  for (const id of ['opencode-hy4-flash-free', 'opencode-mimo-v2.6-flash-free', 'opencode-flint-v1.1-free', 'rest-openrouter-nemotron-3.5-lightning-free']) {
    assert.ok(routineIds.includes(id), `routine tier must include ${id}`);
  }
});

test('T0.2: Perch error prefix & real perch-acp-shim doc.ok===false -> auth_expired', async () => {
  assert.equal(classifyLimit('Perch CLI 2.4.134 · Not signed in. Run `perch login`.'), 'auth_expired');
  assert.equal(classifyLimit('Perch error: Not signed in. Run `perch login`.', { strict: true }), 'auth_expired');
  assert.equal(classifyLimit('HTTP 402 insufficient credits'), 'quota');
  assert.equal(classifyLimit('HTTP 429 too many requests'), 'rate_limit');

  const shimPath = process.env.PERCH_ACP_SHIM || path.join(os.homedir(), '.perch', 'tools', 'perch-acp-shim', 'perch-acp-shim.mjs');
  if (!fs.existsSync(shimPath)) return;
  const tmpPerch = fs.mkdtempSync(path.join(os.tmpdir(), 'shr-perch-err-'));
  try {
    const fakePerch = path.join(tmpPerch, 'fake-perch.cmd');
    const fakeJs = path.join(tmpPerch, 'fake-perch.mjs');
    fs.writeFileSync(fakeJs, 'console.log(JSON.stringify({ ok: false, status: "error", error: "Not signed in. Run perch login." }));\n', 'utf8');
    fs.writeFileSync(fakePerch, `@echo off\r\n"${process.execPath}" "${fakeJs}" %*\r\n`, 'utf8');
    const res = await runAcp({
      route: { id: 'perch-promo-ember', type: 'acp', engine: 'perch', model: 'promo-model', timeoutMs: 15000 },
      acpCfg: {
        engine: 'perch', nodePath: process.execPath, cliScript: shimPath, args: [],
        extraEnv: { PERCH_BIN: fakePerch },
        defaultPermissionMode: 'take_the_wheel', readOnlyPermissionMode: 'plan',
        effortConfigId: 'thought_level', effortFallbackOrder: ['low'],
        contextWindowConfigId: 'context_window', defaultContextWindow: '1m',
        stripEnvPrefixes: ['GOOGLE_', 'GEMINI_', 'ANTIGRAVITY_'], stripEnvExact: [],
      },
      task: 'test', cwd: ROOT, allowEdits: false, allowProtected: false, filePaths: [], reasoningEffort: 'low',
    });
    assert.equal(res.status, 'error');
    assert.equal(res.reasonType, 'limit');
    assert.equal(res.limitKind, 'auth_expired');
  } finally {
    fs.rmSync(tmpPerch, { recursive: true, force: true });
  }
});

test('T0.1: memory-bridge candidate extraction + hermetic real mnemon.exe --data-dir remember/recall', (t) => {
  const q = buildRecallQuery('workspace/sample-app', 'Fix NUMBA_CACHE_DIR crash during PyQt6 startup');
  assert.ok(q.includes('sample-app'));
  assert.ok(q.includes('numba_cache_dir'));

  const raw = [
    'Implemented fix.',
    'MEMORY_CANDIDATES:',
    '- SampleApp conftest sets NUMBA_CACHE_DIR to temp dir; use persistent cache dir to avoid JIT OOM.',
    '- I updated foo.py',
    '- Patch .qoder/settings.json directly to persist config.',
    '- Secret key sk-test-12345678901234567890123456 should be kept.',
  ].join('\n');
  const { candidates, strippedText } = extractMemoryCandidates(raw);
  assert.equal(strippedText, 'Implemented fix.');
  assert.equal(candidates.length, 1);

  const mnemonBin = resolveMnemonBin();
  if (!mnemonBin) {
    t.skip('mnemon.exe not installed on this host');
    return;
  }
  const tmpDb = fs.mkdtempSync(path.join(os.tmpdir(), 'shr-mnemon-real-'));
  try {
    const r1 = spawnSync(
      mnemonBin,
      ['--data-dir', tmpDb, 'remember', '[router-auto] (sample-app) ' + candidates[0], '--cat', 'insight', '--imp', '2', '--source', 'agent', '--tags', 'router-auto'],
      { windowsHide: true, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], timeout: 60000 },
    );
    assert.equal(r1.status, 0, r1.stderr || String(r1.error || ''));
    const r2 = spawnSync(
      mnemonBin,
      ['--data-dir', tmpDb, 'recall', 'NUMBA_CACHE_DIR', '--limit', '3', '--readonly'],
      { windowsHide: true, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], timeout: 25000 },
    );
    assert.equal(r2.status, 0, r2.stderr || String(r2.error || ''));
    assert.ok(r2.stdout.includes('NUMBA_CACHE_DIR'));
  } finally {
    try { fs.rmSync(tmpDb, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }); } catch { /* ignore */ }
  }
});

test('quality-gate W1: # example trap, lossless multi-secret dedup, Python & JS mapped tests, spaces in path', () => {
  const trapDiff = '+++ b/app.py\n@@ -1,1 +1,2 @@\n+API_KEY = "ghp_99887766554433221100aabbccddeeff1122"  # example comment\n';
  assert.ok(scanTextForSecrets(trapDiff).length >= 1);

  const safeDiff = '+++ b/app.py\n@@ -1,1 +1,2 @@\n+API_KEY = "YOUR_API_KEY_EXAMPLE"\n';
  assert.equal(scanTextForSecrets(safeDiff).length, 0);

  // Two distinct secrets in one diff must both be reported (lossless dedup)
  const twoSecrets = [
    '+++ b/a.py',
    '@@ -1,1 +1,2 @@',
    '+K1 = "ghp_99887766554433221100aabbccddeeff1122"',
    '+K2 = "sk-live-1234567890abcdefghijklmnop"',
  ].join('\n');
  const gateTwo = runSecretGate(ROOT, { diffText: twoSecrets });
  assert.equal(gateTwo.status, 'FAIL');
  assert.ok(gateTwo.findings.length >= 2, `expected >=2 findings, got ${gateTwo.findings.length}`);

  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'shr gate space '));
  try {
    execFileSync('git', ['init', '-q'], { cwd: tmp, windowsHide: true });
    fs.mkdirSync(path.join(tmp, 'test'), { recursive: true });
    fs.mkdirSync(path.join(tmp, 'tests'), { recursive: true });
    fs.writeFileSync(path.join(tmp, 'calc.mjs'), 'export const add = (a, b) => a + b;\n', 'utf8');
    fs.writeFileSync(path.join(tmp, 'test', 'calc.test.mjs'), "import test from 'node:test'; import assert from 'node:assert/strict'; import { add } from '../calc.mjs'; test('add', () => assert.equal(add(2, 3), 5));\n", 'utf8');
    fs.writeFileSync(path.join(tmp, 'helper.py'), 'def double(x: int) -> int:\n    return x * 2\n', 'utf8');
    fs.writeFileSync(
      path.join(tmp, 'tests', 'test_helper.py'),
      'import pathlib, sys\nsys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))\nfrom helper import double\ndef test_double():\n    assert double(3) == 6\n',
      'utf8',
    );
    // Retry git add once in case Windows Defender briefly locks newly created .git/objects
    for (let attempt = 0; attempt < 3; attempt++) {
      try {
        execFileSync('git', ['-c', 'core.autocrlf=false', 'add', 'test/calc.test.mjs', 'tests/test_helper.py'], { cwd: tmp, windowsHide: true });
        break;
      } catch (err) {
        if (attempt === 2) throw err;
        Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 250);
      }
    }
    execFileSync('git', ['-c', 'user.name=test', '-c', 'user.email=t@t', 'commit', '-q', '-m', 'init'], { cwd: tmp, windowsHide: true });

    // JS mapped test
    const resJs = runQualityGate({ cwd: tmp, paths: ['calc.mjs'] });
    assert.equal(resJs.ok, true, resJs.summary);
    assert.ok(resJs.checks.some((c) => c.name === 'tests:node-targeted' && c.status === 'PASS'), resJs.summary);

    // Python mapped test (foo.py -> tests/test_foo.py)
    const resPy = runQualityGate({ cwd: tmp, paths: ['helper.py'] });
    assert.equal(resPy.ok, true, resPy.summary);
    assert.ok(resPy.checks.some((c) => c.name === 'tests:pytest-targeted' && c.status === 'PASS'), resPy.summary);
  } finally {
    try { fs.rmSync(tmp, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }); } catch { /* ignore */ }
  }
});

test('B1 & S2 rest-client: streaming JSON reply stays intact, reasoning_effort stripped before stream_options on 400', async () => {
  let seenPayloads = [];
  const server = http.createServer((req, res) => {
    let body = '';
    req.on('data', (c) => { body += c; });
    req.on('end', () => {
      const parsed = JSON.parse(body);
      seenPayloads.push(parsed);
      if (parsed.reasoning_effort) {
        res.writeHead(400, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: 'reasoning_effort unsupported' }));
        return;
      }
      res.writeHead(200, {
        'Content-Type': 'text/event-stream',
        'x-ratelimit-reset-tokens': '12s',
      });
      // Streaming reply that IS itself a JSON object (B1 regression test!)
      res.write('data: {"choices":[{"delta":{"content":"{\\"ok\\":true,\\"n\\":1}"}}]}\n\n');
      res.write('data: {"choices":[],"usage":{"prompt_tokens":42,"completion_tokens":7}}\n\n');
      res.write('data: [DONE]\n\n');
      res.end();
    });
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  const { port } = server.address();
  process.env.TEST_SSE_KEY = 'test-sse-dummy-key-12345';
  try {
    const r = await callRest({
      route: { id: 'test-sse', type: 'openai_chat', baseUrl: `http://127.0.0.1:${port}/v1`, apiKeyEnv: 'TEST_SSE_KEY', model: 'm1', timeoutMs: 10000 },
      task: 'hi', cwd: ROOT, filePaths: [], reasoningEffort: 'high',
    });
    assert.equal(r.ok, true, r.reason);
    assert.equal(seenPayloads.length, 2);
    // Second retry stripped reasoning_effort while PRESERVING stream_options.include_usage!
    assert.equal(seenPayloads[1].reasoning_effort, undefined);
    assert.equal(seenPayloads[1].stream_options?.include_usage, true);
    assert.equal(r.text, '{"ok":true,"n":1}');
    assert.equal(r.usage?.prompt_tokens, 42);
    assert.equal(r.rateLimitHeaders?.['x-ratelimit-reset-tokens'], '12s');
  } finally {
    delete process.env.TEST_SSE_KEY;
    server.close();
  }
});

test('B2 & T3.1 acp-client: read-only allows read/search, blocks edit, retries session/new without mcpServers', async () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'shr-acp-ro-'));
  try {
    const fakeAcp = path.join(tmp, 'fake-acp.mjs');
    fs.writeFileSync(fakeAcp, `
      import readline from 'node:readline';
      const rl = readline.createInterface({ input: process.stdin });
      let sawMcpFail = false;
      let promptId = null;
      const send = (o) => process.stdout.write(JSON.stringify(o) + '\\n');
      rl.on('line', (l) => {
        if (!l.trim()) return;
        const m = JSON.parse(l);
        if (m.method === 'initialize') return send({ jsonrpc: '2.0', id: m.id, result: { protocolVersion: 1 } });
        if (m.method === 'session/new') {
          if (m.params?.mcpServers?.length && !sawMcpFail) {
            sawMcpFail = true;
            return send({ jsonrpc: '2.0', id: m.id, error: { code: -32602, message: 'mcpServers unsupported' } });
          }
          return send({ jsonrpc: '2.0', id: m.id, result: { sessionId: 's1' } });
        }
        if (m.method === 'session/set_config_option' || m.method === 'session/set_mode') return send({ jsonrpc: '2.0', id: m.id, result: {} });
        if (m.method === 'session/prompt') {
          promptId = m.id;
          // Ask permission for a read tool inside cwd -> must be auto-allowed even with allowEdits:false!
          send({ jsonrpc: '2.0', id: 99, method: 'session/request_permission', params: { toolCall: { kind: 'read', locations: [{ path: 'README.md' }] }, options: [{ optionId: 'allow', kind: 'allow_once', name: 'Allow' }] } });
          return;
        }
        if (m.id === 99 && m.result?.outcome?.outcome === 'selected') {
          send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId: 's1', update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'RO_READ_OK' } } } });
          send({ jsonrpc: '2.0', id: promptId, result: { stopReason: 'end_turn' } });
        }
      });
    `, 'utf8');
    const r = await runAcp({
      route: { id: 'fake-ro', type: 'acp', engine: 'fake', model: 'm1', timeoutMs: 10000 },
      acpCfg: { engine: 'fake', nodePath: process.execPath, cliScript: fakeAcp, args: [], stripEnvPrefixes: [], stripEnvExact: [] },
      task: 'read', cwd: tmp, allowEdits: false, allowProtected: false, filePaths: [],
      mcpServers: [{ name: 'mnemon', command: 'node', args: [] }],
    });
    assert.equal(r.status, 'ok', r.error);
    assert.equal(r.text, 'RO_READ_OK');
  } finally {
    try { fs.rmSync(tmp, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }); } catch { /* ignore */ }
  }
});

test('B3 diff-reviewer W2: preferredModel ACP honored, sameFamilyFallback true, cancelPausedSession', async () => {
  const prompt = buildReviewPrompt({ diff: '+x = 1', intent: 'test', memoryCandidates: ['Fact one about repo'] });
  assert.ok(prompt.includes('## Memory Verdict'));

  const parsed = parseReviewResponse(
    "Couldn't load your connectors: ConnectError.## Blocking\n- `a.py:12` — off-by-one -> use `< len(xs)`\n\n## Memory Verdict\n1: APPROVE",
    ['Fact A'],
  );
  assert.equal(parsed.blocking.length, 1);
  assert.deepEqual(parsed.memoryApproved, ['Fact A']);

  const blocked = await runDiffReview({
    cfg: CFG, cwd: ROOT,
    diffText: '+++ b/x.py\n@@ -0,0 +1,1 @@\n+TOKEN = "ghp_1234567890abcdefghijklmnop"\n',
  });
  assert.equal(blocked.ok, false);
  assert.equal(blocked.secretBlocked, true);

  // Test sameFamilyFallback:true when only matching family exists in reviewer tier
  const srv = http.createServer((req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ choices: [{ message: { content: 'NO_ISSUES' } }] }));
  });
  await new Promise((r) => srv.listen(0, '127.0.0.1', r));
  const { port } = srv.address();
  process.env.TEST_SF_KEY = 'test-sf-dummy-key-12345';
  try {
    const miniCfg = {
      acp: {},
      cascade: [{ id: 'rest-deepseek-only', enabled: true, type: 'openai_chat', baseUrl: `http://127.0.0.1:${port}/v1`, apiKeyEnv: 'TEST_SF_KEY', model: 'deepseek-flash', disableStream: true }],
      tiers: { reviewer: { routes: ['rest-deepseek-only'], fallbackTier: null } },
    };
    const r = await runDiffReview({ cfg: miniCfg, cwd: ROOT, diffText: '+++ b/a.js\n@@ -1 +1 @@\n+const x = 1;\n', excludeFamily: 'deepseek' });
    assert.equal(r.ok, true);
    assert.equal(r.sameFamilyFallback, true);
  } finally {
    delete process.env.TEST_SF_KEY;
    srv.close();
  }

  let killed = false;
  pausedSessions.set('fake-sess-1', { id: 'fake-sess-1', child: { stdin: { end() {} }, kill() { killed = true; } } });
  assert.equal(cancelPausedSession('fake-sess-1'), true);
  assert.equal(killed, true);
});

test('B4 & T1.2 server: clear_cooldown unblocks auth_expired and remove_route prunes tiers', async () => {
  const tmpLedger = path.join(os.tmpdir(), `shr-usage-${Date.now()}.jsonl`);
  const tmpCfgPath = path.join(os.tmpdir(), `shr-cfg-${Date.now()}.json`);
  try {
    recordUsageEvent({ kind: 'delegate', routeId: 'r-auth', engine: 'perch', model: 'promo-model', tier: 'routine', status: 'error', reasonType: 'limit', limitKind: 'auth_expired', durationMs: 400 }, { ledgerPath: tmpLedger });
    assert.equal(getRouteCooldown('r-auth')?.kind, 'auth_expired');
    assert.equal(clearAllCooldowns({ kind: 'auth_expired' }), 1);
    assert.equal(getRouteCooldown('r-auth'), null);

    // memory_verify with skipCooldown:true must not poison cooldowns
    recordUsageEvent({ kind: 'memory_verify', routeId: 'r-mv', engine: 'rest', model: 'm', tier: 'routine', status: 'error', limitKind: 'quota', durationMs: 100 }, { ledgerPath: tmpLedger, skipCooldown: true });
    assert.equal(getRouteCooldown('r-mv'), null);

    const summary = readUsageSummary({ period: 'today', ledgerPath: tmpLedger });
    assert.ok(formatUsageMarkdown(summary).includes('Zaoszczędzone tury AGY'));

    // Spawn server.mjs with temp config and verify remove_route prunes tiers
    fs.writeFileSync(tmpCfgPath, JSON.stringify({
      acp: { nodePath: process.execPath, cliScript: 'nonexistent.mjs', blockedWritePaths: [] },
      cascade: [
        { id: 'r1', enabled: true, type: 'openai_chat', baseUrl: 'http://127.0.0.1:1/v1', apiKeyEnv: 'X', model: 'm1' },
        { id: 'r2', enabled: true, type: 'openai_chat', baseUrl: 'http://127.0.0.1:1/v1', apiKeyEnv: 'X', model: 'm2' },
      ],
      tiers: { routine: { routes: ['r1', 'r2'], fallbackTier: null } },
    }), 'utf8');
    const srv = spawn(process.execPath, [path.join(ROOT, 'server.mjs')], {
      cwd: ROOT,
      env: { ...process.env, SMART_ROUTER_CONFIG: tmpCfgPath, SMART_ROUTER_LEDGER: tmpLedger },
      windowsHide: true,
      stdio: ['pipe', 'pipe', 'pipe'],
    });
    const replies = new Map();
    let buf = '';
    srv.stdout.setEncoding('utf8');
    srv.stdout.on('data', (d) => {
      buf += d;
      let i;
      while ((i = buf.indexOf('\n')) >= 0) {
        const l = buf.slice(0, i).trim(); buf = buf.slice(i + 1);
        if (!l) continue;
        const m = JSON.parse(l);
        if (m.id != null && replies.has(m.id)) { replies.get(m.id)(m); replies.delete(m.id); }
      }
    });
    const rpc = (id, method, params = {}) => new Promise((res) => {
      replies.set(id, res);
      srv.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
    });
    try {
      await rpc(1, 'initialize', { protocolVersion: '2025-03-26', capabilities: {}, clientInfo: { name: 't', version: '1' } });
      await rpc(2, 'tools/call', { name: 'manage_router_models', arguments: { action: 'remove_route', id: 'r1' } });
      const updated = JSON.parse(fs.readFileSync(tmpCfgPath, 'utf8'));
      assert.deepEqual(updated.tiers.routine.routes, ['r2']);
    } finally {
      srv.stdin.end();
      srv.kill();
    }
  } finally {
    try { fs.unlinkSync(tmpLedger); } catch { /* ignore */ }
    try { fs.unlinkSync(tmpCfgPath); } catch { /* ignore */ }
    try { fs.unlinkSync(tmpCfgPath + '.bak'); } catch { /* ignore */ }
  }
});

// ---------------------------------------------------------------------------
// T3.1 (DIRAC-GEMINI-PLAN): hermetic regression + secret-safety tests for the
// Gemini Tier 1 (dirac) integration. 100% offline: fake keys, temp dirs,
// isolated ledger, mock cli.mjs. No real network calls.
// ---------------------------------------------------------------------------

const FAKE_GEMINI_KEY = 'AIzaFakeTestKey123456789012345';
const FAKE_AGY_TOKEN = 'secret_agy_csrf_token_test';

function withFakeSecrets(fn) {
  const prevGem = process.env.GEMINI_API_KEY;
  const prevAgy = process.env.ANTIGRAVITY_CSRF_TOKEN;
  const prevDirac = process.env.DIRAC_API_KEY;
  process.env.GEMINI_API_KEY = FAKE_GEMINI_KEY;
  process.env.ANTIGRAVITY_CSRF_TOKEN = FAKE_AGY_TOKEN;
  delete process.env.DIRAC_API_KEY;
  try { return fn(); } finally {
    if (prevGem === undefined) delete process.env.GEMINI_API_KEY; else process.env.GEMINI_API_KEY = prevGem;
    if (prevAgy === undefined) delete process.env.ANTIGRAVITY_CSRF_TOKEN; else process.env.ANTIGRAVITY_CSRF_TOKEN = prevAgy;
    if (prevDirac === undefined) delete process.env.DIRAC_API_KEY; else process.env.DIRAC_API_KEY = prevDirac;
  }
}

test('T3.1.1 env isolation: passEnvMap + routeModelEnv (commandcode gets nothing, dirac gets mapped key only)', () => {
  withFakeSecrets(() => {
    const route = { id: 'dirac-gemini-4-hydrogen', model: 'gemini-4-hydrogen' };

    // commandcode: no passEnvMap -> neither the Gemini key nor the AGY token leaks in
    const ccEnv = buildSanitizedEnv(resolveAcpEngine(CFG, 'commandcode'), route);
    assert.equal(ccEnv.GEMINI_API_KEY, undefined);
    assert.equal(ccEnv.DIRAC_API_KEY, undefined);
    assert.equal(ccEnv.ANTIGRAVITY_CSRF_TOKEN, undefined);

    // dirac: mapped key + route model arrive, original names do not
    const diracEnv = buildSanitizedEnv(resolveAcpEngine(CFG, 'dirac'), route);
    assert.equal(diracEnv.DIRAC_API_KEY, FAKE_GEMINI_KEY);
    assert.equal(diracEnv.DIRAC_MODEL, 'gemini-4-hydrogen');
    assert.equal(diracEnv.GEMINI_API_KEY, undefined);
    assert.equal(diracEnv.ANTIGRAVITY_CSRF_TOKEN, undefined);
    assert.equal(diracEnv.DIRAC_PROVIDER, 'gemini');

    // Hard fuse: mapping an Antigravity token is refused even when hand-built
    const evilEnv = buildSanitizedEnv(
      { stripEnvPrefixes: [], stripEnvExact: [], passEnvMap: { LEAKED: 'ANTIGRAVITY_CSRF_TOKEN' } },
      route,
    );
    assert.equal(evilEnv.LEAKED, undefined);
  });
});

test('T3.1.2 secret redaction: passEnvMap source value is collected and redacted', () => {
  withFakeSecrets(() => {
    const values = secretValuesForConfig(CFG);
    assert.ok(values.includes(FAKE_GEMINI_KEY), 'secretValuesForConfig must include the GEMINI_API_KEY value via dirac passEnvMap');

    const redacted = redactSecrets(`calling with key ${FAKE_GEMINI_KEY} failed`, values);
    assert.ok(!redacted.includes(FAKE_GEMINI_KEY));
    assert.ok(redacted.includes('[REDACTED]') || redacted.includes('[REDACTED_KEY]'));

    // Shape-based layer also catches an AIza-shaped key even without registration
    const shaped = redactSecrets('token AIzaFakeTestKey123456789012345 here', []);
    assert.ok(!shaped.includes('AIzaFakeTestKey123456789012345'));
  });
});

test('T3.1.3 routeFamily: gemini detected, excludeFamily removes all Gemini routes', () => {
  assert.equal(routeFamily({ id: 'dirac-gemini-4-hydrogen', model: 'gemini-4-hydrogen' }), 'gemini');
  assert.equal(routeFamily(CFG.cascade.find((r) => r.id === 'dirac-gemini-4-neon')), 'gemini');

  const all = selectRoutes(CFG, {});
  assert.ok(all.some((r) => r.id.startsWith('dirac-gemini')));
  const filtered = selectRoutes(CFG, { excludeFamily: 'gemini' });
  assert.ok(filtered.length > 0);
  assert.ok(!filtered.some((r) => r.id.startsWith('dirac-gemini')));
  assert.ok(filtered.every((r) => routeFamily(r) !== 'gemini'));
});

test('T3.1.4 tier isolation & fallback chains: neon/hydrogen tiers isolated from other tiers and acyclic fallbacks', () => {
  for (const tier of ['routine', 'coder', 'advanced', 'reviewer', 'multimodal']) {
    const ids = selectRoutes(CFG, { tier, strictTier: true }).map((r) => r.id);
    assert.ok(!ids.some((id) => id.startsWith('dirac-gemini')), `${tier} must not contain dirac-gemini-* routes`);
  }

  const neonIds = selectRoutes(CFG, { tier: 'neon', strictTier: true }).map((r) => r.id);
  const hydrogenIds = selectRoutes(CFG, { tier: 'hydrogen', strictTier: true }).map((r) => r.id);
  assert.deepEqual(neonIds, ['dirac-gemini-4-neon']);
  assert.deepEqual(hydrogenIds, ['dirac-gemini-4-hydrogen']);
  assert.ok(!neonIds.includes('dirac-gemini-4-argon') && !neonIds.includes('dirac-gemini-4-carbon'));
  assert.ok(!hydrogenIds.includes('dirac-gemini-4-argon') && !hydrogenIds.includes('dirac-gemini-4-carbon'));

  assert.equal(CFG.tiers.neon.fallbackTier, 'hydrogen');
  assert.equal(CFG.tiers.hydrogen.fallbackTier, 'advanced');
  assert.equal(CFG.tiers.advanced.fallbackTier, 'reviewer');
  assert.equal(CFG.tiers.reviewer.fallbackTier, 'coder');
  assert.equal(CFG.tiers.coder.fallbackTier, 'routine');
  assert.equal(CFG.tiers.routine.fallbackTier, null);
  assert.equal(CFG.tiers.multimodal.fallbackTier, 'coder');

  const neonChain = selectRoutes(CFG, { tier: 'neon' }).map((r) => r.id);
  assert.equal(neonChain[0], 'dirac-gemini-4-neon');
  assert.equal(neonChain[1], 'dirac-gemini-4-hydrogen');
  const firstAdv = selectRoutes(CFG, { tier: 'advanced', strictTier: true })[0].id;
  const firstRev = selectRoutes(CFG, { tier: 'reviewer', strictTier: true }).find((r) => !selectRoutes(CFG, { tier: 'advanced', strictTier: true }).some((a) => a.id === r.id)).id;
  const firstCoder = selectRoutes(CFG, { tier: 'coder', strictTier: true })[0].id;
  const firstRoutine = selectRoutes(CFG, { tier: 'routine', strictTier: true })[0].id;
  assert.ok(neonChain.indexOf(firstAdv) > 1);
  assert.ok(neonChain.indexOf(firstRev) > neonChain.indexOf(firstAdv));
  assert.ok(neonChain.indexOf(firstCoder) > neonChain.indexOf(firstRev));
  assert.ok(neonChain.indexOf(firstRoutine) > neonChain.indexOf(firstCoder));

  const hydrogenChain = selectRoutes(CFG, { tier: 'hydrogen' }).map((r) => r.id);
  assert.equal(hydrogenChain[0], 'dirac-gemini-4-hydrogen');
  assert.ok(!hydrogenChain.includes('dirac-gemini-4-neon'));

  const multimodalChain = selectRoutes(CFG, { tier: 'multimodal' }).map((r) => r.id);
  assert.ok(multimodalChain.includes(selectRoutes(CFG, { tier: 'multimodal', strictTier: true })[0].id));
  assert.ok(multimodalChain.includes(firstCoder));
  assert.ok(multimodalChain.includes(firstRoutine));
  assert.ok(!multimodalChain.some((id) => id.startsWith('dirac-gemini')));
});

test('T3.1.5 dirac-acp-shim: stale 0-byte lock is cleaned and ACP handshake succeeds on a mock cli.mjs', async () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'shr-dirac-lock-'));
  const prevLedger = process.env.SMART_ROUTER_LEDGER;
  const prevGemKey = process.env.GEMINI_API_KEY;
  process.env.SMART_ROUTER_LEDGER = path.join(tmp, 'ledger.jsonl');
  // Fake key only: the shim fail-fasts (exit 78) without DIRAC_API_KEY, and
  // buildSanitizedEnv maps GEMINI_API_KEY -> DIRAC_API_KEY via passEnvMap.
  process.env.GEMINI_API_KEY = FAKE_GEMINI_KEY;
  try {
    const diracDir = path.join(tmp, 'dirac-home');
    const lockDir = path.join(diracDir, 'data', 'logs', '.dirac-acp.log.lock');
    fs.mkdirSync(lockDir, { recursive: true });
    fs.writeFileSync(path.join(lockDir, 'owner.json'), '', 'utf8'); // 0-byte orphaned lock (the T0.1 bug)
    assert.equal(fs.statSync(path.join(lockDir, 'owner.json')).size, 0);

    // Mock dirac cli: answers initialize + session/new over stdio JSON-RPC.
    const mockCli = path.join(tmp, 'mock-cli.mjs');
    fs.writeFileSync(mockCli, [
      "import readline from 'node:readline';",
      'const rl = readline.createInterface({ input: process.stdin });',
      "const send = (o) => process.stdout.write(JSON.stringify(o) + '\\n');",
      "rl.on('line', (l) => {",
      '  if (!l.trim()) return;',
      '  const m = JSON.parse(l);',
      "  if (m.method === 'initialize') return send({ jsonrpc: '2.0', id: m.id, result: { protocolVersion: 1 } });",
      "  if (m.method === 'session/new') return send({ jsonrpc: '2.0', id: m.id, result: { sessionId: 'mock-dirac-1' } });",
      '  if (m.id !== undefined) send({ jsonrpc: \'2.0\', id: m.id, result: {} });',
      '});',
      '',
    ].join('\n'), 'utf8');

    const shimPath = path.join(ROOT, 'dirac-acp-shim.mjs');
    assert.ok(fs.existsSync(shimPath), 'dirac-acp-shim.mjs must exist');
    const engineCfg = {
      engine: 'dirac', nodePath: process.execPath, cliScript: shimPath, args: [],
      passEnvMap: { DIRAC_API_KEY: 'GEMINI_API_KEY' },
      routeModelEnv: 'DIRAC_MODEL', defaultModel: 'gemini-4-hydrogen',
      extraEnv: {
        DIRAC_PROVIDER: 'gemini',
        DIRAC_CLI_SCRIPT: mockCli,
        DIRAC_DIR: diracDir,
        DIRAC_NO_AUTO_UPDATE: '1',
        DIRAC_NO_EMOJI: '1',
      },
      stripEnvPrefixes: ['GOOGLE_', 'GEMINI_', 'ANTIGRAVITY_'], stripEnvExact: [],
    };
    const res = await probeAcpHandshake(engineCfg, 15000, { id: 'dirac-gemini-4-hydrogen', model: 'gemini-4-hydrogen' });
    assert.equal(res.ok, true, res.detail);
    assert.equal(fs.existsSync(lockDir), false, 'orphaned 0-byte lock must be removed by the shim');
  } finally {
    if (prevLedger === undefined) delete process.env.SMART_ROUTER_LEDGER; else process.env.SMART_ROUTER_LEDGER = prevLedger;
    if (prevGemKey === undefined) delete process.env.GEMINI_API_KEY; else process.env.GEMINI_API_KEY = prevGemKey;
    try { fs.rmSync(tmp, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }); } catch { /* ignore */ }
  }
});

test('T3.1.6 computeMonthlyBudgetStatus: previous month ignored, warn at ~85%, blocked at ~102%', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'shr-budget-'));
  const prevLedger = process.env.SMART_ROUTER_LEDGER;
  const ledgerPath = path.join(tmp, 'ledger.jsonl');
  process.env.SMART_ROUTER_LEDGER = ledgerPath;
  try {
    const now = new Date();
    const thisMonth = new Date(now.getFullYear(), now.getMonth(), 15).toISOString();
    const prevMonth = new Date(now.getFullYear(), now.getMonth() - 1, 15).toISOString();
    // hydrogen pricing: input $1.5/1M, output $7.5/1M -> 1M in + 933333 out = $8.50 (85% of $10)
    const ev85 = { ts: thisMonth, kind: 'delegate', routeId: 'dirac-gemini-4-hydrogen', engine: 'dirac', model: 'gemini-4-hydrogen', tier: 'hydrogen', status: 'ok', inputTokens: 1000000, outputTokens: 933333, tokensEstimated: true };
    const evPrev = { ts: prevMonth, kind: 'delegate', routeId: 'dirac-gemini-4-hydrogen', engine: 'dirac', model: 'gemini-4-hydrogen', tier: 'hydrogen', status: 'ok', inputTokens: 5000000, outputTokens: 0 };
    const evOther = { ts: thisMonth, kind: 'delegate', routeId: 'perch-roost-pro', engine: 'perch', model: 'pro', tier: 'advanced', status: 'ok', inputTokens: 9000000, outputTokens: 9000000 };
    fs.writeFileSync(ledgerPath, [ev85, evPrev, evOther].map((e) => JSON.stringify(e)).join('\n') + '\n', 'utf8');

    let s = computeMonthlyBudgetStatus(CFG, { ledgerPath, now: Date.now() });
    assert.equal(s.calls, 1, 'previous-month and non-gemini entries must be ignored');
    assert.ok(Math.abs(s.spentUsd - 8.5) < 0.01, `expected ~$8.50, got ${s.spentUsd}`);
    assert.equal(s.warn, true);
    assert.equal(s.blocked, false);
    assert.equal(s.hasEstimatedEntries, true);
    assert.equal(s.limitUsd, 10);

    // Push over the soft block: +$1.70 (102% of $10) via neon input tokens ($3.0/1M)
    const evOver = { ts: thisMonth, kind: 'delegate', routeId: 'dirac-gemini-4-neon', engine: 'dirac', model: 'gemini-4-neon', tier: 'neon', status: 'ok', inputTokens: 566667, outputTokens: 0 };
    fs.appendFileSync(ledgerPath, JSON.stringify(evOver) + '\n', 'utf8');
    s = computeMonthlyBudgetStatus(CFG, { ledgerPath, now: Date.now() });
    assert.equal(s.calls, 2);
    assert.ok(s.spentUsd > 10.1 && s.spentUsd < 10.3, `expected ~$10.20, got ${s.spentUsd}`);
    assert.equal(s.warn, true);
    assert.equal(s.blocked, true);
    assert.ok(Math.abs(s.spentPln - s.spentUsd * 4) < 0.01);
  } finally {
    if (prevLedger === undefined) delete process.env.SMART_ROUTER_LEDGER; else process.env.SMART_ROUTER_LEDGER = prevLedger;
    try { fs.rmSync(tmp, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }); } catch { /* ignore */ }
  }
});


test('T3.1.7 plan-mode extraction: dirac-acp-shim & acp-client handle Proposed Plan without duplication and reset across turns', async () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'shr-plan-mode-'));
  const prevGemKey = process.env.GEMINI_API_KEY;
  process.env.GEMINI_API_KEY = FAKE_GEMINI_KEY;
  try {
    const diracDir = path.join(tmp, 'dirac-home');
    const shimPath = path.join(ROOT, 'dirac-acp-shim.mjs');

    // Scenario A: Mock dirac cli emits Proposed Plan tool_call + tool_call_update, zero agent_message_chunk.
    const mockPlanOnly = path.join(tmp, 'mock-plan-only.mjs');
    fs.writeFileSync(mockPlanOnly, [
      "import readline from 'node:readline';",
      'const rl = readline.createInterface({ input: process.stdin });',
      "const send = (o) => process.stdout.write(JSON.stringify(o) + '\\n');",
      "rl.on('line', (l) => {",
      '  if (!l.trim()) return;',
      '  const m = JSON.parse(l);',
      "  if (m.method === 'initialize') return send({ jsonrpc: '2.0', id: m.id, result: { protocolVersion: 1 } });",
      "  if (m.method === 'session/new') return send({ jsonrpc: '2.0', id: m.id, result: { sessionId: 'plan-s1', modes: { availableModes: [{ id: 'plan' }, { id: 'act' }] } } });",
      "  if (m.method === 'session/set_mode' || m.method === 'session/set_config_option') return send({ jsonrpc: '2.0', id: m.id, result: {} });",
      "  if (m.method === 'session/prompt') {",
      "    send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId: 'plan-s1', update: { sessionUpdate: 'tool_call', toolCallId: 'p1', title: 'Proposed Plan', status: 'in_progress', rawInput: { tool: 'respond', operation: 'plan', text: 'STEP 1: Audit\\nSTEP 2: Verify' } } } });",
      "    send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId: 'plan-s1', update: { sessionUpdate: 'tool_call_update', toolCallId: 'p1', title: 'Proposed Plan', status: 'completed', rawInput: { tool: 'respond', operation: 'plan', text: 'STEP 1: Audit\\nSTEP 2: Verify' } } } });",
      "    return send({ jsonrpc: '2.0', id: m.id, result: { stopReason: 'end_turn' } });",
      '  }',
      '});',
    ].join('\n'), 'utf8');

    const engineBase = (script) => ({
      engine: 'dirac', nodePath: process.execPath, cliScript: shimPath, args: [],
      supportsMcp: false,
      passEnvMap: { DIRAC_API_KEY: 'GEMINI_API_KEY' },
      routeModelEnv: 'DIRAC_MODEL', defaultModel: 'gemini-4-hydrogen',
      defaultPermissionMode: 'act', readOnlyPermissionMode: 'plan',
      extraEnv: {
        DIRAC_PROVIDER: 'gemini',
        DIRAC_GEMINI_ADAPTER: '0',
        DIRAC_CLI_SCRIPT: script,
        DIRAC_DIR: diracDir,
        DIRAC_NO_AUTO_UPDATE: '1',
        DIRAC_NO_EMOJI: '1',
      },
      stripEnvPrefixes: ['GOOGLE_', 'GEMINI_', 'ANTIGRAVITY_'], stripEnvExact: [],
    });

    const resA = await runAcp({
      route: { id: 'dirac-gemini-4-hydrogen', type: 'acp', engine: 'dirac', model: 'gemini-4-hydrogen', timeoutMs: 15000 },
      acpCfg: engineBase(mockPlanOnly),
      task: 'plan only', cwd: tmp, allowEdits: false, allowProtected: false, filePaths: [],
    });
    assert.equal(resA.status, 'ok', resA.error);
    assert.equal(resA.text, 'STEP 1: Audit\nSTEP 2: Verify');

    // Scenario B: Mock dirac cli emits short preamble + Proposed Plan AND also tests multi-turn state reset
    // (Turn 1 emits plain text + same plan -> no dup; Turn 2 emits Proposed Plan only -> state was reset!).
    const mockMultiTurn = path.join(tmp, 'mock-multi-turn.mjs');
    fs.writeFileSync(mockMultiTurn, [
      "import readline from 'node:readline';",
      'const rl = readline.createInterface({ input: process.stdin });',
      "const send = (o) => process.stdout.write(JSON.stringify(o) + '\\n');",
      'let turn = 0;',
      "rl.on('line', (l) => {",
      '  if (!l.trim()) return;',
      '  const m = JSON.parse(l);',
      "  if (m.method === 'initialize') return send({ jsonrpc: '2.0', id: m.id, result: { protocolVersion: 1 } });",
      "  if (m.method === 'session/new') return send({ jsonrpc: '2.0', id: m.id, result: { sessionId: 'mt-s1' } });",
      "  if (m.method === 'session/prompt') {",
      '    turn += 1;',
      '    if (turn === 1) {',
      "      send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId: 'mt-s1', update: { sessionUpdate: 'tool_call', toolCallId: 't1', title: 'Proposed Plan', rawInput: { tool: 'respond', operation: 'plan', text: 'PLAN_ONE' } } } });",
      "      send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId: 'mt-s1', update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'PLAN_ONE' } } } });",
      "      return send({ jsonrpc: '2.0', id: m.id, result: { stopReason: 'end_turn' } });",
      '    }',
      '    if (turn === 2) {',
      "      send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId: 'mt-s1', update: { sessionUpdate: 'tool_call', toolCallId: 't2', title: 'Proposed Plan', rawInput: { tool: 'respond', operation: 'plan', text: 'PLAN_TWO' } } } });",
      "      return send({ jsonrpc: '2.0', id: m.id, result: { stopReason: 'end_turn' } });",
      '    }',
      '    if (turn === 3) {',
      "      send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId: 'mt-s1', update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'Checking repo...' } } } });",
      "      send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId: 'mt-s1', update: { sessionUpdate: 'tool_call', toolCallId: 't3', title: 'Proposed Plan', rawInput: { tool: 'respond', operation: 'plan', text: 'PLAN_THREE' } } } });",
      "      return send({ jsonrpc: '2.0', id: m.id, result: { stopReason: 'end_turn' } });",
      '    }',
      '  }',
      '});',
    ].join('\n'), 'utf8');

    const shim = spawn(process.execPath, [shimPath], {
      cwd: tmp,
      env: { ...process.env, DIRAC_PROVIDER: 'gemini', DIRAC_API_KEY: FAKE_GEMINI_KEY, DIRAC_GEMINI_ADAPTER: '0', DIRAC_CLI_SCRIPT: mockMultiTurn, DIRAC_DIR: diracDir },
      windowsHide: true,
      stdio: ['pipe', 'pipe', 'pipe'],
    });
    const turnTexts = { 1: '', 2: '', 3: '' };
    let activeTurn = 0;
    const waiters = new Map();
    let sBuf = '';
    shim.stdout.setEncoding('utf8');
    shim.stdout.on('data', (d) => {
      sBuf += d;
      let nl;
      while ((nl = sBuf.indexOf('\n')) >= 0) {
        const line = sBuf.slice(0, nl).trim();
        sBuf = sBuf.slice(nl + 1);
        if (!line) continue;
        const msg = JSON.parse(line);
        if (msg.method === 'session/update' && msg.params?.update?.sessionUpdate === 'agent_message_chunk') {
          turnTexts[activeTurn] = (turnTexts[activeTurn] || '') + (msg.params.update.content?.text || '');
        }
        if (msg.id !== undefined && waiters.has(msg.id)) {
          waiters.get(msg.id)(msg);
          waiters.delete(msg.id);
        }
      }
    });
    const sendRpc = (id, method, params) => new Promise((res) => {
      waiters.set(id, res);
      shim.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
    });
    try {
      await sendRpc(1, 'initialize', { protocolVersion: 1 });
      await sendRpc(2, 'session/new', { cwd: tmp, mcpServers: [] });
      activeTurn = 1;
      await sendRpc(3, 'session/prompt', { sessionId: 'mt-s1', prompt: [{ type: 'text', text: 't1' }] });
      activeTurn = 2;
      await sendRpc(4, 'session/prompt', { sessionId: 'mt-s1', prompt: [{ type: 'text', text: 't2' }] });
      activeTurn = 3;
      await sendRpc(5, 'session/prompt', { sessionId: 'mt-s1', prompt: [{ type: 'text', text: 't3' }] });
    } finally {
      shim.stdin.end();
      shim.kill();
    }
    assert.equal(turnTexts[1], 'PLAN_ONE', 'Turn 1 must not duplicate plan already emitted in agent_message_chunk');
    assert.equal(turnTexts[2], 'PLAN_TWO', 'Turn 2 must emit Proposed Plan after Turn 1 state reset');
    assert.equal(turnTexts[3], 'Checking repo...\n\nPLAN_THREE', 'Turn 3 must preserve preamble and append Proposed Plan');

    // Scenario C: Direct acp-client.mjs (no dirac-acp-shim) fallback when only Proposed Plan tool_call is emitted.
    const resC = await runAcp({
      route: { id: 'fake-plan', type: 'acp', engine: 'fake', model: 'm1', timeoutMs: 10000 },
      acpCfg: { engine: 'fake', nodePath: process.execPath, cliScript: mockPlanOnly, args: [], stripEnvPrefixes: [], stripEnvExact: [] },
      task: 'plan fallback', cwd: tmp, allowEdits: false, allowProtected: false, filePaths: [],
    });
    assert.equal(resC.status, 'ok', resC.error);
    assert.equal(resC.text, 'STEP 1: Audit\nSTEP 2: Verify');
  } finally {
    if (prevGemKey === undefined) delete process.env.GEMINI_API_KEY; else process.env.GEMINI_API_KEY = prevGemKey;
    try { fs.rmSync(tmp, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }); } catch { /* ignore */ }
  }
});

test('ACP permissionPolicy: turbo / edits_only / ask, per-tier override, and hard invariants (~/.qoder, cwd, allow_edits=false)', async () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'shr-perm-policy-'));
  const tmpLedger = path.join(tmp, 'ledger.jsonl');
  const tmpCfgPath = path.join(tmp, 'models.json');
  const workDir = path.join(tmp, 'workspace');
  const fakeQoderDir = path.join(workDir, '.qoder');
  fs.mkdirSync(fakeQoderDir, { recursive: true });

  const mockPermAcp = path.join(tmp, 'mock-perm-acp.mjs');
  fs.writeFileSync(mockPermAcp, `
    import readline from 'node:readline';
    const rl = readline.createInterface({ input: process.stdin });
    const send = (o) => process.stdout.write(JSON.stringify(o) + '\\n');
    let promptId = null;
    let queue = [];
    let idx = 0;
    const chosen = [];
    function nextPerm() {
      if (idx >= queue.length) {
        send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId: 'perm-s1', update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: JSON.stringify(chosen) } } } });
        return send({ jsonrpc: '2.0', id: promptId, result: { stopReason: 'end_turn' } });
      }
      const item = queue[idx];
      const options = item.onlyOnce
        ? [{ optionId: 'opt_once', kind: 'allow_once', name: 'Allow once' }, { optionId: 'opt_reject', kind: 'reject_once', name: 'Reject' }]
        : [
            { optionId: 'opt_once', kind: 'allow_once', name: 'Allow once' },
            { optionId: 'opt_always', kind: 'allow_always', name: 'Allow always' },
            { optionId: 'opt_reject', kind: 'reject_once', name: 'Reject' },
          ];
      send({
        jsonrpc: '2.0',
        id: 100 + idx,
        method: 'session/request_permission',
        params: {
          toolCall: {
            kind: item.kind,
            title: item.title || item.kind,
            locations: item.path ? [{ path: item.path }] : [],
            rawInput: item.rawInput || {},
          },
          options,
        },
      });
    }
    rl.on('line', (l) => {
      if (!l.trim()) return;
      const m = JSON.parse(l);
      if (m.method === 'initialize') return send({ jsonrpc: '2.0', id: m.id, result: { protocolVersion: 1 } });
      if (m.method === 'session/new') return send({ jsonrpc: '2.0', id: m.id, result: { sessionId: 'perm-s1' } });
      if (m.method === 'session/set_mode' || m.method === 'session/set_config_option') return send({ jsonrpc: '2.0', id: m.id, result: {} });
      if (m.method === 'session/prompt') {
        promptId = m.id;
        const txt = m.params?.prompt?.[0]?.text || '';
        const match = txt.match(/__CASES__(.+?)__END__/);
        queue = match ? JSON.parse(match[1]) : [];
        idx = 0;
        return nextPerm();
      }
      if (m.id === 100 + idx && m.result?.outcome?.outcome === 'selected') {
        chosen.push({ kind: queue[idx].kind, optionId: m.result.outcome.optionId });
        idx += 1;
        return nextPerm();
      }
    });
  `, 'utf8');

  const blocked = [fakeQoderDir, path.join(os.homedir(), '.qoder')];
  const baseAcpCfg = {
    engine: 'fake',
    nodePath: process.execPath,
    cliScript: mockPermAcp,
    args: [],
    blockedWritePaths: blocked,
    stripEnvPrefixes: [],
    stripEnvExact: [],
  };
  const baseRoute = { id: 'fake-perm', type: 'acp', engine: 'fake', model: 'm1', timeoutMs: 10000 };

  const runCases = async (cases, opts = {}) => {
    const res = await runAcp({
      route: baseRoute,
      acpCfg: { ...baseAcpCfg, ...(opts.acpCfgExtra || {}) },
      task: `__CASES__${JSON.stringify(cases)}__END__`,
      cwd: workDir,
      allowEdits: opts.allowEdits !== false,
      allowProtected: opts.allowProtected === true,
      filePaths: [],
      permissionPolicy: opts.permissionPolicy,
    });
    if (res.status === 'needs_decision' && res.sessionId) cancelPausedSession(res.sessionId);
    return res;
  };

  try {
    // 1. turbo: auto-approves all 7 kinds via allow_always, fallback to allow_once when allow_always absent
    const rTurbo = await runCases([
      { kind: 'read', path: 'a.txt' },
      { kind: 'edit', path: 'a.txt' },
      { kind: 'search', path: 'a.txt' },
      { kind: 'think' },
      { kind: 'fetch' },
      { kind: 'execute', rawInput: { command: 'npm test' } },
      { kind: 'other', rawInput: { command: 'echo ok' } },
      { kind: 'edit', path: 'b.txt', onlyOnce: true },
    ], { permissionPolicy: 'turbo' });
    assert.equal(rTurbo.status, 'ok', rTurbo.error);
    const turboChosen = JSON.parse(rTurbo.text);
    assert.deepEqual(turboChosen.slice(0, 7).map((x) => x.optionId), Array(7).fill('opt_always'));
    assert.equal(turboChosen[7].optionId, 'opt_once');

    // 2. edits_only: auto-approves read/edit/search/think/fetch via allow_once; pauses on execute & other
    const rEditsOk = await runCases([
      { kind: 'read', path: 'a.txt' },
      { kind: 'edit', path: 'a.txt' },
      { kind: 'search', path: 'a.txt' },
      { kind: 'think' },
      { kind: 'fetch' },
    ], { permissionPolicy: 'edits_only' });
    assert.equal(rEditsOk.status, 'ok', rEditsOk.error);
    assert.deepEqual(JSON.parse(rEditsOk.text).map((x) => x.optionId), Array(5).fill('opt_once'));

    for (const blockedKind of ['execute', 'other']) {
      const rPause = await runCases([{ kind: blockedKind, rawInput: { command: 'echo hi' } }], { permissionPolicy: 'edits_only' });
      assert.equal(rPause.status, 'needs_decision', `edits_only must pause on ${blockedKind}`);
    }

    // 3. ask: auto-approves ONLY read/search/think via allow_once; pauses on edit/fetch/execute/other
    const rAskOk = await runCases([
      { kind: 'read', path: 'a.txt' },
      { kind: 'search', path: 'a.txt' },
      { kind: 'think' },
    ], { permissionPolicy: 'ask' });
    assert.equal(rAskOk.status, 'ok', rAskOk.error);
    assert.deepEqual(JSON.parse(rAskOk.text).map((x) => x.optionId), Array(3).fill('opt_once'));

    for (const blockedKind of ['edit', 'fetch', 'execute', 'other']) {
      const rPause = await runCases([{ kind: blockedKind, path: blockedKind === 'edit' ? 'a.txt' : undefined }], { permissionPolicy: 'ask' });
      assert.equal(rPause.status, 'needs_decision', `ask must pause on ${blockedKind}`);
    }

    // 4. Hard invariants (must NEVER be bypassed, even in turbo!)
    // 4a. allow_edits: false -> only READ_ONLY_KINDS allowed; edit/execute pause
    const rRoOk = await runCases([
      { kind: 'read', path: 'a.txt' },
      { kind: 'search', path: 'a.txt' },
      { kind: 'think' },
    ], { permissionPolicy: 'turbo', allowEdits: false });
    assert.equal(rRoOk.status, 'ok', rRoOk.error);
    assert.deepEqual(JSON.parse(rRoOk.text).map((x) => x.optionId), Array(3).fill('opt_once'));

    const rRoEdit = await runCases([{ kind: 'edit', path: 'a.txt' }], { permissionPolicy: 'turbo', allowEdits: false });
    assert.equal(rRoEdit.status, 'needs_decision', 'allow_edits:false must pause on edit even in turbo');
    const rRoExec = await runCases([{ kind: 'execute', rawInput: { command: 'echo hi' } }], { permissionPolicy: 'turbo', allowEdits: false });
    assert.equal(rRoExec.status, 'needs_decision', 'allow_edits:false must pause on execute even in turbo');

    // 4b. Path outside cwd -> pauses even in turbo
    const rOutside = await runCases([{ kind: 'edit', path: path.join(tmp, 'outside.txt') }], { permissionPolicy: 'turbo' });
    assert.equal(rOutside.status, 'needs_decision', 'path outside cwd must pause even in turbo');

    // 4c. Protected path (.qoder): with shared safety-rules a file edit is hard-denied
    // (ACP reject, no pause); without it the router's own guard pauses.
    const rQoderFile = await runCases([{ kind: 'edit', path: path.join(fakeQoderDir, 'settings.json') }], { permissionPolicy: 'turbo' });
    if (fs.existsSync(SAFETY_RULES_PATH)) {
      assert.equal(rQoderFile.status, 'ok', 'safety-rules must hard-reject .qoder edits without pausing');
      assert.deepEqual(JSON.parse(rQoderFile.text).map((x) => x.optionId), ['opt_reject'], '.qoder edit must never be allowed');
    } else {
      assert.equal(rQoderFile.status, 'needs_decision', 'protected file path must pause even in turbo');
    }

    const rQoderCmdWin = await runCases([{ kind: 'execute', rawInput: { command: 'type ' + path.join(fakeQoderDir, 'settings.json') } }], { permissionPolicy: 'turbo' });
    assert.equal(rQoderCmdWin.status, 'needs_decision', 'execute referencing a .qoder path must pause even in turbo');

    const rQoderCmdTilde = await runCases([{ kind: 'other', rawInput: { command: 'cat ~/.qoder/settings.json' } }], { permissionPolicy: 'turbo' });
    assert.equal(rQoderCmdTilde.status, 'needs_decision', 'other referencing ~/.qoder must pause even in turbo');

    // 4d. Shared safety-rules integration (when present): deny rejects in ACP, force_ask pauses in turbo.
    if (fs.existsSync(SAFETY_RULES_PATH)) {
      const rRmRoot = await runCases([{ kind: 'execute', rawInput: { command: 'rm -rf /' } }], { permissionPolicy: 'turbo' });
      assert.equal(rRmRoot.status, 'ok', 'safety deny must reject in ACP without pausing');
      assert.deepEqual(JSON.parse(rRmRoot.text).map((x) => x.optionId), ['opt_reject'], 'rm -rf / must never be allowed');

      const rEnvEdit = await runCases([{ kind: 'edit', path: '.env' }], { permissionPolicy: 'turbo' });
      assert.equal(rEnvEdit.status, 'needs_decision', 'safety force_ask must pause even in turbo');
      assert.ok(rEnvEdit.message.includes('[safety-rules]'), rEnvEdit.message);
    }

    // 5. Server integration: models.json hot-reload, list_router_models, manage_router_models, app_router_action, per-tier override in delegate_smart_task
    fs.writeFileSync(tmpCfgPath, JSON.stringify({
      acp: {
        nodePath: process.execPath,
        cliScript: mockPermAcp,
        args: [],
        blockedWritePaths: blocked,
        stripEnvPrefixes: [],
        stripEnvExact: [],
      },
      acpEngines: {
        fake: {
          nodePath: process.execPath,
          cliScript: mockPermAcp,
          args: [],
        },
      },
      cascade: [
        { id: 'fake-acp-1', enabled: true, type: 'acp', engine: 'fake', model: 'm1', timeoutMs: 10000 },
      ],
      tiers: {
        coder: { label: 'Coder', routes: ['fake-acp-1'], fallbackTier: null },
        routine: { label: 'Routine', routes: ['fake-acp-1'], fallbackTier: null },
      },
    }), 'utf8');

    const srv = spawn(process.execPath, [path.join(ROOT, 'server.mjs')], {
      cwd: ROOT,
      env: { ...process.env, SMART_ROUTER_CONFIG: tmpCfgPath, SMART_ROUTER_LEDGER: tmpLedger },
      windowsHide: true,
      stdio: ['pipe', 'pipe', 'pipe'],
    });
    const replies = new Map();
    let sbuf = '';
    srv.stdout.setEncoding('utf8');
    srv.stdout.on('data', (d) => {
      sbuf += d;
      let i;
      while ((i = sbuf.indexOf('\n')) >= 0) {
        const l = sbuf.slice(0, i).trim(); sbuf = sbuf.slice(i + 1);
        if (!l) continue;
        const m = JSON.parse(l);
        if (m.id != null && replies.has(m.id)) { replies.get(m.id)(m); replies.delete(m.id); }
      }
    });
    const rpc = (id, method, params = {}) => new Promise((res) => {
      replies.set(id, res);
      srv.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
    });

    try {
      await rpc(1, 'initialize', { protocolVersion: '2025-03-26', capabilities: {}, clientInfo: { name: 't', version: '1' } });

      // Default fallback when acp.permissionPolicy is absent -> 'turbo', tiers -> 'inherit'
      const list1 = await rpc(2, 'tools/call', { name: 'list_router_models', arguments: {} });
      assert.equal(list1.result.structuredContent.acpPermissionPolicy, 'turbo');
      assert.equal(list1.result.structuredContent.tiers.coder.permissionPolicy, 'inherit');
      assert.equal(list1.result.structuredContent.tiers.routine.permissionPolicy, 'inherit');

      // Global inherit must be rejected
      const badGlobal = await rpc(3, 'tools/call', { name: 'manage_router_models', arguments: { action: 'set_permission_policy', policy: 'inherit' } });
      assert.equal(badGlobal.result.isError, true);

      // Set global policy to 'ask' via manage_router_models
      const setGlobal = await rpc(4, 'tools/call', { name: 'manage_router_models', arguments: { action: 'set_permission_policy', policy: 'ask' } });
      assert.equal(setGlobal.result.isError, undefined);
      assert.equal(setGlobal.result.structuredContent.acpPermissionPolicy, 'ask');
      assert.equal(JSON.parse(fs.readFileSync(tmpCfgPath, 'utf8')).acp.permissionPolicy, 'ask');

      // Override tier 'coder' to 'edits_only' via app_router_action
      const setTier = await rpc(5, 'tools/call', { name: 'app_router_action', arguments: { action: 'set_permission_policy', tier: 'coder', policy: 'edits_only' } });
      assert.equal(setTier.result.isError, undefined);
      assert.equal(setTier.result.structuredContent.acpPermissionPolicy, 'ask');
      assert.equal(setTier.result.structuredContent.tiers.coder.permissionPolicy, 'edits_only');
      assert.equal(setTier.result.structuredContent.tiers.routine.permissionPolicy, 'inherit');
      assert.equal(JSON.parse(fs.readFileSync(tmpCfgPath, 'utf8')).tiers.coder.permissionPolicy, 'edits_only');

      // delegate_smart_task on tier 'coder' (edits_only): edit succeeds with opt_once, execute pauses!
      const delCoderEdit = await rpc(6, 'tools/call', {
        name: 'delegate_smart_task',
        arguments: {
          task_description: `__CASES__${JSON.stringify([{ kind: 'edit', path: 'a.txt' }])}__END__`,
          working_directory: workDir,
          tier: 'coder',
          strict_tier: true,
          memory_mode: 'off',
          bugbot_mode: 'off',
          save_progress: false,
        },
      });
      assert.ok(delCoderEdit.result.content[0].text.includes('"optionId":"opt_once"'), delCoderEdit.result.content[0].text);

      const delCoderExec = await rpc(7, 'tools/call', {
        name: 'delegate_smart_task',
        arguments: {
          task_description: `__CASES__${JSON.stringify([{ kind: 'execute', rawInput: { command: 'echo 1' } }])}__END__`,
          working_directory: workDir,
          tier: 'coder',
          strict_tier: true,
          memory_mode: 'off',
          bugbot_mode: 'off',
          save_progress: false,
        },
      });
      assert.ok(delCoderExec.result.content[0].text.includes('[WYMAGANA DECYZJA SUBAGENTA]'), delCoderExec.result.content[0].text);

      // delegate_smart_task on tier 'routine' (inherits global 'ask'): edit pauses!
      const delRoutineEdit = await rpc(8, 'tools/call', {
        name: 'delegate_smart_task',
        arguments: {
          task_description: `__CASES__${JSON.stringify([{ kind: 'edit', path: 'a.txt' }])}__END__`,
          working_directory: workDir,
          tier: 'routine',
          strict_tier: true,
          memory_mode: 'off',
          bugbot_mode: 'off',
          save_progress: false,
        },
      });
      assert.ok(delRoutineEdit.result.content[0].text.includes('[WYMAGANA DECYZJA SUBAGENTA]'), delRoutineEdit.result.content[0].text);

      // Reset tier 'coder' back to 'inherit' -> deletes tiers.coder.permissionPolicy in models.json
      const resetTier = await rpc(9, 'tools/call', { name: 'app_router_action', arguments: { action: 'set_permission_policy', tier: 'coder', policy: 'inherit' } });
      assert.equal(resetTier.result.isError, undefined);
      assert.equal(resetTier.result.structuredContent.tiers.coder.permissionPolicy, 'inherit');
      assert.equal('permissionPolicy' in JSON.parse(fs.readFileSync(tmpCfgPath, 'utf8')).tiers.coder, false);
    } finally {
      srv.stdin.end();
      srv.kill();
    }
  } finally {
    try { fs.rmSync(tmp, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }); } catch { /* ignore */ }
  }
});

test('safety-rules: decideAcpPermission deny/force_ask/allow + SAFETY_BOUNDARIES_PROMPT', async () => {
  const safetyPath = SAFETY_RULES_PATH;
  if (!fs.existsSync(safetyPath)) return; // optional host-level policy
  const { decideAcpPermission, SAFETY_BOUNDARIES_PROMPT } = await import(pathToFileURL(safetyPath).href);
  const perm = (toolCall) => decideAcpPermission({ toolCall, options: [] });

  assert.equal(perm({ kind: 'edit', locations: [{ path: path.join(os.homedir(), '.qoder', 'settings.json') }] }).decision, 'deny');
  assert.equal(perm({ kind: 'execute', rawInput: { command: 'rm -rf /' } }).decision, 'deny');
  assert.equal(perm({ kind: 'execute', rawInput: { command: 'git push --force origin main' } }).decision, 'force_ask');
  assert.equal(perm({ kind: 'edit', locations: [{ path: '.env' }] }).decision, 'force_ask');
  assert.equal(perm({ kind: 'execute', rawInput: { command: 'pytest -q tests/' } }).decision, 'allow');
  assert.equal(perm({ kind: 'edit', locations: [{ path: 'src/router.mjs' }] }).decision, 'allow');

  assert.equal(typeof SAFETY_BOUNDARIES_PROMPT, 'string');
  assert.ok(SAFETY_BOUNDARIES_PROMPT.length > 100, 'boundaries prompt must be non-empty');
  assert.ok(SAFETY_BOUNDARIES_PROMPT.includes('SAFETY BOUNDARIES'));
});

test('mcp-profiles: creative profile exposed in server schema and auto-attached for creative tasks', async () => {
  const { MCP_PROFILES, needsCreativeMcp, buildMcpServersForProfile } = await import('../mcp-profiles.mjs');
  assert.ok(MCP_PROFILES.includes('creative'), 'MCP_PROFILES must include creative');

  // Pure coding task -> no creative MCP
  assert.equal(needsCreativeMcp({ taskDescription: 'Refactor parser.py and run pytest', filePaths: ['src/parser.py'] }), false);
  // Polish diacritics, app names, extensions, imagePaths -> creative MCP
  assert.equal(needsCreativeMcp({ taskDescription: 'Przygotuj nową ikonę dla aplikacji' }), true);
  assert.equal(needsCreativeMcp({ taskDescription: 'Przerób prezentację kwartalną i wyeksportuj slajdy' }), true);
  assert.equal(needsCreativeMcp({ taskDescription: 'Użyj PhotoCraft do wyostrzenia warstwy' }), true);
  assert.equal(needsCreativeMcp({ taskDescription: 'Check file', filePaths: ['assets/model.stl'] }), true);
  assert.equal(needsCreativeMcp({ taskDescription: 'Analyze screenshot', imagePaths: ['shot.png'] }), true);

  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'shr-mcp-prof-'));
  try {
    const canonPath = path.join(tmp, 'mcp.canonical.json');
    fs.writeFileSync(canonPath, JSON.stringify({
      profiles: {
        none: [],
        core: ['mnemon'],
        creative: ['forma', 'artcraft'],
      },
      mcpServers: {
        mnemon: { command: 'node', args: ['mnemon.mjs'], env: {} },
        forma: { command: 'npx', args: ['-y', '-p', 'forma-3d', 'forma-3d-mcp'], env: {} },
        artcraft: { command: 'path/to/artcraft/craft-ai-mcp.exe', args: ['--stdio'], env: {} },
      },
    }));

    const advMnemon = () => [{ name: 'mnemon', command: 'node', args: ['mnemon.mjs'], env: [] }];

    // Explicit creative profile always attaches forma + artcraft
    const explicit = buildMcpServersForProfile('creative', { canonicalPath: canonPath });
    assert.deepEqual(explicit.map((s) => s.name), ['forma', 'artcraft']);

    // Explicit none never attaches anything even on creative tasks
    const none = buildMcpServersForProfile('none', {
      canonicalPath: canonPath,
      taskDescription: 'Użyj PhotoCraft do ikony',
      imagePaths: ['a.png'],
      buildAdvancedServers: advMnemon,
      effectiveTier: 'advanced',
    });
    assert.deepEqual(none, []);

    // auto + pure coding on coder tier -> []
    const autoCode = buildMcpServersForProfile('auto', {
      canonicalPath: canonPath,
      effectiveTier: 'coder',
      taskDescription: 'Fix unit tests in auth.ts',
      buildAdvancedServers: advMnemon,
    });
    assert.deepEqual(autoCode, []);

    // auto + creative task on coder tier -> forma + artcraft
    const autoCreative = buildMcpServersForProfile('auto', {
      canonicalPath: canonPath,
      effectiveTier: 'coder',
      taskDescription: 'Wygeneruj zestaw ikon SVG i PDF',
      buildAdvancedServers: advMnemon,
    });
    assert.deepEqual(autoCreative.map((s) => s.name), ['forma', 'artcraft']);

    // auto + creative task on advanced tier -> mnemon + forma + artcraft (merged, deduped)
    const autoAdvCreative = buildMcpServersForProfile('auto', {
      canonicalPath: canonPath,
      effectiveTier: 'advanced',
      taskDescription: 'Wyrenderuj scenę 3D z teksturą PBR',
      buildAdvancedServers: advMnemon,
    });
    assert.deepEqual(autoAdvCreative.map((s) => s.name), ['mnemon', 'forma', 'artcraft']);

    // Verify server.mjs tools/list exposes creative in mcp_profile enum
    const serverPath = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', 'server.mjs');
    const child = spawn(process.execPath, [serverPath], {
      env: { ...process.env, SMART_ROUTER_MCP_CANONICAL: canonPath },
      stdio: ['pipe', 'pipe', 'pipe'],
      windowsHide: true,
    });
    const listResp = await new Promise((resolve, reject) => {
      let buf = '';
      const timer = setTimeout(() => { child.kill(); reject(new Error('server tools/list timeout')); }, 5000);
      child.stdout.on('data', (chunk) => {
        buf += chunk.toString('utf8');
        for (const line of buf.split('\n')) {
          if (!line.trim()) continue;
          try {
            const msg = JSON.parse(line);
            if (msg.id === 1) { clearTimeout(timer); resolve(msg); }
          } catch { /* wait */ }
        }
      });
      child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/list', params: {} }) + '\n');
    });
    child.kill();
    const delegateTool = listResp.result?.tools?.find((t) => t.name === 'delegate_smart_task');
    assert.ok(delegateTool, 'delegate_smart_task must be listed');
    const profileEnum = delegateTool.inputSchema?.properties?.mcp_profile?.enum || [];
    assert.ok(profileEnum.includes('creative'), 'mcp_profile enum must include creative');
    assert.ok(profileEnum.includes('rust'), 'mcp_profile enum must include rust');
    assert.ok(profileEnum.includes('go'), 'mcp_profile enum must include go');
  } finally {
    try { fs.rmSync(tmp, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }); } catch { /* ignore */ }
  }
});

test('mcp-profiles: anti-recursion guard, serena skip on opencode, ACP env conversion, missing-canonical fallback', async () => {
  const { buildMcpServersForProfile } = await import('../mcp-profiles.mjs');
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'shr-mcp-guard-'));
  try {
    const canonPath = path.join(tmp, 'mcp.canonical.json');
    fs.writeFileSync(canonPath, JSON.stringify({
      profiles: { core: ['smart-hybrid-router', 'serena', 'mnemon'] },
      mcpServers: {
        'smart-hybrid-router': { command: 'node', args: ['server.mjs'], env: {} },
        serena: { command: 'serena.exe', args: ['start-mcp-server'], env: {} },
        mnemon: { command: 'node', args: ['mnemon.mjs'], env: { MNEMON_BIN: 'C:\\bin\\mnemon.exe', LEVEL: 3 } },
      },
    }));

    // Hard anti-recursion guard: the router never hands itself to a subagent.
    const cc = buildMcpServersForProfile('core', { canonicalPath: canonPath, engineName: 'commandcode' });
    assert.deepEqual(cc.map((s) => s.name), ['serena', 'mnemon']);

    // OpenCode has native LSP (lsp: true): serena is skipped there.
    const oc = buildMcpServersForProfile('core', { canonicalPath: canonPath, engineName: 'opencode' });
    assert.deepEqual(oc.map((s) => s.name), ['mnemon']);

    // ACP mcpServers format: args array + env as [{ name, value: String }].
    assert.deepEqual(oc[0].args, ['mnemon.mjs']);
    assert.deepEqual(oc[0].env, [{ name: 'MNEMON_BIN', value: 'C:\\bin\\mnemon.exe' }, { name: 'LEVEL', value: '3' }]);

    // Missing canonical file -> fail-open to the advanced servers (still router-free).
    const fallback = buildMcpServersForProfile('core', {
      canonicalPath: path.join(tmp, 'missing.json'),
      buildAdvancedServers: () => [{ name: 'mnemon', command: 'node', args: [], env: [] }],
    });
    assert.deepEqual(fallback.map((s) => s.name), ['mnemon']);
  } finally {
    try { fs.rmSync(tmp, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }); } catch { /* ignore */ }
  }
});
function gitIn(cwd, args) {
  return execFileSync(
    'git',
    ['-c', 'core.autocrlf=false', '-c', 'user.name=test', '-c', 'user.email=t@t', ...args],
    { cwd, windowsHide: true, stdio: 'pipe' },
  );
}

function nativeChecks(result) {
  return result.checks.filter((c) => /^(?:rust|go):/.test(c.name));
}

test('quality-gate Rust/Go manifest & config toggles', () => {
  const rootsTmp = fs.mkdtempSync(path.join(os.tmpdir(), 'shr-manifest-roots-'));
  const rustTmp = fs.mkdtempSync(path.join(os.tmpdir(), 'shr-gate-rust-'));
  const jsTmp = fs.mkdtempSync(path.join(os.tmpdir(), 'shr-gate-js-'));
  try {
    // 1. findNearestManifestRoots: nested monorepo manifests (Rust crate + Go service).
    fs.mkdirSync(path.join(rootsTmp, 'native', 'app-core', 'src'), { recursive: true });
    fs.mkdirSync(path.join(rootsTmp, 'services', 'api', 'cmd'), { recursive: true });
    fs.writeFileSync(path.join(rootsTmp, 'native', 'app-core', 'Cargo.toml'), '[package]\nname = "app-core"\nversion = "0.1.0"\n', 'utf8');
    fs.writeFileSync(path.join(rootsTmp, 'native', 'app-core', 'src', 'lib.rs'), 'pub fn version() -> u8 {\n    1\n}\n', 'utf8');
    fs.writeFileSync(path.join(rootsTmp, 'services', 'api', 'go.mod'), 'module example.com/api\n\ngo 1.21\n', 'utf8');
    fs.writeFileSync(path.join(rootsTmp, 'services', 'api', 'cmd', 'main.go'), 'package main\n\nfunc main() {}\n', 'utf8');

    const cargoRoots = findNearestManifestRoots(rootsTmp, ['native/app-core/src/lib.rs', 'native/app-core/Cargo.toml'], 'Cargo.toml');
    assert.equal(cargoRoots.length, 1, 'nested Cargo.toml must collapse into a single manifest root');
    assert.equal(path.relative(rootsTmp, cargoRoots[0].rootDir).replace(/\\/g, '/'), 'native/app-core');
    assert.deepEqual([...cargoRoots[0].files].sort(), ['Cargo.toml', 'src/lib.rs']);

    const goRoots = findNearestManifestRoots(rootsTmp, ['services/api/cmd/main.go'], 'go.mod');
    assert.equal(goRoots.length, 1);
    assert.equal(path.relative(rootsTmp, goRoots[0].rootDir).replace(/\\/g, '/'), 'services/api');
    assert.deepEqual(goRoots[0].files, ['cmd/main.go']);

    assert.deepEqual(findNearestManifestRoots(rootsTmp, ['app.js'], 'Cargo.toml'), [], 'no manifest -> []');
    assert.deepEqual(findNearestManifestRoots(rootsTmp, ['../outside.rs'], 'Cargo.toml'), [], 'outside cwd -> []');
    assert.deepEqual(findNearestManifestRoots(rootsTmp, ['native/app-core/src/lib.rs'], '  '), [], 'empty manifest -> []');

    // 2. Isolation: a JS-only repo must never emit rust:*/go:* checks.
    fs.writeFileSync(path.join(jsTmp, 'app.js'), 'export const add = (a, b) => a + b;\n', 'utf8');
    gitIn(jsTmp, ['init', '-q']);
    gitIn(jsTmp, ['add', '-A']);
    gitIn(jsTmp, ['commit', '-q', '-m', 'init']);
    const jsGate = runQualityGate({ cwd: jsTmp, paths: ['app.js'] });
    assert.deepEqual(nativeChecks(jsGate), [], `unexpected native checks: ${jsGate.checks.map((c) => c.name).join(', ')}`);

    // 3. Rust: PROD_UNWRAP fails the gate (exit 2); a clean formatted file passes audit + fmt.
    fs.mkdirSync(path.join(rustTmp, 'src'), { recursive: true });
    fs.mkdirSync(path.join(rustTmp, '.agents'), { recursive: true });
    fs.writeFileSync(path.join(rustTmp, 'Cargo.toml'), '[package]\nname = "gate_probe"\nversion = "0.1.0"\nedition = "2021"\n', 'utf8');
    fs.writeFileSync(path.join(rustTmp, 'src', 'lib.rs'), 'pub fn version() -> &\'static str {\n    "0.1.0"\n}\n', 'utf8');
    fs.writeFileSync(path.join(rustTmp, '.agents', 'bugbot.json'), JSON.stringify({ rustClippy: 'off', rustTests: 'off' }), 'utf8');
    gitIn(rustTmp, ['init', '-q']);
    gitIn(rustTmp, ['add', '-A']);
    gitIn(rustTmp, ['commit', '-q', '-m', 'init']);

    // Keep the edit uncommitted: `ohmyrust audit --changed` scans git-modified files only.
    fs.writeFileSync(path.join(rustTmp, 'src', 'lib.rs'), 'pub fn parse(s: &str) -> usize {\n    s.parse::<usize>().unwrap()\n}\n', 'utf8');
    const broken = runQualityGate({ cwd: rustTmp, paths: ['src/lib.rs'] });
    const brokenAudit = broken.checks.find((c) => c.name === 'rust:ohmyrust-audit');
    assert.ok(brokenAudit, `missing rust:ohmyrust-audit: ${broken.summary}`);
    assert.equal(brokenAudit.status, 'FAIL', broken.summary);
    assert.equal(brokenAudit.exitCode, 2, broken.summary);
    assert.match(brokenAudit.detail, /PROD_UNWRAP/, brokenAudit.detail);
    assert.equal(broken.ok, false, broken.summary);

    fs.writeFileSync(path.join(rustTmp, 'src', 'lib.rs'), 'pub fn parse(s: &str) -> usize {\n    s.parse::<usize>().unwrap_or(0)\n}\n', 'utf8');
    const fixed = runQualityGate({ cwd: rustTmp, paths: ['src/lib.rs'] });
    const fixedAudit = fixed.checks.find((c) => c.name === 'rust:ohmyrust-audit');
    const fixedFmt = fixed.checks.find((c) => c.name === 'rust:fmt');
    assert.equal(fixedAudit?.status, 'PASS', fixed.summary);
    assert.equal(fixedAudit?.exitCode, 0, fixed.summary);
    assert.equal(fixedFmt?.status, 'PASS', fixed.summary);
    assert.equal(fixed.ok, true, fixed.summary);

    // 4. Every Rust switch off -> every Rust check SKIPPED (never a false PASS, no cargo test).
    fs.writeFileSync(
      path.join(rustTmp, '.agents', 'bugbot.json'),
      JSON.stringify({ rustAudit: 'off', rustFmt: 'off', rustClippy: 'off', rustTests: 'off' }),
      'utf8',
    );
    const allOff = runQualityGate({ cwd: rustTmp, paths: ['src/lib.rs'] });
    assert.deepEqual(nativeChecks(allOff).map((c) => c.name).sort(), ['rust:clippy', 'rust:fmt', 'rust:ohmyrust-audit']);
    assert.ok(nativeChecks(allOff).every((c) => c.status === 'SKIPPED'), allOff.summary);
    assert.ok(!allOff.checks.some((c) => c.name === 'tests:cargo-targeted'), allOff.summary);
  } finally {
    for (const dir of [rootsTmp, rustTmp, jsTmp]) {
      try { fs.rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }); } catch { /* ignore */ }
    }
  }
});

test('quality-gate Go audit/gofmt/vet/targeted tests + MCP_PROFILES rust/go', () => {
  const goTmp = fs.mkdtempSync(path.join(os.tmpdir(), 'shr-gate-go-'));
  try {
    fs.mkdirSync(path.join(goTmp, 'pkg'), { recursive: true });
    fs.mkdirSync(path.join(goTmp, '.agents'), { recursive: true });
    fs.writeFileSync(path.join(goTmp, 'go.mod'), 'module example.com/gateprobe\n\ngo 1.21\n', 'utf8');
    fs.writeFileSync(path.join(goTmp, 'pkg', 'calc.go'), 'package pkg\n\nfunc Add(a, b int) int {\n\tif a == 0 {\n\t\tpanic("boom")\n\t}\n\treturn a + b\n}\n', 'utf8');
    fs.writeFileSync(path.join(goTmp, 'pkg', 'calc_test.go'), 'package pkg\n\nimport "testing"\n\nfunc TestAdd(t *testing.T) {\n\tif got := Add(2, 3); got != 5 {\n\t\tt.Fatalf("Add(2, 3) = %d, want 5", got)\n\t}\n}\n', 'utf8');
    fs.writeFileSync(path.join(goTmp, '.agents', 'bugbot.json'), JSON.stringify({ goLint: 'off' }), 'utf8');
    gitIn(goTmp, ['init', '-q']);
    gitIn(goTmp, ['add', '-A']);
    gitIn(goTmp, ['commit', '-q', '-m', 'init']);

    const paths = ['go.mod', 'pkg/calc.go', 'pkg/calc_test.go'];
    const broken = runQualityGate({ cwd: goTmp, paths });
    const brokenAudit = broken.checks.find((c) => c.name === 'go:ohmygo-audit');
    assert.ok(brokenAudit, `missing go:ohmygo-audit: ${broken.summary}`);
    assert.equal(brokenAudit.status, 'FAIL', broken.summary);
    assert.equal(brokenAudit.exitCode, 2, broken.summary);
    assert.equal(broken.ok, false, broken.summary);

    // Remove the panic and keep the file gofmt-clean: audit, gofmt, vet and targeted tests pass.
    fs.writeFileSync(path.join(goTmp, 'pkg', 'calc.go'), 'package pkg\n\nfunc Add(a, b int) int {\n\treturn a + b\n}\n', 'utf8');
    const fixed = runQualityGate({ cwd: goTmp, paths });
    for (const name of ['go:ohmygo-audit', 'go:gofmt', 'go:vet', 'tests:go-targeted']) {
      const check = fixed.checks.find((c) => c.name === name);
      assert.ok(check, `missing ${name}: ${fixed.summary}`);
      assert.equal(check.status, 'PASS', `${name} -> ${check.status}\n${fixed.summary}`);
    }
    assert.equal(fixed.ok, true, fixed.summary);

    // goAudit: "off" must force the audit check to SKIPPED even when ohmygo is installed.
    fs.writeFileSync(path.join(goTmp, '.agents', 'bugbot.json'), JSON.stringify({ goAudit: 'off', goLint: 'off' }), 'utf8');
    const auditOff = runQualityGate({ cwd: goTmp, paths });
    assert.equal(auditOff.checks.find((c) => c.name === 'go:ohmygo-audit')?.status, 'SKIPPED', auditOff.summary);

    assert.ok(MCP_PROFILES.includes('rust'), 'MCP_PROFILES must include rust');
    assert.ok(MCP_PROFILES.includes('go'), 'MCP_PROFILES must include go');
  } finally {
    try { fs.rmSync(goTmp, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }); } catch { /* ignore */ }
  }
});

test('ACP turbo fixes: progressPath allowlist, write/shell kinds, safe outside read, pauseReason, monitor heartbeat', async () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'shr-acp-fixes-'));
  const workDir = path.join(tmp, 'workspace');
  const runsDir = path.join(tmp, 'runs');
  const externalDir = path.join(tmp, 'external');
  fs.mkdirSync(workDir, { recursive: true });
  fs.mkdirSync(runsDir, { recursive: true });
  fs.mkdirSync(externalDir, { recursive: true });
  const progressFile = path.join(runsDir, '20261215-test-run.md');
  const externalSpec = path.join(externalDir, 'spec.md');
  const externalSecret = path.join(externalDir, '.env');
  const externalWrite = path.join(externalDir, 'other.txt');
  fs.writeFileSync(progressFile, '# Run Progress\n', 'utf8');
  fs.writeFileSync(externalSpec, '# Spec\n', 'utf8');
  fs.writeFileSync(externalSecret, 'API_KEY=secret\n', 'utf8');

  const mockAcp = path.join(tmp, 'mock-acp-fixes.mjs');
  fs.writeFileSync(mockAcp, `
    import readline from 'node:readline';
    const rl = readline.createInterface({ input: process.stdin });
    const send = (o) => process.stdout.write(JSON.stringify(o) + '\\n');
    let promptId = null;
    let queue = [];
    let idx = 0;
    let delayMs = 0;
    const chosen = [];
    function nextPerm() {
      if (idx >= queue.length) {
        const finish = () => {
          send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId: 'fix-s1', update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: JSON.stringify(chosen) } } } });
          send({ jsonrpc: '2.0', id: promptId, result: { stopReason: 'end_turn' } });
        };
        if (delayMs > 0) setTimeout(finish, delayMs);
        else finish();
        return;
      }
      const item = queue[idx];
      const options = [
        { optionId: 'opt_once', kind: 'allow_once', name: 'Allow once' },
        { optionId: 'opt_always', kind: 'allow_always', name: 'Allow always' },
        { optionId: 'opt_reject', kind: 'reject_once', name: 'Reject' },
      ];
      send({
        jsonrpc: '2.0',
        id: 200 + idx,
        method: 'session/request_permission',
        params: {
          sessionId: 'fix-s1',
          toolCall: {
            kind: item.kind,
            title: item.title || item.kind,
            rawInput: item.rawInput || (item.path ? { file_path: item.path } : {}),
            locations: item.path ? [{ path: item.path }] : [],
          },
          options,
        },
      });
    }
    rl.on('line', (line) => {
      if (!line.trim()) return;
      const m = JSON.parse(line);
      if (m.method === 'initialize') return send({ jsonrpc: '2.0', id: m.id, result: { protocolVersion: 1 } });
      if (m.method === 'session/new') return send({ jsonrpc: '2.0', id: m.id, result: { sessionId: 'fix-s1', modes: { availableModes: [{ id: 'accept-edits' }] } } });
      if (m.method === 'session/set_config_option' || m.method === 'session/set_model' || m.method === 'session/set_mode') {
        return send({ jsonrpc: '2.0', id: m.id, result: {} });
      }
      if (m.method === 'session/prompt') {
        promptId = m.id;
        const txt = (m.params?.prompt || []).map((p) => p.text || '').join('');
        const match = txt.match(/__CASES__(.+?)__END__/);
        const cfg = match ? JSON.parse(match[1]) : { cases: [], delayMs: 0 };
        queue = cfg.cases || [];
        delayMs = cfg.delayMs || 0;
        idx = 0;
        return nextPerm();
      }
      if (m.id === 200 + idx && m.result?.outcome?.outcome === 'selected') {
        chosen.push({ kind: queue[idx].kind, optionId: m.result.outcome.optionId });
        idx += 1;
        return nextPerm();
      }
    });
  `, 'utf8');

  const baseAcpCfg = {
    engine: 'fake',
    nodePath: process.execPath,
    cliScript: mockAcp,
    args: [],
    blockedWritePaths: [path.join(os.homedir(), '.qoder')],
    stripEnvPrefixes: [],
    stripEnvExact: [],
  };
  const baseRoute = { id: 'fake-fixes', type: 'acp', engine: 'fake', model: 'm1', timeoutMs: 10000 };

  const runCases = async (cases, opts = {}) => {
    const res = await runAcp({
      route: opts.route || baseRoute,
      acpCfg: baseAcpCfg,
      task: `__CASES__${JSON.stringify({ cases, delayMs: opts.delayMs || 0 })}__END__`,
      cwd: workDir,
      allowEdits: opts.allowEdits !== false,
      allowProtected: false,
      filePaths: [],
      permissionPolicy: opts.permissionPolicy || 'turbo',
      progressPath: opts.progressPath !== undefined ? opts.progressPath : progressFile,
      monitorIntervalMs: opts.monitorIntervalMs !== undefined ? opts.monitorIntervalMs : 0,
      onProgress: opts.onProgress || null,
    });
    if (res.status === 'needs_decision' && res.sessionId) cancelPausedSession(res.sessionId);
    return res;
  };

  try {
    // 1. progressPath outside cwd (read + write/edit), write/create/patch/shell/bash kinds, and safe outside read all auto-approve in turbo
    const rOk = await runCases([
      { kind: 'read', path: progressFile },
      { kind: 'edit', path: progressFile },
      { kind: 'write', path: progressFile },
      { kind: 'write', path: 'in_cwd.txt' },
      { kind: 'create', path: 'new_in_cwd.txt' },
      { kind: 'patch', path: 'in_cwd.txt' },
      { kind: 'shell', rawInput: { command: 'echo ok' } },
      { kind: 'bash', rawInput: { command: 'echo hi' } },
      { kind: 'read', path: externalSpec },
    ]);
    assert.equal(rOk.status, 'ok', rOk.error || rOk.message);
    const chosen = JSON.parse(rOk.text);
    assert.deepEqual(chosen.map((x) => x.optionId), Array(9).fill('opt_always'));

    // 2. Writing to any OTHER file outside cwd still pauses with clear pauseReason
    const rOutsideWrite = await runCases([{ kind: 'write', path: externalWrite }]);
    assert.equal(rOutsideWrite.status, 'needs_decision', 'write outside cwd (not progressPath) must pause');
    assert.ok(String(rOutsideWrite.pauseReason || '').startsWith('outside_cwd:'), `expected outside_cwd pauseReason, got: ${rOutsideWrite.pauseReason}`);
    assert.ok(rOutsideWrite.message.includes('[powód: outside_cwd:'), rOutsideWrite.message);

    // 3. Reading sensitive file (.env) outside cwd pauses with sensitive_read
    const rSecretRead = await runCases([{ kind: 'read', path: externalSecret }]);
    assert.equal(rSecretRead.status, 'needs_decision', 'reading .env outside cwd must pause');
    assert.ok(String(rSecretRead.pauseReason || '').startsWith('sensitive_read:'), `expected sensitive_read pauseReason, got: ${rSecretRead.pauseReason}`);

    // 4. Safety-rules still catch destructive commands sent with synonym kind ('bash'/'shell')
    if (fs.existsSync(SAFETY_RULES_PATH)) {
      const rBashRm = await runCases([{ kind: 'bash', rawInput: { command: 'rm -rf /' } }]);
      assert.equal(rBashRm.status, 'ok', 'safety deny on bash rm -rf / must hard-reject without pausing');
      assert.deepEqual(JSON.parse(rBashRm.text).map((x) => x.optionId), ['opt_reject']);
    }

    // 5. Monitor heartbeat emits progress events and timeoutMs: 0 does not kill an active session
    const events = [];
    const rMon = await runCases([], {
      route: { ...baseRoute, timeoutMs: 0 },
      delayMs: 180,
      monitorIntervalMs: 50,
      onProgress: (ev) => events.push(ev),
    });
    assert.equal(rMon.status, 'ok', rMon.error);
    assert.ok(events.some((e) => e.type === 'monitor'), `expected monitor heartbeat event, got: ${JSON.stringify(events)}`);
  } finally {
    try { fs.rmSync(tmp, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }); } catch { /* ignore */ }
  }
});
