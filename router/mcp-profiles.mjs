import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

export const MCP_PROFILES = ['auto', 'none', 'core', 'lsp', 'rich', 'research', 'creative', 'rust', 'go', 'fast'];
export const DEFAULT_MCP_CANONICAL_PATH = process.env.AGYRO_MCP_CANONICAL || process.env.SMART_ROUTER_MCP_CANONICAL || path.join(os.homedir(), '.agents', 'mcp.canonical.json');
export const ROUTER_MCP_NAME = 'agyro';
export const ROUTER_MCP_NAMES = new Set(['agyro', 'agyro_router', 'agyro_agyro', 'smart-hybrid-router']);

const CREATIVE_EXT_RE = /\.(png|jpe?g|webp|gif|bmp|tiff?|avif|ico|svg|psd|ai|eps|fig|sketch|xcf|mp4|mov|mkv|webm|avi|wav|mp3|flac|ogg|aac|m4a|lottie|pdf|pptx?|docx?|xlsx?|eml|msg|stl|glb|gltf|step|stp|3mf|obj|blend|fbx|dae|exr|hdr|sbsar)$/i;
const CODE_FILE_EXT_RE = /\.(?:gd|py|rs|go|ts|tsx|js|jsx|mjs|cjs|cs|cpp|cc|cxx|h|hpp|java|kt|swift|rb|php|sh|ps1|sql|json|yaml|yml|toml|md|txt)$/i;

const CREATIVE_EXPLICIT_RE = new RegExp(
  [
    // Explicit ArtCraft / Forma app & suite names
    '(?<![\\p{L}\\p{N}_])(?:artcraft|photocraft|vectorcraft|filmcraft|pdfcraft|effectcraft|anicraft|designcraft|figcraft|wordcraft|soundcraft|deckcraft|cadcraft|gridcraft|texturecraft|materialcraft|solidcraft|mailcraft|craft\\s+anything|forma(?:[-\\s]3d)?)(?![\\p{L}\\p{N}_])',
    // Creative / media / office / 3D extensions mentioned in task description
    '\\.(?:png|jpe?g|webp|gif|ico|svg|psd|pdf|pptx?|docx?|xlsx?|mp4|mov|mkv|webm|wav|mp3|flac|stl|glb|gltf|step|stp|3mf|obj|blend)(?![\\p{L}\\p{N}_])',
  ].join('|'),
  'iu'
);

const CREATIVE_NOUN_RE = new RegExp(
  '(?<![\\p{L}\\p{N}_])(?:ikon[\\p{L}]*|icons?|logo|banner\\p{L}*|mockup\\p{L}*|miniatur\\p{L}*|thumbnail\\p{L}*|grafik\\p{L}*|obraz\\p{L}*|zdjęci\\p{L}*|retusz\\p{L}*|sprite\\p{L}*|favicon\\p{L}*|plakat\\p{L}*|ulotk\\p{L}*|wektor\\p{L}*|vector\\p{L}*|raster\\p{L}*|palet\\p{L}*|tekstur\\p{L}*|texture\\p{L}*|materiał\\p{L}*|pbr|3d|cad|mesh|blueprint\\p{L}*|render\\p{L}*|animacj\\p{L}*|animation\\p{L}*|wideo|video|montaż\\p{L}*|klip\\p{L}*|audio|dźwięk\\p{L}*|podcast\\p{L}*|prezentacj\\p{L}*|slajd\\p{L}*|slides?|arkusz\\p{L}*|spreadsheet\\p{L}*|pdf|diagram\\p{L}*|infografik\\p{L}*)(?![\\p{L}\\p{N}_])',
  'iu'
);

const CREATIVE_ACTION_VERB_RE = new RegExp(
  '(?<![\\p{L}\\p{N}_])(?:stw[oó]rz|utw[oó]rz|wygeneruj|narysuj|zaprojektuj|wyrenderuj|zmontuj|wyeksportuj|przer[oó]b|wyretuszuj|przygotuj|zr[oó]b|create|generate|design|draw|render|export|compose|retouch|illustrate|model|prepare)(?![\\p{L}\\p{N}_])',
  'iu'
);

export const CREATIVE_MCP_HINT =
  '\n\n[MCP Creative aktywne: masz podłączone serwery MCP artcraft (18 aplikacji pakietu ArtCraft — zacznij od craft_list_apps -> craft_find_tools -> craft_describe_tool -> craft_call_tool) oraz forma (3D/CAD). Gdy pasują do zadania, użyj ich zamiast instalować ciężkie lokalne biblioteki.]';

export const FAST_MCP_HINT =
  '\n\n[MCP fast aktywne: przy dużych plikach użyj quick_outline -> read_slices oraz batch_search zamiast czytać całe pliki.]';

