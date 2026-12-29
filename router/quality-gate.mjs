// Layer 1 (Zero-Token) Deterministic Quality Gate. Harness-neutral standalone build (port of the AGY gate, 2026-12-17).
// Enforces strict order:
//   1. Secret Gate (gitleaks + regex fallback) — MUST pass before any external LLM sees the diff.
//   2. Lint / Syntax / Typecheck on changed files only (zero duplicate tools per language).
//   3. Targeted fast tests (per-repo .agents/bugbot.json or matched test file, hard timeout).
// Pure Node ESM, zero external deps, windowsHide: true on all subprocesses.
import { spawnSync, execFile } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';
import { redactSecrets } from './redact.mjs';

const execFileAsync = promisify(execFile);

const DEFAULT_TIMEOUT_MS = 25000;
const MAX_OUTPUT_CHARS = 3000;

const SECRET_REGEXES = [
  ['private_key', /-----BEGIN [A-Z ]*PRIVATE KEY-----/],
  ['openai_or_sk', /\bsk-(?:proj-|live-|test-|or-v1-)?[A-Za-z0-9_-]{20,}\b/],
  ['github_pat', /\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}\b/],
  ['aws_access_key', /\bAKIA[0-9A-Z]{16}\b/],
  ['google_api_key', /\bAIza[0-9A-Za-z_-]{30,}\b/],
  ['slack_token', /\bxox[baprs]-[A-Za-z0-9-]{14,}\b/],
  ['jwt_token', /\beyJ[A-Za-z0-9_-]{12,}\.[A-Za-z0-9_-]{12,}\.[A-Za-z0-9_-]{12,}\b/],
];

// Locate executables even if the current shell PATH doesn't include user tool dirs.
function resolveTool(name, extraCandidates = []) {
  const isWin = process.platform === 'win32';
  const home = os.homedir();
  const envPath = process.env.SMART_ROUTER_TOOL_PATH;
  const envDirs = envPath ? envPath.split(path.delimiter).map((d) => d.trim()).filter(Boolean) : [];
  const envCandidates = [];
  for (const dir of envDirs) {
    for (const file of [`${name}.exe`, `${name}.cmd`, `${name}.bat`, name]) {
      envCandidates.push(path.join(dir, file));
    }
  }
  const candidates = [
    ...envCandidates,
    ...extraCandidates,
    ...(isWin ? [
      path.join(home, 'AppData', 'Local', 'Microsoft', 'WinGet', 'Links', `${name}.exe`),
      path.join(home, '.local', 'bin', `${name}.exe`),
      path.join(home, '.local', 'bin', `${name}.cmd`),
      path.join(home, '.cargo', 'bin', `${name}.exe`),
      path.join(home, 'AppData', 'Local', 'Python', 'pythoncore-3.14-64', 'Scripts', `${name}.exe`),
      // Standard Windows Go toolchain locations (official installer, legacy root, GOPATH bin).
      path.join(home, 'AppData', 'Local', 'Programs', 'Go', 'bin', `${name}.exe`),
      path.join('C:\\Program Files\\Go\\bin', `${name}.exe`),
      path.join('C:\\Go\\bin', `${name}.exe`),
      path.join(home, 'go', 'bin', `${name}.exe`),
    ] : []),
  ];
  for (const c of candidates) {
    if (c && fs.existsSync(c)) return c;
  }
  const probe = spawnSync(isWin ? 'where.exe' : 'which', [name], {
    windowsHide: true, encoding: 'utf8', timeout: 3000,
  });
  if (probe.status === 0 && probe.stdout) {
    const lines = probe.stdout.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
    const usable = isWin ? lines.filter((p) => /\.(exe|cmd|bat|com)$/i.test(p)) : lines;
    const first = (usable.length ? usable : lines).find((p) => fs.existsSync(p));
    if (first) return first;
  }
  return null;
}

function resolveNpmCmdScript(cmdPath) {
  try {
    const txt = fs.readFileSync(cmdPath, 'utf8');
    const dir = path.dirname(cmdPath);
    const m = txt.match(/"%dp0%\\([^"]+\.(?:m?js|cjs))"/i) || txt.match(/"%~dp0\\([^"]+\.(?:m?js|cjs))"/i);
    if (m) {
      const target = path.resolve(dir, m[1]);
      if (fs.existsSync(target)) return target;
    }
  } catch { /* ignore */ }
  return null;
}

