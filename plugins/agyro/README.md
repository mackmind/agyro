# agyro v3.2.0 — Antigravity Plugin

ToS-compliant multi-provider MCP model router for Google Antigravity.

## What It Provides

- **Local stdio MCP router** that delegates tasks across a 7-tier cascade spanning 37 pre-configured ACP and OpenAI-compatible REST routes.
- **Interactive bilingual EN / PL MCP App panel** (`app.html`) for managing routes, usage, budgets, and provider keys.

## v3.2.0 Highlights

- **Reliability:** 3-state circuit breaker pools (`CLOSED` / `OPEN` / `HALF_OPEN`), contextual Thompson Sampling bandit + EWMA adaptive routing, and cross-process engine slot leasing.
- **Patching & Tournaments:** Fast-Apply REST `SEARCH/REPLACE` patches and Best-of-N worktree tournaments with pairwise judging.
- **Verification:** 3-layer Bugbot verification plus adversarial Red-Team review.
- **Context & Memory:** zero-dependency context compression with a 1-hop symbol graph, and bi-temporal `mnemon` memory hygiene.
- **Antigravity Modes:** built-in integrations for `/swarm`, `/boost`, `run_workflow`, and `/teamwork`.

## Configuration & API Keys

- Set `AGYRO_CONFIG` to the path of your `models.json` (the installer generates `mcp_config.json` pointing at it automatically).
- Provide API keys through **environment variables only** — never paste raw keys into `models.json` or `mcp_config.json`.
- Use the **API Keys** menu in the `agyro` panel for one-click links to every provider's key portal.

## Google Antigravity ToS §6 Compliance

- **Strictly one-way delegation:** Antigravity initiates; `agyro` never invokes, wraps, or proxies Antigravity.
- **Sanitized subprocess environment:** strips `GOOGLE_*`, `GEMINI_*`, `ANTIGRAVITY_*`, and `CLOUDSDK_*` before launching external agents.
- **Zero bypasses:** never emits `auto_approve` or `mcp(*)` rules.
- **Never edits `config.json`.**

## Links

- Full repository: https://github.com/mackmind/agyro
- Installation guide: https://github.com/mackmind/agyro/blob/main/INSTALL.md
- ToS compliance: https://github.com/mackmind/agyro/blob/main/TOS-COMPLIANCE.md
