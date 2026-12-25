<#
.SYNOPSIS
Safely restores the working tree from a Git shadow-ref snapshot (refs/agy-checkpoints/*).

.DESCRIPTION
Never runs git reset --hard HEAD~1 and never touches branch history, HEAD, .git/index,
or Antigravity state. Before restoring, shows git diff --stat, creates an automatic
pre-restore backup snapshot, and asks for confirmation unless -Force is passed.

.PARAMETER RepoPath
Target Git repository path (defaults to current directory).

.PARAMETER Ref
Target checkpoint ref (full or short name). Defaults to the most recent refs/agy-checkpoints/* ref.

.PARAMETER Force
Skip interactive confirmation prompt (still creates automatic pre-restore backup).

.PARAMETER CleanUntracked
Also remove untracked (non-ignored) files not present in the target snapshot.
#>
[CmdletBinding()]
param(
    [string]$RepoPath = (Get-Location).Path,
    [string]$Ref = "",
    [switch]$Force,
    [switch]$CleanUntracked
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8

function Invoke-Git {
    param(
        [string[]]$GitArgs,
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

function Remove-EmptyParentDirs {
    param(
        [string]$FilePath,
        [string]$RepoRoot
    )
    $rootNorm = [System.IO.Path]::GetFullPath($RepoRoot).TrimEnd('\', '/')
    $dir = [System.IO.Path]::GetDirectoryName([System.IO.Path]::GetFullPath($FilePath))
    while ($dir -and $dir.Length -gt $rootNorm.Length -and $dir.StartsWith($rootNorm + [System.IO.Path]::DirectorySeparatorChar, [System.StringComparison]::OrdinalIgnoreCase)) {
        if ([System.IO.Path]::GetFileName($dir) -eq ".git") { break }
        if (Test-Path -LiteralPath $dir) {
            $children = @(Get-ChildItem -LiteralPath $dir -Force -ErrorAction SilentlyContinue)
            if ($children.Count -eq 0) {
                Remove-Item -LiteralPath $dir -Force -ErrorAction SilentlyContinue
            } else {
                break
            }
        }
        $dir = [System.IO.Path]::GetDirectoryName($dir)
    }
}

if (-not (Test-Path -LiteralPath $RepoPath)) {
    throw "Repository path does not exist: $RepoPath"
}

$topRes = Invoke-Git @("rev-parse", "--show-toplevel") -AllowFail
if ($topRes.ExitCode -ne 0 -or -not $topRes.StdOut) {
    throw "Not a git repository: $RepoPath"
}
$RepoPath = $topRes.StdOut

if (-not $Ref) {
    $latestRaw = Invoke-Git @("for-each-ref", "--sort=-committerdate", "--count=1", "--format=%(refname)", "refs/agy-checkpoints/")
    if (-not $latestRaw) {
        throw "No shadow checkpoints found under refs/agy-checkpoints/ in $RepoPath"
    }
    $Ref = ($latestRaw -split "`r?`n")[0].Trim()
} elseif (-not $Ref.StartsWith("refs/")) {
    $candidate = "refs/$Ref"
    if ((Invoke-Git @("rev-parse", "--verify", "--quiet", "$candidate^{commit}") -AllowFail).ExitCode -eq 0) {
        $Ref = $candidate
    } else {
        $candidate2 = "refs/agy-checkpoints/$Ref"
        if ((Invoke-Git @("rev-parse", "--verify", "--quiet", "$candidate2^{commit}") -AllowFail).ExitCode -eq 0) {
            $Ref = $candidate2
        }
    }
}

$targetRes = Invoke-Git @("rev-parse", "--verify", "--quiet", "$Ref^{commit}") -AllowFail
if ($targetRes.ExitCode -ne 0 -or -not $targetRes.StdOut) {
    throw "Checkpoint ref not found: $Ref"
}
$targetSha = $targetRes.StdOut

Write-Host "Target snapshot: $Ref ($($targetSha.Substring(0, 10)))"
Write-Host "Diff summary (current working tree vs snapshot):"
$diffRes = Invoke-Git @("-c", "core.quotePath=false", "diff", "--stat", $targetSha) -AllowFail
if ($diffRes.StdOut) {
    Write-Host $diffRes.StdOut
}

if (-not $Force) {
    $ans = Read-Host "Restore working tree to $Ref? (y/N)"
    if ($ans -notin @("y", "Y", "yes", "YES")) {
        Write-Host "Restore cancelled."
        exit 0
    }
}

# Automatic pre-restore safety backup
$snapScript = Join-Path $PSScriptRoot "agy-snap.ps1"
if (Test-Path -LiteralPath $snapScript) {
    & $snapScript -RepoPath $RepoPath -Label "pre-restore" -Keep 30 | Out-Host
}

# Build normalized set of files present in the target snapshot (UTF-8 unquoted)
$snapFiles = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
$treeListRaw = Invoke-Git @("-c", "core.quotePath=false", "ls-tree", "-r", "--name-only", $targetSha)
foreach ($line in ($treeListRaw -split "`r?`n")) {
    if ($line) {
        [void]$snapFiles.Add(($line -replace '/', '\'))
    }
}

# Restore files from snapshot tree into working directory ONLY (never touches HEAD or real .git/index).
# Skip git restore when snapshot tree is empty (otherwise git exits 1 with "pathspec '.' did not match").
if ($snapFiles.Count -gt 0) {
    Invoke-Git @("restore", "--source=$targetSha", "--worktree", "--", ".") | Out-Null
}

# Remove tracked working-tree files absent from the snapshot (e.g. deleted before snapshot or committed later)
$trackedRaw = Invoke-Git @("-c", "core.quotePath=false", "ls-files") -AllowFail
if ($trackedRaw.ExitCode -eq 0 -and $trackedRaw.StdOut) {
    foreach ($t in ($trackedRaw.StdOut -split "`r?`n")) {
        if (-not $t) { continue }
        $norm = $t -replace '/', '\'
        if (-not $snapFiles.Contains($norm)) {
            $full = Join-Path $RepoPath $norm
            if (Test-Path -LiteralPath $full -PathType Leaf) {
                Remove-Item -LiteralPath $full -Force
                Remove-EmptyParentDirs -FilePath $full -RepoRoot $RepoPath
            }
        }
    }
}

if ($CleanUntracked) {
    # Remove untracked (non-ignored) files not present in the snapshot
    $untrackedRaw = Invoke-Git @("-c", "core.quotePath=false", "ls-files", "--others", "--exclude-standard")
    foreach ($u in ($untrackedRaw -split "`r?`n")) {
        if (-not $u) { continue }
        $norm = $u -replace '/', '\'
        if (-not $snapFiles.Contains($norm)) {
            $full = Join-Path $RepoPath $norm
            if (Test-Path -LiteralPath $full -PathType Leaf) {
                Remove-Item -LiteralPath $full -Force
                Remove-EmptyParentDirs -FilePath $full -RepoRoot $RepoPath
            }
        }
    }
}

Write-Host "Restored working tree from $Ref (HEAD and branch history untouched)."