function quoteWinArg(a) {
  const s = String(a);
  if (!/[\s"&|<>^()]/.test(s)) return s;
  return `"${s.replace(/"/g, '""')}"`;
}

function runCmd(bin, args, { cwd, timeoutMs = DEFAULT_TIMEOUT_MS, input = undefined, shell = false, env = undefined } = {}) {
  const isCmdShim = process.platform === 'win32' && /\.(cmd|bat)$/i.test(bin);
  let actualBin = bin;
  let actualArgs = args;
  const opts = {
    cwd,
    input,
    shell,
    env,
    windowsHide: true,
    encoding: 'utf8',
    timeout: timeoutMs,
    maxBuffer: 4 * 1024 * 1024,
  };
  if (isCmdShim) {
    const nodeScript = resolveNpmCmdScript(bin);
    if (nodeScript) {
      actualBin = process.execPath;
      actualArgs = [nodeScript, ...args];
    } else {
      actualBin = 'cmd.exe';
      const cmdLine = `"${[quoteWinArg(bin), ...args.map(quoteWinArg)].join(' ')}"`;
      actualArgs = ['/d', '/s', '/c', cmdLine];
      opts.windowsVerbatimArguments = true;
    }
  }
  const started = Date.now();
  const r = spawnSync(actualBin, actualArgs, opts);
  return {
    status: r.status,
    timedOut: r.error?.code === 'ETIMEDOUT',
    error: r.error ? r.error.message : null,
    stdout: (r.stdout || '').trim(),
    stderr: (r.stderr || '').trim(),
    durationMs: Date.now() - started,
  };
}

// Prepend tool directories (cargo/go bin dirs) to PATH so `cargo clippy`, `cargo fmt`,
// `go vet` and `go test` always resolve their sibling binaries (rustc.exe,
// cargo-clippy.exe, cargo-fmt.exe, gofmt.exe) even in a non-login Windows shell.
function envWithToolDirs(dirs = []) {
  const list = (Array.isArray(dirs) ? dirs : [dirs])
    .filter((d) => typeof d === 'string' && d.trim().length > 0)
    .map((d) => path.resolve(d));
  if (!list.length) return undefined;
  const sep = process.platform === 'win32' ? ';' : ':';
  const env = { ...process.env };
  const pathKey = Object.keys(env).find((k) => /^path$/i.test(k)) || 'PATH';
  const base = String(env[pathKey] || '');
  const seen = new Set(base.split(sep).map((s) => s.trim().toLowerCase()).filter(Boolean));
  const prepend = [];
  for (const d of list) {
    const key = d.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    prepend.push(d);
  }
  if (!prepend.length) return undefined;
  env[pathKey] = [...prepend, base].filter(Boolean).join(sep);
  return env;
}

export function loadRepoGateConfig(cwd) {
  const abs = path.resolve(cwd || process.cwd());
  const home = path.resolve(os.homedir()).toLowerCase();
  const parent = path.dirname(abs);
  const dirs = [abs];
  // Allow 1-level parent inheritance for versioned multi-tree repos (e.g. app/app-v0.62),
  // while never treating the user's home directory (~/.agents) as a repo config.
  if (parent && parent !== abs && parent.toLowerCase() !== home) {
    dirs.push(parent);
  }
  for (const dir of dirs) {
    for (const p of [path.join(dir, '.agents', 'bugbot.json'), path.join(dir, '.bugbot.json')]) {
      if (!fs.existsSync(p)) continue;
      try {
        const parsed = JSON.parse(fs.readFileSync(p, 'utf8'));
        return { path: p, config: parsed && typeof parsed === 'object' ? parsed : {} };
      } catch { /* ignore malformed */ }
    }
  }
  return { path: null, config: {} };
}

// Group changed files by their nearest manifest root (Cargo.toml / go.mod), walking up
// from each file and stopping at `cwd`. Essential for monorepos where a crate manifest
// (e.g. `native/app-core/Cargo.toml`) sits several levels below the git root.
export function findNearestManifestRoots(cwd, files, manifestName) {
  const absCwd = path.resolve(cwd || process.cwd());
  const groups = new Map();
  const manifest = String(manifestName || '').trim();
  if (!manifest) return [];
  for (const entry of Array.isArray(files) ? files : []) {
    const rel = String(entry || '').replace(/\\/g, '/').trim();
    if (!rel) continue;
    const absFile = path.resolve(absCwd, rel);
    const inside = path.relative(absCwd, absFile);
    if (!inside || inside.startsWith('..') || path.isAbsolute(inside)) continue;
    let dir = path.dirname(absFile);
    let rootDir = null;
    for (;;) {
      if (fs.existsSync(path.join(dir, manifest))) { rootDir = dir; break; }
      if (path.resolve(dir) === absCwd) break;
      const parent = path.dirname(dir);
      if (parent === dir) break;
      const relParent = path.relative(absCwd, parent);
      if (relParent.startsWith('..') || path.isAbsolute(relParent)) break;
      dir = parent;
    }
    if (!rootDir) continue;
    if (!groups.has(rootDir)) groups.set(rootDir, { rootDir, files: [] });
    const groupRel = path.relative(rootDir, absFile).replace(/\\/g, '/');
    if (!groups.get(rootDir).files.includes(groupRel)) groups.get(rootDir).files.push(groupRel);
  }
  return [...groups.values()];
}

function getNewUntrackedFiles(cwd, baseRef = null) {
  const r = runCmd('git', ['ls-files', '--others', '--exclude-standard'], { cwd, timeoutMs: 5000 });
  if (r.status !== 0 || !r.stdout) return [];
  const untracked = r.stdout.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
  if (!baseRef || !untracked.length) return untracked;
  const tree = runCmd('git', ['ls-tree', '-r', '--name-only', baseRef], { cwd, timeoutMs: 5000 });
  if (tree.status !== 0) return untracked;
  const inBase = new Set(tree.stdout.split(/\r?\n/).map((s) => s.trim()).filter(Boolean));
  return untracked.filter((f) => !inBase.has(f));
}

export function getChangedFiles(cwd, { baseRef = null, paths = null } = {}) {
  if (Array.isArray(paths) && paths.length) {
    return paths
      .map((p) => path.relative(cwd, path.resolve(cwd, p)).replace(/\\/g, '/'))
      .filter((p) => fs.existsSync(path.join(cwd, p)));
  }
  const files = new Set();
  if (baseRef) {
    const r = runCmd('git', ['diff', '--name-only', '--diff-filter=ACMR', baseRef], { cwd, timeoutMs: 5000 });
    if (r.status === 0) for (const l of r.stdout.split(/\r?\n/)) if (l.trim()) files.add(l.trim());
    for (const u of getNewUntrackedFiles(cwd, baseRef)) files.add(u);
  } else {
    const r1 = runCmd('git', ['diff', '--name-only', '--diff-filter=ACMR', 'HEAD'], { cwd, timeoutMs: 5000 });
    if (r1.status === 0) {
      for (const l of r1.stdout.split(/\r?\n/)) if (l.trim()) files.add(l.trim());
    } else {
      const r1b = runCmd('git', ['diff', '--name-only', '--diff-filter=ACMR'], { cwd, timeoutMs: 5000 });
      if (r1b.status === 0) for (const l of r1b.stdout.split(/\r?\n/)) if (l.trim()) files.add(l.trim());
    }
    for (const u of getNewUntrackedFiles(cwd, null)) files.add(u);
  }
  return [...files].filter((f) => fs.existsSync(path.join(cwd, f)));
}

export function getDiffText(cwd, { baseRef = null, contextLines = 8, maxChars = 60000 } = {}) {
  const args = baseRef
    ? ['diff', `-U${contextLines}`, baseRef]
    : ['diff', `-U${contextLines}`, 'HEAD'];
  let r = runCmd('git', args, { cwd, timeoutMs: 8000 });
  if (r.status !== 0 && !baseRef) {
    r = runCmd('git', ['diff', `-U${contextLines}`], { cwd, timeoutMs: 8000 });
  }
  let diff = r.stdout || '';
  const newUntracked = getNewUntrackedFiles(cwd, baseRef);
  if (newUntracked.length) {
    for (const rel of newUntracked.slice(0, 12)) {
      const abs = path.join(cwd, rel);
      try {
        const st = fs.statSync(abs);
        if (st.size > 40000) continue;
        const body = fs.readFileSync(abs, 'utf8');
        if (body.includes('\u0000')) continue;
        const lines = body.split(/\r?\n/).map((l) => '+' + l).join('\n');
        diff += `\n--- /dev/null\n+++ b/${rel}\n@@ -0,0 +1,${body.split(/\r?\n/).length} @@\n${lines}\n`;
      } catch { /* ignore */ }
    }
  }
  const truncated = diff.length > maxChars;
  return {
    diff: truncated ? diff.slice(0, maxChars) + '\n[... diff truncated ...]' : diff,
    totalChars: diff.length,
    truncated,
  };
}

// Fast regex + known-env-secret check over added lines in a diff (or raw text).
export function scanTextForSecrets(text, secretValues = []) {
  const hits = [];
  const src = String(text || '');
  const lines = src.split(/\r?\n/);
  const known = (Array.isArray(secretValues) ? secretValues : []).filter((v) => typeof v === 'string' && v.length >= 8);
  const isPlain = !/(?:^|\n)@@ /.test(src);
  let currentFile = '(diff)';
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (line.startsWith('+++ b/')) { currentFile = line.slice(6).trim(); continue; }
    const isDiffLine = line.startsWith('+') && !line.startsWith('+++');
    if (!isDiffLine && !isPlain) continue;
    for (const secret of known) {
      if (line.includes(secret)) {
        hits.push({ file: currentFile, line: i + 1, kind: 'env_secret' });
        break;
      }
    }
    for (const [kind, re] of SECRET_REGEXES) {
      const m = line.match(re);
      if (!m) continue;
      if (/REDACTED|EXAMPLE|PLACEHOLDER|DUMMY|YOUR_API_KEY|changeme/i.test(m[0])) continue;
      hits.push({ file: currentFile, line: i + 1, kind });
    }
  }
  return hits;
}

export function runSecretGate(cwd, { baseRef = null, diffText = null, timeoutMs = 15000, secretValues = [] } = {}) {
  const started = Date.now();
  const findings = [];
  const gitleaks = resolveTool('gitleaks');
  let toolUsed = 'regex-fallback';
  let gitleaksFound = false;

  const diff = diffText !== null ? diffText : getDiffText(cwd, { baseRef, contextLines: 1, maxChars: 200000 }).diff;
  if (!diff.trim()) {
    return { name: 'secret-gate', status: 'SKIPPED', detail: 'brak zmian do skanowania', findings: [], durationMs: Date.now() - started };
  }

  if (gitleaks) {
    toolUsed = 'gitleaks';
    const r = runCmd(gitleaks, ['stdin', '--no-banner', '--redact'], { cwd, input: diff, timeoutMs });
    if (r.status === 1) {
      gitleaksFound = true;
      findings.push({ tool: 'gitleaks', detail: redactSecrets((r.stderr || r.stdout || 'secret detected').slice(0, 600), secretValues) });
    } else if (r.status !== 0 && r.status !== 1) {
      toolUsed = 'gitleaks-error+regex';
    }
  }

  const regexHits = scanTextForSecrets(diff, secretValues);
  const seenKeys = new Set();
  for (const h of regexHits) {
    const key = `${h.file}:${h.line}:${h.kind}`;
    if (seenKeys.has(key)) continue;
    seenKeys.add(key);
    // If gitleaks already reported a single-secret diff, avoid double-counting that same single hit,
    // while preserving any additional distinct secrets (different line/kind) or env_secret hits.
    if (gitleaksFound && seenKeys.size === 1 && h.kind !== 'env_secret') continue;
    findings.push({ tool: 'regex', file: h.file, line: h.line, kind: h.kind });
  }

  if (findings.length) {
    return {
      name: 'secret-gate',
      status: 'FAIL',
      tool: toolUsed,
      detail: `Wykryto ${findings.length} potencjalnych sekretów (wysyłka do zewnętrznych LLM zablokowana).`,
      findings,
      durationMs: Date.now() - started,
    };
  }
  return {
    name: 'secret-gate',
    status: 'PASS',
    tool: toolUsed,
    detail: `0 sekretów (${toolUsed})`,
    findings: [],
    durationMs: Date.now() - started,
  };
}

function clip(s, secrets = []) {
  const clean = redactSecrets(String(s || '').trim(), secrets);
  return clean.length > MAX_OUTPUT_CHARS ? clean.slice(0, MAX_OUTPUT_CHARS) + '\n[... truncated ...]' : clean;
}

function parseJsonOutput(text) {
  const s = String(text || '').trim();
  if (!s) return null;
  try { return JSON.parse(s); } catch { /* try to salvage a JSON object below */ }
  const start = s.indexOf('{');
  const end = s.lastIndexOf('}');
  if (start >= 0 && end > start) {
    try { return JSON.parse(s.slice(start, end + 1)); } catch { /* ignore */ }
  }
  return null;
}

function rootLabel(cwd, rootDir) {
  const rel = path.relative(cwd, rootDir).replace(/\\/g, '/');
  return rel || '.';
}

// `file:line [rule] message` lines for a tool's JSON findings (max 10 unless overridden).
function formatToolFindings(findings, cwd, max = 10) {
  const list = Array.isArray(findings) ? findings : [];
  const lines = list.slice(0, max).map((f) => {
    const raw = String(f?.file || f?.path || '?');
    const abs = path.isAbsolute(raw) ? raw : path.resolve(cwd, raw);
    const file = path.relative(cwd, abs).replace(/\\/g, '/') || raw;
    const line = f?.line ?? f?.line_no ?? f?.row;
    const rule = String(f?.rule || f?.id || 'rule');
    const sev = f?.severity ? `/${f.severity}` : '';
    const msg = String(f?.message || f?.msg || '').trim();
    return `${file}${line ? `:${line}` : ''} [${rule}${sev}]${msg ? ` ${msg}` : ''}`;
  });
  if (list.length > max) lines.push(`… +${list.length - max} more`);
  return lines.join('\n');
}

// Deduplicated `./` style Go packages for the changed .go files (relative to modDir).
function goPackages(modDir, files) {
  const pkgs = new Set();
  for (const f of Array.isArray(files) ? files : []) {
    if (!/\.go$/i.test(f)) continue;
    const dir = path.posix.dirname(String(f).replace(/\\/g, '/'));
    pkgs.add(!dir || dir === '.' ? './' : `./${dir}`);
  }
  return [...pkgs];
}

// rustup ships cargo-fmt.exe / cargo-clippy.exe proxies even when the component itself is
// missing, so a "component not installed" error means "tool unavailable" (SKIPPED),
// not a formatting/lint failure.
function missingRustComponent(output) {
  return /is not installed for the toolchain|is required to be installed|rustup component add/i.test(String(output || ''));
}

function checkPython(cwd, pyFiles, repoCfg, timeoutMs, secrets) {
  const checks = [];
  if (!pyFiles.length) return checks;

  // 1. Ruff (lint + S security rules — covers flake8 + bandit without duplication)
  const ruff = resolveTool('ruff');
  if (ruff) {
    const ruffArgs = ['check', '--select', 'E,F,W,B,S', '--no-fix', ...pyFiles];
    const r = runCmd(ruff, ruffArgs, { cwd, timeoutMs });
    checks.push({
      name: 'python:ruff',
      status: r.timedOut ? 'FAIL' : (r.status === 0 ? 'PASS' : 'FAIL'),
      files: pyFiles.length,
      exitCode: r.status,
      durationMs: r.durationMs,
      detail: r.status === 0 ? `0 błędów (${pyFiles.length} plików)` : clip(r.stdout || r.stderr || r.error, secrets),
    });
  } else {
    checks.push({ name: 'python:ruff', status: 'SKIPPED', detail: 'ruff nieznaleziony' });
  }

  // 2. Typecheck: pyright by default (or mypy if explicitly configured in .agents/bugbot.json — never both!)
  const preferMypy = repoCfg.pythonTypechecker === 'mypy';
  const checkerName = preferMypy ? 'mypy' : 'pyright';
  const checkerBin = resolveTool(checkerName) || resolveTool(preferMypy ? 'pyright' : 'mypy');
  if (checkerBin && repoCfg.pythonTypechecker !== 'off') {
    const actualName = path.basename(checkerBin).toLowerCase().includes('mypy') ? 'mypy' : 'pyright';
    const args = actualName === 'pyright' ? ['--outputjson', ...pyFiles] : ['--no-error-summary', ...pyFiles];
    const r = runCmd(checkerBin, args, { cwd, timeoutMs });
    let detail = '';
    if (actualName === 'pyright' && r.stdout.startsWith('{')) {
      try {
        const j = JSON.parse(r.stdout);
        const errs = (j.generalDiagnostics || []).filter((d) => d.severity === 'error');
        if (!errs.length) {
          checks.push({ name: `python:${actualName}`, status: 'PASS', files: pyFiles.length, exitCode: 0, durationMs: r.durationMs, detail: `0 błędów typów (${pyFiles.length} plików)` });
          return checks;
        }
        detail = errs.slice(0, 12).map((d) => `${path.relative(cwd, d.file || '')}:${(d.range?.start?.line ?? 0) + 1} — ${d.message}`).join('\n');
      } catch {
        detail = clip(r.stdout || r.stderr, secrets);
      }
    } else {
      detail = r.status === 0 ? `0 błędów typów (${pyFiles.length} plików)` : clip(r.stdout || r.stderr || r.error, secrets);
    }
    checks.push({
      name: `python:${actualName}`,
      status: r.timedOut ? 'FAIL' : (r.status === 0 ? 'PASS' : 'FAIL'),
      files: pyFiles.length,
      exitCode: r.status,
      durationMs: r.durationMs,
      detail,
    });
  } else {
    checks.push({ name: 'python:typecheck', status: 'SKIPPED', detail: repoCfg.pythonTypechecker === 'off' ? 'wyłączone w bugbot.json' : 'brak pyright/mypy' });
  }
  return checks;
}

function checkJsTs(cwd, jsFiles, timeoutMs, secrets) {
  const checks = [];
  if (!jsFiles.length) return checks;

  // 1. Syntax check for plain JS/MJS/CJS via node --check
  const plainJs = jsFiles.filter((f) => /\.(?:m?js|cjs)$/i.test(f));
  if (plainJs.length) {
    const failed = [];
    let dur = 0;
    for (const f of plainJs) {
      const r = runCmd(process.execPath, ['--check', f], { cwd, timeoutMs: 8000 });
      dur += r.durationMs;
      if (r.status !== 0) failed.push(`${f}: ${clip(r.stderr || r.stdout, secrets)}`);
    }
    checks.push({
      name: 'js:node-check',
      status: failed.length ? 'FAIL' : 'PASS',
      files: plainJs.length,
      durationMs: dur,
      detail: failed.length ? failed.join('\n') : `składnia OK (${plainJs.length} plików)`,
    });
  }

  // 2. Lint: repo-local eslint if installed, else global biome (never both!)
  const localEslint = path.join(cwd, 'node_modules', '.bin', process.platform === 'win32' ? 'eslint.cmd' : 'eslint');
  if (fs.existsSync(localEslint)) {
    const r = runCmd(localEslint, ['--no-warn-ignored', ...jsFiles], { cwd, timeoutMs });
    checks.push({
      name: 'js:eslint(local)',
      status: r.timedOut ? 'FAIL' : (r.status === 0 ? 'PASS' : 'FAIL'),
      files: jsFiles.length,
      exitCode: r.status,
      durationMs: r.durationMs,
      detail: r.status === 0 ? `0 błędów (${jsFiles.length} plików)` : clip(r.stdout || r.stderr || r.error, secrets),
    });
  } else {
    const biome = resolveTool('biome');
    if (biome) {
      const r = runCmd(biome, ['lint', '--diagnostic-level=error', ...jsFiles], { cwd, timeoutMs });
      checks.push({
        name: 'js:biome',
        status: r.timedOut ? 'FAIL' : (r.status === 0 ? 'PASS' : 'FAIL'),
        files: jsFiles.length,
        exitCode: r.status,
        durationMs: r.durationMs,
        detail: r.status === 0 ? `0 błędów (${jsFiles.length} plików)` : clip(r.stdout || r.stderr || r.error, secrets),
      });
    } else {
      checks.push({ name: 'js:lint', status: 'SKIPPED', detail: 'brak lokalnego eslint i globalnego biome' });
    }
  }
  return checks;
}

function checkPowerShell(cwd, psFiles, repoCfg, timeoutMs, secrets) {
  if (!psFiles.length) return [];
  const sevList = Array.isArray(repoCfg?.psSeverity)
    ? repoCfg.psSeverity
    : (typeof repoCfg?.psSeverity === 'string' ? repoCfg.psSeverity.split(',').map((s) => s.trim()).filter(Boolean) : ['Error']);
  const sevArg = sevList.map((s) => `'${s.replace(/'/g, "''")}'`).join(',');
  const fileArgs = psFiles.map((f) => `'${f.replace(/'/g, "''")}'`).join(',');
  const script = `if (-not (Get-Module -ListAvailable PSScriptAnalyzer)) { exit 42 }; $all = @(${fileArgs}) | ForEach-Object { Invoke-ScriptAnalyzer -Path $_ }; $fail = @($all | Where-Object { $_.Severity.ToString() -in @(${sevArg}) }); $warns = @($all | Where-Object { $_.Severity.ToString() -eq 'Warning' }).Count; if ($fail.Count -gt 0) { $fail | ForEach-Object { "$($_.ScriptName):$($_.Line) [$($_.Severity)/$($_.RuleName)] $($_.Message)" }; exit 1 } else { Write-Output "WARNS:$warns"; exit 0 }`;
  const r = runCmd('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', script], { cwd, timeoutMs });
  if (r.status === 42) return [{ name: 'ps:PSScriptAnalyzer', status: 'SKIPPED', detail: 'moduł PSScriptAnalyzer niezainstalowany' }];
  const wm = r.stdout.match(/WARNS:(\d+)/);
  const warnNote = wm && Number(wm[1]) > 0 ? `; ${wm[1]} ostrzeżeń` : '';
  return [{
    name: 'ps:PSScriptAnalyzer',
    status: r.timedOut ? 'FAIL' : (r.status === 0 ? 'PASS' : 'FAIL'),
    files: psFiles.length,
    exitCode: r.status,
    durationMs: r.durationMs,
    detail: r.status === 0 ? `0 błędów (${psFiles.length} plików${warnNote})` : clip(r.stdout || r.stderr || r.error, secrets),
  }];
}

