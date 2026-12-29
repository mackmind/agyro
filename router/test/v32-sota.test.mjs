// Comprehensive test suite for agyro v3.2.0 (K-1..K-7, O-1..O-6, SOTA-1..SOTA-7, adversarial review).
import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { loadConfig, selectRoutes, routeFamily } from '../config-loader.mjs';
import { createIsolatedWorktree, extractWorktreePatch, applyWorktreePatch, removeIsolatedWorktree } from '../worktree-manager.mjs';
import { getChangedFiles, getDiffText, runQualityGateAsync } from '../quality-gate.mjs';
import { classifyTaskComplexity } from '../task-classifier.mjs';
import { createCircuitBreakerStore } from '../circuit-breaker.mjs';
import { buildCapabilitiesReport } from '../capabilities.mjs';
import { runAcp } from '../acp-client.mjs';
import { acquireEngineLease, getBusyEnginesSnapshot, getActiveLeasesSnapshot } from '../engine-lease.mjs';
import { parsePatchBlocks, applyPatchBlocks } from '../patch-applier.mjs';
import { runWorktreeTournament } from '../tournament-runner.mjs';
import { buildOneHopSymbolBlock } from '../symbol-graph.mjs';
import { sliceAroundSymbols, packRestFiles } from '../context-pack.mjs';
import { inferTaskContext, computeBanditScores } from '../bandit-router.mjs';
import { validateVerifyCommand, runVerifyCommand } from '../verify-runner.mjs';
import { rememberApprovedCandidates, recallSharedMemory } from '../memory-bridge.mjs';
import { runDiffReview } from '../diff-reviewer.mjs';
import http from 'node:http';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const SERVER = path.join(HERE, '..', 'server.mjs');

function makeTempGitRepo(prefix = 'agyro-v32-') {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), prefix));
  execFileSync('git', ['init', '-b', 'main'], { cwd: dir, windowsHide: true });
  execFileSync('git', ['config', 'user.email', 'test@example.com'], { cwd: dir, windowsHide: true });
  execFileSync('git', ['config', 'user.name', 'Test'], { cwd: dir, windowsHide: true });
  fs.writeFileSync(path.join(dir, 'a.js'), 'export const a = 1;\n', 'utf8');
  execFileSync('git', ['add', '.'], { cwd: dir, windowsHide: true });
  execFileSync('git', ['commit', '-m', 'init'], { cwd: dir, windowsHide: true });
  return dir;
}

test('K-1: worktree-manager handles untracked files, mutex apply, and clean removal', async () => {
  const repo = makeTempGitRepo('agyro-wt-test-');
  try {
    const wt = await createIsolatedWorktree(repo, 'untracked-test');
    assert.equal(wt.ok, true);
    assert.ok(wt.worktreeDir && wt.path === wt.worktreeDir);
    fs.writeFileSync(path.join(wt.worktreeDir, 'new_file.js'), 'export const b = 2;\n', 'utf8');
    const patchRes = await extractWorktreePatch(wt);
    assert.equal(patchRes.ok, true);
    assert.ok(patchRes.patch.includes('new_file.js'), 'untracked file must be included in worktree patch');
    const applied = await applyWorktreePatch(repo, patchRes.patch);
    assert.equal(applied.ok, true);
    assert.equal(applied.applied, true);
    assert.ok(fs.existsSync(path.join(repo, 'new_file.js')));
    await removeIsolatedWorktree(repo, wt.worktreeDir); // string-alias safety
    assert.equal(fs.existsSync(wt.baseDir), false);
  } finally {
    fs.rmSync(repo, { recursive: true, force: true });
  }
});

