[CmdletBinding()]
param(
    [string]$TargetRoot
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\resolve-tools.ps1')
$git = Resolve-CnimeGit -Required
if ([string]::IsNullOrWhiteSpace($TargetRoot)) {
    $TargetRoot = Join-Path $projectRoot '.cache\sources\rime-horizontal'
}
$targetRootFull = [IO.Path]::GetFullPath($TargetRoot)
New-Item -ItemType Directory -Path $targetRootFull -Force | Out-Null

$lockPath = Join-Path $projectRoot 'benchmarks\rime-horizontal-assets.lock.json'
$lock = Get-Content -LiteralPath $lockPath -Raw | ConvertFrom-Json
foreach ($property in $lock.repositories.PSObject.Properties) {
    $source = $property.Value
    $target = Join-Path $targetRootFull $property.Name
    if (-not (Test-Path -LiteralPath $target)) {
        & $git clone --no-checkout $source.url $target
        if ($LASTEXITCODE -ne 0) { throw "克隆失败: $($property.Name)" }
    }
    & $git -c "safe.directory=$target" -C $target fetch --depth 1 origin $source.revision
    if ($LASTEXITCODE -ne 0) { throw "获取修订失败: $($property.Name)" }
    & $git -c "safe.directory=$target" -C $target checkout --detach $source.revision
    if ($LASTEXITCODE -ne 0) { throw "检出修订失败: $($property.Name)" }
    $actual = (& $git -c "safe.directory=$target" -C $target rev-parse HEAD).Trim()
    if ($actual -ne $source.revision) {
        throw "修订不一致: $($property.Name) expected=$($source.revision) actual=$actual"
    }
    Write-Host "已锁定 $($property.Name) @ $actual"
}

$assetRoot = Join-Path $targetRootFull 'assets'
New-Item -ItemType Directory -Path $assetRoot -Force | Out-Null
foreach ($property in $lock.assets.PSObject.Properties) {
    $asset = $property.Value
    $target = Join-Path $assetRoot $property.Name
    $download = $true
    if (Test-Path -LiteralPath $target) {
        $current = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash.ToLowerInvariant()
        $download = $current -ne $asset.sha256 -or
            (Get-Item -LiteralPath $target).Length -ne [long]$asset.bytes
    }
    if ($download) {
        Invoke-WebRequest -Uri $asset.url -OutFile $target
    }
    $hash = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash.ToLowerInvariant()
    $length = (Get-Item -LiteralPath $target).Length
    if ($hash -ne $asset.sha256 -or $length -ne [long]$asset.bytes) {
        throw "资产校验失败: $($property.Name) bytes=$length sha256=$hash"
    }
    Write-Host "已校验 $($property.Name) bytes=$length sha256=$hash"
}
