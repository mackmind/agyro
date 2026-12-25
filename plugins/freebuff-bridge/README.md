# Freebuff Bridge (Antigravity plugin)

Lets an Antigravity (agy) session hand a self-contained coding task to the
Freebuff agent installed on this machine, and read the result back.

Antigravity initiates; Freebuff executes. Freebuff's free mode only runs through
official Freebuff clients, so the bridge never takes a token — it drives the
Freebuff install that is already signed in.

## What it bundles

| Component | Path | Purpose |
| --- | --- | --- |
| Skill | `skills/freebuff-delegate/SKILL.md` | when/what to delegate, the call recipe, ToS boundaries |
| Rule | `rules/freebuff.md` | always-on note that the tools exist + the same boundaries |

The MCP server itself is registered in `~/.gemini/config/mcp_config.json` (see
below), not in this bundle. That is the documented registration path for local
stdio servers and avoids running the bridge twice if the plugin also declared it.

## Terms of service

This design is the *supported* direction of flow, not the prohibited one:

- Antigravity **Additional Terms §6** and the **FAQ** prohibit using third-party
  software to access or power Antigravity: proxying Antigravity OAuth, wrapping
  `agy` / `agy -p` inside another agent, driving the Antigravity app externally,
  automating account rotation.
- Google's forum answer on local MCP servers (Oct 14, 2026) states that invoking
  a custom local stdio MCP server from the Antigravity app is supported, and
  compliant because such a server does not "call Antigravity or Gemini
  inference, invoke agy, or access Google credentials."
- This bridge meets that bar: Antigravity is the client, Freebuff is the worker.
  It holds no Google credential, calls no Gemini inference, and never touches
  `agy`. Delegation spends Freebuff capacity, not Google quota.

Never extend it the other way — exposing this bridge or Freebuff as an
Antigravity/Gemini backend for other agents would be a §6 breach. The shipped
rule and skill both encode that limit.

## Prerequisites

1. **Freebuff Desktop** installed and signed in (the command line app works as a
   fallback backend).
2. **Node.js 22+**.
3. **The bridge itself**, installed globally:
   ```sh
   npm install --global freebuff-mcp
   freebuff-mcp doctor
   ```
   `doctor` must show a working backend. `Desktop detected: false` / low
   authorization means Freebuff is closed, signed out, or not yet paired.

The MCP entry uses a direct path to the JS CLI entry because Windows cannot
reliably spawn the `freebuff-mcp.cmd` shim from a stdio client. Resolve Node with
`where node` (or `process.execPath`) and the global prefix with `npm root -g`;
if either moves, update the entry.

## Install

The server entry (already added, shown for reference):

```json
"freebuff": {
  "command": "node",
  "args": ["<npm-root-g>/freebuff-mcp/dist/src/cli.js", "serve"],
  "env": { "FREEBUFF_MCP_CLI_MODE": "pty" }
}
```

`FREEBUFF_MCP_CLI_MODE=pty` forces the CLI backend. It is required here: the
Freebuff Desktop orchestrator only serves its own children and answers
unauthenticated probes (including `/healthz`) with
`401 missing or invalid token`, so Desktop discovery always fails. With CLI
mode the bridge reads real CLI projects and threads. `freebuff-mcp doctor`
still prints the Desktop line — judge health by `get_freebuff_status`
reporting `backend: "cli"` / `connection: "cli_ready"`.

That goes in the `mcpServers` map of `~/.gemini/config/mcp_config.json`
(global) or `.agents/mcp_config.json` (one project). Tools appear as
`freebuff_<tool>`; approve the server in Antigravity's MCP panel on first use —
leave it in **Ask** mode.

The CLI is **not** `Antigravity.exe`. `Antigravity.exe`
(`%LOCALAPPDATA%\Programs\antigravity\`) is the desktop Electron app; the CLI
is `%LOCALAPPDATA%\agy\bin\agy.exe`. That directory is not on `PATH`, so `agy`
only resolves when called by full path or after `agy install`.

With the CLI present, install from the bundle (it reports
`Validating freebuff-bridge` … `Validation passed`):

```sh
"$LOCALAPPDATA/agy/bin/agy.exe" plugin validate --strict ./freebuff-bridge
"$LOCALAPPDATA/agy/bin/agy.exe" plugin install ./freebuff-bridge
```

Without the CLI, place the folder by hand and reload the Antigravity window:

- every workspace: `~/.gemini/config/plugins/freebuff-bridge/`
- one workspace: `<project>/.agents/plugins/freebuff-bridge/`

## Relationship to smart-hybrid-router

`smart-hybrid-router` routes from a fixed list of `acp` / `openai_chat` routes in
`models.json`; it does not discover MCP tools, so Freebuff will never appear
there as a route. The two coexist: the router keeps its delegation cascade, and
Freebuff is a separate tool. No file belonging to the router is modified.

## Uninstall

Delete `~/.gemini/config/plugins/freebuff-bridge/`, remove the `"freebuff"` entry
from `mcp_config.json`, and optionally
`npm uninstall --global freebuff-mcp`.

## Alternative transport

If stdio is awkward, run `freebuff-mcp serve-http` (listens on `127.0.0.1:8788`,
requires `FREEBUFF_MCP_TOKEN`, needs HTTPS or a trusted private network) and use
a remote entry:

```json
"freebuff": { "serverUrl": "http://127.0.0.1:8788/mcp",
  "headers": { "Authorization": "Bearer ${FREEBUFF_MCP_TOKEN}" } }
```
