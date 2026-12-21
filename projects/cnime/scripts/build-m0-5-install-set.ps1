[CmdletBinding()]
param(
    [string]$OutputRoot = (Join-Path $PSScriptRoot '..\artifacts\m0-5\install-sets'),
    [string]$LexiconPath = (Join-Path $PSScriptRoot '..\artifacts\m0-4\current\system.lexicon'),
    [string]$LexiconManifestPath = (Join-Path $PSScriptRoot '..\artifacts\m0-4\current\source-manifest.json'),
    [string]$SkinPath = (Join-Path $PSScriptRoot '..\assets\skins\candidate-skin.json'),
    [string]$EnglishTokensPath = (Join-Path $PSScriptRoot '..\assets\lexicon\cnime-english-tokens.tsv'),
    [string]$EnglishAssociationsPath = (Join-Path $PSScriptRoot '..\assets\lexicon\cnime-english-token-associations.tsv'),
    [string]$AsciiAdjacencyPath = (Join-Path $PSScriptRoot '..\assets\lexicon\cnime-ascii-adjacency.tsv'),
    [string]$WorldNamesPath = (Join-Path $PSScriptRoot '..\assets\lexicon\cnime-world-names.bin'),
    [string]$ClassicsPath = (Join-Path $PSScriptRoot '..\assets\lexicon\cnime-classics.bin'),
    [string]$SpokenCollocationsPath = (Join-Path $PSScriptRoot '..\assets\lexicon\cnime-spoken-collocations.bin'),
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\m0-5-install-set.ps1')
$tipSource = Join-Path $projectRoot 'target\release\ime_tip_windows.dll'
$tipctlSource = Join-Path $projectRoot 'target\release\cnime-tipctl.exe'
$hostSource = Join-Path $projectRoot 'target\release\ime-host-windows.exe'
$lexiconTool = Join-Path $projectRoot 'target\release\cnime-lexicon.exe'

function Get-Sha256([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "Missing install-set source file: $Path"
    }
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToUpperInvariant()
}

if (-not $SkipBuild) {
    . (Join-Path $PSScriptRoot 'lib\rust-build-env.ps1')
    $previousFlags = $env:RUSTFLAGS
    $previousEncodedFlags = $env:CARGO_ENCODED_RUSTFLAGS
    Push-Location $projectRoot
    try {
        $env:RUSTFLAGS = $null
        $env:CARGO_ENCODED_RUSTFLAGS = Get-CnimeReleaseRustFlags
        cargo build --release -p ime-tip-windows -p cnime-tipctl -p cnime-lexicon -p ime-host-windows --offline
        if ($LASTEXITCODE -ne 0) {
            throw 'M0.5 install-set base release build failed.'
        }
    }
    finally {
        $env:RUSTFLAGS = $previousFlags
        $env:CARGO_ENCODED_RUSTFLAGS = $previousEncodedFlags
        Pop-Location
    }
}
foreach ($required in @(
    $tipSource,
    $tipctlSource,
    $hostSource,
    $lexiconTool,
    $LexiconPath,
    $LexiconManifestPath,
    $SkinPath,
    $EnglishTokensPath,
    $EnglishAssociationsPath,
    $AsciiAdjacencyPath,
    $WorldNamesPath
)) {
    if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
        throw "Missing M0.5 install-set input: $required"
    }
}

& $tipctlSource self-check --dll $tipSource | Out-Null
if ($LASTEXITCODE -ne 0) {
    throw 'Install-set source TIP self-check failed.'
}
& $lexiconTool inspect --model $LexiconPath | Out-Null
if ($LASTEXITCODE -ne 0) {
    throw 'Install-set source lexicon validation failed.'
}
$lexiconManifest = Get-Content -LiteralPath $LexiconManifestPath -Raw | ConvertFrom-Json
if (-not (Test-CnimeLexiconSourceManifest $lexiconManifest $LexiconPath)) {
    throw 'Install-set lexicon manifest does not match the source lexicon.'
}

$runtime = & (Join-Path $PSScriptRoot 'fetch-m0-5-runtime.ps1') | ConvertFrom-Json

