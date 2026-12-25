# Google Antigravity Terms of Service Compliance

This document summarizes the architectural compliance boundaries enforced across `agyro`.

## Core Principles

1. **Official surfaces only:** Every integration uses documented Antigravity extension points: local stdio MCP (`mcp_config.json`), MCP App UI (`SEP-1865`), native plugins (`plugin.json` + `hooks.json`), global rules (`AGENTS.md`), and user subagents (`agents/*.md`). Zero modifications to Antigravity binaries, `app.asar`, or internal state databases.
2. **One-way delegation:** Antigravity initiates; external MCP servers and CLI agents execute using the user's own keys/sessions. No external tool invokes `agy`, wraps the Antigravity CLI, or exposes third-party models as an Antigravity/Gemini backend.
3. **Strict credential isolation:** `buildSanitizedEnv()` in `router/config-loader.mjs` strips `GOOGLE_*`, `GEMINI_*`, `ANTIGRAVITY_*`, `CLOUDSDK_*`, `GOOGLE_API_KEY`, `GEMINI_API_KEY`, `GOOGLE_APPLICATION_CREDENTIALS`, and `ANTIGRAVITY_CSRF_TOKEN` before spawning any external subprocess. `passEnvMap` enforces a hard block on `ANTIGRAVITY_*` and `GOOGLE_APPLICATION_CREDENTIALS`.
4. **No auto-approve bypasses:** Neither `harness-guardrails` nor `hooks/` ever emit `auto_approve` or add `mcp(*)` bypass rules. Antigravity's native approval gating stays intact.
5. **Local-only quality & memory tools:** Layer 1 `quality-gate.mjs` runs deterministic local CLIs (`gitleaks`, `ruff`, `pyright`, `biome`, `ohmyrust`, `ohmygo`, `PSScriptAnalyzer`, `shellcheck`). `memory-bridge.mjs` talks strictly to local `mnemon` storage with deterministic secret filtering and deduplication.
6. **Zero raw credentials:** All configuration examples contain placeholders only; real secrets live exclusively in user environment variables.
