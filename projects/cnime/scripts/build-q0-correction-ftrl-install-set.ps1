[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$BaseInstallSetPath,
    [Parameter(Mandatory = $true)]
    [string]$ModelPath,
    [string]$ContextIndexPath = '',
    [string]$EndBoundaryIndexPath = '',
    [ValidateSet('correction', 'composition', 'exact-context')]
    [string]$ModelRole = 'correction',
    [string]$OutputRoot = (Join-Path $PSScriptRoot '..\artifacts\quality\correction-ftrl-install-sets'),
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\m0-5-install-set.ps1')
$base = Get-CnimeM05ValidatedInstallSet $BaseInstallSetPath
$model = (Resolve-Path -LiteralPath $ModelPath).Path
$contextIndex = if ($ModelRole -eq 'exact-context') {
    if ([string]::IsNullOrWhiteSpace($ContextIndexPath)) {
        throw 'ContextIndexPath is required for the exact-context role.'
    }
    (Resolve-Path -LiteralPath $ContextIndexPath).Path
} else {
    $null
}
$endBoundaryIndex = if ([string]::IsNullOrWhiteSpace($EndBoundaryIndexPath)) {
    $null
} else {
    (Resolve-Path -LiteralPath $EndBoundaryIndexPath).Path
}
$assetName = if ($ModelRole -eq 'exact-context') {
    'exact-context-ranker.ftrl'
} else {
    "$ModelRole-ranker.ftrl"
}

if (-not $SkipBuild) {
    Push-Location $projectRoot
    try {
        cargo build --release --offline -p cnime-ftrl -p ime-host-windows
        if ($LASTEXITCODE -ne 0) {
            throw "$ModelRole FTRL inspector failed to build."
        }
    }
    finally {
        Pop-Location
    }
}
$tool = Join-Path $projectRoot 'target\release\cnime-ftrl.exe'
$hostBinary = Join-Path $projectRoot 'target\release\ime-host-windows.exe'
foreach ($required in @($tool, $hostBinary)) {
    if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
        throw "Missing FTRL packaging input: $required"
    }
}
if ($null -ne $endBoundaryIndex) {
    & $tool inspect-end-boundary-index --index $endBoundaryIndex --characters '的一毛猫'
    if ($LASTEXITCODE -ne 0) {
        throw 'Composition-end boundary index failed bounded binary validation.'
    }
}
$inspection = & $tool inspect --model $model | ConvertFrom-Json
if ($LASTEXITCODE -ne 0 -or
    [string]$inspection.schema -ne 'cnime-ftrl-model-inspect-v1' -or
    [int]$inspection.dimension -lt 1024 -or
    [int]$inspection.nonzero_weights -le 0) {
    throw "$ModelRole FTRL model failed bounded binary validation."
}

