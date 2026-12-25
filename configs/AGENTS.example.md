# Global Orchestration Rules (Example)

## 0. Antigravity ToS Compliance
- Verify integrations stay on official Antigravity surfaces (stdio MCP, plugins, hooks, rules). Never proxy OAuth tokens, wrap `agy`, or add `mcp(*)` auto-approve rules.

## 1. Delegation via `agyro`
- Antigravity acts as architect, planner, and final reviewer.
- Delegate implementation, refactors, tests, and boilerplate via `delegate_smart_task` selecting the right `tier`: `routine`, `coder`, `advanced`, `multimodal`, `reviewer`.
- For commercial/proprietary code pass `confidential_only: true` (excludes `stealth` / `logs_data` routes).
- Always review the returned diff and test output before marking work complete.

## 2. Return-and-Resume
- If `delegate_smart_task` returns `[WYMAGANA DECYZJA SUBAGENTA]`, do not guess. Decide in project context (or ask the user) and immediately resume with `resume_session_id` + `decision_reply`.

## 3. Secret Hygiene
- Never print raw API keys in chat or files; reference environment variable names only.
