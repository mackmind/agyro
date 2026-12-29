// Zero-dependency self-test for checkpoint logging, limit/stall detection and handoff.
// Run: node test/selftest.mjs
import http from 'node:http';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawn } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import {
  classifyLimit, redactSecrets, secretValuesForConfig, LIMIT_PATTERNS,
} from '../config-loader.mjs';
import { callRest } from '../rest-client.mjs';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const SERVER = path.join(HERE, '..', 'server.mjs');

let pass = 0;
let fail = 0;
const results = [];

function check(name, cond, detail = '') {
  if (cond) { pass++; results.push(`  ok   ${name}`); }
  else { fail++; results.push(`  FAIL ${name}${detail ? ' — ' + detail : ''}`); }
}

function eq(name, actual, expected) {
  check(name, actual === expected, `expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
}

// ---------------------------------------------------------------- classification
function testClassify() {
  eq('429 is a rate limit', classifyLimit('HTTP 429 Too Many Requests'), 'rate_limit');
  eq('rate_limit phrase', classifyLimit('Rate limit exceeded, retry later'), 'rate_limit');
  eq('overloaded is a rate limit', classifyLimit('upstream overloaded'), 'rate_limit');
  eq('quota exhausted', classifyLimit('You have exhausted your quota'), 'quota');
  eq('insufficient credits', classifyLimit('insufficient credits for this request'), 'quota');
  eq('402 payment required', classifyLimit('HTTP 402: payment required'), 'quota');
  eq('context overflow', classifyLimit('maximum context length exceeded'), 'context_length');
  eq('context beats quota when both appear', classifyLimit('quota ok but context_length_exceeded'), 'context_length');
  eq('plain error is not a limit', classifyLimit('TypeError: undefined is not a function'), null);
  eq('empty string is not a limit', classifyLimit(''), null);
  check('LIMIT_PATTERNS still matches legacy 429 text', LIMIT_PATTERNS.test('429'));
}

// ---------------------------------------------------------------- redaction
function testRedaction() {
  const key = 'sk-live-abcdef1234567890abcdef';
  const out = redactSecrets(`Authorization: Bearer ${key} and again ${key}`, [key]);
  check('known key value is removed', !out.includes(key), out);
  check('known key replaced with marker', out.includes('[REDACTED]'), out);

  const shaped = redactSecrets('token sk-proj-ABCDEFGH12345678 leaked');
  check('sk- shaped key redacted without being registered', !shaped.includes('sk-proj-ABCDEFGH12345678'), shaped);

  const bearer = redactSecrets('Authorization: Bearer abcdefghijklmnop');
  check('bearer token redacted', !bearer.includes('abcdefghijklmnop'), bearer);

  const jwt = redactSecrets('eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dBjftJeZ4CVPmB92K27uhbUJU1p1r_wW1gFWFOEjXk');
  check('jwt redacted', jwt.includes('[REDACTED_JWT]'), jwt);

  const labelled = redactSecrets('{"api_key": "supersecretvalue123"}');
  check('labelled api_key value redacted', !labelled.includes('supersecretvalue123'), labelled);

  const envName = redactSecrets('apiKeyEnv: OPENROUTER_API_KEY');
  check('env var NAME is preserved (not a secret)', envName.includes('OPENROUTER_API_KEY'), envName);

  const plain = 'the quick brown fox';
  eq('ordinary prose untouched', redactSecrets(plain, ['sk-abcdefgh1234']), plain);

  const cfg = { cascade: [{ apiKeyEnv: 'TEST_ROUTER_KEY_A' }], acpEngines: { x: { extraEnv: { SOME_TOKEN: 'literal-token-value-123' } } } };
  process.env.TEST_ROUTER_KEY_A = 'value-from-env-abcdef';
  const vals = secretValuesForConfig(cfg);
  check('route apiKeyEnv value collected', vals.includes('value-from-env-abcdef'), JSON.stringify(vals));
  check('literal token in extraEnv collected', vals.includes('literal-token-value-123'), JSON.stringify(vals));
  delete process.env.TEST_ROUTER_KEY_A;
}

// ---------------------------------------------------------------- REST client
function listen(handler) {
  return new Promise((resolve) => {
    const srv = http.createServer(handler);
    srv.listen(0, '127.0.0.1', () => resolve({ srv, port: srv.address().port }));
  });
}

async function testRest() {
  process.env.TEST_REST_KEY = 'test-key-value-should-never-leak';

  // 429 -> limit/rate_limit
  {
    const { srv, port } = await listen((req, res) => {
      res.writeHead(429, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ error: { message: 'Rate limit exceeded' } }));
    });
    const r = await callRest({ route: { baseUrl: `http://127.0.0.1:${port}/v1`, apiKeyEnv: 'TEST_REST_KEY', model: 'm' }, task: 'hi', cwd: process.cwd(), filePaths: [] });
    eq('HTTP 429 -> reasonType limit', r.reasonType, 'limit');
    eq('HTTP 429 -> limitKind rate_limit', r.limitKind, 'rate_limit');
    srv.close();
  }

  // 402 -> quota
  {
    const { srv, port } = await listen((req, res) => {
      res.writeHead(402, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ error: { message: 'Insufficient credits' } }));
    });
    const r = await callRest({ route: { baseUrl: `http://127.0.0.1:${port}/v1`, apiKeyEnv: 'TEST_REST_KEY', model: 'm' }, task: 'hi', cwd: process.cwd(), filePaths: [] });
    eq('HTTP 402 -> limitKind quota', r.limitKind, 'quota');
    srv.close();
  }

  // error body echoing the key must not surface it
  {
    const { srv, port } = await listen((req, res) => {
      res.writeHead(500, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ error: { message: `upstream rejected key ${process.env.TEST_REST_KEY}` } }));
    });
    const r = await callRest({ route: { baseUrl: `http://127.0.0.1:${port}/v1`, apiKeyEnv: 'TEST_REST_KEY', model: 'm' }, task: 'hi', cwd: process.cwd(), filePaths: [] });
    check('key echoed by provider is redacted from reason', !r.reason.includes('test-key-value-should-never-leak'), r.reason);
    eq('HTTP 500 -> reasonType error', r.reasonType, 'error');
    srv.close();
  }

  // plain JSON completion still works (backward compatibility)
  {
    const { srv, port } = await listen((req, res) => {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ choices: [{ message: { content: 'OK' } }] }));
    });
    const r = await callRest({ route: { baseUrl: `http://127.0.0.1:${port}/v1`, apiKeyEnv: 'TEST_REST_KEY', model: 'm' }, task: 'hi', cwd: process.cwd(), filePaths: [] });
    eq('plain JSON completion ok', r.ok, true);
    eq('plain JSON completion text', r.text, 'OK');
    srv.close();
  }

  // SSE stream completes
  {
    const { srv, port } = await listen((req, res) => {
      res.writeHead(200, { 'Content-Type': 'text/event-stream' });
      res.write('data: {"choices":[{"delta":{"content":"Hel"}}]}\n\n');
      res.write('data: {"choices":[{"delta":{"content":"lo"}}]}\n\n');
      res.write('data: [DONE]\n\n');
      res.end();
    });
    const r = await callRest({ route: { baseUrl: `http://127.0.0.1:${port}/v1`, apiKeyEnv: 'TEST_REST_KEY', model: 'm' }, task: 'hi', cwd: process.cwd(), filePaths: [] });
    eq('SSE stream assembled', r.text, 'Hello');
    srv.close();
  }

  // SSE stream that goes silent -> stall, with partial text kept
  {
    const { srv, port } = await listen((req, res) => {
      res.writeHead(200, { 'Content-Type': 'text/event-stream' });
      res.write('data: {"choices":[{"delta":{"content":"partial work"}}]}\n\n');
      // never end: the client must give up on its own
    });
    const t0 = Date.now();
    const r = await callRest({
      route: { baseUrl: `http://127.0.0.1:${port}/v1`, apiKeyEnv: 'TEST_REST_KEY', model: 'm', timeoutMs: 30000 },
      task: 'hi', cwd: process.cwd(), filePaths: [], stallTimeoutMs: 1500,
    });
    const took = Date.now() - t0;
    eq('silent stream -> reasonType stall', r.reasonType, 'stall');
    check('stall fired well before the request timeout', took < 10000, `${took}ms`);
    eq('stall keeps partial text', r.partialText, 'partial work');
    srv.closeAllConnections?.();
    srv.close();
  }

  delete process.env.TEST_REST_KEY;
}

