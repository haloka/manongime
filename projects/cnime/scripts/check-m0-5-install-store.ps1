[CmdletBinding()]
param(
    [string]$InstallSetPath,
    [string]$ArtifactsRoot
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\m0-5-install-store.ps1')
. (Join-Path $PSScriptRoot 'lib\product-identity.ps1')

if ([string]::IsNullOrWhiteSpace($ArtifactsRoot)) {
    $ArtifactsRoot = Join-Path $projectRoot 'artifacts\m0-5'
}
if (-not [IO.Path]::IsPathFullyQualified($ArtifactsRoot)) {
    $ArtifactsRoot = Join-Path $projectRoot $ArtifactsRoot
}
$ArtifactsRoot = [IO.Path]::GetFullPath($ArtifactsRoot).TrimEnd('\')
New-Item -ItemType Directory -Path $ArtifactsRoot -Force | Out-Null

if ([string]::IsNullOrWhiteSpace($InstallSetPath)) {
    $build = & (Join-Path $PSScriptRoot 'build-m0-5-install-set.ps1') -SkipBuild |
        ConvertFrom-Json
    if (-not [bool]$build.passed) {
        throw 'M0.5 install-set build/reuse did not pass.'
    }
    $InstallSetPath = [string]$build.package_directory
}
if (-not [IO.Path]::IsPathFullyQualified($InstallSetPath)) {
    $InstallSetPath = Join-Path $projectRoot $InstallSetPath
}
$InstallSetPath = [IO.Path]::GetFullPath($InstallSetPath).TrimEnd('\')
$baselineSet = Get-CnimeM05ValidatedInstallSet $InstallSetPath

$evidenceDirectory = Join-Path $ArtifactsRoot (
    [DateTime]::Now.ToString('yyyyMMdd-HHmmss') + '-install-store'
)
New-Item -ItemType Directory -Path $evidenceDirectory | Out-Null
$sandbox = Join-Path $evidenceDirectory 'sandbox'
New-Item -ItemType Directory -Path $sandbox | Out-Null

$tests = [System.Collections.Generic.List[object]]::new()
function Add-Test(
    [string]$Name,
    [bool]$Passed,
    [object]$Detail
) {
    $script:tests.Add([ordered]@{
        name = $Name
        passed = $Passed
        detail = $Detail
    })
    if (-not $Passed) {
        throw "M0.5 install-store check failed: $Name"
    }
}

function Get-FileIdentityOrNull([string]$Path) {
    if ([string]::IsNullOrWhiteSpace($Path) -or
        -not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        return $null
    }
    return [ordered]@{
        path = [IO.Path]::GetFullPath($Path)
        bytes = (Get-Item -LiteralPath $Path).Length
        sha256 = Get-CnimeM05FileSha256 $Path
    }
}

function Get-SystemSnapshot {
    $statePath = Join-Path (Resolve-MaNongImeSourceInstallRoot) 'install-state.json'
    $state = Read-CnimeM05StoreJson $statePath
    $installedDll = if ($null -ne $state) {
        [string]$state.current_dll
    } else {
        $null
    }
    $registryPath = 'Registry::HKEY_CLASSES_ROOT\CLSID\{98CC7BDB-F291-488C-A132-845D403D5DF9}\InprocServer32'
    $registeredDll = $null
    if (Test-Path -LiteralPath $registryPath) {
        $registeredDll = [string](
            Get-ItemPropertyValue -LiteralPath $registryPath -Name '(default)'
        )
    }
    return [ordered]@{
        installed_dll = Get-FileIdentityOrNull $installedDll
        registered_dll = $registeredDll
        model_host_pids = @(
            Get-Process -Name 'ime-host-windows','MaNongImeHost' -ErrorAction SilentlyContinue |
                Where-Object { try { $null -ne $state -and $_.Path -eq $state.current_model_host } catch { $false } } |
                Sort-Object Id |
                Select-Object -ExpandProperty Id
        )
    }
}

function Write-JsonFile(
    [string]$Path,
    [object]$Value
) {
    $Value | ConvertTo-Json -Depth 12 |
        Set-Content -LiteralPath $Path -Encoding utf8
}

function New-InstallSetVariant(
    [string]$SourcePath,
    [string]$Destination,
    [string]$Tag
) {
    $source = Get-CnimeM05ValidatedInstallSet $SourcePath
    Copy-CnimeM05InstallSet $source $Destination

    $modelCardPath = Join-Path $Destination 'model-runtime\model\model-card.md'
    Add-Content -LiteralPath $modelCardPath -Value "`nInstall-store fixture: $Tag" -Encoding utf8

    $modelManifestPath = Join-Path $Destination 'model-runtime\model-package-manifest.json'
    $modelManifest = Get-Content -LiteralPath $modelManifestPath -Raw | ConvertFrom-Json
    $modelCard = @(
        $modelManifest.files |
            Where-Object path -eq 'model/model-card.md'
    )
    if ($modelCard.Count -ne 1) {
        throw 'Fixture model package does not contain exactly one model card.'
    }
    $modelCard[0].bytes = (Get-Item -LiteralPath $modelCardPath).Length
    $modelCard[0].sha256 = Get-CnimeM05FileSha256 $modelCardPath

    $modelFilesByPath = @{}
    foreach ($file in @($modelManifest.files)) {
        $modelFilesByPath[[string]$file.path] = [string]$file.sha256
    }
    $packagePolicy = "cnime-m0-5-model-payload-v1|persistent=true|pipe-instances=unlimited|connection=shared-per-tip-process|ipc=1.0-1.$([int]$modelManifest.compatibility.ipc_minor_max)|rank=1|graceful-shutdown=1|control-endpoint=1|engine-current=1"
    $modelIdentityMaterial = @(
        $packagePolicy,
        $modelFilesByPath['ime-host-windows.exe'],
        $modelFilesByPath['onnxruntime.dll'],
        $modelFilesByPath['licenses/onnxruntime/LICENSE'],
        $modelFilesByPath['licenses/onnxruntime/ThirdPartyNotices.txt'],
        $modelFilesByPath['model/ranker.int8.onnx'],
        $modelFilesByPath['model/config.json'],
        $modelFilesByPath['model/vocab.json'],
        $modelFilesByPath['model/model-card.md']
    ) -join "`n"
    $modelManifest.payload_id = Get-CnimeM05TextSha256 $modelIdentityMaterial
    Write-JsonFile $modelManifestPath $modelManifest

    $outerManifestPath = Join-Path $Destination 'install-set-manifest.json'
    $outerManifest = Get-Content -LiteralPath $outerManifestPath -Raw | ConvertFrom-Json
    $outerManifest.model_payload_id = [string]$modelManifest.payload_id
    foreach ($relative in @(
        'model-runtime/model/model-card.md',
        'model-runtime/model-package-manifest.json'
    )) {
        $entry = @($outerManifest.files | Where-Object path -eq $relative)
        if ($entry.Count -ne 1) {
            throw "Fixture outer manifest does not contain exactly one $relative."
        }
        $full = Join-Path $Destination $relative.Replace('/', '\')
        $entry[0].bytes = (Get-Item -LiteralPath $full).Length
        $entry[0].sha256 = Get-CnimeM05FileSha256 $full
    }
    $outerManifest.payload_id = Get-CnimeM05InstallSetPayloadId `
        -ModelPayloadId ([string]$outerManifest.model_payload_id) `
        -Files @($outerManifest.files)
    Write-JsonFile $outerManifestPath $outerManifest
    return Get-CnimeM05ValidatedInstallSet $Destination
}

function Invoke-ExpectedFailure(
    [string]$Name,
    [scriptblock]$Action,
    [string]$MessageLike
) {
    $message = $null
    try {
        & $Action
    }
    catch {
        $message = $_.Exception.Message
    }
    Add-Test $Name (
        $null -ne $message -and $message -like $MessageLike
    ) $message
}

$resultPath = Join-Path $evidenceDirectory 'result.json'
$systemBefore = Get-SystemSnapshot
$failure = $null
try {
    $unmarkedRoot = Join-Path $sandbox 'unmarked-nonempty'
    New-Item -ItemType Directory -Path $unmarkedRoot | Out-Null
    Set-Content -LiteralPath (Join-Path $unmarkedRoot 'foreign.txt') -Value 'foreign'
    Invoke-ExpectedFailure 'unmarked_nonempty_root_rejected' {
        Invoke-CnimeM05InstallStoreTransaction `
            -Mode Install `
            -StoreRoot $unmarkedRoot `
            -InstallSetPath $baselineSet.root |
            Out-Null
    } 'Refusing to claim a non-empty unmarked directory:*'

    $storeRoot = Join-Path $sandbox 'store'
    Invoke-ExpectedFailure 'after_copy_interruption_reported' {
        Invoke-CnimeM05InstallStoreTransaction `
            -Mode Install `
            -StoreRoot $storeRoot `
            -InstallSetPath $baselineSet.root `
            -FailPoint AfterCopy |
            Out-Null
    } 'Injected M0.5 install-store failure after copy.'
    $afterCopyStore = Get-CnimeM05ValidatedStore $storeRoot
    $afterCopyStaging = @(
        Get-ChildItem -LiteralPath $afterCopyStore.layout.versions `
            -Directory `
            -ErrorAction SilentlyContinue |
            Where-Object Name -like '.staging-*'
    )
    Add-Test 'after_copy_has_no_state' ($null -eq $afterCopyStore.state) $afterCopyStore.state
    Add-Test 'after_copy_staging_cleaned' ($afterCopyStaging.Count -eq 0) @($afterCopyStaging.FullName)
    Add-Test 'after_copy_has_no_canonical_payload' (
        -not (Test-Path -LiteralPath (
            Get-CnimeM05VersionDirectory `
                $afterCopyStore.layout.versions `
                $baselineSet.payload_id
        ))
    ) $baselineSet.payload_id

    Invoke-ExpectedFailure 'after_stage_move_interruption_reported' {
        Invoke-CnimeM05InstallStoreTransaction `
            -Mode Install `
            -StoreRoot $storeRoot `
            -InstallSetPath $baselineSet.root `
            -FailPoint AfterStageMove |
            Out-Null
    } 'Injected M0.5 install-store failure after stage move.'
    $afterMoveStore = Get-CnimeM05ValidatedStore $storeRoot
    $orphan = Get-CnimeM05ValidatedStoredVersion `
        $afterMoveStore.layout.versions `
        $baselineSet.payload_id
    Add-Test 'after_stage_move_has_valid_orphan' (
        [string]$orphan.payload_id -eq [string]$baselineSet.payload_id
    ) $orphan.root
    Add-Test 'after_stage_move_has_no_state' ($null -eq $afterMoveStore.state) $afterMoveStore.state

    $installed = Invoke-CnimeM05InstallStoreTransaction `
        -Mode Install `
        -StoreRoot $storeRoot `
        -InstallSetPath $baselineSet.root
    Add-Test 'interrupted_install_resumes' (
        [string]$installed.current.payload_id -eq [string]$baselineSet.payload_id -and
        $null -eq $installed.previous
    ) $installed.raw

    $idempotent = Invoke-CnimeM05InstallStoreTransaction `
        -Mode Update `
        -StoreRoot $storeRoot `
        -InstallSetPath $baselineSet.root
    Add-Test 'same_payload_update_is_idempotent' (
        [string]$idempotent.current.payload_id -eq [string]$baselineSet.payload_id -and
        [string]::IsNullOrWhiteSpace([string]$idempotent.raw.previous_payload_id)
    ) $idempotent.raw

    $variantRoot = Join-Path $sandbox 'variant'
    $variant = New-InstallSetVariant $baselineSet.root $variantRoot 'variant-b'
    Add-Test 'second_content_addressed_fixture_validates' (
        [string]$variant.payload_id -ne [string]$baselineSet.payload_id -and
        [string]$variant.model_payload_id -ne [string]$baselineSet.model_payload_id
    ) ([ordered]@{
        baseline = $baselineSet.payload_id
        variant = $variant.payload_id
    })

    $updated = Invoke-CnimeM05InstallStoreTransaction `
        -Mode Update `
        -StoreRoot $storeRoot `
        -InstallSetPath $variant.root
    Add-Test 'update_switches_current_and_retains_previous' (
        [string]$updated.current.payload_id -eq [string]$variant.payload_id -and
        [string]$updated.previous.payload_id -eq [string]$baselineSet.payload_id
    ) $updated.raw

    $corruptSourceRoot = Join-Path $sandbox 'corrupt-source'
    Copy-CnimeM05InstallSet $variant $corruptSourceRoot
    Add-Content `
        -LiteralPath (Join-Path $corruptSourceRoot 'model-runtime\model\model-card.md') `
        -Value "`ncorruption" `
        -Encoding utf8
    Invoke-ExpectedFailure 'corrupt_source_rejected_before_activation' {
        Invoke-CnimeM05InstallStoreTransaction `
            -Mode Update `
            -StoreRoot $storeRoot `
            -InstallSetPath $corruptSourceRoot |
            Out-Null
    } 'M0.5 install-set file does not match its manifest:*'
    $storeAfterCorruptSource = Get-CnimeM05ValidatedStore $storeRoot
    $afterCorruptSource = Get-CnimeM05InstallState `
        $storeAfterCorruptSource.layout.state `
        $storeAfterCorruptSource.layout.versions
    Add-Test 'corrupt_source_does_not_change_state' (
        [string]$afterCorruptSource.current.payload_id -eq [string]$variant.payload_id
    ) $afterCorruptSource.raw

    $rolledBack = Invoke-CnimeM05InstallStoreRollback $storeRoot
    Add-Test 'rollback_swaps_validated_current_and_previous' (
        [string]$rolledBack.current.payload_id -eq [string]$baselineSet.payload_id -and
        [string]$rolledBack.previous.payload_id -eq [string]$variant.payload_id
    ) $rolledBack.raw

    $afterStateRoot = Join-Path $sandbox 'after-state-store'
    Invoke-ExpectedFailure 'after_state_write_interruption_reported' {
        Invoke-CnimeM05InstallStoreTransaction `
            -Mode Install `
            -StoreRoot $afterStateRoot `
            -InstallSetPath $baselineSet.root `
            -FailPoint AfterStateWrite |
            Out-Null
    } 'Injected M0.5 install-store failure after state write.'
    $afterStateStore = Get-CnimeM05ValidatedStore $afterStateRoot
    $afterState = Get-CnimeM05InstallState `
        $afterStateStore.layout.state `
        $afterStateStore.layout.versions
    Add-Test 'after_state_write_is_complete_and_recoverable' (
        [string]$afterState.current.payload_id -eq [string]$baselineSet.payload_id
    ) $afterState.raw

    $variantStoredPath = Get-CnimeM05VersionDirectory `
        (Split-Path -Parent $rolledBack.raw.current_directory) `
        $variant.payload_id
    Add-Content `
        -LiteralPath (Join-Path $variantStoredPath 'model-runtime\model\model-card.md') `
        -Value "`ncanonical corruption" `
        -Encoding utf8
    Invoke-ExpectedFailure 'tampered_canonical_payload_is_never_overwritten' {
        Invoke-CnimeM05InstallStoreTransaction `
            -Mode Update `
            -StoreRoot $storeRoot `
            -InstallSetPath $variant.root |
            Out-Null
    } 'M0.5 install-set file does not match its manifest:*'
    $rawStateAfterCanonicalTamper = Read-CnimeM05StoreJson (
        Join-Path $storeRoot 'install-state.json'
    )
    Add-Test 'canonical_tamper_does_not_change_current_pointer' (
        [string]$rawStateAfterCanonicalTamper.current_payload_id -eq
            [string]$baselineSet.payload_id
    ) $rawStateAfterCanonicalTamper

    $remainingStaging = @(
        Get-ChildItem -LiteralPath $sandbox -Recurse -Directory |
            Where-Object Name -like '.staging-*'
    )
    Add-Test 'all_staging_directories_cleaned' (
        $remainingStaging.Count -eq 0
    ) @($remainingStaging.FullName)
}
catch {
    $failure = $_
}

$systemAfter = Get-SystemSnapshot
$systemUnchanged = (
    ($systemBefore | ConvertTo-Json -Depth 6 -Compress) -eq
    ($systemAfter | ConvertTo-Json -Depth 6 -Compress)
)
if ($null -eq $failure) {
    try {
        Add-Test 'installed_tip_registration_and_host_unchanged' $systemUnchanged ([ordered]@{
            before = $systemBefore
            after = $systemAfter
        })
    }
    catch {
        $failure = $_
    }
}

$result = [ordered]@{
    schema_version = 1
    check = 'cnime-m0-5-install-store'
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
    install_set_payload_id = [string]$baselineSet.payload_id
    install_set_path = [string]$baselineSet.root
    evidence_directory = $evidenceDirectory
    test_count = $tests.Count
    tests = @($tests)
    system_before = $systemBefore
    system_after = $systemAfter
    system_unchanged = $systemUnchanged
    sandbox_cleaned = $false
    error = if ($null -ne $failure) {
        [string]$failure.Exception.Message
    } else {
        $null
    }
    passed = $null -eq $failure
}

$sandboxFull = [IO.Path]::GetFullPath($sandbox)
$evidenceFull = [IO.Path]::GetFullPath($evidenceDirectory).TrimEnd('\') + '\'
if (-not $sandboxFull.StartsWith(
    $evidenceFull,
    [StringComparison]::OrdinalIgnoreCase
)) {
    throw "Refusing to clean sandbox outside evidence directory: $sandboxFull"
}
if (Test-Path -LiteralPath $sandboxFull -PathType Container) {
    Remove-Item -LiteralPath $sandboxFull -Recurse -Force
}
$result.sandbox_cleaned = -not (Test-Path -LiteralPath $sandboxFull)
if (-not $result.sandbox_cleaned -and $null -eq $failure) {
    $result.passed = $false
    $result.error = 'Install-store sandbox cleanup failed.'
}
Write-JsonFile $resultPath $result

$result | ConvertTo-Json -Depth 12
if (-not [bool]$result.passed) {
    exit 1
}
