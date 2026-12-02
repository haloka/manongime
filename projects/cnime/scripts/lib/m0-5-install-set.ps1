$script:CnimeM05RequiredInstallSetFiles = @(
    'candidate-skin.json',
    'lexicon-source-manifest.json',
    'model-runtime/cnime-ascii-adjacency.tsv',
    'model-runtime/cnime-english-token-associations.tsv',
    'model-runtime/cnime-english-tokens.tsv',
    'model-runtime/cnime-world-names.bin',
    'model-runtime/licenses/onnxruntime/LICENSE',
    'model-runtime/licenses/onnxruntime/ThirdPartyNotices.txt',
    'model-runtime/onnxruntime.dll',
    'system.lexicon'
)
$script:CnimeM05OptionalInstallSetFiles = @(
    'MaNongIme.exe',
    'MaNongImeControl.exe',
    'MaNongImeTip.dll',
    'model-runtime/MaNongImeHost.exe',
    'model-runtime/ime-host-windows.exe',
    'ime_tip_windows.dll',
    'cnime-tipctl.exe',
    'cnime-settings.exe',
    'model-runtime/model/config.json',
    'model-runtime/model/model-card.md',
    'model-runtime/model/ranker.int8.onnx',
    'model-runtime/model/vocab.json',
    'model-runtime/model-package-manifest.json',
    'licenses/opencc/LICENSE.txt',
    'licenses/opencc/NOTICE.txt',
    'model-runtime/quantity-syntax.json',
    'model-runtime/primary-language.bin',
    'model-runtime/lattice-lm.bin',
    'model-runtime/primary-neural.onnx',
    'model-runtime/primary-neural-vocab.json',
    'model-runtime/primary-p2c.onnx',
    'model-runtime/primary-p2c-vocab.json',
    'model-runtime/primary-p2c-r2l.onnx',
    'model-runtime/phrase-plausibility.onnx',
    'abbreviation.lexicon',
    'correction-ranker.ftrl',
    'composition-ranker.ftrl',
    'exact-context-ranker.ftrl',
    'exact-context-index.bin',
    'end-boundary-index.bin',
    'nextword/phrase-index.cpi',
    'nextword/shortlist-int8.bin',
    'nextword/fusion-calibration.json',
    'nextword/runtime-manifest.json',
    'nextword/tokenizer-vocab.tsv',
    'model-runtime/structured/ranker.int8.onnx',
    'model-runtime/structured/config.json',
    'model-runtime/structured/vocab.json',
    'vcruntime140.dll',
    'model-runtime/vcruntime140.dll',
    'model-runtime/vcruntime140_1.dll',
    'model-runtime/msvcp140.dll',
    'model-runtime/msvcp140_1.dll',
    'model-runtime/MaNongImeLauncher.exe'
)
# Microsoft VC++ runtime DLLs next to the executables that import them, so no machine-wide
# redistributable is installed (docs/124). The TIP links the CRT statically instead: it is loaded
# into other applications, where an app-local copy could shadow their own runtime.
$script:CnimeM05AppLocalRuntimeInstallSetFiles = @(
    'vcruntime140.dll',
    'model-runtime/vcruntime140.dll',
    'model-runtime/vcruntime140_1.dll',
    'model-runtime/msvcp140.dll',
    'model-runtime/msvcp140_1.dll'
)
# Starts the host from the logon task without Windows PowerShell (docs/124).
$script:CnimeM05LauncherInstallSetFile = 'model-runtime/MaNongImeLauncher.exe'
$script:CnimeM05StructuredShadowInstallSetFiles = @(
    'model-runtime/structured/ranker.int8.onnx',
    'model-runtime/structured/config.json',
    'model-runtime/structured/vocab.json'
)
# The neural character model refines the primary-language decision and needs that model too.
$script:CnimeM05PrimaryNeuralInstallSetFiles = @(
    'model-runtime/primary-neural.onnx',
    'model-runtime/primary-neural-vocab.json'
)
# The conditional pinyin-to-character model feeds the primary-language decision ranker (docs/112).
$script:CnimeM05PrimaryP2cInstallSetFiles = @(
    'model-runtime/primary-p2c.onnx',
    'model-runtime/primary-p2c-vocab.json'
)
# The optional right-to-left pinyin-to-character model; only with both files above.
$script:CnimeM05PrimaryP2cReverseInstallSetFile = 'model-runtime/primary-p2c-r2l.onnx'
# The optional distilled multi-word phrase plausibility judge (docs/164); shares primary-neural-vocab.json.
$script:CnimeM05PhrasePlausibilityInstallSetFile = 'model-runtime/phrase-plausibility.onnx'
$script:CnimeM05NextwordCoreInstallSetFiles = @(
    'nextword/phrase-index.cpi',
    'nextword/shortlist-int8.bin',
    'nextword/fusion-calibration.json',
    'nextword/runtime-manifest.json'
)
$script:CnimeM05NextwordTokenizerFile = 'nextword/tokenizer-vocab.tsv'
$script:CnimeM05NextwordInstallSetFiles = @(
    $script:CnimeM05NextwordCoreInstallSetFiles
) + @($script:CnimeM05NextwordTokenizerFile)