$sourceInputs = [System.Collections.Generic.List[object]]::new()
foreach ($item in @(
    @{ relative = 'ime_tip_windows.dll'; source = $tipSource },
    @{ relative = 'cnime-tipctl.exe'; source = $tipctlSource },
    @{ relative = 'candidate-skin.json'; source = [IO.Path]::GetFullPath($SkinPath) },
    @{ relative = 'system.lexicon'; source = [IO.Path]::GetFullPath($LexiconPath) },
    @{ relative = 'lexicon-source-manifest.json'; source = [IO.Path]::GetFullPath($LexiconManifestPath) },
    @{ relative = 'model-runtime/ime-host-windows.exe'; source = $hostSource },
    @{ relative = 'model-runtime/onnxruntime.dll'; source = [string]$runtime.runtime_dll },
    @{ relative = 'model-runtime/licenses/onnxruntime/LICENSE'; source = [string]$runtime.license },
    @{ relative = 'model-runtime/licenses/onnxruntime/ThirdPartyNotices.txt'; source = [string]$runtime.notices },
    @{ relative = 'model-runtime/cnime-english-tokens.tsv'; source = [IO.Path]::GetFullPath($EnglishTokensPath) },
    @{ relative = 'model-runtime/cnime-english-token-associations.tsv'; source = [IO.Path]::GetFullPath($EnglishAssociationsPath) },
    @{ relative = 'model-runtime/cnime-ascii-adjacency.tsv'; source = [IO.Path]::GetFullPath($AsciiAdjacencyPath) },
    @{ relative = 'model-runtime/cnime-world-names.bin'; source = [IO.Path]::GetFullPath($WorldNamesPath) }
)) {
    $sourceInputs.Add($item)
}
if (-not [string]::IsNullOrWhiteSpace($ClassicsPath) -and (Test-Path -LiteralPath $ClassicsPath -PathType Leaf)) {
    $sourceInputs.Add(@{ relative = 'model-runtime/cnime-classics.bin'; source = [IO.Path]::GetFullPath($ClassicsPath) })
}
if (-not [string]::IsNullOrWhiteSpace($SpokenCollocationsPath) -and (Test-Path -LiteralPath $SpokenCollocationsPath -PathType Leaf)) {
    $sourceInputs.Add(@{ relative = 'model-runtime/cnime-spoken-collocations.bin'; source = [IO.Path]::GetFullPath($SpokenCollocationsPath) })
}
$sourceFiles = [System.Collections.Generic.List[object]]::new()
foreach ($item in $sourceInputs) {
    $sourceFiles.Add([pscustomobject][ordered]@{
        path = [string]$item.relative
        source = [string]$item.source
        bytes = (Get-Item -LiteralPath ([string]$item.source)).Length
        sha256 = Get-Sha256 ([string]$item.source)
    })
}
$sourceFiles = @($sourceFiles | Sort-Object path)
$hostHash = @($sourceFiles | Where-Object path -eq 'model-runtime/ime-host-windows.exe')[0].sha256
$ortHash = @($sourceFiles | Where-Object path -eq 'model-runtime/onnxruntime.dll')[0].sha256
$modelPayloadId = Get-CnimeM05TextSha256 (@('cnime-phase5-model-v1', $hostHash, $ortHash) -join "`n")
$payloadId = Get-CnimeM05InstallSetPayloadId `
    -ModelPayloadId $modelPayloadId `
    -Files $sourceFiles
$outputRootFull = [IO.Path]::GetFullPath($OutputRoot)
$payloadDirectory = Join-Path $outputRootFull $payloadId
$manifestPath = Join-Path $payloadDirectory 'install-set-manifest.json'