function isMcpServerRunnable(server) {
  const cmd = String(server?.command || '');
  const firstArg = Array.isArray(server?.args) ? String(server.args[0] || '') : '';
  const isNode = /(?:^|[\\/])node(?:\.exe)?$/i.test(cmd);
  if (isNode && path.isAbsolute(firstArg) && /\.(?:m?js|cjs)$/i.test(firstArg)) {
    return fs.existsSync(firstArg);
  }
  return true;
}

export function needsCreativeMcp({ taskDescription = '', filePaths = [], imagePaths = [] } = {}) {
  if (Array.isArray(imagePaths) && imagePaths.length > 0) return true;
  const normalizedPaths = Array.isArray(filePaths) ? filePaths.map((p) => String(p || '').trim()).filter(Boolean) : [];
  if (normalizedPaths.some((p) => CREATIVE_EXT_RE.test(p))) return true;
  const text = String(taskDescription || '');
  if (!text.length) return false;
  if (CREATIVE_EXPLICIT_RE.test(text)) return true;
  // Avoid false positives on pure code tasks (e.g. .gd/.py/.rs/.ts mentioning "render", "texture", "mesh", "audio").
  const codeOnlyFiles = normalizedPaths.length > 0 && normalizedPaths.every((p) => CODE_FILE_EXT_RE.test(p));
  if (!CREATIVE_NOUN_RE.test(text)) return false;
  if (codeOnlyFiles) {
    return false;
  }
  return CREATIVE_ACTION_VERB_RE.test(text);
}

export function toAcpMcpServer(name, server) {
  return {
    name,
    command: server?.command,
    args: Array.isArray(server?.args) ? server.args : [],
    env: Object.entries(server?.env || {}).map(([envName, value]) => ({ name: envName, value: String(value) })),
  };
}

function readCanonical(canonicalPath, log) {
  try {
    const file = canonicalPath || DEFAULT_MCP_CANONICAL_PATH;
    if (file && fs.existsSync(file)) return JSON.parse(fs.readFileSync(file, 'utf8'));
  } catch (e) {
    log?.('mcp canonical read failed:', e.message);
  }
  return null;
}

function resolveProfileList(canonical, profileName, engineName) {
  const listed = canonical?.profiles?.[profileName];
  if (!Array.isArray(listed)) return null;
  const registry = canonical?.mcpServers && typeof canonical.mcpServers === 'object' ? canonical.mcpServers : {};
  const out = [];
  for (const rawName of listed) {
    const name = String(rawName || '');
    if (!name || ROUTER_MCP_NAMES.has(name.toLowerCase())) continue;
    // OpenCode has native LSP (lsp: true), so serena would only duplicate it.
    if (name === 'serena' && String(engineName).toLowerCase() === 'opencode') continue;
    const server = registry[name];
    if (!server || typeof server !== 'object') continue;
    out.push(toAcpMcpServer(name, server));
  }
  return out;
}

function dedupeServers(list) {
  const seen = new Set();
  const out = [];
  for (const srv of list) {
    const key = String(srv?.name || '').toLowerCase();
    if (!key || ROUTER_MCP_NAMES.has(key) || seen.has(key)) continue;
    seen.add(key);
    out.push(srv);
  }
  return out;
}

export function buildMcpServersForProfile(
  profile,
  {
    memoryMode = 'read_auto',
    effectiveTier = 'auto',
    engineName = '',
    canonicalPath = DEFAULT_MCP_CANONICAL_PATH,
    taskDescription = '',
    filePaths = [],
    imagePaths = [],
    hasLargeFiles = false,
    fileContextMode = 'auto',
    buildAdvancedServers = () => [],
    log = null,
  } = {}
) {
  const p = MCP_PROFILES.includes(profile) ? profile : 'auto';
  if (p === 'none') return [];

  if (p === 'auto') {
    const base = effectiveTier === 'advanced' ? buildAdvancedServers(memoryMode) : [];
    const wantCreative = needsCreativeMcp({ taskDescription, filePaths, imagePaths });
    const wantFast = fileContextMode !== 'off'
      && hasLargeFiles === true
      && (effectiveTier === 'advanced' || effectiveTier === 'coder');
    if (!wantCreative && !wantFast) {
      return dedupeServers(base);
    }
    const canonical = readCanonical(canonicalPath, log);
    const creative = wantCreative ? (resolveProfileList(canonical, 'creative', engineName) || []) : [];
    const fast = wantFast
      ? (resolveProfileList(canonical, 'fast', engineName) || []).filter(isMcpServerRunnable)
      : [];
    return dedupeServers([...base, ...creative, ...fast]);
  }

  const canonical = readCanonical(canonicalPath, log);
  const resolved = resolveProfileList(canonical, p, engineName);
  if (p === 'fast') {
    return dedupeServers((resolved || []).filter(isMcpServerRunnable));
  }
  if (!resolved) return dedupeServers(buildAdvancedServers(memoryMode));
  return dedupeServers(resolved);
}
