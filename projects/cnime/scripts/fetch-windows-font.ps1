[CmdletBinding()]
param(
    [string]$LockPath = (Join-Path $PSScriptRoot '..\config\windows-font.lock.json'),
    [string]$OutputRoot = (Join-Path $PSScriptRoot '..\data-local\cache\build-assets\windows-font'),
    [switch]$VerifyFontBinaries
)

# Downloads and SHA-256-verifies the locked SIL OFL 1.1 license files (and optionally the font
# binaries themselves) for downloadable Windows installer fonts without storing binaries in Git.
$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion.Major -lt 7) { throw 'Run using PowerShell 7.' }

$lockFull = [IO.Path]::GetFullPath($LockPath)
if (-not (Test-Path -LiteralPath $lockFull -PathType Leaf)) {
    throw "Missing Windows font lock file: $lockFull"
}
$lock = Get-Content -LiteralPath $lockFull -Raw | ConvertFrom-Json
if ([string]$lock.schema -ne 'manongime-windows-font-lock-v2') {
    throw "Unsupported Windows font lock schema: $($lock.schema)"
}
$fonts = @($lock.fonts)
if ($fonts.Count -lt 2) {
    throw "Windows font lock must declare at least two downloadable fonts: $lockFull"
}

foreach ($entry in $fonts) {
    if ([string]::IsNullOrWhiteSpace([string]$entry.id) -or
        [string]::IsNullOrWhiteSpace([string]$entry.component) -or
        [string]::IsNullOrWhiteSpace([string]$entry.version) -or
        [string]::IsNullOrWhiteSpace([string]$entry.family_name) -or
        [string]::IsNullOrWhiteSpace([string]$entry.registry_value_name) -or
        ([string]$entry.format -notin @('ttf', 'otf'))) {
        throw "Windows font lock metadata is incomplete: $lockFull"
    }
    foreach ($spec in @($entry.font_file, $entry.license_file)) {
        if ($null -eq $spec -or
            [string]::IsNullOrWhiteSpace([string]$spec.name) -or
            @($spec.urls).Count -eq 0 -or
            [int64]$spec.bytes -le 0 -or
            [string]$spec.sha256 -notmatch '^[0-9A-Fa-f]{64}$') {
            throw "Invalid file specification in Windows font lock ($($entry.id)): $lockFull"
        }
    }
}

$lockSha = (Get-FileHash -LiteralPath $lockFull -Algorithm SHA256).Hash.ToLowerInvariant().Substring(0, 16)
$outputFull = [IO.Path]::GetFullPath($OutputRoot)
$versionRoot = Join-Path $outputFull ("fonts-v2-$lockSha")
$manifestPath = Join-Path $versionRoot 'font-manifest.json'

function Assert-VerifiedFile([string]$Path, [int64]$ExpectedBytes, [string]$ExpectedSha256, [string]$Label) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "Missing ${Label}: $Path"
    }
    $actualBytes = (Get-Item -LiteralPath $Path).Length
    if ($actualBytes -ne $ExpectedBytes) {
        throw "$Label size mismatch: expected=$ExpectedBytes actual=$actualBytes ($Path)"
    }
    $actualSha = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToUpperInvariant()
    if ($actualSha -ne $ExpectedSha256) {
        throw "$Label SHA-256 mismatch: expected=$ExpectedSha256 actual=$actualSha ($Path)"
    }
}

function Assert-FontHeader([string]$Path, [string]$Format) {
    $stream = [IO.File]::OpenRead($Path)
    try {
        $header = [byte[]]::new(4)
        $read = $stream.Read($header, 0, 4)
        if ($read -ne 4) {
            throw "Truncated font header: $Path"
        }
        $isTrueType = ($header[0] -eq 0x00 -and $header[1] -eq 0x01 -and $header[2] -eq 0x00 -and $header[3] -eq 0x00) -or
                      ($header[0] -eq 0x74 -and $header[1] -eq 0x72 -and $header[2] -eq 0x75 -and $header[3] -eq 0x65)
        $isOpenTypeCff = ($header[0] -eq 0x4F -and $header[1] -eq 0x54 -and $header[2] -eq 0x54 -and $header[3] -eq 0x4F)
        if ($Format -eq 'otf') {
            if (-not $isOpenTypeCff) {
                throw "Invalid OpenType CFF ('OTTO') header in font file: $Path"
            }
        }
        elseif (-not $isTrueType) {
            throw "Invalid TrueType header in font file: $Path"
        }
    }
    finally {
        $stream.Dispose()
    }
}

function Invoke-DownloadWithFallback([string[]]$Urls, [string]$OutFile, [int64]$ExpectedBytes, [string]$ExpectedSha256, [string]$Label) {
    $errors = [System.Collections.Generic.List[string]]::new()
    foreach ($url in $Urls) {
        if ([string]::IsNullOrWhiteSpace($url)) { continue }
        try {
            if (Test-Path -LiteralPath $OutFile) {
                Remove-Item -LiteralPath $OutFile -Force
            }
            Invoke-WebRequest -Uri $url -OutFile $OutFile -UseBasicParsing -TimeoutSec 60
            Assert-VerifiedFile -Path $OutFile -ExpectedBytes $ExpectedBytes -ExpectedSha256 $ExpectedSha256 -Label $Label
            return
        }
        catch {
            $errors.Add("$url => $($_.Exception.Message)")
            if (Test-Path -LiteralPath $OutFile) {
                Remove-Item -LiteralPath $OutFile -Force -ErrorAction SilentlyContinue
            }
        }
    }
    throw "All download URLs failed for ${Label}: $($errors -join '; ')"
}

