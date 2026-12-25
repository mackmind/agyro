// Launches the official Bright Data MCP (stdio) with credentials taken from env at runtime.
import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const env = {
  ...process.env,
  API_TOKEN: process.env.BRIGHTDATA_API_KEY,
  GROUPS: "advanced_scraping,ecommerce,social,browser,research",
};

function findCachedEntry() {
  const cacheRoot = path.join(process.env.LOCALAPPDATA || "", "npm-cache", "_npx");
  try {
    for (const dir of fs.readdirSync(cacheRoot)) {
      const cand = path.join(cacheRoot, dir, "node_modules", "@brightdata", "mcp", "server.js");
      if (fs.existsSync(cand)) return cand;
    }
  } catch {}
  return null;
}

const entry = findCachedEntry();
const npx = process.platform === "win32" ? "npx.cmd" : "npx";
const child = entry
  ? spawn(process.execPath, [entry], { stdio: "inherit", windowsHide: true, env })
  : spawn(npx, ["-y", "@brightdata/mcp"], {
      stdio: "inherit",
      windowsHide: true,
      shell: true,
      env,
    });

child.on("exit", (code) => process.exit(code ?? 0));
child.on("error", () => process.exit(1));
