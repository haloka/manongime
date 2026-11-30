[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$BaseInstallSetPath,
    [Parameter(Mandatory = $true)]
    [string]$ModelDirectory,
    [string]$OutputRoot = (Join-Path $PSScriptRoot '..\artifacts\quality\ranker-install-sets'),
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\m0-5-install-set.ps1')
$base = Get-CnimeM05ValidatedInstallSet $BaseInstallSetPath
$modelRoot = (Resolve-Path -LiteralPath $ModelDirectory).Path
$metricsPath = Join-Path $modelRoot 'metrics.json'
$candidateFiles = [ordered]@{
    'model/ranker.int8.onnx' = (Join-Path $modelRoot 'ranker.int8.onnx')
    'model/config.json' = (Join-Path $modelRoot 'config.json')
    'model/vocab.json' = (Join-Path $modelRoot 'vocab.json')
    'model/model-card.md' = (Join-Path $modelRoot 'model-card.md')
}
foreach ($path in @($candidateFiles.Values) + $metricsPath) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "Missing Q0 ranker candidate input: $path"
    }
}
$metrics = Get-Content -LiteralPath $metricsPath -Raw | ConvertFrom-Json
if ([string]$metrics.architecture -ne 'transformer' -or
    [string]$metrics.dataset_sha256 -notmatch '^[0-9a-fA-F]{64}$') {
    throw 'Q0 ranker candidate metrics are incompatible.'
}

if (-not $SkipBuild) {
    Push-Location $projectRoot
    try {
        cargo build --release --offline -p cnime-model-probe
        if ($LASTEXITCODE -ne 0) { throw 'Q0 ranker candidate probe failed to build.' }
    }
    finally {
        Pop-Location
    }
}
$probe = Join-Path $projectRoot 'target\release\cnime-model-probe.exe'
if (-not (Test-Path -LiteralPath $probe -PathType Leaf)) {
    throw "Missing Q0 ranker candidate probe: $probe"
}

