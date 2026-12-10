[CmdletBinding()]
param(
    [string]$SourcePath,
    [string]$OutputPath = 'data-local\runs\corpus-audit',
    [ValidateSet('unverified', 'verified', 'rejected')]
    [string]$LicenseStatus = 'unverified',
    [ValidateSet('local-research-only', 'release-training')]
    [string]$IntendedUse = 'local-research-only'
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\cnime-data-layout.ps1')
$source = Resolve-CnimeDefaultSource `
    -ProjectRoot $projectRoot -SourcePath $SourcePath
$output = if ([System.IO.Path]::IsPathRooted($OutputPath)) {
    $OutputPath
}
else {
    Join-Path $projectRoot $OutputPath
}
$python = (Get-Command python -ErrorAction Stop).Source

& $python (Join-Path $PSScriptRoot 'audit-corpus.py') `
    --source $source `
    --out $output `
    --license-status $LicenseStatus `
    --intended-use $IntendedUse
if ($LASTEXITCODE -ne 0) {
    throw '语料审计失败。'
}

$reportPath = Join-Path $output 'corpus-audit.json'
$report = Get-Content -LiteralPath $reportPath -Raw | ConvertFrom-Json
if ($report.summary.technical_gate -ne 'pass') {
    throw "语料技术门未通过，下一步为 $($report.summary.next_step)。"
}

Write-Host "语料技术门通过；发布门为 $($report.summary.release_gate)，下一步为 $($report.summary.next_step)。" -ForegroundColor Green