test('K-2: selectRoutes adaptive & bandit sort preserve tier -> fallbackTier hierarchy', () => {
  const cfg = {
    routing: { strategy: 'adaptive', minSamples: 5 },
    acp: { stripEnvExact: [], stripEnvPrefixes: [] },
    tiers: {
      advanced: { routes: ['adv-slow'], fallbackTier: 'routine' },
      routine: { routes: ['rt-fast'], fallbackTier: null },
    },
    cascade: [
      { id: 'adv-slow', enabled: true, type: 'openai_chat', baseUrl: 'https://x/v1', apiKeyEnv: 'K', model: 'm-adv' },
      { id: 'rt-fast', enabled: true, type: 'openai_chat', baseUrl: 'https://x/v1', apiKeyEnv: 'K', model: 'm-rt' },
    ],
  };
  const adaptiveScores = {
    'adv-slow': { samples: 10, eligible: true, score: 0.72 },
    'rt-fast': { samples: 10, eligible: true, score: 0.99 },
  };
  const ranked = selectRoutes(cfg, { tier: 'advanced', adaptiveScores, routingStrategy: 'adaptive' });
  assert.equal(ranked[0].id, 'adv-slow', 'fast routine route must never jump ahead of primary advanced tier');
  assert.equal(ranked[1].id, 'rt-fast');
});

test('K-3: classifyTaskComplexity respects cwd, allowEdits, and goalMode', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'agyro-cls-'));
  try {
    fs.writeFileSync(path.join(tmp, 'big.js'), 'x'.repeat(130_000), 'utf8');
    const c1 = classifyTaskComplexity({ taskDescription: 'fix bug', filePaths: ['big.js'], cwd: tmp, goalMode: true });
    assert.equal(c1.suggestedTier, 'advanced');
    const c2 = classifyTaskComplexity({ taskDescription: 'quick check summarize this note', allowEdits: false });
    assert.equal(c2.suggestedTier, 'routine');
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('K-4: getChangedFiles & getDiffText with baseRef include NEW untracked files only', () => {
  const repo = makeTempGitRepo('agyro-snap-test-');
  try {
    // Capture a pre-edit snapshot containing a pre-existing untracked file `old_untracked.txt`.
    fs.writeFileSync(path.join(repo, 'old_untracked.txt'), 'old\n', 'utf8');
    const tmpIdx = path.join(repo, '.git', 'tmp-snap-idx');
    const env = { ...process.env, GIT_INDEX_FILE: tmpIdx };
    execFileSync('git', ['add', '-A'], { cwd: repo, env, windowsHide: true });
    const tree = execFileSync('git', ['write-tree'], { cwd: repo, env, encoding: 'utf8', windowsHide: true }).trim();
    const commit = execFileSync('git', ['commit-tree', tree, '-m', 'snap'], { cwd: repo, encoding: 'utf8', windowsHide: true }).trim();
    const snapRef = 'refs/agy-checkpoints/test-k4';
    execFileSync('git', ['update-ref', snapRef, commit], { cwd: repo, windowsHide: true });
    try { fs.unlinkSync(tmpIdx); } catch { /* ignore */ }

    // Now simulate agent creating a brand-new untracked file.
    fs.writeFileSync(path.join(repo, 'agent_new.js'), 'export const c = 3;\n', 'utf8');
    const files = getChangedFiles(repo, { baseRef: snapRef });
    assert.ok(files.includes('agent_new.js'), 'new untracked file must be included');
    assert.ok(!files.includes('old_untracked.txt'), 'pre-existing untracked in snapshot must be excluded');
    const diff = getDiffText(repo, { baseRef: snapRef });
    assert.ok(diff.diff.includes('agent_new.js'));
  } finally {
    fs.rmSync(repo, { recursive: true, force: true });
  }
});

test('K-6 & K-7: capabilities jules post-sunset removed + CB acquireProbe/releaseProbe', () => {
  const cfg = {
    acp: { stripEnvExact: [], stripEnvPrefixes: [] },
    cascade: [{ id: 'r1', enabled: true, type: 'openai_chat', baseUrl: 'https://x/v1', apiKeyEnv: 'K_TEST_MISSING', model: 'm1' }],
    tiers: { coder: { routes: ['r1'], fallbackTier: null } },
  };
  const cap = buildCapabilitiesReport(cfg, { now: Date.parse('2027-01-05T00:00:00Z') });
  assert.equal(cap.proCapabilities.jules.status, 'removed');
  assert.ok(cap.markdown.includes('**jules**: removed'));

  const cb = createCircuitBreakerStore();
  cb.recordFailure('r-half', { kind: 'rate_limit', retryAfterMs: 1000, now: 1000 });
  assert.equal(cb.acquireProbe('r-half', { now: 3000 }), true);
  assert.equal(cb.acquireProbe('r-half', { now: 3100 }), false);
  cb.releaseProbe('r-half');
  assert.equal(cb.acquireProbe('r-half', { now: 3200 }), true);
});

test('O-1: runAcp keepAlive reuses the same child PID for follow-up turn', async () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'agyro-keepalive-'));
  const mockShim = path.join(tmp, 'mock-acp.mjs');
  fs.writeFileSync(mockShim, `
    import readline from 'node:readline';
    const rl = readline.createInterface({ input: process.stdin });
    let turns = 0;
    rl.on('close', () => process.exit(0));
    rl.on('line', (line) => {
      const m = JSON.parse(line);
      if (m.method === 'initialize') process.stdout.write(JSON.stringify({ jsonrpc:'2.0', id:m.id, result:{ protocolVersion:1 } })+'\\n');
      else if (m.method === 'session/new') process.stdout.write(JSON.stringify({ jsonrpc:'2.0', id:m.id, result:{ sessionId:'s1' } })+'\\n');
      else if (m.method === 'session/prompt') {
        turns++;
        process.stdout.write(JSON.stringify({ jsonrpc:'2.0', method:'session/update', params:{ sessionId:'s1', update:{ sessionUpdate:'agent_message_chunk', content:{ type:'text', text:'turn='+turns+' pid='+process.pid } } } })+'\\n');
        process.stdout.write(JSON.stringify({ jsonrpc:'2.0', id:m.id, result:{ stopReason:'end_turn' } })+'\\n');
      } else if (m.id !== undefined) {
        process.stdout.write(JSON.stringify({ jsonrpc:'2.0', id:m.id, result:{} })+'\\n');
      }
    });
  `, 'utf8');
  try {
    const r1 = await runAcp({
      route: { id: 'mock', model: 'm', timeoutMs: 10000 },
      acpCfg: { nodePath: process.execPath, cliScript: mockShim, args: [], stripEnvExact: [], stripEnvPrefixes: [] },
      task: 'first', cwd: os.tmpdir(), allowEdits: true, allowProtected: false, filePaths: [], keepAlive: true,
    });
    assert.equal(r1.status, 'ok', r1.error);
    assert.ok(r1.text.includes('turn=1'));
    assert.ok(r1.liveSession);
    const r2 = await r1.liveSession.promptFollowUp('second');
    assert.equal(r2.status, 'ok', r2.error);
    assert.ok(r2.text.includes('turn=2'));
    assert.equal(r1.text.match(/pid=(\d+)/)[1], r2.text.match(/pid=(\d+)/)[1], 'must reuse exact same process PID');
    r1.liveSession.close({ graceful: false });
    await new Promise((r) => setTimeout(r, 250));
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true, maxRetries: 10, retryDelay: 150 });
  }
});

