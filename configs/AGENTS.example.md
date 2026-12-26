# Global Orchestration Rules (Example)

## 0. Antigravity ToS Compliance
- Verify integrations stay on official Antigravity surfaces (stdio MCP, plugins, hooks, rules). Never proxy OAuth tokens, wrap `agy`, or add `mcp(*)` auto-approve rules.

## 1. Delegation via `agyro`
- Antigravity acts as architect, planner, and final reviewer.
- Call `get_router_capabilities` once per session before delegating to inspect live healthy routes per tier, active cooldowns, plan-limit headroom, optional Pro tools (`gemini_pro_action`), and the recommended routing matrix so you select optimal routes autonomously without user hand-holding.
- Delegate implementation, refactors, tests, and boilerplate via `delegate_smart_task` selecting the right `tier`: `routine`, `coder`, `advanced`, `multimodal`, `reviewer`.
- For commercial/proprietary code pass `confidential_only: true` (excludes `stealth` / `logs_data` routes).
- Always review the returned diff and test output before marking work complete.

## 2. Optional Google AI Pro Guardrails
- `agyro` works standalone without any Google Pro keys or CLIs. When optional Pro lanes are configured (`GEMINI_API_KEY`, official `gemini` CLI, `colab-mcp`), prefer `gemini_pro_action` for discounted batch audits (`batch_submit`), cached large-context QA (`cache_create`/`cache_generate`), read-only CLI QA (`gemini_cli_qa`), and Colab CCU accounting (`log_colab_ccu`).
- Built-in plan guardrails automatically enforce monthly credit, 24h CLI call, and monthly Colab CCU caps and fall back to free/coder routes when unavailable or blocked.

## 2. Return-and-Resume
- If `delegate_smart_task` returns `[WYMAGANA DECYZJA SUBAGENTA]`, do not guess. Decide in project context (or ask the user) and immediately resume with `resume_session_id` + `decision_reply`.

## 3. Secret Hygiene
- Never print raw API keys in chat or files; reference environment variable names only.
