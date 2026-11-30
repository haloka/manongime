[CmdletBinding()]
param(
    [string]$SourcePath,
    [Parameter(Mandatory = $true)]
    [string]$CorpusVersionPath,
    [Parameter(Mandatory = $true)]
    [string]$BaseSourcePath,
    [string]$G2pwPythonPath = '.venv-g2pw\Scripts\python.exe',
    [string]$G2pwModelPath,
    [string]$G2pwVocabPath,
    [string]$ProjectDenylistPath = 'config\lexicon\novel-denylist.tsv',
    [string]$OutputRoot = 'data-local\runs\novel-lexicon',
    [switch]$TrainModels
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\resolve-tools.ps1')
. (Join-Path $PSScriptRoot 'lib\cnime-data-layout.ps1')

function Resolve-ProjectPath([string]$Path) {
    if ([IO.Path]::IsPathRooted($Path)) { return [IO.Path]::GetFullPath($Path) }
    return [IO.Path]::GetFullPath((Join-Path $projectRoot $Path))
}

function Assert-File([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "Required file is missing: $Path"
    }
}

$source = Resolve-CnimeDefaultSource `
    -ProjectRoot $projectRoot -SourcePath $SourcePath
$corpusVersion = Resolve-ProjectPath $CorpusVersionPath
$baseSource = [IO.Path]::GetFullPath($BaseSourcePath)
$g2pwPython = Resolve-ProjectPath $G2pwPythonPath
$g2pwPayload = Resolve-CnimeDataChannel `
    -ProjectRoot $projectRoot -Channel 'g2pw-helper-current'
$g2pwModel = if ([string]::IsNullOrWhiteSpace($G2pwModelPath)) {
    $g2pwPayload
} else {
    Resolve-ProjectPath $G2pwModelPath
}
$g2pwVocab = if ([string]::IsNullOrWhiteSpace($G2pwVocabPath)) {
    Join-Path $g2pwPayload 'vocab.txt'
} else {
    Resolve-ProjectPath $G2pwVocabPath
}
$denylist = Resolve-ProjectPath $ProjectDenylistPath
$outputRootPath = Resolve-ProjectPath $OutputRoot
$audit = Join-Path $corpusVersion 'audit\corpus-audit.json'
$preparedDirectory = Join-Path $corpusVersion 'prepared'
$preparedManifest = Join-Path $preparedDirectory 'prepared-corpus.json'
Assert-File $audit
Assert-File $preparedManifest
Assert-File $g2pwPython
Assert-File (Join-Path $g2pwModel 'g2pw.onnx')
Assert-File $g2pwVocab
Assert-File $denylist
if (-not (Test-Path -LiteralPath $baseSource -PathType Container)) {
    throw "Base lexicon source is missing: $baseSource"
}

$normalPython = Resolve-CnimePython -ProjectRoot $projectRoot
if ($null -eq $normalPython) { throw 'CNIME Python environment is unavailable.' }
$cargo = Resolve-CnimeCargo -Required
$runId = '{0}-{1}' -f (Get-Date -Format 'yyyyMMdd-HHmmss'), $PID
$runDirectory = Join-Path $outputRootPath $runId
if (Test-Path -LiteralPath $runDirectory) {
    throw "Immutable update output already exists: $runDirectory"
}
$candidateDirectory = Join-Path $runDirectory 'candidates'
$resolvedDirectory = Join-Path $runDirectory 'resolved'
$tokenizedDirectory = Join-Path $runDirectory 'tokenized'
New-Item -ItemType Directory -Path $runDirectory | Out-Null

$env:PYTHONPATH = Join-Path $projectRoot 'python'
& $normalPython (Join-Path $PSScriptRoot 'mine-novel-lexicon.py') `
    --source $source `
    --audit $audit `
    --prepared-manifest $preparedManifest `
    --base-source $baseSource `
    --out $candidateDirectory
if ($LASTEXITCODE -ne 0) { throw 'Novel lexicon candidate mining failed.' }

$env:HF_HUB_OFFLINE = '1'
$env:TRANSFORMERS_OFFLINE = '1'
& $g2pwPython (Join-Path $PSScriptRoot 'resolve-novel-lexicon.py') `
    --candidates (Join-Path $candidateDirectory 'candidates.tsv') `
    --source $source `
    --audit $audit `
    --prepared-manifest $preparedManifest `
    --base-source $baseSource `
    --project-denylist $denylist `
    --model-dir $g2pwModel `
    --vocab $g2pwVocab `
    --out $resolvedDirectory
if ($LASTEXITCODE -ne 0) { throw 'G2PW candidate resolution failed.' }

& $cargo build --manifest-path (Join-Path $projectRoot 'Cargo.toml') `
    --release -p cnime-lexicon --offline
if ($LASTEXITCODE -ne 0) { throw 'Lexicon compiler build failed.' }
$lexiconTool = Join-Path $projectRoot 'target\release\cnime-lexicon.exe'
$supplementSource = Join-Path $resolvedDirectory 'supplement-source.tsv'
$supplementModel = Join-Path $resolvedDirectory 'novel-supplement.lexicon'
& $lexiconTool compile --source $supplementSource --out $supplementModel
if ($LASTEXITCODE -ne 0) { throw 'Novel supplement compilation failed.' }
& $lexiconTool inspect --model $supplementModel
if ($LASTEXITCODE -ne 0) { throw 'Novel supplement inspection failed.' }

& $normalPython (Join-Path $PSScriptRoot 'tokenize-corpus.py') `
    --source $preparedDirectory `
    --out $tokenizedDirectory `
    --user-dictionary $supplementSource
if ($LASTEXITCODE -ne 0) { throw 'Supplement-aware tokenization failed.' }
$tokenizedManifest = Get-Content -LiteralPath (
    Join-Path $tokenizedDirectory 'tokenized-corpus.json'
) -Raw | ConvertFrom-Json
$tokenizedId = [string]$tokenizedManifest.tokenized_content_id
if ($tokenizedId -notmatch '^[0-9A-F]{64}$') {
    throw 'Supplement-aware tokenized content ID is invalid.'
}

$fiveGramModel = $null
$mknModel = $null
if ($TrainModels) {
    $fiveGramWork = Join-Path $runDirectory 'five-gram-work'
    $fiveGramModel = Join-Path $runDirectory 'five-gram-model'
    & (Join-Path $PSScriptRoot 'run-local-ngram.ps1') `
        -TokenizedPath $tokenizedDirectory `
        -WorkPath $fiveGramWork `
        -ModelPath $fiveGramModel `
        -RequireEmptyOutput
    if ($LASTEXITCODE -ne 0) { throw 'Supplement-aware 5-gram training failed.' }

    $mknWork = Join-Path $runDirectory 'mkn-work'
    $mknModel = Join-Path $runDirectory 'mkn-model'
    & (Join-Path $PSScriptRoot 'run-local-mkn.ps1') `
        -TokenizedPath $tokenizedDirectory `
        -WorkPath $mknWork `
        -ModelPath $mknModel `
        -RequireEmptyOutput
    if ($LASTEXITCODE -ne 0) { throw 'Supplement-aware MKN training failed.' }
}

$resolution = Get-Content -LiteralPath (
    Join-Path $resolvedDirectory 'resolution-report.json'
) -Raw | ConvertFrom-Json
$report = [ordered]@{
    schema = 'cnime-novel-lexicon-update-v1'
    completed_at_utc = [DateTime]::UtcNow.ToString('o')
    run_id = $runId
    source_content_id = $resolution.source_content_id
    prepared_content_id = $resolution.prepared_content_id
    tokenized_content_id = $tokenizedId
    candidate_count = $resolution.candidate_count
    accepted_count = $resolution.accepted_count
    review_count = $resolution.review_count
    rejected_count = $resolution.rejected_count
    supplement = [ordered]@{
        source_sha256 = (Get-FileHash -LiteralPath $supplementSource -Algorithm SHA256).Hash
        binary_sha256 = (Get-FileHash -LiteralPath $supplementModel -Algorithm SHA256).Hash
        binary_bytes = (Get-Item -LiteralPath $supplementModel).Length
    }
    paths = [ordered]@{
        run = $runDirectory
        candidates = $candidateDirectory
        resolved = $resolvedDirectory
        tokenized = $tokenizedDirectory
        five_gram_model = $fiveGramModel
        mkn_model = $mknModel
    }
    promotion_allowed = $false
    note = 'Outputs are immutable local-research candidates; explicit evaluation is required before channel promotion.'
}
$report | ConvertTo-Json -Depth 10 |
    Set-Content -LiteralPath (Join-Path $runDirectory 'run-report.json') -Encoding utf8
Write-Host "小说补词更新闭环完成：$runDirectory" -ForegroundColor Green
Write-Output ($report | ConvertTo-Json -Depth 10 -Compress)
