import { build } from 'esbuild';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const out = path.resolve(here, '..', 'app.html');

const result = await build({
  entryPoints: [path.join(here, 'src', 'main.js')],
  bundle: true, format: 'esm', minify: true, write: false, target: 'es2022', logLevel: 'warning',
});
const js = result.outputFiles[0].text.replace(/<\/script/gi, '<\\/script');
const css = fs.readFileSync(path.join(here, 'src', 'style.css'), 'utf8');
const html = `<!doctype html>
<html lang="pl"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Smart Hybrid Router</title><style>${css}</style></head>
<body><div id="root"><p style="padding:16px;font-family:system-ui">Ładowanie…</p></div>
<script type="module">${js}</script></body></html>`;
fs.writeFileSync(out, html, 'utf8');
const bytes = Buffer.byteLength(html);
if (bytes > 10 * 1024 * 1024) throw new Error('app.html exceeds 10 MiB');
console.log(`built ${out} (${bytes} bytes)`);
