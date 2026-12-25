---
name: capability-router
description: >-
  Router for parked capabilities: disabled plugins (cloudflare, figma, firebase, sonarqube, notion, sentry, egm, dropbox, chrome-devtools-plugin, supabase) and parked skill families (29 firecrawl-*, 11 architecture-*, 6 caveman-*). Read before using any of them.
---
# Capability Router (On-Demand Plugins)

Heavy domain plugins are installed under `~/.gemini/config/plugins/` and parked (`"enabled": false` in `~/.gemini/config/config.json`) to save context budget and keep built-in `browser`/`research` subagents active.

## Parked Plugin Directory

| Plugin key (`config.json`) | When to enable | What it provides |
| --- | --- | --- |
| `cloudflare` | Cloudflare Workers, Wrangler/cf CLI, D1/KV/R2, Durable Objects, Basin, Flagship, Turnstile, Cloudflare One, K2, Email Routing, Web Perf | 24 skills + `cloudflare` MCP (`docs`, `search`, `execute`, `whoami`) |
| `figma` | Figma designs, FigJam, Slides, design-to-code, screenshots, Code Connect, Weave workflows, Figma specs, shaders, generative plugins | 18 skills + `figma` MCP (45 tools) |
| `firebase` | Firestore, `firestore.rules` (security rules!), Firebase Auth, Crashlytics, App Hosting, Functions, AI Logic, Data Connect, Xcode setup | 13 skills + `firestore-rules-author` subagent |
| `sonarqube` | SonarQube analysis, Quality Gate, coverage, duplication, SCA/CVE dependency risk triage, fixing Sonar issues | 13 skills + Sonar agent/CLI workflows |
| `notion` | Reading/creating/updating Notion pages, databases, meeting notes, wikis, calendars, specs | 12 skills + `notion` MCP (58 tools) |
| `sentry` | Debugging Sentry issues, stack traces/source maps, alerts, OTel exporter, Seer root-cause, Cocoa snapshots | 8 skills + `sentry` MCP (60+ tools) |
| `egm` | Deep multi-perspective review of plans/specs/docs ("Elephant-Goldfish Model": design critic, comprehension, style, structural, zoom-out, codebase details) | 7 skills + 10 Goldfish subagents |
| `dropbox` | Searching, inspecting, organizing, sharing, cleaning up Dropbox files/folders or file requests | 6 skills + `dropbox` MCP (15 tools) |
| `chrome-devtools-plugin` | Deep Chrome DevTools debugging: a11y audit, JS/Node heap memory leaks, LCP/Core Web Vitals, cookies | 6 skills (Chrome DevTools MCP workflows) |
| `supabase` | Supabase SQL, migrations, Edge Functions, DB branches, logs, advisors, TS typegen, Postgres best practices | 2 skills + `supabase` MCP (30 tools) |

### Optional Marketplace Additions (On-Demand)
- `google-developer-knowledge` (`antigravity-plugins-official/plugin/google-developer-knowledge`): Official Google Developer Knowledge MCP (Cloud, Gemini, Android, Firebase, Flutter, Web). Once installed from the Marketplace, park it (`"enabled": false`) in `config.json` and enable on demand like the plugins above.

## How to Activate On-Demand

1. **Skills-only task (fastest, zero reload):**
   Read the needed `SKILL.md` directly via `read_file` from `~/.gemini/config/plugins/<plugin>/skills/<skill>/SKILL.md` — no need to touch `config.json`.
2. **MCP tools or subagents needed (autonomous self-enable):**
   - Use `edit_file` on `~/.gemini/config/config.json` to change `"enabled": false` to `"enabled": true` under `plugins.<plugin>` (never alter other keys).
   - Tell the user in 1 short sentence that you enabled `<plugin>` on demand. If its MCP tools or subagents are not yet visible in the current turn, inform the user to trigger a quick next turn / reload so Antigravity mounts them.
   - **Cleanup after finishing:** once the task using that plugin is complete, set `"enabled": false` back in `~/.gemini/config/config.json` (unless the user asks to keep it enabled) so context stays lean.
3. **Recurring project need:**
   For a repository that permanently uses a plugin (e.g. Cloudflare, Firebase, Supabase), offer to register it project-locally in `<repo>/.agents/plugins.json` instead of enabling it globally.


## Parked Skills Index (Pareto)

Rarely used skills live in `~/.agents/_skills-parked/<name>/SKILL.md` (not in the prompt). To use one: `read_file` its `SKILL.md` and follow it. Always-on core kept active: `firecrawl-scrape`, `firecrawl-search`, `firecrawl-crawl`, `firecrawl-interact`, `explore`, `risk-quality-reviewer`, `caveman`.

- **firecrawl-\* (29)**: `firecrawl` (CLI overview), `firecrawl-agent` (structured JSON extraction), `firecrawl-build`, `firecrawl-build-interact`, `firecrawl-build-onboarding`, `firecrawl-build-scrape`, `firecrawl-build-search` (app integration), `firecrawl-cli`, `firecrawl-company-directories`, `firecrawl-competitive-intel`, `firecrawl-dashboard-reporting`, `firecrawl-deep-research`, `firecrawl-demo-walkthrough`, `firecrawl-download` (offline site copy), `firecrawl-knowledge-base`, `firecrawl-knowledge-ingest`, `firecrawl-lead-gen`, `firecrawl-lead-research`, `firecrawl-map` (list site URLs), `firecrawl-market-research`, `firecrawl-monitor` (change alerts), `firecrawl-parse` (local PDF/DOCX to markdown), `firecrawl-qa`, `firecrawl-research-index`, `firecrawl-research-papers`, `firecrawl-seo-audit`, `firecrawl-shop`, `firecrawl-website-design-clone`, `firecrawl-workflows`.
- **architecture (11)**: `architecture-communicator`, `architecture-health`, `c4model`, `dependency-impact-analyzer`, `deployment-topology-analyzer`, `drawio`, `evolution-planner`, `flow-visualizer`, `graphviz`, `legacy-system-visualizer`, `system-modeler`.
- **caveman (6)**: `cavecrew`, `caveman-commit`, `caveman-compress`, `caveman-help`, `caveman-review`, `caveman-stats`.
