// Zero-dependency, fail-open context compression for agyro escalation routes.
// Pure Node ESM — no external binaries, no network calls, no LLM overhead.
// Covers:
//   - REST embedFiles replacement (tier-aware threshold, lossless compaction, @L structural outline,
//     fair head+tail fallback so no file is silently dropped, tight mode after context_length overflow).
//   - ACP file index annotations + budget-capped @L outlines for large files (extra lean on Dirac AST).
//   - Cascade handoff compression (run-length tool dedup, capped git status, truncated errors).
import fs from 'node:fs';
import path from 'node:path';
import { buildOneHopSymbolBlock } from './symbol-graph.mjs';

export const CONTEXT_MODES = ['auto', 'full', 'compact', 'outline', 'off'];

export const TIER_FILE_BUDGETS = {
  routine: { thresholdChars: 16000, targetChars: 32000 },
  coder: { thresholdChars: 24000, targetChars: 80000 },
  multimodal: { thresholdChars: 24000, targetChars: 64000 },
  advanced: { thresholdChars: 36000, targetChars: 160000 },
  reviewer: { thresholdChars: Infinity, targetChars: Infinity },
  auto: { thresholdChars: 24000, targetChars: 80000 },
};

const DATA_URI_BASE64_RE = /(data:[a-z0-9.+/-]+(?:;[a-z0-9=._-]+)*;base64,)[A-Za-z0-9+/=\s]{200,}/gi;
const LONG_LINE_THRESHOLD = 2000;
const LONG_LINE_HEAD = 240;

export function normalizeContextMode(mode, fallback = 'auto') {
  const m = String(mode ?? '').trim().toLowerCase();
  return CONTEXT_MODES.includes(m) ? m : fallback;
}

export function compactText(text) {
  const raw = String(text ?? '');
  if (!raw) return '';
  let out = raw.replace(DATA_URI_BASE64_RE, (m, prefix) => `${prefix}[base64 omitted: ${m.length - prefix.length} chars]`);
  const eol = out.includes('\r\n') ? '\r\n' : '\n';
  const lines = out.split(/\r?\n/).map((line) => {
    const trimmed = line.replace(/[ \t]+$/, '');
    if (trimmed.length > LONG_LINE_THRESHOLD) {
      return `${trimmed.slice(0, LONG_LINE_HEAD)} ... [line truncated: ${trimmed.length} chars]`;
    }
    return trimmed;
  });
  out = lines.join(eol);
  out = out.replace(/(?:\r?\n){3,}/g, `${eol}${eol}`);
  return out;
}

