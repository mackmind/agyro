---
name: freebuff-delegate
description: Hand a self-contained coding task to the local Freebuff Desktop agent, then review what came back.
---

# Delegating to Freebuff

Freebuff is a separate coding agent running on this machine, signed in with its
own account. You do not send it a model name, an API key, or a token: the bridge
talks to the Freebuff install that is already open. Everything it does happens in
a real Freebuff thread the user can watch, approve, and stop.

Tools arrive as `freebuff_<tool>` (registered globally, so the name depends on
that server key). The ones that matter: `create_thread`, `run_turn`,
`send_message`, `get_turn`, `get_diff`, `get_changed_files`, `stop_turn`,
`get_freebuff_status`.

## When to delegate

- A plan is already approved and the work is **mechanical**: 5+ files, repetitive
  edits, boilerplate, test scaffolding, doc sweeps.
- A **long isolated loop** — fix until the suite passes — where you would
  otherwise be waiting on your own turns.
- A **second opinion**: an independent read of a plan, a review of a diff, or a
  root-cause hypothesis to compare against yours.
- **Parallelizable batches**: independent items that can each take a thread.

## When not to delegate

- One- or two-line fixes, questions, explanations, quick lookups: do them inline.
- Work that depends on this session's history, the open plan, or the user's
  in-the-moment feedback — Freebuff has not seen any of it.
- Anything needing a credential, a private URL, or a pasted secret. Never put
  secrets in a task description; the bridge masks common patterns but that is
  not a guarantee.
- Work under protected read-only directories (`SAFETY_READONLY_DIRS`) or other
  protected paths without explicit user permission.

## Call recipe

1. `get_freebuff_status` once per session. If it reports the backend
   unauthenticated or not running, stop and say so — do not retry in a loop.
2. `create_thread` with `cwd` set to the project directory (the only other
   parameter is `continueConversationId`; there is no title field). Keep the
   returned `sessionId`.
3. `run_turn` with:
   - `sessionId` (or `threadId`) returned by `create_thread` — omit both only if
     you want a session created for you,
   - `text`: a **self-contained** prompt (the goal, explicit file paths rather
     than "the file we discussed", the acceptance check, and "do not touch
     anything else").
4. Read the result with `get_turn`. Then `get_diff` / `get_changed_files` to see
   what actually changed on disk.
5. Review before reporting success. Fix or revert anything out of scope — the
   review is yours; the delegation is not a stamp of approval.
6. If it goes wrong or the user changes their mind, `stop_turn` — do not leave a
   stray agent editing files.

## Rules of the road

- Freebuff may ask the user to approve a step. A turn that reports waiting is
  waiting for a human: relay that, never fabricate a result.
- Freebuff runs its own tools on the same machine. Do not ask it to run
  destructive commands (resets, deletes outside scope, pushes, deploys).
- One delegation at a time per thread. For parallel work, create separate
  threads and keep track of which id owns which files.
- If the bridge is unavailable, fall back to doing the work inline rather than
  substituting a different external agent.

## Compliance boundary (Antigravity ToS §6)

Local MCP tools are supported by Antigravity, but only on the Antigravity-as-
client side of the line. Every delegation must satisfy all of these:

| Must stay true | Why |
| --- | --- |
| Task text contains no Antigravity OAuth token, cookie, or session data | Proxying Antigravity credentials is a §6 breach |
| The task never runs `agy`, `agy -p`, or `agy acp`, and never wraps the CLI | Wrapping `agy` in third-party loops is not permitted |
| Freebuff is never exposed back as an Antigravity/Gemini backend | Third-party access to Antigravity is prohibited |
| Antigravity approval prompts are left intact | Auto-approving to smooth delegation undermines the gating |
| Delegation spends Freebuff capacity, not Google quota | Consumer quota is for official Antigravity surfaces only |

If a request cannot be satisfied without breaking one of these, refuse it and
propose an inline or router-based alternative.