$outputRootFull = [IO.Path]::GetFullPath($OutputRoot)
New-Item -ItemType Directory -Path $outputRootFull -Force | Out-Null
$staging = Join-Path $outputRootFull ('.staging-' + [Guid]::NewGuid().ToString('N'))
Copy-CnimeM05InstallSet $base $staging
$destination = $null
try {
    $target = Join-Path $staging $assetName
    Copy-Item -LiteralPath $model -Destination $target -Force
    $stagedContextIndex = $null
    if ($null -ne $contextIndex) {
        $stagedContextIndex = Join-Path $staging 'exact-context-index.bin'
        Copy-Item -LiteralPath $contextIndex -Destination $stagedContextIndex -Force
    }
    $stagedEndBoundaryIndex = $null
    if ($null -ne $endBoundaryIndex) {
        $stagedEndBoundaryIndex = Join-Path $staging 'end-boundary-index.bin'
        Copy-Item -LiteralPath $endBoundaryIndex -Destination $stagedEndBoundaryIndex -Force
    }
    $stagedHost = Join-Path $staging 'model-runtime\ime-host-windows.exe'
    Copy-Item -LiteralPath $hostBinary -Destination $stagedHost -Force

    $modelManifestPath = Join-Path $staging 'model-runtime\model-package-manifest.json'
    $modelManifest = Get-Content -LiteralPath $modelManifestPath -Raw | ConvertFrom-Json
    $hostEntry = @($modelManifest.files | Where-Object path -eq 'ime-host-windows.exe')
    if ($hostEntry.Count -ne 1) {
        throw 'Nested model manifest has no unique host entry.'
    }
    $hostEntry[0].bytes = (Get-Item -LiteralPath $stagedHost).Length
    $hostEntry[0].sha256 = Get-CnimeM05FileSha256 $stagedHost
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
    $modelHashes = @{}
    foreach ($file in @($modelManifest.files)) {
        $modelHashes[[string]$file.path] = [string]$file.sha256
    }
    $policy =
        'cnime-m0-5-model-payload-v1|supervisor=backoff-circuit-v1|persistent=true|pipe-instances=unlimited|connection=shared-per-tip-process|ipc=1.0-1.5|rank=1|input-config=1|frontend-status=1|graceful-shutdown=1|control-endpoint=1|engine-current=1'
    $modelManifest.payload_id = Get-CnimeM05TextSha256 (@(
        $policy,
        $modelHashes['ime-host-windows.exe'],
        $modelHashes['onnxruntime.dll'],
        $modelHashes['licenses/onnxruntime/LICENSE'],
        $modelHashes['licenses/onnxruntime/ThirdPartyNotices.txt'],
        $modelHashes['model/ranker.int8.onnx'],
        $modelHashes['model/config.json'],
        $modelHashes['model/vocab.json'],
        $modelHashes['model/model-card.md']
    ) -join "`n")
    $modelManifest.created_utc = [DateTime]::UtcNow.ToString('o')
    $modelManifest | ConvertTo-Json -Depth 12 |
        Set-Content -LiteralPath $modelManifestPath -Encoding utf8

    $manifestPath = Join-Path $staging 'install-set-manifest.json'
    $manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
    $manifest.model_payload_id = [string]$modelManifest.payload_id
    $files = [System.Collections.Generic.List[object]]::new()
    foreach ($file in @($manifest.files | Where-Object path -ne $assetName)) {
        $files.Add($file)
    }
    $files.Add([pscustomobject][ordered]@{
        path = $assetName
        bytes = (Get-Item -LiteralPath $target).Length
        sha256 = Get-CnimeM05FileSha256 $target
    })
    if ($null -ne $stagedContextIndex) {
        $existingIndex = @($files | Where-Object path -eq 'exact-context-index.bin')
        foreach ($entry in $existingIndex) {
            [void]$files.Remove($entry)
        }
        $files.Add([pscustomobject][ordered]@{
            path = 'exact-context-index.bin'
            bytes = (Get-Item -LiteralPath $stagedContextIndex).Length
            sha256 = Get-CnimeM05FileSha256 $stagedContextIndex
        })
    }
    if ($null -ne $stagedEndBoundaryIndex) {
        $existingEndBoundary = @($files | Where-Object path -eq 'end-boundary-index.bin')
        foreach ($entry in $existingEndBoundary) {
            [void]$files.Remove($entry)
        }
        $files.Add([pscustomobject][ordered]@{
            path = 'end-boundary-index.bin'
            bytes = (Get-Item -LiteralPath $stagedEndBoundaryIndex).Length
            sha256 = Get-CnimeM05FileSha256 $stagedEndBoundaryIndex
        })
    }
    foreach ($relative in @(
        'model-runtime/ime-host-windows.exe',
        'model-runtime/model-package-manifest.json'
    )) {
        $entry = @($files | Where-Object path -eq $relative)
        if ($entry.Count -ne 1) {
            throw "Outer manifest has no unique entry: $relative"
        }
        $full = Join-Path $staging $relative.Replace('/', '\')
        $entry[0].bytes = (Get-Item -LiteralPath $full).Length
        $entry[0].sha256 = Get-CnimeM05FileSha256 $full
    }
    $manifest.files = @($files | Sort-Object path)
    $manifest.payload_id = Get-CnimeM05InstallSetPayloadId `
        -ModelPayloadId ([string]$manifest.model_payload_id) `
        -Files @($manifest.files)
    $manifest | ConvertTo-Json -Depth 12 |
        Set-Content -LiteralPath $manifestPath -Encoding utf8

    Get-CnimeM05ValidatedInstallSet $staging | Out-Null
    $destination = Join-Path $outputRootFull ([string]$manifest.payload_id)
    if (Test-Path -LiteralPath $destination -PathType Container) {
        Get-CnimeM05ValidatedInstallSet $destination | Out-Null
    }
    else {
        Move-Item -LiteralPath $staging -Destination $destination
        $staging = $null
    }
}
finally {
    if ($null -ne $staging -and (Test-Path -LiteralPath $staging -PathType Container)) {
        $resolved = [IO.Path]::GetFullPath($staging)
        $prefix = $outputRootFull.TrimEnd('\') + '\'
        if (-not $resolved.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) {
            throw "Refusing to clean FTRL staging outside its output root: $resolved"
        }
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}

$validated = Get-CnimeM05ValidatedInstallSet $destination
$selectedRanker = switch ($ModelRole) {
    'composition' { $validated.composition_ranker }
    'exact-context' { $validated.exact_context_ranker }
    default { $validated.correction_ranker }
}
$result = [ordered]@{
    schema = "cnime-q0-$ModelRole-ftrl-install-set-v1"
    status = 'passed'
    payload_id = [string]$validated.payload_id
    package_directory = [string]$validated.root
    model_role = $ModelRole
    ranker = [string]$selectedRanker
    ranker_sha256 = Get-CnimeM05FileSha256 $selectedRanker
    dimension = [int]$inspection.dimension
    nonzero_weights = [int]$inspection.nonzero_weights
    context_index = if ($null -ne $validated.exact_context_index) {
        [string]$validated.exact_context_index
    } else {
        $null
    }
    end_boundary_index = if ($null -ne $validated.end_boundary_index) {
        [string]$validated.end_boundary_index
    } else {
        $null
    }
}
if ($ModelRole -eq 'composition') {
    $result.composition_ranker = [string]$selectedRanker
    $result.composition_ranker_sha256 = Get-CnimeM05FileSha256 $selectedRanker
}
elseif ($ModelRole -eq 'exact-context') {
    $result.exact_context_ranker = [string]$selectedRanker
    $result.exact_context_ranker_sha256 = Get-CnimeM05FileSha256 $selectedRanker
}
else {
    $result.correction_ranker = [string]$selectedRanker
    $result.correction_ranker_sha256 = Get-CnimeM05FileSha256 $selectedRanker
}
$result | ConvertTo-Json -Depth 6
