// Shared mnemon memory bridge for smart-hybrid-router. Standalone build, zero external deps.
// Zero external deps, zero AGY token overhead:
//   - Pre-task local recall via mnemon.exe (fail-open, 0 LLM tokens).
//   - 3-stage gated capture: deterministic secret + dedup filter -> owner verification -> importance:2 write.
import { execFile } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';
import { redactSecrets } from './redact.mjs';

const execFileAsync = promisify(execFile);

const DEFAULT_TIMEOUT_MS = 2500;
const STOPWORDS = new Set([
  'the', 'and', 'for', 'with', 'from', 'that', 'this', 'into', 'your', 'have', 'will', 'when', 'only',
  'jest', 'oraz', 'dla', 'przez', 'ktory', 'ktore', 'tego', 'jako', 'albo', 'lub', 'bez', 'przy', 'nad',
  'pod', 'nie', 'tak', 'todo', 'fix', 'add', 'update', 'create', 'file', 'code', 'test', 'check',
]);

export const MEMORY_CAPTURE_INSTRUCTIONS =
  '\n\n[OPCJONALNIE — WSPÓLNA PAMIĘĆ] Tylko jeśli w trakcie zadania odkryłeś trwałą, nieoczywistą pułapkę repozytorium, inwariant lub decyzję techniczną (max 2 pozycje, z konkretną nazwą pliku/komendy), dopisz na samym końcu:\n' +
  'MEMORY_CANDIDATES:\n- <zwięzły fakt>\n' +
  'Przy zwykłych edycjach całkowicie pomiń tę sekcję.';

export function resolveMnemonBin(explicitBin = null) {
  const candidates = [
    explicitBin,
    process.env.MNEMON_BIN,
    path.join(os.homedir(), 'AppData', 'Local', 'Programs', 'mnemon', 'mnemon.exe'),
  ].filter(Boolean);
  for (const c of candidates) {
    if (fs.existsSync(c)) return c;
  }
  return null;
}

async function runMnemon(args, { mnemonBin = null, timeoutMs = DEFAULT_TIMEOUT_MS } = {}) {
  const bin = resolveMnemonBin(mnemonBin);
  if (!bin) return { ok: false, error: 'mnemon.exe not found' };
  try {
    const { stdout } = await execFileAsync(bin, args, {
      windowsHide: true,
      encoding: 'utf8',
      timeout: timeoutMs,
      maxBuffer: 2 * 1024 * 1024,
    });
    return { ok: true, stdout: String(stdout || '').trim() };
  } catch (err) {
    const msg = String(err?.stderr || err?.stdout || err?.message || 'mnemon failed').trim();
    return { ok: false, error: msg };
  }
}

export function buildRecallQuery(cwd, taskDescription) {
  const repoName = cwd ? path.basename(path.resolve(cwd)) : '';
  const raw = `${repoName} ${String(taskDescription || '').slice(0, 500)}`;
  const words = raw
    .toLowerCase()
    .replace(/[^a-z0-9ąćęłńóśźż._-]+/gi, ' ')
    .split(/\s+/)
    .filter((w) => w.length >= 3 && !STOPWORDS.has(w));
  const unique = [];
  for (const w of words) {
    if (!unique.includes(w)) unique.push(w);
    if (unique.length >= 8) break;
  }
  return unique.join(' ').slice(0, 120).trim();
}

function parseRecallOutput(stdout) {
  if (!stdout) return [];
  try {
    const parsed = JSON.parse(stdout);
    const arr = Array.isArray(parsed) ? parsed : (Array.isArray(parsed?.results) ? parsed.results : []);
    return arr
      .map((x) => ({
        id: x.id || null,
        content: String(x.content || x.text || '').trim(),
        category: x.category || 'fact',
        importance: x.importance ?? 3,
        score: x.score ?? null,
      }))
      .filter((x) => x.content);
  } catch {
    return stdout
      .split(/\r?\n/)
      .map((l) => l.trim())
      .filter((l) => l.length > 10)
      .slice(0, 5)
      .map((content) => ({ id: null, content, category: 'fact', importance: 3, score: null }));
  }
}