function getLangMatchers(ext) {
  switch (ext) {
    case '.js':
    case '.mjs':
    case '.cjs':
    case '.ts':
    case '.tsx':
    case '.jsx':
      return {
        importRe: /^\s*import\s+/,
        declRe: /^(?:\s*export\s+(?:default\s+)?(?:async\s+)?(?:function\*?|class|interface|type|enum|const|let|var)\b|\s*(?:async\s+)?function\*?\s+[A-Za-z_$][\w$]*|\s*(?:abstract\s+)?class\s+[A-Za-z_$][\w$]*|\s*(?:interface|type|enum)\s+[A-Za-z_$][\w$]*|\s*(?:const|let|var)\s+[A-Za-z_$][\w$]*\s*=\s*(?:async\s*)?(?:\([^)]*\)|[A-Za-z_$][\w$]*)\s*=>|\s*(?:const|let|var)\s+[A-Za-z_$][\w$]*\s*=\s*(?:async\s+)?function\b|\s{2}(?:(?:public|private|protected|static|readonly|override|async|get|set)\s+)*[A-Za-z_$][\w$]*\s*\([^)]*\)\s*(?::\s*[^{]+)?\{)/,
        maxImports: 8,
      };
    case '.py':
    case '.pyi':
      return {
        importRe: /^\s*(?:import|from)\s+/,
        declRe: /^\s*(?:class|async\s+def|def)\s+[A-Za-z_]\w*/,
        maxImports: 8,
      };
    case '.rs':
      return {
        importRe: /^\s*(?:pub(?:\([^)]+\))?\s+)?use\s+/,
        declRe: /^\s*(?:pub(?:\([^)]+\))?\s+)?(?:async\s+)?(?:unsafe\s+)?(?:fn|struct|enum|trait|impl|mod|const|type|static)\b|^\s*macro_rules!\s+\w+/,
        maxImports: 8,
      };
    case '.go':
      return {
        importRe: /^\s*import\s+/,
        declRe: /^\s*(?:package\s+\w+|func\b|type\s+\w+\s+(?:struct|interface)\b|(?:const|var)\s+(?:\w+|\())/,
        maxImports: 4,
      };
    case '.cs':
    case '.java':
    case '.kt':
    case '.kts':
      return {
        importRe: /^\s*(?:using|import)\s+/,
        declRe: /^\s*(?:namespace|package)\s+|^\s*(?:(?:public|private|protected|internal|static|sealed|abstract|partial|override|virtual|async|final|open|data|suspend)\s+)*(?:class|interface|struct|record|enum|fun)\s+\w+|^\s*(?:public|private|protected|internal)\s+(?:static\s+|async\s+|virtual\s+|override\s+|sealed\s+|final\s+)*[\w<>[\].,?]+\s+\w+\s*\(/,
        maxImports: 8,
      };
    case '.c':
    case '.cc':
    case '.cpp':
    case '.cxx':
    case '.h':
    case '.hpp':
    case '.hh':
      return {
        importRe: /^\s*#\s*include\b/,
        declRe: /^\s*(?:namespace|class|struct|enum|template)\b|^(?:static\s+|inline\s+|extern\s+|const\s+|virtual\s+)*[\w:*&<>]+\s+[A-Za-z_~][\w:]*\s*\([^;]*\)\s*(?:const\s*)?(?:\{|;)?$/,
        maxImports: 8,
      };
    case '.ps1':
    case '.psm1':
    case '.psd1':
      return {
        importRe: null,
        declRe: /^\s*(?:function|filter|class|enum)\s+[\w-]+|^\s*param\s*\(/i,
        maxImports: 0,
      };
    case '.sh':
    case '.bash':
    case '.zsh':
      return {
        importRe: null,
        declRe: /^\s*(?:function\s+[A-Za-z_]\w*|[A-Za-z_]\w*\s*\(\)\s*\{)/,
        maxImports: 0,
      };
    case '.md':
    case '.mdx':
      return {
        importRe: null,
        declRe: /^#{1,4}\s+\S/,
        maxImports: 0,
      };
    case '.json':
    case '.jsonc':
      return {
        importRe: null,
        declRe: /^(?:  )?"[^"]+"\s*:/,
        maxImports: 0,
      };
    case '.yaml':
    case '.yml':
      return {
        importRe: null,
        declRe: /^[A-Za-z0-9_.-]+:/,
        maxImports: 0,
      };
    case '.toml':
      return {
        importRe: null,
        declRe: /^\[[^\]]+\]/,
        maxImports: 0,
      };
    default:
      return null;
  }
}

function headTailFallback(lines, rawLength, filePath, maxChars) {
  const base = path.basename(filePath || '') || 'file';
  const header = `[outline: ${base} (${lines.length} lines, ${rawLength} chars) — head/tail excerpt]`;
  const headCount = Math.min(35, lines.length);
  const tailCount = Math.min(15, Math.max(0, lines.length - headCount));
  const omitted = Math.max(0, lines.length - headCount - tailCount);
  const head = lines.slice(0, headCount).map((l, i) => `L${i + 1}: ${l.slice(0, 160)}`);
  const tail = tailCount > 0
    ? lines.slice(lines.length - tailCount).map((l, i) => `L${lines.length - tailCount + i + 1}: ${l.slice(0, 160)}`)
    : [];
  const parts = [header, ...head];
  if (omitted > 0) parts.push(`... [${omitted} lines omitted] ...`);
  parts.push(...tail);
  let text = parts.join('\n');
  if (text.length > maxChars) {
    const keepHead = Math.max(200, Math.floor(maxChars * 0.65));
    const keepTail = Math.max(100, maxChars - keepHead - 40);
    text = `${text.slice(0, keepHead)}\n... [truncated] ...\n${text.slice(-keepTail)}`;
  }
  return text;
}

export function extractOutline(text, filePath = '', { maxChars = 6000, maxEntries = 140, smallFileChars = 2500 } = {}) {
  const raw = String(text ?? '');
  const lines = raw.split(/\r?\n/);
  if (raw.length <= smallFileChars || lines.length <= 60) {
    return { text: raw, outlined: false, lineCount: lines.length };
  }

  const ext = path.extname(String(filePath || '')).toLowerCase();
  const matchers = getLangMatchers(ext);
  const base = path.basename(filePath || '') || 'file';
  const header = `[outline: ${base} (${lines.length} lines, ${raw.length} chars) — key declarations with 1-based @L]`;

  let candidate = '';
  let declMatches = 0;

  if (matchers) {
    const entries = [];
    let importCount = 0;
    let totalMatched = 0;
    let droppedImports = 0;
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i];
      if (!line.trim()) continue;
      if (matchers.importRe && matchers.importRe.test(line)) {
        if (importCount < matchers.maxImports) {
          importCount++;
          totalMatched++;
          entries.push(`L${i + 1}: ${line.trim().slice(0, 160)}`);
        } else {
          droppedImports++;
        }
        continue;
      }
      if (matchers.declRe && matchers.declRe.test(line)) {
        declMatches++;
        totalMatched++;
        entries.push(`L${i + 1}: ${line.trim().slice(0, 160)}`);
      }
    }

    if (declMatches >= 2) {
      const outLines = [header];
      let used = header.length;
      let included = 0;
      const capped = entries.slice(0, maxEntries);
      for (const entry of capped) {
        const addLen = entry.length + 1;
        if (used + addLen > maxChars - 40) break;
        outLines.push(entry);
        used += addLen;
        included++;
      }
      const remaining = entries.length - included;
      if (remaining > 0) outLines.push(`... (+${remaining} more declarations)`);
      if (droppedImports > 0 && used < maxChars - 30) {
        outLines.push(`... (+${droppedImports} more imports)`);
      }
      candidate = outLines.join('\n');
    }
  }

  if (!candidate) {
    candidate = headTailFallback(lines, raw.length, filePath, maxChars);
  }

  if (candidate.length >= raw.length) {
    const compacted = compactText(raw);
    return { text: compacted, outlined: false, lineCount: lines.length };
  }
  return { text: candidate, outlined: true, lineCount: lines.length };
}

