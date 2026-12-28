[CmdletBinding()]
param(
    # A validated install set directory containing the compiled lexicon, neural
    # model, lattice LM, and runtime tables to package into a binary-free release data bundle.
    [Parameter(Mandatory = $true)]
    [string]$SourceInstallSetPath,
    # Release tag name (e.g. data-2026.11.30). Used for the archive filename and default Release URL.
    [Parameter(Mandatory = $true)]
    [string]$BundleTag,
    # GitHub repository (owner/repo) whose Releases host the data bundle.
    [string]$DataRepository = 'haloka/manongime-data',
    # Optional extra mirror URLs (e.g. https://dl.ime.socie.link/data/manongime-data-<tag>.7z).
    [string[]]$MirrorUrls = @(),
    [string]$EnglishTokensPath = (Join-Path $PSScriptRoot '..\assets\lexicon\cnime-english-tokens.tsv'),
    [string]$EnglishAssociationsPath = (Join-Path $PSScriptRoot '..\assets\lexicon\cnime-english-token-associations.tsv'),
    [string]$AsciiAdjacencyPath = (Join-Path $PSScriptRoot '..\assets\lexicon\cnime-ascii-adjacency.tsv'),
    [string]$WorldNamesPath = (Join-Path $PSScriptRoot '..\assets\lexicon\cnime-world-names.bin'),
    [string]$ClassicsPath = (Join-Path $PSScriptRoot '..\assets\lexicon\cnime-classics.bin'),
    [string]$SpokenCollocationsPath = (Join-Path $PSScriptRoot '..\assets\lexicon\cnime-spoken-collocations.bin'),
    [string]$OutputDirectory = (Join-Path $PSScriptRoot '..\artifacts\release-data-bundles'),
    [string]$LockPath = (Join-Path $PSScriptRoot '..\config\build-assets.lock.json'),
    [string]$SevenZipPath = (Join-Path $env:ProgramFiles '7-Zip\7z.exe'),
    [switch]$DoNotUpdateLock
)

# Packages all non-executable data assets (lexicons, primary-neural model, lattice LM, and
# the five runtime lexicon/table files) into a single .7z archive for GitHub Releases, and writes
# config/build-assets.lock.json with exact byte counts and SHA-256 hashes.
$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion.Major -lt 7) { throw 'Run using PowerShell 7.' }
if ($BundleTag -notmatch '^[A-Za-z0-9._-]+$') { throw "Invalid BundleTag: $BundleTag" }
if (-not (Test-Path -LiteralPath $SevenZipPath -PathType Leaf)) { throw "Missing 7-Zip: $SevenZipPath" }

$SourceInstallSetPath = [IO.Path]::GetFullPath($SourceInstallSetPath)
$sourceManifestPath = Join-Path $SourceInstallSetPath 'install-set-manifest.json'
if (-not (Test-Path -LiteralPath $sourceManifestPath -PathType Leaf)) {
    throw "Missing install-set-manifest.json in: $SourceInstallSetPath"
}
$sourceManifest = Get-Content -LiteralPath $sourceManifestPath -Raw | ConvertFrom-Json

# Excluded paths: executables, DLLs, skins (live in source repo), and ONNX Runtime files (fetched
# from NuGet via fetch-m0-5-runtime.ps1).
$excludedExact = @(
    'candidate-skin.json',
    'install-set-manifest.json',
    'licenses/cldr/LICENSE.txt',
    'licenses/pinyin-data/LICENSE.txt',
    'model-runtime/licenses/onnxruntime/LICENSE',
    'model-runtime/licenses/onnxruntime/ThirdPartyNotices.txt'
)