function findMissingReferencedFiles(text, cwd) {
  if (!cwd) return [];
  const missing = [];
  const seen = new Set();
  const addIfMissing = (rel) => {
    const clean = String(rel || '').replace(/\\/g, '/').replace(/^[./]+/, '').trim();
    if (!clean || !clean.includes('/') || seen.has(clean)) return;
    seen.add(clean);
    if (!fs.existsSync(path.join(cwd, clean))) missing.push(clean);
  };
  const filesTag = String(text || '').match(/\bfiles:([^\s)]+)/i);
  if (filesTag) {
    for (const p of filesTag[1].split(',')) addIfMissing(p);
  }
  const pathRe = /\b[\w.-]+\/[\w./-]+\.(?:mjs|js|ts|tsx|py|rs|go|gd|cs|json)\b/g;
  for (const m of String(text || '').matchAll(pathRe)) {
    addIfMissing(m[0]);
    if (missing.length >= 2) break;
  }
  return missing;
}

export async function recallSharedMemory({
  cwd = process.cwd(),
  taskDescription = '',
  limit = 5,
  maxChars = 1500,
  mnemonBin = null,
} = {}) {
  const query = buildRecallQuery(cwd, taskDescription);
  if (!query) return { ok: false, query: '', count: 0, block: '', items: [] };
  const res = await runMnemon(['recall', query, '--limit', String(limit), '--readonly'], { mnemonBin });
  if (!res.ok) return { ok: false, query, count: 0, block: '', items: [], error: res.error };

  const items = parseRecallOutput(res.stdout);
  if (!items.length) return { ok: true, query, count: 0, block: '', items: [] };

  const header = '## Shared Project Memory (mnemon, read-only)\n';
  let used = header.length;
  const lines = [];
  for (const item of items) {
    const compact = item.content.replace(/\s+/g, ' ').trim();
    const snippet = compact.length > 320 ? compact.slice(0, 317) + '…' : compact;
    const missing = findMissingReferencedFiles(compact, cwd);
    const staleTag = missing.length ? ` [verify-if-current: missing ${missing[0]}]` : '';
    const line = `- [${item.category}] ${snippet}${staleTag}\n`;
    if (used + line.length > maxChars) break;
    lines.push(line);
    used += line.length;
  }
  const block = lines.length ? `\n\n${header}${lines.join('')}` : '';
  return { ok: true, query, count: lines.length, block, items };
}

const EPHEMERAL_RE = /^(?:i\s+(?:updated|edited|fixed|created|ran|checked)|all\s+tests\s+passed|done|completed|zaktualizowano|poprawiono|wszystkie\s+testy)/i;
const PROTECTED_WRITE_VERBS_RE = /(?:write|edit|modify|save|update|append|overwrite|patch|zapis|modyfik|zmie[ńn]|nadpisz)/i;
const escapeRegExp = (s) => String(s).replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

export function mentionsProtectedDir(text) {
  const raw = String(text || '');
  const entries = String(process.env.SAFETY_READONLY_DIRS || '')
    .split(/[,;]/)
    .map((s) => s.trim())
    .filter(Boolean);
  if (!entries.length) return false;
  const needles = [];
  for (const entry of entries) {
    const normalized = entry.replace(/\\/g, '/').replace(/\/+$/, '');
    if (normalized) needles.push(normalized);
    const base = normalized.split('/').pop();
    if (base && base.length >= 3) needles.push(base);
  }
  if (!needles.length) return false;
  const pattern = new RegExp(needles.map(escapeRegExp).join('|'), 'i');
  return pattern.test(raw) && PROTECTED_WRITE_VERBS_RE.test(raw);
}