function sliceHeadTail(text, budget) {
  if (budget <= 0) return '[... omitted: budget reached ...]';
  if (text.length <= budget) return text;
  if (budget < 120) return `${text.slice(0, budget)}\n[... truncated ...]`;
  const marker = '\n\n[... middle truncated ...]\n\n';
  const avail = Math.max(40, budget - marker.length);
  const head = Math.floor(avail * 0.7);
  const tail = avail - head;
  return `${text.slice(0, head)}${marker}${tail > 0 ? text.slice(-tail) : ''}`;
}

function extractQueryIdentifiers(taskQuery) {
  const raw = String(taskQuery || '');
  if (!raw) return [];
  const stop = new Set(['that', 'this', 'with', 'from', 'have', 'will', 'when', 'only', 'file', 'code', 'test', 'function', 'return', 'const', 'import', 'export', 'should', 'make', 'update', 'change', 'check']);
  const out = [];
  for (const m of raw.matchAll(/\b[A-Za-z_][A-Za-z0-9_]{3,}\b/g)) {
    const tok = m[0];
    if (stop.has(tok.toLowerCase()) || out.includes(tok)) continue;
    out.push(tok);
    if (out.length >= 12) break;
  }
  return out;
}

export function sliceAroundSymbols(text, budget, identifiers = [], windowLines = 40) {
  if (!identifiers?.length || budget <= 0 || text.length <= budget) return sliceHeadTail(text, budget);
  const lines = String(text || '').split(/\r?\n/);
  if (lines.length <= windowLines * 2) return sliceHeadTail(text, budget);
  const hits = [];
  for (let i = 0; i < lines.length; i++) {
    if (identifiers.some((id) => lines[i].includes(id))) hits.push(i);
  }
  if (!hits.length) return sliceHeadTail(text, budget);

  // Merge overlapping [hit - windowLines, hit + windowLines] ranges, always keeping a small import head.
  const ranges = [[0, Math.min(24, lines.length - 1)]];
  for (const h of hits) {
    const s = Math.max(0, h - windowLines);
    const e = Math.min(lines.length - 1, h + windowLines);
    const prev = ranges[ranges.length - 1];
    if (s <= prev[1] + 2) prev[1] = Math.max(prev[1], e);
    else ranges.push([s, e]);
  }
  const chunks = [];
  let used = 0;
  for (const [s, e] of ranges) {
    const header = s === 0 ? '' : `\n[... lines skipped before L${s + 1} ...]\n`;
    const body = lines.slice(s, e + 1).map((l, idx) => `L${s + idx + 1}: ${l}`).join('\n');
    const piece = header + body;
    if (used + piece.length > budget) {
      const rem = budget - used - header.length;
      if (rem > 200) chunks.push(header + body.slice(0, rem) + '\n[... truncated ...]');
      break;
    }
    chunks.push(piece);
    used += piece.length;
  }
  return chunks.join('\n') || sliceHeadTail(text, budget);
}

