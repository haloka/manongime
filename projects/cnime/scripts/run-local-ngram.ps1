[CmdletBinding()]
param(
    [string]$TokenizedPath,
    [string]$WorkPath = 'data-local\cache\ngram-encoded',
    [string]$ModelPath = 'data-local\runs\ngram-candidate',
    [int]$MinimumTokenCount = 2,
    [int]$MaximumVocabulary = 200000,
    [string]$Thresholds = '1,3,5,8,12',
    [int]$TopK = 3,
    [switch]$RequireEmptyOutput
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\resolve-tools.ps1')
. (Join-Path $PSScriptRoot 'lib\cnime-data-layout.ps1')
function Resolve-ProjectPath([string]$Path) {
    if ([System.IO.Path]::IsPathRooted($Path)) { return $Path }
    return Join-Path $projectRoot $Path
}

$cargo = Resolve-CnimeCargo -Required
& $cargo build --manifest-path (Join-Path $projectRoot 'Cargo.toml') `
    --release -p cnime-ngram --offline
if ($LASTEXITCODE -ne 0) { throw 'cnime-ngram release 构建失败。' }
$tool = Join-Path $projectRoot 'target\release\cnime-ngram.exe'
$tokenized = if ([string]::IsNullOrWhiteSpace($TokenizedPath)) {
    Join-Path (
        Resolve-CnimeDataChannel `
            -ProjectRoot $projectRoot -Channel 'local-corpus-current'
    ) 'tokenized'
} else {
    Resolve-ProjectPath $TokenizedPath
}
$work = Resolve-ProjectPath $WorkPath
$model = Resolve-ProjectPath $ModelPath
$tokenizedManifestPath = Join-Path $tokenized 'tokenized-corpus.json'
if (-not (Test-Path -LiteralPath $tokenizedManifestPath -PathType Leaf)) {
    throw "Tokenized corpus manifest is missing: $tokenizedManifestPath"
}
$tokenizedManifest = Get-Content -LiteralPath $tokenizedManifestPath -Raw | ConvertFrom-Json
if ($tokenizedManifest.schema_version -ne 1 -or
    [string]::IsNullOrWhiteSpace($tokenizedManifest.tokenized_content_id)) {
    throw 'Tokenized corpus manifest is not content-addressed.'
}
foreach ($split in @('train', 'validation', 'test')) {
    $input = Join-Path $tokenized "$split.tokens.txt"
    if (-not (Test-Path -LiteralPath $input -PathType Leaf)) {
        throw "Tokenized split is missing: $input"
    }
    $actual = (Get-FileHash -LiteralPath $input -Algorithm SHA256).Hash
    $expected = $tokenizedManifest.splits.$split.sha256
    if ($actual -ne $expected) {
        throw "Tokenized split hash mismatch: $split"
    }
}
if ($RequireEmptyOutput -and
    ((Test-Path -LiteralPath $work) -or (Test-Path -LiteralPath $model))) {
    throw 'Immutable n-gram output path already exists.'
}

$encodeTime = Measure-Command {
    & $tool encode `
        --source $tokenized `
        --out $work `
        --min-count $MinimumTokenCount `
        --max-vocab $MaximumVocabulary
    if ($LASTEXITCODE -ne 0) { throw 'n-gram token 编码失败。' }
}

$trainTime = Measure-Command {
    & $tool train `
        --encoded (Join-Path $work 'train.tokens.bin') `
        --vocab (Join-Path $work 'vocab.tsv') `
        --out $model `
        --order 5 `
        --thresholds $Thresholds `
        --top-k $TopK
    if ($LASTEXITCODE -ne 0) { throw '5-gram 训练失败。' }
}

