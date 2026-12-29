// 1-hop local import signature graph for prompt context enrichment (SOTA-3).
// Pure Node ESM, zero external dependencies.
import fs from 'node:fs';
import path from 'node:path';
import { extractOutline } from './context-pack.mjs';

const SKIP_DIRS = new Set(['node_modules', '.git', 'target', 'dist']);
const JS_EXTS = ['.js', '.mjs', '.cjs', '.ts', '.tsx', '.jsx', '/index.js', '/index.mjs', '/index.ts', '/index.tsx'];
const HEADING = '## Imported Local Signatures (1-hop, read-only)';

function isInsideCwd(absTarget, absCwd) {
  const rel = path.relative(absCwd, absTarget);
  if (!rel) return false;
  if (rel === '..' || rel.startsWith(`..${path.sep}`) || path.isAbsolute(rel)) return false;
  const parts = rel.split(path.sep);
  return !parts.some((seg) => SKIP_DIRS.has(seg));
}

function normKey(absPath) {
  const r = path.resolve(absPath);
  return process.platform === 'win32' ? r.toLowerCase() : r;
}

function existingFile(candidate, absCwd) {
  if (!isInsideCwd(candidate, absCwd)) return null;
  try {
    const st = fs.statSync(candidate);
    if (st.isFile()) return candidate;
  } catch { /* ignore */ }
  return null;
}

function resolveJsImport(spec, fromFile, absCwd) {
  if (!spec || (!spec.startsWith('./') && !spec.startsWith('../'))) return null;
  const base = path.resolve(path.dirname(fromFile), spec);
  const exact = existingFile(base, absCwd);
  if (exact) return exact;
  for (const ext of JS_EXTS) {
    const hit = existingFile(base + ext, absCwd);
    if (hit) return hit;
  }
  return null;
}

function resolvePyImport(dots, moduleName, fromFile, absCwd) {
  let baseDir = path.dirname(fromFile);
  if (dots && dots.length > 0) {
    for (let i = 1; i < dots.length; i++) {
      baseDir = path.dirname(baseDir);
    }
  } else {
    baseDir = absCwd;
  }
  const relPath = moduleName ? moduleName.replace(/\./g, path.sep) : '';
  const candidates = relPath
    ? [path.join(baseDir, `${relPath}.py`), path.join(baseDir, relPath, '__init__.py')]
    : [path.join(baseDir, '__init__.py')];
  for (const c of candidates) {
    const hit = existingFile(c, absCwd);
    if (hit) return hit;
  }
  return null;
}

function resolveRustMod(name, fromFile, absCwd) {
  const dir = path.dirname(fromFile);
  const candidates = [
    path.join(dir, `${name}.rs`),
    path.join(dir, name, 'mod.rs'),
    path.join(absCwd, 'src', `${name}.rs`),
    path.join(absCwd, 'src', name, 'mod.rs'),
  ];
  for (const c of candidates) {
    const hit = existingFile(c, absCwd);
    if (hit) return hit;
  }
  return null;
}

function resolveGoImport(spec, fromFile, absCwd) {
  if (!spec) return null;
  if (spec.startsWith('./') || spec.startsWith('../')) {
    const dir = path.resolve(path.dirname(fromFile), spec);
    if (!isInsideCwd(dir, absCwd)) return null;
    try {
      const files = fs.readdirSync(dir).filter((f) => f.endsWith('.go') && !f.endsWith('_test.go'));
      if (files.length) return path.join(dir, files[0]);
    } catch { /* ignore */ }
  }
  return null;
}