function checkShell(cwd, shFiles, timeoutMs, secrets) {
  if (!shFiles.length) return [];
  const sc = resolveTool('shellcheck');
  if (!sc) return [{ name: 'sh:shellcheck', status: 'SKIPPED', detail: 'shellcheck nieznaleziony' }];
  const r = runCmd(sc, ['--severity=error', ...shFiles], { cwd, timeoutMs });
  return [{
    name: 'sh:shellcheck',
    status: r.timedOut ? 'FAIL' : (r.status === 0 ? 'PASS' : 'FAIL'),
    files: shFiles.length,
    exitCode: r.status,
    durationMs: r.durationMs,
    detail: r.status === 0 ? `0 błędów (${shFiles.length} plików)` : clip(r.stdout || r.stderr || r.error, secrets),
  }];
}

function checkRust(cwd, rustFiles, repoCfg, timeoutMs, secrets) {
  if (!rustFiles.length) return [];
  const roots = findNearestManifestRoots(cwd, rustFiles, 'Cargo.toml');
  if (!roots.length) return [{ name: 'rust:manifest', status: 'SKIPPED', detail: 'brak Cargo.toml' }];

  const checks = [];
  const ohmyrust = resolveTool('ohmyrust');
  const cargo = resolveTool('cargo');
  const cargoEnv = envWithToolDirs([cargo ? path.dirname(cargo) : null, path.join(os.homedir(), '.cargo', 'bin')]);
  const multi = roots.length > 1;

  for (const { rootDir, files } of roots) {
    const suffix = multi ? ` (${rootLabel(cwd, rootDir)})` : '';

    // R1: ohmyrust audit (zero-compile AST scan on changed files only).
    if (repoCfg.rustAudit === 'off') {
      checks.push({ name: 'rust:ohmyrust-audit', status: 'SKIPPED', detail: `wyłączone w bugbot.json (rustAudit: "off")${suffix}` });
    } else if (!ohmyrust) {
      checks.push({ name: 'rust:ohmyrust-audit', status: 'SKIPPED', detail: `ohmyrust nieznaleziony${suffix}` });
    } else {
      const r = runCmd(ohmyrust, ['audit', '--cwd', rootDir, '--changed', '--json'], { cwd: rootDir, timeoutMs: Math.min(timeoutMs, 10000) });
      const parsed = parseJsonOutput(r.stdout);
      const score = Number.isFinite(parsed?.score) ? `score ${parsed.score}` : 'score ?';
      const findings = Array.isArray(parsed?.findings) ? parsed.findings.filter((f) => f?.severity !== 'warning') : [];
      if (r.status === 0) {
        checks.push({
          name: 'rust:ohmyrust-audit',
          status: 'PASS',
          files: files.length,
          exitCode: 0,
          durationMs: r.durationMs,
          detail: `${score} · ${files.length} plików zmienionych${suffix}`,
        });
      } else if (r.status === 2) {
        const body = findings.length ? formatToolFindings(findings, rootDir) : clip(r.stdout || r.stderr || r.error, secrets);
        checks.push({
          name: 'rust:ohmyrust-audit',
          status: 'FAIL',
          files: files.length,
          exitCode: 2,
          durationMs: r.durationMs,
          detail: clip(`${score} · ${findings.length || '?'} blokujących znalezisk${suffix}\n${body}`, secrets),
        });
      } else {
        checks.push({
          name: 'rust:ohmyrust-audit',
          status: 'FAIL',
          files: files.length,
          exitCode: r.status,
          durationMs: r.durationMs,
          detail: clip(`błąd narzędzia ohmyrust (exit ${r.status ?? 'null'}${r.timedOut ? ', timeout' : ''})${suffix}\n${r.stdout || r.stderr || r.error || ''}`, secrets),
        });
      }
    }

    // R2: cargo fmt --check
    if (repoCfg.rustFmt === 'off') {
      checks.push({ name: 'rust:fmt', status: 'SKIPPED', detail: `wyłączone w bugbot.json (rustFmt: "off")${suffix}` });
    } else if (!cargo) {
      checks.push({ name: 'rust:fmt', status: 'SKIPPED', detail: `cargo nieznaleziony${suffix}` });
    } else {
      const r = runCmd(cargo, ['fmt', '--check'], { cwd: rootDir, timeoutMs: Math.min(timeoutMs, 15000), env: cargoEnv });
      const out = clip(r.stdout || r.stderr || r.error, secrets);
      if (r.status === 0) {
        checks.push({ name: 'rust:fmt', status: 'PASS', exitCode: 0, durationMs: r.durationMs, detail: `cargo fmt --check OK${suffix}` });
      } else if (missingRustComponent(r.stdout) || missingRustComponent(r.stderr)) {
        checks.push({ name: 'rust:fmt', status: 'SKIPPED', exitCode: r.status, durationMs: r.durationMs, detail: `komponent rustfmt niezainstalowany (rustup component add rustfmt)${suffix}` });
      } else {
        checks.push({ name: 'rust:fmt', status: 'FAIL', exitCode: r.status, durationMs: r.durationMs, detail: out });
      }
    }

    // R3: cargo clippy
    if (repoCfg.rustClippy === 'off') {
      checks.push({ name: 'rust:clippy', status: 'SKIPPED', detail: `wyłączone w bugbot.json (rustClippy: "off")${suffix}` });
    } else if (!cargo) {
      checks.push({ name: 'rust:clippy', status: 'SKIPPED', detail: `cargo nieznaleziony${suffix}` });
    } else {
      const customArgs = Array.isArray(repoCfg.rustClippyArgs) ? repoCfg.rustClippyArgs.map(String) : null;
      const args = customArgs && customArgs.length
        ? ['clippy', ...customArgs]
        : ['clippy', '--all-targets', ...(repoCfg.rustClippy === 'warn' ? [] : ['--', '-D', 'warnings'])];
      const r = runCmd(cargo, args, { cwd: rootDir, timeoutMs: Math.max(timeoutMs, 45000), env: cargoEnv });
      const out = clip(r.stdout || r.stderr || r.error, secrets);
      if (r.status === 0) {
        checks.push({ name: 'rust:clippy', status: 'PASS', exitCode: 0, durationMs: r.durationMs, detail: `cargo ${args.join(' ')} OK${suffix}` });
      } else if (missingRustComponent(r.stdout) || missingRustComponent(r.stderr)) {
        checks.push({ name: 'rust:clippy', status: 'SKIPPED', exitCode: r.status, durationMs: r.durationMs, detail: `komponent clippy niezainstalowany (rustup component add clippy)${suffix}` });
      } else {
        checks.push({ name: 'rust:clippy', status: 'FAIL', exitCode: r.status, durationMs: r.durationMs, detail: out });
      }
    }
  }
  return checks;
}

