[CmdletBinding()]
param(
    [string]$OutputRoot,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$cargo = (Get-Command cargo -ErrorAction Stop).Source

if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $projectRoot 'artifacts\quality'
}
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$output = Join-Path ([IO.Path]::GetFullPath($OutputRoot)) "$stamp-q0-ranker-baseline"
New-Item -ItemType Directory -Path $output -Force | Out-Null

if (-not $SkipBuild) {
    Push-Location $projectRoot
    try {
        & $cargo build --release --offline -p cnime-lexicon -p cnime-dataset -p cnime-ftrl
        if ($LASTEXITCODE -ne 0) {
            throw 'Q0 排序数据或 FTRL 工具构建失败。'
        }
    }
    finally {
        Pop-Location
    }
}

$datasetTool = Join-Path $projectRoot 'target\release\cnime-dataset.exe'
$ftrlTool = Join-Path $projectRoot 'target\release\cnime-ftrl.exe'
$lexiconTool = Join-Path $projectRoot 'target\release\cnime-lexicon.exe'
$lexiconSource = Join-Path $projectRoot 'benchmarks\data\lexicon-prototype.tsv'
$lexicon = Join-Path $output 'ranking-fixture.lexicon'
$source = Join-Path $projectRoot 'benchmarks\fixtures\dataset'
foreach ($path in @($datasetTool, $ftrlTool, $lexiconTool, $lexiconSource, $source)) {
    if (-not (Test-Path -LiteralPath $path)) {
        throw "Q0 排序基线缺少输入: $path"
    }
}

& $lexiconTool compile --source $lexiconSource --out $lexicon
if ($LASTEXITCODE -ne 0) {
    throw 'Q0 排序专用工程词典生成失败。'
}
$dataset = Join-Path $output 'ranking.jsonl'
& $datasetTool build `
    --source $source `
    --lexicon $lexicon `
    --out $dataset `
    --domain mixed `
    --source-class synthetic `
    --context-chars 64 `
    --top-k 16 `
    --min-candidates 2 `
    --max-cases 10000
if ($LASTEXITCODE -ne 0) {
    throw 'Q0 排序工程数据生成失败。'
}
$flat = [IO.Path]::ChangeExtension($dataset, '.tsv')
$model = Join-Path $output 'ftrl-v2.bin'
& $ftrlTool train `
    --data $flat `
    --out $model `
    --epochs 40 `
    --dimension 262144
if ($LASTEXITCODE -ne 0) {
    throw 'Q0 FTRL v2 训练失败。'
}

$testOutput = Join-Path $output 'test'
& $ftrlTool evaluate `
    --model $model `
    --data $flat `
    --out $testOutput `
    --split test
if ($LASTEXITCODE -ne 0) {
    throw 'Q0 FTRL v2 冻结测试评估失败。'
}
$validationOutput = Join-Path $output 'validation'
& $ftrlTool evaluate `
    --model $model `
    --data $flat `
    --out $validationOutput `
    --split validation
if ($LASTEXITCODE -ne 0) {
    throw 'Q0 FTRL v2 验证集评估失败。'
}

$testCase = Import-Csv -LiteralPath $flat -Delimiter "`t" |
    Where-Object split -eq 'test' |
    Select-Object -First 1
if ($null -eq $testCase) {
    throw 'Q0 排序工程数据没有 test case。'
}
& $ftrlTool explain `
    --model $model `
    --data $flat `
    --case-id ([string]$testCase.case_id) `
    --top-features 12 `
    --out (Join-Path $output 'test-explanation.tsv')
if ($LASTEXITCODE -ne 0) {
    throw 'Q0 FTRL v2 特征解释失败。'
}

function Get-Sha256([string]$Path) {
    (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToUpperInvariant()
}

$auditPath = Join-Path $testOutput 'data-audit.json'
$evaluationPath = Join-Path $testOutput 'evaluation.json'
$audit = Get-Content -LiteralPath $auditPath -Raw | ConvertFrom-Json
$evaluation = Get-Content -LiteralPath $evaluationPath -Raw | ConvertFrom-Json
$promotion = if ([bool]$audit.eligible_for_product_quality_claim) {
    'eligible'
} else {
    'blocked'
}
$result = [ordered]@{
    schema = 'cnime-q0-ranker-baseline-v1'
    status = 'engineering-passed'
    product_quality_promotion = $promotion
    product_quality_claim = $false
    promotion_blockers = @($audit.promotion_blockers)
    feature_schema = 2
    dataset = [ordered]@{
        path = $flat
        sha256 = Get-Sha256 $flat
        audit = $audit
    }
    model = [ordered]@{
        path = $model
        bytes = (Get-Item -LiteralPath $model).Length
        sha256 = Get-Sha256 $model
    }
    test = $evaluation
    evidence_directory = $output
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
}
$resultPath = Join-Path $output 'result.json'
$result | ConvertTo-Json -Depth 12 |
    Set-Content -LiteralPath $resultPath -Encoding utf8
$result | ConvertTo-Json -Depth 12
