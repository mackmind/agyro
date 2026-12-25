# agyro

**ToS-compliant MCP model router, deterministic safety guardrails, secret-free HTTP bridge, and reusable custom harness kit for Google Antigravity.**

## Why agyro?

- **Tiered ACP & OpenAI-compatible REST cascade:** One MCP tool call fans out across a declarative tier chain (`neon`, `helium`, `advanced`, `reviewer`, `coder`, `routine`, `multimodal`) of local ACP agents and OpenAI-compatible REST endpoints. Automatic failover, persistent rate-limit/quota cooldowns, and Return-and-Resume handoffs keep work moving when a provider throttles, exhausts quota, or retires a model.
- **Bilingual EN / PL MCP App GUI (`app.html`):** Manage routes, tiers, usage, and budgets in an interactive panel. It detects the host/system locale automatically (Antigravity host context, router locale, `navigator.language`) and offers a manual override (`Auto / EN / PL`).
- **3-layer Bugbot verification loop:**
  - **Layer 1 - deterministic gate (0 LLM tokens):** `gitleaks` secret scan, linters, and targeted tests run locally before any model is consulted.
  - **Layer 2 - cross-model anti-echo diff review:** a different model family reviews the diff so the implementation model never grades its own blind spots.
  - **Layer 3 - final architect audit:** last-pass review of scope, safety boundaries, and risk.
- **Deterministic `harness-guardrails`:** A `PreToolUse` safety hook enforcing read-only path protection via `SAFETY_READONLY_DIRS`, secret-file guards, destructive-command checks, and ToS boundaries. Zero `auto_approve` bypasses and zero `mcp(*)` bypass rules.
- **Zero-token Git shadow-ref snapshots:** `tools/git-snapshots/` checkpoints the working tree under `refs/agy-checkpoints/*` without spending LLM tokens.
- **Secret-free `env-http-bridge`:** Local stdio <-> Streamable HTTP MCP bridge that injects auth headers and query params at runtime from environment variables only. No raw credentials ever live in config files.

## Architecture

```mermaid
flowchart LR
    AGY["Google Antigravity host"] -->|"MCP stdio (one-way)"| MCP["agyro MCP router<br/>router/server.mjs"]
    MCP -->|"buildSanitizedEnv() strips<br/>GOOGLE_* / GEMINI_* / ANTIGRAVITY_*"| ACP["External ACP agents<br/>vibe, opencode, dirac, perch, freebuff"]
    MCP -->|"apiKeyEnv lookup only<br/>(OpenAI-compatible REST)"| REST["External REST providers<br/>DeepSeek, Meta, OpenRouter, ..."]
    MCP --> L1["Layer 1 local CLI gate<br/>gitleaks + linters + targeted tests<br/>(0 LLM tokens)"]
    MCP --> MEM["Local mnemon memory<br/>gated recall / capture"]
```

Delegation is strictly one-way: Antigravity initiates; neither `agyro` nor any external provider invokes, wraps, or proxies Antigravity (`agy`, `agy -p`, `agy acp`). Results return only as MCP responses on the same stdio session.

## Quantified Benefits (Anonymized Real-World Telemetry)

> These are aggregate local ledger metrics (`usage-ledger.jsonl`). They contain zero private repository names, prompts, file paths, or account identifiers.

- **33.4M+ input tokens & 254K+ output tokens** (**+ 50K+ reasoning tokens**) offloaded across **260 completed delegated runs** (**733 total cascade attempts**).
- **123 Antigravity turns saved** directly by the internal Layer 1+2 quality/review auto-fix micro-loop and the local gated memory bridge.
- **40 transient provider failures absorbed transparently** via automatic failover and cooldowns (**15x** HTTP 429 rate limits, **24x** quota exhaustions, **1x** expired auth) without interrupting the main Antigravity session.
- **~$8.92 total estimated external API cost** across ~33.7M offloaded tokens (`$4.61` Gemini Tier 1 + `$3.51` DeepSeek + `$0.80` Meta, blended with `$0` free-tier routes) - an estimated **>85-95% cost/quota reduction** compared to running full multi-file implementation/review loops on frontier models.
- **0 LLM tokens ($0)** for the Layer 1 deterministic quality gate (`gitleaks` + linters + targeted tests).

## What's New in v2.3

- **Bilingual EN / PL MCP App UI (`app.html`):** auto-detects the host/system locale and adds a manual `Auto / EN / PL` language override.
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
│   ├── app.html & ui/           # Interactive bilingual MCP App UI panel (ui/src/i18n.js: EN / PL)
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
| `AGY_LOCALE` | Optional locale override for MCP App UI auto-detection (e.g. `en`, `pl`; falls back to `LC_ALL`, `LANG`, then system locale) |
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

## Google Antigravity ToS Compliance & Self-Verification

`agyro` is built exclusively on documented Antigravity extension surfaces: local stdio MCP (`mcp_config.json`), the MCP App UI (`SEP-1865`), native plugins (`plugin.json` + `hooks.json`), global rules (`AGENTS.md`), user subagents (`agents/*.md`), and hooks. It never modifies Antigravity binaries, `app.asar`, or internal state databases.

- **Reference document:** [Google Antigravity Additional Terms of Service](https://antigravity.google/terms)
- **Revision verified:** the **December 2026 Section 6 revision**, which clarifies permitted third-party MCP/CLI workflows and isolates enforcement strictly to Antigravity access.
- **Date verified:** **December 2026**. The official terms page does not print a static header date; compliance was recorded against the live text at the URL above in December 2026.

### How to Verify Compliance Yourself

1. **Run the test suites:**
   ```bash
   node router/test/selftest.mjs
   node --test router/test/router-v2.test.mjs
   node --test plugins/harness-guardrails/test/safety-guard.test.mjs
   ```
   These verify env isolation of `ANTIGRAVITY_CSRF_TOKEN`, secret redaction, anti-recursion safeguards, and hard-deny rules on `mcp_oauth_tokens.json` / `app.asar`.
2. **Inspect env isolation:** Open `router/config-loader.mjs` and review `buildSanitizedEnv()` plus the `passEnvMap` guard. Every spawned external subprocess gets a sanitized environment with `GOOGLE_*`, `GEMINI_*`, `ANTIGRAVITY_*`, and `CLOUDSDK_*` stripped, and `passEnvMap` refuses to reference Antigravity/ADC credentials.
3. **Run the secret scan:**
   ```bash
   gitleaks detect --source . --redact
   ```
   `router/test/` contains only synthetic dummy fixtures; there are zero real credentials in the repository.
4. **Read the policies:** See [TOS-COMPLIANCE.md](./TOS-COMPLIANCE.md) for the full 6-principle boundary list and self-verification checklist, and [SECURITY.md](./SECURITY.md) for secret handling and redaction guarantees.

## License

MIT — see [LICENSE](./LICENSE).
