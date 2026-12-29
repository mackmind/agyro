// Optional Git worktree isolation & snapshot rollback helper for agyro v3.2.
// Zero dependencies, fail-open, windowsHide: true.
import { execFile } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';

const execFileAsync = promisify(execFile);
const applyLocks = new Map(); // normalized cwd -> Promise tail

function slugify(s, max = 32) {
  return String(s || 'task').toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '').slice(0, max) || 'task';
}

async function git(cwd, args, timeout = 15000) {
  try {
    const r = await execFileAsync('git', args, { cwd, windowsHide: true, timeout, encoding: 'utf8', maxBuffer: 16 * 1024 * 1024 });
    return { ok: true, stdout: r.stdout || '', stderr: r.stderr || '' };
  } catch (e) {
    return { ok: false, stdout: e?.stdout || '', stderr: e?.stderr || e?.message || 'git failed' };
  }
}

async function withApplyLock(cwd, fn) {
  const key = path.resolve(cwd || process.cwd()).toLowerCase();
  const prev = applyLocks.get(key) || Promise.resolve();
  let release;
  const gate = new Promise((res) => { release = res; });
  const tail = prev.then(() => gate);
  applyLocks.set(key, tail);
  await prev;
  try {
    return await fn();
  } finally {
    release();
    if (applyLocks.get(key) === tail) applyLocks.delete(key);
  }
}

export async function createIsolatedWorktree(cwd, slug = 'task', { baseRef = 'HEAD' } = {}) {
  if (!cwd || !fs.existsSync(path.join(cwd, '.git'))) {
    return { ok: false, reason: 'not a git repository' };
  }
  const base = fs.mkdtempSync(path.join(os.tmpdir(), `agyro-wt-${slugify(slug, 24)}-`));
  const wtDir = path.join(base, 'wt');
  const res = await git(cwd, ['worktree', 'add', '--detach', wtDir, 'HEAD'], 25000);
  if (!res.ok) {
    try { fs.rmSync(base, { recursive: true, force: true }); } catch { /* ignore */ }
    return { ok: false, reason: res.stderr.trim() };
  }
  // Seed uncommitted pre-edit changes captured by snapshotRef into the isolated worktree.
  if (baseRef && baseRef !== 'HEAD') {
    const seeded = await git(wtDir, ['restore', '--source', baseRef, '--worktree', '.'], 15000);
    if (!seeded.ok) {
      await git(wtDir, ['checkout', baseRef, '--', '.'], 15000);
    }
  }
  // Expose both worktreeDir and path alias for backward/defensive compatibility.
  return { ok: true, baseDir: base, worktreeDir: wtDir, path: wtDir, baseRef: baseRef || 'HEAD' };
}

export async function extractWorktreePatch(wtDirOrInfo, { baseRef = 'HEAD' } = {}) {
  const wtDir = typeof wtDirOrInfo === 'string' ? wtDirOrInfo : (wtDirOrInfo?.worktreeDir || wtDirOrInfo?.path);
  const effBase = (typeof wtDirOrInfo === 'object' && wtDirOrInfo?.baseRef) ? wtDirOrInfo.baseRef : (baseRef || 'HEAD');
  if (!wtDir || !fs.existsSync(wtDir)) return { ok: false, patch: '', reason: 'worktree missing' };
  // Stage intent-to-add so newly created untracked files are captured by `git diff`.
  await git(wtDir, ['add', '-N', '.'], 10000);
  let diff = await git(wtDir, ['diff', effBase], 15000);
  if (!diff.ok && effBase !== 'HEAD') {
    diff = await git(wtDir, ['diff', 'HEAD'], 15000);
  }
  if (!diff.ok) return { ok: false, patch: '', reason: diff.stderr.trim() };
  return { ok: true, patch: diff.stdout };
}

export async function applyWorktreePatch(cwd, patchText) {
  if (!patchText || !patchText.trim()) return { ok: true, applied: false, reason: 'empty patch', error: null };
  return withApplyLock(cwd, async () => {
    const tmpPatch = path.join(os.tmpdir(), `agyro-patch-${Date.now()}-${Math.random().toString(36).slice(2, 6)}.diff`);
    try {
      fs.writeFileSync(tmpPatch, patchText, 'utf8');
      const res = await git(cwd, ['apply', '--3way', '--whitespace=nowarn', tmpPatch], 15000);
      const reason = res.ok ? 'applied' : res.stderr.trim();
      return { ok: res.ok, applied: res.ok, reason, error: res.ok ? null : reason };
    } finally {
      try { fs.unlinkSync(tmpPatch); } catch { /* ignore */ }
    }
  });
}

export async function removeIsolatedWorktree(cwd, wtInfoOrPath) {
  const wtDir = typeof wtInfoOrPath === 'string'
    ? wtInfoOrPath
    : (wtInfoOrPath?.worktreeDir || wtInfoOrPath?.path || null);
  if (!wtDir) return { ok: true };
  let baseDir = typeof wtInfoOrPath === 'object' ? wtInfoOrPath?.baseDir : null;
  if (!baseDir) {
    const parent = path.dirname(wtDir);
    if (path.basename(parent).startsWith('agyro-wt-')) baseDir = parent;
  }
  await git(cwd, ['worktree', 'remove', '--force', wtDir], 15000);
  try {
    if (baseDir && fs.existsSync(baseDir)) {
      fs.rmSync(baseDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
    } else if (fs.existsSync(wtDir)) {
      fs.rmSync(wtDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
    }
  } catch { /* ignore */ }
  await git(cwd, ['worktree', 'prune'], 10000);
  return { ok: true };
}

export async function rollbackFromSnapshot(cwd, snapshotRef) {
  if (!cwd || !snapshotRef || !String(snapshotRef).startsWith('refs/')) {
    return { ok: false, reason: 'invalid snapshotRef' };
  }
  const res = await git(cwd, ['restore', '--source', snapshotRef, '--worktree', '.'], 15000);
  return { ok: res.ok, reason: res.ok ? `rolled back to ${snapshotRef}` : res.stderr.trim() };
}
