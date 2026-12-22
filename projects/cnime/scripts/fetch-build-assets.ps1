[CmdletBinding()]
param(
    [string]$LockPath = (Join-Path $PSScriptRoot '../config/build-assets.lock.json'),
    [string]$CacheRoot = (Join-Path $PSScriptRoot '../data-local/cache/build-assets'),
    [string]$RuntimeOutputRoot = (Join-Path $PSScriptRoot '../artifacts/m0-5/runtime'),
    # Optional local .7z archive path (verified against archive_sha256 in the lock file).
    [string]$LocalBundlePath,
    [string]$SevenZipPath = $(if ($IsWindows -and $env:ProgramFiles) { Join-Path $env:ProgramFiles '7-Zip\7z.exe' } else { [string](Get-Command 7zz, 7z -ErrorAction SilentlyContinue | Select-Object -First 1 -ExpandProperty Source) }),
    [switch]$SkipOnnxRuntime,
    [string]$FontOutputRoot = (Join-Path $PSScriptRoot '../data-local/cache/build-assets/windows-font'),
    [switch]$SkipWindowsFont
)

# Downloads and SHA-256-verifies the locked release data bundle (and ONNX Runtime from NuGet)
# for reproducible local and CI builds without storing large data files in Git.
$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion.Major -lt 7) { throw 'Run using PowerShell 7.' }
if ([string]::IsNullOrWhiteSpace($SevenZipPath) -or -not (Test-Path -LiteralPath $SevenZipPath -PathType Leaf)) {
    throw "Missing 7-Zip (install 7-Zip / 7zz or pass -SevenZipPath): $SevenZipPath"
}

$lockFull = [IO.Path]::GetFullPath($LockPath)
if (-not (Test-Path -LiteralPath $lockFull -PathType Leaf)) {
    throw "Missing build-assets lock file: $lockFull"
}
$lock = Get-Content -LiteralPath $lockFull -Raw | ConvertFrom-Json
if ([string]$lock.schema -ne 'manongime-build-assets-lock-v1') {
    throw "Unsupported build-assets lock schema: $($lock.schema)"
}
if ([string]::IsNullOrWhiteSpace([string]$lock.archive_sha256) -or
    [string]$lock.archive_sha256 -notmatch '^[0-9A-Fa-f]{64}$') {
    throw "build-assets.lock.json is not populated yet (archive_sha256 is empty). Run pack-release-data-bundle.ps1 first."
}
$expectedArchiveSha = ([string]$lock.archive_sha256).ToUpperInvariant()
$expectedArchiveBytes = [int64]$lock.archive_bytes
$expectedFiles = @($lock.files)
if ($expectedFiles.Count -eq 0) {
    throw 'build-assets.lock.json lists zero data files.'
}

function Assert-FileIdentity([string]$Path, [int64]$Bytes, [string]$Sha256, [string]$Label) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "Missing ${Label}: $Path"
    }
    $actualBytes = (Get-Item -LiteralPath $Path).Length
    if ($actualBytes -ne $Bytes) {
        throw "$Label size mismatch: expected=$Bytes actual=$actualBytes ($Path)"
    }
    $actualSha = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToUpperInvariant()
    if ($actualSha -ne $Sha256.ToUpperInvariant()) {
        throw "$Label SHA-256 mismatch: expected=$Sha256 actual=$actualSha ($Path)"
    }
}

$cacheFull = [IO.Path]::GetFullPath($CacheRoot)
$bundleDir = Join-Path $cacheFull ($expectedArchiveSha.Substring(0, 16) + '-' + [string]$lock.bundle_id)
$extractedDir = Join-Path $bundleDir 'files'
$archiveCachePath = Join-Path $bundleDir ([string]$lock.archive_name)

