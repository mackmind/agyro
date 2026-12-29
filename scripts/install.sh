#!/usr/bin/env bash
set -euo pipefail

INSTALL_DIR="${HOME}/.gemini/antigravity/mcp-servers/agyro"
WITH_PLUGINS=0
MERGE_MCP=0

usage() {
  cat <<'EOF'
agyro macOS/Linux Installer

Usage:
  ./scripts/install.sh [--install-dir <path>] [--with-plugins] [--merge-mcp] [--help]

Options:
  --install-dir <path>  Target router directory (default: ~/.gemini/antigravity/mcp-servers/agyro)
  --with-plugins        Also install plugins/agyro, plugins/harness-guardrails, and plugins/freebuff-bridge into ~/.gemini/config/plugins/
  --merge-mcp           Back up ~/.gemini/config/mcp_config.json (.bak) and merge the agyro MCP entry
  -h, --help            Show this help message

Safety guarantees:
  - Never overwrites existing models.json or runs/
  - Never touches ~/.gemini/config/config.json
  - Never adds auto_approve or mcp(*)
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --install-dir)
      if [ "$#" -lt 2 ]; then
        echo "[agyro] Error: --install-dir requires a path argument." >&2
        exit 1
      fi
      INSTALL_DIR="$2"
      shift 2
      ;;
    --install-dir=*)
      INSTALL_DIR="${1#*=}"
      shift
      ;;
    --with-plugins)
      WITH_PLUGINS=1
      shift
      ;;
    --merge-mcp)
      MERGE_MCP=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "[agyro] Error: Unknown option: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

# 1. Verify Node.js >= 20
if ! command -v node >/dev/null 2>&1; then
  echo '[agyro] Error: Node.js >= 20 is required but "node" was not found in PATH.' >&2
  echo '[agyro] Install Node.js 20+ from https://nodejs.org/ and re-run.' >&2
  exit 1
fi

NODE_VERSION="$(node -v)"
if ! node -e 'const major = Number(process.versions.node.split(".")[0]); if (!Number.isFinite(major) || major < 20) process.exit(1);'; then
  echo "[agyro] Error: Node.js >= 20 is required (found ${NODE_VERSION}). Please upgrade Node.js and re-run." >&2
  exit 1
fi
echo "[agyro] Node.js ${NODE_VERSION} OK"

# 2. Locate repository root relative to script
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
SOURCE_ROUTER="${REPO_ROOT}/router"

if [ ! -f "${SOURCE_ROUTER}/server.mjs" ]; then
  echo "[agyro] Error: Could not find router/server.mjs relative to script location (${REPO_ROOT})." >&2
  exit 1
fi

mkdir -p "${INSTALL_DIR}"
RESOLVED_INSTALL_DIR="$(cd "${INSTALL_DIR}" && pwd)"
echo "[agyro] Installing router into: ${RESOLVED_INSTALL_DIR}"

# 3. Copy router/ cleanly (excluding node_modules/, runs/, and runtime config/state files)
node -e '
const fs = require("node:fs");
const path = require("node:path");
const [srcDir, dstDir] = process.argv.slice(1);
const excludedRootDirs = new Set(["node_modules", "runs"]);
const preservedRootFiles = new Set(["models.json", "models.local.json", "cooldowns.json", "usage-ledger.jsonl"]);

function copyTree(src, dst, isRoot) {
  fs.mkdirSync(dst, { recursive: true });
  for (const entry of fs.readdirSync(src, { withFileTypes: true })) {
    const s = path.join(src, entry.name);
    const d = path.join(dst, entry.name);
    if (entry.isDirectory()) {
      if (isRoot && excludedRootDirs.has(entry.name)) continue;
      if (entry.name === "node_modules") continue;
      copyTree(s, d, false);
    } else {
      if (isRoot && preservedRootFiles.has(entry.name)) continue;
      fs.copyFileSync(s, d);
    }
  }
}
copyTree(srcDir, dstDir, true);
' "${SOURCE_ROUTER}" "${RESOLVED_INSTALL_DIR}"

# 4. Copy assets/agyro-icon.svg and assets/agyro-icon.png into <installDir>/assets/
TARGET_ASSETS="${RESOLVED_INSTALL_DIR}/assets"
mkdir -p "${TARGET_ASSETS}"
for asset in agyro-icon.svg agyro-icon.png; do
  if [ -f "${REPO_ROOT}/assets/${asset}" ]; then
    cp -f "${REPO_ROOT}/assets/${asset}" "${TARGET_ASSETS}/${asset}"
  fi
done

# 5. Initialize models.json only if missing (never overwrite existing models.json)
TARGET_MODELS="${RESOLVED_INSTALL_DIR}/models.json"
EXAMPLE_MODELS="${RESOLVED_INSTALL_DIR}/models.example.json"
if [ ! -f "${TARGET_MODELS}" ]; then
  if [ -f "${EXAMPLE_MODELS}" ]; then
    cp "${EXAMPLE_MODELS}" "${TARGET_MODELS}"
    echo "[agyro] Created ${TARGET_MODELS} from models.example.json"
  else
    echo "[agyro] Warning: models.example.json not found at ${EXAMPLE_MODELS}" >&2
  fi
