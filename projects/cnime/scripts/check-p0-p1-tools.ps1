[CmdletBinding()]
param(
    [switch]$FullNeural
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$cargo = (Get-Command cargo -ErrorAction Stop).Source

& $cargo fmt --all -- --check
if ($LASTEXITCODE -ne 0) { throw 'cargo fmt --check 失败。' }
& $cargo test --all-targets
if ($LASTEXITCODE -ne 0) { throw 'cargo test 失败。' }

$lexicon = Join-Path $projectRoot 'artifacts\p0-p1-check\lexicon.bin'
& $cargo run --quiet -p cnime-lexicon -- compile `
    --source (Join-Path $projectRoot 'benchmarks\data\lexicon-prototype.tsv') `
    --out $lexicon
if ($LASTEXITCODE -ne 0) { throw '词典编译夹具失败。' }

$dataset = Join-Path $projectRoot 'artifacts\p0-p1-check\ranking.jsonl'
& $cargo run --quiet -p cnime-dataset -- build `
    --source (Join-Path $projectRoot 'benchmarks\fixtures\dataset') `
    --lexicon $lexicon `
    --out $dataset `
    --domain mixed `
    --context-chars 64 `
    --top-k 16 `
    --min-candidates 2 `
    --max-cases 10000
if ($LASTEXITCODE -ne 0) { throw '上下文数据生成夹具失败。' }
& $cargo run --quiet -p cnime-dataset -- validate-contrast `
    --cases (Join-Path $projectRoot 'benchmarks\data\homophone-contrast.tsv') `
    --lexicon $lexicon
if ($LASTEXITCODE -ne 0) { throw '同音对照集校验失败。' }

& $cargo run --quiet -p cnime-replay -- run `
    --scenarios (Join-Path $projectRoot 'benchmarks\fixtures\replay') `
    --lexicon $lexicon `
    --out (Join-Path $projectRoot 'artifacts\p0-p1-check\replay') `
    --top-k 16
if ($LASTEXITCODE -ne 0) { throw '输入时序回放夹具失败。' }

$ftrlModel = Join-Path $projectRoot 'artifacts\p0-p1-check\ftrl.bin'
$flatDataset = [System.IO.Path]::ChangeExtension($dataset, '.tsv')
& $cargo run --quiet -p cnime-ftrl -- train `
    --data $flatDataset `
    --out $ftrlModel `
    --epochs 40 `
    --dimension 262144
if ($LASTEXITCODE -ne 0) { throw 'FTRL 训练夹具失败。' }
$predictions = Join-Path $projectRoot 'artifacts\p0-p1-check\ftrl-test.tsv'
& $cargo run --quiet -p cnime-ftrl -- predict `
    --model $ftrlModel `
    --data $flatDataset `
    --out $predictions `
    --split test
if ($LASTEXITCODE -ne 0) { throw 'FTRL 预测夹具失败。' }
$scoreDir = Join-Path $projectRoot 'artifacts\p0-p1-check\ftrl-score'
& $cargo run --quiet -p cnime-eval -- score-ranking --predictions $predictions --out $scoreDir
if ($LASTEXITCODE -ne 0) { throw 'FTRL 评分夹具失败。' }
$score = Get-Content -LiteralPath (Join-Path $scoreDir 'ranking-score.json') -Raw | ConvertFrom-Json
if ($score.cases -ne 3 -or $score.top1 -ne 1) {
    throw "FTRL 夹具指标异常: cases=$($score.cases), top1=$($score.top1)"
}

& $cargo run --quiet -p cnime-personalize-sim -- run `
    --scenario (Join-Path $projectRoot 'benchmarks\fixtures\personalization\xianjin.tsv') `
    --out (Join-Path $projectRoot 'artifacts\p0-p1-check\personalization') `
    --snapshot (Join-Path $projectRoot 'artifacts\p0-p1-check\personalization\state.bin')
if ($LASTEXITCODE -ne 0) { throw '个性化模拟夹具失败。' }

$pythonExe = Join-Path $projectRoot '.venv-cnime\Scripts\python.exe'
if (-not (Test-Path -LiteralPath $pythonExe -PathType Leaf)) {
    throw "缺少神经模型隔离环境: $pythonExe"
}
$env:PYTHONPATH = Join-Path $projectRoot 'python'
& $pythonExe -m unittest discover -s (Join-Path $projectRoot 'python\tests') -v
if ($LASTEXITCODE -ne 0) { throw 'Python 神经工具单元测试失败。' }

if ($FullNeural) {
    foreach ($architecture in @('gru', 'transformer')) {
        & (Join-Path $PSScriptRoot 'run-neural-baseline.ps1') `
            -Architecture $architecture `
            -Epochs 60 `
            -EmbeddingDim 64 `
            -HiddenDim 128 `
            -Layers 2 `
            -Heads 4 `
            -Threads 2
        if ($LASTEXITCODE -ne 0) { throw "$architecture 神经模型全链路失败。" }
        & (Join-Path $PSScriptRoot 'run-model-benchmark.ps1') `
            -Architecture $architecture `
            -Warmup 20 `
            -Iterations 100 `
            -Rounds 3 `
            -ColdRuns 1 `
            -Threads 2
        if ($LASTEXITCODE -ne 0) { throw "$architecture 模型基准失败。" }
    }
}

Write-Host 'P0/P1 工具检查通过。' -ForegroundColor Green
