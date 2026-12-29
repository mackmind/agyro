<p align="center"><img src="./assets/agyro-icon.png" alt="agyro emblem" width="220" /></p>

# agyro

> **Drive a multi-provider agent team directly from Antigravity, making the best use of your Gemini Plan while ensuring full ToS compliance.**

**ToS-compliant MCP model router, deterministic safety guardrails, secret-free HTTP bridge, and reusable custom harness kit for Google Antigravity.**

## Why agyro?

- **Tiered ACP & OpenAI-compatible REST cascade:** One MCP tool call fans out across a declarative 7-tier chain (`neon`, `helium`, `advanced`, `reviewer`, `coder`, `routine`, `multimodal`) spanning **37 pre-configured routes** across local ACP agents and OpenAI-compatible REST endpoints. Automatic failover, persistent cooldowns, and Return-and-Resume handoffs keep work moving when a provider throttles, exhausts quota, or retires a model.
- **Bilingual EN / PL MCP App GUI (`app.html`):** Manage routes, tiers, usage, budgets, and provider keys in an interactive panel. It auto-detects host/system locale (`Auto / EN / PL`) and includes an **API Keys** menu with one-click links to every provider's key portal.
- **3-layer Bugbot verification loop:**
  - **Layer 1 - deterministic gate (0 LLM tokens):** `gitleaks` secret scan, auto-detected linters, and targeted tests run locally before any external model is consulted.
  - **Layer 2 - cross-model anti-echo diff review:** a different model family reviews the diff so the implementation model never grades its own blind spots.
  - **Layer 3 - final architect audit:** last-pass review of scope, safety boundaries, and risk in Antigravity.
- **Deterministic `harness-guardrails`:** A `PreToolUse` safety hook enforcing read-only path protection via `SAFETY_READONLY_DIRS`, secret-file guards, destructive-command checks, and ToS boundaries. Zero `auto_approve` bypasses and zero `mcp(*)` bypass rules.
- **Zero-token Git shadow-ref snapshots:** `tools/git-snapshots/` checkpoints the working tree under `refs/agy-checkpoints/*` without spending LLM tokens.
- **Secret-free `env-http-bridge`:** Local stdio <-> Streamable HTTP MCP bridge that injects auth headers and query params at runtime from environment variables only. No raw credentials ever live in config files.

## Architecture

```mermaid
flowchart LR
  AGY["Google Antigravity Host"] -->|"MCP stdio one-way"| MCP["agyro MCP Router"]
  MCP -->|"Sanitized env"| ACP["External ACP Agents"]
  MCP -->|"apiKeyEnv only"| REST["OpenAI-Compatible REST"]
  MCP -->|"0 LLM tokens"| L1["Layer 1 Local CLI Gate"]
  MCP -->|"Gated local recall"| MEM["Local mnemon Memory"]
```

| Node | Component | Role & Isolation Boundary |
|------|-----------|---------------------------|
| **agyro MCP Router** | `router/server.mjs` | Exposes `delegate_smart_task`, `get_router_capabilities`, quality gate, diff review, usage reporting, and the `app.html` MCP App UI over stdio. |
| **External ACP Agents** | `router/acp-client.mjs` + `*-acp-shim.mjs` | Spawns `commandcode`, `perch`, `freebuff`, `vibe`, `opencode`, and `dirac` through `buildSanitizedEnv()`, which strips `GOOGLE_*`, `GEMINI_*`, `ANTIGRAVITY_*`, and `CLOUDSDK_*` before launch. |
| **OpenAI-Compatible REST** | `router/rest-client.mjs` | Streams chat completions via `apiKeyEnv` lookup only (never raw keys) across Meta AI, DeepSeek, OpenRouter, OpenCode Zen, LongCat, SiliconFlow, and FreeLLMAPI. |
| **Layer 1 Local CLI Gate** | `router/quality-gate.mjs` | Runs `gitleaks`, language linters, and targeted tests locally using **0 LLM tokens** before external review. |
| **Local mnemon Memory** | `router/memory-bridge.mjs` | Performs gated local recall and secret-filtered, deduplicated insight capture against local `mnemon` storage. |