test('O-2: runQualityGateAsync passes valid JS repo asynchronously', async () => {
  const repo = makeTempGitRepo('agyro-qga-');
  try {
    fs.writeFileSync(path.join(repo, 'ok.mjs'), 'export const x = 42;\n', 'utf8');
    const res = await runQualityGateAsync({ cwd: repo });
    assert.equal(res.ok, true);
    assert.ok(res.checks.some((c) => c.name === 'js:node-check' && c.status === 'PASS'));
  } finally {
    fs.rmSync(repo, { recursive: true, force: true });
  }
});

test('O-3: loadConfig caches by mtime+size and reloads immediately on change', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'agyro-cfgc-'));
  try {
    const p = path.join(tmp, 'models.json');
    fs.writeFileSync(p, JSON.stringify({ acp: { permissionPolicy: 'ask' }, cascade: [{ id: 'a', type: 'acp', model: 'm1' }] }));
    const c1 = loadConfig(p);
    assert.equal(c1.acp.permissionPolicy, 'ask');
    c1.acp.permissionPolicy = 'mutated';
    const c2 = loadConfig(p);
    assert.equal(c2.acp.permissionPolicy, 'ask', 'returned config must be cloned');
    fs.writeFileSync(p, JSON.stringify({ acp: { permissionPolicy: 'turbo' }, cascade: [{ id: 'a', type: 'acp', model: 'm1' }, { id: 'b', type: 'acp', model: 'm2' }] }));
    const c3 = loadConfig(p);
    assert.equal(c3.acp.permissionPolicy, 'turbo');
    assert.equal(c3.cascade.length, 2);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('O-6: engine-lease enforces freebuff singleton concurrency cap', () => {
  const locksDir = fs.mkdtempSync(path.join(os.tmpdir(), 'agyro-locks-'));
  try {
    const l1 = acquireEngineLease('freebuff', { taskId: 't1', locksDir });
    assert.equal(l1.acquired, true);
    const l2 = acquireEngineLease('freebuff', { taskId: 't2', locksDir });
    assert.equal(l2.acquired, false);
    assert.equal(getBusyEnginesSnapshot({ locksDir }).freebuff, true);
    assert.equal(getActiveLeasesSnapshot({ locksDir }).length, 1);
    l1.release();
    assert.equal(getBusyEnginesSnapshot({ locksDir }).freebuff, undefined);
    const l3 = acquireEngineLease('freebuff', { taskId: 't3', locksDir });
    assert.equal(l3.acquired, true);
    l3.release();
  } finally {
    fs.rmSync(locksDir, { recursive: true, force: true });
  }
});

test('SOTA-1: patch-applier exact, normalized, new-file, and path-traversal block', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'agyro-patch-'));
  try {
    fs.writeFileSync(path.join(tmp, 'f.js'), 'function hi() {\r\n  return 1;\r\n}\r\n', 'utf8');
    const txt = [
      'FILE: f.js',
      '<<<<<<< SEARCH',
      'function hi() {',
      '  return 1;',
      '}',
      '=======',
      'function hi() {',
      '  return 2;',
      '}',
      '>>>>>>> REPLACE',
      'FILE: created.js',
      '<<<<<<< SEARCH',
      '=======',
      'export const created = true;',
      '>>>>>>> REPLACE',
    ].join('\n');
    const blocks = parsePatchBlocks(txt);
    assert.equal(blocks.length, 2);
    const res = applyPatchBlocks({ blocks, cwd: tmp });
    assert.equal(res.ok, true);
    assert.ok(fs.readFileSync(path.join(tmp, 'f.js'), 'utf8').includes('return 2;'));
    assert.ok(fs.readFileSync(path.join(tmp, 'created.js'), 'utf8').includes('created = true'));

    const traversal = applyPatchBlocks({ blocks: [{ file: '../escape.js', search: '', replace: 'bad' }], cwd: tmp });
    assert.equal(traversal.ok, false);
    assert.equal(traversal.failedBlocks.length, 1);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('SOTA-2: tournament-runner picks W1-passing candidate and applies winner', async () => {
  const repo = makeTempGitRepo('agyro-tourn-');
  try {
    const res = await runWorktreeTournament({
      cfg: { acp: {}, cascade: [] },
      cwd: repo,
      routes: [
        { id: 'bad-ds', type: 'acp', family: 'deepseek', model: 'm1' },
        { id: 'good-meta', type: 'acp', family: 'meta', model: 'm2' },
      ],
      maxCandidates: 2,
      runCandidateFn: async ({ route, worktreeDir }) => {
        if (route.id === 'bad-ds') {
          fs.writeFileSync(path.join(worktreeDir, 'broken.mjs'), 'export const = ;\n', 'utf8');
          return { ok: true, text: 'broken attempt' };
        }
        fs.writeFileSync(path.join(worktreeDir, 'fixed.mjs'), 'export const ok = true;\n', 'utf8');
        return { ok: true, text: 'good attempt' };
      },
    });
    assert.equal(res.ok, true);
    assert.equal(res.winner.route.id, 'good-meta');
    assert.ok(fs.existsSync(path.join(repo, 'fixed.mjs')));
    assert.ok(!fs.existsSync(path.join(repo, 'broken.mjs')));
  } finally {
    fs.rmSync(repo, { recursive: true, force: true });
  }
});

test('SOTA-3: symbol-graph resolves 1-hop import and sliceAroundSymbols keeps matched lines', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'agyro-sym-'));
  try {
    fs.writeFileSync(path.join(tmp, 'helper.mjs'), 'export function computeScore(x) { return x * 2; }\nexport const MAGIC = 7;\n', 'utf8');
    fs.writeFileSync(path.join(tmp, 'main.mjs'), "import { computeScore } from './helper.mjs';\nconsole.log(computeScore(3));\n", 'utf8');
    const block = buildOneHopSymbolBlock({ filePaths: ['main.mjs'], cwd: tmp });
    assert.ok(block.includes('Imported Local Signatures'));
    assert.ok(block.includes('computeScore'));

    const longLines = Array.from({ length: 300 }, (_, i) => (i === 150 ? 'function targetSymbolNeedle() { return 99; }' : `const line_${i} = ${i};`)).join('\n');
    const sliced = sliceAroundSymbols(longLines, 1200, ['targetSymbolNeedle'], 5);
    assert.ok(sliced.includes('targetSymbolNeedle'));
    const packed = packRestFiles({ filePaths: ['main.mjs'], cwd: tmp, mode: 'auto', taskQuery: 'computeScore' });
    assert.ok(packed.text.includes('computeScore'));
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('SOTA-4: bandit-router deterministic Thompson Sampling prefers reliable route', () => {
  assert.equal(inferTaskContext({ filePaths: ['src/app.py'] }).langFamily, 'python');
  assert.equal(inferTaskContext({ filePaths: ['player.gd'] }).langFamily, 'gdscript');
  const now = Date.now();
  const entries = [];
  for (let i = 0; i < 12; i++) {
    entries.push({ ts: new Date(now - i * 1000).toISOString(), routeId: 'good', kind: 'delegate', status: 'ok', durationMs: 2000, w1Passed: true });
    entries.push({ ts: new Date(now - i * 1000).toISOString(), routeId: 'bad', kind: 'delegate', status: 'error', durationMs: 50000 });
  }
  const scores = computeBanditScores({ entries, langFamily: 'js_ts', kind: 'delegate', now, rng: () => 0.5 });
  assert.ok(scores.good.meanScore > scores.bad.meanScore);
  assert.ok(scores.good.sampledScore > scores.bad.sampledScore);
});

test('SOTA-5: verify-runner runs allowlisted node --test and blocks metacharacters / node -e', async () => {
  assert.equal(validateVerifyCommand('node -e "process.exit(0)"').allowed, false);
  assert.equal(validateVerifyCommand('node --test && dir').allowed, false);
  assert.equal(validateVerifyCommand('pytest -q').allowed, true);
  assert.equal(validateVerifyCommand('node --test').allowed, true);

  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'agyro-vr-'));
  try {
    fs.writeFileSync(path.join(tmp, 'sample.test.mjs'), "import test from 'node:test'; import assert from 'node:assert/strict'; test('ok', () => assert.equal(1, 1));\n", 'utf8');
    const r = await runVerifyCommand('node --test sample.test.mjs', { cwd: tmp });
    assert.equal(r.allowed, true);
    assert.equal(r.ok, true);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('2.6 Adversarial review: merges findings from 2 distinct non-author families', async () => {
  process.env.TEST_ADV_KEY = 'dummy-adv-key-12345678';
  const srv = http.createServer(async (req, res) => {
    let body = '';
    for await (const c of req) body += c;
    const j = JSON.parse(body);
    const msg = j.model === 'm-alpha'
      ? '## Blocking\n- `a.js:1` — alpha race -> fix lock'
      : '## Blocking\n- `b.js:2` — beta null deref -> guard null';
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ choices: [{ message: { content: msg } }], usage: { prompt_tokens: 10, completion_tokens: 10 } }));
  });
  await new Promise((r) => srv.listen(0, '127.0.0.1', r));
  const port = srv.address().port;
  try {
    const cfg = {
      acp: {},
      cascade: [
        { id: 'r-alpha', enabled: true, type: 'openai_chat', family: 'meta', baseUrl: `http://127.0.0.1:${port}/v1`, apiKeyEnv: 'TEST_ADV_KEY', model: 'm-alpha', disableStream: true },
        { id: 'r-beta', enabled: true, type: 'openai_chat', family: 'deepseek', baseUrl: `http://127.0.0.1:${port}/v1`, apiKeyEnv: 'TEST_ADV_KEY', model: 'm-beta', disableStream: true },
      ],
      tiers: { reviewer: { routes: ['r-alpha', 'r-beta'], fallbackTier: null } },
    };
    const res = await runDiffReview({
      cfg, cwd: os.tmpdir(), diffText: 'diff --git a/a.js b/a.js\n+const x = 1;',
      reviewMode: 'adversarial', excludeFamily: 'gemini', useCache: false,
    });
    assert.equal(res.ok, true);
    assert.equal(res.reviewMode, 'adversarial');
    assert.equal(res.blocking.length, 2);
    assert.ok(res.blocking.some((b) => b.includes('[meta/r-alpha]')));
    assert.ok(res.blocking.some((b) => b.includes('[deepseek/r-beta]')));
  } finally {
    srv.close();
    delete process.env.TEST_ADV_KEY;
  }
});

