// Cross-process lockfile leasing for concurrent engine execution (O-6).
// Pure Node ESM, zero external dependencies.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const LOCK_SUFFIX = '.lock.json';
const DEFAULT_TTL_MS = 15 * 60 * 1000;

export const DEFAULT_ENGINE_CAPS = {
  freebuff: 1,
  perch: 2,
  dirac: 3,
  vibe: 3,
  opencode: 4,
  commandcode: 4,
};

function resolveLocksDir(locksDir) {
  return locksDir || process.env.AGYRO_LOCKS_DIR || path.join(HERE, 'runs', 'locks');
}

function sanitizeEngineName(engineName) {
  return String(engineName || '')
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9_-]/g, '_');
}

function isPidAlive(pid) {
  const num = Number(pid);
  if (!Number.isInteger(num) || num <= 0) return false;
  try {
    process.kill(num, 0);
    return true;
  } catch (err) {
    // EPERM means the process exists but belongs to another user/elevation.
    return err?.code === 'EPERM';
  }
}

function readLeaseFile(lockPath) {
  try {
    const raw = fs.readFileSync(lockPath, 'utf8');
    const data = JSON.parse(raw);
    if (!data || typeof data !== 'object') return { valid: false, data: null };
    return { valid: true, data };
  } catch (err) {
    if (err?.code === 'ENOENT') return { valid: false, missing: true, data: null };
    return { valid: false, data: null };
  }
}

function isLeaseStale(data, now = Date.now()) {
  if (!data) return true;
  if (Number.isFinite(data.expiresAtMs) && data.expiresAtMs < now) return true;
  if (!isPidAlive(data.pid)) return true;
  return false;
}

function tryUnlink(filePath) {
  try {
    fs.unlinkSync(filePath);
    return true;
  } catch (err) {
    if (err?.code === 'ENOENT') return true;
    return false;
  }
}

export function acquireEngineLease(
  engineName,
  { taskId = '', cap = null, ttlMs = DEFAULT_TTL_MS, locksDir = null } = {},
) {
  const engine = sanitizeEngineName(engineName);
  if (!engine) {
    return { acquired: false, release: () => {} };
  }

  const dir = resolveLocksDir(locksDir);
  try {
    fs.mkdirSync(dir, { recursive: true });
  } catch {
    return { acquired: false, release: () => {} };
  }

  const rawCap = cap ?? DEFAULT_ENGINE_CAPS[engine] ?? 1;
  const effCap = Math.max(1, Math.floor(Number(rawCap) || 1));
  const effTtl = Math.max(1000, Math.floor(Number(ttlMs) || DEFAULT_TTL_MS));
  const now = Date.now();
  const acquiredAt = new Date(now).toISOString();
  const payload = JSON.stringify({
    engine,
    slot: 0,
    pid: process.pid,
    taskId: String(taskId || ''),
    acquiredAt,
    expiresAtMs: now + effTtl,
  });

  for (let slot = 0; slot < effCap; slot++) {
    const lockPath = path.join(dir, `${engine}.slot-${slot}${LOCK_SUFFIX}`);
    const slotPayload = payload.replace('"slot":0', `"slot":${slot}`);

    for (let attempt = 0; attempt < 2; attempt++) {
      try {
        fs.writeFileSync(lockPath, slotPayload, { flag: 'wx', encoding: 'utf8' });
        let released = false;
        const release = () => {
          if (released) return;
          released = true;
          const existing = readLeaseFile(lockPath);
          if (existing.missing) return;
          if (!existing.valid || (existing.data.pid === process.pid && existing.data.acquiredAt === acquiredAt)) {
            tryUnlink(lockPath);
          }
        };
        return { acquired: true, slot, lockPath, release };
      } catch (err) {
        if (err?.code !== 'EEXIST') break;
        const existing = readLeaseFile(lockPath);
        if (existing.missing) continue;
        if (!existing.valid || isLeaseStale(existing.data, Date.now())) {
          tryUnlink(lockPath);
          continue;
        }
        break;
      }
    }
  }

  return { acquired: false, release: () => {} };
}

export function getActiveLeasesSnapshot({ locksDir = null } = {}) {
  const dir = resolveLocksDir(locksDir);
  let files;
  try {
    files = fs.readdirSync(dir);
  } catch {
    return [];
  }

  const now = Date.now();
  const active = [];
  for (const name of files) {
    if (!name.endsWith(LOCK_SUFFIX)) continue;
    const lockPath = path.join(dir, name);
    const res = readLeaseFile(lockPath);
    if (!res.valid || isLeaseStale(res.data, now)) continue;
    const { engine, slot, pid, taskId, acquiredAt, expiresAtMs } = res.data;
    active.push({
      engine: String(engine || ''),
      slot: Number(slot) || 0,
      pid: Number(pid) || 0,
      taskId: String(taskId || ''),
      acquiredAt: String(acquiredAt || ''),
      expiresAtMs: Number(expiresAtMs) || 0,
    });
  }
  return active;
}

export function getBusyEnginesSnapshot({ engineCaps = {}, locksDir = null } = {}) {
  const caps = { ...DEFAULT_ENGINE_CAPS, ...(engineCaps || {}) };
  const active = getActiveLeasesSnapshot({ locksDir });
  const counts = {};
  for (const lease of active) {
    if (!lease.engine) continue;
    counts[lease.engine] = (counts[lease.engine] || 0) + 1;
  }

  const busy = {};
  for (const [engine, count] of Object.entries(counts)) {
    const rawCap = caps[engine] ?? 1;
    const effCap = Math.max(1, Math.floor(Number(rawCap) || 1));
    if (count >= effCap) busy[engine] = true;
  }
  return busy;
}
