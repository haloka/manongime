param(
    [ValidateSet('gru', 'transformer')]
    [string]$Architecture = 'gru',
    [int]$Epochs = 40,
    [int]$EmbeddingDim = 64,
    [int]$HiddenDim = 128,
    [int]$Layers = 2,
    [int]$Heads = 4,
    [int]$Threads = 2,
    [string]$DatasetPath,
    [string]$OutputDir
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
$pythonExe = Join-Path $repoRoot '.venv-cnime\Scripts\python.exe'
if (-not (Test-Path -LiteralPath $pythonExe -PathType Leaf)) {
    throw "Missing isolated Python environment: $pythonExe"
}

$dataset = if ([string]::IsNullOrWhiteSpace($DatasetPath)) {
    Join-Path $repoRoot 'artifacts\dataset\prototype-ranking.jsonl'
} else {
    [IO.Path]::GetFullPath($DatasetPath)
}
if (-not (Test-Path -LiteralPath $dataset -PathType Leaf)) {
    throw "Missing ranking dataset: $dataset"
}

$outputDir = if ([string]::IsNullOrWhiteSpace($OutputDir)) {
    Join-Path $repoRoot "artifacts\neural\$Architecture"
} else {
    [IO.Path]::GetFullPath($OutputDir)
}
New-Item -ItemType Directory -Path $outputDir -Force | Out-Null
$env:PYTHONPATH = Join-Path $repoRoot 'python'

& $pythonExe -m cnime_train.train `
    --data $dataset `
    --out $outputDir `
    --architecture $Architecture `
    --epochs $Epochs `
    --patience 10 `
    --batch-size 16 `
    --embedding-dim $EmbeddingDim `
    --hidden-dim $HiddenDim `
    --layers $Layers `
    --heads $Heads `
    --dropout 0.0 `
    --threads $Threads
if ($LASTEXITCODE -ne 0) { throw "Training failed with exit code $LASTEXITCODE" }

$floatModel = Join-Path $outputDir 'ranker.onnx'
& $pythonExe -m cnime_train.export `
    --model-dir $outputDir `
    --data $dataset `
    --out $floatModel
if ($LASTEXITCODE -ne 0) { throw "ONNX export failed with exit code $LASTEXITCODE" }

& $pythonExe -m cnime_train.quantize `
    --model-dir $outputDir `
    --data $dataset `
    --input $floatModel `
    --out (Join-Path $outputDir 'ranker.int8.onnx')
if ($LASTEXITCODE -ne 0) { throw "INT8 quantization failed with exit code $LASTEXITCODE" }
