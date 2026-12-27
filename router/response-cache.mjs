// Bounded in-memory SHA-256 content-addressed response cache for idempotent
// read-only calls (review_diff, memory_verify) — agyro v3.0 (W3-5 / S6).
// Zero external dependencies, secret-redacted before storage.
import crypto from 'node:crypto';
import { redactSecrets } from './redact.mjs';

const DEFAULT_TTL_MS = 15 * 60 * 1000;
const DEFAULT_MAX_ENTRIES = 100;

export function makeCacheKey(namespace, parts = []) {
  const h = crypto.createHash('sha256');
  h.update(String(namespace || 'default'));
  h.update('\0');
  for (const p of parts) {
    h.update(typeof p === 'string' ? p : JSON.stringify(p ?? ''));
    h.update('\0');
  }
  return `${namespace}:${h.digest('hex')}`;
}

export function createResponseCache({ ttlMs = DEFAULT_TTL_MS, maxEntries = DEFAULT_MAX_ENTRIES } = {}) {
  const map = new Map(); // key -> { value, expiresAt }
  let hits = 0;
  let misses = 0;

  function get(key, now = Date.now()) {
    const entry = map.get(key);
    if (!entry) { misses++; return undefined; }
    if (now >= entry.expiresAt) {
      map.delete(key);
      misses++;
      return undefined;
    }
    // Refresh LRU order
    map.delete(key);
    map.set(key, entry);
    hits++;
    return entry.value;
  }

  function set(key, value, { secretValues = [], now = Date.now(), customTtlMs = null } = {}) {
    if (typeof value === 'string') {
      const cleaned = redactSecrets(value, secretValues || []);
      if (cleaned !== value) return false; // Never cache strings that contained raw secrets.
    }
    if (map.has(key)) map.delete(key);
    while (map.size >= maxEntries) {
      const oldest = map.keys().next().value;
      if (oldest === undefined) break;
      map.delete(oldest);
    }
    map.set(key, { value, expiresAt: now + (customTtlMs ?? ttlMs) });
    return true;
  }

  function clear() {
    map.clear();
    hits = 0;
    misses = 0;
  }

  function stats() {
    return { size: map.size, maxEntries, hits, misses };
  }

  return { get, set, clear, stats };
}

export const sharedResponseCache = createResponseCache();