function checkGo(cwd, goFiles, repoCfg, timeoutMs, secrets) {
  if (!goFiles.length) return [];
  const roots = findNearestManifestRoots(cwd, goFiles, 'go.mod');
  if (!roots.length) return [{ name: 'go:manifest', status: 'SKIPPED', detail: 'brak go.mod' }];

  const checks = [];
  const ohmygo = resolveTool('ohmygo');
  const go = resolveTool('go');
  const gofmt = resolveTool('gofmt');
  const golangci = resolveTool('golangci-lint');
  const goEnv = envWithToolDirs([go ? path.dirname(go) : null, gofmt ? path.dirname(gofmt) : null, path.join(os.homedir(), 'go', 'bin'), 'C:\\Program Files\\Go\\bin']);
  const multi = roots.length > 1;

  for (const { rootDir, files } of roots) {
    const suffix = multi ? ` (${rootLabel(cwd, rootDir)})` : '';
    const pkgs = goPackages(rootDir, files);

    // G1: ohmygo audit (zero-compile AST scan, 18 rules).
    if (repoCfg.goAudit === 'off') {
      checks.push({ name: 'go:ohmygo-audit', status: 'SKIPPED', detail: `wyłączone w bugbot.json (goAudit: "off")${suffix}` });
    } else if (!ohmygo) {
      checks.push({ name: 'go:ohmygo-audit', status: 'SKIPPED', detail: `ohmygo nieznaleziony${suffix}` });
    } else {
      const r = runCmd(ohmygo, ['audit', '--cwd', rootDir, '--json'], { cwd: rootDir, timeoutMs: Math.min(timeoutMs, 10000) });
      const parsed = parseJsonOutput(r.stdout);
      const score = Number.isFinite(parsed?.score) ? `score ${parsed.score}` : 'score ?';
      const findings = Array.isArray(parsed?.findings) ? parsed.findings.filter((f) => f?.severity !== 'warning') : [];
      if (r.status === 0) {
        checks.push({
          name: 'go:ohmygo-audit',
          status: 'PASS',
          files: files.length,
          exitCode: 0,
          durationMs: r.durationMs,
          detail: `${score} · ${files.length} plików zmienionych${suffix}`,
        });
      } else if (r.status === 2) {
        const body = findings.length ? formatToolFindings(findings, rootDir) : clip(r.stdout || r.stderr || r.error, secrets);
        checks.push({
          name: 'go:ohmygo-audit',
          status: 'FAIL',
          files: files.length,
          exitCode: 2,
          durationMs: r.durationMs,
          detail: clip(`${score} · ${findings.length || '?'} blokujących znalezisk${suffix}\n${body}`, secrets),
        });
      } else {
        checks.push({
          name: 'go:ohmygo-audit',
          status: 'FAIL',
          files: files.length,
          exitCode: r.status,
          durationMs: r.durationMs,
          detail: clip(`błąd narzędzia ohmygo (exit ${r.status ?? 'null'}${r.timedOut ? ', timeout' : ''})${suffix}\n${r.stdout || r.stderr || r.error || ''}`, secrets),
        });
      }
    }

    const relGoFiles = files.filter((f) => /\.go$/i.test(f));

    // G2: gofmt -l on the changed .go files only.
    if (!gofmt) {
      checks.push({ name: 'go:gofmt', status: 'SKIPPED', detail: `gofmt nieznaleziony${suffix}` });
    } else if (!relGoFiles.length) {
      checks.push({ name: 'go:gofmt', status: 'SKIPPED', detail: `brak zmienionych plików .go${suffix}` });
    } else {
      const r = runCmd(gofmt, ['-l', ...relGoFiles], { cwd: rootDir, timeoutMs: Math.min(timeoutMs, 15000), env: goEnv });
      const dirty = (r.stdout || '').split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
      checks.push({
        name: 'go:gofmt',
        status: r.timedOut ? 'FAIL' : (r.status === 0 && !dirty.length ? 'PASS' : 'FAIL'),
        files: relGoFiles.length,
        exitCode: r.status,
        durationMs: r.durationMs,
        detail: r.status === 0 && !dirty.length
          ? `gofmt OK (${relGoFiles.length} plików)${suffix}`
          : clip(`niesformatowane pliki${suffix}: ${dirty.length ? dirty.join(', ') : (r.stderr || r.error || `exit ${r.status}`)}`, secrets),
      });
    }

    // G3: go vet on the changed packages only (never a blind ./...).
    if (!go) {
      checks.push({ name: 'go:vet', status: 'SKIPPED', detail: `go nieznaleziony${suffix}` });
    } else if (!pkgs.length) {
      checks.push({ name: 'go:vet', status: 'SKIPPED', detail: `brak zmienionych pakietów .go${suffix}` });
    } else {
      const r = runCmd(go, ['vet', ...pkgs], { cwd: rootDir, timeoutMs, env: goEnv });
      checks.push({
        name: 'go:vet',
        status: r.timedOut ? 'FAIL' : (r.status === 0 ? 'PASS' : 'FAIL'),
        files: pkgs.length,
        exitCode: r.status,
        durationMs: r.durationMs,
        detail: r.status === 0 ? `go vet OK (${pkgs.join(', ')})${suffix}` : clip(r.stdout || r.stderr || r.error, secrets),
      });
    }

    // G4: golangci-lint (optional, needs the Go toolchain on PATH).
    if (repoCfg.goLint === 'off') {
      checks.push({ name: 'go:golangci-lint', status: 'SKIPPED', detail: `wyłączone w bugbot.json (goLint: "off")${suffix}` });
    } else if (!golangci) {
      checks.push({ name: 'go:golangci-lint', status: 'SKIPPED', detail: `golangci-lint nieznaleziony${suffix}` });
    } else if (!go) {
      checks.push({ name: 'go:golangci-lint', status: 'SKIPPED', detail: `golangci-lint wymaga toolchainu go${suffix}` });
    } else if (!pkgs.length) {
      checks.push({ name: 'go:golangci-lint', status: 'SKIPPED', detail: `brak zmienionych pakietów .go${suffix}` });
    } else {
      const r = runCmd(golangci, ['run', ...pkgs], { cwd: rootDir, timeoutMs: Math.max(timeoutMs, 45000), env: goEnv });
      checks.push({
        name: 'go:golangci-lint',
        status: r.timedOut ? 'FAIL' : (r.status === 0 ? 'PASS' : 'FAIL'),
        files: pkgs.length,
        exitCode: r.status,
        durationMs: r.durationMs,
        detail: r.status === 0 ? `golangci-lint OK (${pkgs.join(', ')})${suffix}` : clip(r.stdout || r.stderr || r.error, secrets),
      });
    }
  }
  return checks;
}

