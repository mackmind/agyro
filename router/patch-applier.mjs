// SEARCH/REPLACE patch parser and atomic 3-tier applier for REST models (SOTA-1).
// Pure Node ESM, zero external dependencies.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

export const REST_PATCH_INSTRUCTIONS = [
  'Return edits strictly as SEARCH/REPLACE blocks using this exact format (no commentary inside blocks):',
  'FILE: relative/path/to/file.ext',
  '<<<<<<< SEARCH',
  'exact lines to replace (leave empty to create a new file)',
  '=======',
  'replacement lines',
  '>>>>>>> REPLACE',
  'Zwracaj zmiany jako bloki SEARCH/REPLACE ze względną ścieżką FILE:. Pusty SEARCH tworzy nowy plik.',
].join('\n');

const FILE_LINE_RE = /^FILE:\s*(.+?)\s*$/;
const SEARCH_MARKER = '<<<<<<< SEARCH';
const DIVIDER_MARKER = '=======';
const REPLACE_MARKER = '>>>>>>> REPLACE';

function cleanFilePath(raw) {
  let p = String(raw || '').trim();
  if ((p.startsWith('`') && p.endsWith('`')) || (p.startsWith('"') && p.endsWith('"')) || (p.startsWith("'") && p.endsWith("'"))) {
    p = p.slice(1, -1).trim();
  }
  return p;
}

export function parsePatchBlocks(text) {
  const raw = String(text ?? '');
  if (!raw) return [];

  const lines = raw.split(/\r?\n/);
  const blocks = [];
  let currentFile = null;
  let state = 'idle'; // idle | search | replace
  let searchLines = [];
  let replaceLines = [];

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const trimmed = line.trim();

    if (state === 'idle') {
      const fm = trimmed.match(FILE_LINE_RE);
      if (fm) {
        currentFile = cleanFilePath(fm[1]);
        continue;
      }
      if (trimmed === SEARCH_MARKER && currentFile) {
        state = 'search';
        searchLines = [];
        replaceLines = [];
        continue;
      }
    } else if (state === 'search') {
      if (trimmed === DIVIDER_MARKER) {
        state = 'replace';
        continue;
      }
      searchLines.push(line);
    } else if (state === 'replace') {
      if (trimmed === REPLACE_MARKER) {
        blocks.push({
          file: currentFile,
          search: searchLines.join('\n'),
          replace: replaceLines.join('\n'),
        });
        state = 'idle';
        searchLines = [];
        replaceLines = [];
        continue;
      }
      replaceLines.push(line);
    }
  }

  return blocks;
}

function isInsideDir(absTarget, absBase) {
  const rel = path.relative(absBase, absTarget);
  if (!rel || rel === '') return false;
  if (rel === '..' || rel.startsWith(`..${path.sep}`) || path.isAbsolute(rel)) return false;
  return true;
}

function normalizePathForCompare(p) {
  const normalized = path.resolve(p).replace(/\\/g, '/').replace(/\/+$/, '');
  return process.platform === 'win32' ? normalized.toLowerCase() : normalized;
}

function expandBlockedPath(bp) {
  let s = String(bp || '').trim();
  if (!s) return '';
  const home = os.homedir();
  if (s.startsWith('~/') || s.startsWith('~\\')) {
    s = path.join(home, s.slice(2));
  }
  return normalizePathForCompare(s);
}

function isBlockedPath(absTarget, blockedWritePaths = []) {
  if (!Array.isArray(blockedWritePaths) || !blockedWritePaths.length) return false;
  const targetNorm = normalizePathForCompare(absTarget);
  for (const bp of blockedWritePaths) {
    const norm = expandBlockedPath(bp);
    if (!norm) continue;
    if (targetNorm === norm || targetNorm.startsWith(`${norm}/`)) return true;
  }
  return false;
}

function detectEol(text) {
  return text.includes('\r\n') ? '\r\n' : '\n';
}

function normalizeLineTrailing(line) {
  return line.replace(/[ \t]+$/, '');
}

function minIndentOf(lines) {
  let min = Infinity;
  for (const line of lines) {
    if (!line.trim()) continue;
    const m = line.match(/^[ \t]*/);
    const len = m ? m[0].length : 0;
    if (len < min) min = len;
  }
  return min === Infinity ? 0 : min;
}

function indentPrefixOf(lines) {
  let min = Infinity;
  let prefix = '';
  for (const line of lines) {
    if (!line.trim()) continue;
    const m = line.match(/^[ \t]*/);
    const ws = m ? m[0] : '';
    if (ws.length < min) {
      min = ws.length;
      prefix = ws;
    }
  }
  return prefix;
}

function stripIndent(lines, count) {
  return lines.map((l) => {
    if (!l.trim()) return '';
    return l.length >= count ? l.slice(count) : l.trimStart();
  });
}

