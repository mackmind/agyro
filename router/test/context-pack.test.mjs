import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { spawn } from 'node:child_process';
import { fileURLToPath } from 'node:url';

import {
  CONTEXT_MODES,
  normalizeContextMode,
  compactText,
  extractOutline,
  packRestFiles,
  buildAcpFileContext,
  compressHandoffContext,
  hasLargeContextFiles,
} from '../context-pack.mjs';
import { MCP_PROFILES, FAST_MCP_HINT, buildMcpServersForProfile } from '../mcp-profiles.mjs';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, '..');

function mkTmp(prefix) {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

function rmTmp(dir) {
  try { fs.rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }); } catch { /* ignore */ }
}

function makeLargeJs(fnCount = 45) {
  const parts = ['import fs from "node:fs";', 'import path from "node:path";', ''];
  for (let i = 0; i < fnCount; i++) {
    parts.push(`export function computeMetric_${i}(input) {`);
    for (let j = 0; j < 18; j++) {
      parts.push(`  const step_${j} = String(input || '').trim() + '_${i}_${j}';`);
    }
    parts.push('  return step_0.length;');
    parts.push('}');
    parts.push('');
  }
  return parts.join('\n');
}

function makeLargePy(fnCount = 20) {
  const parts = ['import os', 'import sys', ''];
  for (let i = 0; i < fnCount; i++) {
    parts.push(`class Processor${i}:`);
    parts.push(`    def run_task_${i}(self, value):`);
    for (let j = 0; j < 8; j++) {
      parts.push(`        tmp_${j} = f"{value}-{i}-{j}"`);
    }
    parts.push('        return tmp_0');
    parts.push('');
  }
  return parts.join('\n');
}

function makeLargeRs(fnCount = 20) {
  const parts = ['use std::fs;', 'use std::path::Path;', ''];
  for (let i = 0; i < fnCount; i++) {
    parts.push(`pub struct Item${i} { pub id: usize }`);
    parts.push(`pub fn handle_item_${i}(id: usize) -> usize {`);
    for (let j = 0; j < 8; j++) {
      parts.push(`    let v${j} = id + ${i} + ${j};`);
    }
    parts.push('    v0');
    parts.push('}');
    parts.push('');
  }
  return parts.join('\n');
}

function makeLargeGo(fnCount = 20) {
  const parts = ['package worker', '', 'import "fmt"', ''];
  for (let i = 0; i < fnCount; i++) {
    parts.push(`type Job${i} struct { ID int }`);
    parts.push(`func RunJob${i}(j Job${i}) string {`);
    for (let j = 0; j < 8; j++) {
      parts.push(`\ts${j} := fmt.Sprintf("%d-%d-%d", j.ID, ${i}, ${j})`);
    }
    parts.push('\treturn s0');
    parts.push('}');
    parts.push('');
  }
  return parts.join('\n');
}

function makeLargeMd() {
  const parts = [];
  for (let i = 0; i < 20; i++) {
    parts.push(`## Section ${i}`);
    for (let j = 0; j < 10; j++) {
      parts.push(`This is paragraph ${j} under section ${i} with enough prose to exceed the small-file threshold cleanly.`);
    }
    parts.push('');
  }
  return parts.join('\n');
}

test('context-pack: normalizeContextMode & CONTEXT_MODES', () => {
  assert.deepEqual(CONTEXT_MODES, ['auto', 'full', 'compact', 'outline', 'off']);
  assert.equal(normalizeContextMode('outline'), 'outline');
  assert.equal(normalizeContextMode('FULL'), 'full');
  assert.equal(normalizeContextMode('bogus', 'auto'), 'auto');
});

test('context-pack: compactText collapses data URIs, blank lines, and minified lines without touching normal code', () => {
  const b64 = 'A'.repeat(400);
  const longMin = 'x'.repeat(2500);
  const input = [
    'const a = 1;   ',
    '',
    '',
    '',
    '',
    `const img = "data:image/png;base64,${b64}";`,
    longMin,
    'const b = 2;',
  ].join('\n');
  const out = compactText(input);
  assert.ok(out.includes('const a = 1;\n\nconst img ='), 'trailing spaces & extra blank lines collapsed');
  assert.ok(out.includes('data:image/png;base64,[base64 omitted:'), 'base64 URI collapsed');
  assert.ok(out.includes('[line truncated: 2500 chars]'), 'minified line collapsed');
  assert.ok(out.includes('const b = 2;'), 'normal code preserved');
  assert.ok(out.length < input.length * 0.2);

  const normal = 'export function add(a, b) {\n  return a + b;\n}\n';
  assert.equal(compactText(normal), normal);
});