function checkTargetedTests(cwd, changedFiles, repoCfg, timeoutMs, secrets) {
  // Prefer explicit fast test command in .agents/bugbot.json
  if (repoCfg.fastTestCommand) {
    const cmdStr = String(repoCfg.fastTestCommand);
    const r = runCmd('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', cmdStr], { cwd, timeoutMs });
    return {
      name: 'tests:repo-configured',
      status: r.timedOut ? 'FAIL' : (r.status === 0 ? 'PASS' : 'FAIL'),
      exitCode: r.status,
      durationMs: r.durationMs,
      detail: r.status === 0 ? `PASS (${cmdStr})` : clip(r.stdout || r.stderr || r.error, secrets),
    };
  }
  // Auto-detect directly modified test files + mapped sibling/tests/ test files (never runs whole suite blindly!)
  const nodeTestSet = new Set(changedFiles.filter((f) => /(?:^|\/)test\/.*\.test\.[cm]?[jt]sx?$|\.test\.[cm]?[jt]sx?$/i.test(f)));
  const pyTestSet = new Set(changedFiles.filter((f) => /(?:^|\/)test_[^/]+\.py$|_test\.py$/i.test(f)));
  for (const f of changedFiles) {
    const ext = path.extname(f).toLowerCase();
    const base = path.basename(f, ext);
    const dir = path.dirname(f);
    if (ext === '.py' && !/^test_|_test$/i.test(base)) {
      for (const cand of [`tests/test_${base}.py`, `test/test_${base}.py`, path.join(dir, `test_${base}.py`).replace(/\\/g, '/')]) {
        if (fs.existsSync(path.join(cwd, cand))) pyTestSet.add(cand);
      }
    } else if (/^\.(?:m?js|cjs|tsx?)$/.test(ext) && !/\.test$/i.test(base)) {
      for (const tExt of ['.test.mjs', '.test.js', '.test.ts', '.test.tsx']) {
        for (const cand of [`test/${base}${tExt}`, `tests/${base}${tExt}`, path.join(dir, `${base}${tExt}`).replace(/\\/g, '/')]) {
          if (fs.existsSync(path.join(cwd, cand))) nodeTestSet.add(cand);
        }
      }
    }
  }
  const nodeTests = [...nodeTestSet];
  if (nodeTests.length) {
    const r = runCmd(process.execPath, ['--test', ...nodeTests], { cwd, timeoutMs });
    return {
      name: 'tests:node-targeted',
      status: r.timedOut ? 'FAIL' : (r.status === 0 ? 'PASS' : 'FAIL'),
      files: nodeTests.length,
      exitCode: r.status,
      durationMs: r.durationMs,
      detail: r.status === 0 ? `PASS (${nodeTests.length} plików testowych, targeted)` : clip(r.stdout || r.stderr || r.error, secrets),
    };
  }
  const pyTests = [...pyTestSet];
  if (pyTests.length) {
    const pytest = resolveTool('pytest');
    if (pytest) {
      const r = runCmd(pytest, ['-q', '--maxfail=3', ...pyTests], { cwd, timeoutMs });
      return {
        name: 'tests:pytest-targeted',
        status: r.timedOut ? 'FAIL' : (r.status === 0 ? 'PASS' : 'FAIL'),
        files: pyTests.length,
        exitCode: r.status,
        durationMs: r.durationMs,
        detail: r.status === 0 ? `PASS (${pyTests.length} plików testowych, targeted)` : clip(r.stdout || r.stderr || r.error, secrets),
      };
    }
  }
  // Rust / Go: only when neither Node nor Python targeted tests matched.
  const native = checkNativeTargetedTests(cwd, changedFiles, repoCfg, timeoutMs, secrets);
  if (native.length) return native;

  return {
    name: 'tests:targeted',
    status: 'SKIPPED',
    detail: 'brak zmienionych plików testowych ani .agents/bugbot.json fastTestCommand (nie uruchamiam ślepo pełnej suity)',
  };
}

