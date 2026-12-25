#!/usr/bin/env node
/**
 * Inject SHARED-RULES.md into harness rule files as a delimited block.
 *
 * Zero-dependency Node ESM. Dry-run by default; pass --apply to write.
 *   node tools/sync-rules.mjs            # dry run
 *   node tools/sync-rules.mjs --dry-run  # explicit dry run
 *   node tools/sync-rules.mjs --apply    # write changes
 *
 * Existing harness-specific content outside the markers is preserved.
 * Never writes anywhere under protected read-only directories (SAFETY_READONLY_DIRS).
 */
import fs from "node:fs";
import path from "node:path";
import os from "node:os";

const HOME = os.homedir();
const SRC = path.join(HOME, ".agents", "SHARED-RULES.md");
const START = "<!-- shared-rules:start -->";
const END = "<!-- shared-rules:end -->";
const BACKUP_SUFFIX = ".bak-20261215";
const READONLY_ROOTS = String(process.env.SAFETY_READONLY_DIRS || "")
  .split(",")
  .map((s) => s.trim())
  .filter(Boolean)
  .map((s) => path.resolve(s).toLowerCase());

const TARGETS = [
  path.join(HOME, ".commandcode", "AGENTS.md"),
  path.join(HOME, ".perch", "PERCH.md"),
  path.join(HOME, ".config", "opencode", "AGENTS.md"),
  path.join(HOME, ".dirac-router", "Rules", "shared.md"),
];

function log(...args) { console.log(...args); }

/** Absolute safety guard: never write under a protected read-only directory. */
function isUnderReadonlyDir(file) {
  try {
    const f = path.resolve(file).toLowerCase();
    return READONLY_ROOTS.some((q) => f === q || f.startsWith(q + path.sep));
  } catch { return false; }
}

function buildBlock(content) {
  const body = content.replace(/\r\n/g, "\n").replace(/\n+$/, "");
  return `${START}\n${body}\n${END}`;
}

/**
 * Replace an existing delimited block, or append one at the end.
 * Content outside the markers is preserved verbatim (line endings included).
 */
function inject(existing, block) {
  if (!existing) return `${block}\n`;

  const s = existing.indexOf(START);
  const e = existing.indexOf(END);
  if (s !== -1 && e !== -1 && e > s) {
    const before = existing.slice(0, s).replace(/[\r\n]+$/, "");
    const after = existing.slice(e + END.length).replace(/^[\r\n]+/, "").replace(/[\r\n]+$/, "");
    return [before, block, after].filter(Boolean).join("\n\n") + "\n";
  }

  // No complete marker pair: append a fresh block separated by a blank line.
  return existing.replace(/[\r\n]+$/, "") + "\n\n" + block + "\n";
}

function main() {
  const forceDry = process.argv.includes("--dry-run");
  const apply = process.argv.includes("--apply") && !forceDry;
  log(`mode: ${apply ? "APPLY" : "DRY-RUN"}`);

  let content;
  try {
    content = fs.readFileSync(SRC, "utf8");
  } catch (err) {
    console.error(`cannot read source ${SRC}: ${err.message}`);
    process.exit(1);
  }
  const block = buildBlock(content);
  log(`source: ${SRC} (block = ${block.length} chars)`);

  for (const target of TARGETS) {
    if (isUnderReadonlyDir(target)) {
      log(`\nSKIP (readonly guard): ${target}`);
      continue;
    }

    let existing = null;
    let existed = false;
    try {
      existing = fs.readFileSync(target, "utf8");
      existed = true;
    } catch (err) {
      if (err.code !== "ENOENT") {
        log(`\nERROR reading ${target}: ${err.message}`);
        continue;
      }
    }

    const next = inject(existing, block);
    const changed = !existed || next !== existing;
    log(`\n${changed ? "CHANGE" : "NO-OP "} ${target}`);
    if (!changed || !apply) continue;

    fs.mkdirSync(path.dirname(target), { recursive: true });

    const backup = target + BACKUP_SUFFIX;
    if (existed && !fs.existsSync(backup)) {
      fs.writeFileSync(backup, existing, "utf8");
      log(`  backup -> ${backup}`);
    } else if (fs.existsSync(backup)) {
      log(`  backup already present, left untouched: ${backup}`);
    }

    fs.writeFileSync(target, next, "utf8");
    log(`  wrote ${target}`);
  }

  if (!apply) log("\nDry run only — re-run with --apply to write changes.");
}

main();
