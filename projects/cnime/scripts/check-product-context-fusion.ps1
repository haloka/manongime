[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$InstallSetPath,
    [string]$EvaluationRunPath,
    [string]$OutputRoot,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\resolve-tools.ps1')
. (Join-Path $PSScriptRoot 'lib\cnime-data-layout.ps1')
. (Join-Path $PSScriptRoot 'lib\m0-5-install-set.ps1')
$dataRoot = Resolve-CnimeDataRoot -ProjectRoot $projectRoot
$installSet = Get-CnimeM05ValidatedInstallSet $InstallSetPath
if ($null -eq $installSet.composition_ranker -or
    $null -eq $installSet.exact_context_ranker -or
    $null -eq $installSet.exact_context_index) {
    throw 'Product context fusion requires composition and exact-context assets.'
}

$exactModelSha256 = Get-CnimeM05FileSha256 $installSet.exact_context_ranker
$exactIndexSha256 = Get-CnimeM05FileSha256 $installSet.exact_context_index
if ([string]::IsNullOrWhiteSpace($EvaluationRunPath)) {
    $matches = @(
        Get-ChildItem -LiteralPath (Join-Path $dataRoot 'runs\composition-ranker') `
            -Directory |
            Where-Object {
                $model = Join-Path $_.FullName 'exact-context-ranker.ftrl'
                $index = Join-Path $_.FullName 'exact-context-index.bin'
                $validation = Join-Path $_.FullName 'validation.tsv'
                $test = Join-Path $_.FullName 'test.tsv'
                (Test-Path -LiteralPath $model -PathType Leaf) -and
                (Test-Path -LiteralPath $index -PathType Leaf) -and
                (Test-Path -LiteralPath $validation -PathType Leaf) -and
                (Test-Path -LiteralPath $test -PathType Leaf) -and
                (Get-CnimeM05FileSha256 $model) -eq $exactModelSha256 -and
                (Get-CnimeM05FileSha256 $index) -eq $exactIndexSha256
            } |
            Sort-Object LastWriteTimeUtc -Descending
    )
    if ($matches.Count -eq 0) {
        throw 'Could not discover held-out data for the selected exact-context assets.'
    }
    $EvaluationRunPath = $matches[0].FullName
}
$evaluationRun = (Resolve-Path -LiteralPath $EvaluationRunPath).Path
$validationData = Join-Path $evaluationRun 'validation.tsv'
$testData = Join-Path $evaluationRun 'test.tsv'
foreach ($required in @($validationData, $testData)) {
    if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
        throw "Missing product context held-out data: $required"
    }
}

$cargo = Resolve-CnimeCargo -Required
if (-not $SkipBuild) {
    Push-Location $projectRoot
    try {
        & $cargo build --release --offline -p cnime-ftrl
        if ($LASTEXITCODE -ne 0) {
            throw 'Product context fusion evaluator failed to build.'
        }
    }
    finally {
        Pop-Location
    }
}
$tool = Join-Path $projectRoot 'target\release\cnime-ftrl.exe'
if (-not (Test-Path -LiteralPath $tool -PathType Leaf)) {
    throw "Missing product context fusion evaluator: $tool"
}
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $dataRoot 'evidence\context-fusion-gates'
}
$output = Join-Path ([IO.Path]::GetFullPath($OutputRoot)) (
    [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss') + '-' +
    [Guid]::NewGuid().ToString('N')
)
New-Item -ItemType Directory -Path $output -Force | Out-Null

$reports = [ordered]@{}
foreach ($split in @('validation', 'test')) {
    $data = if ($split -eq 'validation') { $validationData } else { $testData }
    $reportPath = Join-Path $output "$split.json"
    & $tool evaluate-exact-context `
        --model ([string]$installSet.exact_context_ranker) `
        --guard-model ([string]$installSet.composition_ranker) `
        --context-index ([string]$installSet.exact_context_index) `
        --data $data `
        --out $reportPath `
        --split $split
    if ($LASTEXITCODE -ne 0) {
        throw "Product context fusion $split evaluation failed."
    }
    $report = Get-Content -LiteralPath $reportPath -Raw | ConvertFrom-Json
    if ([string]$report.schema -ne 'cnime-exact-context-evaluation-v1' -or
        [int]$report.cases -lt 50000 -or
        [double]$report.model_top1 -lt [double]$report.base_top1 -or
        [int]$report.improved -le [int]$report.regressed -or
        [int]$report.activated -le 0) {
        throw "Product context fusion $split gate regressed."
    }
    $reports[$split] = $report
}

$result = [ordered]@{
    schema = 'cnime-product-context-fusion-gate-v1'
    status = 'passed'
    created_at_utc = [DateTime]::UtcNow.ToString('o')
    generation_id = [string]$installSet.payload_id
    exact_context_ranker_sha256 = $exactModelSha256
    exact_context_index_sha256 = $exactIndexSha256
    composition_guard_sha256 = Get-CnimeM05FileSha256 $installSet.composition_ranker
    evaluation_run = $evaluationRun
    validation_data_sha256 = Get-CnimeM05FileSha256 $validationData
    test_data_sha256 = Get-CnimeM05FileSha256 $testData
    validation = $reports.validation
    test = $reports.test
    gates = @(
        'at-least-50000-cases-per-split',
        'model-top1-not-below-base',
        'improvements-exceed-regressions',
        'nonzero-activation'
    )
    evidence = $null
}
$resultPath = Join-Path $output 'result.json'
$result.evidence = $resultPath
$result | ConvertTo-Json -Depth 8 |
    Set-Content -LiteralPath $resultPath -Encoding utf8
$result | ConvertTo-Json -Depth 8 -Compress