// Targeted `cargo test` / `go test` runs (only when Node/Python tests found nothing).
// Returns an array because a monorepo can hold several crates/modules.
function checkNativeTargetedTests(cwd, changedFiles, repoCfg, timeoutMs, secrets) {
  const checks = [];

  const rustFiles = changedFiles.filter((f) => /\.rs$/i.test(f) || /(?:^|\/)Cargo\.toml$/i.test(f));
  if (rustFiles.length && repoCfg.rustTests !== 'off') {
    const cargo = resolveTool('cargo');
    const roots = cargo ? findNearestManifestRoots(cwd, rustFiles, 'Cargo.toml') : [];
    const cargoEnv = envWithToolDirs([cargo ? path.dirname(cargo) : null, path.join(os.homedir(), '.cargo', 'bin')]);
    for (const { rootDir, files } of roots) {
      const suffix = roots.length > 1 ? ` (${rootLabel(cwd, rootDir)})` : '';
      const nextestProbe = runCmd(cargo, ['nextest', '--version'], { cwd: rootDir, timeoutMs: Math.min(timeoutMs, 10000), env: cargoEnv });
      let args;
      let label;
      if (nextestProbe.status === 0) {
        args = ['nextest', 'run', '--no-fail-fast'];
        label = 'cargo nextest run --no-fail-fast';
      } else {
        const manifest = (() => {
          try { return fs.readFileSync(path.join(rootDir, 'Cargo.toml'), 'utf8'); } catch { return ''; }
        })();
        const hasLib = fs.existsSync(path.join(rootDir, 'src', 'lib.rs')) || /^\s*\[lib\]/m.test(manifest);
        const testNames = [...new Set(files.filter((f) => /^tests\/[^/]+\.rs$/i.test(f)).map((f) => path.basename(f, '.rs')))];
        const srcChanged = files.some((f) => /^(?:src|benches|examples)\/.*\.rs$/i.test(f)) || files.includes('Cargo.toml') || !testNames.length;
        args = ['test'];
        if (srcChanged) args.push(hasLib ? '--lib' : '--bins');
        for (const t of testNames) args.push('--test', t);
        label = `cargo ${args.join(' ')}`;
      }
      const r = runCmd(cargo, args, { cwd: rootDir, timeoutMs: Math.max(timeoutMs, 45000), env: cargoEnv });
      checks.push({
        name: 'tests:cargo-targeted',
        status: r.timedOut ? 'FAIL' : (r.status === 0 ? 'PASS' : 'FAIL'),
        files: files.length,
        exitCode: r.status,
        durationMs: r.durationMs,
        detail: r.status === 0 ? `PASS (${label}${suffix})` : clip(`${label}${suffix}\n${r.stdout || r.stderr || r.error}`, secrets),
      });
    }
  }

  const goFiles = changedFiles.filter((f) => /\.go$/i.test(f) || /(?:^|\/)go\.mod$/i.test(f));
  if (goFiles.length && repoCfg.goTests !== 'off') {
    const go = resolveTool('go');
    const roots = go ? findNearestManifestRoots(cwd, goFiles, 'go.mod') : [];
    const goEnv = envWithToolDirs([go ? path.dirname(go) : null, path.join(os.homedir(), 'go', 'bin'), 'C:\\Program Files\\Go\\bin']);
    for (const { rootDir, files } of roots) {
      const suffix = roots.length > 1 ? ` (${rootLabel(cwd, rootDir)})` : '';
      const pkgs = goPackages(rootDir, files);
      if (!pkgs.length) {
        checks.push({ name: 'tests:go-targeted', status: 'SKIPPED', detail: `brak zmienionych pakietów .go${suffix}` });
        continue;
      }
      const cgo = runCmd(go, ['env', 'CGO_ENABLED'], { cwd: rootDir, timeoutMs: Math.min(timeoutMs, 10000), env: goEnv });
      const raceArgs = cgo.status === 0 && cgo.stdout.trim() === '1' ? ['-race'] : [];
      const args = ['test', '-shuffle=on', ...raceArgs, ...pkgs];
      const r = runCmd(go, args, { cwd: rootDir, timeoutMs: Math.max(timeoutMs, 45000), env: goEnv });
      checks.push({
        name: 'tests:go-targeted',
        status: r.timedOut ? 'FAIL' : (r.status === 0 ? 'PASS' : 'FAIL'),
        files: pkgs.length,
        exitCode: r.status,
        durationMs: r.durationMs,
        detail: r.status === 0 ? `PASS (go ${args.join(' ')}${suffix})` : clip(`go ${args.join(' ')}${suffix}\n${r.stdout || r.stderr || r.error}`, secrets),
      });
    }
  }
  return checks;
}

