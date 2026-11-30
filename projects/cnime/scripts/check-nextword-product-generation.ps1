[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$InstallSetPath,
    [string]$OutputRoot = (
        Join-Path $PSScriptRoot '..\data-local\runs\nextword-product-shadow'
    ),
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\m0-5-install-set.ps1')
. (Join-Path $PSScriptRoot 'lib\m0-7-engine-current.ps1')
$installSet = Get-CnimeM05ValidatedInstallSet $InstallSetPath
if ($null -eq $installSet.nextword_runtime) {
    throw 'Install set has no nextword product runtime.'
}
if ($null -eq $installSet.nextword_runtime.tokenizer) {
    throw 'Install set has no training-compatible nextword tokenizer.'
}
if ($null -eq $installSet.composition_ranker) {
    throw 'Install set has no product composition ranker.'
}
if (-not $SkipBuild) {
    Push-Location $projectRoot
    try {
        cargo build --release --offline -p ime-host-windows
        if ($LASTEXITCODE -ne 0) {
            throw 'Nextword shadow host build failed.'
        }
    }
    finally {
        Pop-Location
    }
}
$outputRootFull = [IO.Path]::GetFullPath($OutputRoot)
New-Item -ItemType Directory -Path $outputRootFull -Force | Out-Null
$run = Join-Path $outputRootFull (
    [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss') + '-' +
    [Guid]::NewGuid().ToString('N')
)
$versions = Join-Path $run 'versions'
$version = Join-Path $versions ([string]$installSet.payload_id)
New-Item -ItemType Directory -Path $versions -Force | Out-Null
Copy-CnimeM05InstallSet $installSet $version
$manifest = New-CnimeM071EngineCurrentManifest `
    -InstallRoot $run `
    -VersionDirectory $version `
    -PreviousGenerationId ([string]$installSet.payload_id)
$engineCurrent = Join-Path $run 'engine-current.json'
$manifest | ConvertTo-Json -Depth 12 |
    Set-Content -LiteralPath $engineCurrent -Encoding utf8
$validated = Get-CnimeM071ValidatedEngineCurrent `
    -InstallRoot $run `
    -ManifestPath $engineCurrent
$hostBinary = Join-Path $version 'model-runtime\ime-host-windows.exe'
$output = @(
    & $hostBinary --validate-engine-current true --engine-current $engineCurrent 2>&1
)
if ($LASTEXITCODE -ne 0 -or
    ($output -join "`n") -notmatch 'status=passed' -or
    ($output -join "`n") -notmatch 'composition_ranker=.*composition-ranker\.ftrl' -or
    ($output -join "`n") -notmatch 'nextword=ready:mmap=' -or
    ($output -join "`n") -notmatch 'features=8192:schema=1:tokenizer_vocab=[1-9][0-9]+') {
    throw "Nextword isolated engine shadow failed: $($output -join ' ')"
}
$result = [ordered]@{
    schema = 'cnime-nextword-product-generation-shadow-v1'
    status = 'passed'
    generation_id = [string]$validated.generation_id
    previous_generation_id = [string]$validated.previous_generation_id
    engine_current = $engineCurrent
    host_output = @($output | ForEach-Object { [string]$_ })
    install_set_sha256 = Get-CnimeM05FileSha256 $installSet.manifest_path
    runtime_manifest_sha256 = Get-CnimeM05FileSha256 (
        [string]$installSet.nextword_runtime.manifest
    )
    tokenizer_sha256 = Get-CnimeM05FileSha256 (
        [string]$installSet.nextword_runtime.tokenizer
    )
}
$resultPath = Join-Path $run 'result.json'
$result | ConvertTo-Json -Depth 8 |
    Set-Content -LiteralPath $resultPath -Encoding utf8
$result | ConvertTo-Json -Depth 8
