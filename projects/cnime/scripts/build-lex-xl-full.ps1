[CmdletBinding()]
param(
    [string]$DataRoot,

    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
if ([string]::IsNullOrWhiteSpace($DataRoot)) {
    $DataRoot = Join-Path $projectRoot 'data-local'
}

$externalOutput = @(& (Join-Path $PSScriptRoot 'build-lex-xl-external.ps1') `
    -DataRoot $DataRoot 2>&1)
if ($LASTEXITCODE -ne 0) {
    throw "LEX-XL external stage failed: $($externalOutput -join [Environment]::NewLine)"
}
$external = ($externalOutput | Where-Object {
    $_ -is [string] -and $_.StartsWith('{')
} | Select-Object -Last 1) | ConvertFrom-Json
if ([string]$external.status -ne 'passed') {
    throw 'LEX-XL external stage did not return a passing result'
}

$arguments = @(
    '-NoProfile',
    '-ExecutionPolicy', 'Bypass',
    '-File', (Join-Path $PSScriptRoot 'build-lex-xl.ps1'),
    '-DataRoot', $DataRoot,
    '-ExternalOverlayPath', [string]$external.external_overlay
)
if ($SkipBuild) {
    $arguments += '-SkipBuild'
}
$lexiconOutput = @(& pwsh @arguments 2>&1)
if ($LASTEXITCODE -ne 0) {
    throw "LEX-XL lexicon stage failed: $($lexiconOutput -join [Environment]::NewLine)"
}
$lexicon = ($lexiconOutput | Where-Object {
    $_ -is [string] -and $_.StartsWith('{')
} | Select-Object -Last 1) | ConvertFrom-Json
if ([string]$lexicon.status -ne 'passed') {
    throw 'LEX-XL lexicon stage did not return a passing result'
}

[ordered]@{
    status = 'passed'
    slice = 'LEX-XL-full-reproducible-candidate'
    release_eligible = $false
    external = $external
    lexicon = $lexicon
} | ConvertTo-Json -Depth 10 -Compress | Write-Output
