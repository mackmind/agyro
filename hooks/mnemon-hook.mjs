#!/usr/bin/env node
// Antigravity hook: mnemon memory priming. Fail-open, always exit 0.
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

function readStdin() {
  try {
    return fs.readFileSync(0, "utf8");
  } catch {
    return "";
  }
}
function out(o) {
  process.stdout.write(JSON.stringify(o) + "\n");
  process.exit(0);
}
function inject(text) {
  return { injectSteps: [{ systemMessage: { systemMessage: text } }] };
}
function mnemonBin() {
  if (process.env.MNEMON_BIN) return process.env.MNEMON_BIN;
  try {
    const c = JSON.parse(fs.readFileSync(path.join(os.homedir(), ".gemini", "config", "mcp_config.json"), "utf8"));
    const b = c.mcpServers?.mnemon?.env?.MNEMON_BIN;
    if (b) return b;
  } catch {}
  return "mnemon";
}

let payload = {};
try {
  payload = JSON.parse(readStdin() || "{}");
} catch {}
const ev = payload.hookEventName;

try {
  if (ev === "SessionStart") {
    let insights = "0";
    let edges = "0";
    try {
      const r = spawnSync(mnemonBin(), ["status"], { windowsHide: true, timeout: 4000, encoding: "utf8", shell: /\.(cmd|bat)$/i.test(mnemonBin()) });
      const s = r.stdout || "";
      insights = (s.match(/"total_insights":\s*(\d+)/) || [])[1] || insights;
      edges = (s.match(/"edge_count":\s*(\d+)/) || [])[1] || edges;
    } catch {}
    let guide = "";
    try {
      guide = fs.readFileSync(path.join(os.homedir(), ".mnemon", "prompt", "guide.md"), "utf8").slice(0, 1500);
    } catch {}
    out(inject(`[mnemon] Memory active (${insights} insights, ${edges} edges).${guide ? "\n" + guide : ""}`));
  } else if (ev === "PreInvocation" && payload.invocationNum === 1) {
    out(
      inject(
        "[mnemon/mem0] Before answering consider recalling prior context (mnemon_recall / mem0 search_memories); after finishing store durable decisions (mnemon_remember / mem0 add_memory). Never write to protected read-only directories (SAFETY_READONLY_DIRS)."
      )
    );
  } else if (ev === "Stop") {
    out({ decision: "allow" });
  }
} catch {}
out(ev === "Stop" ? { decision: "allow" } : {});
