. (Join-Path $PSScriptRoot 'm0-5-install-set.ps1')

$script:CnimeM071EngineManifestName = 'engine-current.json'
$script:CnimeM071EngineManifestSchema = 'cnime-engine-current-v1'

function Get-CnimeM071RelativePath(
    [string]$Root,
    [string]$Path
) {
    $rootFull = [IO.Path]::GetFullPath($Root).TrimEnd('\')
    $pathFull = [IO.Path]::GetFullPath($Path)
    if (-not $pathFull.StartsWith(
        $rootFull + '\',
        [StringComparison]::OrdinalIgnoreCase
    )) {
        throw "Engine generation path escapes the install root: $pathFull"
    }
    $relative = [IO.Path]::GetRelativePath($rootFull, $pathFull).Replace('\', '/')
    if ($relative.StartsWith('../') -or
        $relative -in @('', '.', '..') -or
        [IO.Path]::IsPathFullyQualified($relative)) {
        throw "Unsafe engine generation relative path: $relative"
    }
    return $relative
}

function Get-CnimeM071InstallSetEntry(
    [object]$InstallSet,
    [string]$RelativePath
) {
    $entries = @($InstallSet.files | Where-Object path -eq $RelativePath)
    if ($entries.Count -ne 1) {
        throw "Install set does not contain exactly one engine file: $RelativePath"
    }
    return $entries[0]
}

# The engine-current.json file set of a validated install set. The Windows installer build
# compiles the same list into Setup.exe (docs/124).
function Get-CnimeM071EngineFiles([object]$Version) {
    $versionPaths = @($Version.files | ForEach-Object { [string]$_.path })
    $engineFiles = [System.Collections.Generic.List[string]]::new()
    foreach ($relative in @(
        'candidate-skin.json',
        'system.lexicon',
        'model-runtime/onnxruntime.dll',
        'model-runtime/cnime-english-tokens.tsv',
        'model-runtime/cnime-english-token-associations.tsv',
        'model-runtime/cnime-ascii-adjacency.tsv',
        'model-runtime/cnime-world-names.bin'
    )) {
        $engineFiles.Add($relative)
    }
    $hasHostPrimary = 'model-runtime/MaNongImeHost.exe' -in $versionPaths
    $hasHostAlias = 'model-runtime/ime-host-windows.exe' -in $versionPaths
    if (-not $hasHostPrimary -and -not $hasHostAlias) {
        throw 'Install set is missing required model-host executable.'
    }
    if ($hasHostPrimary) {
        $engineFiles.Add('model-runtime/MaNongImeHost.exe')
    }
    if ($hasHostAlias) {
        $engineFiles.Add('model-runtime/ime-host-windows.exe')
    }
    foreach ($legacy in @(
        'model-runtime/model/ranker.int8.onnx',
        'model-runtime/model/config.json',
        'model-runtime/model/vocab.json',
        'model-runtime/model-package-manifest.json'
    )) {
        if ($legacy -in $versionPaths) {
            $engineFiles.Add($legacy)
        }
    }
    if ($null -ne $version.correction_ranker) {
        $engineFiles.Add('correction-ranker.ftrl')
    }
    if ($null -ne $version.quantity_syntax) {
        $engineFiles.Add('model-runtime/quantity-syntax.json')
    }
    if ($null -ne $version.PSObject.Properties['primary_language'] -and $null -ne $version.primary_language) {
        $engineFiles.Add('model-runtime/primary-language.bin')
    }
    if ($null -ne $version.PSObject.Properties['lattice_lm'] -and $null -ne $version.lattice_lm) {
        $engineFiles.Add('model-runtime/lattice-lm.bin')
    }
    if ($null -ne $version.PSObject.Properties['primary_neural'] -and $null -ne $version.primary_neural) {
        foreach ($relative in $script:CnimeM05PrimaryNeuralInstallSetFiles) {
            $engineFiles.Add($relative)
        }
    }
    if ($null -ne $version.PSObject.Properties['primary_p2c'] -and $null -ne $version.primary_p2c) {
        foreach ($relative in $script:CnimeM05PrimaryP2cInstallSetFiles) {
            $engineFiles.Add($relative)
        }
        if ($null -ne $version.primary_p2c.PSObject.Properties['reverse'] -and $null -ne $version.primary_p2c.reverse) {
            $engineFiles.Add($script:CnimeM05PrimaryP2cReverseInstallSetFile)
        }
    }
    if ($null -ne $version.PSObject.Properties['phrase_plausibility'] -and $null -ne $version.phrase_plausibility) {
        $engineFiles.Add($script:CnimeM05PhrasePlausibilityInstallSetFile)
    }
    if ($null -ne $version.abbreviation_lexicon) {
        $engineFiles.Add('abbreviation.lexicon')
    }
    if ($null -ne $version.composition_ranker) {
        $engineFiles.Add('composition-ranker.ftrl')
    }
    if ($null -ne $version.exact_context_ranker) {
        $engineFiles.Add('exact-context-ranker.ftrl')
        $engineFiles.Add('exact-context-index.bin')
    }
    if ($null -ne $version.end_boundary_index) {
        $engineFiles.Add('end-boundary-index.bin')
    }
    if ($null -ne $version.nextword_runtime) {
        foreach ($relative in @($version.nextword_runtime.files)) {
            $engineFiles.Add($relative)
        }
    }
    if ($null -ne $version.structured_shadow) {
        foreach ($relative in $script:CnimeM05StructuredShadowInstallSetFiles) {
            $engineFiles.Add($relative)
        }
    }
    return $engineFiles
}

function New-CnimeM071EngineCurrentManifest(
    [string]$InstallRoot,
    [string]$VersionDirectory,
    [string]$PreviousGenerationId
) {
    $installRootFull = [IO.Path]::GetFullPath($InstallRoot).TrimEnd('\')
    $version = Get-CnimeM05ValidatedInstallSet $VersionDirectory
    $versionRelative = Get-CnimeM071RelativePath $installRootFull $version.root
    if (-not $versionRelative.StartsWith('versions/', [StringComparison]::OrdinalIgnoreCase)) {
        throw "Engine generation is not below the versions directory: $($version.root)"
    }
    if (-not [string]::IsNullOrWhiteSpace($PreviousGenerationId) -and
        $PreviousGenerationId -notmatch '^[0-9A-F]{64}$') {
        throw "Invalid previous engine generation ID: $PreviousGenerationId"
    }

    $installSetManifestRelative = Get-CnimeM071RelativePath `
        $installRootFull `
        $version.manifest_path
    $installSetManifestIdentity = [ordered]@{
        path = $installSetManifestRelative
        bytes = (Get-Item -LiteralPath $version.manifest_path).Length
        sha256 = Get-CnimeM05FileSha256 $version.manifest_path
    }
    $files = [ordered]@{}
    foreach ($relative in @(Get-CnimeM071EngineFiles $version)) {
        $entry = Get-CnimeM071InstallSetEntry $version $relative
        $files[$relative] = [ordered]@{
            path = "$versionRelative/$relative"
            bytes = [int64]$entry.bytes
            sha256 = [string]$entry.sha256
        }
    }

    return [ordered]@{
        schema = $script:CnimeM071EngineManifestSchema
        schema_version = 1
        product_id = 'CNIME-M0.1-ENGINEERING'
        generation_id = [string]$version.payload_id
        previous_generation_id = if (
            [string]::IsNullOrWhiteSpace($PreviousGenerationId) -or
            [string]$PreviousGenerationId -eq [string]$version.payload_id
        ) {
            $null
        } else {
            [string]$PreviousGenerationId
        }
        activated_utc = [DateTime]::UtcNow.ToString('o')
        compatibility = [ordered]@{
            windows_arch = 'x86_64'
            bridge_protocol_major = 1
            bridge_protocol_minor = [int]$version.model_ipc_minor_max
            minimum_bridge_protocol_minor = 0
            lexicon_schema = 2
            decoder_schema = 1
            rank_schema = 1
            skin_schema = 2
            nextword_schema = if ($null -ne $version.nextword_runtime) { 1 } else { 0 }
        }
        version_directory = $versionRelative
        install_set_manifest = $installSetManifestIdentity
        model_payload_id = [string]$version.model_payload_id
        files = $files
        signature = 'not_verified_engineering'
    }
}

function Get-CnimeM071ValidatedEngineCurrent(
    [string]$InstallRoot,
    [string]$ManifestPath = (Join-Path $InstallRoot $script:CnimeM071EngineManifestName)
) {
    $installRootFull = [IO.Path]::GetFullPath($InstallRoot).TrimEnd('\')
    $manifestFull = [IO.Path]::GetFullPath($ManifestPath)
    if (-not (Test-Path -LiteralPath $manifestFull -PathType Leaf)) {
        throw "Engine current manifest is missing: $manifestFull"
    }
    $manifest = Get-Content -LiteralPath $manifestFull -Raw | ConvertFrom-Json
    if ([string]$manifest.schema -ne $script:CnimeM071EngineManifestSchema -or
        [int]$manifest.schema_version -ne 1 -or
        [string]$manifest.product_id -ne 'CNIME-M0.1-ENGINEERING' -or
        [string]$manifest.generation_id -notmatch '^[0-9A-F]{64}$' -or
        ([string]$manifest.previous_generation_id -and
            [string]$manifest.previous_generation_id -notmatch '^[0-9A-F]{64}$') -or
        [string]$manifest.compatibility.windows_arch -ne 'x86_64' -or
        [int]$manifest.compatibility.bridge_protocol_major -ne 1 -or
        [int]$manifest.compatibility.bridge_protocol_minor -notin @(1, 2, 3, 4, 5, 6, 7, 8, 9, 10) -or
        [int]$manifest.compatibility.minimum_bridge_protocol_minor -ne 0 -or
        [int]$manifest.compatibility.lexicon_schema -ne 2 -or
        [int]$manifest.compatibility.decoder_schema -ne 1 -or
        [int]$manifest.compatibility.rank_schema -ne 1 -or
        [int]$manifest.compatibility.skin_schema -ne 2 -or
        [int]$manifest.compatibility.nextword_schema -notin @(0, 1)) {
        throw "Engine current manifest policy is invalid: $manifestFull"
    }

    $versionDirectory = Resolve-CnimeM05ManifestPath `
        $installRootFull `
        ([string]$manifest.version_directory)
    $version = Get-CnimeM05ValidatedInstallSet $versionDirectory
    if ([string]$version.payload_id -ne [string]$manifest.generation_id -or
        [string]$version.model_payload_id -ne [string]$manifest.model_payload_id -or
        [int]$version.model_ipc_minor_max -ne
            [int]$manifest.compatibility.bridge_protocol_minor) {
        throw "Engine current generation does not match the validated install set: $manifestFull"
    }

    $installManifest = $manifest.install_set_manifest
    $installManifestPath = Resolve-CnimeM05ManifestPath `
        $installRootFull `
        ([string]$installManifest.path)
    if (-not [string]::Equals(
        [IO.Path]::GetFullPath($installManifestPath),
        [IO.Path]::GetFullPath($version.manifest_path),
        [StringComparison]::OrdinalIgnoreCase
    ) -or
        [int64]$installManifest.bytes -ne (Get-Item -LiteralPath $installManifestPath).Length -or
        [string]$installManifest.sha256 -ne (Get-CnimeM05FileSha256 $installManifestPath)) {
        throw "Engine current install-set manifest identity is invalid: $manifestFull"
    }

    $required = @(Get-CnimeM071EngineFiles $version)
    if (($null -ne $version.nextword_runtime) -ne
        ([int]$manifest.compatibility.nextword_schema -eq 1)) {
        throw "Engine current nextword compatibility does not match its files: $manifestFull"
    }
    $manifestFileNames = @($manifest.files.psobject.Properties.Name)
    if ($manifestFileNames.Count -ne $required.Count -or
        @($manifestFileNames | Where-Object { $_ -notin $required }).Count -ne 0 -or
        @($required | Where-Object { $_ -notin $manifestFileNames }).Count -ne 0) {
        throw "Engine current manifest has the wrong file set: $manifestFull"
    }
    foreach ($relative in $required) {
        $expected = Get-CnimeM071InstallSetEntry $version $relative
        $actual = $manifest.files.$relative
        $actualPath = Resolve-CnimeM05ManifestPath `
            $installRootFull `
            ([string]$actual.path)
        $expectedPath = Resolve-CnimeM05ManifestPath $version.root $relative
        if (-not [string]::Equals(
            [IO.Path]::GetFullPath($actualPath),
            [IO.Path]::GetFullPath($expectedPath),
            [StringComparison]::OrdinalIgnoreCase
        ) -or
            [int64]$actual.bytes -ne [int64]$expected.bytes -or
            [string]$actual.sha256 -ne [string]$expected.sha256 -or
            (Get-Item -LiteralPath $actualPath).Length -ne [int64]$actual.bytes -or
            (Get-CnimeM05FileSha256 $actualPath) -ne [string]$actual.sha256) {
            throw "Engine current file identity is invalid: $relative"
        }
    }
    return [pscustomobject]@{
        root = $installRootFull
        manifest_path = $manifestFull
        manifest = $manifest
        generation_id = [string]$manifest.generation_id
        previous_generation_id = [string]$manifest.previous_generation_id
        version = $version
    }
}

function Set-CnimeM071EngineCurrent(
    [string]$InstallRoot,
    [string]$VersionDirectory,
    [string]$PreviousGenerationId,
    [ValidateSet('None', 'AfterTempWrite', 'AfterReplace')]
    [string]$FailPoint = 'None'
) {
    $installRootFull = [IO.Path]::GetFullPath($InstallRoot).TrimEnd('\')
    $manifestPath = Join-Path $installRootFull $script:CnimeM071EngineManifestName
    $manifest = New-CnimeM071EngineCurrentManifest `
        $installRootFull `
        $VersionDirectory `
        $PreviousGenerationId
    $temporary = Join-Path $installRootFull (
        '.' + $script:CnimeM071EngineManifestName + '.tmp-' +
        [Guid]::NewGuid().ToString('N')
    )
    try {
        $manifest | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath $temporary -Encoding utf8
        Get-CnimeM071ValidatedEngineCurrent $installRootFull $temporary | Out-Null
        if ($FailPoint -eq 'AfterTempWrite') {
            throw 'Injected engine-current failure after temporary manifest write.'
        }
        Move-Item -LiteralPath $temporary -Destination $manifestPath -Force
        $temporary = $null
        if ($FailPoint -eq 'AfterReplace') {
            throw 'Injected engine-current failure after atomic manifest replacement.'
        }
    }
    finally {
        if ($null -ne $temporary -and
            (Test-Path -LiteralPath $temporary -PathType Leaf)) {
            Remove-Item -LiteralPath $temporary -Force
        }
    }
    return Get-CnimeM071ValidatedEngineCurrent $installRootFull $manifestPath
}