// ---------------------------------------------------------------- end-to-end cascade
function tempDir(prefix) {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

// Drive the real MCP server over stdio.
function startServer(configPath) {
  const child = spawn(process.execPath, [SERVER], {
    env: {
      ...process.env,
      // AGYRO_CONFIG (set by the desktop/plugin host) wins over SMART_ROUTER_CONFIG
      // in server.mjs; blank it so the isolated test config is actually used.
      AGYRO_CONFIG: '',
      SMART_ROUTER_CONFIG: configPath,
      SMART_ROUTER_LEDGER: path.join(path.dirname(configPath), 'selftest-usage-ledger.jsonl'),
    },
    windowsHide: true,
    stdio: ['pipe', 'pipe', 'pipe'],
  });
  let buf = '';
  const waiting = new Map();
  let nextId = 1;
  child.stdout.setEncoding('utf8');
  child.stdout.on('data', (d) => {
    buf += d;
    let i;
    while ((i = buf.indexOf('\n')) >= 0) {
      const line = buf.slice(0, i);
      buf = buf.slice(i + 1);
      if (!line.trim()) continue;
      let msg;
      try { msg = JSON.parse(line); } catch { continue; }
      const w = waiting.get(msg.id);
      if (w) { waiting.delete(msg.id); w(msg); }
    }
  });
  const call = (method, params) => new Promise((resolve) => {
    const id = nextId++;
    waiting.set(id, resolve);
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
  });
  return { child, call };
}

async function testCascadeHandoff() {
  const dir = tempDir('shr-cascade-');
  const progressPath = path.join(dir, 'progress.md');

  // Route 1: REST that answers 429 (rate limit, retried once, then handed off).
  // Route 2: REST that succeeds and must receive the handoff brief.
  let secondRoutePrompt = '';
  const { srv, port } = await listen((req, res) => {
    let body = '';
    req.on('data', (c) => { body += c; });
    req.on('end', () => {
      const parsed = JSON.parse(body);
      const userText = parsed.messages?.[1]?.content;
      const text = typeof userText === 'string' ? userText : JSON.stringify(userText);
      if (req.url.startsWith('/limited')) {
        res.writeHead(429, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: { message: 'Rate limit exceeded' } }));
        return;
      }
      secondRoutePrompt = text;
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ choices: [{ message: { content: 'second route done' } }] }));
    });
  });

  const cfg = {
    acp: { nodePath: process.execPath, cliScript: path.join(dir, 'does-not-exist.mjs'), timeoutMs: 5000 },
    rest: { maxFileChars: 1000 },
    cascade: [
      {
        id: 'limited-route', enabled: true, type: 'openai_chat', model: 'm1',
        baseUrl: `http://127.0.0.1:${port}/limited`, apiKeyEnv: 'TEST_CASCADE_KEY', timeoutMs: 5000,
      },
      {
        id: 'good-route', enabled: true, type: 'openai_chat', model: 'm2',
        baseUrl: `http://127.0.0.1:${port}/good`, apiKeyEnv: 'TEST_CASCADE_KEY', timeoutMs: 5000,
      },
    ],
  };
  const cfgPath = path.join(dir, 'models.json');
  fs.writeFileSync(cfgPath, JSON.stringify(cfg, null, 2));
  process.env.TEST_CASCADE_KEY = 'cascade-secret-value-xyz';

  const { child, call } = startServer(cfgPath);
  try {
    const r = await call('tools/call', {
      name: 'delegate_smart_task',
      arguments: {
        task_description: 'Implement the thing',
        working_directory: dir,
        save_progress: true,
        progress_file: progressPath,
        handoff_retry_limit: false, // keep the test fast: no backoff pause
      },
    });
    const out = r?.result?.content?.[0]?.text || '';
    check('cascade reached the second route', out.includes('second route done'), out.slice(0, 300));
    check('result reports the earlier failed attempt', /limited-route/.test(out), out.slice(0, 400));
    check('result reports the limit kind', /rate_limit/.test(out), out.slice(0, 400));

    check('handoff brief reached the next route', /HANDOFF/.test(secondRoutePrompt), secondRoutePrompt.slice(0, 300));
    check('handoff names the failed route', /limited-route/.test(secondRoutePrompt), secondRoutePrompt.slice(0, 400));
    check('handoff says not to repeat finished work', /NIE powtarzaj/.test(secondRoutePrompt), secondRoutePrompt.slice(0, 400));

    const log = fs.existsSync(progressPath) ? fs.readFileSync(progressPath, 'utf8') : '';
    check('progress file created', log.length > 0, progressPath);
    check('progress log records START of route 1', /START REST limited-route/.test(log), log.slice(0, 500));
    check('progress log records the failure', /FAILED limited-route/.test(log), log.slice(0, 800));
    check('progress log records DONE of route 2', /DONE good-route/.test(log), log.slice(0, 800));
    check('progress file contains no secret', !log.includes('cascade-secret-value-xyz'), 'secret leaked into progress file');
  } finally {
    child.stdin.end();
    child.kill();
    srv.close();
    delete process.env.TEST_CASCADE_KEY;
  }
}