export function runQualityGate({
  cwd,
  baseRef = null,
  paths = null,
  mode = 'fast',
  timeoutMs = DEFAULT_TIMEOUT_MS,
  secretValues = [],
} = {}) {
  const started = Date.now();
  const absCwd = path.resolve(cwd || process.cwd());
  if (!fs.existsSync(absCwd)) {
    return { ok: false, secretBlocked: false, summary: `Katalog nie istnieje: ${absCwd}`, checks: [], changedFiles: [], durationMs: 0 };
  }

  const { path: cfgPath, config: repoCfg } = loadRepoGateConfig(absCwd);
  const changedFiles = getChangedFiles(absCwd, { baseRef, paths });
  const checks = [];

  // Step 1: Secret Gate ALWAYS runs first
  const secretResult = runSecretGate(absCwd, { baseRef, timeoutMs: Math.min(timeoutMs, 15000), secretValues });
  checks.push(secretResult);
  const secretBlocked = secretResult.status === 'FAIL';

  // Step 2: Language-specific linters & typecheckers (zero duplicates)
  const pyFiles = changedFiles.filter((f) => f.endsWith('.py'));
  const jsFiles = changedFiles.filter((f) => /\.(?:m?js|cjs|jsx|ts|tsx)$/i.test(f));
  const psFiles = changedFiles.filter((f) => /\.ps1$/i.test(f));
  const shFiles = changedFiles.filter((f) => /\.(?:sh|bash)$/i.test(f));

  checks.push(...checkPython(absCwd, pyFiles, repoCfg, timeoutMs, secretValues));
  checks.push(...checkJsTs(absCwd, jsFiles, timeoutMs, secretValues));
  checks.push(...checkPowerShell(absCwd, psFiles, repoCfg, timeoutMs, secretValues));
  checks.push(...checkShell(absCwd, shFiles, timeoutMs, secretValues));

  // Rust / Go: zero overhead unless changed files include .rs/Cargo.toml or .go/go.mod.
  const rustFiles = changedFiles.filter((f) => /\.rs$/i.test(f) || /(?:^|\/)Cargo\.toml$/i.test(f));
  if (rustFiles.length) checks.push(...checkRust(absCwd, rustFiles, repoCfg, timeoutMs, secretValues));
  const goFiles = changedFiles.filter((f) => /\.go$/i.test(f) || /(?:^|\/)go\.mod$/i.test(f));
  if (goFiles.length) checks.push(...checkGo(absCwd, goFiles, repoCfg, timeoutMs, secretValues));

  // Step 3: Targeted tests (or full check if mode === 'full' and configured)
  if (mode !== 'lint_only') {
    const targeted = checkTargetedTests(absCwd, changedFiles, repoCfg, timeoutMs, secretValues);
    if (Array.isArray(targeted)) checks.push(...targeted);
    else checks.push(targeted);
  }

  const failed = checks.filter((c) => c.status === 'FAIL');
  const passed = checks.filter((c) => c.status === 'PASS');
  const skipped = checks.filter((c) => c.status === 'SKIPPED');
  const ok = failed.length === 0;

  const lines = [
    `### Warstwa 1 — Deterministyczna Bramka Jakości (${ok ? 'PASS' : 'FAIL'})`,
    `- Katalog: ${absCwd}${cfgPath ? ` (config: ${path.basename(cfgPath)})` : ''}`,
    `- Zmienione pliki: ${changedFiles.length}${changedFiles.length ? ` (${changedFiles.slice(0, 12).join(', ')}${changedFiles.length > 12 ? '…' : ''})` : ''}`,
    `- Podsumowanie: ${passed.length} PASS · ${failed.length} FAIL · ${skipped.length} SKIPPED (${Date.now() - started} ms)`,
    '',
  ];
  for (const c of checks) {
    const tag = c.status === 'PASS' ? '✅ PASS' : (c.status === 'FAIL' ? '❌ FAIL' : '⏭️ SKIPPED');
    lines.push(`- **${c.name}** [${tag}]: ${c.detail}`);
  }

  return {
    ok,
    secretBlocked,
    changedFiles,
    checks,
    failedChecks: failed,
    durationMs: Date.now() - started,
    summary: lines.join('\n'),
  };
}

