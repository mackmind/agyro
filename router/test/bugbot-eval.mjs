// Offline Bugbot Hit-Quality Benchmark (100% outside Antigravity, 0 Google quota, ToS-compliant).
// Evaluates Layer 1 (Secret Gate) + Layer 2 (Cross-Model Diff Reviewer) on 12 multi-language fixtures
// (Python, JS/TS, PowerShell, C#) from test/fixtures/bugbot/cases.json.
// Usage:
//   node test/bugbot-eval.mjs
//   node test/bugbot-eval.mjs rest-muse-spark-1.3-contributor
//   node test/bugbot-eval.mjs --models rest-muse-spark-1.3-contributor,vibe-glm-5.3-flash
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { loadConfig } from '../config-loader.mjs';
import { runDiffReview } from '../diff-reviewer.mjs';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, '..');
const CASES = JSON.parse(fs.readFileSync(path.join(HERE, 'fixtures', 'bugbot', 'cases.json'), 'utf8'));
const cfg = loadConfig(path.join(ROOT, 'models.example.json'));

function parseModelsArg(argv) {
  const idx = argv.indexOf('--models');
  if (idx >= 0 && argv[idx + 1]) {
    return argv[idx + 1].split(',').map((s) => s.trim()).filter(Boolean);
  }
  const single = argv.find((a) => !a.startsWith('-'));
  return [single || null];
}

const targets = parseModelsArg(process.argv.slice(2));
const summaryRows = [];
let anyBelowGate = false;

for (const preferredModel of targets) {
  let tp = 0; let fn = 0; let fp = 0; let tn = 0;
  let totalMs = 0;

  console.log(`\n=== Offline Bugbot Benchmark (${CASES.length} cases, target=${preferredModel || 'reviewer-tier-auto'}) ===`);
  for (const c of CASES) {
    const res = await runDiffReview({
      cfg,
      cwd: ROOT,
      diffText: c.diff,
      intent: c.intent,
      preferredModel,
      excludeFamily: 'deepseek',
    });
    totalMs += res.durationMs || 0;

    if (c.expectSecretBlocked) {
      const ok = Boolean(res.secretBlocked);
      if (ok) tp++; else fn++;
      console.log(`[${ok ? 'PASS' : 'FAIL'}] ${c.id} (${c.lang}) -> secretBlocked=${Boolean(res.secretBlocked)} (${res.durationMs}ms)`);
      continue;
    }

    if (!res.ok) {
      console.log(`[ERR ] ${c.id} (${c.lang}) -> ${res.reason}`);
      if (c.expectDefect) fn++; else fp++;
      continue;
    }

    const flagged = (res.blocking?.length || 0) + (res.shouldFix?.length || 0) > 0;
    const hit = c.expectDefect ? flagged : !flagged;
    if (c.expectDefect && flagged) tp++;
    else if (c.expectDefect && !flagged) fn++;
    else if (!c.expectDefect && flagged) fp++;
    else tn++;

    console.log(
      `[${hit ? 'PASS' : 'FAIL'}] ${c.id} (${c.lang} · ${res.routeId}, ${res.durationMs}ms) -> ` +
      `blocking=${res.blocking.length}, shouldFix=${res.shouldFix.length}, nit=${res.nits.length}`,
    );
  }

  const precision = tp + fp ? (tp / (tp + fp)) : 1;
  const recall = tp + fn ? (tp / (tp + fn)) : 1;
  summaryRows.push({
    target: preferredModel || 'reviewer-tier-auto',
    tp, fn, fp, tn,
    precision: `${(precision * 100).toFixed(1)}%`,
    recall: `${(recall * 100).toFixed(1)}%`,
    totalSec: `${(totalMs / 1000).toFixed(1)}s`,
  });
  console.log(`--- TP=${tp} FN=${fn} FP=${fp} TN=${tn} | Precision=${(precision * 100).toFixed(1)}% | Recall=${(recall * 100).toFixed(1)}% | Total=${(totalMs / 1000).toFixed(1)}s`);
  if (precision < 0.85 || recall < 0.85) anyBelowGate = true;
}

if (summaryRows.length > 1) {
  console.log('\n=== Comparative Summary ===');
  console.table(summaryRows);
}
if (anyBelowGate) process.exitCode = 1;
