#!/usr/bin/env node
// Antigravity hook: ARD catalog pointer (reads the catalog READ-ONLY). Fail-open, always exit 0.
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const AGY_CATALOG = process.env.ARD_CATALOG_PATH || path.join(os.homedir(), ".gemini", "config", "ard", "agy-harness.json");

function out(o) {
  process.stdout.write(JSON.stringify(o) + "\n");
  process.exit(0);
}

function catalogCount(catalogPath) {
  const cat = JSON.parse(fs.readFileSync(catalogPath, "utf8"));
  if (Array.isArray(cat)) return cat.length;
  if (Array.isArray(cat.entries)) return cat.entries.length;
  const k = Object.keys(cat).find((x) => Array.isArray(cat[x]));
  return k ? cat[k].length : 0;
}

function pickCatalog() {
  try {
    if (fs.existsSync(AGY_CATALOG)) return { path: AGY_CATALOG, n: catalogCount(AGY_CATALOG) };
  } catch {}
  return null;
}

let payload = {};
try {
  payload = JSON.parse(fs.readFileSync(0, "utf8") || "{}");
} catch {}
const ev = payload.hookEventName;
try {
  if (ev === "SessionStart") {
    const found = pickCatalog();
    if (found && found.n > 0)
      out({
        injectSteps: [
          {
            systemMessage: {
              systemMessage: `[ard] Local capability catalog available (${found.n} entries). Use the ard-registry skill or the ard-mcp server to find tools by intent.`,
            },
          },
        ],
      });
  } else if (ev === "Stop") {
    out({ decision: "allow" });
  }
} catch {}
out(ev === "Stop" ? { decision: "allow" } : {});