else
  echo "[agyro] Preserved existing models.json at ${TARGET_MODELS}"
fi

# 6. Optional plugins copy (never touches ~/.gemini/config/config.json)
INSTALL_DIR_FORWARD="${RESOLVED_INSTALL_DIR//\\//}"
SERVER_FORWARD="${INSTALL_DIR_FORWARD}/server.mjs"
MODELS_FORWARD="${INSTALL_DIR_FORWARD}/models.json"
GEMINI_CONFIG_DIR="${HOME}/.gemini/config"
if [ "${WITH_PLUGINS}" -eq 1 ]; then
  PLUGINS_TARGET_DIR="${GEMINI_CONFIG_DIR}/plugins"
  mkdir -p "${PLUGINS_TARGET_DIR}"
  for plugin_name in agyro harness-guardrails freebuff-bridge; do
    SRC_PLUGIN="${REPO_ROOT}/plugins/${plugin_name}"
    DST_PLUGIN="${PLUGINS_TARGET_DIR}/${plugin_name}"
    if [ -d "${SRC_PLUGIN}" ]; then
      rm -rf "${DST_PLUGIN}"
      cp -R "${SRC_PLUGIN}" "${DST_PLUGIN}"
      if [ "${plugin_name}" = "agyro" ]; then
        node -e '
const fs = require("node:fs");
const [dst, srv, cfg] = process.argv.slice(1);
const json = { mcpServers: { router: { command: "node", args: [srv], env: { AGYRO_CONFIG: cfg } } } };
fs.writeFileSync(dst, JSON.stringify(json, null, 2) + "\n", "utf8");
' "${DST_PLUGIN}/mcp_config.json" "${SERVER_FORWARD}" "${MODELS_FORWARD}"
      fi
      echo "[agyro] Installed plugin: ${DST_PLUGIN}"
    else
      echo "[agyro] Warning: Plugin directory not found: ${SRC_PLUGIN}" >&2
    fi
  done
fi

# 7. Forward-slash paths for mcp_config.json

# 8. Optional safe merge into ~/.gemini/config/mcp_config.json using node (zero external deps)
if [ "${MERGE_MCP}" -eq 1 ]; then
  mkdir -p "${GEMINI_CONFIG_DIR}"
  MCP_CONFIG_PATH="${GEMINI_CONFIG_DIR}/mcp_config.json"
  if [ -f "${MCP_CONFIG_PATH}" ]; then
    BACKUP_PATH="${MCP_CONFIG_PATH}.bak"
    cp -f "${MCP_CONFIG_PATH}" "${BACKUP_PATH}"
    echo "[agyro] Backed up existing mcp_config.json to: ${BACKUP_PATH}"
  fi

  node -e '
const fs = require("node:fs");
const [mcpPath, serverPath, modelsPath] = process.argv.slice(1);
let cfg = {};
if (fs.existsSync(mcpPath)) {
  const raw = fs.readFileSync(mcpPath, "utf8").replace(/^\uFEFF/, "").trim();
  if (raw) cfg = JSON.parse(raw);
}
if (!cfg || typeof cfg !== "object" || Array.isArray(cfg)) {
  throw new Error("mcp_config.json root must be a JSON object");
}
if (!cfg.mcpServers || typeof cfg.mcpServers !== "object" || Array.isArray(cfg.mcpServers)) {
  cfg.mcpServers = {};
}
cfg.mcpServers.agyro = {
  command: "node",
  args: [serverPath],
  env: {
    SMART_ROUTER_CONFIG: modelsPath
  }
};
fs.writeFileSync(mcpPath, JSON.stringify(cfg, null, 2) + "\n", "utf8");
' "${MCP_CONFIG_PATH}" "${SERVER_FORWARD}" "${MODELS_FORWARD}"
  echo "[agyro] Safely merged 'agyro' entry into: ${MCP_CONFIG_PATH}"
fi

echo ""
echo "[agyro] mcp_config.json snippet:"
cat <<EOF
{
  "mcpServers": {
    "agyro": {
      "command": "node",
      "args": ["${SERVER_FORWARD}"],
      "env": {
        "SMART_ROUTER_CONFIG": "${MODELS_FORWARD}"
      }
    }
  }
}
EOF
echo ""
echo "[agyro] Next steps:"
echo "  1. Set environment variables for the providers you want to use (see INSTALL.md or the in-panel API Keys menu)."
echo "  2. Edit ${MODELS_FORWARD} to enable/disable routes or point to your local ACP CLI paths."
if [ "${MERGE_MCP}" -ne 1 ]; then
  echo "  3. Add the snippet above to ~/.gemini/config/mcp_config.json (or re-run with --merge-mcp)."
fi
