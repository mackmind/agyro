# Installing agyro

This guide walks you through installing **agyro** cleanly for Google Antigravity on Windows, macOS, or Linux.

> **ToS & Safety First:** The installers never touch `~/.gemini/config/config.json`, never add `auto_approve` or `mcp(*)` rules, never overwrite an existing `models.json` or `runs/` directory, and never store raw API keys in config files.

---

## Prerequisites

- **Node.js `>= 20`** (`node -v` to verify; zero external npm runtime dependencies are required for the router).
- **Google Antigravity** installed on your machine.
- **Optional local CLIs (only for features you enable):**
  - **Layer 1 deterministic gate:** `gitleaks` (secret scan), plus your project's linters (`ruff`, `pyright`, `biome`, `shellcheck`, `PSScriptAnalyzer`, `cargo clippy`, `golangci-lint`).
  - **Local memory bridge:** `mnemon` CLI for gated recall/capture.
  - **External ACP agents:** Any subset of `opencode`, `command-code`, `dirac-cli`, `perch`, `freebuff`, or `vibe-acp` that you want to route to. You can also run purely with OpenAI-compatible REST providers and no extra CLIs.

---

## Option A: Quick Install (Recommended)

Download the latest release archive from **[GitHub Releases (`v3.2.0`)](https://github.com/mackmind/agyro/releases/tag/v3.2.0)** or clone the repository:

```bash
git clone https://github.com/mackmind/agyro.git
cd agyro
```

### Windows (PowerShell)

```powershell
# Standard install into ~/.gemini/antigravity/mcp-servers/agyro
.\scripts\install.ps1

# Install router + plugins + safely merge entry into ~/.gemini/config/mcp_config.json
.\scripts\install.ps1 -WithPlugins -MergeMcp
```

### macOS / Linux (Bash)

```bash
chmod +x ./scripts/install.sh

# Standard install into ~/.gemini/antigravity/mcp-servers/agyro
./scripts/install.sh

# Install router + plugins + safely merge entry into ~/.gemini/config/mcp_config.json
./scripts/install.sh --with-plugins --merge-mcp
```

### Installer Flags

| PowerShell Flag | Bash Flag | Behavior |
|-----------------|-----------|----------|
| `-InstallDir <path>` | `--install-dir <path>` | Override target router directory (default: `~/.gemini/antigravity/mcp-servers/agyro`). |
| `-WithPlugins` | `--with-plugins` | Copy `plugins/agyro`, `plugins/harness-guardrails`, and `plugins/freebuff-bridge` into `~/.gemini/config/plugins/` and generate `plugins/agyro/mcp_config.json` automatically. Never edits `~/.gemini/config/config.json`. |
| `-MergeMcp` | `--merge-mcp` | Back up `~/.gemini/config/mcp_config.json` to `mcp_config.json.bak` and merge the `agyro` server entry using `node`. |
| `-Help` | `-h`, `--help` | Print usage and safety guarantees. |

What the installer does:
1. Checks that `node >= 20` is available in `PATH`.
2. Copies `router/` files into `<installDir>` (excluding `node_modules/`, `runs/`, and any runtime state).
3. Copies `assets/agyro-icon.svg` and `assets/agyro-icon.png` into `<installDir>/assets/`.
4. Copies `models.example.json` to `models.json` **only if `models.json` does not already exist**.
5. Prints the exact `mcp_config.json` snippet with resolved forward-slash paths (and merges it if `-MergeMcp` / `--merge-mcp` is set).

---

## Option B: Manual Installation

If you prefer to copy files yourself:

1. **Create the target directory:**
   ```bash
   mkdir -p ~/.gemini/antigravity/mcp-servers/agyro/assets
   ```
2. **Copy router files and assets:**
   Copy the contents of `router/` (excluding `node_modules/` and `runs/`) into `~/.gemini/antigravity/mcp-servers/agyro/`, and copy `assets/agyro-icon.svg` and `assets/agyro-icon.png` into `~/.gemini/antigravity/mcp-servers/agyro/assets/`.
3. **Create your router config (skip if you already have one):**
   ```bash
   cp ~/.gemini/antigravity/mcp-servers/agyro/models.example.json \
      ~/.gemini/antigravity/mcp-servers/agyro/models.json
   ```
4. **Optional plugins:**
   Copy `plugins/agyro`, `plugins/harness-guardrails`, and `plugins/freebuff-bridge` into `~/.gemini/config/plugins/`. The installer (`-WithPlugins` / `--with-plugins`) copies all three and generates `plugins/agyro/mcp_config.json` automatically with resolved paths.
   *(Do not edit `~/.gemini/config/config.json` unless you intentionally enable/disable a parked plugin.)*

---

## Setting API Keys (Environment Variables Only)

Never paste raw API keys into `models.json` or `mcp_config.json`. Routes reference keys strictly by environment variable name (`apiKeyEnv` or `passEnvMap`). Set only the keys for the providers you want to use:

| Provider | Environment Variable | Key Portal URL | Notes |
|----------|----------------------|----------------|-------|
| **Google AI / Gemini Tier 1** (Dirac ACP) | `GEMINI_API_KEY` | [Google AI Studio](https://aistudio.google.com/apikey) | Used only by isolated Dirac ACP via `passEnvMap` (`DIRAC_API_KEY`). Works well with Google AI Pro / Developer Program `$10/mo` credits. |
| **Meta AI** (`muse-spark-1.3`, `muse-ember-1.1`) | `META_API_KEY` | [Meta Model API Portal](https://api.meta.ai) | 1M context window REST and Command Code BYOK routes. |
| **DeepSeek Direct** (`deepseek-flash`) | `DEEPSEEK_API_KEY` | [DeepSeek Platform](https://platform.deepseek.com/api_keys) | Low-cost fast coding and review REST/BYOK routes. |
| **OpenRouter** (`:free` & router models) | `OPENROUTER_API_KEY` | [OpenRouter Keys](https://openrouter.ai/keys) | Free Nemotron / openrouter-free routes and balance lookup. |
| **OpenCode Zen** (optional REST) | `OPENCODE_API_KEY` | [OpenCode Console](https://opencode.ai/console/models) | Optional Zen REST endpoint; OpenCode ACP CLI uses its own session. |
| **LongCat** (optional) | `LONGCAT_API_KEY` | [LongCat Platform](https://api.longcat.chat) | Disabled by default in `models.example.json`. |
| **SiliconFlow** (optional) | `SILICONFLOW_API_KEY` | [SiliconFlow](https://siliconflow.com) | Disabled by default in `models.example.json`. |
| **FreeLLMAPI** (optional local daemon) | `FREELLMAPI_API_KEY` | Local `http://127.0.0.1:31415/v1` | Disabled by default; includes `localHealthCheck`. |

> **Tip:** Inside the `agyro` MCP App panel in Antigravity, the **API Keys** menu gives you one-click links to every provider's key portal so you don't have to hunt for dashboards manually.

### Example: Persisting Environment Variables

**Windows (PowerShell):**
```powershell
[Environment]::SetEnvironmentVariable('OPENROUTER_API_KEY', 'sk-or-...', 'User')
[Environment]::SetEnvironmentVariable('DEEPSEEK_API_KEY', 'sk-...', 'User')
```

**macOS / Linux (`~/.zshrc` or `~/.bashrc`):**
```bash
export OPENROUTER_API_KEY="sk-or-..."
export DEEPSEEK_API_KEY="sk-..."
```

Restart Antigravity after updating user environment variables so the host picks them up.

---

## Registering in `~/.gemini/config/mcp_config.json`

If you ran the installer with `-MergeMcp` / `--merge-mcp`, this step is already done (with a `.bak` backup created first). Otherwise, add the `agyro` entry to `~/.gemini/config/mcp_config.json` using forward slashes and your real home directory:

```json
{
  "mcpServers": {
    "agyro": {
      "command": "node",
      "args": [
        "<home>/.gemini/antigravity/mcp-servers/agyro/server.mjs"
      ],
      "env": {
        "SMART_ROUTER_CONFIG": "<home>/.gemini/antigravity/mcp-servers/agyro/models.json"
      }
    }
  }
}
```

- **Zero `auto_approve`:** Never add `auto_approve` or `mcp(*)` bypass rules.
- **Never edit `config.json`:** MCP server registration belongs strictly in `mcp_config.json`.
- **Customize routes:** Open `~/.gemini/antigravity/mcp-servers/agyro/models.json`, set `enabled: false` on providers/CLIs you don't use, and replace placeholder paths in `acpEngines` (`path/to/...`) if you enable local ACP CLIs. Changes hot-reload on every tool call.

---

## Verification & Opening the Panel

From the cloned repository root, run all eight local verification suites:

```bash
node router/test/selftest.mjs
node --test router/test/router-v2.test.mjs
node --test router/test/pro-capabilities.test.mjs
node --test router/test/context-pack.test.mjs
node --test router/test/circuit-breaker.test.mjs
node --test router/test/v3-sota.test.mjs
node --test router/test/v32-sota.test.mjs
node --test plugins/harness-guardrails/test/safety-guard.test.mjs
```

All eight suites run offline with zero real credentials and verify cascade logic, circuit breakers, context compression, v3/v3.2 SOTA routing, environment sanitization (`ANTIGRAVITY_CSRF_TOKEN` / `GOOGLE_*` stripping), secret redaction, and `harness-guardrails` deny rules.

Once verified:
1. Reload or restart **Google Antigravity**.
2. Open the **agyro** MCP App panel from the `+` menu / sidebar (or invoke `open_router_panel`) to inspect enabled routes, check key availability, test active routes (`test_active`), and view **Usage & Limits**.