Delegation is strictly one-way: Antigravity initiates; neither `agyro` nor any external provider invokes, wraps, or proxies Antigravity (`agy`, `agy -p`, `agy acp`). Results return only as MCP responses on the same stdio session.

## Tier Cascade & Optional Pro Routing Graph

```mermaid
flowchart LR
  AGY["Antigravity Agent"] -->|"1. Inspect live headroom"| CAP["get_router_capabilities"]
  CAP --> NEON["neon (Dirac)"]
  NEON --> HELIUM["helium (Dirac)"]
  HELIUM --> ADV["advanced"]
  ADV --> REV["reviewer (W2)"]
  REV --> CODER["coder"]
  CODER --> ROUTINE["routine"]
  MM["multimodal"] --> CODER
  CAP -.->|"Optional Pro lanes"| BATCH["Gemini Batch 50pct off"]
  CAP -.->|"Optional Pro lanes"| CACHE["Context Cache 20x cheaper"]
  CAP -.->|"Optional Pro lanes"| GCLI["Gemini CLI 24h cap"]
  CAP -.->|"Optional Pro lanes"| COLAB["Colab MCP 200 CCU cap"]
```

- **Self-Describing Capabilities (`get_router_capabilities` + `agyro://capabilities`):** Agents query live route health, active cooldowns, plan-limit headroom, and workload recommendations automatically without user hand-holding.
- **Health-Aware Pre-Flight Routing:** Skips routes with unset REST keys or unavailable ACP engines, and automatically demotes degraded routes with `3+` consecutive failures (or `< 25%` 24h OK rate across `>= 4` calls).
- **Hard Plan-Limit Guardrails (`planLimits`):** Enforces a `$10/mo` Google credits cap (covering interactive calls, 50%-discounted batch jobs, and context cache), a `1200/24h` Gemini CLI rolling cap (safety buffer under 1,500/day), and a `180/mo` Colab CCU cap (safety buffer under 200 CCU).
- **Zero-Pro Standalone Guarantee:** Works at 100% capacity with zero Google AI Pro subscription or optional CLIs — optional lanes activate only when their keys or binaries are present and fall back seamlessly otherwise.
- **Google Jules Note:** Intentionally excluded — Jules entered read-only mode in November 2026 and shuts down permanently on **December 31, 2026** (unified into Antigravity).

## Supported Models & Tiers

`router/models.example.json` ships with **7 tiers** and **37 pre-configured routes** (you only need to keep enabled the routes for providers whose API keys or local CLIs you have configured):

### Tier Cascade

| Tier | Purpose | Fallback Target |
|------|---------|-----------------|
| `neon` | Gemini 4 Neon via Dirac AST/SQLite + hash-edits (Tier 1, no MCP) | `helium` |
| `helium` | Gemini 4 Helium via Dirac AST/SQLite + hash-edits (Tier 1, no MCP) | `advanced` |
| `advanced` | Multi-file complex engineering, hard debugging, 1M-4M context | `reviewer` |
| `reviewer` | Cross-model Bugbot Layer 2 diff review (auto-excludes author family) | `coder` |
| `coder` | Default daily implementation, refactoring, tests, and bug fixes | `routine` |
| `routine` | Lightweight/free tasks, boilerplate, short transforms, memory checks | `null` |
| `multimodal` | UI screenshots, diagrams, and visual bugs (auto-selected on `image_paths`) | `coder` |

> **Dirac Gemini 4 Helium / Neon & Google AI Credits:** The `dirac` engine integrates cleanly with **Google AI Pro / Google Developer Program** monthly GenAI credits (`$10/mo`) using an isolated `GEMINI_API_KEY` mapped through `passEnvMap` (`DIRAC_API_KEY`), paired with a built-in **`$10/mo` soft-cap budget guard** (`warnAtPct: 80`, `softBlockAtPct: 100`) in `models.example.json`.

### Pre-Configured Routes (37 Total)

