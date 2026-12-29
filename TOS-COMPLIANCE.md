# Google Antigravity Terms of Service Compliance

This document summarizes the architectural compliance boundaries enforced across `agyro`.

## Reference Document & Date

- **Reference document:** [Google Antigravity Additional Terms of Service](https://antigravity.google/terms)
- **Revision verified:** **December 2026 Section 6 revision**, which clarifies permitted third-party MCP/CLI workflows and isolates enforcement strictly to Antigravity access.
- **Verification date:** **December 2026**. The official terms page does not print a static header date, so this repository records the verification date explicitly instead of quoting a page date.

## Core Principles

1. **Official surfaces only:** Every integration uses documented Antigravity extension points: local stdio MCP (`mcp_config.json`), MCP App UI (`SEP-1865`), native plugins (`plugin.json` + `hooks.json`), global rules (`AGENTS.md`), and user subagents (`agents/*.md`). Zero modifications to Antigravity binaries, `app.asar`, or internal state databases.
2. **One-way delegation:** Antigravity initiates; external MCP servers and CLI agents execute using the user's own keys/sessions. No external tool invokes `agy`, wraps the Antigravity CLI, or exposes third-party models as an Antigravity/Gemini backend.
3. **Strict credential isolation:** `buildSanitizedEnv()` in `router/config-loader.mjs` strips `GOOGLE_*`, `GEMINI_*`, `ANTIGRAVITY_*`, `CLOUDSDK_*`, `GOOGLE_API_KEY`, `GEMINI_API_KEY`, `GOOGLE_APPLICATION_CREDENTIALS`, and `ANTIGRAVITY_CSRF_TOKEN` before spawning any external subprocess. `passEnvMap` enforces a hard block on `ANTIGRAVITY_*` and `GOOGLE_APPLICATION_CREDENTIALS`.
4. **No auto-approve bypasses:** Neither `harness-guardrails` nor `hooks/` ever emit `auto_approve` or add `mcp(*)` bypass rules. Antigravity's native approval gating stays intact.
5. **Local-only quality & memory tools:** Layer 1 `quality-gate.mjs` runs deterministic local CLIs (`gitleaks`, `ruff`, `pyright`, `biome`, `ohmyrust`, `ohmygo`, `PSScriptAnalyzer`, `shellcheck`). `memory-bridge.mjs` talks strictly to local `mnemon` storage with deterministic secret filtering and deduplication.
6. **Zero raw credentials:** All configuration examples contain placeholders only; real secrets live exclusively in user environment variables.

## Optional Google AI Pro Service Boundaries

Every Google AI Pro capability in `agyro` is optional, degrades cleanly to standalone routes when absent, and enforces strict API/CLI isolation:

- **Gemini Batch API & Context Caching:** Calls only official `generativelanguage.googleapis.com/v1beta` REST endpoints (`:batchGenerateContent` and `cachedContents`) authenticated with `x-goog-api-key` from the user's `GEMINI_API_KEY`. Enforces a pre-flight budget guard against the combined monthly Google credits cap, bounds cache TTL (`<= 2h` / `7200s`), and performs zero OAuth token extraction.
- **Unmodified Gemini CLI:** Invokes only the official Apache-2.0 `gemini` binary in read-only mode (`-p ... --output-format json`, `windowsHide: true`) with a sanitized environment (`buildSanitizedEnv()` plus an explicit fuse deleting `ANTIGRAVITY_*` and `GOOGLE_APPLICATION_CREDENTIALS`), zero `oauth_creds.json` reads, and a rolling 24h call cap (`1200/24h`).
- **Google Colab Pro:** Zero headless scraping, session hijacking, or unofficial browser automation. Interactive GPU notebooks are strictly guided to official `colab-mcp` (`open_colab_browser_connection`) paired with local manual CCU ledger tracking (`180/mo` CCU cap).
- **Google Jules:** Intentionally excluded — Jules shuts down permanently on December 31, 2026 (unified into Antigravity).

## v3.0 Telemetry, Isolation & Resilience Boundaries

- **Optional OpenTelemetry GenAI Exporter (`router/otel-exporter.mjs`):** Strictly opt-in via `AGYRO_OTLP_ENDPOINT` (disabled by default, 3 s timeout, fail-open). Emits standard GenAI token/latency/status attributes only — **never** prompt bodies, diffs, or API keys.
- **Local Worktree & Snapshot Isolation (`router/worktree-manager.mjs`):** Runs purely local `git worktree` / `refs/` operations with zero network egress and zero Antigravity state access.
- **SiliconFlow Balance Probe (`router/usage-tracker.mjs`):** When deprecated `GET /v1/user/info` returns HTTP 410, performs a cached (30 min) `max_tokens: 1` probe to `api.siliconflow.com/v1/chat/completions` using `SILICONFLOW_API_KEY` only (no Google credentials).
- **Graceful Process Tree Cleanup (`router/acp-client.mjs` + shims):** Sends `session/cancel` + `stdin.end()` before force-killing only the spawned child PID tree (`taskkill /PID /T /F` on Windows).

## v3.2 SOTA, Concurrency & Built-in Mode Integration Boundaries

- **Strictly one-way Antigravity mode integrations (`skills/agyro-workflows/SKILL.md`):** Recipes for `run_workflow`, `/boost`, `/swarm` (`Swarm Board`), `/teamwork`, `/goal`, and `/schedule` invoke `agyro` strictly from official Antigravity sessions/workflows via documented MCP stdio (`call_tool`). `agyro` never invokes `agy`, never writes to internal Antigravity or Swarm UI state databases, and never emits `auto_approve` or `mcp(*)` rules.
- **Fast-Apply REST Patching (`router/patch-applier.mjs`) & Safe Verify Runner (`router/verify-runner.mjs`):** Enforces strict `cwd` containment, `blockedWritePaths`, `safety-rules.mjs` predicates, zero shell metacharacters, and `shell: false` allowlisted test/lint subcommands only (blocks `node -e` and chaining).
- **Cross-Process Engine Leasing (`router/engine-lease.mjs`) & Tournament (`router/tournament-runner.mjs`):** Uses purely local lockfiles under `runs/locks/` and detached local `git worktree` directories with `buildSanitizedEnv()` on every candidate subprocess.
- **Adversarial Red-Team Review (`router/diff-reviewer.mjs`):** Runs 2 distinct non-author model families strictly in read-only mode after the mandatory Secret Gate.
- **SessionStart Status Hook (`hooks/agyro-status-hook.mjs`):** Zero-network, fail-open local read of `runs/usage-summary.json` and `runs/circuit-breakers.json`.

## Self-Verification Checklist

Run these commands from the repository root. Every check is local.

### 1. Test suites

```bash
node router/test/selftest.mjs
node --test router/test/router-v2.test.mjs
node --test plugins/harness-guardrails/test/safety-guard.test.mjs
```

- `selftest.mjs` exercises limit classification, secret redaction, REST streaming, cascade handoff, checkpoints, ACP limit detection, and the tool schema.
- `router-v2.test.mjs` covers env isolation (`ANTIGRAVITY_CSRF_TOKEN` never reaches external subprocesses), secret redaction, config validation, ledger/cooldown behavior, and anti-recursion paths.
- `safety-guard.test.mjs` covers hard-deny on `mcp_oauth_tokens.json` and `app.asar`, protected read-only directories (`SAFETY_READONLY_DIRS`), secret-file `force_ask`, and destructive-command guards.

### 2. Secret scan

```bash
gitleaks detect --source . --redact
```

`router/test/` contains only synthetic dummy fixtures; there are zero real credentials in the repository.

### 3. Grep checks (negative invariants)

```bash
# No auto_approve emission in code, hooks, or configs (docs prose excluded)
rg -n "auto_approve" router plugins hooks tools configs --glob "!*.md"
# Expected: no matches.

# No wrappers invoking the Antigravity CLI
rg -n "agy\s+-p|agy\s+acp" router plugins hooks tools configs --glob "!*.md"
# Expected: no matches.

# mcp_oauth_tokens.json appears only in deny-lists and deny test fixtures, never as a read target
rg -n "mcp_oauth_tokens" router plugins hooks tools configs --glob "!*.md"
# Expected: only deny-list markers (router/acp-client.mjs TOS_READ_MARKERS,
# tools/common-layer/safety-rules.mjs TOS_MARKERS) and the deny fixture in
# plugins/harness-guardrails/test/safety-guard.test.mjs.

# No direct reads of OAuth/runtime state
rg -n "mcp_oauth_tokens.*read|readFile.*mcp_oauth_tokens" router tools plugins hooks --glob "!*.md"
# Expected: no matches.
```

If `rg` is unavailable, `git grep -n "<pattern>" -- router plugins hooks tools configs` produces equivalent results.
