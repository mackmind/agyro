#!/usr/bin/env node
// Fast (<15ms), zero-network SessionStart hook that prints a 2-line agyro
// readiness summary from local runs/usage-summary.json & runs/circuit-breakers.json.
// Fail-open: never throws, never blocks session start.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

try {
  const agyroDir = process.env.AGYRO_HOME
    || path.join(os.homedir(), '.gemini', 'antigravity', 'mcp-servers', 'agyro');
  const runsDir = path.join(agyroDir, 'runs');
  const cbPath = path.join(runsDir, 'circuit-breakers.json');
  const sumPath = path.join(runsDir, 'usage-summary.json');

  const openPools = [];
  const openRoutes = [];
  if (fs.existsSync(cbPath)) {
    const cb = JSON.parse(fs.readFileSync(cbPath, 'utf8'));
    const now = Date.now();
    for (const [k, v] of Object.entries(cb || {})) {
      if (v?.state !== 'OPEN') continue;
      if (v.openUntilMs && v.openUntilMs < now) continue;
      if (k.startsWith('pool:')) openPools.push(k.slice(5));
      else if (k.startsWith('route:')) openRoutes.push(k.slice(6));
    }
  }

  let savedTurns = 0;
  let calls = 0;
  if (fs.existsSync(sumPath)) {
    const sum = JSON.parse(fs.readFileSync(sumPath, 'utf8'));
    savedTurns = Number(sum?.totals?.savedAgyTurns) || 0;
    calls = Number(sum?.totals?.calls) || 0;
  }

  const parts = [`[agyro] ready (7d calls: ${calls}, saved AGY turns: ${savedTurns})`];
  if (openPools.length) parts.push(`open pools: ${openPools.join(', ')}`);
  if (openRoutes.length) parts.push(`open routes: ${openRoutes.slice(0, 4).join(', ')}${openRoutes.length > 4 ? ` +${openRoutes.length - 4}` : ''}`);
  process.stdout.write(JSON.stringify({
    hookSpecificOutput: {
      hookEventName: 'SessionStart',
      additionalContext: parts.join(' | '),
    },
  }) + '\n');
} catch {
  // fail-open
}