function resolveGdImport(resPath, absCwd) {
  if (!resPath || !resPath.startsWith('res://')) return null;
  const rel = resPath.slice('res://'.length).replace(/\//g, path.sep);
  return existingFile(path.join(absCwd, rel), absCwd);
}

function extractNeighborPaths(absFile, raw, absCwd) {
  const ext = path.extname(absFile).toLowerCase();
  const found = [];
  const push = (p) => {
    if (p) found.push(p);
  };

  if (['.js', '.mjs', '.cjs', '.ts', '.tsx', '.jsx'].includes(ext)) {
    const reFrom = /\b(?:import|export)\s+(?:[\s\S]*?\s+from\s+)?['"]([^'"]+)['"]/g;
    const reReq = /\brequire\s*\(\s*['"]([^'"]+)['"]\s*\)/g;
    const reDyn = /\bimport\s*\(\s*['"]([^'"]+)['"]\s*\)/g;
    for (const re of [reFrom, reReq, reDyn]) {
      let m;
      while ((m = re.exec(raw)) !== null) {
        push(resolveJsImport(m[1], absFile, absCwd));
      }
    }
  } else if (ext === '.py' || ext === '.pyi') {
    const rePy = /^\s*from\s+(\.*)([A-Za-z0-9_.]*)\s+import\b/gm;
    let m;
    while ((m = rePy.exec(raw)) !== null) {
      push(resolvePyImport(m[1], m[2], absFile, absCwd));
    }
  } else if (ext === '.rs') {
    const reMod = /^\s*(?:pub(?:\([^)]+\))?\s+)?mod\s+([A-Za-z_]\w*)\s*;/gm;
    const reUse = /^\s*(?:pub(?:\([^)]+\))?\s+)?use\s+crate::([A-Za-z_]\w*)/gm;
    let m;
    while ((m = reMod.exec(raw)) !== null) {
      push(resolveRustMod(m[1], absFile, absCwd));
    }
    while ((m = reUse.exec(raw)) !== null) {
      push(resolveRustMod(m[1], absFile, absCwd));
    }
  } else if (ext === '.go') {
    const reGo = /"([^"]+)"/g;
    const importBlocks = raw.match(/^\s*import\s+(?:\([\s\S]*?\)|"[^"]+")/gm) || [];
    for (const blk of importBlocks) {
      let m;
      while ((m = reGo.exec(blk)) !== null) {
        push(resolveGoImport(m[1], absFile, absCwd));
      }
    }
  } else if (ext === '.gd') {
    const reGd = /\b(?:preload|load)\s*\(\s*['"](res:\/\/[^'"]+)['"]\s*\)|^\s*extends\s+['"](res:\/\/[^'"]+)['"]/gm;
    let m;
    while ((m = reGd.exec(raw)) !== null) {
      push(resolveGdImport(m[1] || m[2], absCwd));
    }
  }

  return found;
}

export function buildOneHopSymbolBlock({
  filePaths = [],
  cwd = process.cwd(),
  maxTotalChars = 4000,
  maxNeighborChars = 900,
} = {}) {
  if (!Array.isArray(filePaths) || !filePaths.length || maxTotalChars <= HEADING.length + 10) {
    return '';
  }

  const absCwd = path.resolve(cwd || process.cwd());
  const inputKeys = new Set();
  const absInputs = [];

  for (const fp of filePaths) {
    const abs = path.resolve(absCwd, fp);
    inputKeys.add(normKey(abs));
    absInputs.push(abs);
  }

  const neighborKeys = new Set();
  const neighbors = [];

  for (const absFile of absInputs) {
    if (!isInsideCwd(absFile, absCwd)) continue;
    let raw;
    try {
      raw = fs.readFileSync(absFile, 'utf8');
    } catch {
      continue;
    }
    const found = extractNeighborPaths(absFile, raw, absCwd);
    for (const nAbs of found) {
      const key = normKey(nAbs);
      if (inputKeys.has(key) || neighborKeys.has(key)) continue;
      neighborKeys.add(key);
      neighbors.push(nAbs);
    }
  }

  if (!neighbors.length) return '';

  const parts = [HEADING];
  let used = HEADING.length;

  for (const nAbs of neighbors) {
    const remaining = maxTotalChars - used - 2;
    if (remaining < 80) break;

    let raw;
    try {
      raw = fs.readFileSync(nAbs, 'utf8');
    } catch {
      continue;
    }

    const rel = path.relative(absCwd, nAbs).replace(/\\/g, '/');
    const budget = Math.min(maxNeighborChars, remaining - rel.length - 10);
    if (budget < 40) break;

    const out = extractOutline(raw, nAbs, {
      maxChars: budget,
      maxEntries: 25,
      smallFileChars: 1,
    });
    const body = (out.text || '').trim();
    if (!body) continue;

    const block = `\n### ${rel}\n${body}`;
    if (used + block.length > maxTotalChars) {
      const clipped = block.slice(0, Math.max(0, maxTotalChars - used));
      if (clipped.length > rel.length + 20) {
        parts.push(clipped);
        used += clipped.length;
      }
      break;
    }
    parts.push(block);
    used += block.length;
  }

  return parts.length > 1 ? parts.join('\n') : '';
}