export function packRestFiles({
  filePaths = [],
  cwd = process.cwd(),
  maxFileChars = 400000,
  mode = 'auto',
  tier = 'auto',
  thresholdChars = null,
  targetChars = null,
  forceTight = false,
  taskQuery = '',
  includeOneHopSymbols = true,
} = {}) {
  const effectiveMode = normalizeContextMode(mode, 'auto');
  const queryIdentifiers = extractQueryIdentifiers(taskQuery);
  const stats = {
    mode: effectiveMode,
    effectiveMode,
    rawChars: 0,
    packedChars: 0,
    savedChars: 0,
    savedPct: 0,
    filesFull: 0,
    filesCompacted: 0,
    filesOutlined: 0,
    filesTruncated: 0,
    filesUnreadable: 0,
    forceTight: Boolean(forceTight),
  };

  if (!Array.isArray(filePaths) || !filePaths.length) {
    return { text: '', stats };
  }

  const items = [];
  for (const fp of filePaths) {
    const abs = path.resolve(cwd || process.cwd(), fp);
    try {
      const raw = fs.readFileSync(abs, 'utf8');
      stats.rawChars += raw.length;
      items.push({ fp, abs, readable: true, raw, content: raw, state: 'full' });
    } catch (e) {
      stats.filesUnreadable++;
      items.push({ fp, abs, readable: false, error: e.code || e.message });
    }
  }

  const totalSize = () => items.reduce((sum, it) => sum + (it.readable ? it.content.length : 0), 0);

  if (effectiveMode === 'off' || effectiveMode === 'full') {
    let used = 0;
    const parts = [];
    for (const it of items) {
      if (!it.readable) {
        parts.push(`\n--- FILE: ${it.abs} (unreadable: ${it.error}) ---`);
        continue;
      }
      const room = maxFileChars - used;
      if (room <= 0) {
        stats.filesTruncated++;
        parts.push(`\n--- ${it.abs} (omitted: size cap reached) ---`);
        continue;
      }
      let txt = it.raw;
      let note = '';
      if (txt.length > room) {
        txt = txt.slice(0, room);
        note = '\n[... truncated ...]';
        stats.filesTruncated++;
      } else {
        stats.filesFull++;
      }
      used += txt.length;
      parts.push(`\n--- FILE: ${it.abs} ---\n${txt}${note}`);
    }
    stats.packedChars = used;
    stats.savedChars = Math.max(0, stats.rawChars - stats.packedChars);
    stats.savedPct = stats.rawChars > 0 ? Math.round((stats.savedChars / stats.rawChars) * 100) : 0;
    return { text: '\n\nContext files:' + parts.join('\n'), stats };
  }

  const applyCompactAll = () => {
    for (const it of items) {
      if (!it.readable) continue;
      const c = compactText(it.raw);
      if (c.length < it.raw.length) {
        it.content = c;
        it.state = 'compact';
      }
    }
  };

  const outlineLargestUntil = (limitChars, { minChars = 4000, outlineMaxChars = 6000 } = {}) => {
    const candidates = items
      .filter((it) => it.readable && it.state !== 'outline' && it.content.length > minChars)
      .sort((a, b) => b.content.length - a.content.length);
    for (const it of candidates) {
      if (totalSize() <= limitChars) break;
      const out = extractOutline(it.raw, it.abs, { maxChars: outlineMaxChars });
      if (out.outlined && out.text.length < it.content.length) {
        it.content = out.text;
        it.state = 'outline';
      } else if (!out.outlined && out.text.length < it.content.length) {
        it.content = out.text;
        it.state = 'compact';
      }
    }
  };

  const applyFairCap = (limitChars) => {
    const readable = items.filter((it) => it.readable);
    if (!readable.length || totalSize() <= limitChars) return;
    const perFileMax = Math.max(400, Math.floor(limitChars / readable.length));
    for (const it of readable) {
      if (it.content.length > perFileMax) {
        it.content = queryIdentifiers.length
          ? sliceAroundSymbols(it.raw, perFileMax, queryIdentifiers)
          : sliceHeadTail(it.content, perFileMax);
        it.state = it.state === 'outline' ? 'outline' : 'truncated';
      }
    }
    if (totalSize() > limitChars) {
      const ratio = Math.max(0.1, limitChars / totalSize());
      for (const it of readable) {
        const budget = Math.max(200, Math.floor(it.content.length * ratio));
        if (it.content.length > budget) {
          it.content = sliceHeadTail(it.content, budget);
          it.state = it.state === 'outline' ? 'outline' : 'truncated';
        }
      }
    }
  };

  if (effectiveMode === 'outline') {
    for (const it of items) {
      if (!it.readable) continue;
      const out = extractOutline(it.raw, it.abs, { smallFileChars: 2500 });
      if (out.outlined) {
        it.content = out.text;
        it.state = 'outline';
      }
    }
    if (totalSize() > maxFileChars) applyFairCap(maxFileChars);
  } else if (effectiveMode === 'compact') {
    applyCompactAll();
    if (totalSize() > maxFileChars) {
      outlineLargestUntil(maxFileChars, { minChars: 2500 });
    }
    if (totalSize() > maxFileChars) applyFairCap(maxFileChars);
  } else {
    // auto: tier-aware threshold, verbatim below threshold, compact -> outline largest -> fair cap
    const tierBudget = TIER_FILE_BUDGETS[tier] || TIER_FILE_BUDGETS.auto;
    let effThreshold = thresholdChars ?? tierBudget.thresholdChars;
    let effTarget = Math.min(maxFileChars, targetChars ?? tierBudget.targetChars);
    if (forceTight) {
      effThreshold = Math.min(effThreshold, 6000);
      effTarget = Math.max(12000, Math.min(effTarget, Math.floor(maxFileChars * 0.25), 24000));
    }
    if (stats.rawChars > effThreshold || stats.rawChars > maxFileChars) {
      applyCompactAll();
      if (totalSize() > effTarget) {
        outlineLargestUntil(effTarget, {
          minChars: forceTight ? 2500 : 4000,
          outlineMaxChars: forceTight ? 3500 : 6000,
        });
      }
      const cap = forceTight ? Math.min(maxFileChars, effTarget) : maxFileChars;
      if (totalSize() > cap) {
        applyFairCap(cap);
      }
    }
  }

  const parts = [];
  let packedChars = 0;
  for (const it of items) {
    if (!it.readable) {
      parts.push(`\n--- FILE: ${it.abs} (unreadable: ${it.error}) ---`);
      continue;
    }
    packedChars += it.content.length;
    if (it.state === 'full') stats.filesFull++;
    else if (it.state === 'compact') stats.filesCompacted++;
    else if (it.state === 'outline') stats.filesOutlined++;
    else if (it.state === 'truncated') stats.filesTruncated++;
    const tag = it.state === 'full' ? '' : ` [${it.state}]`;
    parts.push(`\n--- FILE: ${it.abs}${tag} ---\n${it.content}`);
  }

  stats.packedChars = packedChars;
  stats.savedChars = Math.max(0, stats.rawChars - stats.packedChars);
  stats.savedPct = stats.rawChars > 0 ? Math.round((stats.savedChars / stats.rawChars) * 100) : 0;

  let header = '\n\nContext files:';
  if (stats.savedChars > 0 || stats.filesOutlined > 0 || stats.filesCompacted > 0 || stats.filesTruncated > 0) {
    header += `\n[context-pack: mode=${effectiveMode}${forceTight ? '/tight' : ''}, ${stats.rawChars} -> ${stats.packedChars} chars (-${stats.savedPct}%), full=${stats.filesFull}, compact=${stats.filesCompacted}, outline=${stats.filesOutlined}; pass file_context_mode="full" for raw]`;
  }
  const oneHop = (includeOneHopSymbols && effectiveMode === 'auto')
    ? buildOneHopSymbolBlock({ filePaths, cwd })
    : '';
  return { text: header + parts.join('\n') + (oneHop ? `\n\n${oneHop}` : ''), stats };
}

