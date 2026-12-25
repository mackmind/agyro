#!/usr/bin/env node
/**
 * sync-mcp.mjs — zero-dependency canonical MCP registry synchronizer.
 *
 * Reads ~/.agents/mcp.canonical.json and merges each harness profile into that
 * harness's MCP config NON-destructively: existing dedicated servers are kept,
 * only the named profile servers are added/updated. agyro / smart-hybrid-router
 * is never added. Protected read-only dirs (SAFETY_READONLY_DIRS) are never written to.
 *
 * Modes:
 *   (default) / --dry-run   preview only, write nothing
 *   --apply                 write the merged configs
 *   --verify-no-secrets     scan canonical + all target/aux files for literal
 *                           secrets; exit 0 only when 0 matches are found
 */
import fs from "node:fs";
import path from "node:path";
import os from "node:os";

const HOME = os.homedir();
const AGENTS = path.join(HOME, ".agents");
const CANONICAL = path.join(AGENTS, "mcp.canonical.json");
const READONLY_DIRS = String(process.env.SAFETY_READONLY_DIRS || "")
  .split(",")
  .map((s) => s.trim())
  .filter(Boolean)
  .map((s) => path.resolve(s).toLowerCase());

/** name -> { file, rootKey, profile, format, skip } */
const TARGETS = [
  {
    name: "commandcode",
    file: path.join(HOME, ".commandcode", "mcp.json"),
    rootKey: "mcpServers",
    profile: "rich",
    format: "native",
    skip: [],
  },
  {
    name: "perch",
    file: path.join(HOME, ".perch", "mcp.json"),
    rootKey: "servers",
    profile: "rich",
    format: "native",
    skip: [],
  },
  {
    name: "opencode",
    file: path.join(HOME, ".config", "opencode", "opencode.json"),
    rootKey: "mcp",
    profile: "core",
    format: "opencode",
    // OpenCode has native `lsp: true`; never inject Serena even if a profile lists it.
    skip: ["serena"],
  },
];

/** Extra read-only / parked files included in the secret scan. */
const EXTRA_SCAN_FILES = [
  path.join(HOME, ".gemini", "config", "mcp_config.json"),
  path.join(HOME, ".perch", "mcp.parked.json"),
  path.join(HOME, ".agents", ".perch", "mcp.json"),
  path.join(HOME, ".vibe", "config.toml"),
];

/**
 * Common secret literal shapes. ${...} placeholders are env-var references
 * (the safe pattern) and are deliberately excluded from the Bearer match.
 */