$outputRootFull = [IO.Path]::GetFullPath($OutputRoot)
New-Item -ItemType Directory -Path $outputRootFull -Force | Out-Null
$staging = Join-Path $outputRootFull ('.staging-' + [Guid]::NewGuid().ToString('N'))
Copy-CnimeM05InstallSet $base $staging
$destination = $null
try {
    foreach ($relative in $candidateFiles.Keys) {
        $target = Join-Path $staging ('model-runtime\' + $relative.Replace('/', '\'))
        Copy-Item -LiteralPath $candidateFiles[$relative] -Destination $target -Force
    }

    $modelManifestPath = Join-Path $staging 'model-runtime\model-package-manifest.json'
    $modelManifest = Get-Content -LiteralPath $modelManifestPath -Raw | ConvertFrom-Json
    foreach ($relative in $candidateFiles.Keys) {
        $entry = @($modelManifest.files | Where-Object path -eq $relative)
        if ($entry.Count -ne 1) {
            throw "Q0 ranker nested manifest is missing $relative"
        }
        $full = Join-Path $staging ('model-runtime\' + $relative.Replace('/', '\'))
        $entry[0].bytes = (Get-Item -LiteralPath $full).Length
        $entry[0].sha256 = Get-CnimeM05FileSha256 $full
    }
    $modelManifest.model.id = 'cnime/q0-transformer-int8-candidate'
    $modelManifest.model.version = '0.2.0-engineering'
    $modelManifest.model.architecture = 'transformer'
    $modelManifest.model.dataset_sha256 = ([string]$metrics.dataset_sha256).ToUpperInvariant()
    $modelManifest.model.license = 'MIT'
    $modelManifest.model.quality_claim = 'engineering-closure-only'
    $modelManifest.compatibility.ipc_minor_max = 5
    $modelManifest.launch | Add-Member -Force -NotePropertyName supervisor -NotePropertyValue 'backoff-circuit-v1'
    $modelManifest.launch.arguments = @(
        '--supervise', 'true',
        '--persistent', 'true',
        '--io-timeout-ms', '500',
        '--engine-current', '<install-root>/engine-current.json'
    )
    $modelManifest.management | Add-Member -Force -NotePropertyName input_config -NotePropertyValue $true
    $modelManifest.management | Add-Member -Force -NotePropertyName frontend_status -NotePropertyValue $true
    $modelManifest.model | Add-Member -Force -NotePropertyName data_governance -NotePropertyValue (
        $metrics.dataset_governance
    )
    $hashes = @{}
    foreach ($file in @($modelManifest.files)) {
        $hashes[[string]$file.path] = [string]$file.sha256
    }
    $policy =
        'cnime-m0-5-model-payload-v1|supervisor=backoff-circuit-v1|persistent=true|pipe-instances=unlimited|connection=shared-per-tip-process|ipc=1.0-1.5|rank=1|input-config=1|frontend-status=1|graceful-shutdown=1|control-endpoint=1|engine-current=1'
    $modelManifest.payload_id = Get-CnimeM05TextSha256 (@(
        $policy,
        $hashes['ime-host-windows.exe'],
        $hashes['onnxruntime.dll'],
        $hashes['licenses/onnxruntime/LICENSE'],
        $hashes['licenses/onnxruntime/ThirdPartyNotices.txt'],
        $hashes['model/ranker.int8.onnx'],
        $hashes['model/config.json'],
        $hashes['model/vocab.json'],
        $hashes['model/model-card.md']
    ) -join "`n")
    $modelManifest.created_utc = [DateTime]::UtcNow.ToString('o')
    $modelManifest | ConvertTo-Json -Depth 12 |
        Set-Content -LiteralPath $modelManifestPath -Encoding utf8

    $outerManifestPath = Join-Path $staging 'install-set-manifest.json'
    $outer = Get-Content -LiteralPath $outerManifestPath -Raw | ConvertFrom-Json
    $outer.model_payload_id = [string]$modelManifest.payload_id
    foreach ($relative in @(
        'model-runtime/model/ranker.int8.onnx',
        'model-runtime/model/config.json',
        'model-runtime/model/vocab.json',
        'model-runtime/model/model-card.md',
        'model-runtime/model-package-manifest.json'
    )) {
        $entry = @($outer.files | Where-Object path -eq $relative)
        if ($entry.Count -ne 1) {
            throw "Q0 ranker outer manifest is missing $relative"
        }
        $full = Join-Path $staging $relative.Replace('/', '\')
        $entry[0].bytes = (Get-Item -LiteralPath $full).Length
        $entry[0].sha256 = Get-CnimeM05FileSha256 $full
    }
    $outer.payload_id = Get-CnimeM05InstallSetPayloadId `
        -ModelPayloadId ([string]$outer.model_payload_id) `
        -Files @($outer.files)
    $outer | ConvertTo-Json -Depth 12 |
        Set-Content -LiteralPath $outerManifestPath -Encoding utf8

    Get-CnimeM05ValidatedInstallSet $staging | Out-Null
    $runtime = Join-Path $staging 'model-runtime\onnxruntime.dll'
    $model = Join-Path $staging 'model-runtime\model\ranker.int8.onnx'
    $config = Join-Path $staging 'model-runtime\model\config.json'
    $vocab = Join-Path $staging 'model-runtime\model\vocab.json'
    $technology = & $probe $runtime $model $config $vocab '这个系统使用' | ConvertFrom-Json
    $finance = & $probe $runtime $model $config $vocab '公司账户需要' | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or
        [string]$technology.selected_text -ne '先进' -or
        [string]$finance.selected_text -ne '现金') {
        throw 'Q0 ranker candidate failed the two-context runtime probe.'
    }

    $destination = Join-Path $outputRootFull ([string]$outer.payload_id)
    if (Test-Path -LiteralPath $destination -PathType Container) {
        Get-CnimeM05ValidatedInstallSet $destination | Out-Null
    } else {
        Move-Item -LiteralPath $staging -Destination $destination
        $staging = $null
    }
}
finally {
    if ($null -ne $staging -and (Test-Path -LiteralPath $staging -PathType Container)) {
        $resolved = [IO.Path]::GetFullPath($staging)
        $prefix = $outputRootFull.TrimEnd('\') + '\'
        if (-not $resolved.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) {
            throw "Refusing to clean Q0 ranker staging outside its output root: $resolved"
        }
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}
$validated = Get-CnimeM05ValidatedInstallSet $destination
[ordered]@{
    schema = 'cnime-q0-ranker-install-set-v1'
    status = 'passed'
    payload_id = [string]$validated.payload_id
    model_payload_id = [string]$validated.model_payload_id
    package_directory = [string]$validated.root
    model_metrics = $metricsPath
    product_quality_promotion = if (
        [bool]$metrics.dataset_governance.eligible_for_product_quality_claim
    ) { 'eligible' } else { 'blocked' }
    promotion_blockers = @($metrics.dataset_governance.promotion_blockers)
} | ConvertTo-Json -Depth 8
