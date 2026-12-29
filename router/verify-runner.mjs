// Safe allowlisted verification command validator and runner (SOTA-5).
// Pure Node ESM, zero external dependencies.
import { execFile, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

const SHELL_META_RE = /[;&|><`$()\r\n]/;
const SIMPLE_ALLOWED_BINS = new Set([
  'pytest',
  'ruff',
  'pyright',
  'mypy',
  'ohmyrust',
  'ohmygo',
  'golangci-lint',
  'biome',
  'eslint',
  'tsc',
]);

function tokenizeArgv(command) {
  const tokens = [];
  let current = '';
  let quote = null;
  let inToken = false;

  for (let i = 0; i < command.length; i++) {
    const ch = command[i];
    if (quote) {
      if (ch === quote) {
        quote = null;
      } else {
        current += ch;
      }
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      inToken = true;
      continue;
    }
    if (ch === ' ' || ch === '\t') {
      if (inToken) {
        tokens.push(current);
        current = '';
        inToken = false;
      }
      continue;
    }
    current += ch;
    inToken = true;
  }

  if (quote) return { ok: false, reason: 'unterminated_quote' };
  if (inToken) tokens.push(current);
  return { ok: true, tokens };
}

function normalizeBinName(bin) {
  return path.basename(String(bin || ''))
    .toLowerCase()
    .replace(/\.(?:exe|cmd|bat|com)$/i, '');
}

export function validateVerifyCommand(command, { decideCommandFn = null } = {}) {
  const raw = String(command ?? '').trim();
  if (!raw) {
    return { allowed: false, reason: 'empty_command' };
  }

  if (SHELL_META_RE.test(raw)) {
    return { allowed: false, reason: 'shell_metacharacter_blocked' };
  }

  if (typeof decideCommandFn === 'function') {
    const decision = decideCommandFn(raw);
    const verdict = typeof decision === 'string' ? decision : decision?.decision;
    if (verdict !== 'allow') {
      return { allowed: false, reason: `policy_rejected:${verdict || 'deny'}` };
    }
  }

  const parsed = tokenizeArgv(raw);
  if (!parsed.ok) {
    return { allowed: false, reason: parsed.reason };
  }
  if (!parsed.tokens.length) {
    return { allowed: false, reason: 'empty_command' };
  }

  const [bin, ...args] = parsed.tokens;
  const name = normalizeBinName(bin);

  if (SIMPLE_ALLOWED_BINS.has(name)) {
    return { allowed: true, bin, args };
  }

  if (name === 'node') {
    const first = args[0] || '';
    if (first === '--test' || first === '--check' || /^(?:\.\/)?tests?\/.*\.(?:m?js|cjs)$/i.test(first)) {
      return { allowed: true, bin, args };
    }
    return { allowed: false, reason: 'node_subcommand_not_allowed' };
  }

  if (name === 'npm' || name === 'pnpm') {
    const first = args[0] || '';
    const second = args[1] || '';
    if (first === 'test' || (first === 'run' && /^(?:test|lint|check|typecheck)/i.test(second))) {
      return { allowed: true, bin, args };
    }
    return { allowed: false, reason: `${name}_subcommand_not_allowed` };
  }

  if (name === 'python' || name === 'py') {
    if (args[0] === '-m' && /^(?:pytest|unittest|ruff|pyright|mypy)$/i.test(args[1] || '')) {
      return { allowed: true, bin, args };
    }
    return { allowed: false, reason: 'python_module_not_allowed' };
  }

  if (name === 'cargo') {
    if (/^(?:test|nextest|check|clippy)$/i.test(args[0] || '')) {
      return { allowed: true, bin, args };
    }
    return { allowed: false, reason: 'cargo_subcommand_not_allowed' };
  }

  if (name === 'go') {
    if (/^(?:test|vet)$/i.test(args[0] || '')) {
      return { allowed: true, bin, args };
    }
    return { allowed: false, reason: 'go_subcommand_not_allowed' };
  }

  if (name === 'dotnet') {
    if (/^(?:test|build)$/i.test(args[0] || '')) {
      return { allowed: true, bin, args };
    }
    return { allowed: false, reason: 'dotnet_subcommand_not_allowed' };
  }

  return { allowed: false, reason: `binary_not_allowlisted:${name}` };
}

function resolveBinPath(name) {
  if (fs.existsSync(name)) return name;
  const isWin = process.platform === 'win32';
  const probe = spawnSync(isWin ? 'where.exe' : 'which', [name], {
    windowsHide: true,
    encoding: 'utf8',
    timeout: 3000,
  });
  if (probe.status === 0 && probe.stdout) {
    const lines = probe.stdout.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
    const usable = isWin ? lines.filter((p) => /\.(exe|cmd|bat|com)$/i.test(p)) : lines;
    const first = (usable.length ? usable : lines).find((p) => fs.existsSync(p));
    if (first) return first;
  }
  return name;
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

export function runVerifyCommand(
  command,
  { cwd = process.cwd(), timeoutMs = 60000, decideCommandFn = null } = {},
) {
  const validation = validateVerifyCommand(command, { decideCommandFn });
  if (!validation.allowed) {
    return Promise.resolve({
      ok: false,
      allowed: false,
      skipped: true,
      stdout: '',
      stderr: '',
      durationMs: 0,
      reason: validation.reason,
    });
  }

  let actualBin = validation.bin;
  let actualArgs = validation.args;

  if (process.platform === 'win32') {
    const resolved = resolveBinPath(actualBin);
    if (/\.(cmd|bat)$/i.test(resolved)) {
      const nodeScript = resolveNpmCmdScript(resolved);
      if (nodeScript) {
        actualBin = process.execPath;
        actualArgs = [nodeScript, ...actualArgs];
      } else {
        return Promise.resolve({
          ok: false,
          allowed: false,
          skipped: true,
          stdout: '',
          stderr: '',
          durationMs: 0,
          reason: 'cmd_shim_without_node_script',
        });
      }
    } else if (resolved) {
      actualBin = resolved;
    }
  }

  const started = Date.now();
  return new Promise((resolve) => {
    execFile(
      actualBin,
      actualArgs,
      {
        shell: false,
        cwd,
        windowsHide: true,
        timeout: timeoutMs,
        encoding: 'utf8',
        maxBuffer: 4 * 1024 * 1024,
      },
      (error, stdout, stderr) => {
        const durationMs = Date.now() - started;
        if (error) {
          const exitCode = typeof error.code === 'number' ? error.code : 1;
          resolve({
            ok: false,
            allowed: true,
            exitCode,
            stdout: String(stdout || ''),
            stderr: String(stderr || ''),
            durationMs,
            reason: error.killed ? 'timeout' : (error.code || error.message),
          });
          return;
        }
        resolve({
          ok: true,
          allowed: true,
          exitCode: 0,
          stdout: String(stdout || ''),
          stderr: String(stderr || ''),
          durationMs,
        });
      },
    );
  });
}
