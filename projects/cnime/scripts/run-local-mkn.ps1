[CmdletBinding()]
param(
    [string]$TokenizedPath,
    [string]$WorkPath = 'data-local\cache\mkn-encoded',
    [string]$ModelPath = 'data-local\runs\mkn-candidate',
    [int]$MinimumTokenCount = 2,
    [int]$MaximumVocabulary = 200000,
    [int]$BigramThreshold = 2,
    [int]$TrigramThreshold = 5,
    [int]$TopK = 16,
    [switch]$RequireEmptyOutput
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\resolve-tools.ps1')
. (Join-Path $PSScriptRoot 'lib\cnime-data-layout.ps1')

function Resolve-ProjectPath([string]$Path) {
    if ([IO.Path]::IsPathRooted($Path)) { return [IO.Path]::GetFullPath($Path) }
    return [IO.Path]::GetFullPath((Join-Path $projectRoot $Path))
}

$cargo = Resolve-CnimeCargo -Required
$python = Resolve-CnimePython -ProjectRoot $projectRoot
if ($null -eq $python) { throw 'Python with jieba is required for protocol evaluation.' }
$manifestPath = Join-Path $projectRoot 'Cargo.toml'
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
    if ($actual -ne $expected) { throw "Tokenized split hash mismatch: $split" }
}
if ($RequireEmptyOutput -and
    ((Test-Path -LiteralPath $work) -or (Test-Path -LiteralPath $model))) {
    throw 'Immutable MKN work or model output path already exists.'
}

& $cargo build --manifest-path $manifestPath --release -p cnime-ngram -p cnime-eval --offline
if ($LASTEXITCODE -ne 0) { throw 'MKN Rust tools build failed.' }
$tool = Join-Path $projectRoot 'target\release\cnime-ngram.exe'

