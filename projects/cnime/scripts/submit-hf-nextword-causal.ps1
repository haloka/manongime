[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$BundleRoot,
    [string]$Flavor = 'l4x1',
    [string]$Timeout = '6h',
    [string]$Name = 'cnime-q1-5-causal-l4x1',
    [switch]$SkipRemoteCheck,
    [switch]$Submit
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$bundle = (Resolve-Path -LiteralPath $BundleRoot).Path
foreach ($relative in @(
    'bundle-manifest.json',
    'input\causal-index.json',
    'input\train.tokens.bin',
    'input\train.distill.bin',
    'input\distillation-manifest.json',
    'input\vocab.tsv',
    'input\validation.npz',
    'input\test.npz',
    'source\scripts\train-nextword-causal-teacher.py'
)) {
    if (-not (Test-Path -LiteralPath (Join-Path $bundle $relative) -PathType Leaf)) {
        throw "HF bundle 不完整: $relative"
    }
}

$manifest = Get-Content -LiteralPath (
    Join-Path $bundle 'bundle-manifest.json'
) -Raw | ConvertFrom-Json
if ($manifest.schema -ne 'cnime-hf-causal-bundle-v1' -or
    $manifest.heldout_used_for_training -ne $false -or
    @($manifest.files).Count -eq 0 -or
    @($manifest.source_files).Count -eq 0) {
    throw 'HF bundle manifest schema 或 held-out 边界无效。'
}
foreach ($file in $manifest.files) {
    $path = Join-Path $bundle ('input\' + $file.name)
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "HF bundle manifest 输入缺失: $($file.name)"
    }
    $actual = Get-Item -LiteralPath $path
    $hash = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual.Length -ne [long]$file.bytes -or $hash -ne $file.sha256) {
        throw "HF bundle 输入哈希不匹配: $($file.name)"
    }
}
foreach ($file in $manifest.source_files) {
    $relative = $file.name.Replace('/', '\')
    $path = Join-Path $bundle ('source\' + $relative)
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "HF bundle manifest 源码缺失: $($file.name)"
    }
    $actual = Get-Item -LiteralPath $path
    $hash = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual.Length -ne [long]$file.bytes -or $hash -ne $file.sha256) {
        throw "HF bundle 源码哈希不匹配: $($file.name)"
    }
}

$profile = Get-Content -LiteralPath (
    Join-Path $projectRoot 'benchmarks\hf-jobs\q1-5-causal-l4x1.json'
) -Raw | ConvertFrom-Json
$inputRoot = Join-Path $bundle 'input'
$sourceRoot = Join-Path $bundle 'source'
$outputRoot = Join-Path $bundle 'output'

if (-not $SkipRemoteCheck) {
    $account = (& hf auth whoami 2>&1 | Out-String).Trim()
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($account)) {
        throw "Hugging Face 账号检查失败。请先确认联网并运行 hf auth login。`n$account"
    }
    $hardware = (& hf jobs hardware 2>&1 | Out-String).Trim()
    if ($LASTEXITCODE -ne 0) {
        throw "Hugging Face Jobs 规格检查失败。`n$hardware"
    }
    if ($hardware -notmatch "(?m)^$([regex]::Escape($Flavor))\s") {
        throw "当前 Hugging Face Jobs 不提供规格: $Flavor"
    }
}
elseif ($Submit) {
    throw '-Submit 不允许跳过远端账号与规格检查。'
}

$command = @'
set -euo pipefail
export PYTHONPATH=/job/source/python
INITIAL_MODEL=""
if [ -f /job/output/model.pt ] && [ ! -f /job/output/metrics.json ]; then
  INITIAL_MODEL="--initial-model /job/output/model.pt"
fi
python /job/source/scripts/train-nextword-causal-teacher.py \
  --causal-index /job/input/causal-index.json \
  --distillation /job/input/train.distill.bin \
  --distillation-manifest /job/input/distillation-manifest.json \
  --vocab /job/input/vocab.tsv \
  --validation /job/input/validation.npz \
  --test /job/input/test.npz \
  --out /job/output \
  --epochs 1 \
  --batch-size 1024 \
  --negatives 1024 \
  --embedding-dim 128 \
  --model-dim 256 \
  --layers 4 \
  --heads 4 \
  --feedforward-dim 768 \
  --eval-batch-size 64 \
  --threads 8 \
  --device cuda \
  --amp \
  $INITIAL_MODEL
'@
$arguments = @(
    'jobs','run',
    '--name',$Name,
    '--flavor',$Flavor,
    '--timeout',$Timeout,
    '--detach',
    '--volume',"$inputRoot`:/job/input:ro",
    '--volume',"$sourceRoot`:/job/source:ro",
    '--volume',"$outputRoot`:/job/output:rw",
    $profile.image,
    'bash','-lc',$command
)

if (-not $Submit) {
    Write-Host '预检通过；未启动计费任务。使用 -Submit 才会提交。' -ForegroundColor Yellow
    if ($SkipRemoteCheck) {
        Write-Host '远端账号/规格: 已显式跳过'
    }
    else {
        Write-Host "账号: $account"
    }
    Write-Host "规格: $Flavor  超时: $Timeout  镜像: $($profile.image)"
    Write-Host "Bundle: $bundle"
    Write-Host '输入/源码只读挂载；output 单独读写挂载。任务启动后 CLI 会输出产物回同步命令。'
    exit 0
}

& hf @arguments
if ($LASTEXITCODE -ne 0) { throw 'Hugging Face Job 提交失败。' }
