# Security Policy

## Secret Handling

- **Zero raw secrets in config files:** Never paste API keys, OAuth tokens, or bearer credentials into `models.json`, `mcp_config.json`, or `hooks.json`.
- **Environment variables only:** Routes reference credentials strictly by environment variable name (`apiKeyEnv` or `passEnvMap`).
- **Local HTTP bridge:** Remote MCP servers requiring API keys use `tools/env-http-bridge/bridge.mjs` to inject headers/query params at runtime from environment variables.
- **Automated Secret Gate:** `router/quality-gate.mjs` and `tools/common-layer/quality-gate.mjs` scan diffs with `gitleaks` (plus built-in regex fallback) and block external LLM review whenever a potential secret is detected.
- **Redaction:** All logs, progress checkpoints, and error messages pass through `redact.mjs`.

## Antigravity Environment Isolation

- Before spawning any external ACP subprocess, `buildSanitizedEnv()` strips `GOOGLE_*`, `GEMINI_*`, `ANTIGRAVITY_*`, and `CLOUDSDK_*` variables (plus exact token variables).
- Antigravity OAuth tokens (`mcp_oauth_tokens.json`, `ANTIGRAVITY_CSRF_TOKEN`, `GOOGLE_APPLICATION_CREDENTIALS`) are strictly blocked from `passEnvMap` and file/command safety rules.

## Reporting a Vulnerability

This repository is currently private. If you discover a security issue, open a private GitHub Security Advisory or contact the repository owner directly.