// O-2: Async parallel wrapper for runQualityGate so the MCP event loop never blocks
// during slow checks (pyright, clippy, golangci-lint). Secret Gate runs first.
export async function runQualityGateAsync({
  cwd,
  baseRef = null,
  paths = null,
  mode = 'fast',
  timeoutMs = DEFAULT_TIMEOUT_MS,
  secretValues = [],
} = {}) {
  const started = Date.now();
  const absCwd = path.resolve(cwd || process.cwd());
  if (!fs.existsSync(absCwd)) {
    return { ok: false, secretBlocked: false, summary: `Katalog nie istnieje: ${absCwd}`, checks: [], changedFiles: [], durationMs: 0 };
  }
  const { path: cfgPath, config: repoCfg } = loadRepoGateConfig(absCwd);
  const changedFiles = getChangedFiles(absCwd, { baseRef, paths });
  const checks = [];

  const secretResult = runSecretGate(absCwd, { baseRef, timeoutMs: Math.min(timeoutMs, 15000), secretValues });
  checks.push(secretResult);
  const secretBlocked = secretResult.status === 'FAIL';

  // Run independent JS syntax checks asynchronously + yield event loop between language checks.
  const yieldTick = () => new Promise((r) => setImmediate(r));
  const pyFiles = changedFiles.filter((f) => f.endsWith('.py'));
  const jsFiles = changedFiles.filter((f) => /\.(?:m?js|cjs|jsx|ts|tsx)$/i.test(f));
  const psFiles = changedFiles.filter((f) => /\.ps1$/i.test(f));
  const shFiles = changedFiles.filter((f) => /\.(?:sh|bash)$/i.test(f));
  const rustFiles = changedFiles.filter((f) => /\.rs$/i.test(f) || /(?:^|\/)Cargo\.toml$/i.test(f));
  const goFiles = changedFiles.filter((f) => /\.go$/i.test(f) || /(?:^|\/)go\.mod$/i.test(f));

  const plainJs = jsFiles.filter((f) => /\.(?:m?js|cjs)$/i.test(f));
  const tasks = [];
  if (plainJs.length) {
    tasks.push((async () => {
      const t0 = Date.now();
      const failed = [];
      await Promise.all(plainJs.map(async (f) => {
        try {
          await execFileAsync(process.execPath, ['--check', f], { cwd: absCwd, timeout: 8000, windowsHide: true });
        } catch (e) {
          failed.push(`${f}: ${clip(e?.stderr || e?.stdout || e?.message, secretValues)}`);
        }
      }));
      return [{
        name: 'js:node-check',
        status: failed.length ? 'FAIL' : 'PASS',
        files: plainJs.length,
        durationMs: Date.now() - t0,
        detail: failed.length ? failed.join('\n') : `składnia OK (${plainJs.length} plików)`,
      }];
    })());
  }
  const nonPlainJs = jsFiles.filter((f) => !/\.(?:m?js|cjs)$/i.test(f));
  if (nonPlainJs.length) {
    tasks.push((async () => { await yieldTick(); return checkJsTs(absCwd, jsFiles, timeoutMs, secretValues); })());
  } else if (jsFiles.length) {
    const localEslint = path.join(absCwd, 'node_modules', '.bin', process.platform === 'win32' ? 'eslint.cmd' : 'eslint');
    const biome = fs.existsSync(localEslint) ? null : resolveTool('biome');
    if (fs.existsSync(localEslint) || biome) {
      tasks.push((async () => {
        await yieldTick();
        const bin = fs.existsSync(localEslint) ? localEslint : biome;
        const args = fs.existsSync(localEslint) ? ['--no-warn-ignored', ...jsFiles] : ['lint', '--diagnostic-level=error', ...jsFiles];
        const r = runCmd(bin, args, { cwd: absCwd, timeoutMs });
        return [{
          name: fs.existsSync(localEslint) ? 'js:eslint(local)' : 'js:biome',
          status: r.timedOut ? 'FAIL' : (r.status === 0 ? 'PASS' : 'FAIL'),
          files: jsFiles.length,
          exitCode: r.status,
          durationMs: r.durationMs,
          detail: r.status === 0 ? `0 błędów (${jsFiles.length} plików)` : clip(r.stdout || r.stderr || r.error, secretValues),
        }];
      })());
    }
  }
  if (pyFiles.length) tasks.push((async () => { await yieldTick(); return checkPython(absCwd, pyFiles, repoCfg, timeoutMs, secretValues); })());
  if (psFiles.length) tasks.push((async () => { await yieldTick(); return checkPowerShell(absCwd, psFiles, repoCfg, timeoutMs, secretValues); })());
  if (shFiles.length) tasks.push((async () => { await yieldTick(); return checkShell(absCwd, shFiles, timeoutMs, secretValues); })());
  if (rustFiles.length) tasks.push((async () => { await yieldTick(); return checkRust(absCwd, rustFiles, repoCfg, timeoutMs, secretValues); })());
  if (goFiles.length) tasks.push((async () => { await yieldTick(); return checkGo(absCwd, goFiles, repoCfg, timeoutMs, secretValues); })());

  const langResults = await Promise.all(tasks);
  for (const arr of langResults) checks.push(...arr);

  if (mode !== 'lint_only') {
    await yieldTick();
    const targeted = checkTargetedTests(absCwd, changedFiles, repoCfg, timeoutMs, secretValues);
    if (Array.isArray(targeted)) checks.push(...targeted);
    else checks.push(targeted);
  }

  const failed = checks.filter((c) => c.status === 'FAIL');
  const passed = checks.filter((c) => c.status === 'PASS');
  const skipped = checks.filter((c) => c.status === 'SKIPPED');
  const ok = failed.length === 0;

  const lines = [
    `### Warstwa 1 — Deterministyczna Bramka Jakości (${ok ? 'PASS' : 'FAIL'})`,
    `- Katalog: ${absCwd}${cfgPath ? ` (config: ${path.basename(cfgPath)})` : ''}`,
    `- Zmienione pliki: ${changedFiles.length}${changedFiles.length ? ` (${changedFiles.slice(0, 12).join(', ')}${changedFiles.length > 12 ? '…' : ''})` : ''}`,
    `- Podsumowanie: ${passed.length} PASS · ${failed.length} FAIL · ${skipped.length} SKIPPED (${Date.now() - started} ms)`,
    '',
  ];
  for (const c of checks) {
    const tag = c.status === 'PASS' ? '✅ PASS' : (c.status === 'FAIL' ? '❌ FAIL' : '⏭️ SKIPPED');
    lines.push(`- **${c.name}** [${tag}]: ${c.detail}`);
  }

  return {
    ok,
    secretBlocked,
    changedFiles,
    checks,
    failedChecks: failed,
    durationMs: Date.now() - started,
    summary: lines.join('\n'),
  };
}