| Provider / Engine | Models Included (Route IDs) | Tiers | Auth / Key |
|-------------------|-----------------------------|-------|------------|
| <img src="./assets/logos/google-gemini.svg" width="16" height="16" alt="" /> **Dirac ACP** (4) | `gemini-4-helium` (`dirac-gemini-4-helium`), `gemini-4-neon` (`dirac-gemini-4-neon`), `gemini-4-argon` (`dirac-gemini-4-argon`, off), `gemini-4-carbon` (`dirac-gemini-4-carbon`, off) | `helium`, `neon`, `advanced` | `GEMINI_API_KEY` via `passEnvMap` (`DIRAC_API_KEY`, isolated) |
| <img src="./assets/logos/opencode.svg" width="16" height="16" alt="" /> **OpenCode ACP** (7) | `opencode/nemotron-3.5-super-vl-free`, `opencode/hy4-flash-free`, `opencode/deepseek-v4.1-flash-free`, `opencode/muse-ember-1.1-free`, `opencode/mimo-v2.6-flash-free`, `opencode/flint-v1.1-free`, `opencode/iceman-free` (`stealth`) | `advanced`, `reviewer`, `coder`, `routine`, `multimodal` | OpenCode CLI (`OPENCODE_ACP_BIN`) |
| <img src="./assets/logos/opencode.svg" width="16" height="16" alt="" /> <img src="./assets/logos/nvidia.svg" width="16" height="16" alt="" /> **OpenCode Zen REST** (1) | `nemotron-3.5-lightning-free` (`zen-rest-nemotron-3.5-lightning-free`, off) | `routine` | `OPENCODE_API_KEY` |
| <img src="./assets/logos/commandcode.svg" width="16" height="16" alt="" /> **Command Code ACP** (5) | `deepseek-direct/deepseek-flash` (`acp-deepseek-v4.1-flash`), `meta-ai/muse-spark-1.3` (`acp-muse-spark-1.3`), `meta-ai/muse-ember-1.1` (`acp-muse-ember-1.1`), `openrouter-byok/openrouter/free` (`acp-openrouter-free`), `longcat/longcat-2.5-preview` (`acp-longcat-2.5`, off) | `advanced`, `coder`, `routine` | Command Code CLI + BYOK env keys |
| <img src="./assets/logos/perch.svg" width="16" height="16" alt="" /> **Perch ACP** (3) | `pro` (`perch-roost-pro`, Roost Pro 1M), `deepseek-v4.1-flash-1017` (`perch-deepseek-v4.1-flash`), `standard` (`perch-roost`, off) | `advanced`, `coder` | Perch CLI (`PERCH_BIN`) |
| <img src="./assets/logos/freebuff.svg" width="16" height="16" alt="" /> **Freebuff ACP** (1) | `deepseek-v4.1-flash-high` (`acp-freebuff`) | `coder` | Freebuff CLI (`FREEBUFF_MCP_CLI`) |
| <img src="./assets/logos/mistral.svg" width="16" height="16" alt="" /> <img src="./assets/logos/zai-glm.svg" width="16" height="16" alt="" /> **Mistral Vibe ACP** (5) | `zai-glm-5-3` (`vibe-glm-5.3`, off), `zai-glm-5-3-flash` (`vibe-glm-5.3-flash`, off), `mistral-large-4-0` (`vibe-mistral-large-4`, off), `mistral-medium-latest` (`vibe-mistral-medium-3.5`, off), `deepseek-v4-1-flash-1017` (`vibe-deepseek-v4.1-flash`, off) | `advanced`, `reviewer`, `coder`, `multimodal` | Mistral Vibe CLI (`VIBE_ACP_BIN`) |
| <img src="./assets/logos/meta.svg" width="16" height="16" alt="" /> **Meta AI REST** (2) | `muse-spark-1.3` (`rest-muse-spark-1.3`), `muse-ember-1.1` (`rest-muse-ember-1.1`) | `advanced`, `reviewer`, `coder` | `META_API_KEY` |
| <img src="./assets/logos/deepseek.svg" width="16" height="16" alt="" /> **DeepSeek Direct REST** (1) | `deepseek-flash` (`rest-deepseek-v4.1-flash`) | `reviewer`, `coder` | `DEEPSEEK_API_KEY` |
| <img src="./assets/logos/openrouter.svg" width="16" height="16" alt="" /> <img src="./assets/logos/nvidia.svg" width="16" height="16" alt="" /> **OpenRouter REST** (4) | `nvidia/nemotron-3.5-super-vl:free` (`rest-openrouter-nemotron-3.5-super-vl-free`), `nvidia/nemotron-3.5-lightning:free` (`rest-openrouter-nemotron-3.5-lightning-free`), `nvidia/nemotron-nano-omni-30b-a3b-reasoning:free` (`rest-openrouter-nemotron-nano-omni-free`), `openrouter/free` (`rest-openrouter-free`) | `reviewer`, `routine`, `multimodal` | `OPENROUTER_API_KEY` |
| <img src="./assets/logos/longcat.svg" width="16" height="16" alt="" /> **LongCat REST** (1) | `LongCat-2.5-Preview` (`rest-longcat-2.5`, off) | `advanced`, `reviewer` | `LONGCAT_API_KEY` |
| <img src="./assets/logos/siliconflow.svg" width="16" height="16" alt="" /> **SiliconFlow REST** (1) | `deepseek-ai/DeepSeek-V4.1-Flash` (`rest-siliconflow-deepseek-v4.1-flash`, off) | `coder` | `SILICONFLOW_API_KEY` |
| **FreeLLMAPI Local REST** (2) | `fusion` (`freellmapi-fusion`, off), `auto` (`freellmapi-auto`, off) | Cascade / alias | `FREELLMAPI_API_KEY` (`127.0.0.1:31415`) |

