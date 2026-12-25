#!/usr/bin/env node
// memory-bridge-cli.mjs - shared mnemon memory with a deterministic gate, for Perch.
// Zero LLM tokens: recall is a local mnemon query, capture is filtered before write.
//
// Usage:
//   node memory-bridge-cli.mjs recall  --cwd <dir> --task "<what you are about to do>" [--limit 5]
//   node memory-bridge-cli.mjs check   --text "<candidate facts, one per line>"
//   node memory-bridge-cli.mjs save    --cwd <dir> --text "<candidate facts>" [--tag perch-auto|agy-auto] [--dry-run]
//
// recall : prints a read-only context block from mnemon (fail-open: empty on any error).
// check  : applies the secret + ephemeral + dedup gate, shows what WOULD be stored.
// save   : writes gated candidates to mnemon at importance 2. Refuses anything redacted.
//
// Exit 0 = ok, 1 = nothing accepted, 2 = usage error.

import {
  recallSharedMemory,
  extractMemoryCandidates,
  dedupCandidates,
  rememberApprovedCandidates,
} from './memory-bridge.mjs';

const cmd = (process.argv[2] || '').toLowerCase();
function arg(name, fallback = null) {
  const i = process.argv.indexOf(`--${name}`);
  return i > -1 && process.argv[i + 1] ? process.argv[i + 1] : fallback;
}
const has = (name) => process.argv.includes(`--${name}`);

if (!['recall', 'check', 'save'].includes(cmd)) {
  process.stderr.write('[memory-bridge] usage: recall|check|save\n');
  process.exit(2);
}

const cwd = arg('cwd', process.cwd());

if (cmd === 'recall') {
  const res = recallSharedMemory({
    cwd,
    taskDescription: arg('task', '') || '',
    limit: Number(arg('limit', '5')) || 5,
  });
  if (!res.ok) {
    process.stderr.write(`[memory-bridge] recall unavailable: ${res.error || 'no query'}\n`);
    process.exit(1);
  }
  process.stdout.write(res.block || '(no shared memory for this task)\n');
  process.exit(res.count > 0 ? 0 : 1);
}

// check / save both take candidate text
const raw = arg('text', '') || '';
if (!raw.trim()) {
  process.stderr.write('[memory-bridge] --text is required for check|save\n');
  process.exit(2);
}

// The extractor expects the agent-facing MEMORY_CANDIDATES marker; accept bare lines too.
const payload = /MEMORY_CANDIDATES:/i.test(raw) ? raw : `MEMORY_CANDIDATES:\n${raw}`;
const { candidates } = extractMemoryCandidates(payload, []);
if (!candidates.length) {
  process.stdout.write('0 candidates survived the gate (too short, ephemeral, or redacted)\n');
  process.exit(1);
}

const { accepted, dropped } = dedupCandidates(candidates);
for (const d of dropped) process.stdout.write(`DROPPED duplicate: ${d.reason}\n`);
if (!accepted.length) {
  process.stdout.write('0 candidates after dedup\n');
  process.exit(1);
}

if (cmd === 'check') {
  for (const a of accepted) process.stdout.write(`WOULD STORE: ${a}\n`);
  process.exit(0);
}

const { saved, failed } = rememberApprovedCandidates(accepted, {
  cwd,
  dryRun: has('dry-run'),
  tag: arg('tag', 'perch-auto'),
});
if (has('dry-run')) for (const s of saved) process.stdout.write(`DRY-RUN: ${s}\n`);
for (const f of failed) process.stderr.write(`FAILED: ${f.error}\n`);
process.exit(saved.length ? 0 : 1);