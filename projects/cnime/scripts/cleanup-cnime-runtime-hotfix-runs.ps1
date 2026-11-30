[CmdletBinding()]
param(
    [string]$RunsRoot = (
        Join-Path $PSScriptRoot '..\artifacts\m0-5\runtime-hotfix-runs'
    ),
    [string]$ExceptRunRoot,
    [string]$EngineScratchRoot = (
        Join-Path ([IO.Path]::GetPathRoot($PSScriptRoot)) 'cnime-hotfix-gates'
    )
)

$ErrorActionPreference = 'Stop'
$runsRootFull = [IO.Path]::GetFullPath($RunsRoot).TrimEnd('\')
if (-not (Test-Path -LiteralPath $runsRootFull -PathType Container)) {
    [ordered]@{
        schema = 'cnime-runtime-hotfix-cleanup-v1'
        status = 'passed'
        removed_run_count = 0
        removed_bytes = 0
        removed_runs = @()
    } | ConvertTo-Json -Depth 5
    return
}
$exceptFull = if ([string]::IsNullOrWhiteSpace($ExceptRunRoot)) {
    $null
} else {
    [IO.Path]::GetFullPath($ExceptRunRoot).TrimEnd('\')
}
$removedRuns = [System.Collections.Generic.List[string]]::new()
$removedBytes = 0L

foreach ($directory in @(Get-ChildItem -LiteralPath $runsRootFull -Directory)) {
    $candidate = [IO.Path]::GetFullPath($directory.FullName).TrimEnd('\')
    if ($candidate -eq $exceptFull) {
        continue
    }
    $prefix = $runsRootFull + '\'
    if (-not $candidate.StartsWith(
        $prefix,
        [StringComparison]::OrdinalIgnoreCase
    )) {
        throw "Runtime-hotfix cleanup candidate escaped the runs root: $candidate"
    }
    $receiptPath = Join-Path $candidate 'result.json'
    if (-not (Test-Path -LiteralPath $receiptPath -PathType Leaf)) {
        continue
    }
    $receipt = Get-Content -LiteralPath $receiptPath -Raw | ConvertFrom-Json
    if ([string]$receipt.schema -ne 'cnime-runtime-hotfix-run-v1' -or
        [string]$receipt.status -ne 'failed' -or
        [IO.Path]::GetFullPath([string]$receipt.run_root).TrimEnd('\') -ne $candidate) {
        continue
    }
    $bytes = [int64](
        Get-ChildItem -LiteralPath $candidate -Recurse -File |
            Measure-Object Length -Sum
    ).Sum
    Remove-Item -LiteralPath $candidate -Recurse -Force
    if (Test-Path -LiteralPath $candidate) {
        throw "Failed to remove runtime-hotfix failed run: $candidate"
    }
    $removedBytes += $bytes
    $removedRuns.Add($candidate)
}
$scratchRootRemoved = $false
if (Test-Path -LiteralPath $EngineScratchRoot -PathType Container) {
    $scratchChildren = @(
        Get-ChildItem -LiteralPath $EngineScratchRoot -Force -ErrorAction Stop
    )
    if ($scratchChildren.Count -eq 0) {
        Remove-Item -LiteralPath $EngineScratchRoot -Force
        $scratchRootRemoved = -not (Test-Path -LiteralPath $EngineScratchRoot)
    }
}

[ordered]@{
    schema = 'cnime-runtime-hotfix-cleanup-v1'
    status = 'passed'
    removed_run_count = $removedRuns.Count
    removed_bytes = $removedBytes
    removed_runs = @($removedRuns)
    empty_engine_scratch_root_removed = $scratchRootRemoved
} | ConvertTo-Json -Depth 5
