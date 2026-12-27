// Optional Git worktree isolation & snapshot rollback helper for agyro v3.0.
// Zero dependencies, fail-open, windowsHide: true.
import { execFile } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';

const execFileAsync = promisify(execFile);

function slugify(s, max = 32) {
  return String(s || 'task').toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '').slice(0, max) || 'task';
}

async function git(cwd, args, timeout = 15000) {
  try {
    const r = await execFileAsync('git', args, { cwd, windowsHide: true, timeout, encoding: 'utf8', maxBuffer: 8 * 1024 * 1024 });
    return { ok: true, stdout: r.stdout || '', stderr: r.stderr || '' };
  } catch (e) {
    return { ok: false, stdout: e?.stdout || '', stderr: e?.stderr || e?.message || 'git failed' };
  }
}

export async function createIsolatedWorktree(cwd, slug = 'task') {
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
  return { ok: true, baseDir: base, worktreeDir: wtDir };
}

export async function extractWorktreePatch(wtDir) {
  if (!wtDir || !fs.existsSync(wtDir)) return { ok: false, patch: '', reason: 'worktree missing' };
  const diff = await git(wtDir, ['diff', 'HEAD'], 15000);
  if (!diff.ok) return { ok: false, patch: '', reason: diff.stderr.trim() };
  return { ok: true, patch: diff.stdout };
}

export async function applyWorktreePatch(cwd, patchText) {
  if (!patchText || !patchText.trim()) return { ok: true, applied: false, reason: 'empty patch' };
  const tmpPatch = path.join(os.tmpdir(), `agyro-patch-${Date.now()}-${Math.random().toString(36).slice(2, 6)}.diff`);
  try {
    fs.writeFileSync(tmpPatch, patchText, 'utf8');
    const res = await git(cwd, ['apply', '--3way', '--whitespace=nowarn', tmpPatch], 15000);
    return { ok: res.ok, applied: res.ok, reason: res.ok ? 'applied' : res.stderr.trim() };
  } finally {
    try { fs.unlinkSync(tmpPatch); } catch { /* ignore */ }
  }
}

export async function removeIsolatedWorktree(cwd, wtInfo) {
  if (!wtInfo?.worktreeDir) return { ok: true };
  await git(cwd, ['worktree', 'remove', '--force', wtInfo.worktreeDir], 15000);
  try {
    if (wtInfo.baseDir) fs.rmSync(wtInfo.baseDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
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
