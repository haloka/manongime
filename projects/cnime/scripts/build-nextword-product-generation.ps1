[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$BaseInstallSetPath,
    [string]$PhraseIndexPath = (
        Join-Path $PSScriptRoot '..\data-local\indexes\nextword-phrase-index\A2541FFD0E2A21377BE1143EBA8893E7FADC51CD9F89A0FBBDDDCDDA437CD0A2\files\phrase-index.cpi'
    ),
    [string]$RankerPath = (
        Join-Path $PSScriptRoot '..\data-local\models\nextword-shortlist\88DF7CC283E65B976B0CDC6A081961089E899EA4151CA5FDAB98EB00B133BFBC\files\shortlist-int8.bin'
    ),
    [string]$CalibrationPath = (
        Join-Path $PSScriptRoot '..\data-local\models\nextword-shortlist\88DF7CC283E65B976B0CDC6A081961089E899EA4151CA5FDAB98EB00B133BFBC\files\fusion-calibration.json'
    ),
    [string]$TokenizerVocabularyPath = (
        Join-Path $PSScriptRoot '..\data-local\models\nextword-candidate-teacher\4A26C2D506F50CFAF926C33E2EEB541CBB4C95DD33D18F48105435B5CD2F609C\files\vocab.tsv'
    ),
    [string]$ConfirmationPath = (
        Join-Path $PSScriptRoot '..\experiments\nextword-r14\confirmation.json'
    ),
    [string]$OutputRoot = (
        Join-Path $PSScriptRoot '..\data-local\runs\nextword-product-generation-build'
    ),
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\m0-5-install-set.ps1')
$base = Get-CnimeM05ValidatedInstallSet $BaseInstallSetPath
$index = (Resolve-Path -LiteralPath $PhraseIndexPath).Path
$ranker = (Resolve-Path -LiteralPath $RankerPath).Path
$calibration = (Resolve-Path -LiteralPath $CalibrationPath).Path
$tokenizerVocabulary = (Resolve-Path -LiteralPath $TokenizerVocabularyPath).Path
$confirmationFile = (Resolve-Path -LiteralPath $ConfirmationPath).Path

$confirmation = Get-Content -LiteralPath $confirmationFile -Raw | ConvertFrom-Json
if ([string]$confirmation.schema -ne 'cnime-nextword-r14-confirmation-v1' -or
    -not [bool]$confirmation.passed -or
    -not [bool]$confirmation.r14_closed -or
    [string]$confirmation.status -ne 'confirmed-promoted-r10-r11-runtime' -or
    [bool]$confirmation.failed_r13_assets_used) {
    throw 'R14 confirmation does not permit product generation.'
}
$calibrationValue = Get-Content -LiteralPath $calibration -Raw | ConvertFrom-Json
$rankerSha256 = Get-CnimeM05FileSha256 $ranker
if ([string]$calibrationValue.schema -ne
        'cnime-nextword-r11-fusion-calibration-v1' -or
    [int]$calibrationValue.feature_schema -ne 1 -or
    -not [string]::Equals(
        [string]$calibrationValue.ranker_sha256,
        $rankerSha256,
        [StringComparison]::OrdinalIgnoreCase
    )) {
    throw 'R11 ranker and fusion calibration are incompatible.'
}
if ((Get-Item -LiteralPath $index).Length -gt 1GB) {
    throw 'Nextword product index exceeds the 1 GiB gate.'
}

if (-not $SkipBuild) {
    Push-Location $projectRoot
    try {
        cargo build --release --offline `
            -p ime-host-windows `
            -p cnime-phrase-index `
            -p cnime-decode-ipc-probe
        if ($LASTEXITCODE -ne 0) {
            throw 'Nextword product runtime build failed.'
        }
    }
    finally {
        Pop-Location
    }
}
$hostBinary = Join-Path $projectRoot 'target\release\ime-host-windows.exe'
$indexTool = Join-Path $projectRoot 'target\release\cnime-phrase-index.exe'
foreach ($required in @($hostBinary, $indexTool)) {
    if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
        throw "Missing nextword product runtime tool: $required"
    }
}

$outputRootFull = [IO.Path]::GetFullPath($OutputRoot)
New-Item -ItemType Directory -Path $outputRootFull -Force | Out-Null
$staging = Join-Path $outputRootFull ('.staging-' + [Guid]::NewGuid().ToString('N'))
Copy-CnimeM05InstallSet $base $staging
$destination = $null
try {
    Copy-Item -LiteralPath $hostBinary -Destination (
        Join-Path $staging 'model-runtime\ime-host-windows.exe'
    ) -Force
    $nextword = Join-Path $staging 'nextword'
    New-Item -ItemType Directory -Path $nextword -Force | Out-Null
    $stagedIndex = Join-Path $nextword 'phrase-index.cpi'
    $stagedRanker = Join-Path $nextword 'shortlist-int8.bin'
    $stagedCalibration = Join-Path $nextword 'fusion-calibration.json'
    $stagedTokenizer = Join-Path $nextword 'tokenizer-vocab.tsv'
    Copy-Item -LiteralPath $index -Destination $stagedIndex
    Copy-Item -LiteralPath $ranker -Destination $stagedRanker
    Copy-Item -LiteralPath $calibration -Destination $stagedCalibration
    Copy-Item -LiteralPath $tokenizerVocabulary -Destination $stagedTokenizer

    $inspectionPath = Join-Path $staging '.nextword-index-inspection.json'
    & $indexTool inspect --index $stagedIndex --out $inspectionPath --audit true
    if ($LASTEXITCODE -ne 0) {
        throw 'Nextword compact index failed structural inspection.'
    }
    $inspection = Get-Content -LiteralPath $inspectionPath -Raw | ConvertFrom-Json
    if (-not [bool]$inspection.structure_valid -or
        [int64]$inspection.mapped_bytes -ne (Get-Item -LiteralPath $stagedIndex).Length) {
        throw 'Nextword compact index inspection is incompatible.'
    }
    Remove-Item -LiteralPath $inspectionPath -Force

    $runtimeManifestPath = Join-Path $nextword 'runtime-manifest.json'
    $runtimeManifest = [ordered]@{
        schema = 'cnime-nextword-product-runtime-v1'
        schema_version = 1
        status = 'promoted-r10-r11-r14-confirmed'
        retrieval_schema = 1
        ranker_feature_schema = 1
        ranker_feature_count = 8192
        maximum_selected_pool = 640
        tokenizer_schema = 1
        assets = [ordered]@{
            phrase_index = [ordered]@{
                bytes = (Get-Item -LiteralPath $stagedIndex).Length
                sha256 = Get-CnimeM05FileSha256 $stagedIndex
            }
            ranker = [ordered]@{
                bytes = (Get-Item -LiteralPath $stagedRanker).Length
                sha256 = Get-CnimeM05FileSha256 $stagedRanker
            }
            calibration = [ordered]@{
                bytes = (Get-Item -LiteralPath $stagedCalibration).Length
                sha256 = Get-CnimeM05FileSha256 $stagedCalibration
            }
            tokenizer = [ordered]@{
                bytes = (Get-Item -LiteralPath $stagedTokenizer).Length
                sha256 = Get-CnimeM05FileSha256 $stagedTokenizer
            }
        }
        confirmation = [ordered]@{
            schema = [string]$confirmation.schema
            sha256 = Get-CnimeM05FileSha256 $confirmationFile
            passed = $true
        }
    }
    $runtimeManifest | ConvertTo-Json -Depth 10 |
        Set-Content -LiteralPath $runtimeManifestPath -Encoding utf8

    $modelManifestPath = Join-Path $staging 'model-runtime\model-package-manifest.json'
    $modelManifest = Get-Content -LiteralPath $modelManifestPath -Raw | ConvertFrom-Json
    $hostEntry = @($modelManifest.files | Where-Object path -eq 'ime-host-windows.exe')
    if ($hostEntry.Count -ne 1) {
        throw 'Nested model manifest has no unique host entry.'
    }
    $hostEntry[0].bytes = (Get-Item -LiteralPath (
        Join-Path $staging 'model-runtime\ime-host-windows.exe'
    )).Length
    $hostEntry[0].sha256 = Get-CnimeM05FileSha256 (
        Join-Path $staging 'model-runtime\ime-host-windows.exe'
    )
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
    $modelManifest | Add-Member -Force -NotePropertyName nextword_runtime `
        -NotePropertyValue ([ordered]@{
            schema = 1
            status = 'shadow-ready'
            runtime_manifest_sha256 = Get-CnimeM05FileSha256 $runtimeManifestPath
        })
    $modelManifest | ConvertTo-Json -Depth 12 |
        Set-Content -LiteralPath $modelManifestPath -Encoding utf8

    $outerManifestPath = Join-Path $staging 'install-set-manifest.json'
    $outer = Get-Content -LiteralPath $outerManifestPath -Raw | ConvertFrom-Json
    $outer.model_payload_id = [string]$modelManifest.payload_id
    $files = [System.Collections.Generic.List[object]]::new()
    foreach ($file in @($outer.files | Where-Object {
        [string]$_.path -notin $script:CnimeM05NextwordInstallSetFiles
    })) {
        $files.Add($file)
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
    foreach ($relative in $script:CnimeM05NextwordInstallSetFiles) {
        $full = Join-Path $staging $relative.Replace('/', '\')
        $files.Add([pscustomobject][ordered]@{
            path = $relative
            bytes = (Get-Item -LiteralPath $full).Length
            sha256 = Get-CnimeM05FileSha256 $full
        })
    }
    $outer.files = @($files | Sort-Object path)
    $outer.payload_id = Get-CnimeM05InstallSetPayloadId `
        -ModelPayloadId ([string]$outer.model_payload_id) `
        -Files @($outer.files)
    $outer | ConvertTo-Json -Depth 12 |
        Set-Content -LiteralPath $outerManifestPath -Encoding utf8

    Get-CnimeM05ValidatedInstallSet $staging | Out-Null
    $destination = Join-Path $outputRootFull ([string]$outer.payload_id)
    if (Test-Path -LiteralPath $destination -PathType Container) {
        Get-CnimeM05ValidatedInstallSet $destination | Out-Null
    }
    else {
        Move-Item -LiteralPath $staging -Destination $destination
        $staging = $null
    }
}
finally {
    if ($null -ne $staging -and
        (Test-Path -LiteralPath $staging -PathType Container)) {
        $resolved = [IO.Path]::GetFullPath($staging)
        $prefix = $outputRootFull.TrimEnd('\') + '\'
        if (-not $resolved.StartsWith(
            $prefix,
            [StringComparison]::OrdinalIgnoreCase
        )) {
            throw "Refusing to clean nextword staging outside output root: $resolved"
        }
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}

$validated = Get-CnimeM05ValidatedInstallSet $destination
[ordered]@{
    schema = 'cnime-nextword-product-generation-build-v1'
    status = 'passed'
    payload_id = [string]$validated.payload_id
    model_payload_id = [string]$validated.model_payload_id
    package_directory = [string]$validated.root
    previous_generation_id = [string]$base.payload_id
    nextword_runtime = [string]$validated.nextword_runtime.manifest
    confirmation_sha256 = Get-CnimeM05FileSha256 $confirmationFile
} | ConvertTo-Json -Depth 8
