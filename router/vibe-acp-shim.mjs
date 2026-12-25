// Thin ACP stdio passthrough shim for Mistral Vibe (vibe-acp.exe).
// Keeps smart-hybrid-router hot-reloadable without modifying server.mjs/acp-client.mjs.
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const bin = process.env.VIBE_ACP_BIN || path.join(os.homedir(), '.local', 'bin', 'vibe-acp.exe');

if (!fs.existsSync(bin)) {
  process.stderr.write(`[vibe-acp-shim] Binary not found: ${bin}\n`);
  process.exit(127);
}

const child = spawn(bin, process.argv.slice(2), {
  stdio: 'inherit',
  windowsHide: true,
  env: process.env,
});

const forward = (sig) => {
  try { child.kill(sig); } catch { /* ignore */ }
};
process.on('SIGINT', () => forward('SIGINT'));
process.on('SIGTERM', () => forward('SIGTERM'));

child.on('error', (err) => {
  process.stderr.write(`[vibe-acp-shim] Spawn failed: ${err.message}\n`);
  process.exit(1);
});

child.on('exit', (code, signal) => {
  if (signal) process.exit(1);
  process.exit(code ?? 0);
});