$dataEntries = [ordered]@{}
foreach ($entry in @($sourceManifest.files)) {
    $relative = ([string]$entry.path).Replace('\', '/')
    if ($relative -in $excludedExact) { continue }
    if ($relative -match '\.(exe|dll|pdb)$') { continue }
    $full = Join-Path $SourceInstallSetPath $relative.Replace('/', '\')
    if (-not (Test-Path -LiteralPath $full -PathType Leaf)) {
        throw "Missing data file referenced by install-set-manifest.json: $full"
    }
    $dataEntries[$relative] = $full
}

# Always include the five runtime lexicon/table files (overriding if already present).
$runtimeTables = [ordered]@{
    'model-runtime/cnime-english-tokens.tsv' = $EnglishTokensPath
    'model-runtime/cnime-english-token-associations.tsv' = $EnglishAssociationsPath
    'model-runtime/cnime-ascii-adjacency.tsv' = $AsciiAdjacencyPath
    'model-runtime/cnime-world-names.bin' = $WorldNamesPath
    'model-runtime/cnime-classics.bin' = $ClassicsPath
}
foreach ($relative in $runtimeTables.Keys) {
    $full = [IO.Path]::GetFullPath($runtimeTables[$relative])
    if (-not (Test-Path -LiteralPath $full -PathType Leaf)) {
        throw "Missing runtime table input ($relative): $full"
    }
    $dataEntries[$relative] = $full
}
if (-not [string]::IsNullOrWhiteSpace($SpokenCollocationsPath)) {
    $spokenFull = [IO.Path]::GetFullPath($SpokenCollocationsPath)
    if (Test-Path -LiteralPath $spokenFull -PathType Leaf) {
        $dataEntries['model-runtime/cnime-spoken-collocations.bin'] = $spokenFull
    }
}

$requiredDataFiles = @(
    'system.lexicon',
    'lexicon-source-manifest.json',
    'model-runtime/primary-neural.onnx',
    'model-runtime/primary-neural-vocab.json',
    'model-runtime/lattice-lm.bin',
    'model-runtime/cnime-english-tokens.tsv',
    'model-runtime/cnime-english-token-associations.tsv',
    'model-runtime/cnime-ascii-adjacency.tsv',
    'model-runtime/cnime-world-names.bin',
    'model-runtime/cnime-classics.bin'
)
foreach ($req in $requiredDataFiles) {
    if (-not $dataEntries.Contains($req)) {
        throw "Source install set is missing required data file: $req"
    }
}

$outputRoot = [IO.Path]::GetFullPath($OutputDirectory)
New-Item -ItemType Directory -Path $outputRoot -Force | Out-Null
$archiveSuffix = $BundleTag -replace '^(?i)data-', ''
if ([string]::IsNullOrWhiteSpace($archiveSuffix)) {
    throw "Invalid BundleTag (empty archive suffix after stripping 'data-'): $BundleTag"
}
$archiveName = "manongime-data-$archiveSuffix.7z"
$archivePath = Join-Path $outputRoot $archiveName
if (Test-Path -LiteralPath $archivePath) {
    throw "Archive already exists (choose a new BundleTag or remove it first): $archivePath"
}

$staging = Join-Path $outputRoot ('.staging-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $staging -Force | Out-Null
try {
    $fileRecords = [System.Collections.Generic.List[object]]::new()
    foreach ($relative in @($dataEntries.Keys | Sort-Object)) {
        $src = $dataEntries[$relative]
        $dst = Join-Path $staging $relative.Replace('/', '\')
        New-Item -ItemType Directory -Path (Split-Path -Parent $dst) -Force | Out-Null
        Copy-Item -LiteralPath $src -Destination $dst -Force
        $bytes = (Get-Item -LiteralPath $dst).Length
        $sha256 = (Get-FileHash -LiteralPath $dst -Algorithm SHA256).Hash.ToUpperInvariant()
        $fileRecords.Add([ordered]@{
            path = $relative
            bytes = [int64]$bytes
            sha256 = $sha256
        })
    }

    Push-Location $staging
    try {
        & $SevenZipPath a -t7z -m0=lzma2 -mx=7 -mmt=on $archivePath * | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "7-Zip failed with exit code $LASTEXITCODE." }
    }
    finally {
        Pop-Location
    }

    $archiveBytes = (Get-Item -LiteralPath $archivePath).Length
    $archiveSha256 = (Get-FileHash -LiteralPath $archivePath -Algorithm SHA256).Hash.ToUpperInvariant()
    $primaryUrl = "https://github.com/$DataRepository/releases/download/$BundleTag/$archiveName"
    $urls = @($primaryUrl) + @($MirrorUrls | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })

    $lock = [ordered]@{
        schema = 'manongime-build-assets-lock-v1'
        bundle_id = $BundleTag
        license = 'GPL-3.0-only'
        created_utc = [DateTime]::UtcNow.ToString('o')
        archive_name = $archiveName
        archive_bytes = [int64]$archiveBytes
        archive_sha256 = $archiveSha256
        urls = $urls
        files = @($fileRecords)
    }
    if (-not $DoNotUpdateLock) {
        $lockFull = [IO.Path]::GetFullPath($LockPath)
        New-Item -ItemType Directory -Path (Split-Path -Parent $lockFull) -Force | Out-Null
        $lockJson = (($lock | ConvertTo-Json -Depth 6) -replace "`r`n", "`n").TrimEnd("`n") + "`n"
        [IO.File]::WriteAllText($lockFull, $lockJson, [Text.UTF8Encoding]::new($false))
    }

    [ordered]@{
        passed = $true
        bundle_id = $BundleTag
        archive = $archivePath
        archive_bytes = [int64]$archiveBytes
        archive_sha256 = $archiveSha256
        file_count = $fileRecords.Count
        lock_updated = (-not $DoNotUpdateLock)
        lock_path = [IO.Path]::GetFullPath($LockPath)
        upload_url = $primaryUrl
    } | ConvertTo-Json -Depth 4
}
finally {
    if (Test-Path -LiteralPath $staging) {
        Remove-Item -LiteralPath $staging -Recurse -Force
    }
}
