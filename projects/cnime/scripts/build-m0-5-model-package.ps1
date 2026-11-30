[CmdletBinding()]
param(
    [string]$OutputRoot = (Join-Path $PSScriptRoot '..\artifacts\m0-5\packages'),
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$modelLockPath = Join-Path $projectRoot 'benchmarks\m0-5-model.lock.tsv'
$modelLock = @(Import-Csv -LiteralPath $modelLockPath -Delimiter "`t")
if ($modelLock.Count -ne 1) {
    throw 'M0.5 model lock must contain exactly one model row.'
}
$modelItem = $modelLock[0]
if ([string]$modelItem.distribution_status -ne 'engineering-only') {
    throw 'This builder currently accepts only the explicitly labelled engineering model.'
}

function Assert-Hash {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$Expected,
        [Parameter(Mandatory)][string]$Label
    )
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "Missing ${Label}: $Path"
    }
    $actual = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToUpperInvariant()
    if ($actual -ne $Expected.ToUpperInvariant()) {
        throw "$Label SHA-256 mismatch: expected=$Expected actual=$actual"
    }
    return $actual
}

function Get-TextSha256([string]$Value) {
    $algorithm = [Security.Cryptography.SHA256]::Create()
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes($Value)
        return -join ($algorithm.ComputeHash($bytes) | ForEach-Object { $_.ToString('X2') })
    }
    finally {
        $algorithm.Dispose()
    }
}

function Assert-X64Pe([string]$Path, [string]$Label) {
    $stream = [IO.File]::OpenRead($Path)
    try {
        if ($stream.Length -lt 0x40) {
            throw "$Label is too short to be a PE image."
        }
        $reader = [IO.BinaryReader]::new($stream, [Text.Encoding]::UTF8, $true)
        try {
            if ($reader.ReadUInt16() -ne 0x5A4D) {
                throw "$Label has no MZ signature."
            }
            $stream.Position = 0x3C
            $peOffset = $reader.ReadUInt32()
            if ($peOffset -gt ($stream.Length - 6)) {
                throw "$Label has an invalid PE header offset."
            }
            $stream.Position = $peOffset
            if ($reader.ReadUInt32() -ne 0x00004550) {
                throw "$Label has no PE signature."
            }
            if ($reader.ReadUInt16() -ne 0x8664) {
                throw "$Label is not an AMD64 PE image."
            }
        }
        finally {
            $reader.Dispose()
        }
    }
    finally {
        $stream.Dispose()
    }
}

$runtime = & (Join-Path $PSScriptRoot 'fetch-m0-5-runtime.ps1') | ConvertFrom-Json
$modelSource = Join-Path $projectRoot 'artifacts\neural\transformer\ranker.int8.onnx'
$configSource = Join-Path $projectRoot 'artifacts\neural\transformer\config.json'
$vocabSource = Join-Path $projectRoot 'artifacts\neural\transformer\vocab.json'
$cardSource = Join-Path $projectRoot 'artifacts\neural\transformer\model-card.md'
Assert-Hash $modelSource $modelItem.model_sha256 'engineering INT8 model' | Out-Null
Assert-Hash $configSource $modelItem.config_sha256 'model config' | Out-Null
Assert-Hash $vocabSource $modelItem.vocab_sha256 'model vocabulary' | Out-Null
Assert-Hash $cardSource $modelItem.model_card_sha256 'model card' | Out-Null
if ((Get-Item -LiteralPath $modelSource).Length -ne [int64]$modelItem.model_bytes) {
    throw 'Model byte length does not match the frozen model lock.'
}

$hostSource = Join-Path $projectRoot 'target\release\ime-host-windows.exe'
$probeSource = Join-Path $projectRoot 'target\release\cnime-model-probe.exe'
if (-not $SkipBuild) {
    Push-Location $projectRoot
    try {
        cargo build --release -p ime-host-windows --offline
        if ($LASTEXITCODE -ne 0) {
            throw 'M0.5 model host release build failed.'
        }
        cargo build --release -p cnime-model-probe --offline
        if ($LASTEXITCODE -ne 0) {
            throw 'M0.5 package session probe release build failed.'
        }
    }
    finally {
        Pop-Location
    }
}
foreach ($path in @($hostSource, $probeSource)) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "Missing release executable: $path"
    }
}
Assert-X64Pe $hostSource 'model host'
Assert-X64Pe ([string]$runtime.runtime_dll) 'ONNX Runtime'

