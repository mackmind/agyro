#!/usr/bin/env node
// Thin PreToolUse hook wrapper around the shared safety ruleset.
import fs from 'node:fs';

const RULES_URL = new URL('../../../tools/common-layer/safety-rules.mjs', import.meta.url).href;
const { ALLOW, decide } = await import(RULES_URL);

function emit(decision) {
  try { process.stdout.write(JSON.stringify(decision)); } catch { /* ignore */ }
  process.exitCode = 0;
}

let raw = '';
try { raw = fs.readFileSync(0, 'utf8'); } catch { raw = ''; }

if (!raw || !raw.trim()) {
  emit(ALLOW);
} else {
  try {
    const input = JSON.parse(raw);
    emit(decide(input));
  } catch {
    emit(ALLOW);
  }
}