function Get-CnimeM05TextSha256([string]$Value) {
    $algorithm = [Security.Cryptography.SHA256]::Create()
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes($Value)
        return -join ($algorithm.ComputeHash($bytes) | ForEach-Object { $_.ToString('X2') })
    }
    finally {
        $algorithm.Dispose()
    }
}

function Get-CnimeM05InstallSetPayloadId(
    [string]$ModelPayloadId,
    [object[]]$Files
) {
    $identityLines = [System.Collections.Generic.List[string]]::new()
    $identityLines.Add('cnime-m0-5-install-set-v1')
    $identityLines.Add("model-payload=$ModelPayloadId")
    $canonicalFiles = @($Files | ForEach-Object {
        if ($_ -is [System.Collections.IDictionary]) {
            [pscustomobject]@{
                path = [string]$_['path']
                bytes = [int64]$_['bytes']
                sha256 = [string]$_['sha256']
            }
        }
        else {
            [pscustomobject]@{
                path = [string]$_.path
                bytes = [int64]$_.bytes
                sha256 = [string]$_.sha256
            }
        }
    })
    foreach ($file in @($canonicalFiles | Sort-Object path)) {
        $identityLines.Add("$($file.path)|$($file.bytes)|$($file.sha256)")
    }
    return Get-CnimeM05TextSha256 ($identityLines -join "`n")
}

function Get-CnimeM05FileSha256([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "Missing M0.5 install-set file: $Path"
    }
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToUpperInvariant()
}

function Test-CnimeLexiconSourceManifest(
    [object]$Manifest,
    [string]$LexiconPath
) {
    if ($null -eq $Manifest -or
        -not (Test-Path -LiteralPath $LexiconPath -PathType Leaf)) {
        return $false
    }
    $supportedSchemas = @(
        'cnime-m0-4-lexicon-source-v1',
        'cnime-lex-xl-source-v1'
    )
    # Version 4/5 store the same lexicon in narrower/Huffman-packed records.
    if ([string]$Manifest.schema -notin $supportedSchemas -or
        [int]$Manifest.format_version -notin @(2, 3, 4, 5)) {
        return $false
    }
    if ([string]$Manifest.schema -eq 'cnime-lex-xl-source-v1' -and
        ([int]$Manifest.format_version -notin @(3, 4, 5) -or
         [string]$Manifest.policy.runtime_layout -ne 'single-compact-mmap' -or
         [bool]$Manifest.policy.raw_source_excerpt_embedded)) {
        return $false
    }
    return (
        [int64]$Manifest.output.bytes -eq (Get-Item -LiteralPath $LexiconPath).Length -and
        [string]$Manifest.output.sha256 -eq (Get-CnimeM05FileSha256 $LexiconPath)
    )
}