function Test-CompleteFontCache {
    if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
        return $false
    }
    try {
        foreach ($entry in $fonts) {
            $licSpec = $entry.license_file
            $licPath = Join-Path $versionRoot ([string]$licSpec.name)
            Assert-VerifiedFile -Path $licPath -ExpectedBytes ([int64]$licSpec.bytes) -ExpectedSha256 ([string]$licSpec.sha256).ToUpperInvariant() -Label "Windows font license ($($entry.id))"
            if ($VerifyFontBinaries) {
                $fontSpec = $entry.font_file
                $fontPath = Join-Path $versionRoot ([string]$fontSpec.name)
                Assert-VerifiedFile -Path $fontPath -ExpectedBytes ([int64]$fontSpec.bytes) -ExpectedSha256 ([string]$fontSpec.sha256).ToUpperInvariant() -Label "Windows font ($($entry.id))"
                Assert-FontHeader -Path $fontPath -Format ([string]$entry.format)
            }
        }
        return $true
    }
    catch {
        return $false
    }
}

if (-not (Test-CompleteFontCache)) {
    New-Item -ItemType Directory -Path $outputFull -Force | Out-Null
    $staging = Join-Path $outputFull ('.staging-' + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $staging -Force | Out-Null
    try {
        $manifestFonts = [System.Collections.Generic.List[object]]::new()
        foreach ($entry in $fonts) {
            $licSpec = $entry.license_file
            $licSha = ([string]$licSpec.sha256).ToUpperInvariant()
            $stagingLicense = Join-Path $staging ([string]$licSpec.name)
            Invoke-DownloadWithFallback -Urls @($licSpec.urls) -OutFile $stagingLicense -ExpectedBytes ([int64]$licSpec.bytes) -ExpectedSha256 $licSha -Label "downloaded Windows font license ($($entry.id))"

            $fontSpec = $entry.font_file
            $fontSha = ([string]$fontSpec.sha256).ToUpperInvariant()
            if ($VerifyFontBinaries) {
                $stagingFont = Join-Path $staging ([string]$fontSpec.name)
                Invoke-DownloadWithFallback -Urls @($fontSpec.urls) -OutFile $stagingFont -ExpectedBytes ([int64]$fontSpec.bytes) -ExpectedSha256 $fontSha -Label "downloaded Windows font ($($entry.id))"
                Assert-FontHeader -Path $stagingFont -Format ([string]$entry.format)
            }

            $manifestFonts.Add([ordered]@{
                id = [string]$entry.id
                component = [string]$entry.component
                version = [string]$entry.version
                license = [string]$entry.license
                family_name = [string]$entry.family_name
                registry_value_name = [string]$entry.registry_value_name
                font_file = [string]$fontSpec.name
                font_bytes = [int64]$fontSpec.bytes
                font_sha256 = $fontSha
                license_file = [string]$licSpec.name
                license_bytes = [int64]$licSpec.bytes
                license_sha256 = $licSha
            })
        }

        [ordered]@{
            schema_version = 2
            default_font_id = [string]$lock.default_font_id
            fonts = $manifestFonts
            fetched_utc = [DateTime]::UtcNow.ToString('o')
        } | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath (Join-Path $staging 'font-manifest.json') -Encoding utf8

        if (Test-Path -LiteralPath $versionRoot) {
            Remove-Item -LiteralPath $versionRoot -Recurse -Force
        }
        Move-Item -LiteralPath $staging -Destination $versionRoot
        $staging = $null
    }
    finally {
        if ($null -ne $staging -and (Test-Path -LiteralPath $staging)) {
            $resolvedStaging = [IO.Path]::GetFullPath($staging)
            $resolvedParent = $outputFull.TrimEnd('\') + '\'
            if (-not $resolvedStaging.StartsWith($resolvedParent, [StringComparison]::OrdinalIgnoreCase)) {
                throw "Refusing to clean staging outside font output: $resolvedStaging"
            }
            Remove-Item -LiteralPath $resolvedStaging -Recurse -Force
        }
    }
}

$outputFonts = [System.Collections.Generic.List[object]]::new()
foreach ($entry in $fonts) {
    $licSpec = $entry.license_file
    $licPath = Join-Path $versionRoot ([string]$licSpec.name)
    $licSha = ([string]$licSpec.sha256).ToUpperInvariant()
    Assert-VerifiedFile -Path $licPath -ExpectedBytes ([int64]$licSpec.bytes) -ExpectedSha256 $licSha -Label "Windows font license ($($entry.id))"
    $fontSpec = $entry.font_file
    $fontSha = ([string]$fontSpec.sha256).ToUpperInvariant()
    if ($VerifyFontBinaries) {
        $fontPath = Join-Path $versionRoot ([string]$fontSpec.name)
        Assert-VerifiedFile -Path $fontPath -ExpectedBytes ([int64]$fontSpec.bytes) -ExpectedSha256 $fontSha -Label "Windows font ($($entry.id))"
        Assert-FontHeader -Path $fontPath -Format ([string]$entry.format)
    }
    $outputFonts.Add([ordered]@{
        id = [string]$entry.id
        component = [string]$entry.component
        version = [string]$entry.version
        family_name = [string]$entry.family_name
        registry_value_name = [string]$entry.registry_value_name
        font_file = [string]$fontSpec.name
        font_bytes = [int64]$fontSpec.bytes
        font_sha256 = $fontSha
        license_file = $licPath
        license_bytes = [int64]$licSpec.bytes
        license_sha256 = $licSha
    })
}

[ordered]@{
    passed = $true
    schema = [string]$lock.schema
    default_font_id = [string]$lock.default_font_id
    font_root = $versionRoot
    fonts = $outputFonts
} | ConvertTo-Json -Depth 6