const SECRET_PATTERNS = [
  ["openai-sk", /\bsk-[A-Za-z0-9_-]{16,}/g],
  ["context7-ctx7sk", /\bctx7sk-[A-Za-z0-9_-]{12,}/g],
  ["tavily-tvly", /\btvly-[A-Za-z0-9_-]{12,}/g],
  ["github-ghp", /\bghp_[A-Za-z0-9]{20,}/g],
  ["github-pat", /\bgithub_pat_[A-Za-z0-9_]{20,}/g],
  ["google-aiza", /\bAIza[0-9A-Za-z_-]{20,}/g],
  ["mem0-m0", /\bm0-[A-Za-z0-9_-]{12,}/g],
  ["notion-ntn", /\bntn_[A-Za-z0-9]{10,}/g],
  ["firecrawl-fc", /\bfc-[A-Za-z0-9_-]{12,}/g],
  ["keenable-keen", /\bkeen_[A-Za-z0-9]{8,}/g],
  ["bearer-literal", /\bBearer\s+(?!\$\{)[A-Za-z0-9._~+/=-]{12,}/g],
  ["query-token", /[?&](?:token|api_?key|apikey|exaApiKey|tavilyApiKey|key)=(?!\$\{)[A-Za-z0-9._~-]{12,}/gi],
  ["header-api-key", /"(?:X-API-Key|x-api-key|x-consumer-api-key)"\s*:\s*"(?!\$\{)[A-Za-z0-9._~+/=-]{12,}"/g],
];

const argv = process.argv.slice(2);
const wantApply = argv.includes("--apply");
const wantVerify = argv.includes("--verify-no-secrets");
const wantHelp = argv.includes("--help") || argv.includes("-h");

function printUsage() {
  console.log(`Usage: node tools/sync-mcp.mjs [--dry-run | --apply | --verify-no-secrets]

  --dry-run           Preview merged configs (default; writes nothing).
  --apply             Write merged configs to the three harness targets.
  --verify-no-secrets Scan canonical + harness configs for literal secrets.

Never writes to protected read-only dirs (SAFETY_READONLY_DIRS). agyro and smart-hybrid-router are never added.`);
}

/** Refuse any write whose resolved path lives inside a protected read-only directory. */
function assertWritable(file) {
  const target = path.resolve(file).toLowerCase();
  for (const guarded of READONLY_DIRS) {
    if (target === guarded || target.startsWith(guarded + path.sep)) {
      throw new Error(`Refusing to write inside read-only directory (${guarded}): ${file}`);
    }
  }
}

function readJson(file) {
  if (!fs.existsSync(file)) return null;
  try {
    return JSON.parse(fs.readFileSync(file, "utf8"));
  } catch (err) {
    throw new Error(`Invalid JSON in ${file}: ${err.message}`);
  }
}

function writeJson(file, obj) {
  assertWritable(file);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, `${JSON.stringify(obj, null, 2)}\n`, "utf8");
}

function clone(value) {
  return JSON.parse(JSON.stringify(value));
}

/** commandcode / perch shape: command + args + env. */
function nativeEntry(entry) {
  return {
    command: entry.command,
    args: Array.isArray(entry.args) ? clone(entry.args) : [],
    env: entry.env && typeof entry.env === "object" ? clone(entry.env) : {},
  };
}

/** OpenCode shape: { type, command:[cmd,...args], enabled, environment }. */
function openCodeEntry(entry) {
  const command = entry.command;
  const args = Array.isArray(entry.args) ? clone(entry.args) : [];
  return {
    type: "local",
    command: [command, ...args],
    enabled: true,
    environment: entry.env && typeof entry.env === "object" ? clone(entry.env) : {},
  };
}

function sync(apply) {
  const canonical = readJson(CANONICAL);
  if (!canonical) throw new Error(`Canonical registry not found: ${CANONICAL}`);
  const profiles = canonical.profiles || {};
  const servers = canonical.mcpServers || {};

  for (const target of TARGETS) {
    const names = (profiles[target.profile] || []).filter(
      (name) =>
        !target.skip.includes(name) &&
        !["smart-hybrid-router", "agyro"].includes(String(name).toLowerCase()),
    );
    const existing = readJson(target.file);
    const base = existing && typeof existing === "object" && !Array.isArray(existing) ? existing : {};
    const container =
      base[target.rootKey] && typeof base[target.rootKey] === "object" && !Array.isArray(base[target.rootKey])
        ? base[target.rootKey]
        : {};
    const merged = { ...container };
    const changes = [];

    for (const name of names) {
      const src = servers[name];
      if (!src) {
        changes.push(`${name} (absent from canonical - skipped)`);
        continue;
      }
      const value = target.format === "opencode" ? openCodeEntry(src) : nativeEntry(src);
      const existed = Object.prototype.hasOwnProperty.call(merged, name);
      merged[name] = value;
      changes.push(`${existed ? "update" : "add"} ${name}`);
    }

    const output = { ...base, [target.rootKey]: merged };
    const kept = Object.keys(container).filter((key) => !names.includes(key));

    if (apply) {
      writeJson(target.file, output);
      console.log(`[apply] ${target.name}: ${target.file}`);
      console.log(`  ${target.rootKey} <- ${changes.join(", ") || "(no changes)"}`);
      console.log(`  preserved: ${kept.join(", ") || "(none)"}`);
    } else {
      console.log(`[dry-run] ${target.name}: ${target.file}`);
      console.log(`  root key: ${target.rootKey} | profile: ${target.profile}`);
      console.log(`  changes: ${changes.join(", ") || "(none)"}`);
      console.log(`  preserved: ${kept.join(", ") || "(none)"}`);
    }
  }
  console.log(apply ? "Applied canonical profile merge." : "Dry run complete (no files written).");
}

function verifyNoSecrets() {
  const files = [CANONICAL, ...TARGETS.map((t) => t.file), ...EXTRA_SCAN_FILES];
  let matches = 0;

  for (const file of files) {
    if (!fs.existsSync(file)) {
      console.log(`[skip] ${file} (not present)`);
      continue;
    }
    const lines = fs.readFileSync(file, "utf8").split(/\r?\n/);
    lines.forEach((line, index) => {
      for (const [label, regex] of SECRET_PATTERNS) {
        regex.lastIndex = 0;
        let hit;
        while ((hit = regex.exec(line)) !== null) {
          matches += 1;
          console.log(`[SECRET] ${file}:${index + 1} [${label}] <REDACTED>`);
          if (hit[0].length === 0) regex.lastIndex += 1;
        }
      }
    });
  }

  if (matches === 0) {
    console.log("OK: 0 secret literals found across canonical and harness files.");
    return 0;
  }
  console.error(`FAIL: ${matches} secret-like literal(s) found.`);
  return 1;
}

function main() {
  if (wantHelp) {
    printUsage();
    return 0;
  }
  if (wantVerify) return verifyNoSecrets();
  sync(wantApply);
  return 0;
}

try {
  process.exitCode = main();
} catch (err) {
  console.error(`ERROR: ${err.message}`);
  process.exitCode = 1;
}