function Test-ExtractedBundle {
    if (-not (Test-Path -LiteralPath $extractedDir -PathType Container)) { return $false }
    $actualFiles = @(
        Get-ChildItem -LiteralPath $extractedDir -Recurse -File |
            ForEach-Object { [IO.Path]::GetRelativePath($extractedDir, $_.FullName).Replace('\', '/') }
    )
    if ($actualFiles.Count -ne $expectedFiles.Count) { return $false }
    foreach ($entry in $expectedFiles) {
        $rel = ([string]$entry.path).Replace('\', '/')
        if ($rel.StartsWith('../') -or [IO.Path]::IsPathRooted($rel)) {
            throw "Unsafe path in build-assets lock: $rel"
        }
        $full = Join-Path $extractedDir $rel.Replace('/', [IO.Path]::DirectorySeparatorChar)
        if (-not (Test-Path -LiteralPath $full -PathType Leaf)) { return $false }
        Assert-FileIdentity -Path $full -Bytes ([int64]$entry.bytes) -Sha256 ([string]$entry.sha256) -Label $rel
    }
    return $true
}

if (-not (Test-ExtractedBundle)) {
    New-Item -ItemType Directory -Path $cacheFull -Force | Out-Null
    $staging = Join-Path $cacheFull ('.staging-' + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $staging -Force | Out-Null
    try {
        $stagedArchive = Join-Path $staging ([string]$lock.archive_name)
        if (-not [string]::IsNullOrWhiteSpace($LocalBundlePath)) {
            $localFull = [IO.Path]::GetFullPath($LocalBundlePath)
            Assert-FileIdentity -Path $localFull -Bytes $expectedArchiveBytes -Sha256 $expectedArchiveSha -Label 'local data bundle'
            Copy-Item -LiteralPath $localFull -Destination $stagedArchive -Force
        }
        elseif ((Test-Path -LiteralPath $archiveCachePath -PathType Leaf) -and
            (Get-Item -LiteralPath $archiveCachePath).Length -eq $expectedArchiveBytes -and
            (Get-FileHash -LiteralPath $archiveCachePath -Algorithm SHA256).Hash.ToUpperInvariant() -eq $expectedArchiveSha) {
            Copy-Item -LiteralPath $archiveCachePath -Destination $stagedArchive -Force
        }
        else {
            $urls = @($lock.urls | Where-Object { -not [string]::IsNullOrWhiteSpace([string]$_) })
            if ($urls.Count -eq 0) { throw 'No download URLs configured in build-assets.lock.json.' }
            $downloaded = $false
            $lastError = $null
            foreach ($url in $urls) {
                try {
                    Write-Verbose "Downloading data bundle from $url"
                    Invoke-WebRequest -Uri ([string]$url) -OutFile $stagedArchive -UseBasicParsing
                    Assert-FileIdentity -Path $stagedArchive -Bytes $expectedArchiveBytes -Sha256 $expectedArchiveSha -Label "downloaded bundle ($url)"
                    $downloaded = $true
                    break
                }
                catch {
                    $lastError = $_.Exception.Message
                    if (Test-Path -LiteralPath $stagedArchive) { Remove-Item -LiteralPath $stagedArchive -Force }
                }
            }
            if (-not $downloaded) {
                throw "Failed to download verified data bundle from any URL in build-assets.lock.json. Last error: $lastError"
            }
        }

        $stagedFiles = Join-Path $staging 'files'
        New-Item -ItemType Directory -Path $stagedFiles -Force | Out-Null
        & $SevenZipPath x -y "-o$stagedFiles" $stagedArchive | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "7-Zip extraction failed with exit code $LASTEXITCODE." }

        $actualExtracted = @(
            Get-ChildItem -LiteralPath $stagedFiles -Recurse -File |
                ForEach-Object { [IO.Path]::GetRelativePath($stagedFiles, $_.FullName).Replace('\', '/') }
        )
        if ($actualExtracted.Count -ne $expectedFiles.Count) {
            throw "Extracted bundle file count mismatch: expected=$($expectedFiles.Count) actual=$($actualExtracted.Count)"
        }
        foreach ($entry in $expectedFiles) {
            $rel = ([string]$entry.path).Replace('\', '/')
            if ($rel.StartsWith('../') -or [IO.Path]::IsPathRooted($rel)) {
                throw "Unsafe path in build-assets lock: $rel"
            }
            $full = Join-Path $stagedFiles $rel.Replace('/', [IO.Path]::DirectorySeparatorChar)
            Assert-FileIdentity -Path $full -Bytes ([int64]$entry.bytes) -Sha256 ([string]$entry.sha256) -Label $rel
        }

        if (Test-Path -LiteralPath $bundleDir) {
            Remove-Item -LiteralPath $bundleDir -Recurse -Force
        }
        Move-Item -LiteralPath $staging -Destination $bundleDir
        $staging = $null
    }
    finally {
        if ($null -ne $staging -and (Test-Path -LiteralPath $staging)) {
            Remove-Item -LiteralPath $staging -Recurse -Force
        }
    }
}

$runtime = $null
if (-not $SkipOnnxRuntime) {
    $runtime = & (Join-Path $PSScriptRoot 'fetch-m0-5-runtime.ps1') -OutputRoot $RuntimeOutputRoot | ConvertFrom-Json
}

$windowsFont = $null
if (-not $SkipWindowsFont) {
    $windowsFont = & (Join-Path $PSScriptRoot 'fetch-windows-font.ps1') -OutputRoot $FontOutputRoot | ConvertFrom-Json
}

[ordered]@{
    passed = $true
    bundle_id = [string]$lock.bundle_id
    archive_sha256 = $expectedArchiveSha
    data_directory = $extractedDir
    file_count = $expectedFiles.Count
    onnx_runtime = $runtime
    windows_font = $windowsFont
} | ConvertTo-Json -Depth 6