// ---------------------------------------------------------------- checkpoint writing
async function testCheckpoints() {
  const dir = tempDir('shr-checkpoint-');
  const progressPath = path.join(dir, 'progress.md');

  // A fake ACP engine: speaks just enough JSON-RPC to stream text, then finish.
  const fakeEngine = path.join(dir, 'fake-acp.mjs');
  fs.writeFileSync(fakeEngine, `
let buf = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', (d) => {
  buf += d;
  let i;
  while ((i = buf.indexOf('\\n')) >= 0) {
    const line = buf.slice(0, i); buf = buf.slice(i + 1);
    if (!line.trim()) continue;
    const msg = JSON.parse(line);
    if (msg.method === 'initialize') {
      process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: {} }) + '\\n');
    } else if (msg.method === 'session/new') {
      process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { sessionId: 's1' } }) + '\\n');
    } else if (msg.method === 'session/prompt') {
      const chunk = 'x'.repeat(500);
      for (let n = 0; n < 12; n++) {
        process.stdout.write(JSON.stringify({ jsonrpc: '2.0', method: 'session/update', params: { update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: chunk } } } }) + '\\n');
      }
      process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: {} }) + '\\n');
    } else {
      process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: {} }) + '\\n');
    }
  }
});
`);

  const cfg = {
    acp: { nodePath: process.execPath, cliScript: fakeEngine, args: [], timeoutMs: 20000 },
    rest: { maxFileChars: 1000 },
    cascade: [{ id: 'fake-acp', enabled: true, type: 'acp', model: 'fake', timeoutMs: 20000 }],
  };
  const cfgPath = path.join(dir, 'models.json');
  fs.writeFileSync(cfgPath, JSON.stringify(cfg, null, 2));

  const { child, call } = startServer(cfgPath);
  try {
    const r = await call('tools/call', {
      name: 'delegate_smart_task',
      arguments: {
        task_description: 'Stream a lot of text',
        working_directory: dir,
        save_progress: true,
        progress_file: progressPath,
        checkpoint_every_chars: 2000,
        stall_timeout_ms: 15000,
      },
    });
    const out = r?.result?.content?.[0]?.text || '';
    check('ACP run completed', out.includes('Wynik'), out.slice(0, 300));
    const log = fs.existsSync(progressPath) ? fs.readFileSync(progressPath, 'utf8') : '';
    const checkpoints = (log.match(/#### Checkpoint/g) || []).length;
    check('checkpoints were written to the progress file', checkpoints >= 2, `found ${checkpoints}`);
    check('checkpoint carries agent text', /xxxxx/.test(log), log.slice(-400));
  } finally {
    child.stdin.end();
    child.kill();
  }
}

// ---------------------------------------------------------------- ACP limit detection
async function testAcpLimitDetection() {
  const dir = tempDir('shr-acplimit-');
  const progressPath = path.join(dir, 'progress.md');

  // Fake engine that reports a quota error on stderr mid-run.
  const fakeEngine = path.join(dir, 'fake-limit.mjs');
  fs.writeFileSync(fakeEngine, `
let buf = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', (d) => {
  buf += d;
  let i;
  while ((i = buf.indexOf('\\n')) >= 0) {
    const line = buf.slice(0, i); buf = buf.slice(i + 1);
    if (!line.trim()) continue;
    const msg = JSON.parse(line);
    if (msg.method === 'initialize') {
      process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: {} }) + '\\n');
    } else if (msg.method === 'session/new') {
      process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { sessionId: 's1' } }) + '\\n');
    } else if (msg.method === 'session/prompt') {
      process.stderr.write('Error: quota exceeded for this workspace\\n');
      // Stay alive without answering, exactly like a provider that refuses the turn.
    } else {
      process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: {} }) + '\\n');
    }
  }
});
`);

  const cfg = {
    acp: { nodePath: process.execPath, cliScript: fakeEngine, args: [], timeoutMs: 20000 },
    rest: { maxFileChars: 1000 },
    cascade: [{ id: 'quota-acp', enabled: true, type: 'acp', model: 'fake', timeoutMs: 20000 }],
  };
  const cfgPath = path.join(dir, 'models.json');
  fs.writeFileSync(cfgPath, JSON.stringify(cfg, null, 2));

  const { child, call } = startServer(cfgPath);
  try {
    const r = await call('tools/call', {
      name: 'delegate_smart_task',
      arguments: { task_description: 'Trigger a quota error', working_directory: dir, save_progress: true, progress_file: progressPath, stall_timeout_ms: 15000 },
    });
    const out = r?.result?.content?.[0]?.text || '';
    check('quota failure is reported as a limit', /quota-acp \[limit\/quota\]/.test(out), out.slice(0, 400));
    const log = fs.existsSync(progressPath) ? fs.readFileSync(progressPath, 'utf8') : '';
    check('progress log records the quota failure', /FAILED quota-acp \(limit\/quota/.test(log), log.slice(0, 600));
  } finally {
    child.stdin.end();
    child.kill();
  }
}

// ---------------------------------------------------------------- tools/list compatibility
async function testToolSchema() {
  const dir = tempDir('shr-schema-');
  const cfg = { acp: { nodePath: process.execPath, cliScript: 'x.mjs' }, cascade: [] };
  const cfgPath = path.join(dir, 'models.json');
  fs.writeFileSync(cfgPath, JSON.stringify(cfg));
  const { child, call } = startServer(cfgPath);
  try {
    const r = await call('tools/list', {});
    const tools = r?.result?.tools || [];
    const names = tools.map((t) => t.name);
    for (const n of ['delegate_smart_task', 'list_router_models', 'manage_router_models', 'open_router_panel', 'app_router_action']) {
      check(`tool still registered: ${n}`, names.includes(n));
    }
    const d = tools.find((t) => t.name === 'delegate_smart_task');
    const props = Object.keys(d?.inputSchema?.properties || {});
    for (const p of ['task_description', 'working_directory', 'save_progress', 'progress_file', 'stall_timeout_ms', 'resume_session_id', 'decision_reply']) {
      check(`legacy argument kept: ${p}`, props.includes(p));
    }
    check('new argument: checkpoint_every_chars', props.includes('checkpoint_every_chars'));
    check('new argument: handoff_retry_limit', props.includes('handoff_retry_limit'));
  } finally {
    child.stdin.end();
    child.kill();
  }
}

// ---------------------------------------------------------------- run
const t0 = Date.now();
testClassify();
testRedaction();
await testRest();
await testToolSchema();
await testCascadeHandoff();
await testCheckpoints();
await testAcpLimitDetection();

console.log(results.join('\n'));
console.log(`\n${pass} passed, ${fail} failed (${Date.now() - t0} ms)`);
process.exit(fail ? 1 : 0);
