[CmdletBinding()]
param(
    [string]$TargetRoot
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\resolve-tools.ps1')
if ([string]::IsNullOrWhiteSpace($TargetRoot)) {
    $TargetRoot = Join-Path $projectRoot '.cache\sources'
}
$TargetRoot = [System.IO.Path]::GetFullPath($TargetRoot)
New-Item -ItemType Directory -Path $TargetRoot -Force | Out-Null

$git = Resolve-CnimeGit -Required
$lockPath = Join-Path $projectRoot 'benchmarks\sources.lock.tsv'
$sources = Import-Csv -LiteralPath $lockPath -Delimiter "`t"

foreach ($source in $sources) {
    $target = Join-Path $TargetRoot $source.source_id
    if (-not (Test-Path -LiteralPath $target)) {
        & $git clone --no-checkout $source.url $target
        if ($LASTEXITCODE -ne 0) { throw "克隆失败: $($source.source_id)" }
    }
    if (-not (Test-Path -LiteralPath (Join-Path $target '.git'))) {
        throw "目标不是 Git 仓库: $target"
    }
    & $git -c "safe.directory=$target" -C $target fetch --depth 1 origin $source.revision
    if ($LASTEXITCODE -ne 0) { throw "获取修订失败: $($source.source_id)" }
    & $git -c "safe.directory=$target" -C $target checkout --detach $source.revision
    if ($LASTEXITCODE -ne 0) { throw "检出修订失败: $($source.source_id)" }
    Write-Host "已锁定 $($source.source_id) @ $($source.revision)"
}