export function buildAcpFileContext({
  filePaths = [],
  cwd = process.cwd(),
  mode = 'auto',
  tier = 'auto',
  engineName = '',
  maxTotalChars = null,
  largeFileThresholdChars = 10000,
} = {}) {
  const effectiveMode = normalizeContextMode(mode, 'auto');
  const stats = {
    mode: effectiveMode,
    tier,
    engineName: String(engineName || ''),
    files: Array.isArray(filePaths) ? filePaths.length : 0,
    outlinedFiles: 0,
    rawChars: 0,
    packedChars: 0,
  };

  if (!Array.isArray(filePaths) || !filePaths.length) {
    return { text: '', stats };
  }

  if (effectiveMode === 'off' || effectiveMode === 'full') {
    const legacy = `\n\nRelevant files (relative to ${cwd}):\n${filePaths.map((f) => '- ' + f).join('\n')}`;
    stats.packedChars = legacy.length;
    return { text: legacy, stats };
  }

  const budget = Number.isFinite(Number(maxTotalChars)) && Number(maxTotalChars) > 0
    ? Number(maxTotalChars)
    : (String(engineName || '').toLowerCase() === 'dirac' ? 2500 : 4500);
  const threshold = effectiveMode === 'outline' ? 2500 : largeFileThresholdChars;
  let remaining = budget;
  const lines = [];

  for (const fp of filePaths) {
    const abs = path.resolve(cwd || process.cwd(), fp);
    let st;
    try {
      st = fs.statSync(abs);
      if (!st.isFile()) {
        lines.push(`- ${fp}`);
        continue;
      }
    } catch {
      lines.push(`- ${fp}`);
      continue;
    }

    let raw = '';
    try {
      raw = fs.readFileSync(abs, 'utf8');
    } catch {
      lines.push(`- ${fp} (${(st.size / 1024).toFixed(1)} KB)`);
      continue;
    }

    stats.rawChars += raw.length;
    const lineCount = raw.split(/\r?\n/).length;
    const kb = (st.size / 1024).toFixed(1);
    lines.push(`- ${fp} (${lineCount} lines, ${kb} KB)`);

    if (raw.length >= threshold && remaining >= 400) {
      const out = extractOutline(raw, abs, {
        maxChars: Math.min(1800, remaining),
        maxEntries: 45,
        smallFileChars: 1,
      });
      if (out.outlined && out.text) {
        const indented = out.text.split('\n').map((l) => `  ${l}`).join('\n');
        if (indented.length <= remaining) {
          lines.push(indented);
          remaining -= indented.length;
          stats.outlinedFiles++;
          stats.packedChars += indented.length;
        } else if (remaining >= 400) {
          const clipped = out.text.slice(0, Math.max(200, remaining - 30));
          const indentedClipped = clipped.split('\n').map((l) => `  ${l}`).join('\n');
          lines.push(indentedClipped);
          remaining = 0;
          stats.outlinedFiles++;
          stats.packedChars += indentedClipped.length;
        }
      }
    }
  }

  let text = `\n\nRelevant files (relative to ${cwd}):\n${lines.join('\n')}`;
  if (stats.outlinedFiles > 0) {
    text += '\n[Context hint: read only needed line ranges (@L) for large files instead of full dumps; keep shell outputs bounded with head/tail/filters.]';
  }
  const engLc = String(engineName || '').toLowerCase();
  if (effectiveMode === 'auto' && (engLc === 'freebuff' || engLc === 'perch')) {
    const oneHop = buildOneHopSymbolBlock({ filePaths, cwd, maxTotalChars: 2500 });
    if (oneHop) text += `\n\n${oneHop}`;
  }
  return { text, stats };
}

