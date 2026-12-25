---
name: shared-memory
description: Read and write the cross-harness mnemon memory store through a deterministic gate. Recall durable project facts before starting repo work; capture only non-obvious durable traps, invariants or decisions after discovering one. Zero LLM tokens. Use when starting work on a repo you have worked on before, when asking whether something was decided earlier, or when a task surfaces a lasting gotcha worth keeping. Not for chat history or transient status.
---

# Shared memory (mnemon, gated)

One store shared by every harness on this machine. Local CLI, **no LLM tokens**.
Recall is read-only and fails open; capture is filtered before it can write.

## Recall before repo work

```
node tools/common-layer/memory-bridge-cli.mjs recall --cwd <repo> --task "<what you are about to do>" --limit 5
```

Returns a read-only `## Shared Project Memory` block. Exit 1 with no output
means nothing matched — that is normal, not a failure. Run it before deep work
on a repo you have touched before.

## Capture only what is durable

```
node tools/common-layer/memory-bridge-cli.mjs check --text "- <fact>"   # preview
node tools/common-layer/memory-bridge-cli.mjs save  --text "- <fact>"   # write
```

Worth storing: a non-obvious repo trap, an invariant, a decision and why.
Name the file or command. 30–400 characters. Max 2 per task.

The gate rejects, deterministically and before any write:
- anything matching a secret pattern (`sk-…`, `Bearer …`, JWTs, `api_key=…`)
- ephemeral status ("I updated the file", "all tests passed", "done")
- anything containing a redaction placeholder
- near-duplicates of existing entries (Jaccard >= 0.65)

Run `check` first when unsure. `save --dry-run` prints without writing.

## Rules

- Never put a secret, token or credential in memory. The gate blocks it, but do
  not try to route around that.
- Do not store what the code, git history or a file already says.
- Writes land at `importance: 2`, tagged `perch-auto`, prefixed `[perch-auto]`.
  Delete a bad one with `mnemon forget <id>`.
- mnemon is shared memory, not chat history. Chat history stays in the thread.