foreach ($split in @('validation', 'test')) {
    foreach ($order in @(3, 5)) {
        & $tool evaluate `
            --model $model `
            --encoded (Join-Path $work "$split.tokens.bin") `
            --out (Join-Path $model "$split-order$order.json") `
            --max-order $order `
            --strategy backoff-union
        if ($LASTEXITCODE -ne 0) { throw "$split 的 $order-gram 评估失败。" }
    }
}

$python = Resolve-CnimePython -ProjectRoot $projectRoot
if ($null -ne $python) {
    $protocolOut = Join-Path $model 'protocol-cases'
    & $python (Join-Path $PSScriptRoot 'evaluate-ngram-cases.py') `
        --model $model `
        --cases (Join-Path $projectRoot 'benchmarks\data\next-word-smoke.tsv') `
        --out $protocolOut `
        --max-order 5
    if ($LASTEXITCODE -ne 0) { throw '下一词协议用例预测失败。' }
    & $cargo run --manifest-path (Join-Path $projectRoot 'Cargo.toml') `
        --quiet -p cnime-eval --offline -- score-next-word `
        --predictions (Join-Path $protocolOut 'predictions.tsv') `
        --out $protocolOut
    if ($LASTEXITCODE -ne 0) { throw '下一词协议用例评分失败。' }
}

$runtimeNames = @('vocab.tsv', 'model.json', 'order-1.bin', 'order-2.bin', 'order-3.bin', 'order-4.bin', 'order-5.bin')
$runtimeFiles = Get-ChildItem -LiteralPath $model -File | Where-Object { $_.Name -in $runtimeNames }
$manifestRows = foreach ($file in $runtimeFiles) {
    $hash = Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256
    [pscustomobject]@{
        file = $file.Name
        bytes = $file.Length
        sha256 = $hash.Hash.ToLowerInvariant()
    }
}
$manifestRows | Export-Csv -LiteralPath (Join-Path $model 'package-manifest.tsv') -Delimiter "`t" -NoTypeInformation -Encoding utf8
$modelBytes = ($runtimeFiles | Measure-Object Length -Sum).Sum
$identityLines = @(
    'cnime-local-ngram-model-v1'
    "tokenized_content_id=$($tokenizedManifest.tokenized_content_id)"
    "minimum_token_count=$MinimumTokenCount"
    "maximum_vocabulary=$MaximumVocabulary"
    "order=5"
    "thresholds=$Thresholds"
    "top_k=$TopK"
)
$identityLines += @($manifestRows | Sort-Object file | ForEach-Object {
    "file=$($_.file);bytes=$($_.bytes);sha256=$($_.sha256)"
})
$identityBytes = [Text.Encoding]::UTF8.GetBytes(($identityLines -join "`n"))
$modelContentId = [Convert]::ToHexString(
    [Security.Cryptography.SHA256]::HashData($identityBytes)
)
$trainingManifest = [ordered]@{
    schema = 'cnime-local-ngram-training-v1'
    generated_at_utc = [DateTime]::UtcNow.ToString('o')
    model_content_id = $modelContentId
    source_content_id = $tokenizedManifest.source_content_id
    prepared_content_id = $tokenizedManifest.prepared_content_id
    tokenized_content_id = $tokenizedManifest.tokenized_content_id
    tokenizer = [ordered]@{
        name = $tokenizedManifest.tokenizer
        version = $tokenizedManifest.tokenizer_version
        hmm = [bool]$tokenizedManifest.hmm
    }
    recipe = [ordered]@{
        model_type = 'pruned-top-successor-ngram'
        minimum_token_count = $MinimumTokenCount
        maximum_vocabulary = $MaximumVocabulary
        order = 5
        thresholds = $Thresholds
        top_k = $TopK
        evaluation_strategy = 'backoff-union'
    }
    trainer = [ordered]@{
        executable = 'cnime-ngram.exe'
        executable_sha256 =
            (Get-FileHash -LiteralPath $tool -Algorithm SHA256).Hash.ToUpperInvariant()
    }
    measurements = [ordered]@{
        encode_seconds = [Math]::Round($encodeTime.TotalSeconds, 3)
        train_seconds = [Math]::Round($trainTime.TotalSeconds, 3)
        runtime_bytes = [int64]$modelBytes
    }
    metrics = [ordered]@{
        validation_order3 = Get-Content -LiteralPath (Join-Path $model 'validation-order3.json') -Raw | ConvertFrom-Json
        validation_order5 = Get-Content -LiteralPath (Join-Path $model 'validation-order5.json') -Raw | ConvertFrom-Json
        test_order3 = Get-Content -LiteralPath (Join-Path $model 'test-order3.json') -Raw | ConvertFrom-Json
        test_order5 = Get-Content -LiteralPath (Join-Path $model 'test-order5.json') -Raw | ConvertFrom-Json
        protocol = if (Test-Path -LiteralPath (Join-Path $model 'protocol-cases\next-word-score.json')) {
            Get-Content -LiteralPath (Join-Path $model 'protocol-cases\next-word-score.json') -Raw | ConvertFrom-Json
        } else {
            $null
        }
    }
    runtime_files = @($manifestRows | Sort-Object file)
    distribution_policy = 'local-research-only-not-a-release-asset'
}
$trainingManifest | ConvertTo-Json -Depth 10 |
    Set-Content -LiteralPath (Join-Path $model 'training-manifest.json') -Encoding utf8
Write-Host ("本地 5-gram 完成：编码 {0:N1}s，训练 {1:N1}s，模型 {2:N2} MiB。" -f `
    $encodeTime.TotalSeconds, $trainTime.TotalSeconds, ($modelBytes / 1MB)) -ForegroundColor Green
Write-Output ("model_content_id={0}" -f $modelContentId)