test('context-pack: extractOutline covers JS/PY/RS/GO/MD/JSON/TOML, unknown fallback, and small-file passthrough', () => {
  const small = 'export function tiny() { return 1; }\n';
  const smallOut = extractOutline(small, 'tiny.mjs');
  assert.equal(smallOut.outlined, false);
  assert.equal(smallOut.text, small);

  const jsOut = extractOutline(makeLargeJs(30), 'big.mjs');
  assert.equal(jsOut.outlined, true);
  assert.match(jsOut.text, /\[outline: big\.mjs/);
  assert.match(jsOut.text, /L\d+: export function computeMetric_0/);
  assert.ok(jsOut.text.length < makeLargeJs(30).length * 0.35);

  const pyOut = extractOutline(makeLargePy(15), 'worker.py');
  assert.equal(pyOut.outlined, true);
  assert.match(pyOut.text, /L\d+: class Processor0/);
  assert.match(pyOut.text, /L\d+: def run_task_0/);

  const rsOut = extractOutline(makeLargeRs(15), 'lib.rs');
  assert.equal(rsOut.outlined, true);
  assert.match(rsOut.text, /L\d+: pub struct Item0/);
  assert.match(rsOut.text, /L\d+: pub fn handle_item_0/);

  const goOut = extractOutline(makeLargeGo(15), 'worker.go');
  assert.equal(goOut.outlined, true);
  assert.match(goOut.text, /L\d+: type Job0 struct/);
  assert.match(goOut.text, /L\d+: func RunJob0/);

  const mdOut = extractOutline(makeLargeMd(), 'README.md');
  assert.equal(mdOut.outlined, true);
  assert.match(mdOut.text, /L\d+: ## Section 0/);

  const jsonSrc = JSON.stringify(Object.fromEntries(Array.from({ length: 120 }, (_, i) => [`key_${i}`, { value: i, text: 'x'.repeat(40) }])), null, 2);
  const jsonOut = extractOutline(jsonSrc, 'config.json');
  assert.equal(jsonOut.outlined, true);
  assert.match(jsonOut.text, /L\d+: "key_0":/);

  const tomlSrc = Array.from({ length: 80 }, (_, i) => `[section_${i}]\nkey = "${'x'.repeat(40)}"\n`).join('\n');
  const tomlOut = extractOutline(tomlSrc, 'Cargo.toml');
  assert.equal(tomlOut.outlined, true);
  assert.match(tomlOut.text, /L\d+: \[section_0\]/);

  const plainLines = Array.from({ length: 200 }, (_, i) => `log line ${i}: payload=${'z'.repeat(30)}`).join('\n');
  const fallbackOut = extractOutline(plainLines, 'dump.log');
  assert.equal(fallbackOut.outlined, true);
  assert.match(fallbackOut.text, /head\/tail excerpt/);
  assert.match(fallbackOut.text, /lines omitted/);
  assert.match(fallbackOut.text, /log line 0:/);
  assert.match(fallbackOut.text, /log line 199:/);
});

test('context-pack: packRestFiles auto/full/off/reviewer/forceTight behaviors', () => {
  const tmp = mkTmp('agyro-pack-rest-');
  try {
    const smallFile = path.join(tmp, 'small.mjs');
    const bigFile = path.join(tmp, 'big.mjs');
    const hugeFile = path.join(tmp, 'huge.mjs');
    fs.writeFileSync(smallFile, 'export const small = 42;\n', 'utf8');
    fs.writeFileSync(bigFile, makeLargeJs(45), 'utf8');
    fs.writeFileSync(hugeFile, makeLargeJs(90), 'utf8');

    // Under threshold -> verbatim
    const under = packRestFiles({ filePaths: ['small.mjs'], cwd: tmp, mode: 'auto', tier: 'coder' });
    assert.equal(under.stats.filesFull, 1);
    assert.equal(under.stats.filesOutlined, 0);
    assert.equal(under.stats.savedChars, 0);
    assert.ok(under.text.includes('export const small = 42;'));
    assert.ok(!under.text.includes('[context-pack:'));

    // Over threshold in auto/routine -> large files outlined, small file kept full, zero omitted
    const over = packRestFiles({ filePaths: ['small.mjs', 'big.mjs', 'huge.mjs'], cwd: tmp, mode: 'auto', tier: 'routine' });
    assert.equal(over.stats.filesFull, 1);
    assert.ok(over.stats.filesOutlined >= 1);
    assert.ok(over.stats.savedPct > 60, `expected >60% reduction, got ${over.stats.savedPct}%`);
    assert.ok(over.text.includes('export const small = 42;'));
    assert.ok(over.text.includes('big.mjs'));
    assert.ok(over.text.includes('huge.mjs'));
    assert.ok(!over.text.includes('omitted: size cap reached'));
    assert.ok(over.text.includes('[context-pack: mode=auto'));

    // Reviewer tier in auto -> keeps files verbatim under maxFileChars
    const rev = packRestFiles({ filePaths: ['small.mjs', 'big.mjs'], cwd: tmp, mode: 'auto', tier: 'reviewer', maxFileChars: 400000 });
    assert.equal(rev.stats.filesOutlined, 0);
    assert.equal(rev.stats.filesFull, 2);

    // full and off -> verbatim escape hatch
    const full = packRestFiles({ filePaths: ['big.mjs'], cwd: tmp, mode: 'full', tier: 'routine' });
    const off = packRestFiles({ filePaths: ['big.mjs'], cwd: tmp, mode: 'off', tier: 'routine' });
    assert.equal(full.stats.filesOutlined, 0);
    assert.equal(off.stats.filesOutlined, 0);
    assert.equal(full.stats.packedChars, full.stats.rawChars);

    // forceTight shrinks aggressively even on reviewer/advanced
    const tight = packRestFiles({ filePaths: ['small.mjs', 'big.mjs', 'huge.mjs'], cwd: tmp, mode: 'auto', tier: 'advanced', forceTight: true });
    assert.equal(tight.stats.forceTight, true);
    assert.ok(tight.text.includes('mode=auto/tight'));
    assert.ok(tight.stats.packedChars < tight.stats.rawChars * 0.3);
  } finally {
    rmTmp(tmp);
  }
});

test('context-pack: buildAcpFileContext small vs large vs dirac vs off/full', () => {
  const tmp = mkTmp('agyro-pack-acp-');
  try {
    fs.writeFileSync(path.join(tmp, 'tiny.mjs'), 'export const a = 1;\n', 'utf8');
    fs.writeFileSync(path.join(tmp, 'large.mjs'), makeLargeJs(45), 'utf8');

    const smallRes = buildAcpFileContext({ filePaths: ['tiny.mjs'], cwd: tmp, mode: 'auto', engineName: 'commandcode' });
    assert.equal(smallRes.stats.outlinedFiles, 0);
    assert.match(smallRes.text, /- tiny\.mjs \(\d+ lines,/);
    assert.ok(!smallRes.text.includes('[Context hint:'));

    const largeRes = buildAcpFileContext({ filePaths: ['tiny.mjs', 'large.mjs'], cwd: tmp, mode: 'auto', engineName: 'commandcode' });
    assert.equal(largeRes.stats.outlinedFiles, 1);
    assert.match(largeRes.text, /\[outline: large\.mjs/);
    assert.match(largeRes.text, /\[Context hint:/);
    assert.ok(largeRes.stats.packedChars <= 4500);

    const diracRes = buildAcpFileContext({ filePaths: ['large.mjs'], cwd: tmp, mode: 'auto', engineName: 'dirac' });
    assert.equal(diracRes.stats.outlinedFiles, 1);
    assert.ok(diracRes.stats.packedChars <= 2500, `dirac outline must stay <= 2500 chars, got ${diracRes.stats.packedChars}`);

    const offRes = buildAcpFileContext({ filePaths: ['large.mjs'], cwd: tmp, mode: 'off' });
    assert.equal(offRes.stats.outlinedFiles, 0);
    assert.equal(offRes.text, `\n\nRelevant files (relative to ${tmp}):\n- large.mjs`);

    const fullRes = buildAcpFileContext({ filePaths: ['large.mjs'], cwd: tmp, mode: 'full' });
    assert.equal(fullRes.stats.outlinedFiles, 0);
    assert.equal(fullRes.text, `\n\nRelevant files (relative to ${tmp}):\n- large.mjs`);
  } finally {
    rmTmp(tmp);
  }
});

test('context-pack: compressHandoffContext & hasLargeContextFiles', () => {
  const longErr = 'E'.repeat(500);
  const gitLines = Array.from({ length: 45 }, (_, i) => `M file_${i}.mjs`).join('\n');
  const compressed = compressHandoffContext({
    routeId: 'r1',
    error: longErr,
    tools: ['read', 'read', 'read', 'read', 'read', 'edit', 'read'],
    gitStatus: gitLines,
    attempts: Array.from({ length: 9 }, (_, i) => ({ routeId: `r${i}`, reasonType: 'error', error: longErr })),
    lastOutput: 'Z'.repeat(3000),
  });
  assert.deepEqual(compressed.tools, ['read ×5', 'edit', 'read']);
  assert.ok(compressed.error.length <= 240);
  assert.ok(compressed.gitStatus.includes('... (+15 more files)'));
  assert.equal(compressed.attempts.length, 6);
  assert.ok(compressed.attempts[0].error.length <= 240);
  assert.equal(compressed.lastOutput.length, 1500);

  const tmp = mkTmp('agyro-large-check-');
  try {
    fs.writeFileSync(path.join(tmp, 'a.txt'), 'hi', 'utf8');
    fs.writeFileSync(path.join(tmp, 'big.txt'), 'x'.repeat(17000), 'utf8');
    assert.equal(hasLargeContextFiles(['a.txt'], tmp), false);
    assert.equal(hasLargeContextFiles(['big.txt'], tmp), true);
    assert.equal(hasLargeContextFiles(['a.txt', 'b.txt', 'c.txt'], tmp), true);
  } finally {
    rmTmp(tmp);
  }
});

test('mcp-profiles: fast profile fail-open & auto-attach on large files for coder/advanced', () => {
  assert.ok(MCP_PROFILES.includes('fast'));
  assert.ok(FAST_MCP_HINT.includes('quick_outline'));

  const tmp = mkTmp('agyro-mcp-fast-');
  try {
    const fakeFastScript = path.join(tmp, 'fast-server.mjs');
    fs.writeFileSync(fakeFastScript, '// stub\n', 'utf8');
    const canonPath = path.join(tmp, 'mcp.canonical.json');
    fs.writeFileSync(canonPath, JSON.stringify({
      profiles: {
        fast: ['fast'],
      },
      mcpServers: {
        fast: { command: process.execPath, args: [fakeFastScript], env: {} },
      },
    }), 'utf8');

    // Large files on coder tier -> auto-attaches fast
    const coderLarge = buildMcpServersForProfile('auto', {
      canonicalPath: canonPath,
      effectiveTier: 'coder',
      hasLargeFiles: true,
      fileContextMode: 'auto',
    });
    assert.deepEqual(coderLarge.map((s) => s.name), ['fast']);

    // Small files or fileContextMode=off -> does NOT attach fast
    const coderSmall = buildMcpServersForProfile('auto', {
      canonicalPath: canonPath,
      effectiveTier: 'coder',
      hasLargeFiles: false,
      fileContextMode: 'auto',
    });
    assert.deepEqual(coderSmall, []);

    const coderOff = buildMcpServersForProfile('auto', {
      canonicalPath: canonPath,
      effectiveTier: 'coder',
      hasLargeFiles: true,
      fileContextMode: 'off',
    });
    assert.deepEqual(coderOff, []);

    // Missing script on disk -> fail-open []
    const missingCanon = path.join(tmp, 'mcp.missing-fast.json');
    fs.writeFileSync(missingCanon, JSON.stringify({
      profiles: { fast: ['fast'] },
      mcpServers: {
        fast: { command: process.execPath, args: [path.join(tmp, 'nope.mjs')], env: {} },
      },
    }), 'utf8');
    assert.deepEqual(buildMcpServersForProfile('fast', { canonicalPath: missingCanon }), []);
  } finally {
    rmTmp(tmp);
  }
});

test('E2E cascade: context_length overflow triggers tight compression on next REST route', async () => {
  const tmp = mkTmp('agyro-ctx-e2e-');
  const seenSizes = {};
  const srv = http.createServer((req, res) => {
    let body = '';
    req.on('data', (c) => { body += c; });
    req.on('end', () => {
      seenSizes[req.url] = body.length;
      if (req.url.startsWith('/overflow')) {
        res.writeHead(400, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: { message: 'maximum context length exceeded for this model' } }));
        return;
      }
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ choices: [{ message: { content: 'recovered with tight context' } }] }));
    });
  });
  await new Promise((r) => srv.listen(0, '127.0.0.1', r));
  const { port } = srv.address();

  const child = spawn(process.execPath, [path.join(ROOT, 'server.mjs')], {
    env: {
      ...process.env,
      AGYRO_CONFIG: '',
      TEST_CTX_KEY: 'dummy-test-ctx-key-12345',
      SMART_ROUTER_CONFIG: path.join(tmp, 'models.json'),
      SMART_ROUTER_LEDGER: path.join(tmp, 'ledger.jsonl'),
    },
    windowsHide: true,
    stdio: ['pipe', 'pipe', 'pipe'],
  });

  try {
    // 100k+ char JS file -> route 1 receives large payload (in advanced tier target=160k, stays full/compact),
    // returns HTTP 400 context_length -> route 2 receives tight compressed payload (< 40% of route 1).
    const bigFile = path.join(tmp, 'huge_module.mjs');
    fs.writeFileSync(bigFile, makeLargeJs(140), 'utf8');

    const cfgPath = path.join(tmp, 'models.json');
    fs.writeFileSync(cfgPath, JSON.stringify({
      acp: { nodePath: process.execPath, cliScript: path.join(tmp, 'missing-acp.mjs'), timeoutMs: 5000 },
      rest: { maxFileChars: 400000, defaultFileContextMode: 'auto' },
      cascade: [
        {
          id: 'r-overflow', enabled: true, type: 'openai_chat', model: 'm1',
          baseUrl: `http://127.0.0.1:${port}/overflow`, apiKeyEnv: 'TEST_CTX_KEY', timeoutMs: 5000,
        },
        {
          id: 'r-tight', enabled: true, type: 'openai_chat', model: 'm2',
          baseUrl: `http://127.0.0.1:${port}/tight`, apiKeyEnv: 'TEST_CTX_KEY', timeoutMs: 5000,
        },
      ],
      tiers: {
        advanced: { label: 'Advanced', routes: ['r-overflow', 'r-tight'], fallbackTier: null },
      },
    }), 'utf8');

    const replies = new Map();
    let buf = '';
    child.stdout.setEncoding('utf8');
    child.stdout.on('data', (d) => {
      buf += d;
      let i;
      while ((i = buf.indexOf('\n')) >= 0) {
        const line = buf.slice(0, i).trim();
        buf = buf.slice(i + 1);
        if (!line) continue;
        const msg = JSON.parse(line);
        if (msg.id != null && replies.has(msg.id)) {
          replies.get(msg.id)(msg);
          replies.delete(msg.id);
        }
      }
    });
    const rpc = (id, method, params = {}) => new Promise((resolve) => {
      replies.set(id, resolve);
      child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
    });

    await rpc(1, 'initialize', { protocolVersion: '2025-03-26', capabilities: {}, clientInfo: { name: 'ctx-test', version: '1' } });
    const res = await rpc(2, 'tools/call', {
      name: 'delegate_smart_task',
      arguments: {
        task_description: 'Inspect the module and summarize key entrypoints.',
        working_directory: tmp,
        file_paths: ['huge_module.mjs'],
        tier: 'advanced',
        strict_tier: true,
        memory_mode: 'off',
        bugbot_mode: 'off',
        save_progress: false,
      },
    });
    assert.equal(res.result.isError, undefined, res.result.content?.[0]?.text);
    assert.match(res.result.content[0].text, /recovered with tight context/);

    const size1 = seenSizes['/overflow/chat/completions'] || 0;
    const size2 = seenSizes['/tight/chat/completions'] || 0;
    assert.ok(size1 > 60000, `expected large initial REST payload, got ${size1}`);
    assert.ok(size2 > 0 && size2 < size1 * 0.4, `expected route 2 < 40% of route 1 (${size2} vs ${size1})`);
  } finally {
    child.stdin.end();
    child.kill();
    srv.close();
    rmTmp(tmp);
  }
});
