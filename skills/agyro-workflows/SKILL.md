---
name: agyro-workflows
description: Ready-to-run integration patterns combining agyro MCP v3.2 with Antigravity built-in multi-agent modes: run_workflow (parallel, worktree_patch, trajectory, with_budget), /boost (adversarial cross-family Red-Team and Best-of-N tournament), /swarm and Swarm Board (engine leasing, compact_board_card, @verifier), /teamwork milestones, /goal, and /schedule.
---

# Integrating `agyro` v3.2 with Built-in Antigravity Modes

All patterns below are strictly one-way (`User -> Antigravity -> agyro MCP -> external BYOK/free providers`), use zero Google OAuth credentials in subprocesses, and never rely on `auto_approve` or `mcp(*)` bypass rules.

## 1. Dynamic Workflows (`run_workflow` + `call_tool`)

Use `response_format="json"` on `delegate_smart_task` and handle `ToolError.denied` cleanly when a tool requires approval.

### Recipe A: Parallel Multi-Module Read-Only Audit (0 AGY worker agents)

```python
phase("Check capabilities")
caps = await call_tool("mcp_agyro_router_get_router_capabilities")
log(caps[:300])

phase("Parallel external audit")
modules = ["src/auth", "src/billing", "src/storage"]
findings = await parallel(modules, lambda m: call_tool(
    "mcp_agyro_router_delegate_smart_task",
    task_description=f"Audit {m} for bugs, race conditions, and missing error handling. Return concise bullets.",
    working_directory=WORKSPACES[0],
    tier="routine",
    allow_edits=False,
    response_format="json",
    caller_tag=f"wf-audit-{m}",
))

phase("Synthesize")
summary = await agent(
    f"Combine these module audit results into a prioritized checklist:\n{findings}",
    schema={"type": "string"},
    role="Audit synthesizer",
    model="flash",
)
print(summary)
```

### Recipe B: Sharded Parallel Refactor (`isolation="worktree_patch"`)

When refactoring disjoint modules in parallel, use `isolation="worktree_patch"` so workers never race on `.git/index.lock`; apply returned patches sequentially in the main thread and run a single `run_quality_gate` + `review_diff`.

```python
phase("Generate isolated patches")
patches = await parallel(shards, lambda s: call_tool(
    "mcp_agyro_router_delegate_smart_task",
    task_description=s["task"],
    file_paths=s["files"],
    working_directory=WORKSPACES[0],
    isolation="worktree_patch",
    tier="coder",
    response_format="json",
    caller_tag=s["name"],
))
log(f"Collected {len(patches)} isolated patch(es)")
```

### Recipe C: Failure Mining with `await trajectory()`

```python
steps = await trajectory(tools=["run_command"], last=10)
errors = [s.output for s in steps if s.status == "ERROR" and s.output]
if errors:
    fix = await call_tool(
        "mcp_agyro_router_delegate_smart_task",
        task_description=f"Diagnose and fix this failing command output:\n{errors[-1][:4000]}",
        working_directory=WORKSPACES[0],
        tier="coder",
        verify_command="node --test",
        caller_tag="wf-autofix",
    )
    print(fix)
```

## 2. `/boost` (Adversarial Challenge & Tournament)

- **Cross-family Red-Team Challenger:** Call `review_diff(review_mode="adversarial", exclude_family="gemini", intent="<goal>")`. Two distinct non-Gemini model families probe the diff in parallel for counterexamples, races, and violated invariants.
- **Empirical Best-of-N Tournament:** Call `delegate_smart_task(mode="tournament", tournament_candidates=2, verify_command="...", acceptance_criteria="...")`. `agyro` runs 2 distinct model families in isolated worktrees, filters by Layer 1 + `verify_command`, and uses a third family as pairwise judge.

## 3. `/swarm` & Swarm Board (`Alt+S`)

- Give each parallel swarm worker its own `workspace: "share"` or `"branch"` path and pass that path as `working_directory`.
- Pass `caller_tag="<worker-name>"` and `compact_board_card=true` so `agyro` returns a 5-line status card ideal for posting directly to the Swarm Board (`Alt+S`).
- `agyro` automatically leases singleton engine slots (`freebuff`: max 1) via `runs/locks/` so parallel swarm workers skip busy engines in `0 ms`.
- Arm `@verifier` with `run_quality_gate` + `review_diff(review_mode="adversarial", exclude_family="gemini")`.

## 4. `/teamwork`, `/goal` & `/schedule`

- **`/teamwork`:** Phase 1 scoping uses `tier="routine"` read-only recon; Milestone Workers pass `acceptance_criteria`; Critics/Challengers use `review_diff(review_mode="adversarial")`; Auditors run `run_quality_gate(mode="full", base_ref="<milestone-snapshot>")`.
- **`/goal`:** Combine with `goal_mode=true`, `rollback_on_fail=true`, and an allowlisted `verify_command` (e.g. `node --test`, `pytest`, `cargo test`, `go test`).
- **`/schedule`:** Offload recurring background checks to `tier="routine"` or `gemini_pro_action(action="batch_submit")` (50% discount) to preserve interactive quota.
