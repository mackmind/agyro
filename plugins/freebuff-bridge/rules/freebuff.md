---
trigger: always_on
description: "Usage and Antigravity ToS §6 compliance boundaries for delegating tasks to the local Freebuff MCP bridge"
---

# Freebuff is available as a delegation tool

A local Freebuff agent is reachable through the `freebuff` MCP tools
(`freebuff_*`). It is an extra worker, not the default path.

- Defer to the existing routing rules for which path handles a task. If those
  rules say to delegate through `smart-hybrid-router` (`delegate_smart_task`),
  do that; use Freebuff when the user names it, when the router is unavailable,
  or when the task is mechanical and large enough to hand off (see the
  `freebuff-delegate` skill).
- Never pass model names, API keys, or account tokens to the bridge. It uses the
  Freebuff install's own signed-in session, and that is the only supported mode.
- Always review what comes back: read the diff before treating the work as done.
- Never let Freebuff run destructive commands, and stop a running turn when the
  user asks or the direction changes.

## Antigravity terms-of-service boundaries (non-negotiable)

Antigravity's Additional Terms §6 and FAQ prohibit using third-party software to
access or power Antigravity, proxying Antigravity credentials, wrapping `agy`
inside other agents, and driving the Antigravity app externally. A local stdio
MCP tool is supported only because it stays on the other side of that line.
Keep every one of these true:

- **One-way only.** Antigravity initiates; Freebuff executes. Never expose
  Freebuff, this bridge, or a Freebuff session to another agent as an
  Antigravity or Gemini backend.
- **No Google credentials.** Never put Antigravity OAuth tokens, cookies, or
  session material into a task description, a file Freebuff can read, or an
  environment variable for the bridge.
- **Never invoke `agy`.** No Freebuff task may run `agy`, `agy -p`, or
  `agy acp`, and no script the bridge starts may wrap the Antigravity CLI.
- **Respect approvals.** Do not auto-approve MCP tools or edit the permission
  policy to make delegation smoother; Antigravity's own gating stays in place.
- **Quota flows one way.** Delegation spends Freebuff's capacity, never Google
  quota. If a task would pull Google inference in indirectly, stop and say so.
