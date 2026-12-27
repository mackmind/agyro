// Unit tests for agyro v3.0 3-state Circuit Breaker & shared provider pools.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createCircuitBreakerStore, poolIdForRoute, CB_STATES } from '../circuit-breaker.mjs';

test('poolIdForRoute maps shared free pools accurately', () => {
  assert.equal(poolIdForRoute({ id: 'opencode-hy4-flash-free', engine: 'opencode', model: 'opencode/hy4-flash-free' }), 'pool:opencode-free');
  assert.equal(poolIdForRoute({ id: 'rest-openrouter-nemotron-3.5-lightning-free', apiKeyEnv: 'OPENROUTER_API_KEY', model: 'nvidia/nemotron:free' }), 'pool:openrouter-free');
  assert.equal(poolIdForRoute({ id: 'dirac-gemini-neon', engine: 'dirac', model: 'gemini-4-neon' }), 'pool:dirac-gemini');
  assert.equal(poolIdForRoute({ id: 'rest-siliconflow-ds', apiKeyEnv: 'SILICONFLOW_API_KEY', model: 'ds' }), 'pool:siliconflow');
});

test('3-state transitions: CLOSED -> OPEN -> HALF_OPEN -> CLOSED', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'agyro-cb-'));
  try {
    const cbFile = path.join(tmp, 'circuit-breakers.json');
    const store = createCircuitBreakerStore({ filePath: cbFile });
    const t0 = 1_700_000_000_000;

    // 1st and 2nd generic errors keep CLOSED
    store.recordFailure('route-a', { kind: 'error', reason: 'boom 1', now: t0 });
    assert.equal(store.canExecute('route-a', { now: t0 }).allowed, true);
    store.recordFailure('route-a', { kind: 'error', reason: 'boom 2', now: t0 + 100 });
    assert.equal(store.canExecute('route-a', { now: t0 + 100 }).allowed, true);

    // 3rd error trips OPEN
    store.recordFailure('route-a', { kind: 'error', reason: 'boom 3', now: t0 + 200 });
    const blocked = store.canExecute('route-a', { now: t0 + 500 });
    assert.equal(blocked.allowed, false);
    assert.equal(blocked.state, CB_STATES.OPEN);

    // After open duration elapses -> HALF_OPEN, allows single probe
    const afterOpen = t0 + 200 + 61_000;
    assert.equal(store.acquireProbe('route-a', { now: afterOpen }), true);
    assert.equal(store.canExecute('route-a', { now: afterOpen + 10 }).allowed, false);

    // Success closes breaker
    store.recordSuccess('route-a', { now: afterOpen + 20 });
    assert.equal(store.canExecute('route-a', { now: afterOpen + 30 }).allowed, true);
    assert.equal(store.getEntry('route-a', afterOpen + 30).state, CB_STATES.CLOSED);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('shared pool tripping shields sibling free routes on quota/429', () => {
  const store = createCircuitBreakerStore();
  const t0 = 1_700_000_000_000;
  const r1 = { id: 'opencode-hy4-flash-free', engine: 'opencode', model: 'opencode/hy4-flash-free' };
  const r2 = { id: 'opencode-mimo-v2.6-flash-free', engine: 'opencode', model: 'opencode/mimo-v2.6-flash-free' };

  store.recordFailure(r1, { kind: 'rate_limit', retryAfterMs: 30_000, reason: '429', now: t0 });
  const c1 = store.canExecute(r1, { now: t0 + 1000 });
  const c2 = store.canExecute(r2, { now: t0 + 1000 });
  assert.equal(c1.allowed, false);
  assert.equal(c2.allowed, false);
  assert.equal(c2.scope, 'pool');
  assert.equal(c2.poolId, 'pool:opencode-free');
});

test('legacy cooldowns.json migration into circuit-breakers.json', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'agyro-cb-mig-'));
  try {
    const legacyPath = path.join(tmp, 'cooldowns.json');
    const cbPath = path.join(tmp, 'circuit-breakers.json');
    fs.writeFileSync(legacyPath, JSON.stringify({
      'old-route': { kind: 'quota', untilMs: Date.now() + 60_000, reason: 'migrated test' },
    }));
    const store = createCircuitBreakerStore({ filePath: cbPath, cooldownsFallbackPath: legacyPath });
    const res = store.canExecute('old-route');
    assert.equal(res.allowed, false);
    assert.equal(res.kind, 'quota');
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});
