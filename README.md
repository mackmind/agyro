# agyro

**ToS-compliant MCP model router, deterministic safety guardrails, secret-free HTTP bridge, and reusable custom harness kit for Google Antigravity.**

## What's New in v2.3

- **Portable config:** `${HERE}`, `${HOME}`, `${NODE}` interpolation in `models.json` and an optional `models.local.json` overlay.
- **Cooldowns & housekeeping:** `model_unavailable` cooldown (HTTP 404 / retired models), persistent `cooldowns.json`, ledger cache, and `pruneOldRuns` cleanup of old run logs.
- **Resilient REST streaming:** incremental SSE checkpoints, `AbortController` timeout/cancel, one 502/503 retry, and `supportedEfforts` passthrough.
- **Budgets:** multi-provider monthly USD/PLN cost estimates for Gemini, Meta, and DeepSeek families.
- **Tooling & engines:** `test_active` (parallel probe of enabled routes), lightweight Freebuff handshake probe, and Dirac Gemini 4 Helium Tier 1.

## What's Inside

```text
agyro/
├── router/                      # Zero-dependency MCP stdio model router + MCP App GUI
│   ├── server.mjs               # MCP server (delegate_smart_task, quality gate, diff review, usage)
│   ├── config-loader.mjs        # Config loader, route selection, env sanitization, limit classifier
│   ├── acp-client.mjs           # ACP JSON-RPC client with Return-and-Resume & safety rules
│   ├── rest-client.mjs          # OpenAI-compatible streaming REST client
│   ├── diff-reviewer.mjs        # Layer 2 cross-model diff reviewer (anti-echo family exclusion)
│   ├── usage-tracker.mjs        # Local JSONL ledger, cooldowns, optional provider balances
│   ├── mcp-profiles.mjs         # On-demand MCP profile attachment (auto/none/core/lsp/creative/rust/go)
│   ├── quality-gate.mjs         # Standalone Layer 1 deterministic quality gate
│   ├── memory-bridge.mjs        # Standalone gated mnemon memory recall/capture
│   ├── redact.mjs               # Secret redaction helper
│   ├── *-acp-shim.mjs           # Thin ACP shims for Dirac, Freebuff, OpenCode, Vibe
│   ├── models.example.json      # Sanitized example configuration (37 routes, 7 tiers)
│   ├── app.html & ui/           # Interactive MCP App UI panel
│   └── test/                    # Self-tests, v2 regression suite, Bugbot eval harness
├── plugins/
│   ├── harness-guardrails/      # Deterministic PreToolUse safety hook + specialist subagents
│   └── freebuff-bridge/         # One-way Freebuff delegation rules & skill
├── tools/
│   ├── env-http-bridge/         # Secret-free stdio <-> Streamable HTTP MCP bridge
│   ├── git-snapshots/           # Zero-token Git shadow-ref snapshots (refs/agy-checkpoints/*)
│   └── common-layer/            # Shared safety-rules, quality-gate, memory-bridge, redact, sync scripts
├── hooks/                       # Portable SessionStart/PreInvocation hooks (mnemon, ard)
├── agents/                      # Read-only reconnaissance subagent (fast-scout.md)
├── configs/                     # Example mcp_config.json, AGENTS.md, Serena read-only LSP, capability-router
└── skills/                      # Core skills (quality-gate, shared-memory)
```

## Quick Setup

1. **Router config:** Copy `router/models.example.json` → `router/models.json` and fill in your local CLI paths (or keep only the REST routes you use).
2. **Environment variables:** Set only the API keys for the providers you enable (never hardcode secrets):

| Variable | Used by |
|----------|---------|
| `META_API_KEY` | Meta AI (`muse-spark-1.3`, `muse-ember-1.1`) |
| `DEEPSEEK_API_KEY` | DeepSeek Direct / Command Code BYOK |
| `OPENROUTER_API_KEY` | OpenRouter `:free` models & balance lookup |
| `GEMINI_API_KEY` | Optional Dirac ACP Tier 1 (`passEnvMap` only, isolated) |
| `OPENCODE_API_KEY` | Optional OpenCode Zen REST |
| `LONGCAT_API_KEY` | Optional LongCat REST |
| `SILICONFLOW_API_KEY` | Optional SiliconFlow REST |
| `FREELLMAPI_API_KEY` | Optional local FreeLLMAPI daemon |
| `SAFETY_READONLY_DIRS` | Optional comma-separated read-only directories for `safety-rules.mjs` |
| `SMART_ROUTER_AGENTS_DIR` | Optional override for shared `~/.agents` directory |
| `SMART_ROUTER_CONFIG` | Optional override path to `models.json` |
| `MCP_TARGET_URL` | Upstream Streamable HTTP MCP endpoint (`env-http-bridge`) |
| `MCP_QUERY_TOKEN_PARAM` | Query parameter name for token injection (optional) |
| `MCP_QUERY_TOKEN_ENV` | Environment variable holding the query token value (optional) |
| `MCP_AUTH_HEADER_NAME` | Auth header name, e.g. `Authorization` (optional) |
| `MCP_AUTH_ENV` | Environment variable holding the auth header value (optional) |
| `MCP_AUTH_PREFIX` | Prefix for the auth header value, e.g. `Bearer ` (optional) |
| `BRIGHTDATA_API_KEY` | Bright Data API token for `run-brightdata.mjs` |
| `MNEMON_BIN` | Optional executable path override for `mnemon` |

3. **Register in Antigravity:** Merge `configs/mcp_config.example.json` into `~/.gemini/config/mcp_config.json` and `hooks/hooks.example.json` into `~/.gemini/config/hooks.json`, replacing `<home>` with your user home directory.
4. **Optional plugins:** Copy `plugins/harness-guardrails` and/or `plugins/freebuff-bridge` into `~/.gemini/config/plugins/`.

## Verification & Tests

```bash
node router/test/selftest.mjs
node --test router/test/router-v2.test.mjs
node --test plugins/harness-guardrails/test/safety-guard.test.mjs
```

## Compliance & Security

- See [TOS-COMPLIANCE.md](./TOS-COMPLIANCE.md) for Google Antigravity Terms of Service boundaries.
- See [SECURITY.md](./SECURITY.md) for secret handling and redaction guarantees.

## License

MIT — see [LICENSE](./LICENSE).