test('SOTA-7: memory-bridge tags commit SHA + changedFiles cleanly', async () => {
  const repo = makeTempGitRepo('agyro-mem-');
  try {
    const res = await rememberApprovedCandidates(['always check git status before deploy'], {
      cwd: repo, dryRun: true, changedFiles: ['src/deploy.mjs'],
    });
    assert.equal(res.saved.length, 1);
    assert.ok(/@[0-9a-f]{7,}/.test(res.saved[0]), `expected @sha in ${res.saved[0]}`);
    assert.ok(res.saved[0].includes('files:src/deploy.mjs'));
  } finally {
    fs.rmSync(repo, { recursive: true, force: true });
  }
});

test('SOTA-6: MCP server exposes v3.2.0 annotations, outputSchema, and resources/subscribe', async () => {
  const child = spawn(process.execPath, [SERVER], { windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'] });
  const lines = [];
  let buf = '';
  child.stdout.setEncoding('utf8');
  child.stdout.on('data', (d) => {
    buf += d;
    let i;
    while ((i = buf.indexOf('\n')) >= 0) {
      const l = buf.slice(0, i).trim();
      buf = buf.slice(i + 1);
      if (l) lines.push(JSON.parse(l));
    }
  });
  const send = (o) => child.stdin.write(JSON.stringify(o) + '\n');
  send({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-03-26' } });
  send({ jsonrpc: '2.0', id: 2, method: 'tools/list', params: {} });
  send({ jsonrpc: '2.0', id: 3, method: 'resources/subscribe', params: { uri: 'agyro://capabilities' } });
  await new Promise((r) => setTimeout(r, 800));
  child.stdin.end();
  child.kill();
  const initRes = lines.find((l) => l.id === 1)?.result;
  const toolsRes = lines.find((l) => l.id === 2)?.result;
  const subRes = lines.find((l) => l.id === 3);
  assert.equal(initRes?.serverInfo?.version, '3.2.0');
  assert.equal(initRes?.capabilities?.resources?.subscribe, true);
  assert.ok(subRes && !subRes.error);
  const del = toolsRes?.tools?.find((t) => t.name === 'delegate_smart_task');
  assert.ok(del?.outputSchema);
  assert.ok(del?.annotations);
  assert.ok(del?.inputSchema?.properties?.mode?.enum?.includes('tournament'));
  assert.ok(del?.inputSchema?.properties?.isolation?.enum?.includes('worktree_patch'));
});