export function extractMemoryCandidates(text, secretValues = []) {
  const src = String(text || '');
  const idx = src.search(/(?:^|\n)MEMORY_CANDIDATES:\s*\n/i);
  if (idx < 0) return { candidates: [], strippedText: src };

  const strippedText = src.slice(0, idx).trimEnd();
  const tail = src.slice(idx).replace(/^(?:\n)?MEMORY_CANDIDATES:\s*\n/i, '');
  const lines = tail.split(/\r?\n/);
  const candidates = [];

  for (const rawLine of lines) {
    const line = rawLine.trim();
    if (!line) {
      if (candidates.length) break;
      continue;
    }
    if (!/^[-*•]\s+/.test(line)) {
      if (candidates.length) break;
      continue;
    }
    const item = redactSecrets(line.replace(/^[-*•]\s+/, '').trim(), secretValues);
    if (item.length < 30 || item.length > 400) continue;
    if (/\[REDACTED/i.test(item)) continue;
    if (mentionsProtectedDir(item)) continue;
    if (EPHEMERAL_RE.test(item)) continue;
    candidates.push(item);
    if (candidates.length >= 2) break;
  }
  return { candidates, strippedText };
}

function tokenSet(str) {
  return new Set(
    String(str || '')
      .toLowerCase()
      .replace(/[^a-z0-9ąćęłńóśźż]+/gi, ' ')
      .split(/\s+/)
      .filter((w) => w.length >= 3 && !STOPWORDS.has(w)),
  );
}

function jaccard(a, b) {
  if (!a.size || !b.size) return 0;
  let inter = 0;
  for (const t of a) if (b.has(t)) inter++;
  const union = a.size + b.size - inter;
  return union ? inter / union : 0;
}

export async function dedupCandidates(candidates, { mnemonBin = null, threshold = 0.65 } = {}) {
  const accepted = [];
  const dropped = [];
  if (!Array.isArray(candidates) || !candidates.length) return { accepted, dropped };

  const checks = await Promise.all(candidates.map(async (cand) => {
    const q = buildRecallQuery('', cand);
    const res = q ? await runMnemon(['recall', q, '--limit', '3', '--readonly'], { mnemonBin }) : { ok: false };
    const existing = res.ok ? parseRecallOutput(res.stdout) : [];
    const candTokens = tokenSet(cand);
    let dupOf = null;
    for (const ex of existing) {
      if (jaccard(candTokens, tokenSet(ex.content)) >= threshold) {
        dupOf = ex.id || 'existing';
        break;
      }
    }
    return { cand, dupOf };
  }));
  for (const { cand, dupOf } of checks) {
    if (dupOf) dropped.push({ text: cand, reason: `duplicate (${dupOf})` });
    else accepted.push(cand);
  }
  return { accepted, dropped };
}

async function shortGitSha(cwd) {
  if (!cwd || !fs.existsSync(path.join(cwd, '.git'))) return '';
  try {
    const { stdout } = await execFileAsync('git', ['rev-parse', '--short', 'HEAD'], {
      cwd, windowsHide: true, encoding: 'utf8', timeout: 2500,
    });
    return String(stdout || '').trim().slice(0, 12);
  } catch { return ''; }
}

export async function rememberApprovedCandidates(candidates, {
  cwd = process.cwd(),
  secretValues = [],
  mnemonBin = null,
  dryRun = false,
  tag = 'router-auto',
  changedFiles = [],
} = {}) {
  const saved = [];
  const failed = [];
  if (!Array.isArray(candidates) || !candidates.length) return { saved, failed };
  const repo = cwd ? path.basename(path.resolve(cwd)) : 'repo';
  const cleanTag = String(tag || 'router-auto').replace(/[^a-z0-9_-]/gi, '') || 'router-auto';
  const sha = await shortGitSha(cwd);
  const filesMeta = Array.isArray(changedFiles) && changedFiles.length
    ? ` files:${changedFiles.slice(0, 4).map((f) => String(f).replace(/\\/g, '/')).join(',')}`
    : '';
  const scopeMeta = `${repo}${sha ? `@${sha}` : ''}${filesMeta}`;

  for (const raw of candidates) {
    const clean = redactSecrets(String(raw || '').trim(), secretValues);
    if (!clean || /\[REDACTED/i.test(clean)) {
      failed.push({ text: raw, error: 'rejected by secret redaction' });
      continue;
    }
    const content = `[${cleanTag}] (${scopeMeta}) ${clean}`;
    if (dryRun) {
      saved.push(content);
      continue;
    }
    const res = await runMnemon(['remember', content, '--cat', 'insight', '--imp', '2', '--source', 'agent', '--tags', cleanTag], {
      mnemonBin,
      timeoutMs: 45000,
    });
    if (res.ok) saved.push(content);
    else failed.push({ text: content, error: res.error });
  }
  return { saved, failed };
}
