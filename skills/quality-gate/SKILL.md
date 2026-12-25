---
name: quality-gate
description: Zero-token deterministic Layer 1 quality gate for any code change. Runs a secret scan (gitleaks) plus auto-detected language linters (Python ruff/pyright, JS/TS biome, Rust ohmyrust + cargo fmt/clippy, Go ohmygo/gofmt/go vet/golangci-lint, PowerShell PSScriptAnalyzer, shell shellcheck) and targeted tests, with no LLM calls. Use after finishing any code edit, before claiming work is done, and before handing a diff to a reviewer. Also use when asked about bugbot, pre-commit verification, lint gates, or secret scanning.
---

# Quality Gate — Layer 1 (zero-token)

Deterministic verification of a code change: secret gate, language linters,
targeted tests. **No LLM tokens.** Run it after every code edit and before
claiming anything is done.

## Run it

```
node tools/common-layer/quality-gate-cli.mjs --cwd <repo> [--mode fast|lint_only|full] [--json] [--base <ref>] [--paths a,b]
```

Exit code `0` = PASS, `1` = FAIL, `2` = usage error. Always check it; do not
assume. `--mode lint_only` skips tests (fastest, ~2s). `--mode full` runs the
configured test suites.

## What it checks

| Layer | Behaviour |
|---|---|
| Secret gate | `gitleaks` on the diff, regex fallback. Runs **first** and blocks everything else on FAIL. |
| Python | `ruff check --select E,F,W,B,S`, then `pyright` (or `mypy` if the repo opts in — never both). |
| JS/TS | `biome` / eslint. |
| Rust | `ohmyrust audit --changed`, `cargo fmt --check`, `cargo clippy`. Only when `.rs`/`Cargo.toml` changed. |
| Go | `ohmygo audit`, `gofmt`, `go vet`, `golangci-lint`. Only when `.go`/`go.mod` changed. |
| PowerShell / shell | `PSScriptAnalyzer`, `shellcheck`. |
| Tests | Targeted tests for modified modules (nearest manifest root, so nested `native/*/Cargo.toml` works). |

Language checks cost nothing unless the matching files changed — a Python-only
change never pays for cargo.

## Repo config

Drop a `.agents/bugbot.json` in a repo to override checker choice, timeouts, or
test commands. Absent file = defaults.

## Rules

- Run it **before** saying work is complete. A FAIL is a real defect, not noise
  to be summarised away.
- Never paste a raw diff into an LLM reviewer before the secret gate passes.
- Layer 2 (cross-model diff review) is separate: the `ocr` CLI, or a Perch
  reviewer agent from a different model family than the author. This skill is
  Layer 1.
- Do not "fix" a lint finding by disabling the rule globally; fix the code, or
  record why the rule is wrong for that line.