### Optional Google AI Pro Lanes

| Service / Lane | Purpose & Guardrail | Auth / Surface |
|----------------|---------------------|----------------|
| <img src="./assets/logos/google-gemini.svg" width="16" height="16" alt="" /> **Gemini Batch, Context Cache & CLI** | 50%-discounted `:batchGenerateContent`, TTL-bounded (`<= 2h`) `cachedContents`, and read-only `gemini` CLI (`1200/24h` rolling cap, `$10/mo` combined credits cap) | `GEMINI_API_KEY` (`x-goog-api-key`) / unmodified `gemini` binary |
| <img src="./assets/logos/colab.svg" width="16" height="16" alt="" /> **Google Colab Pro** | Interactive GPU notebook guidance via official `colab-mcp` plus local manual CCU ledger accounting (`180/mo` CCU cap) | Official `colab-mcp` (`open_colab_browser_connection`) |

## Quantified Benefits (Anonymized Real-World Telemetry)

<p align="center"><img src="./assets/benefits-chart.svg" alt="agyro cost and quota comparison chart" width="760" /></p>

> Aggregate local ledger telemetry (`usage-ledger.jsonl`). Contains zero private repository names, prompts, file paths, or account identifiers.

| Metric | Observed Result | Comparison / Notes |
|--------|-----------------|--------------------|
| **Antigravity Plan Quota Preserved** | **~383 agent turns** saved | `260` completed external delegated runs + `123` internal Layer 1+2 Bugbot/memory auto-fix turns kept out of native Antigravity quota |
| **Offloaded Token Volume** | **33.43M input + 0.254M output + 0.050M reasoning** | Across `733` cascade attempts |
| **Actual Blended External Spend** | **~$8.92** | `$4.61` Gemini Tier 1 + `$3.51` DeepSeek + `$0.80` Meta + `$0` free-tier routes |
| **Gemini 4 Helium API Equiv. (Un-cached)** | **~$52.43** (`$1.50/1M` in, `$7.50/1M` out+reasoning) | **~$43.51 saved (~83% cost reduction)** |
| **Gemini 4 Helium API Equiv. (70% Cached)** | **~$19.09** (`$0.5025/1M` blended input, `$0.075/1M` cached) | **~$10.17 saved (~53% cost reduction)** while preserving native Antigravity quota |
| **Gemini 4 Neon API Equiv. (Un-cached)** | **~$104.85** (`$3.00/1M` in, `$15.00/1M` out+reasoning) | **~$95.93 saved (~91.5% cost reduction)** |
| **Resilience & Failover** | **40 transient failures absorbed** | `15x` HTTP 429 rate limits, `24x` quota exhaustions, `1x` expired auth handled via automatic cascade cooldowns |
| **Layer 1 Guardrails** | **$0 / 0 LLM tokens** | Deterministic `gitleaks` + linters + targeted tests before external review |

## Installation & Releases