$hostHash = (Get-FileHash -LiteralPath $hostSource -Algorithm SHA256).Hash.ToUpperInvariant()
$runtimeLicenseHash = (Get-FileHash -LiteralPath ([string]$runtime.license) -Algorithm SHA256).Hash.ToUpperInvariant()
$runtimeNoticesHash = (Get-FileHash -LiteralPath ([string]$runtime.notices) -Algorithm SHA256).Hash.ToUpperInvariant()
$requiredPackageFiles = @(
    'ime-host-windows.exe',
    'onnxruntime.dll',
    'model/ranker.int8.onnx',
    'model/config.json',
    'model/vocab.json',
    'model/model-card.md',
    'licenses/onnxruntime/LICENSE',
    'licenses/onnxruntime/ThirdPartyNotices.txt'
)
$expectedLaunchArguments = @(
    '--supervise', 'true',
    '--persistent', 'true',
    '--io-timeout-ms', '500',
    '--engine-current', '<install-root>/engine-current.json'
)
$expectedShutdownArguments = @(
    '--shutdown-existing', 'true',
    '--accept-timeout-ms', '500',
    '--io-timeout-ms', '500'
)
$expectedPackageHashes = @{
    'ime-host-windows.exe' = $hostHash
    'onnxruntime.dll' = [string]$runtime.dll_sha256
    'model/ranker.int8.onnx' = [string]$modelItem.model_sha256
    'model/config.json' = [string]$modelItem.config_sha256
    'model/vocab.json' = [string]$modelItem.vocab_sha256
    'model/model-card.md' = [string]$modelItem.model_card_sha256
    'licenses/onnxruntime/LICENSE' = $runtimeLicenseHash
    'licenses/onnxruntime/ThirdPartyNotices.txt' = $runtimeNoticesHash
}
$packagePolicy = 'cnime-m0-5-model-payload-v1|supervisor=backoff-circuit-v1|persistent=true|pipe-instances=unlimited|connection=shared-per-tip-process|ipc=1.0-1.7|rank=1|product-rank=disabled|input-config=1|frontend-status=1|sensitive-base-decode=1|graceful-shutdown=1|control-endpoint=1|engine-current=1'
$identityMaterial = @(
    $packagePolicy,
    $hostHash,
    [string]$runtime.dll_sha256,
    $runtimeLicenseHash,
    $runtimeNoticesHash,
    [string]$modelItem.model_sha256,
    [string]$modelItem.config_sha256,
    [string]$modelItem.vocab_sha256,
    [string]$modelItem.model_card_sha256
) -join "`n"
$payloadId = Get-TextSha256 $identityMaterial
$outputRootFull = [IO.Path]::GetFullPath($OutputRoot)
$payloadDirectory = Join-Path $outputRootFull $payloadId
if (Test-Path -LiteralPath $payloadDirectory) {
    $existingManifestPath = Join-Path $payloadDirectory 'model-package-manifest.json'
    if (-not (Test-Path -LiteralPath $existingManifestPath -PathType Leaf)) {
        throw "Immutable model package is incomplete: $payloadDirectory"
    }
    $existingManifest = Get-Content -LiteralPath $existingManifestPath -Raw | ConvertFrom-Json
    if ([string]$existingManifest.schema -ne 'cnime-m0-5-model-payload-v1' -or
        [string]$existingManifest.payload_id -ne $payloadId) {
        throw "Immutable model package manifest is inconsistent: $payloadDirectory"
    }
    if ([string]$existingManifest.distribution_status -ne 'engineering-only' -or
        [string]$existingManifest.compatibility.windows_arch -ne 'x86_64' -or
        [int]$existingManifest.compatibility.ipc_major -ne 1 -or
        [int]$existingManifest.compatibility.ipc_minor_min -ne 0 -or
        [int]$existingManifest.compatibility.ipc_minor_max -ne 7 -or
        [int]$existingManifest.compatibility.rank_schema -ne 1 -or
        [string]$existingManifest.model.id -ne [string]$modelItem.model_id -or
        [string]$existingManifest.model.version -ne [string]$modelItem.model_version -or
        [string]$existingManifest.model.dataset_sha256 -ne [string]$modelItem.dataset_sha256 -or
        [string]$existingManifest.model.license -ne [string]$modelItem.license -or
        [string]$existingManifest.model.quality_claim -ne 'integration-fixture-only' -or
        [bool]$existingManifest.model.product_ranking_enabled -or
        [string]$existingManifest.runtime.component -ne 'Microsoft.ML.OnnxRuntime' -or
        [string]$existingManifest.runtime.version -ne '1.24.4' -or
        [int]$existingManifest.runtime.api -ne 24 -or
        [string]$existingManifest.runtime.rust_binding -ne 'ort 2.0.0-rc.12' -or
        [int]$existingManifest.runtime.intra_threads -ne 2 -or
        [int]$existingManifest.runtime.inter_threads -ne 1 -or
        [bool]$existingManifest.runtime.intra_op_spinning -or
        [bool]$existingManifest.runtime.inter_op_spinning -or
        [string]$existingManifest.launch.mode -ne 'persistent-engine-current' -or
        [string]$existingManifest.launch.pipe_instance_limit -ne 'unlimited' -or
        [string]$existingManifest.launch.connection_model -ne 'shared-per-tip-process' -or
        [string]$existingManifest.launch.supervisor -ne 'backoff-circuit-v1' -or
        -not [bool]$existingManifest.management.graceful_shutdown -or
        -not [bool]$existingManifest.management.control_endpoint -or
        -not [bool]$existingManifest.management.input_config -or
        -not [bool]$existingManifest.management.frontend_status -or
        ((@($existingManifest.launch.arguments) -join "`n") -ne ($expectedLaunchArguments -join "`n")) -or
        ((@($existingManifest.management.shutdown_arguments) -join "`n") -ne ($expectedShutdownArguments -join "`n"))) {
        throw "Immutable model package policy is inconsistent: $payloadDirectory"
    }
    $manifestPaths = @($existingManifest.files | ForEach-Object { [string]$_.path })
    $unexpectedPaths = @($manifestPaths | Where-Object { $_ -notin $requiredPackageFiles })
    $missingPaths = @($requiredPackageFiles | Where-Object { $_ -notin $manifestPaths })
    if ($manifestPaths.Count -ne $requiredPackageFiles.Count -or
        @($manifestPaths | Sort-Object -Unique).Count -ne $manifestPaths.Count -or
        $unexpectedPaths.Count -ne 0 -or
        $missingPaths.Count -ne 0) {
        throw "Immutable model package manifest does not contain the exact required file set: $payloadDirectory"
    }
    $actualPaths = @(
        Get-ChildItem -LiteralPath $payloadDirectory -Recurse -File |
            ForEach-Object {
                [IO.Path]::GetRelativePath($payloadDirectory, $_.FullName).Replace('\', '/')
            }
    )
    $requiredDiskPaths = @($requiredPackageFiles) + 'model-package-manifest.json'
    if ($actualPaths.Count -ne $requiredDiskPaths.Count -or
        @($actualPaths | Sort-Object -Unique).Count -ne $actualPaths.Count -or
        @($actualPaths | Where-Object { $_ -notin $requiredDiskPaths }).Count -ne 0 -or
        @($requiredDiskPaths | Where-Object { $_ -notin $actualPaths }).Count -ne 0) {
        throw "Immutable model package directory contains an unexpected or missing file: $payloadDirectory"
    }
    foreach ($file in @($existingManifest.files)) {
        $relative = [string]$file.path
        if ([string]::IsNullOrWhiteSpace($relative) -or
            [IO.Path]::IsPathFullyQualified($relative) -or
            $relative.Split('/\') -contains '..') {
            throw "Unsafe path in immutable model package manifest: $relative"
        }
        $path = Join-Path $payloadDirectory $relative.Replace('/', '\')
        Assert-Hash $path ([string]$file.sha256) "packaged $relative" | Out-Null
        if (-not $expectedPackageHashes.ContainsKey($relative) -or
            [string]$file.sha256 -ne [string]$expectedPackageHashes[$relative]) {
            throw "Packaged hash is not the frozen source hash: $relative"
        }
        if ((Get-Item -LiteralPath $path).Length -ne [int64]$file.bytes) {
            throw "Packaged byte length mismatch: $relative"
        }
    }
    [ordered]@{
        schema_version = 1
        payload_id = $payloadId
        package_directory = $payloadDirectory
        manifest = $existingManifestPath
        host = (Join-Path $payloadDirectory 'ime-host-windows.exe')
        runtime = (Join-Path $payloadDirectory 'onnxruntime.dll')
        model = (Join-Path $payloadDirectory 'model\ranker.int8.onnx')
        reused = $true
        passed = $true
    } | ConvertTo-Json -Depth 4
    return
}

New-Item -ItemType Directory -Path $outputRootFull -Force | Out-Null
$staging = Join-Path $outputRootFull ('.staging-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $staging | Out-Null
try {
    $modelDirectory = Join-Path $staging 'model'
    $licenseDirectory = Join-Path $staging 'licenses\onnxruntime'
    New-Item -ItemType Directory -Path $modelDirectory,$licenseDirectory | Out-Null
    Copy-Item -LiteralPath $hostSource -Destination (Join-Path $staging 'ime-host-windows.exe')
    Copy-Item -LiteralPath ([string]$runtime.runtime_dll) -Destination (Join-Path $staging 'onnxruntime.dll')
    Copy-Item -LiteralPath $modelSource -Destination (Join-Path $modelDirectory 'ranker.int8.onnx')
    Copy-Item -LiteralPath $configSource -Destination (Join-Path $modelDirectory 'config.json')
    Copy-Item -LiteralPath $vocabSource -Destination (Join-Path $modelDirectory 'vocab.json')
    Copy-Item -LiteralPath $cardSource -Destination (Join-Path $modelDirectory 'model-card.md')
    Copy-Item -LiteralPath ([string]$runtime.license) -Destination (Join-Path $licenseDirectory 'LICENSE')
    Copy-Item -LiteralPath ([string]$runtime.notices) -Destination (Join-Path $licenseDirectory 'ThirdPartyNotices.txt')

    $files = $requiredPackageFiles | ForEach-Object {
        $path = Join-Path $staging $_.Replace('/', '\')
        [ordered]@{
            path = $_
            bytes = (Get-Item -LiteralPath $path).Length
            sha256 = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToUpperInvariant()
        }
    }
    foreach ($file in $files) {
        if (-not $expectedPackageHashes.ContainsKey([string]$file.path) -or
            [string]$file.sha256 -ne [string]$expectedPackageHashes[[string]$file.path]) {
            throw "Staged hash mismatch: $($file.path)"
        }
    }

    $manifest = [ordered]@{
        schema = 'cnime-m0-5-model-payload-v1'
        payload_id = $payloadId
        product = '当码农想要个输入法 engineering'
        distribution_status = [string]$modelItem.distribution_status
        compatibility = [ordered]@{
            windows_arch = 'x86_64'
            ipc_major = 1
            ipc_minor_min = 0
            ipc_minor_max = 7
            rank_schema = [int]$modelItem.schema_version
        }
        model = [ordered]@{
            id = [string]$modelItem.model_id
            version = [string]$modelItem.model_version
            architecture = [string]$modelItem.architecture
            dataset_sha256 = [string]$modelItem.dataset_sha256
            license = [string]$modelItem.license
            quality_claim = 'integration-fixture-only'
            product_ranking_enabled = $false
        }
        runtime = [ordered]@{
            component = 'Microsoft.ML.OnnxRuntime'
            version = '1.24.4'
            api = 24
            rust_binding = 'ort 2.0.0-rc.12'
            intra_threads = 2
            inter_threads = 1
            execution = 'sequential'
            intra_op_spinning = $false
            inter_op_spinning = $false
        }
        launch = [ordered]@{
            mode = 'persistent-engine-current'
            pipe_instance_limit = 'unlimited'
            connection_model = 'shared-per-tip-process'
            supervisor = 'backoff-circuit-v1'
            arguments = $expectedLaunchArguments
        }
        management = [ordered]@{
            graceful_shutdown = $true
            control_endpoint = $true
            input_config = $true
            frontend_status = $true
            shutdown_arguments = $expectedShutdownArguments
        }
        files = $files
        created_utc = [DateTime]::UtcNow.ToString('o')
    }
    $manifestPath = Join-Path $staging 'model-package-manifest.json'
    $manifest | ConvertTo-Json -Depth 8 |
        Set-Content -LiteralPath $manifestPath -Encoding utf8

    $probeArguments = @(
        (Join-Path $staging 'onnxruntime.dll'),
        (Join-Path $modelDirectory 'ranker.int8.onnx'),
        (Join-Path $modelDirectory 'config.json'),
        (Join-Path $modelDirectory 'vocab.json')
    )
    $technology = & $probeSource @probeArguments '这个系统使用' | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or [string]$technology.selected_text -ne '先进') {
        throw 'Staged model package failed the technology-context session probe.'
    }
    $finance = & $probeSource @probeArguments '公司账户需要' | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or [string]$finance.selected_text -ne '现金') {
        throw 'Staged model package failed the finance-context session probe.'
    }

    Move-Item -LiteralPath $staging -Destination $payloadDirectory
    $staging = $null
}
finally {
    if ($null -ne $staging -and (Test-Path -LiteralPath $staging -PathType Container)) {
        $resolved = [IO.Path]::GetFullPath($staging)
        $prefix = $outputRootFull.TrimEnd('\') + '\'
        if (-not $resolved.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) {
            throw "Refusing to clean staging outside package output: $resolved"
        }
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}

[ordered]@{
    schema_version = 1
    payload_id = $payloadId
    package_directory = $payloadDirectory
    manifest = (Join-Path $payloadDirectory 'model-package-manifest.json')
    host = (Join-Path $payloadDirectory 'ime-host-windows.exe')
    runtime = (Join-Path $payloadDirectory 'onnxruntime.dll')
    model = (Join-Path $payloadDirectory 'model\ranker.int8.onnx')
    passed = $true
} | ConvertTo-Json -Depth 4