function collapseDuplicateTools(tools, maxTools) {
  if (!Array.isArray(tools) || !tools.length) return [];
  const collapsed = [];
  for (const raw of tools) {
    const t = String(raw || '').trim();
    if (!t) continue;
    const prev = collapsed[collapsed.length - 1];
    if (prev && prev.name === t) {
      prev.count++;
    } else {
      collapsed.push({ name: t, count: 1 });
    }
  }
  const formatted = collapsed.map((item) => (item.count > 1 ? `${item.name} ×${item.count}` : item.name));
  return formatted.slice(-maxTools);
}

function truncateText(str, maxChars) {
  const s = String(str ?? '');
  if (s.length <= maxChars) return s;
  return `${s.slice(0, Math.max(0, maxChars - 1))}…`;
}

export function compressHandoffContext(
  handoffContext,
  {
    maxGitStatusLines = 30,
    maxErrorChars = 240,
    maxAttempts = 6,
    maxTools = 40,
    maxTailChars = 1500,
  } = {},
) {
  if (!handoffContext) return null;
  const out = { ...handoffContext };

  if (out.error !== undefined && out.error !== null) {
    out.error = truncateText(out.error, maxErrorChars);
  }
  if (Array.isArray(out.tools)) {
    out.tools = collapseDuplicateTools(out.tools, maxTools);
  }
  if (typeof out.gitStatus === 'string' && out.gitStatus.trim()) {
    const gLines = out.gitStatus.split(/\r?\n/);
    if (gLines.length > maxGitStatusLines) {
      const extra = gLines.length - maxGitStatusLines;
      out.gitStatus = `${gLines.slice(0, maxGitStatusLines).join('\n')}\n... (+${extra} more files)`;
    }
  }
  if (Array.isArray(out.attempts)) {
    out.attempts = out.attempts.slice(-maxAttempts).map((a) => ({
      ...a,
      error: a?.error ? truncateText(a.error, maxErrorChars) : a?.error,
    }));
  }
  if (typeof out.lastOutput === 'string' && out.lastOutput.length > maxTailChars) {
    out.lastOutput = out.lastOutput.slice(-maxTailChars);
  }
  return out;
}

export function hasLargeContextFiles(filePaths = [], cwd = process.cwd(), { minFiles = 3, minBytes = 16000 } = {}) {
  if (!Array.isArray(filePaths) || !filePaths.length) return false;
  if (filePaths.length >= minFiles) return true;
  for (const fp of filePaths) {
    const abs = path.resolve(cwd || process.cwd(), fp);
    try {
      const st = fs.statSync(abs);
      if (st.isFile() && st.size >= minBytes) return true;
    } catch { /* ignore unreadable/missing */ }
  }
  return false;
}
