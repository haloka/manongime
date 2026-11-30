. (Join-Path $PSScriptRoot 'm0-5-install-set.ps1')

$script:CnimeM05StoreProductId = 'CNIME-M0.5-ENGINEERING'
$script:CnimeM05StoreMarkerName = '.cnime-m0-5-root.json'
$script:CnimeM05StoreStateName = 'install-state.json'

function Get-CnimeM05NormalizedPath([string]$Path) {
    return [IO.Path]::GetFullPath($Path).TrimEnd('\')
}

function Assert-CnimeM05SafeStoreRoot([string]$Path) {
    $full = Get-CnimeM05NormalizedPath $Path
    if ([string]::IsNullOrWhiteSpace($full) -or
        [IO.Path]::GetPathRoot($full).TrimEnd('\') -eq $full) {
        throw "Refusing to use a drive root as an M0.5 install store: $full"
    }
    return $full
}

function Assert-CnimeM05StoreChild(
    [string]$Parent,
    [string]$Child
) {
    $parentFull = (Get-CnimeM05NormalizedPath $Parent) + '\'
    $childFull = Get-CnimeM05NormalizedPath $Child
    if (-not $childFull.StartsWith(
        $parentFull,
        [StringComparison]::OrdinalIgnoreCase
    )) {
        throw "Path escapes the M0.5 install store: $childFull"
    }
    return $childFull
}

function Read-CnimeM05StoreJson([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        return $null
    }
    return Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json
}

function Write-CnimeM05StoreJsonAtomically(
    [string]$Path,
    [object]$Value
) {
    $parent = Split-Path -Parent $Path
    New-Item -ItemType Directory -Path $parent -Force | Out-Null
    $temporary = Assert-CnimeM05StoreChild $parent (
        Join-Path $parent (
            '.' + (Split-Path -Leaf $Path) + '.tmp-' +
            [Guid]::NewGuid().ToString('N')
        )
    )
    try {
        $Value | ConvertTo-Json -Depth 10 |
            Set-Content -LiteralPath $temporary -Encoding utf8
        Move-Item -LiteralPath $temporary -Destination $Path -Force
        $temporary = $null
    }
    finally {
        if ($null -ne $temporary -and
            (Test-Path -LiteralPath $temporary -PathType Leaf)) {
            Remove-Item -LiteralPath $temporary -Force
        }
    }
}

function Get-CnimeM05StoreLayout([string]$StoreRoot) {
    $root = Assert-CnimeM05SafeStoreRoot $StoreRoot
    return [pscustomobject]@{
        root = $root
        marker = Join-Path $root $script:CnimeM05StoreMarkerName
        state = Join-Path $root $script:CnimeM05StoreStateName
        versions = Join-Path $root 'versions'
    }
}

function Get-CnimeM05ValidatedStore([string]$StoreRoot) {
    $layout = Get-CnimeM05StoreLayout $StoreRoot
    if (-not (Test-Path -LiteralPath $layout.root -PathType Container)) {
        throw "M0.5 install store does not exist: $($layout.root)"
    }
    $marker = Read-CnimeM05StoreJson $layout.marker
    if ($null -eq $marker -or
        [string]$marker.product_id -ne $script:CnimeM05StoreProductId -or
        [int]$marker.schema_version -ne 1) {
        throw "M0.5 install store marker is missing or invalid: $($layout.marker)"
    }
    return [pscustomobject]@{
        layout = $layout
        marker = $marker
        state = Read-CnimeM05StoreJson $layout.state
    }
}

function Initialize-CnimeM05InstallStore([string]$StoreRoot) {
    $layout = Get-CnimeM05StoreLayout $StoreRoot
    if (Test-Path -LiteralPath $layout.root) {
        if (-not (Test-Path -LiteralPath $layout.root -PathType Container)) {
            throw "M0.5 install store path is not a directory: $($layout.root)"
        }
        if (-not (Test-Path -LiteralPath $layout.marker -PathType Leaf) -and
            (Get-ChildItem -LiteralPath $layout.root -Force |
                Measure-Object).Count -ne 0) {
            throw "Refusing to claim a non-empty unmarked directory: $($layout.root)"
        }
    }
    else {
        New-Item -ItemType Directory -Path $layout.root | Out-Null
    }

    if (-not (Test-Path -LiteralPath $layout.marker -PathType Leaf)) {
        Write-CnimeM05StoreJsonAtomically $layout.marker ([ordered]@{
            schema_version = 1
            product_id = $script:CnimeM05StoreProductId
            created_utc = [DateTime]::UtcNow.ToString('o')
        })
    }
    Get-CnimeM05ValidatedStore $layout.root
}

function Get-CnimeM05VersionDirectory(
    [string]$VersionsRoot,
    [string]$PayloadId
) {
    if ($PayloadId -notmatch '^[0-9A-F]{64}$') {
        throw "Invalid M0.5 install-set payload ID: $PayloadId"
    }
    return Assert-CnimeM05StoreChild $VersionsRoot (
        Join-Path $VersionsRoot $PayloadId
    )
}

function Get-CnimeM05ValidatedStoredVersion(
    [string]$VersionsRoot,
    [string]$PayloadId
) {
    $version = Get-CnimeM05VersionDirectory $VersionsRoot $PayloadId
    $validated = Get-CnimeM05ValidatedInstallSet $version
    if ([string]$validated.payload_id -ne $PayloadId) {
        throw "Stored M0.5 version identity does not match its directory: $version"
    }
    return $validated
}

function Add-CnimeM05InstallSetToStore(
    [string]$VersionsRoot,
    [string]$InstallSetPath,
    [ValidateSet('None', 'AfterCopy', 'AfterStageMove')]
    [string]$FailPoint = 'None'
) {
    $source = Get-CnimeM05ValidatedInstallSet $InstallSetPath
    New-Item -ItemType Directory -Path $VersionsRoot -Force | Out-Null
    $canonical = Get-CnimeM05VersionDirectory $VersionsRoot $source.payload_id
    if (Test-Path -LiteralPath $canonical) {
        if (-not (Test-Path -LiteralPath $canonical -PathType Container)) {
            throw "Immutable M0.5 payload path is not a directory: $canonical"
        }
        return Get-CnimeM05ValidatedStoredVersion $VersionsRoot $source.payload_id
    }

    $staging = Assert-CnimeM05StoreChild $VersionsRoot (
        Join-Path $VersionsRoot (
            '.staging-' + [Guid]::NewGuid().ToString('N')
        )
    )
    try {
        Copy-CnimeM05InstallSet $source $staging
        if ($FailPoint -eq 'AfterCopy') {
            throw 'Injected M0.5 install-store failure after copy.'
        }
        $staged = Get-CnimeM05ValidatedInstallSet $staging
        if ([string]$staged.payload_id -ne [string]$source.payload_id) {
            throw 'Staged M0.5 install-set identity changed during copy.'
        }
        Move-Item -LiteralPath $staging -Destination $canonical
        $staging = $null
        if ($FailPoint -eq 'AfterStageMove') {
            throw 'Injected M0.5 install-store failure after stage move.'
        }
    }
    finally {
        if ($null -ne $staging -and
            (Test-Path -LiteralPath $staging -PathType Container)) {
            Remove-Item -LiteralPath $staging -Recurse -Force
        }
    }
    return Get-CnimeM05ValidatedStoredVersion $VersionsRoot $source.payload_id
}

function Get-CnimeM05InstallState(
    [string]$StatePath,
    [string]$VersionsRoot
) {
    $state = Read-CnimeM05StoreJson $StatePath
    if ($null -eq $state) {
        return $null
    }
    if ([int]$state.schema_version -ne 1 -or
        [string]$state.product_id -ne $script:CnimeM05StoreProductId -or
        [string]::IsNullOrWhiteSpace([string]$state.current_payload_id)) {
        throw "M0.5 install state is invalid: $StatePath"
    }
    $current = Get-CnimeM05ValidatedStoredVersion `
        $VersionsRoot `
        ([string]$state.current_payload_id)
    $previous = $null
    if (-not [string]::IsNullOrWhiteSpace([string]$state.previous_payload_id)) {
        $previous = Get-CnimeM05ValidatedStoredVersion `
            $VersionsRoot `
            ([string]$state.previous_payload_id)
    }
    return [pscustomobject]@{
        raw = $state
        current = $current
        previous = $previous
    }
}

function Invoke-CnimeM05InstallStoreTransaction(
    [ValidateSet('Install', 'Update')]
    [string]$Mode,
    [string]$StoreRoot,
    [string]$InstallSetPath,
    [ValidateSet('None', 'AfterCopy', 'AfterStageMove', 'AfterStateWrite')]
    [string]$FailPoint = 'None'
) {
    $store = Initialize-CnimeM05InstallStore $StoreRoot
    $before = Get-CnimeM05InstallState `
        $store.layout.state `
        $store.layout.versions
    if ($Mode -eq 'Update' -and $null -eq $before) {
        throw 'M0.5 update requires an existing current payload.'
    }

    $stageFailPoint = if ($FailPoint -in @('AfterCopy', 'AfterStageMove')) {
        $FailPoint
    } else {
        'None'
    }
    $installed = Add-CnimeM05InstallSetToStore `
        $store.layout.versions `
        $InstallSetPath `
        $stageFailPoint

    $previousPayloadId = $null
    if ($null -ne $before) {
        if ([string]$before.current.payload_id -eq [string]$installed.payload_id) {
            $previousPayloadId = [string]$before.raw.previous_payload_id
        }
        else {
            $previousPayloadId = [string]$before.current.payload_id
        }
    }
    $state = [ordered]@{
        schema_version = 1
        product_id = $script:CnimeM05StoreProductId
        mode = $Mode
        activated_utc = [DateTime]::UtcNow.ToString('o')
        current_payload_id = [string]$installed.payload_id
        previous_payload_id = $previousPayloadId
        model_payload_id = [string]$installed.model_payload_id
        current_directory = [string]$installed.root
        current_dll = [string]$installed.tip
        current_tool = [string]$installed.tool
        current_lexicon = [string]$installed.lexicon
        current_model_host = [string]$installed.model_host
        current_model_manifest = [string]$installed.model_manifest
    }
    Write-CnimeM05StoreJsonAtomically $store.layout.state $state
    if ($FailPoint -eq 'AfterStateWrite') {
        throw 'Injected M0.5 install-store failure after state write.'
    }
    return Get-CnimeM05InstallState `
        $store.layout.state `
        $store.layout.versions
}

function Invoke-CnimeM05InstallStoreRollback([string]$StoreRoot) {
    $store = Get-CnimeM05ValidatedStore $StoreRoot
    $before = Get-CnimeM05InstallState `
        $store.layout.state `
        $store.layout.versions
    if ($null -eq $before -or $null -eq $before.previous) {
        throw 'M0.5 rollback requires a validated previous payload.'
    }
    $state = [ordered]@{
        schema_version = 1
        product_id = $script:CnimeM05StoreProductId
        mode = 'Rollback'
        activated_utc = [DateTime]::UtcNow.ToString('o')
        current_payload_id = [string]$before.previous.payload_id
        previous_payload_id = [string]$before.current.payload_id
        model_payload_id = [string]$before.previous.model_payload_id
        current_directory = [string]$before.previous.root
        current_dll = [string]$before.previous.tip
        current_tool = [string]$before.previous.tool
        current_lexicon = [string]$before.previous.lexicon
        current_model_host = [string]$before.previous.model_host
        current_model_manifest = [string]$before.previous.model_manifest
    }
    Write-CnimeM05StoreJsonAtomically $store.layout.state $state
    return Get-CnimeM05InstallState `
        $store.layout.state `
        $store.layout.versions
}
