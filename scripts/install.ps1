#Requires -Version 5.1
[CmdletBinding()]
param(
    [string]$InstallDir = (Join-Path $HOME '.gemini/antigravity/mcp-servers/agyro'),
    [switch]$WithPlugins,
    [switch]$MergeMcp,
    [switch]$Help
)

$ErrorActionPreference = 'Stop'

if ($Help) {
    Write-Host @"
agyro Windows Installer

Usage:
  .\scripts\install.ps1 [-InstallDir <path>] [-WithPlugins] [-MergeMcp] [-Help]

Options:
  -InstallDir <path>   Target router directory (default: ~/.gemini/antigravity/mcp-servers/agyro)
  -WithPlugins         Also install plugins/agyro, plugins/harness-guardrails, and plugins/freebuff-bridge into ~/.gemini/config/plugins/
  -MergeMcp            Back up ~/.gemini/config/mcp_config.json (.bak) and merge the agyro MCP entry
  -Help                Show this help message

Safety guarantees:
  - Never overwrites existing models.json or runs/
  - Never touches ~/.gemini/config/config.json
  - Never adds auto_approve or mcp(*)
"@
    exit 0
}

function Fail([string]$Message) {
    Write-Error $Message
    exit 1
}

# 1. Verify Node.js >= 20
$nodeCmd = Get-Command node -ErrorAction SilentlyContinue
if (-not $nodeCmd) {
    Fail 'Node.js >= 20 is required but "node" was not found in PATH. Install Node.js 20+ from https://nodejs.org/ and re-run.'
}

$nodeVersionRaw = (& $nodeCmd.Source -v).Trim()
if ($nodeVersionRaw -notmatch '^v?(\d+)\.') {
    Fail "Unable to parse Node.js version: $nodeVersionRaw"
}
$nodeMajor = [int]$Matches[1]
if ($nodeMajor -lt 20) {
    Fail "Node.js >= 20 is required (found $nodeVersionRaw). Please upgrade Node.js and re-run."
}
Write-Host "[agyro] Node.js $nodeVersionRaw OK"

# 2. Locate repository root
$RepoRoot = Split-Path -Parent $PSScriptRoot
$SourceRouter = Join-Path $RepoRoot 'router'
if (-not (Test-Path -LiteralPath (Join-Path $SourceRouter 'server.mjs'))) {
    Fail "Could not find router/server.mjs relative to script location ($RepoRoot)."
}

# Resolve target install directory
$ResolvedInstallDir = [System.IO.Path]::GetFullPath($InstallDir)
New-Item -ItemType Directory -Force -Path $ResolvedInstallDir | Out-Null
Write-Host "[agyro] Installing router into: $ResolvedInstallDir"

# 3. Copy router/ cleanly (excluding node_modules/, runs/, and runtime config/state files)
$ExcludedTopDirs = @('node_modules', 'runs')
$PreservedFiles = @('models.json', 'models.local.json', 'cooldowns.json', 'usage-ledger.jsonl')

function Copy-RouterTree {
    param(
        [string]$SrcDir,
        [string]$DstDir,
        [bool]$IsRoot = $false
    )
    New-Item -ItemType Directory -Force -Path $DstDir | Out-Null
    foreach ($entry in Get-ChildItem -LiteralPath $SrcDir -Force) {
        if ($entry.PSIsContainer) {
            if ($IsRoot -and ($ExcludedTopDirs -contains $entry.Name)) {
                continue
            }
            if ($entry.Name -eq 'node_modules') {
                continue
            }
            Copy-RouterTree -SrcDir $entry.FullName -DstDir (Join-Path $DstDir $entry.Name) -IsRoot $false
        } else {
            if ($IsRoot -and ($PreservedFiles -contains $entry.Name)) {
                continue
            }
            Copy-Item -LiteralPath $entry.FullName -Destination (Join-Path $DstDir $entry.Name) -Force
        }
    }
}

Copy-RouterTree -SrcDir $SourceRouter -DstDir $ResolvedInstallDir -IsRoot $true

# 4. Copy assets/agyro-icon.svg and assets/agyro-icon.png into <installDir>/assets/
$SourceAssets = Join-Path $RepoRoot 'assets'
$TargetAssets = Join-Path $ResolvedInstallDir 'assets'
New-Item -ItemType Directory -Force -Path $TargetAssets | Out-Null
foreach ($assetName in @('agyro-icon.svg', 'agyro-icon.png')) {
    $srcAsset = Join-Path $SourceAssets $assetName
    if (Test-Path -LiteralPath $srcAsset) {
        Copy-Item -LiteralPath $srcAsset -Destination (Join-Path $TargetAssets $assetName) -Force
    }
}

# 4b. Copy native Rust release binaries (if built) into <installDir>/bin/
$SourceRustRelease = Join-Path (Join-Path (Join-Path $RepoRoot 'rust') 'target') 'release'
$TargetBin = Join-Path $ResolvedInstallDir 'bin'
$NativeExePath = Join-Path $TargetBin 'agyro.exe'
$UseNativeBinary = $false
if (Test-Path -LiteralPath (Join-Path $SourceRustRelease 'agyro.exe')) {
    New-Item -ItemType Directory -Force -Path $TargetBin | Out-Null
    foreach ($exeName in @('agyro.exe', 'agyro-hook.exe', 'agyro-bridge.exe')) {
        $srcExe = Join-Path $SourceRustRelease $exeName
        if (Test-Path -LiteralPath $srcExe) {
            Copy-Item -LiteralPath $srcExe -Destination (Join-Path $TargetBin $exeName) -Force
        }
    }
    $UseNativeBinary = Test-Path -LiteralPath $NativeExePath
    if ($UseNativeBinary) {
        Write-Host "[agyro] Installed native Rust binaries into: $TargetBin"
    }
}

