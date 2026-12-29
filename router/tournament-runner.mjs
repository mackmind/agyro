// Competitive Best-of-N Worktree Tournament runner for agyro v3.2 (SOTA-2).
// Launches N candidates from DISTINCT model families concurrently in isolated
// git worktrees, gates every candidate with Layer 1 (plus optional verify_command),
// and when >= 2 candidates pass W1 uses a third-family reviewer to pick the winner.
// Zero external deps, fail-open, ToS compliant.
import { routeFamily, resolveAcpEngine } from './config-loader.mjs';
import { createIsolatedWorktree, extractWorktreePatch, applyWorktreePatch, removeIsolatedWorktree } from './worktree-manager.mjs';
import { runQualityGateAsync } from './quality-gate.mjs';
import { runVerifyCommand } from './verify-runner.mjs';
import { runDiffReview } from './diff-reviewer.mjs';

export function pickDistinctFamilyCandidates(routes = [], maxCandidates = 2) {
  const limit = Math.max(1, Math.min(3, Number(maxCandidates) || 2));
  const picked = [];
  const seen = new Set();
  for (const r of routes) {
    if (!r) continue;
    const fam = routeFamily(r);
    if (seen.has(fam)) continue;
    seen.add(fam);
    picked.push(r);
    if (picked.length >= limit) break;
  }
  return picked;
}

export async function runWorktreeTournament({
  cfg,
  cwd,
  routes = [],
  maxCandidates = 2,
  snapshotRef = null,
  task = '',
  intent = '',
  filePaths = [],
  imagePaths = [],
  allowProtected = false,
  verifyCommand = null,
  decideCommandFn = null,
  secretValues = [],
  cooldowns = null,
  confidentialOnly = false,
  runCandidateFn, // async ({ route, worktreeDir, engineCfg, engineName }) => { ok, text, error?, durationMs? }
  judgeFn = null, // optional override for testing
  applyWinner = true,
} = {}) {
  const candidates = pickDistinctFamilyCandidates(routes, maxCandidates);
  if (!candidates.length) {
    return { ok: false, reason: 'No distinct-family routes available for tournament', results: [] };
  }

  const worktrees = [];
  try {
    const settled = await Promise.all(candidates.map(async (route) => {
      const started = Date.now();
      const family = routeFamily(route);
      const wt = await createIsolatedWorktree(cwd, `tourn-${family}`, { baseRef: snapshotRef || 'HEAD' });
      if (!wt?.ok || !wt.worktreeDir) {
        return { route, family, ok: false, stage: 'worktree', reason: wt?.reason || 'worktree create failed', durationMs: Date.now() - started };
      }
      worktrees.push(wt);
      const engineName = route.engine || (route.type === 'acp' ? 'commandcode' : 'rest');
      const engineCfg = route.type === 'acp' ? resolveAcpEngine(cfg, engineName) : null;
      let runRes;
      try {
        runRes = await runCandidateFn({ route, worktreeDir: wt.worktreeDir, engineCfg, engineName, task, filePaths, imagePaths, allowProtected });
      } catch (e) {
        return { route, family, ok: false, stage: 'run', reason: e?.message || 'candidate threw', durationMs: Date.now() - started };
      }
      if (!runRes?.ok) {
        return { route, family, ok: false, stage: 'run', reason: runRes?.error || runRes?.reason || 'candidate failed', durationMs: Date.now() - started };
      }
      const patchRes = await extractWorktreePatch(wt);
      const patch = patchRes?.ok ? String(patchRes.patch || '') : '';
      if (!patch.trim()) {
        return { route, family, ok: false, stage: 'diff', reason: 'empty patch', text: runRes.text || '', durationMs: Date.now() - started };
      }
      const gate = await runQualityGateAsync({
        cwd: wt.worktreeDir,
        baseRef: snapshotRef || 'HEAD',
        secretValues,
      });
      let verifyRes = null;
      if (gate.ok && !gate.secretBlocked && verifyCommand) {
        verifyRes = await runVerifyCommand(verifyCommand, { cwd: wt.worktreeDir, decideCommandFn });
      }
      const verifyOk = !verifyRes || verifyRes.skipped || verifyRes.ok;
      const w1Passed = Boolean(gate.ok && !gate.secretBlocked && verifyOk);
      return {
        route,
        family,
        ok: true,
        w1Passed,
        secretBlocked: Boolean(gate.secretBlocked),
        failedCount: (gate.failedChecks?.length || 0) + (verifyRes && !verifyRes.ok && !verifyRes.skipped ? 1 : 0),
        gate,
        verifyRes,
        patch,
        text: runRes.text || '',
        durationMs: Date.now() - started,
      };
    }));

    const passing = settled.filter((r) => r.ok && r.w1Passed);
    if (!passing.length) {
      return {
        ok: false,
        reason: 'No tournament candidate passed Layer 1 verification',
        results: settled,
        winner: null,
        applied: false,
      };
    }

    let winner = passing[0];
    let judgeNote = passing.length === 1 ? 'sole W1-passing candidate' : '';

    if (passing.length >= 2) {
      const a = passing[0];
      const b = passing[1];
      if (typeof judgeFn === 'function') {
        const verdict = await judgeFn({ a, b, intent });
        if (verdict?.pick === 'B') winner = b;
        judgeNote = verdict?.reason || `judge picked ${winner === a ? 'A' : 'B'}`;
      } else {
        const judgeDiff =
          `=== CANDIDATE A (${a.route.id}, family=${a.family}) ===\n${a.patch.slice(0, 18000)}\n\n` +
          `=== CANDIDATE B (${b.route.id}, family=${b.family}) ===\n${b.patch.slice(0, 18000)}`;
        const judgeIntent =
          `Pairwise tournament judge: compare Candidate A and Candidate B diffs against the task intent below. ` +
          `Reply with WINNER: A or WINNER: B on the first line followed by one sentence explaining why.\n\nIntent: ${intent}`;
        const jRes = await runDiffReview({
          cfg,
          cwd,
          diffText: judgeDiff,
          intent: judgeIntent,
          excludeFamily: a.family,
          excludeFamilies: [a.family, b.family].filter(Boolean),
          customSystemRules: 'You are an impartial senior engineering tournament judge. Compare Candidate A and Candidate B git diffs against the task intent. Reply with WINNER: A or WINNER: B on the very first line, followed by 1-2 sentences explaining why.',
          confidentialOnly,
          secretValues,
          cooldowns,
          useCache: false,
        });
        if (jRes?.ok && !jRes.skipped && /\bWINNER\s*:\s*B\b/i.test(jRes.reviewBody || '')) {
          winner = b;
        }
        judgeNote = jRes?.ok ? `judge=${jRes.routeId || 'reviewer'} picked ${winner === a ? 'A' : 'B'}` : 'judge unavailable, picked first W1-passing candidate';
      }
    }

    let applyRes = null;
    if (applyWinner) {
      applyRes = await applyWorktreePatch(cwd, winner.patch);
    }
    return {
      ok: applyWinner ? Boolean(applyRes?.ok) : true,
      winner,
      judgeNote,
      applied: Boolean(applyRes?.applied),
      applyReason: applyRes?.reason || null,
      patch: winner.patch,
      results: settled,
    };
  } finally {
    for (const wt of worktrees) {
      await removeIsolatedWorktree(cwd, wt).catch(() => {});
    }
  }
}