- **Step-by-step setup:** Follow **[INSTALL.md](./INSTALL.md)** for full prerequisites, environment variable setup, and Antigravity registration.
- **Zero-dependency installers:**
  - **Windows (PowerShell):** `scripts/install.ps1` (`-InstallDir`, `-WithPlugins`, `-MergeMcp`)
  - **macOS / Linux (Bash):** `scripts/install.sh` (`--install-dir`, `--with-plugins`, `--merge-mcp`)
- **In-panel API Keys menu:** Open the `agyro` MCP App panel in Antigravity and use the **API Keys** menu for one-click links to every provider's key portal.
- **Native Antigravity plugin:** `plugins/agyro/` provides `plugin.json`, a user-facing start page, and an example MCP config; install it with `-WithPlugins` / `--with-plugins` (the installer generates `plugins/agyro/mcp_config.json` automatically).
- **Pre-packaged archives:** Download tagged releases from **[GitHub Releases (`v3.2.0`)](https://github.com/mackmind/agyro/releases/tag/v3.2.0)**.

## What's New in v3.2

### v3.2.0

- **Bugfix hardening (`K-1`..`K-7`):** fixed `worktree-manager` <-> `server.mjs` contract (including untracked files in worktree diffs, serialized per-repo `git apply` mutex, and clean removal), tier-bucket-preserving EWMA/bandit ranking, full `task-classifier` inputs (`cwd`, `allowEdits`, `goalMode`), untracked file scanning in snapshot-scoped Bugbot W1/W2, `stdin.pipe` EOF propagation across ACP shims, `capabilities.mjs` preflight parity, `HALF_OPEN` probe locking (`acquireProbe`/`releaseProbe`), sequential W2 caching, and `asyncTasks` TTL cleanup.
- **Performance & multi-agent concurrency (`O-1`..`O-6`):** in-task ACP session reuse across Bugbot W1/W2 auto-fix (`keepAlive`), async parallel `runQualityGateAsync`, `mtime`-cached `loadConfig` + stale-while-revalidate balance lookups, lean `structuredContent` (Context Diet), task-kind/off-peak-aware EWMA, and cross-process engine slot leasing (`engine-lease.mjs`, `PERCH_SKIP_GLOBAL_SETTINGS=1`).
- **Fast-Apply REST patch engine (`patch-applier.mjs`, `rest_apply_edits: true`):** 3-tier `SEARCH/REPLACE` patching with strict `cwd` containment, `safety-rules.mjs` checks, and Bugbot W1+W2 verification on fast REST routes.
- **Best-of-N Worktree Tournament (`tournament-runner.mjs`, `mode: "tournament"`):** runs distinct model families concurrently in isolated worktrees, gates each with Layer 1 + optional allowlisted `verify_command`, and picks the winner via a cross-family pairwise judge.
- **1-hop symbol graph & symbol-anchored slicing (`symbol-graph.mjs`, `context-pack.mjs`):** compacts neighboring local import signatures (`<= 4 KB`) and keeps `±40` lines around query identifiers when trimming large files.
- **Contextual Thompson Sampling Bandit (`bandit-router.mjs`):** discounted Beta-Bernoulli contextual routing (`routing.strategy: "bandit" | "adaptive" | "static"`) preventing route starvation.
- **Safe allowlisted `verify-runner.mjs`:** executes approved test/lint commands (`node --test`, `pytest`, `cargo test`, `go test`, `dotnet test`) with `shell: false` inside the Layer 1 auto-fix loop.
- **Adversarial Red-Team review (`review_mode: "adversarial"`):** runs 2 distinct non-author model families in parallel to challenge diffs for `/boost` and `/teamwork`.
- **Bi-temporal memory hygiene (`memory-bridge.mjs`):** tags saved insights with `<repo>@<sha>` + `files:` metadata and flags missing referenced paths as `[verify-if-current]`.
- **Built-in Antigravity mode integrations (`SOTA-6` + `skills/agyro-workflows/`):** MCP `annotations`, `outputSchema`, `resources/subscribe`, `response_format: "json"`, `isolation: "worktree_patch"`, `caller_tag`, `compact_board_card` for Swarm Board (`Alt+S`), and fast zero-network `hooks/agyro-status-hook.mjs`.

### v3.0

- **3-state Circuit Breaker & shared provider pools (`circuit-breaker.mjs`):** `CLOSED`/`OPEN`/`HALF_OPEN` per route and shared free pool (`pool:opencode-free`, `pool:openrouter-free`), with legacy `cooldowns.json` auto-migration.
- **Adaptive EWMA routing (`routing.strategy = "adaptive"`):** ranks routes with `>= 5` samples by recency-weighted OK rate, latency, and W1 pass rate while preserving static order below threshold.
- **Deterministic zero-LLM task classifier (`task-classifier.mjs`):** picks optimal tier when `tier === "auto"` in `< 1 ms`.
- **Isolated git worktrees (`worktree-manager.mjs`):** opt-in `isolation: "worktree"` and `rollback_on_fail: true` for ACP edits.
- **Snapshot-scoped Bugbot W1+W2:** diffs and lints only the task's delta against the pre-edit snapshot ref.
- **MCP async tasks, progress & cancellation:** `async: true`, `get_task_status`, `cancel_task`, `notifications/progress`, and real `notifications/cancelled` abort propagation.
- **Optional OTel GenAI tracing (`otel-exporter.mjs`):** strictly opt-in via `AGYRO_OTLP_ENDPOINT` (default off, zero secrets/prompt bodies).
- **SiliconFlow `410 -> 402` smart probe:** detects insufficient credits via a minimal chat probe when deprecated `/v1/user/info` returns HTTP 410.

### v2.4.1

- **Proactive limits (v2.4.1):** HTTP `200` `remaining=0` proactive cooldowns, non-blocking pre-flight balance gating (DeepSeek / SiliconFlow / OpenRouter), OpenRouter `:free` rolling RPM/RPD guardrail (`20 RPM`, `50 RPD` auto-raised to `1000 RPD` at `$10+` credits), and clean SiliconFlow `HTTP 410` deprecation reporting.
- **v2.4 foundations:** self-describing capabilities (`get_router_capabilities` + `agyro://capabilities`), health-aware pre-flight routing, optional Google AI Pro lanes with hard guardrails (`plan-guardrails.mjs`, `gemini-pro-tools.mjs`), and visual comparison/provider branding (`assets/benefits-chart.svg`, 14 logos).

## What's Inside

```text
agyro/
├── INSTALL.md                   # Step-by-step installation, env vars, and verification guide
├── assets/                      # Project emblems (agyro-icon.*), benefits-chart.svg, and logos/
│   ├── benefits-chart.svg       # Cost & quota comparison chart embedded in README
│   └── logos/                   # 14 provider & harness SVG logos for route tables
├── scripts/
│   ├── install.ps1              # Zero-dependency Windows PowerShell installer
│   └── install.sh               # Zero-dependency macOS/Linux Bash installer
├── router/                      # Zero-dependency MCP stdio model router + MCP App GUI
│   ├── server.mjs               # MCP server (delegate_smart_task, capabilities, quality gate, diff review, usage)
│   ├── config-loader.mjs        # Config loader, route selection, env sanitization, limit classifier
│   ├── capabilities.mjs         # Live capabilities & routing matrix report (get_router_capabilities)
│   ├── plan-guardrails.mjs      # Local ledger guardrails ($10/mo Google credits, 1200/24h CLI, 180/mo Colab CCU)
│   ├── gemini-pro-tools.mjs     # Optional Gemini Batch, Context Cache, read-only CLI, and Colab CCU helpers
│   ├── acp-client.mjs           # ACP JSON-RPC client with Return-and-Resume & safety rules
│   ├── rest-client.mjs          # OpenAI-compatible streaming REST client
│   ├── diff-reviewer.mjs        # Layer 2 cross-model diff reviewer (anti-echo family exclusion)
│   ├── usage-tracker.mjs        # Local JSONL ledger, cooldowns, optional provider balances
│   ├── mcp-profiles.mjs         # On-demand MCP profile attachment (auto/none/core/lsp/creative/rust/go)
│   ├── quality-gate.mjs         # Standalone Layer 1 deterministic quality gate
│   ├── memory-bridge.mjs        # Standalone gated mnemon memory recall/capture
│   ├── redact.mjs               # Secret redaction helper
│   ├── bandit-router.mjs        # Contextual Thompson Sampling bandit routing
│   ├── circuit-breaker.mjs      # 3-state circuit breakers & shared provider pools
│   ├── context-pack.mjs         # Zero-dependency context compression & handoff compaction
│   ├── engine-lease.mjs         # Cross-process engine slot leasing
│   ├── otel-exporter.mjs        # Optional opt-in OpenTelemetry GenAI tracing
│   ├── patch-applier.mjs        # Fast-Apply REST SEARCH/REPLACE patching
│   ├── response-cache.mjs       # Cached response & balance lookups
│   ├── symbol-graph.mjs         # 1-hop symbol graph & symbol-anchored slicing
│   ├── task-classifier.mjs      # Deterministic zero-LLM task classifier
│   ├── tournament-runner.mjs    # Best-of-N worktree tournaments
│   ├── verify-runner.mjs        # Allowlisted safe verify command runner
│   ├── worktree-manager.mjs     # Isolated git worktrees & rollback safety
│   ├── *-acp-shim.mjs           # Thin ACP shims for Dirac, Freebuff, OpenCode, Vibe
│   ├── models.example.json      # Sanitized example configuration (37 routes, 7 tiers)
│   ├── app.html & ui/           # Interactive bilingual MCP App UI panel (ui/src/i18n.js: EN / PL)
│   └── test/                    # Self-tests, v2/v3/v3.2 suites, circuit breaker, context pack, Pro capabilities, Bugbot eval harness
├── plugins/
│   ├── agyro/                   # Native Antigravity plugin: plugin.json, README.md, mcp_config.example.json, assets/logo.svg
│   ├── harness-guardrails/      # Deterministic PreToolUse safety hook + specialist subagents
│   └── freebuff-bridge/         # One-way Freebuff delegation rules & skill
├── tools/
│   ├── env-http-bridge/         # Secret-free stdio <-> Streamable HTTP MCP bridge
│   ├── git-snapshots/           # Zero-token Git shadow-ref snapshots (refs/agy-checkpoints/*)
│   └── common-layer/            # Shared safety-rules, quality-gate, memory-bridge, redact, sync scripts
├── hooks/                       # Portable SessionStart/PreInvocation hooks (agyro-status-hook.mjs, mnemon, ard)
├── agents/                      # Read-only reconnaissance subagent (fast-scout.md)
├── configs/                     # Example mcp_config.json, AGENTS.md, Serena read-only LSP, capability-router
└── skills/                      # Core skills (agyro-workflows, quality-gate, shared-memory)
```

## Quick Setup & Environment Variables

1. **Install & initialize config:** Run `.\scripts\install.ps1 -MergeMcp` (Windows) or `./scripts/install.sh --merge-mcp` (macOS/Linux), or follow **[INSTALL.md](./INSTALL.md)**.
2. **Environment variables:** Set only the variables for providers and features you enable (never hardcode secrets):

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
| `AGY_LOCALE` | Optional locale override for MCP App UI auto-detection (`en`, `pl`; falls back to `LC_ALL`, `LANG`, then system locale) |
| `SMART_ROUTER_AGENTS_DIR` | Optional override for shared `~/.agents` directory |
| `SMART_ROUTER_CONFIG` | Optional override path to `models.json` |
| `AGYRO_CONFIG` | Optional override path to `models.json` (plugin entry; falls back to `SMART_ROUTER_CONFIG`) |
| `AGYRO_AGENTS_DIR` | Optional override for shared `~/.agents` directory (falls back to `SMART_ROUTER_AGENTS_DIR`) |
| `AGYRO_OTLP_ENDPOINT` | Optional opt-in OTLP endpoint for OpenTelemetry GenAI tracing (disabled by default) |
| `MCP_TARGET_URL` | Upstream Streamable HTTP MCP endpoint (`env-http-bridge`) |
| `MCP_QUERY_TOKEN_PARAM` | Query parameter name for token injection (optional) |
| `MCP_QUERY_TOKEN_ENV` | Environment variable holding the query token value (optional) |
| `MCP_AUTH_HEADER_NAME` | Auth header name, e.g. `Authorization` (optional) |
| `MCP_AUTH_ENV` | Environment variable holding the auth header value (optional) |
| `MCP_AUTH_PREFIX` | Prefix for the auth header value, e.g. `Bearer ` (optional) |
| `BRIGHTDATA_API_KEY` | Bright Data API token for `run-brightdata.mjs` |
| `MNEMON_BIN` | Optional executable path override for `mnemon` |

3. **Register in Antigravity:** Use `-MergeMcp` / `--merge-mcp` in the installer, or merge `configs/mcp_config.example.json` into `~/.gemini/config/mcp_config.json` and `hooks/hooks.example.json` into `~/.gemini/config/hooks.json`, replacing `<home>` with your user home directory.
4. **Optional plugins:** Pass `-WithPlugins` / `--with-plugins` to the installer, or copy `plugins/agyro`, `plugins/harness-guardrails`, and/or `plugins/freebuff-bridge` into `~/.gemini/config/plugins/`.

## Verification & Tests

### Native Rust Workspace (v4.0.1)

The optional `rust/` Cargo workspace provides standalone Windows/cross-platform native binaries with ~6–7× faster cold start, deterministic Windows Job Object process-tree cleanup, and compile-time protocol validation while keeping full parity with the Node.js implementation (`router/*.mjs` remains available as a fallback):

| Binary | Crate | Role |
|--------|-------|------|
| `agyro.exe` | `agyro-server` | Standalone stdio MCP router + embedded `app.html` UI (12 tools, 2 resources) |
| `agyro-hook.exe` | `agyro-hook` | Fast `PreToolUse` `safety-guard`, `mnemon` hook, and `run-brightdata` wrapper |
| `agyro-bridge.exe` | `agyro-bridge` | Secret-free stdio ↔ Streamable HTTP/SSE MCP bridge |

```bash
cd rust
cargo build --release --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

### Node.js Test Suites

```bash
node router/test/selftest.mjs
node --test router/test/router-v2.test.mjs
node --test router/test/pro-capabilities.test.mjs
node --test router/test/context-pack.test.mjs
node --test router/test/circuit-breaker.test.mjs
node --test router/test/v3-sota.test.mjs
node --test router/test/v32-sota.test.mjs
node --test plugins/harness-guardrails/test/safety-guard.test.mjs
```

## Context Compression (Zero Dependencies)

`router/context-pack.mjs` compresses context across every escalation route without requiring external binaries such as `lean-ctx`:

- **REST routes (`file_context_mode`: `auto` | `full` | `compact` | `outline` | `off`, default `auto`):** Small payloads under the tier threshold (`routine`: 16k/32k, `coder`: 24k/80k, `multimodal`: 24k/64k, `advanced`: 36k/160k, `reviewer`: verbatim under `maxFileChars`) are sent verbatim. Larger payloads undergo lossless compaction (base64/data-URI collapse, blank-line and minified-line compaction) followed by `@L` structural outlining on the largest files first and fair head+tail capping so no file is silently dropped.
- **Automatic `context_length` overflow recovery:** When any route in the cascade fails with `limitKind: "context_length"`, subsequent escalated REST routes in `auto` mode tighten the budget (`forceTightContext: true`) instead of repeating the same overflow.
- **ACP routes (`commandcode`, `opencode`, `vibe`, `perch`, `freebuff`, `dirac`):** Annotates `Relevant files` with line/size metadata and inlines budget-capped `@L` outlines for large files (extra lean `2,500`-char cap for `dirac`, which already has native AST/SQLite indexing). Engines whose shims ignore `mcpServers` (`dirac`, `perch`, `freebuff`) set `"supportsMcp": false`.
- **Optional `mcp_profile: "fast"`:** Supports fail-open attachment of a lightweight read-only search/outline MCP server (`agy-fast`, when registered in `mcp.canonical.json` and runnable on disk) on `coder`/`advanced` tasks with large files.
- **Cascade handoff compaction:** `compressHandoffContext()` collapses consecutive duplicate tool calls (`read_file ×5`), caps `git status` to 30 lines, keeps the last 6 attempts, and truncates long per-attempt errors.
- **Bugbot safety invariant:** Layer 1 (`quality-gate.mjs`) and Layer 2 (`diff-reviewer.mjs`) are never aggressively outlined so full lint/test errors and `-U8` diffs remain intact.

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
