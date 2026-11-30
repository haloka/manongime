param(
    [ValidateSet('gru', 'transformer')]
    [string]$Architecture = 'gru',
    [switch]$Float,
    [int]$Warmup = 100,
    [int]$Iterations = 1000,
    [int]$Rounds = 5,
    [int]$ColdRuns = 3,
    [int]$Threads = 2
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
$pythonExe = Join-Path $repoRoot '.venv-cnime\Scripts\python.exe'
if (-not (Test-Path -LiteralPath $pythonExe -PathType Leaf)) {
    throw "Missing isolated Python environment: $pythonExe"
}

$modelDir = Join-Path $repoRoot "artifacts\neural\$Architecture"
$modelName = if ($Float) { 'ranker.onnx' } else { 'ranker.int8.onnx' }
$modelPath = Join-Path $modelDir $modelName
if (-not (Test-Path -LiteralPath $modelPath -PathType Leaf)) {
    throw "Missing ONNX model: $modelPath"
}

$variant = if ($Float) { 'fp32' } else { 'int8' }
$outputDir = Join-Path $repoRoot "artifacts\model-bench\$Architecture-$variant"
$env:PYTHONPATH = Join-Path $repoRoot 'python'
& $pythonExe -m cnime_train.benchmark `
    --model $modelPath `
    --model-dir $modelDir `
    --data (Join-Path $repoRoot 'artifacts\dataset\prototype-ranking.jsonl') `
    --policy (Join-Path $repoRoot 'benchmarks\config\initial-policy.conf') `
    --out $outputDir `
    --threads $Threads `
    --warmup $Warmup `
    --iterations $Iterations `
    --rounds $Rounds `
    --cold-runs $ColdRuns
if ($LASTEXITCODE -ne 0) { throw "Model benchmark failed with exit code $LASTEXITCODE" }
