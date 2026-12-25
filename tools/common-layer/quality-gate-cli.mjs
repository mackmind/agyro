#!/usr/bin/env node
// quality-gate-cli.mjs - zero-token deterministic quality gate for any harness.
// Layer 1 of the 3-layer verification loop: secret gate + language linters +
// targeted tests, all local, no LLM calls. Wraps ./quality-gate.mjs.
//
// Usage:
//   node quality-gate-cli.mjs [options]
//     --cwd <dir>        repo to check (default: process.cwd())
//     --base <ref>       diff base ref (default: working tree vs HEAD)
//     --mode <mode>      fast | lint_only | full   (default: fast)
//     --json             emit machine-readable JSON instead of the text report
//     --paths <a,b,c>    restrict to specific paths
//
// Exit code: 0 = PASS, 1 = FAIL, 2 = usage error.

import { runQualityGate } from './quality-gate.mjs';

function arg(name, fallback = null) {
  const i = process.argv.indexOf(`--${name}`);
  return i > -1 && process.argv[i + 1] ? process.argv[i + 1] : fallback;
}
const has = (name) => process.argv.includes(`--${name}`);

const cwd = arg('cwd', process.cwd());
const mode = arg('mode', 'fast');
const baseRef = arg('base', null);
const paths = arg('paths', null);

if (!['fast', 'lint_only', 'full'].includes(mode)) {
  process.stderr.write(`[quality-gate] unknown --mode "${mode}" (fast|lint_only|full)\n`);
  process.exit(2);
}

const result = runQualityGate({
  cwd,
  baseRef,
  paths: paths ? paths.split(',').map((s) => s.trim()).filter(Boolean) : null,
  mode,
});

if (has('json')) {
  process.stdout.write(JSON.stringify(result, null, 1) + '\n');
} else {
  process.stdout.write((result.summary || '(no summary)') + '\n');
}
process.exit(result.ok ? 0 : 1);