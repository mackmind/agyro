---
name: harness-maintenance
description: "Runbook for verifying and maintaining the harness-guardrails plugin: safety-guard tests, hook latency, secret-free MCP config, plugin parking, Antigravity permission preset alignment, and rollback."
---

# Harness Maintenance

Keep the guardrails deterministic and the harness fast. Run the checks below after editing `hooks/safety-guard.mjs`, `hooks.json`, or the global config.

## 1. Safety-guard tests

```text
node --test plugins/harness-guardrails/test/safety-guard.test.mjs
```

Capture the exit code without piping. All tests must pass before considering a change to the guard done.

## 2. Hook latency

Audit the harness `hooks.json` (and this plugin's `hooks.json`). Every `PreToolUse` hook runs synchronously on each matching tool call:

- Keep each hook fast (well under its `timeout`, target low single-digit ms).
- Only attach to the tools that need it; widen `matcher` deliberately, never "all".
- One deterministic guard per concern; no network, no spawning, no heavy imports.
- Remove or disable hooks that no longer earn their latency.

## 3. No raw secrets in MCP config

Scan the harness MCP config (`mcp_config.json`) for inline secrets (API keys, tokens, passwords, bearer strings, OAuth blobs). Never commit or leave them raw:

- Route secrets through `env-http-bridge`; reference env var names, not values.
- If a secret is found, rotate it and replace it with an `env-http-bridge` reference.
- Delete any scratch copies of the file that may contain the old value.

## 4. Park heavy plugins

In the harness `config.json`, heavy or unused plugins can be parked by setting `enabled: true` / `enabled: false`. Park (disable) during large refactors or when a plugin slows startup; unpark (enable) afterward. Change only the plugin you mean to park.

## 5. Antigravity permission preset + CLI alignment

Switch the Antigravity App from Turbo to Auto in the UI:

**Settings -> General -> Global Permissions -> Permission Preset -> Auto**

Then keep the Antigravity CLI `settings.json` aligned with that choice. Do not add `mcp(*)` auto-approve rules; they silently bypass approval gating. Approval prompts stay intact.

## 6. Rollback

If a change breaks the harness, restore from your pre-upgrade config backup or snapshot:

```text
<config-backup>/pre-upgrade/
```

Copy back only the specific files that regressed, verify with step 1, and note what was restored.