function Resolve-CnimeM05ManifestPath(
    [string]$Root,
    [string]$RelativePath
) {
    if ([string]::IsNullOrWhiteSpace($RelativePath) -or
        $RelativePath -ne $RelativePath.Replace('\', '/') -or
        $RelativePath.StartsWith('/') -or
        [IO.Path]::IsPathFullyQualified($RelativePath) -or
        @($RelativePath.Split('/') | Where-Object { $_ -in @('', '.', '..') }).Count -ne 0) {
        throw "Unsafe M0.5 install-set relative path: $RelativePath"
    }
    $rootFull = [IO.Path]::GetFullPath($Root).TrimEnd('\')
    $resolved = [IO.Path]::GetFullPath((Join-Path $rootFull $RelativePath.Replace('/', '\')))
    if (-not $resolved.StartsWith(
        $rootFull + '\',
        [StringComparison]::OrdinalIgnoreCase
    )) {
        throw "M0.5 install-set path escapes its root: $RelativePath"
    }
    return $resolved
}

function Get-CnimeM05ValidatedInstallSet([string]$Path) {
    $root = [IO.Path]::GetFullPath($Path).TrimEnd('\')
    if (-not (Test-Path -LiteralPath $root -PathType Container)) {
        throw "M0.5 install-set directory does not exist: $root"
    }
    $manifestPath = Join-Path $root 'install-set-manifest.json'
    if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
        throw "M0.5 install-set manifest is missing: $manifestPath"
    }
    $manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
    if ([string]$manifest.schema -ne 'cnime-m0-5-install-set-v1' -or
        [string]$manifest.distribution_status -ne 'engineering-only' -or
        [string]$manifest.windows_arch -ne 'x86_64' -or
        [int]$manifest.lexicon_format_version -notin @(2, 3, 4, 5) -or
        [string]::IsNullOrWhiteSpace([string]$manifest.payload_id) -or
        [string]::IsNullOrWhiteSpace([string]$manifest.model_payload_id)) {
        throw "M0.5 install-set manifest policy is invalid: $manifestPath"
    }

    $files = @($manifest.files)
    $paths = @($files | ForEach-Object { [string]$_.path })
    if (('model-runtime/MaNongImeHost.exe' -notin $paths -and 'model-runtime/ime-host-windows.exe' -notin $paths) -or
        ('MaNongImeTip.dll' -notin $paths -and 'ime_tip_windows.dll' -notin $paths) -or
        ('MaNongImeControl.exe' -notin $paths -and 'cnime-tipctl.exe' -notin $paths)) {
        throw "M0.5 install-set is missing required host, tip, or control entry point: $root"
    }
    $nextwordCorePaths = @(
        $paths | Where-Object { $_ -in $script:CnimeM05NextwordCoreInstallSetFiles }
    )
    $hasNextwordTokenizer = $script:CnimeM05NextwordTokenizerFile -in $paths
    $exactContextPaths = @(
        $paths | Where-Object { $_ -in @(
            'exact-context-ranker.ftrl',
            'exact-context-index.bin'
        ) }
    )
    $structuredShadowPaths = @(
        $paths | Where-Object { $_ -in $script:CnimeM05StructuredShadowInstallSetFiles }
    )
    $primaryNeuralPaths = @(
        $paths | Where-Object { $_ -in $script:CnimeM05PrimaryNeuralInstallSetFiles }
    )
    $primaryP2cPaths = @(
        $paths | Where-Object { $_ -in $script:CnimeM05PrimaryP2cInstallSetFiles }
    )
    $hasP2cReverse = $script:CnimeM05PrimaryP2cReverseInstallSetFile -in $paths
    $hasPhrasePlausibility = $script:CnimeM05PhrasePlausibilityInstallSetFile -in $paths
    $appLocalRuntimePaths = @(
        $paths | Where-Object { $_ -in $script:CnimeM05AppLocalRuntimeInstallSetFiles }
    )
    if ($files.Count -lt $script:CnimeM05RequiredInstallSetFiles.Count -or
        $files.Count -gt (
            $script:CnimeM05RequiredInstallSetFiles.Count +
            $script:CnimeM05OptionalInstallSetFiles.Count
        ) -or
        @($paths | Sort-Object -Unique).Count -ne $paths.Count -or
        @($paths | Where-Object {
            $_ -notin $script:CnimeM05RequiredInstallSetFiles -and
            $_ -notin $script:CnimeM05OptionalInstallSetFiles
        }).Count -ne 0 -or
        @($script:CnimeM05RequiredInstallSetFiles | Where-Object { $_ -notin $paths }).Count -ne 0) {
        throw "M0.5 install-set manifest does not contain the exact required files: $root"
    }
    if ($nextwordCorePaths.Count -notin @(
        0,
        $script:CnimeM05NextwordCoreInstallSetFiles.Count
    ) -or ($hasNextwordTokenizer -and $nextwordCorePaths.Count -eq 0)) {
        throw "M0.5 install-set contains an incomplete nextword runtime: $root"
    }
    if ($exactContextPaths.Count -notin @(0, 2)) {
        throw "M0.5 install-set contains an incomplete exact-context runtime: $root"
    }
    if ($structuredShadowPaths.Count -notin @(
        0,
        $script:CnimeM05StructuredShadowInstallSetFiles.Count
    )) {
        throw "M0.5 install-set contains an incomplete structured shadow runtime: $root"
    }
    if ($primaryNeuralPaths.Count -notin @(
        0,
        $script:CnimeM05PrimaryNeuralInstallSetFiles.Count
    ) -or ($primaryNeuralPaths.Count -ne 0 -and
        'model-runtime/primary-language.bin' -notin $paths -and
        'model-runtime/lattice-lm.bin' -notin $paths) -or
        ($hasPhrasePlausibility -and $primaryNeuralPaths.Count -eq 0)) {
        throw "M0.5 install-set contains an incomplete neural language runtime: $root"
    }
    if ($primaryP2cPaths.Count -notin @(
        0,
        $script:CnimeM05PrimaryP2cInstallSetFiles.Count
    ) -or ($primaryP2cPaths.Count -ne 0 -and
        'model-runtime/primary-language.bin' -notin $paths -and
        'model-runtime/lattice-lm.bin' -notin $paths) -or
        ($hasP2cReverse -and $primaryP2cPaths.Count -eq 0)) {
        throw "M0.5 install-set contains an incomplete pinyin-to-character runtime: $root"
    }
    if ($appLocalRuntimePaths.Count -notin @(
        0,
        $script:CnimeM05AppLocalRuntimeInstallSetFiles.Count
    )) {
        throw "M0.5 install-set contains an incomplete app-local VC++ runtime: $root"
    }

    foreach ($file in $files) {
        $relative = [string]$file.path
        $full = Resolve-CnimeM05ManifestPath $root $relative
        if ([int64]$file.bytes -lt 0 -or
            (Get-Item -LiteralPath $full).Length -ne [int64]$file.bytes -or
            (Get-CnimeM05FileSha256 $full) -ne [string]$file.sha256) {
            throw "M0.5 install-set file does not match its manifest: $relative"
        }
    }
    # Branded entry points are byte-identical aliases of the frozen internal ABI files.
    # Keeping the internal filenames lets older engine manifests remain readable.
    $brandedAliases = @{
        'MaNongIme.exe' = 'cnime-settings.exe'
        'MaNongImeControl.exe' = 'cnime-tipctl.exe'
        'MaNongImeTip.dll' = 'ime_tip_windows.dll'
        'model-runtime/MaNongImeHost.exe' = 'model-runtime/ime-host-windows.exe'
    }
    foreach ($alias in $brandedAliases.Keys) {
        if ($alias -in $paths -and $brandedAliases[$alias] -in $paths) {
            $actual = @($files | Where-Object path -eq $alias)
            $original = @($files | Where-Object path -eq $brandedAliases[$alias])
            if ($original.Count -ne 1 -or $actual[0].sha256 -ne $original[0].sha256 -or $actual[0].bytes -ne $original[0].bytes) {
                throw "Branded executable differs from its internal ABI file: $alias"
            }
        }
    }
    $actualPaths = @(
        Get-ChildItem -LiteralPath $root -Recurse -File |
            ForEach-Object {
                [IO.Path]::GetRelativePath($root, $_.FullName).Replace('\', '/')
            }
    )
    $requiredDiskPaths = @($paths) + 'install-set-manifest.json'
    if ($actualPaths.Count -ne $requiredDiskPaths.Count -or
        @($actualPaths | Sort-Object -Unique).Count -ne $actualPaths.Count -or
        @($actualPaths | Where-Object { $_ -notin $requiredDiskPaths }).Count -ne 0 -or
        @($requiredDiskPaths | Where-Object { $_ -notin $actualPaths }).Count -ne 0) {
        throw "M0.5 install-set disk contents are not exact: $root"
    }

    $contentAddress = Get-CnimeM05InstallSetPayloadId `
        -ModelPayloadId ([string]$manifest.model_payload_id) `
        -Files $files
    if ($contentAddress -ne [string]$manifest.payload_id) {
        throw "M0.5 install-set payload ID is not content-addressed: $root"
    }

    $modelIpcMinorMax = 10
    $modelManifestPath = Join-Path $root 'model-runtime\model-package-manifest.json'
    if (Test-Path -LiteralPath $modelManifestPath -PathType Leaf) {
        $modelManifest = Get-Content -LiteralPath $modelManifestPath -Raw | ConvertFrom-Json
        $modelIpcMinorMax = [int]$modelManifest.compatibility.ipc_minor_max
        if ([string]$modelManifest.schema -ne 'cnime-m0-5-model-payload-v1' -or
            [string]$modelManifest.payload_id -ne [string]$manifest.model_payload_id -or
            [string]$modelManifest.distribution_status -ne 'engineering-only' -or
            [string]$modelManifest.compatibility.windows_arch -ne 'x86_64' -or
            [int]$modelManifest.compatibility.ipc_major -ne 1 -or
            [int]$modelManifest.compatibility.ipc_minor_min -ne 0 -or
            $modelIpcMinorMax -notin @(1, 2, 3, 4, 5, 6, 7, 8, 9, 10) -or
            [int]$modelManifest.compatibility.rank_schema -ne 1 -or
            [string]$modelManifest.model.quality_claim -ne 'integration-fixture-only' -or
            [bool]$modelManifest.model.product_ranking_enabled -or
            [string]$modelManifest.launch.mode -ne 'persistent-engine-current' -or
            -not [bool]$modelManifest.management.graceful_shutdown -or
            -not [bool]$modelManifest.management.control_endpoint) {
            throw "Nested M0.5 model package policy is invalid: $modelManifestPath"
        }
        if ($modelIpcMinorMax -ge 4 -and (
            [string]$modelManifest.launch.supervisor -ne 'backoff-circuit-v1' -or
            -not [bool]$modelManifest.management.input_config
        )) {
            throw "Nested M0.5 model package lacks the IPC v4 supervisor/config contract: $modelManifestPath"
        }
        if ($modelIpcMinorMax -ge 5 -and
            -not [bool]$modelManifest.management.frontend_status) {
            throw "Nested M0.5 model package lacks the IPC v5 frontend-status contract: $modelManifestPath"
        }
        $modelFiles = @($modelManifest.files)
        if ($modelFiles.Count -ne 8 -or
            @($modelFiles.path | Sort-Object -Unique).Count -ne 8) {
            throw "Nested M0.5 model package has the wrong file set: $modelManifestPath"
        }
        foreach ($modelFile in $modelFiles) {
            $relative = "model-runtime/$([string]$modelFile.path)"
            $outer = @($files | Where-Object path -eq $relative)
            if ($outer.Count -ne 1 -or
                [int64]$outer[0].bytes -ne [int64]$modelFile.bytes -or
                [string]$outer[0].sha256 -ne [string]$modelFile.sha256) {
                throw "Nested and outer M0.5 manifests disagree: $relative"
            }
        }
    }

    $skinPath = Join-Path $root 'candidate-skin.json'
    $skin = Get-Content -LiteralPath $skinPath -Raw | ConvertFrom-Json
    $skinMaxWidth = if ($null -eq $skin.layout.max_width) {
        [int]$skin.layout.width
    }
    else {
        [int]$skin.layout.max_width
    }
    if ([string]$skin.schema -ne 'cnime-candidate-skin-v2' -or
        [int]$skin.schema_version -ne 2 -or
        [string]::IsNullOrWhiteSpace([string]$skin.name) -or
        [int]$skin.layout.width -lt 240 -or
        [int]$skin.layout.width -gt 960 -or
        $skinMaxWidth -lt [int]$skin.layout.width -or
        $skinMaxWidth -gt 960 -or
        [int]$skin.layout.row_height -lt 24 -or
        [int]$skin.layout.row_height -gt 96 -or
        [int]$skin.layout.padding -lt 0 -or
        [int]$skin.layout.padding -gt 48 -or
        [int]$skin.layout.gap -lt 0 -or
        [int]$skin.layout.gap -gt 32 -or
        [int]$skin.layout.header_height -lt 0 -or
        [int]$skin.layout.header_height -gt 128 -or
        [int]$skin.layout.corner_radius -lt 0 -or
        [int]$skin.layout.corner_radius -gt 48 -or
        [int]$skin.layout.selection_radius -lt 0 -or
        [int]$skin.layout.selection_radius -gt 32 -or
        [int]$skin.layout.border_width -lt 0 -or
        [int]$skin.layout.border_width -gt 8 -or
        [int]$skin.layout.separator_width -lt 0 -or
        [int]$skin.layout.separator_width -gt 4 -or
        [string]::IsNullOrWhiteSpace([string]$skin.typography.family) -or
        [int]$skin.typography.candidate_size -lt 12 -or
        [int]$skin.typography.candidate_size -gt 48 -or
        [int]$skin.typography.annotation_size -lt 10 -or
        [int]$skin.typography.annotation_size -gt 32 -or
        [int]$skin.typography.preedit_size -lt 12 -or
        [int]$skin.typography.preedit_size -gt 56 -or
        [int]$skin.typography.preview_size -lt 10 -or
        [int]$skin.typography.preview_size -gt 32 -or
        [string]$skin.features.decoration -notin @('none', 'cosmic') -or
        @(
            [string]$skin.colors.surface,
            [string]$skin.colors.header_surface,
            [string]$skin.colors.header_card,
            [string]$skin.colors.border,
            [string]$skin.colors.separator,
            [string]$skin.colors.text,
            [string]$skin.colors.muted_text,
            [string]$skin.colors.preedit_text,
            [string]$skin.colors.selected_start,
            [string]$skin.colors.selected_end,
            [string]$skin.colors.selected_text,
            [string]$skin.colors.decoration
        ).Where({ $_ -notmatch '^#[0-9A-Fa-f]{6}$' }).Count -ne 0) {
        throw "Candidate skin policy is invalid: $skinPath"
    }

    $lexiconManifestPath = Join-Path $root 'lexicon-source-manifest.json'
    $lexiconManifest = Get-Content -LiteralPath $lexiconManifestPath -Raw | ConvertFrom-Json
    $lexiconPath = Join-Path $root 'system.lexicon'
    if (-not (Test-CnimeLexiconSourceManifest $lexiconManifest $lexiconPath)) {
        throw "Nested lexicon manifest is inconsistent: $lexiconManifestPath"
    }
    if ([int]$lexiconManifest.format_version -ne
        [int]$manifest.lexicon_format_version) {
        throw "Install-set and nested lexicon format versions disagree: $root"
    }

    $nextwordRuntime = $null
    if ($nextwordCorePaths.Count -eq $script:CnimeM05NextwordCoreInstallSetFiles.Count) {
        $nextwordManifestPath = Join-Path $root 'nextword\runtime-manifest.json'
        $nextwordManifest = Get-Content -LiteralPath $nextwordManifestPath -Raw |
            ConvertFrom-Json
        $tokenizerAssetProperty =
            $nextwordManifest.assets.PSObject.Properties['tokenizer']
        $manifestHasTokenizer = $null -ne $tokenizerAssetProperty -and
            $null -ne $tokenizerAssetProperty.Value
        $tokenizerSchemaProperty =
            $nextwordManifest.PSObject.Properties['tokenizer_schema']
        $manifestTokenizerSchema = if ($null -eq $tokenizerSchemaProperty) {
            0
        } else {
            [int]$tokenizerSchemaProperty.Value
        }
        if ([string]$nextwordManifest.schema -ne 'cnime-nextword-product-runtime-v1' -or
            [int]$nextwordManifest.schema_version -ne 1 -or
            [string]$nextwordManifest.status -ne 'promoted-r10-r11-r14-confirmed' -or
            [int]$nextwordManifest.retrieval_schema -ne 1 -or
            [int]$nextwordManifest.ranker_feature_schema -ne 1 -or
            [int]$nextwordManifest.ranker_feature_count -ne 8192 -or
            [int]$nextwordManifest.maximum_selected_pool -ne 640 -or
            ($hasNextwordTokenizer -ne $manifestHasTokenizer) -or
            ($hasNextwordTokenizer -and $manifestTokenizerSchema -ne 1) -or
            (-not $hasNextwordTokenizer -and $manifestTokenizerSchema -ne 0) -or
            [string]$nextwordManifest.confirmation.schema -ne
                'cnime-nextword-r14-confirmation-v1' -or
            -not [bool]$nextwordManifest.confirmation.passed -or
            [string]$nextwordManifest.confirmation.sha256 -notmatch
                '^[0-9A-Fa-f]{64}$') {
            throw "Nextword runtime manifest policy is invalid: $nextwordManifestPath"
        }
        $nextwordIdentities = [Collections.Generic.List[object]]::new()
        foreach ($identity in @(
            [pscustomobject]@{
                relative = 'nextword/phrase-index.cpi'
                asset = $nextwordManifest.assets.phrase_index
            },
            [pscustomobject]@{
                relative = 'nextword/shortlist-int8.bin'
                asset = $nextwordManifest.assets.ranker
            },
            [pscustomobject]@{
                relative = 'nextword/fusion-calibration.json'
                asset = $nextwordManifest.assets.calibration
            }
        )) {
            $nextwordIdentities.Add($identity)
        }
        if ($hasNextwordTokenizer) {
            $nextwordIdentities.Add([pscustomobject]@{
                relative = $script:CnimeM05NextwordTokenizerFile
                asset = $tokenizerAssetProperty.Value
            })
        }
        foreach ($identity in $nextwordIdentities) {
            $outer = @($files | Where-Object path -eq $identity.relative)
            if ($outer.Count -ne 1 -or
                [int64]$outer[0].bytes -ne [int64]$identity.asset.bytes -or
                [string]$outer[0].sha256 -ne [string]$identity.asset.sha256) {
                throw "Nextword manifest and install set disagree: $($identity.relative)"
            }
        }
        $nextwordRuntime = [pscustomobject]@{
            manifest = $nextwordManifestPath
            index = Join-Path $root 'nextword\phrase-index.cpi'
            ranker = Join-Path $root 'nextword\shortlist-int8.bin'
            calibration = Join-Path $root 'nextword\fusion-calibration.json'
            tokenizer = if ($hasNextwordTokenizer) {
                Join-Path $root 'nextword\tokenizer-vocab.tsv'
            } else {
                $null
            }
            files = @($script:CnimeM05NextwordCoreInstallSetFiles) + @(
                if ($hasNextwordTokenizer) { $script:CnimeM05NextwordTokenizerFile }
            )
        }
    }

    return [pscustomobject]@{
        root = $root
        manifest_path = $manifestPath
        manifest = $manifest
        files = $files
        payload_id = [string]$manifest.payload_id
        model_payload_id = [string]$manifest.model_payload_id
        model_ipc_minor_max = $modelIpcMinorMax
        tip = Join-Path $root $(if ('MaNongImeTip.dll' -in $paths) { 'MaNongImeTip.dll' } else { 'ime_tip_windows.dll' })
        tool = Join-Path $root $(if ('MaNongImeControl.exe' -in $paths) { 'MaNongImeControl.exe' } else { 'cnime-tipctl.exe' })
        skin = Join-Path $root 'candidate-skin.json'
        lexicon = $lexiconPath
        english_tokens = Join-Path $root 'model-runtime\cnime-english-tokens.tsv'
        english_associations = Join-Path $root 'model-runtime\cnime-english-token-associations.tsv'
        ascii_adjacency = Join-Path $root 'model-runtime\cnime-ascii-adjacency.tsv'
        world_names = Join-Path $root 'model-runtime\cnime-world-names.bin'
        abbreviation_lexicon = if ('abbreviation.lexicon' -in $paths) {
            Join-Path $root 'abbreviation.lexicon'
        } else {
            $null
        }
        lexicon_manifest = $lexiconManifestPath
        model_host = Join-Path $root $(if ('model-runtime/MaNongImeHost.exe' -in $paths) { 'model-runtime\MaNongImeHost.exe' } else { 'model-runtime\ime-host-windows.exe' })
        model_manifest = if (Test-Path -LiteralPath $modelManifestPath -PathType Leaf) { $modelManifestPath } else { $null }
        launcher = if ($script:CnimeM05LauncherInstallSetFile -in $paths) {
            Join-Path $root 'model-runtime\MaNongImeLauncher.exe'
        } else {
            $null
        }
        app_local_runtime = $appLocalRuntimePaths.Count -ne 0
        quantity_syntax = if ('model-runtime/quantity-syntax.json' -in $paths) {
            Join-Path $root 'model-runtime\quantity-syntax.json'
        } else {
            $null
        }
        primary_language = if ('model-runtime/primary-language.bin' -in $paths) {
            Join-Path $root 'model-runtime\primary-language.bin'
        } else {
            $null
        }
        lattice_lm = if ('model-runtime/lattice-lm.bin' -in $paths) {
            Join-Path $root 'model-runtime\lattice-lm.bin'
        } else {
            $null
        }
        primary_neural = if ($primaryNeuralPaths.Count -eq 2) {
            [pscustomobject]@{
                model = Join-Path $root 'model-runtime\primary-neural.onnx'
                vocab = Join-Path $root 'model-runtime\primary-neural-vocab.json'
            }
        } else {
            $null
        }
        primary_p2c = if ($primaryP2cPaths.Count -eq 2) {
            [pscustomobject]@{
                model = Join-Path $root 'model-runtime\primary-p2c.onnx'
                vocab = Join-Path $root 'model-runtime\primary-p2c-vocab.json'
                reverse = if ($hasP2cReverse) { Join-Path $root 'model-runtime\primary-p2c-r2l.onnx' } else { $null }
            }
        } else {
            $null
        }
        phrase_plausibility = if ($hasPhrasePlausibility) {
            Join-Path $root 'model-runtime\phrase-plausibility.onnx'
        } else {
            $null
        }
        structured_shadow = if ($structuredShadowPaths.Count -eq 3) {
            [pscustomobject]@{
                model = Join-Path $root 'model-runtime\structured\ranker.int8.onnx'
                config = Join-Path $root 'model-runtime\structured\config.json'
                vocab = Join-Path $root 'model-runtime\structured\vocab.json'
            }
        } else {
            $null
        }
        correction_ranker = if ('correction-ranker.ftrl' -in $paths) {
            Join-Path $root 'correction-ranker.ftrl'
        } else {
            $null
        }
        composition_ranker = if ('composition-ranker.ftrl' -in $paths) {
            Join-Path $root 'composition-ranker.ftrl'
        } else {
            $null
        }
        exact_context_ranker = if ('exact-context-ranker.ftrl' -in $paths) {
            Join-Path $root 'exact-context-ranker.ftrl'
        } else {
            $null
        }
        exact_context_index = if ('exact-context-index.bin' -in $paths) {
            Join-Path $root 'exact-context-index.bin'
        } else {
            $null
        }
        end_boundary_index = if ('end-boundary-index.bin' -in $paths) {
            Join-Path $root 'end-boundary-index.bin'
        } else {
            $null
        }
        nextword_runtime = $nextwordRuntime
    }
}

function Copy-CnimeM05InstallSet(
    [Parameter(Mandatory)]$InstallSet,
    [Parameter(Mandatory)][string]$Destination
) {
    if (Test-Path -LiteralPath $Destination) {
        throw "M0.5 install-set destination already exists: $Destination"
    }
    New-Item -ItemType Directory -Path $Destination | Out-Null
    try {
        foreach ($file in @($InstallSet.files) + [pscustomobject]@{
            path = 'install-set-manifest.json'
        }) {
            $relative = [string]$file.path
            $source = Resolve-CnimeM05ManifestPath $InstallSet.root $relative
            $target = Resolve-CnimeM05ManifestPath $Destination $relative
            New-Item -ItemType Directory -Path (Split-Path -Parent $target) -Force | Out-Null
            Copy-Item -LiteralPath $source -Destination $target
        }
    }
    catch {
        throw
    }
}
