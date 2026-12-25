import test from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import os from 'node:os';
import path from 'node:path';

const HOOK = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', 'hooks', 'safety-guard.mjs');
const READONLY_DIR = process.platform === 'win32' ? 'C:\\agyro-protected' : '/agyro-protected';
const TEST_ENV = { ...process.env, SAFETY_READONLY_DIRS: READONLY_DIR };

function runRaw(stdinText, env = TEST_ENV) {
  const res = spawnSync(process.execPath, [HOOK], {
    input: stdinText,
    encoding: 'utf8',
    timeout: 5000,
    env,
  });
  return res;
}

function run(toolName, args, env = TEST_ENV) {
  const input = JSON.stringify({ toolCall: { name: toolName, args } });
  const res = runRaw(input, env);
  assert.equal(res.status, 0, `expected exit 0, got ${res.status}: ${res.stderr}`);
  assert.equal(res.stderr, '', `expected empty stderr, got: ${res.stderr}`);
  let parsed;
  assert.doesNotThrow(() => { parsed = JSON.parse(res.stdout); }, `expected valid JSON, got: ${res.stdout}`);
  assert.ok(parsed && typeof parsed === 'object', 'decision must be an object');
  assert.ok(['allow', 'deny', 'force_ask'].includes(parsed.decision), `unexpected decision: ${parsed.decision}`);
  return parsed;
}

const cases = [
  ['1: readonly dir write_file -> deny', 'write_file', { Path: path.join(READONLY_DIR, 'note.md') }, 'deny'],
  ['2: readonly dir edit_file -> deny', 'edit_file', { path: path.join(READONLY_DIR, 'config.json') }, 'deny'],
  ['3: readonly dir read-only command -> allow', 'run_command', { CommandLine: `Get-Content ${path.join(READONLY_DIR, 'x.txt')}` }, 'allow'],
  ['4: readonly dir shell redirect -> deny', 'run_command', { CommandLine: `echo x > ${path.join(READONLY_DIR, 'x.txt')}` }, 'deny'],
  ['4b: readonly dir Remove-Item -> deny', 'run_command', { CommandLine: `Remove-Item ${path.join(READONLY_DIR, 'x.txt')}` }, 'deny'],
  ['5: normal project write -> allow', 'write_file', { Path: 'C:\\projects\\demo\\x.js' }, 'allow'],
  ['6: .env write_file -> force_ask', 'write_file', { Path: 'C:\\proj\\.env' }, 'force_ask'],
  ['7: .env.example write_file -> allow', 'write_file', { Path: 'C:\\proj\\.env.example' }, 'allow'],
  ['8: .ssh/id_ed25519 write_file -> force_ask', 'write_file', { Path: path.join(os.homedir(), '.ssh', 'id_ed25519') }, 'force_ask'],
  ['9: git push --force -> force_ask', 'run_command', { CommandLine: 'git push --force origin main' }, 'force_ask'],
  ['10: git status -> allow', 'run_command', { CommandLine: 'git status' }, 'allow'],
  ['11: rm -rf / -> deny', 'run_command', { CommandLine: 'rm -rf /' }, 'deny'],
  ['12: mcp_oauth_tokens.json write -> deny', 'write_file', { Path: 'C:\\AppData\\Roaming\\Antigravity\\mcp_oauth_tokens.json' }, 'deny'],
  ['13: Remove-Item -Recurse -Force node_modules -> allow', 'run_command', { CommandLine: 'Remove-Item -Recurse -Force node_modules' }, 'allow'],
  ['14: Remove-Item -Recurse -Force C:\\important -> force_ask', 'run_command', { CommandLine: 'Remove-Item -Recurse -Force C:\\important' }, 'force_ask'],
];

for (const [label, tool, args, expected] of cases) {
  test(label, () => {
    const out = run(tool, args);
    assert.equal(out.decision, expected, `expected ${expected}, got ${JSON.stringify(out)}`);
    if (expected !== 'allow') assert.equal(typeof out.reason, 'string');
  });
}

test('15: malformed stdin -> fail-open allow', () => {
  const res = runRaw('{ this is not json');
  assert.equal(res.status, 0);
  const parsed = JSON.parse(res.stdout);
  assert.equal(parsed.decision, 'allow');
});

test('16: empty stdin -> fail-open allow', () => {
  const res = runRaw('');
  assert.equal(res.status, 0);
  const parsed = JSON.parse(res.stdout);
  assert.equal(parsed.decision, 'allow');
});

test('17: unknown tool -> passthrough allow', () => {
  const out = run('read_file', { Path: path.join(READONLY_DIR, 'x.txt') });
  assert.equal(out.decision, 'allow');
});

test('18: readonly dir unprotected when SAFETY_READONLY_DIRS is unset', () => {
  const env = { ...process.env, SAFETY_READONLY_DIRS: '' };
  const out = run('write_file', { Path: path.join(READONLY_DIR, 'note.md') }, env);
  assert.equal(out.decision, 'allow');
});