function Test-ExistingSet {
    if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
        return $false
    }
    $existing = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
    if ([string]$existing.schema -ne 'cnime-m0-5-install-set-v1' -or
        [string]$existing.payload_id -ne $payloadId -or
        [string]$existing.model_payload_id -ne $modelPayloadId) {
        throw "Immutable install-set manifest is inconsistent: $payloadDirectory"
    }
    $manifestFiles = @($existing.files)
    if ($manifestFiles.Count -ne $sourceFiles.Count) {
        throw "Immutable install set has the wrong manifest file count: $payloadDirectory"
    }
    $expectedPaths = @($sourceFiles.path)
    $actualDiskPaths = @(
        Get-ChildItem -LiteralPath $payloadDirectory -Recurse -File |
            ForEach-Object {
                [IO.Path]::GetRelativePath($payloadDirectory, $_.FullName).Replace('\', '/')
            }
    )
    $requiredDiskPaths = @($expectedPaths) + 'install-set-manifest.json'
    if ($actualDiskPaths.Count -ne $requiredDiskPaths.Count -or
        @($actualDiskPaths | Sort-Object -Unique).Count -ne $actualDiskPaths.Count -or
        @($actualDiskPaths | Where-Object { $_ -notin $requiredDiskPaths }).Count -ne 0 -or
        @($requiredDiskPaths | Where-Object { $_ -notin $actualDiskPaths }).Count -ne 0) {
        throw "Immutable install set contains an unexpected or missing file: $payloadDirectory"
    }
    foreach ($expected in $sourceFiles) {
        $entries = @($manifestFiles | Where-Object path -eq $expected.path)
        if ($entries.Count -ne 1 -or
            [int64]$entries[0].bytes -ne [int64]$expected.bytes -or
            [string]$entries[0].sha256 -ne [string]$expected.sha256) {
            throw "Immutable install-set manifest entry is inconsistent: $($expected.path)"
        }
        $installed = Join-Path $payloadDirectory $expected.path.Replace('/', '\')
        if ((Get-Item -LiteralPath $installed).Length -ne [int64]$expected.bytes -or
            (Get-Sha256 $installed) -ne [string]$expected.sha256) {
            throw "Immutable install-set file is inconsistent: $($expected.path)"
        }
    }
    return $true
}

if (Test-Path -LiteralPath $payloadDirectory -PathType Container) {
    if (-not (Test-ExistingSet)) {
        throw "Immutable install set is incomplete: $payloadDirectory"
    }
    Get-CnimeM05ValidatedInstallSet -Path $payloadDirectory | Out-Null
    [ordered]@{
        schema_version = 1
        payload_id = $payloadId
        package_directory = $payloadDirectory
        manifest = $manifestPath
        model_payload_id = $modelPayloadId
        reused = $true
        passed = $true
    } | ConvertTo-Json -Depth 4
    return
}

New-Item -ItemType Directory -Path $outputRootFull -Force | Out-Null
$staging = Join-Path $outputRootFull ('.staging-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $staging | Out-Null
try {
    foreach ($file in $sourceFiles) {
        $destination = Join-Path $staging $file.path.Replace('/', '\')
        New-Item -ItemType Directory -Path (Split-Path -Parent $destination) -Force | Out-Null
        Copy-Item -LiteralPath $file.source -Destination $destination
        if ((Get-Item -LiteralPath $destination).Length -ne [int64]$file.bytes -or
            (Get-Sha256 $destination) -ne [string]$file.sha256) {
            throw "Staged install-set file failed verification: $($file.path)"
        }
    }
    & (Join-Path $staging 'cnime-tipctl.exe') self-check `
        --dll (Join-Path $staging 'ime_tip_windows.dll') | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw 'Staged install-set TIP self-check failed.'
    }
    & $lexiconTool inspect --model (Join-Path $staging 'system.lexicon') | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw 'Staged install-set lexicon validation failed.'
    }
    [ordered]@{
        schema = 'cnime-m0-5-install-set-v1'
        payload_id = $payloadId
        product = '当码农想要个输入法 engineering'
        distribution_status = 'engineering-only'
        windows_arch = 'x86_64'
        lexicon_format_version = [int]$lexiconManifest.format_version
        model_payload_id = $modelPayloadId
        files = @($sourceFiles | ForEach-Object {
            [ordered]@{
                path = $_.path
                bytes = $_.bytes
                sha256 = $_.sha256
            }
        })
        created_utc = [DateTime]::UtcNow.ToString('o')
    } | ConvertTo-Json -Depth 8 |
        Set-Content -LiteralPath (Join-Path $staging 'install-set-manifest.json') -Encoding utf8
    Get-CnimeM05ValidatedInstallSet -Path $staging | Out-Null
    Move-Item -LiteralPath $staging -Destination $payloadDirectory
    $staging = $null
}
finally {
    if ($null -ne $staging -and (Test-Path -LiteralPath $staging -PathType Container)) {
        $resolved = [IO.Path]::GetFullPath($staging)
        $prefix = $outputRootFull.TrimEnd('\') + '\'
        if (-not $resolved.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) {
            throw "Refusing to clean install-set staging outside output root: $resolved"
        }
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}

[ordered]@{
    schema_version = 1
    payload_id = $payloadId
    package_directory = $payloadDirectory
    manifest = (Join-Path $payloadDirectory 'install-set-manifest.json')
    model_payload_id = $modelPayloadId
    reused = $false
    passed = $true
} | ConvertTo-Json -Depth 4