function applySingleBlock(content, block) {
  const { search, replace } = block;

  // Empty search creates a new file only when it does not exist.
  if (search === '') {
    if (content !== null) {
      return { ok: false, reason: 'file_already_exists_for_empty_search' };
    }
    return { ok: true, content: replace };
  }

  if (content === null) {
    return { ok: false, reason: 'file_not_found' };
  }

  // Tier 1: exact substring match.
  const exactIdx = content.indexOf(search);
  if (exactIdx !== -1) {
    return {
      ok: true,
      content: content.slice(0, exactIdx) + replace + content.slice(exactIdx + search.length),
    };
  }

  const eol = detectEol(content);
  const contentLines = content.split(/\r?\n/);
  const searchLines = search.split(/\r?\n/);
  const replaceLines = replace.split(/\r?\n/);
  const winLen = searchLines.length;

  // Tier 2: line-normalized match (CRLF/LF normalized + trailing whitespace stripped).
  if (winLen > 0 && winLen <= contentLines.length) {
    const normSearch = searchLines.map(normalizeLineTrailing);
    const normContent = contentLines.map(normalizeLineTrailing);
    for (let i = 0; i <= normContent.length - winLen; i++) {
      let matched = true;
      for (let j = 0; j < winLen; j++) {
        if (normContent[i + j] !== normSearch[j]) {
          matched = false;
          break;
        }
      }
      if (matched) {
        const nextLines = [
          ...contentLines.slice(0, i),
          ...replaceLines,
          ...contentLines.slice(i + winLen),
        ];
        return { ok: true, content: nextLines.join(eol) };
      }
    }
  }

  // Tier 3: indentation-relative match (preserves target base indentation & EOL).
  if (winLen > 0 && winLen <= contentLines.length) {
    const searchBase = minIndentOf(searchLines);
    const relSearch = stripIndent(searchLines, searchBase).map(normalizeLineTrailing);
    const replaceBase = minIndentOf(replaceLines);
    const relReplace = stripIndent(replaceLines, replaceBase);

    for (let i = 0; i <= contentLines.length - winLen; i++) {
      const windowLines = contentLines.slice(i, i + winLen);
      const targetBase = minIndentOf(windowLines);
      const relWindow = stripIndent(windowLines, targetBase).map(normalizeLineTrailing);
      let matched = true;
      for (let j = 0; j < winLen; j++) {
        if (relWindow[j] !== relSearch[j]) {
          matched = false;
          break;
        }
      }
      if (matched) {
        const targetPrefix = indentPrefixOf(windowLines);
        const reindented = relReplace.map((l) => (l.trim() ? `${targetPrefix}${l}` : ''));
        const nextLines = [
          ...contentLines.slice(0, i),
          ...reindented,
          ...contentLines.slice(i + winLen),
        ];
        return { ok: true, content: nextLines.join(eol) };
      }
    }
  }

  return { ok: false, reason: 'search_block_not_found' };
}

function makePreview(search) {
  const s = String(search ?? '').replace(/\r?\n/g, '\\n');
  return s.length > 120 ? `${s.slice(0, 117)}...` : s;
}

export function applyPatchBlocks({
  blocks = [],
  cwd = process.cwd(),
  allowProtected = false,
  blockedWritePaths = [],
  decideFileToolFn = null,
} = {}) {
  const appliedFiles = [];
  const failedBlocks = [];

  if (!Array.isArray(blocks) || blocks.length === 0) {
    return { ok: false, appliedFiles, failedBlocks };
  }

  const absCwd = path.resolve(cwd);
  const byFile = new Map();

  for (const block of blocks) {
    const file = String(block?.file || '').trim();
    if (!file) {
      failedBlocks.push({ file: '', reason: 'missing_file_path', searchPreview: makePreview(block?.search) });
      continue;
    }

    const absTarget = path.resolve(absCwd, file);
    if (!isInsideDir(absTarget, absCwd)) {
      failedBlocks.push({ file, reason: 'path_traversal_blocked', searchPreview: makePreview(block?.search) });
      continue;
    }

    if (!allowProtected && isBlockedPath(absTarget, blockedWritePaths)) {
      failedBlocks.push({ file, reason: 'protected_path_blocked', searchPreview: makePreview(block?.search) });
      continue;
    }

    if (typeof decideFileToolFn === 'function') {
      const decision = decideFileToolFn(absTarget, { file, absPath: absTarget, action: 'write' });
      const verdict = typeof decision === 'string' ? decision : decision?.decision;
      if (verdict !== 'allow') {
        failedBlocks.push({ file, reason: `policy_rejected:${verdict || 'deny'}`, searchPreview: makePreview(block?.search) });
        continue;
      }
    }

    if (!byFile.has(absTarget)) {
      byFile.set(absTarget, { relFile: file, blocks: [] });
    }
    byFile.get(absTarget).blocks.push(block);
  }

  for (const [absTarget, entry] of byFile.entries()) {
    let content = null;
    if (fs.existsSync(absTarget)) {
      try {
        content = fs.readFileSync(absTarget, 'utf8');
      } catch (err) {
        for (const b of entry.blocks) {
          failedBlocks.push({
            file: entry.relFile,
            reason: `read_error:${err.code || err.message}`,
            searchPreview: makePreview(b?.search),
          });
        }
        continue;
      }
    }

    let fileFailed = false;
    let nextContent = content;
    for (const b of entry.blocks) {
      const res = applySingleBlock(nextContent, b);
      if (!res.ok) {
        fileFailed = true;
        failedBlocks.push({
          file: entry.relFile,
          reason: res.reason,
          searchPreview: makePreview(b?.search),
        });
        break;
      }
      nextContent = res.content;
    }

    if (fileFailed) continue;

    try {
      fs.mkdirSync(path.dirname(absTarget), { recursive: true });
      fs.writeFileSync(absTarget, nextContent, 'utf8');
      appliedFiles.push(entry.relFile);
    } catch (err) {
      failedBlocks.push({
        file: entry.relFile,
        reason: `write_error:${err.code || err.message}`,
        searchPreview: makePreview(entry.blocks[0]?.search),
      });
    }
  }

  return {
    ok: failedBlocks.length === 0 && appliedFiles.length > 0,
    appliedFiles,
    failedBlocks,
  };
}
