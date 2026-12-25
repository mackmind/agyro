<#
.SYNOPSIS
Creates a non-invasive Git shadow-ref snapshot (refs/agy-checkpoints/*) of the working tree
without touching HEAD, staging (.git/index), branch history, or Git hooks.

.DESCRIPTION
Captures both tracked modifications and untracked (non-ignored) files using a temporary
GIT_INDEX_FILE copy, git write-tree, and git commit-tree. 100% Antigravity ToS-compliant
(never touches AGY state or databases).

.PARAMETER RepoPath
Target Git repository path (defaults to current directory).

.PARAMETER Label
Optional short label for the snapshot (sanitized to [a-zA-Z0-9_-]).

.PARAMETER Keep
Maximum number of shadow checkpoints to retain (oldest are pruned; default 20, 0 = keep all).

.PARAMETER List
List existing shadow checkpoints instead of creating a new one.
#>
[CmdletBinding()]
param(
    [string]$RepoPath = (Get-Location).Path,
    [string]$Label = "snap",
    [int]$Keep = 20,
    [switch]$List
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8

function Invoke-Git {
    param(
        [string[]]$GitArgs,
        [hashtable]$ExtraEnv = @{},
        [switch]$AllowFail
    )
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = "git"
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
    $psi.StandardErrorEncoding = [System.Text.Encoding]::UTF8
    [void]$psi.ArgumentList.Add("-C")
    [void]$psi.ArgumentList.Add($RepoPath)
    foreach ($a in $GitArgs) {
        [void]$psi.ArgumentList.Add($a)
    }
    foreach ($k in $ExtraEnv.Keys) {
        $psi.Environment[$k] = [string]$ExtraEnv[$k]
    }
    $proc = [System.Diagnostics.Process]::new()
    $proc.StartInfo = $psi
    try {
        [void]$proc.Start()
        $outTask = $proc.StandardOutput.ReadToEndAsync()
        $errTask = $proc.StandardError.ReadToEndAsync()
        $proc.WaitForExit()
        $stdout = $outTask.GetAwaiter().GetResult()
        $stderr = $errTask.GetAwaiter().GetResult()
        $code = $proc.ExitCode
    } finally {
        $proc.Dispose()
    }
    if ($AllowFail) {
        return [PSCustomObject]@{
            ExitCode = $code
            StdOut   = $stdout.Trim()
            StdErr   = $stderr.Trim()
        }
    }
    if ($code -ne 0) {
        $detail = if ($stderr.Trim()) { $stderr.Trim() } else { $stdout.Trim() }
        throw "git $($GitArgs -join ' ') failed (exit $code): $detail"
    }
    return $stdout.Trim()
}

if (-not (Test-Path -LiteralPath $RepoPath)) {
    throw "Repository path does not exist: $RepoPath"
}

$topLevel = Invoke-Git @("rev-parse", "--show-toplevel")
$RepoPath = $topLevel

if ($List) {
    $refsRaw = Invoke-Git @("for-each-ref", "--sort=-committerdate", "--format=%(refname:short)`t%(objectname:short)`t%(committerdate:iso8601)`t%(subject)", "refs/agy-checkpoints/")
    if (-not $refsRaw) {
        Write-Host "No shadow checkpoints found in $RepoPath"
    } else {
        $refsRaw -split "`r?`n" | Where-Object { $_ } | ForEach-Object { Write-Host $_ }
    }
    exit 0
}

$safeLabel = ($Label -replace '[^a-zA-Z0-9_-]', '-').Trim('-')
if (-not $safeLabel) { $safeLabel = "snap" }
$ts = (Get-Date).ToUniversalTime().ToString("yyyyMMdd-HHmmss-fff")
$refName = "refs/agy-checkpoints/$ts-$safeLabel"
$suffix = 1
while ((Invoke-Git @("rev-parse", "--verify", "--quiet", $refName) -AllowFail).ExitCode -eq 0) {
    $refName = "refs/agy-checkpoints/$ts-$safeLabel-$suffix"
    $suffix++
}

$gitDirRaw = Invoke-Git @("rev-parse", "--git-dir")
$gitDir = if ([System.IO.Path]::IsPathRooted($gitDirRaw)) { $gitDirRaw } else { Join-Path $RepoPath $gitDirRaw }
$realIndex = Join-Path $gitDir "index"
$tmpIndex = Join-Path ([System.IO.Path]::GetTempPath()) ("agy-snap-index-" + [Guid]::NewGuid().ToString("N"))

try {
    if (Test-Path -LiteralPath $realIndex) {
        Copy-Item -LiteralPath $realIndex -Destination $tmpIndex -Force
    }
    $envMap = @{ GIT_INDEX_FILE = $tmpIndex }
    Invoke-Git @("add", "-A") $envMap | Out-Null
    $treeSha = Invoke-Git @("write-tree") $envMap

    $headCheck = Invoke-Git @("rev-parse", "--verify", "--quiet", "HEAD") -AllowFail
    $hasHead = ($headCheck.ExitCode -eq 0 -and [bool]$headCheck.StdOut)

    # Provide fallback identity only if Git user.name / user.email are unconfigured
    $commitEnv = @{}
    $cfgName = Invoke-Git @("config", "user.name") -AllowFail
    if ($cfgName.ExitCode -ne 0 -or -not $cfgName.StdOut) {
        $commitEnv["GIT_AUTHOR_NAME"] = "agy-snapshot"
        $commitEnv["GIT_COMMITTER_NAME"] = "agy-snapshot"
    }
    $cfgEmail = Invoke-Git @("config", "user.email") -AllowFail
    if ($cfgEmail.ExitCode -ne 0 -or -not $cfgEmail.StdOut) {
        $commitEnv["GIT_AUTHOR_EMAIL"] = "agy-snapshot@localhost"
        $commitEnv["GIT_COMMITTER_EMAIL"] = "agy-snapshot@localhost"
    }

    $msg = "[agy-checkpoint] $safeLabel ($ts UTC)"
    if ($hasHead) {
        $commitSha = Invoke-Git @("commit-tree", $treeSha, "-p", $headCheck.StdOut, "-m", $msg) $commitEnv
    } else {
        $commitSha = Invoke-Git @("commit-tree", $treeSha, "-m", $msg) $commitEnv
    }

    Invoke-Git @("update-ref", $refName, $commitSha) | Out-Null
    Write-Host "Snapshot saved: $refName -> $($commitSha.Substring(0, 10))"

    if ($Keep -gt 0) {
        $allRefsRaw = Invoke-Git @("for-each-ref", "--sort=-committerdate", "--format=%(refname)", "refs/agy-checkpoints/")
        $allRefs = @($allRefsRaw -split "`r?`n" | Where-Object { $_ })
        if ($allRefs.Count -gt $Keep) {
            foreach ($oldRef in $allRefs[$Keep..($allRefs.Count - 1)]) {
                Invoke-Git @("update-ref", "-d", $oldRef) -AllowFail | Out-Null
            }
        }
    }
} finally {
    if (Test-Path -LiteralPath $tmpIndex) {
        Remove-Item -LiteralPath $tmpIndex -Force -ErrorAction SilentlyContinue
    }
}