$encodeTime = Measure-Command {
    & $tool encode `
        --source $tokenized `
        --out $work `
        --min-count $MinimumTokenCount `
        --max-vocab $MaximumVocabulary
    if ($LASTEXITCODE -ne 0) { throw 'MKN token encoding failed.' }
}
$trainTime = Measure-Command {
    & $tool train-mkn `
        --encoded (Join-Path $work 'train.tokens.bin') `
        --vocab (Join-Path $work 'vocab.tsv') `
        --out $model `
        --bigram-threshold $BigramThreshold `
        --trigram-threshold $TrigramThreshold `
        --top-k $TopK
    if ($LASTEXITCODE -ne 0) { throw 'MKN training failed.' }
}
foreach ($split in @('validation', 'test')) {
    & $tool evaluate-mkn `
        --model $model `
        --encoded (Join-Path $work "$split.tokens.bin") `
        --out (Join-Path $model "$split.json")
    if ($LASTEXITCODE -ne 0) { throw "MKN $split evaluation failed." }
}
& $tool audit-mkn --model $model --out (Join-Path $model 'audit.json')
if ($LASTEXITCODE -ne 0) { throw 'MKN probability audit failed.' }

$protocolOut = Join-Path $model 'protocol-cases'
& $python (Join-Path $PSScriptRoot 'evaluate-mkn-cases.py') `
    --model $model `
    --cases (Join-Path $projectRoot 'benchmarks\data\next-word-smoke.tsv') `
    --out $protocolOut
if ($LASTEXITCODE -ne 0) { throw 'MKN protocol prediction failed.' }
& $cargo run --manifest-path $manifestPath --quiet -p cnime-eval --offline -- `
    score-next-word `
    --predictions (Join-Path $protocolOut 'predictions.tsv') `
    --out $protocolOut
if ($LASTEXITCODE -ne 0) { throw 'MKN protocol scoring failed.' }

$runtimeNames = @(
    'vocab.tsv',
    'model.json',
    'mkn-unigrams.bin',
    'mkn-bigrams.bin',
    'mkn-trigrams.bin'
)
$runtimeFiles = Get-ChildItem -LiteralPath $model -File |
    Where-Object { $_.Name -in $runtimeNames }
$manifestRows = foreach ($file in $runtimeFiles) {
    [pscustomobject]@{
        file = $file.Name
        bytes = $file.Length
        sha256 = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    }
}
$manifestRows | Sort-Object file |
    Export-Csv -LiteralPath (Join-Path $model 'package-manifest.tsv') `
        -Delimiter "`t" -NoTypeInformation -Encoding utf8
$runtimeBytes = ($runtimeFiles | Measure-Object Length -Sum).Sum
$identityLines = @(
    'cnime-mkn-model-v1'
    "tokenized_content_id=$($tokenizedManifest.tokenized_content_id)"
    "minimum_token_count=$MinimumTokenCount"
    "maximum_vocabulary=$MaximumVocabulary"
    "bigram_threshold=$BigramThreshold"
    "trigram_threshold=$TrigramThreshold"
    "top_k=$TopK"
)
$identityLines += @($manifestRows | Sort-Object file | ForEach-Object {
    "file=$($_.file);bytes=$($_.bytes);sha256=$($_.sha256)"
})
$modelContentId = [Convert]::ToHexString(
    [Security.Cryptography.SHA256]::HashData(
        [Text.Encoding]::UTF8.GetBytes(($identityLines -join "`n"))
    )
)
$audit = Get-Content -LiteralPath (Join-Path $model 'audit.json') -Raw | ConvertFrom-Json
$trainingManifest = [ordered]@{
    schema = 'cnime-mkn-training-v1'
    generated_at_utc = [DateTime]::UtcNow.ToString('o')
    model_content_id = $modelContentId
    source_content_id = $tokenizedManifest.source_content_id
    prepared_content_id = $tokenizedManifest.prepared_content_id
    tokenized_content_id = $tokenizedManifest.tokenized_content_id
    user_dictionary = $tokenizedManifest.user_dictionary
    recipe = [ordered]@{
        model_type = 'interpolated-modified-kneser-ney'
        order = 3
        minimum_token_count = $MinimumTokenCount
        maximum_vocabulary = $MaximumVocabulary
        bigram_threshold = $BigramThreshold
        trigram_threshold = $TrigramThreshold
        top_k = $TopK
    }
    trainer = [ordered]@{
        executable = 'cnime-ngram.exe'
        executable_sha256 = (Get-FileHash -LiteralPath $tool -Algorithm SHA256).Hash
    }
    measurements = [ordered]@{
        encode_seconds = [Math]::Round($encodeTime.TotalSeconds, 3)
        train_seconds = [Math]::Round($trainTime.TotalSeconds, 3)
        runtime_bytes = [int64]$runtimeBytes
    }
    metrics = [ordered]@{
        validation = Get-Content -LiteralPath (Join-Path $model 'validation.json') -Raw |
            ConvertFrom-Json
        test = Get-Content -LiteralPath (Join-Path $model 'test.json') -Raw |
            ConvertFrom-Json
        protocol = Get-Content -LiteralPath (
            Join-Path $protocolOut 'next-word-score.json'
        ) -Raw | ConvertFrom-Json
        probability_audit = $audit
    }
    gates = [ordered]@{
        under_32_mib = [int64]$runtimeBytes -le 32MB
        probability_audit_passed = [bool]$audit.passed
        release_promotion_allowed = $false
    }
    runtime_files = @($manifestRows | Sort-Object file)
    distribution_policy = 'local-research-only-not-a-release-asset'
}
$trainingManifest | ConvertTo-Json -Depth 12 |
    Set-Content -LiteralPath (Join-Path $model 'training-manifest.json') -Encoding utf8
Write-Host (
    'MKN 完成：编码 {0:N1}s，训练 {1:N1}s，模型 {2:N2} MiB。' -f `
        $encodeTime.TotalSeconds,
        $trainTime.TotalSeconds,
        ($runtimeBytes / 1MB)
) -ForegroundColor Green
Write-Output "model_content_id=$modelContentId"