# 5. Initialize models.json only if missing (never overwrite existing models.json)
$TargetModels = Join-Path $ResolvedInstallDir 'models.json'
$ExampleModels = Join-Path $ResolvedInstallDir 'models.example.json'
if (-not (Test-Path -LiteralPath $TargetModels)) {
    if (Test-Path -LiteralPath $ExampleModels) {
        Copy-Item -LiteralPath $ExampleModels -Destination $TargetModels
        Write-Host "[agyro] Created $TargetModels from models.example.json"
    } else {
        Write-Warning "models.example.json not found at $ExampleModels"
    }
} else {
    Write-Host "[agyro] Preserved existing models.json at $TargetModels"
}

# 6. Optional plugins copy (never touches ~/.gemini/config/config.json)
$InstallDirForward = $ResolvedInstallDir.Replace('\', '/')
$ServerForward = "$InstallDirForward/server.mjs"
$ModelsForward = "$InstallDirForward/models.json"
$GeminiConfigDir = Join-Path $HOME '.gemini/config'
if ($WithPlugins) {
    $PluginsTargetDir = Join-Path $GeminiConfigDir 'plugins'
    New-Item -ItemType Directory -Force -Path $PluginsTargetDir | Out-Null
    foreach ($pluginName in @('agyro', 'harness-guardrails', 'freebuff-bridge')) {
        $srcPlugin = Join-Path (Join-Path $RepoRoot 'plugins') $pluginName
        $dstPlugin = Join-Path $PluginsTargetDir $pluginName
        if (Test-Path -LiteralPath $srcPlugin) {
            New-Item -ItemType Directory -Force -Path $dstPlugin | Out-Null
            Copy-Item -Path (Join-Path $srcPlugin '*') -Destination $dstPlugin -Recurse -Force
            if ($pluginName -eq 'agyro') {
                $pluginMcp = @{
                    mcpServers = @{
                        router = @{
                            command = 'node'
                            args    = @($ServerForward)
                            env     = @{ AGYRO_CONFIG = $ModelsForward }
                        }
                    }
                } | ConvertTo-Json -Depth 5
                Set-Content -LiteralPath (Join-Path $dstPlugin 'mcp_config.json') -Value $pluginMcp -Encoding UTF8
            }
            Write-Host "[agyro] Installed plugin: $dstPlugin"
        } else {
            Write-Warning "Plugin directory not found: $srcPlugin"
        }
    }
}

# 7. Prepare forward-slash paths for mcp_config.json

$SnippetObj = @{
    mcpServers = @{
        agyro = @{
            command = 'node'
            args    = @($ServerForward)
            env     = @{
                SMART_ROUTER_CONFIG = $ModelsForward
            }
        }
    }
}
$SnippetJson = $SnippetObj | ConvertTo-Json -Depth 5

# 8. Optional safe merge into ~/.gemini/config/mcp_config.json using node (zero external deps)
if ($MergeMcp) {
    New-Item -ItemType Directory -Force -Path $GeminiConfigDir | Out-Null
    $McpConfigPath = Join-Path $GeminiConfigDir 'mcp_config.json'
    if (Test-Path -LiteralPath $McpConfigPath) {
        $BackupPath = "$McpConfigPath.bak"
        Copy-Item -LiteralPath $McpConfigPath -Destination $BackupPath -Force
        Write-Host "[agyro] Backed up existing mcp_config.json to: $BackupPath"
    }

    $mergeScript = @'
const fs = require('node:fs');
const [mcpPath, serverPath, modelsPath] = process.argv.slice(1);
let cfg = {};
if (fs.existsSync(mcpPath)) {
  const raw = fs.readFileSync(mcpPath, 'utf8').replace(/^\uFEFF/, '').trim();
  if (raw) {
    cfg = JSON.parse(raw);
  }
}
if (!cfg || typeof cfg !== 'object' || Array.isArray(cfg)) {
  throw new Error('mcp_config.json root must be a JSON object');
}
if (!cfg.mcpServers || typeof cfg.mcpServers !== 'object' || Array.isArray(cfg.mcpServers)) {
  cfg.mcpServers = {};
}
cfg.mcpServers.agyro = {
  command: 'node',
  args: [serverPath],
  env: {
    SMART_ROUTER_CONFIG: modelsPath
  }
};
fs.writeFileSync(mcpPath, JSON.stringify(cfg, null, 2) + '\n', 'utf8');
'@
    & $nodeCmd.Source -e $mergeScript $McpConfigPath $ServerForward $ModelsForward
    if ($LASTEXITCODE -ne 0) {
        Fail 'Failed to merge agyro entry into mcp_config.json.'
    }
    Write-Host "[agyro] Safely merged 'agyro' entry into: $McpConfigPath"
}

Write-Host ''
Write-Host '[agyro] mcp_config.json snippet:'
Write-Host $SnippetJson
Write-Host ''
Write-Host '[agyro] Next steps:'
Write-Host "  1. Set environment variables for the providers you want to use (see INSTALL.md or the in-panel API Keys menu)."
Write-Host "  2. Edit $ModelsForward to enable/disable routes or point to your local ACP CLI paths."
if (-not $MergeMcp) {
    Write-Host "  3. Add the snippet above to ~/.gemini/config/mcp_config.json (or re-run with -MergeMcp)."
}
