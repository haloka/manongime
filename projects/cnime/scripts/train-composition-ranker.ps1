[CmdletBinding()]
param(
    [string]$CorpusChannel = (
        Join-Path $PSScriptRoot '..\data-local\channels\local-corpus-current.json'
    ),
    [string]$LexiconPath = (
        Join-Path $PSScriptRoot '..\artifacts\m0-4\current\system.lexicon'
    ),
    [string]$OutputRoot = (
        Join-Path $PSScriptRoot '..\data-local\runs\composition-ranker'
    ),
    [int]$TrainCases = 350000,
    [int]$ValidationCases = 50000,
    [int]$TestCases = 50000,
    [int]$Dimension = 4194304,
    [int]$Epochs = 6,
    [int]$TrainSampleModulus = 512,
    [int]$TrainPerTargetCap = 1,
    [string]$BoundaryHardNegatives = (
        Join-Path $PSScriptRoot '..\benchmarks\data\composition-boundary-hard-negatives.tsv'
    ),
    [int]$BoundaryHardNegativeRepeat = 1,
    [string]$PhraseContextSource = '',
    [int]$PhraseContextCases = 400000,
    [int]$PhraseContextSampleModulus = 1,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$channelPath = (Resolve-Path -LiteralPath $CorpusChannel).Path
$lexicon = (Resolve-Path -LiteralPath $LexiconPath).Path
$channel = Get-Content -LiteralPath $channelPath -Raw | ConvertFrom-Json
if ([string]$channel.schema -ne 'cnime-data-channel-v1' -or
    [string]$channel.kind -ne 'dataset' -or
    [string]$channel.asset_id -ne 'local-corpus') {
    throw "Composition ranker corpus channel is incompatible: $channelPath"
}
$assetManifest = (Resolve-Path -LiteralPath ([string]$channel.asset_manifest)).Path
$corpusRoot = Join-Path (Split-Path -Parent $assetManifest) 'files\tokenized'
foreach ($split in @('train', 'validation', 'test')) {
    $source = Join-Path $corpusRoot "$split.tokens.txt"
    if (-not (Test-Path -LiteralPath $source -PathType Leaf)) {
        throw "Composition ranker corpus is missing ${split}: $source"
    }
}
if ($TrainCases -lt 10000 -or
    $ValidationCases -lt 1000 -or
    $TestCases -lt 1000 -or
    $Dimension -lt 262144 -or
    $Dimension -gt 4194304 -or
    $Epochs -lt 1 -or
    $Epochs -gt 40 -or
    $TrainSampleModulus -lt 1 -or
    $TrainSampleModulus -gt 1000000 -or
    $TrainPerTargetCap -lt 0 -or
    $TrainPerTargetCap -gt 64) {
    throw 'Composition ranker training bounds are invalid.'
}
if ($PhraseContextCases -lt 0 -or
    $PhraseContextCases -gt 1000000 -or
    $PhraseContextSampleModulus -lt 1 -or
    $PhraseContextSampleModulus -gt 1000000) {
    throw 'Phrase-context training bounds are invalid.'
}
$boundaryHardNegativesPath = if ([string]::IsNullOrWhiteSpace($BoundaryHardNegatives)) {
    $null
}
else {
    (Resolve-Path -LiteralPath $BoundaryHardNegatives).Path
}
if ($BoundaryHardNegativeRepeat -lt 1 -or $BoundaryHardNegativeRepeat -gt 64) {
    throw 'BoundaryHardNegativeRepeat must be between 1 and 64.'
}

if (-not $SkipBuild) {
    Push-Location $projectRoot
    try {
        cargo build --release --offline -p cnime-dataset -p cnime-ftrl
        if ($LASTEXITCODE -ne 0) {
            throw 'Composition ranker tools failed to build.'
        }
    }
    finally {
        Pop-Location
    }
}
$datasetTool = Join-Path $projectRoot 'target\release\cnime-dataset.exe'
$ftrlTool = Join-Path $projectRoot 'target\release\cnime-ftrl.exe'
foreach ($tool in @($datasetTool, $ftrlTool)) {
    if (-not (Test-Path -LiteralPath $tool -PathType Leaf)) {
        throw "Missing composition ranker tool: $tool"
    }
}

$outputRootFull = [IO.Path]::GetFullPath($OutputRoot)
$stamp = [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss')
$output = Join-Path $outputRootFull "$stamp-$([Guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory -Path $output -Force | Out-Null
$endBoundaryIndex = Join-Path $output 'end-boundary-index.bin'
& $ftrlTool build-end-boundary-index `
    --source (Join-Path $corpusRoot 'train.tokens.txt') `
    --out $endBoundaryIndex
if ($LASTEXITCODE -ne 0) {
    throw 'Composition-end boundary index build failed.'
}
$caseLimits = @{
    train = $TrainCases
    validation = $ValidationCases
    test = $TestCases
}
foreach ($split in @('train', 'validation', 'test')) {
    $sampleModulus = if ($split -eq 'train') { $TrainSampleModulus } else { 1 }
    $perTargetCap = if ($split -eq 'train') { $TrainPerTargetCap } else { 0 }
    & $datasetTool build `
        --source (Join-Path $corpusRoot "$split.tokens.txt") `
        --lexicon $lexicon `
        --out (Join-Path $output "$split.jsonl") `
        --domain general `
        --source-class licensed `
        --context-chars 64 `
        --top-k 12 `
        --min-candidates 2 `
        --max-cases ([int]$caseLimits[$split]) `
        --sample-modulus $sampleModulus `
        --sample-per-target-cap $perTargetCap
    if ($LASTEXITCODE -ne 0) {
        throw "Composition ranker $split dataset build failed."
    }
}
$phraseContextTsv = $null
$phraseContextManifest = $null
if (-not [string]::IsNullOrWhiteSpace($PhraseContextSource)) {
    if ($PhraseContextCases -eq 0) {
        throw 'PhraseContextCases must be positive when PhraseContextSource is set.'
    }
    $phraseContext = (Resolve-Path -LiteralPath $PhraseContextSource).Path
    $phraseContextOutput = Join-Path $output 'train-phrase-context.jsonl'
    & $datasetTool build `
        --source $phraseContext `
        --lexicon $lexicon `
        --out $phraseContextOutput `
        --domain general `
        --source-class licensed `
        --context-chars 8 `
        --top-k 12 `
        --min-candidates 2 `
        --max-cases $PhraseContextCases `
        --sample-modulus $PhraseContextSampleModulus `
        --sample-per-target-cap 0 `
        --minimum-context-tokens 1 `
        --final-target-only true
    if ($LASTEXITCODE -ne 0) {
        throw 'Composition ranker phrase-context dataset build failed.'
    }
    $phraseContextTsv = [IO.Path]::ChangeExtension($phraseContextOutput, '.tsv')
    $phraseContextManifest = Get-Content -LiteralPath (
        [IO.Path]::ChangeExtension($phraseContextOutput, '.manifest.json')
    ) -Raw | ConvertFrom-Json
}
$datasetManifests = @{}
foreach ($split in @('train', 'validation', 'test')) {
    $datasetManifests[$split] = Get-Content -LiteralPath (
        Join-Path $output "$split.manifest.json"
    ) -Raw | ConvertFrom-Json
}

$model = Join-Path $output 'composition-ranker.ftrl'
$trainArguments = @(
    'train',
    '--data', (Join-Path $output 'train.tsv'),
    '--out', $model,
    '--epochs', $Epochs,
    '--dimension', $Dimension,
    '--alpha', '0.08',
    '--beta', '1.0',
    '--l1', '0.05',
    '--l2', '1.0'
)
if ($null -ne $boundaryHardNegativesPath) {
    $trainArguments += @(
        '--hard-negatives', $boundaryHardNegativesPath,
        '--auxiliary-repeat', $BoundaryHardNegativeRepeat
    )
}
& $ftrlTool @trainArguments
if ($LASTEXITCODE -ne 0) {
    throw 'Composition ranker training failed.'
}
foreach ($split in @('validation', 'test')) {
    & $ftrlTool evaluate `
        --model $model `
        --data (Join-Path $output "$split.tsv") `
        --out (Join-Path $output "eval-$split") `
        --split $split
    if ($LASTEXITCODE -ne 0) {
        throw "Composition ranker $split evaluation failed."
    }
}
$exactContext = $null
if ($null -ne $phraseContextTsv) {
    $exactModel = Join-Path $output 'exact-context-ranker.ftrl'
    $exactIndex = Join-Path $output 'exact-context-index.bin'
    & $ftrlTool train `
        --data $phraseContextTsv `
        --out $exactModel `
        --epochs 8 `
        --dimension $Dimension `
        --alpha 0.08 `
        --beta 1.0 `
        --l1 0.02 `
        --l2 0.5
    if ($LASTEXITCODE -ne 0) {
        throw 'Exact-context ranker training failed.'
    }
    & $ftrlTool build-exact-context-index `
        --source (Resolve-Path -LiteralPath $PhraseContextSource).Path `
        --out $exactIndex
    if ($LASTEXITCODE -ne 0) {
        throw 'Exact-context phrase index build failed.'
    }
    $exactValidationPath = Join-Path $output 'eval-exact-context-validation.json'
    & $ftrlTool evaluate-exact-context `
        --model $exactModel `
        --guard-model $model `
        --context-index $exactIndex `
        --data (Join-Path $output 'validation.tsv') `
        --out $exactValidationPath `
        --split validation
    if ($LASTEXITCODE -ne 0) {
        throw 'Exact-context validation failed.'
    }
    $exactContext = [ordered]@{
        model = $exactModel
        model_bytes = (Get-Item -LiteralPath $exactModel).Length
        model_sha256 = (Get-FileHash -LiteralPath $exactModel -Algorithm SHA256).Hash.ToUpperInvariant()
        index = $exactIndex
        index_bytes = (Get-Item -LiteralPath $exactIndex).Length
        index_sha256 = (Get-FileHash -LiteralPath $exactIndex -Algorithm SHA256).Hash.ToUpperInvariant()
        validation = Get-Content -LiteralPath $exactValidationPath -Raw | ConvertFrom-Json
    }
}

$validation = Get-Content -LiteralPath (
    Join-Path $output 'eval-validation\evaluation.json'
) -Raw | ConvertFrom-Json
$test = Get-Content -LiteralPath (
    Join-Path $output 'eval-test\evaluation.json'
) -Raw | ConvertFrom-Json
$receipt = [ordered]@{
    schema = 'cnime-composition-ranker-training-v1'
    status = 'passed'
    created_at_utc = [DateTime]::UtcNow.ToString('o')
    corpus_channel = $channelPath
    corpus_content_id = [string]$channel.content_id
    source_contract = 'platform-approved-training-results-only'
    artifact_class = 'quantized-parameters'
    raw_text_redistribution = 'prohibited'
    quantized_parameter_redistribution = 'permitted'
    text_bearing_lexicon_or_index_output = 'not-produced'
    lexicon = $lexicon
    lexicon_sha256 = (Get-FileHash -LiteralPath $lexicon -Algorithm SHA256).Hash.ToUpperInvariant()
    requested_train_cases = $TrainCases
    train_cases = [int]$datasetManifests.train.cases
    train_sample_modulus = $TrainSampleModulus
    train_per_target_cap = $TrainPerTargetCap
    boundary_hard_negatives = $boundaryHardNegativesPath
    boundary_hard_negatives_sha256 = if ($null -eq $boundaryHardNegativesPath) {
        $null
    }
    else {
        (Get-FileHash -LiteralPath $boundaryHardNegativesPath -Algorithm SHA256).Hash.ToUpperInvariant()
    }
    boundary_hard_negative_repeat = $BoundaryHardNegativeRepeat
    phrase_context_source = if ([string]::IsNullOrWhiteSpace($PhraseContextSource)) {
        $null
    }
    else {
        (Resolve-Path -LiteralPath $PhraseContextSource).Path
    }
    phrase_context_cases = if ($null -eq $phraseContextManifest) {
        0
    }
    else {
        [int]$phraseContextManifest.cases
    }
    phrase_context_sample_modulus = $PhraseContextSampleModulus
    requested_validation_cases = $ValidationCases
    validation_cases = [int]$datasetManifests.validation.cases
    requested_test_cases = $TestCases
    test_cases = [int]$datasetManifests.test.cases
    dimension = $Dimension
    epochs = $Epochs
    model = $model
    model_bytes = (Get-Item -LiteralPath $model).Length
    model_sha256 = (Get-FileHash -LiteralPath $model -Algorithm SHA256).Hash.ToUpperInvariant()
    validation = $validation
    test = $test
    exact_context = $exactContext
    end_boundary = [ordered]@{
        schema = 'cnime-end-boundary-index-v1'
        index = $endBoundaryIndex
        index_bytes = (Get-Item -LiteralPath $endBoundaryIndex).Length
        index_sha256 = (Get-FileHash -LiteralPath $endBoundaryIndex -Algorithm SHA256).Hash.ToUpperInvariant()
        source_split = 'train-only'
        source_content_id = [string]$channel.content_id
        aggregate_only = $true
        source_text_embedded = $false
    }
}
$receiptPath = Join-Path $output 'training-receipt.json'
$receipt | ConvertTo-Json -Depth 12 |
    Set-Content -LiteralPath $receiptPath -Encoding utf8
$receipt | ConvertTo-Json -Depth 12
