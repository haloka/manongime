[CmdletBinding()]
param(
    [string]$OutputRoot
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $projectRoot (
        'artifacts\hf-jobs\' + (Get-Date -Format 'yyyyMMdd-HHmmss') + '-q1-5-causal'
    )
}
$bundle = [IO.Path]::GetFullPath($OutputRoot)
$inputRoot = Join-Path $bundle 'input'
$sourceRoot = Join-Path $bundle 'source'
$jobOutput = Join-Path $bundle 'output'
New-Item -ItemType Directory -Path $inputRoot,$sourceRoot,$jobOutput -Force | Out-Null

$causalIndexSource = Join-Path $projectRoot (
    'artifacts\quality\accuracy-association-v5\q1.5-causal-stream-v1\causal-index.json'
)
$distillationSource = Join-Path $projectRoot (
    'artifacts\quality\accuracy-association-v5\q1.5-fivegram-distill-top8\train.distill.bin'
)
$distillationManifestSource = Join-Path $projectRoot (
    'artifacts\quality\accuracy-association-v5\q1.5-fivegram-distill-top8\manifest.json'
)
$vocabSource = Join-Path $projectRoot (
    'artifacts\quality\accuracy-association-v3\fivegram-top64\vocab.tsv'
)
$validationSource = Join-Path $projectRoot (
    'artifacts\quality\accuracy-association-v3\teacher-data-300k\validation.npz'
)
$testSource = Join-Path $projectRoot (
    'artifacts\quality\accuracy-association-v3\teacher-data-300k\test.npz'
)
$required = @(
    $causalIndexSource,
    $distillationSource,
    $distillationManifestSource,
    $vocabSource,
    $validationSource,
    $testSource
)
foreach ($path in $required) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "缺少训练输入: $path"
    }
}

$causalIndex = Get-Content -LiteralPath $causalIndexSource -Raw | ConvertFrom-Json
$encodedSource = $causalIndex.source.encoded_tokens
$stageManifestSource = $causalIndex.source.stage_manifest
foreach ($path in @($encodedSource,$stageManifestSource)) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "causal index 引用的输入不存在: $path"
    }
}

Copy-Item -LiteralPath $encodedSource -Destination (Join-Path $inputRoot 'train.tokens.bin')
Copy-Item -LiteralPath $stageManifestSource -Destination (
    Join-Path $inputRoot 'tokenized-corpus.json'
)
Copy-Item -LiteralPath $distillationSource -Destination (
    Join-Path $inputRoot 'train.distill.bin'
)
Copy-Item -LiteralPath $distillationManifestSource -Destination (
    Join-Path $inputRoot 'distillation-manifest.json'
)
Copy-Item -LiteralPath $vocabSource -Destination (Join-Path $inputRoot 'vocab.tsv')
Copy-Item -LiteralPath $validationSource -Destination (
    Join-Path $inputRoot 'validation.npz'
)
Copy-Item -LiteralPath $testSource -Destination (Join-Path $inputRoot 'test.npz')

$causalIndex.source.encoded_tokens = '/job/input/train.tokens.bin'
$causalIndex.source.stage_manifest = '/job/input/tokenized-corpus.json'
$causalIndex | ConvertTo-Json -Depth 100 |
    Set-Content -LiteralPath (Join-Path $inputRoot 'causal-index.json') -Encoding utf8

$packageSource = Join-Path $projectRoot 'python\cnime_train'
$packageDestination = Join-Path $sourceRoot 'python\cnime_train'
if (Test-Path -LiteralPath $packageDestination) {
    $packageDestinationItem = Get-Item -LiteralPath $packageDestination -Force
    if (($packageDestinationItem.Attributes -band
        [IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "拒绝清理重解析点源码目录: $packageDestination"
    }
    $resolvedPackageDestination = (Resolve-Path -LiteralPath $packageDestination).Path
    if (-not $resolvedPackageDestination.StartsWith(
        $bundle + [IO.Path]::DirectorySeparatorChar,
        [StringComparison]::OrdinalIgnoreCase
    )) {
        throw "拒绝清理训练包之外的源码目录: $resolvedPackageDestination"
    }
    Remove-Item -LiteralPath $resolvedPackageDestination -Recurse -Force
}
New-Item -ItemType Directory -Path $packageDestination -Force | Out-Null
Get-ChildItem -LiteralPath $packageSource -Force |
    Copy-Item -Destination $packageDestination -Recurse -Force
New-Item -ItemType Directory -Path (Join-Path $sourceRoot 'scripts') -Force | Out-Null
Copy-Item -LiteralPath (
    Join-Path $projectRoot 'scripts\train-nextword-causal-teacher.py'
) -Destination (Join-Path $sourceRoot 'scripts\train-nextword-causal-teacher.py') -Force

$files = Get-ChildItem -LiteralPath $inputRoot -File | Sort-Object Name
$sourceFiles = Get-ChildItem -LiteralPath $sourceRoot -File -Recurse |
    Sort-Object FullName
$manifest = [ordered]@{
    schema = 'cnime-hf-causal-bundle-v1'
    profile = 'benchmarks/hf-jobs/q1-5-causal-l4x1.json'
    project_commit = (& git -C $projectRoot rev-parse HEAD).Trim()
    created_utc = [DateTime]::UtcNow.ToString('o')
    heldout_used_for_training = $false
    files = @(
        foreach ($file in $files) {
            [ordered]@{
                name = $file.Name
                bytes = $file.Length
                sha256 = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
            }
        }
    )
    source_files = @(
        foreach ($file in $sourceFiles) {
            [ordered]@{
                name = [IO.Path]::GetRelativePath(
                    $sourceRoot,
                    $file.FullName
                ).Replace('\', '/')
                bytes = $file.Length
                sha256 = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
            }
        }
    )
}
$manifest | ConvertTo-Json -Depth 8 |
    Set-Content -LiteralPath (Join-Path $bundle 'bundle-manifest.json') -Encoding utf8

Write-Host "HF Jobs bundle: $bundle" -ForegroundColor Green
Write-Output $bundle
