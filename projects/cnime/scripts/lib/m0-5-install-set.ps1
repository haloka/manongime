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
    'licenses/opencc/LICENSE.txt',
    'licenses/opencc/NOTICE.txt',
    'licenses/cldr/LICENSE.txt',
    'licenses/pinyin-data/LICENSE.txt',
    'model-runtime/lattice-lm.bin',
    'model-runtime/primary-neural.onnx',
    'model-runtime/primary-neural-vocab.json',
    'abbreviation.lexicon',
    'model-runtime/cnime-classics.bin',
    'model-runtime/cnime-spoken-collocations.bin',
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
$script:CnimeM05PrimaryNeuralInstallSetFiles = @(
    'model-runtime/primary-neural.onnx',
    'model-runtime/primary-neural-vocab.json'
)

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
    if ([string]$Manifest.schema -notin $supportedSchemas -or
        [int]$Manifest.format_version -ne 5) {
        return $false
    }
    if ([string]$Manifest.schema -eq 'cnime-lex-xl-source-v1' -and
        ([int]$Manifest.format_version -ne 5 -or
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
        [int]$manifest.lexicon_format_version -ne 5 -or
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
    $primaryNeuralPaths = @(
        $paths | Where-Object { $_ -in $script:CnimeM05PrimaryNeuralInstallSetFiles }
    )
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
    if ($primaryNeuralPaths.Count -notin @(
        0,
        $script:CnimeM05PrimaryNeuralInstallSetFiles.Count
    ) -or ($primaryNeuralPaths.Count -ne 0 -and
        'model-runtime/lattice-lm.bin' -notin $paths)) {
        throw "M0.5 install-set contains an incomplete neural language runtime: $root"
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

    $modelIpcMinorMax = 13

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
        launcher = if ($script:CnimeM05LauncherInstallSetFile -in $paths) {
            Join-Path $root 'model-runtime\MaNongImeLauncher.exe'
        } else {
            $null
        }
        app_local_runtime = $appLocalRuntimePaths.Count -ne 0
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
