// Thin ACP stdio passthrough shim for OpenCode CLI (opencode-cli.exe acp).
// Keeps smart-hybrid-router hot-reloadable and strictly one-way (sanitized env inherited).
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const bin = process.env.OPENCODE_ACP_BIN
  || path.join(os.homedir(), 'AppData', 'Local', 'Programs', 'ai.opencode.desktop', 'resources', 'opencode-cli.exe');

if (!fs.existsSync(bin)) {
  process.stderr.write(`[opencode-acp-shim] Binary not found: ${bin}\n`);
  process.exit(127);
}

const extraArgs = process.argv.slice(2);
const args = extraArgs.length ? extraArgs : ['acp'];

const child = spawn(bin, args, {
  stdio: ['pipe', 'inherit', 'inherit'],
  windowsHide: true,
  env: process.env,
});

child.stdin?.on('error', () => { /* ignore EPIPE on shutdown */ });
process.stdin.pipe(child.stdin);

let exiting = false;
const forward = (sig) => {
  if (exiting) return;
  exiting = true;
  if (child.exitCode !== null || child.signalCode !== null) return;
  if (process.platform === 'win32' && child.pid) {
    try {
      const tk = spawn('taskkill', ['/PID', String(child.pid), '/T', '/F'], {
        windowsHide: true, stdio: 'ignore', detached: true,
      });
      tk.unref?.();
    } catch { /* ignore */ }
  }
  try { child.kill(sig); } catch { /* ignore */ }
};
process.stdin.on('end', () => forward('SIGTERM'));
process.stdin.on('close', () => forward('SIGTERM'));
process.on('SIGINT', () => forward('SIGINT'));
process.on('SIGTERM', () => forward('SIGTERM'));

child.on('error', (err) => {
  process.stderr.write(`[opencode-acp-shim] Spawn failed: ${err.message}\n`);
  process.exit(1);
});

child.on('exit', (code, signal) => {
  if (signal) process.exit(1);
  process.exit(code ?? 0);
});
