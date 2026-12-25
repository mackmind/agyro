/**
 * safety-rules.mjs — deterministic safety policy for agent tool calls.
 *
 * Zero dependencies, pure Node ESM. Every exported function is a pure predicate
 * over its input: no I/O, no side effects. Environment inputs
 * (SAFETY_READONLY_DIRS) are read directly from process.env by the predicates.
 *
 * Decisions are one of:
 *   { decision: 'allow' }      — safe, proceed silently
 *   { decision: 'deny', reason } — blocked outright, do not retry
 *   { decision: 'force_ask', reason } — needs explicit human approval
 *
 * This module is the extracted ruleset of the harness-guardrails hook; the hook
 * wrapper (stdin/stdout plumbing) intentionally lives outside of it.
 */
import os from 'node:os';

export const ALLOW = Object.freeze({ decision: 'allow' });

const SAFE_TARGETS = new Set(['node_modules', 'dist', 'build', '.cache', 'tmp', 'temp', '_archive']);
const SECRET_ALLOW = new Set(['.env.example', '.env.sample', '.env.template', '.env.dist']);
const TOS_MARKERS = ['mcp_oauth_tokens.json', 'antigravity_csrf_token', 'appdata/local/programs/antigravity', 'app.asar'];
const FILE_TOOLS = new Set([
  'write_file',
  'edit_file',
  'delete_file',
  'replace_file_content',
  'multi_replace_file_content',
  'create_file',
  'write_to_file',
  'patch_file',
]);
const CMD_TOOLS = new Set([
  'run_command',
  'run_shell_command',
  'execute_command',
  'shell_command',
  'bash',
  'powershell',
  'terminal',
]);
const REMOVE_CMDLETS = new Set(['remove-item', 'rm', 'del', 'erase', 'rmdir', 'rd']);
const WRITE_VERBS = /(?:^|[\s;&|"'`])(?:set-content|out-file|add-content|remove-item|move-item|copy-item|new-item|mkdir|ni|sc|touch|truncate|del|erase|rmdir|rd|rm|mv|cp|tee)(?=[\s;&|"'`]|$)|(?:^|[\s;&|])>>?(?=[\s;&|]|$)|(?:^|[\s;&|])sed\s+-i(?=\s|$)/;
const ACP_FILE_KINDS = new Set(['edit', 'delete', 'write', 'other']);
const ACP_CMD_KINDS = new Set(['execute', 'other']);

function deny(reason) { return { decision: 'deny', reason }; }
function ask(reason) { return { decision: 'force_ask', reason }; }

function homeDir() {
  try {
    return String(os.homedir() || '').replace(/\\/g, '/').replace(/\/+$/, '').toLowerCase();
  } catch {
    return '';
  }
}

/**
 * Canonical form used by every path-based rule: quotes stripped, Windows
 * prefix and separators normalised, home aliases expanded to the real profile
 * path, duplicate slashes collapsed, lowercased.
 */
export function normalizePath(value) {
  const home = homeDir();
  let s = String(value == null ? '' : value).trim().replace(/^["']|["']$/g, '');
  s = s.replace(/^\\\\\?\\/, '');
  s = s.replace(/\\/g, '/');
  if (home) {
    s = s.replace(/%userprofile%/gi, home);
    s = s.replace(/\$env:userprofile/gi, home);
    s = s.replace(/\$\{home\}/gi, home);
    s = s.replace(/\$home/gi, home);
    s = s.replace(/^~(?=[/]|$)/, home);
  }
  s = s.replace(/\/{2,}/g, '/');
  return s.toLowerCase();
}

function readonlyDirs() {
  return String(process.env.SAFETY_READONLY_DIRS || '')
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean)
    .map((s) => normalizePath(s).replace(/\/+$/, ''))
    .filter(Boolean);
}

function isProtectedPath(p) {
  for (const dir of readonlyDirs()) {
    let from = 0;
    for (;;) {
      const i = p.indexOf(dir, from);
      if (i === -1) break;
      const before = i === 0 ? '' : p[i - 1];
      const after = p.charAt(i + dir.length);
      const beforeOk = before === '' || /[\s"'`=;,&|<>()]/.test(before);
      const afterOk = after === '' || /[\/\s"'`;,&|<>)]/.test(after);
      if (beforeOk && afterOk) return true;
      from = i + 1;
    }
  }
  return false;
}

function basename(p) {
  const i = p.lastIndexOf('/');
  return i === -1 ? p : p.slice(i + 1);
}

function isTosPath(p) {
  return TOS_MARKERS.some((m) => p.includes(m));
}

function isSecretPath(p) {
  const base = basename(p);
  if (base === '.env' || (/^\.env\./.test(base) && !SECRET_ALLOW.has(base))) return true;
  if (p.includes('/.ssh/') || p.includes('/.aws/') || p.endsWith('/.git-credentials') || p === '.git-credentials') return true;
  return /(\.pem|\.key|id_rsa|id_ed25519)$/.test(base);
}

function tokenize(cmd) {
  return cmd
    .split(/[\s;&|]+/)
    .filter(Boolean)
    .map((t) => t.replace(/^["'`]|["'`]$/g, '').toLowerCase());
}

function isFlag(t) {
  return /^-/.test(t) || /^\/[a-z]{1,2}$/i.test(t);
}

function removeAnalysis(cmd) {
  const tokens = tokenize(cmd);
  const isRemove = tokens.some((t) => REMOVE_CMDLETS.has(t));
  const flags = tokens.filter(isFlag);
  const targets = tokens.filter((t) => !isFlag(t) && !REMOVE_CMDLETS.has(t));
  const flagsText = flags.join(' ');
  const recurse = /(?:^|[\s-])-[^-]*r/.test(flagsText) && !/^--$/.test(flagsText) || /(?:^|\s)\/s(?=\s|$)/.test(flagsText);
  const force = /(?:^|[\s-])-[^-]*f/.test(flagsText) || /(?:^|\s)\/[fq](?=\s|$)/.test(flagsText);
  const targetsSafe = targets.length > 0 && targets.every((t) => SAFE_TARGETS.has(basename(normalizePath(t))));
  return { isRemove, flags, targets, recurse, force, targetsSafe };
}

function isDangerRoot(target) {
  const t = normalizePath(target);
  const home = homeDir();
  if (['/', '/*', '~', '~/*', '$home', '${home}', '%userprofile%'].includes(t)) return true;
  if (/^[a-z]:(?:\/(?:\*)?)?$/.test(t)) return true;
  if (home && (t === home || t === home + '/' || t === home + '/*')) return true;
  return false;
}

function isCatastrophic(c) {
  if (/\bformat-volume\b|\bdiskpart\b/.test(c)) return true;
  const a = removeAnalysis(c);
  if (!a.isRemove) return false;
  if (!a.recurse) return false;
  return a.targets.some(isDangerRoot);
}

function isGitDangerous(c, raw) {
  if (/(?:^|[\s;&|])git\s+push\b[^\n]{0,200}?(?:\s--force(?=\s|$)|\s-f(?=\s|$))/.test(c)) return true;
  if (/(?:^|[\s;&|])git\s+reset\b[^\n]*\s--hard(?=\s|$)/.test(c)) return true;
  if (/(?:^|[\s;&|])git\s+branch\b[^\n]*\s-D(?=\s|$)/.test(raw)) return true;
  const clean = c.match(/(?:^|[\s;&|])git\s+clean\b([^\n;&|]*)/);
  if (clean) {
    const flagsText = (clean[1].match(/(?:^|\s)-[a-z]+/g) || []).join(' ');
    if (/(?:^|[-\s])f/.test(flagsText) && /(?:^|[-\s])d/.test(flagsText)) return true;
  }
  return false;
}

function isSqlDangerous(c) {
  return /(?:^|[\s;&|])drop\s+(?:table|database)\b/.test(c);
}

/**
 * Classify a shell command string.
 *
 * deny      — catastrophic disk/format operations, Antigravity runtime or OAuth
 *             tampering, and any modification of a protected read-only directory
 *             listed in SAFETY_READONLY_DIRS.
 * force_ask — destructive git, destructive SQL, recursive forced deletes that
 *             are not confined to a known build/temp folder.
 */
export function decideCommand(rawCommand) {
  if (!rawCommand) return ALLOW;
  const raw = String(rawCommand);
  const c = normalizePath(raw);

  if (isCatastrophic(c)) return deny('Refusing catastrophic filesystem destruction.');

  if (isTosPath(c)) return deny('Refusing command that tampers with Antigravity runtime or OAuth tokens.');

  if (isProtectedPath(c)) {
    const a = removeAnalysis(c);
    if (a.isRemove || WRITE_VERBS.test(c)) {
      return deny('Protected read-only directory: command would modify or delete inside a read-only path.');
    }
  }

  if (isGitDangerous(c, raw)) return ask('Destructive git command requires explicit approval.');
  if (isSqlDangerous(c)) return ask('Destructive SQL (DROP) requires explicit approval.');

  const a = removeAnalysis(c);
  if (a.isRemove && a.recurse && a.force && !a.targetsSafe) {
    return ask('Recursive forced delete requires explicit approval outside known build/temp folders.');
  }

  return ALLOW;
}

/**
 * Classify a file-oriented tool call by its target path(s). Accepts any of the
 * common argument spellings, holding a single path or an array of paths.
 */
export function decideFileTool(args) {
  const raw = args.Path ?? args.path ?? args.TargetFile ?? args.file_path ?? args.FilePath;
  if (raw == null) return ALLOW;
  const paths = (Array.isArray(raw) ? raw : [raw]).map(normalizePath).filter(Boolean);
  if (paths.length === 0) return ALLOW;

  for (const p of paths) {
    if (isProtectedPath(p)) return deny('Protected read-only directory: writes, edits and deletes inside read-only paths are blocked.');
    if (isTosPath(p)) return deny('Refusing to modify Antigravity runtime, OAuth tokens or app.asar.');
  }
  for (const p of paths) {
    if (isSecretPath(p)) return ask('Writing to a secrets file requires explicit approval.');
  }
  return ALLOW;
}

/**
 * Classify a hook payload: `{ toolCall | tool_call: { name, args | input } }`.
 * Unknown tools are allowed; only the known command/file tools are policed.
 */
export function decide(input) {
  const toolCall = input && typeof input === 'object' ? (input.toolCall || input.tool_call || {}) : {};
  const name = String(toolCall.name || '').toLowerCase();
  let args = toolCall.args ?? toolCall.input ?? {};
  if (typeof args === 'string') {
    try { args = JSON.parse(args); } catch { args = {}; }
  }
  if (!args || typeof args !== 'object') args = {};

  if (CMD_TOOLS.has(name)) return decideCommand(args.CommandLine ?? args.command ?? args.cmd);
  if (FILE_TOOLS.has(name)) return decideFileTool(args);
  return ALLOW;
}

/**
 * Classify an ACP `session/request_permission` payload:
 * `{ toolCall: { kind, title, rawInput, locations } }`.
 * Deny always wins over force_ask when both a path and a command are present.
 */
export function decideAcpPermission(params) {
  const tc = (params && typeof params === 'object' ? (params.toolCall || params.tool_call) : null) || {};
  const kind = String(tc.kind || '').toLowerCase();
  const rawInput = (tc.rawInput && typeof tc.rawInput === 'object') ? tc.rawInput : {};

  const decisions = [];

  if (ACP_FILE_KINDS.has(kind)) {
    const paths = [];
    if (Array.isArray(tc.locations)) {
      for (const loc of tc.locations) {
        if (loc && loc.path) paths.push(String(loc.path));
      }
    }
    for (const cand of [rawInput.file_path, rawInput.path, rawInput.filePath]) {
      if (cand != null && cand !== '') paths.push(cand);
    }
    if (paths.length) decisions.push(decideFileTool({ Path: paths }));
  }

  if (ACP_CMD_KINDS.has(kind)) {
    const commandText = [rawInput.command, rawInput.CommandLine, rawInput.cmd, tc.title]
      .filter((v) => typeof v === 'string' && v.trim())
      .join(' ');
    if (commandText) decisions.push(decideCommand(commandText));
  }

  const denied = decisions.find((d) => d.decision === 'deny');
  if (denied) return denied;
  const forced = decisions.find((d) => d.decision === 'force_ask');
  return forced || ALLOW;
}

/**
 * Boundaries injected into delegated subagents so they know the rules before
 * acting, instead of stalling on a mid-task permission prompt.
 */
export const SAFETY_BOUNDARIES_PROMPT = [
  'SAFETY BOUNDARIES / GRANICE BEZPIECZEŃSTWA:',
  'Allowed freely / dozwolone bez pytania: all normal reads, edits, builds and tests inside cwd; cleaning node_modules, dist, build, tmp, .cache; normal project work.',
  'Never / nigdy: write or delete in protected read-only directories (SAFETY_READONLY_DIRS); touch Antigravity runtime or OAuth files (mcp_oauth_tokens.json, antigravity_csrf_token, app.asar).',
  'Pause, then report instead of guessing / wstrzymaj i zgłoś zamiast zgadywać: git push --force, git reset --hard, git branch -D, git clean -fd, DROP TABLE/DATABASE, recursive rm -rf outside build/tmp.',
  'Secrets / sekrety: never edit .env, .ssh, .pem, .key — write .env.example or report to parent so the session never stalls.',
].join('\n');
