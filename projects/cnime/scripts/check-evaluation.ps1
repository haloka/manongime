[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\resolve-tools.ps1')
$cargo = Resolve-CnimeCargo -Required

& $cargo fmt --all -- --check
if ($LASTEXITCODE -ne 0) { throw 'cargo fmt --check 失败。' }
& $cargo test --all-targets
if ($LASTEXITCODE -ne 0) { throw 'cargo test 失败。' }

$fixtureOut = Join-Path $projectRoot 'artifacts\evaluation\fixture-scorers'
& $cargo run --quiet -p cnime-eval -- score-ranking `
    --predictions (Join-Path $projectRoot 'benchmarks\fixtures\ranking-predictions.tsv') `
    --out $fixtureOut
if ($LASTEXITCODE -ne 0) { throw '排序评分器夹具失败。' }
& $cargo run --quiet -p cnime-eval -- score-next-word `
    --predictions (Join-Path $projectRoot 'benchmarks\fixtures\next-word-predictions.tsv') `
    --out $fixtureOut
if ($LASTEXITCODE -ne 0) { throw '下一词评分器夹具失败。' }
& $cargo run --quiet -p cnime-eval -- score-keystrokes `
    --cases (Join-Path $projectRoot 'benchmarks\data\keystroke-quality-smoke.tsv') `
    --snapshots (Join-Path $projectRoot 'benchmarks\fixtures\keystroke-snapshots-smoke.tsv') `
    --out $fixtureOut
if ($LASTEXITCODE -ne 0) { throw '按键轨迹评分器夹具失败。' }

$keystrokeScore = Get-Content -LiteralPath (Join-Path $fixtureOut 'keystroke-score.json') -Raw |
    ConvertFrom-Json
if ($keystrokeScore.schema_version -ne 'cnime-keystroke-v1' -or
    $keystrokeScore.overall.cases -ne 3 -or
    [Math]::Abs($keystrokeScore.overall.final_top1 - (2.0 / 3.0)) -gt 0.000001 -or
    [Math]::Abs($keystrokeScore.overall.final_recall_at_5 - 1.0) -gt 0.000001 -or
    [Math]::Abs($keystrokeScore.overall.keystroke_saving_rate - 0.08) -gt 0.000001 -or
    $keystrokeScore.overall.latency_us.p95 -ne 260) {
    throw '按键轨迹评分器夹具指标异常。'
}

$ngramFixture = Join-Path $projectRoot 'benchmarks\fixtures\ngram-tokenized'
$ngramOut = Join-Path $projectRoot 'artifacts\evaluation\fixture-ngram'
& $cargo run --quiet -p cnime-ngram -- encode `
    --source $ngramFixture `
    --out (Join-Path $ngramOut 'encoded') `
    --min-count 1 `
    --max-vocab 100
if ($LASTEXITCODE -ne 0) { throw 'n-gram 编码夹具失败。' }
& $cargo run --quiet -p cnime-ngram -- train `
    --encoded (Join-Path $ngramOut 'encoded\train.tokens.bin') `
    --vocab (Join-Path $ngramOut 'encoded\vocab.tsv') `
    --out (Join-Path $ngramOut 'model') `
    --order 5 `
    --thresholds '1,1,1,1,1' `
    --top-k 3
if ($LASTEXITCODE -ne 0) { throw 'n-gram 训练夹具失败。' }
& $cargo run --quiet -p cnime-ngram -- evaluate `
    --model (Join-Path $ngramOut 'model') `
    --encoded (Join-Path $ngramOut 'encoded\validation.tokens.bin') `
    --out (Join-Path $ngramOut 'validation.json') `
    --strategy backoff-union
if ($LASTEXITCODE -ne 0) { throw 'n-gram 评估夹具失败。' }

$ngramScore = Get-Content -LiteralPath (Join-Path $ngramOut 'validation.json') -Raw | ConvertFrom-Json
if ($ngramScore.cases -ne 9 -or $ngramScore.recall_at_3 -lt 0.8) {
    throw "n-gram 夹具指标异常: cases=$($ngramScore.cases), recall@3=$($ngramScore.recall_at_3)"
}

Write-Host '评测工具检查通过。' -ForegroundColor Green
