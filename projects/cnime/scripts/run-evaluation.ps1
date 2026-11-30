[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$RimeIcePath,
    [string]$OutputPath
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\resolve-tools.ps1')
$source = (Resolve-Path -LiteralPath $RimeIcePath).Path
if (-not (Test-Path -LiteralPath (Join-Path $source 'rime_ice.dict.yaml') -PathType Leaf)) {
    throw "不是 rime-ice 根目录: $source"
}
if ([string]::IsNullOrWhiteSpace($OutputPath)) {
    $OutputPath = Join-Path $projectRoot 'artifacts\evaluation\rime-ice-baseline'
}
$output = [System.IO.Path]::GetFullPath($OutputPath)
New-Item -ItemType Directory -Path $output -Force | Out-Null

$cargo = Resolve-CnimeCargo -Required
$git = Resolve-CnimeGit
$revision = 'unknown'
if ($null -ne $git -and (Test-Path -LiteralPath (Join-Path $source '.git'))) {
    $revision = (& $git -c "safe.directory=$source" -C $source rev-parse HEAD).Trim()
}

& $cargo run --quiet --release -p cnime-eval -- inspect-rime `
    --source $source --source-revision $revision --out $output
if ($LASTEXITCODE -ne 0) { throw 'rime-ice 检查失败。' }

& $cargo run --quiet --release -p cnime-eval -- eval-lexicon `
    --source $source `
    --cases (Join-Path $projectRoot 'benchmarks\data\lexicon-smoke.tsv') `
    --out $output
if ($LASTEXITCODE -ne 0) { throw '词库基线评测失败。' }

& $cargo run --quiet --release -p cnime-eval -- assess-models `
    --manifest (Join-Path $projectRoot 'benchmarks\model-candidates.tsv') `
    --policy (Join-Path $projectRoot 'benchmarks\config\initial-policy.conf') `
    --out $output
if ($LASTEXITCODE -ne 0) { throw '模型工程筛选失败。' }

@(
    "source=$source"
    "revision=$revision"
    "policy=benchmarks/config/initial-policy.conf"
    "lexicon_cases=benchmarks/data/lexicon-smoke.tsv"
    "tool=cnime-eval 0.1.0"
) | Set-Content -LiteralPath (Join-Path $output 'run-manifest.txt') -Encoding utf8

Write-Host "评测完成: $output" -ForegroundColor Green
