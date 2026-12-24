<#
.SYNOPSIS
    Builds and verifies a MaNongIme Android release APK with 16 KB ELF alignment,
    privacy manifest checks, unit tests, lintVitalRelease, and SHA-256 checksums.
#>
[CmdletBinding()]
param(
    [switch]$SkipRustBuild,
    [ValidateSet('arm64-v8a,x86_64', 'arm64-v8a', 'x86_64')]
    [string]$Abis = 'arm64-v8a,x86_64',
    [string]$VersionName = '0.1.0',
    [int]$VersionCode = 1,
    [string]$OutputRoot = ''
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$cnimeRoot = Split-Path -Parent $PSScriptRoot
$androidDir = Join-Path $cnimeRoot 'platforms\android'
if (-not (Test-Path -LiteralPath $androidDir)) {
    throw "Android project directory not found: $androidDir"
}

Write-Host '[1/5] Running Rust ime-ffi & P2P protocol tests...' -ForegroundColor Cyan
Push-Location $cnimeRoot
try {
    & cargo test -p ime-ffi -p ime-p2p-quic -p ime-p2p-host
    if ($LASTEXITCODE -ne 0) { throw 'Rust ime-ffi / P2P tests failed.' }
} finally {
    Pop-Location
}

Write-Host "[2/5] Building Android release APK (ABIs=$Abis, version=$VersionName/$VersionCode)..." -ForegroundColor Cyan
$prevSkip = $env:CNIME_SKIP_RUST_BUILD
$prevAbis = $env:CNIME_ANDROID_ABIS
$prevVerName = $env:CNIME_VERSION_NAME
$prevVerCode = $env:CNIME_VERSION_CODE
try {
    if ($SkipRustBuild) {
        $env:CNIME_SKIP_RUST_BUILD = '1'
    } else {
        Remove-Item Env:CNIME_SKIP_RUST_BUILD -ErrorAction SilentlyContinue
    }
    $env:CNIME_ANDROID_ABIS = $Abis
    $env:CNIME_VERSION_NAME = $VersionName
    $env:CNIME_VERSION_CODE = "$VersionCode"

    Push-Location $androidDir
    try {
        & .\gradlew.bat :app:testDebugUnitTest :app:lintVitalRelease :app:assembleRelease --console=plain
        if ($LASTEXITCODE -ne 0) { throw 'Gradle Android release build failed.' }
    } finally {
        Pop-Location
    }
} finally {
    if ($null -eq $prevSkip) { Remove-Item Env:CNIME_SKIP_RUST_BUILD -ErrorAction SilentlyContinue } else { $env:CNIME_SKIP_RUST_BUILD = $prevSkip }
    if ($null -eq $prevAbis) { Remove-Item Env:CNIME_ANDROID_ABIS -ErrorAction SilentlyContinue } else { $env:CNIME_ANDROID_ABIS = $prevAbis }
    if ($null -eq $prevVerName) { Remove-Item Env:CNIME_VERSION_NAME -ErrorAction SilentlyContinue } else { $env:CNIME_VERSION_NAME = $prevVerName }
    if ($null -eq $prevVerCode) { Remove-Item Env:CNIME_VERSION_CODE -ErrorAction SilentlyContinue } else { $env:CNIME_VERSION_CODE = $prevVerCode }
}

$releaseDir = Join-Path $androidDir 'app\build\outputs\apk\release'
$signedApk = Join-Path $releaseDir 'app-release.apk'
$unsignedApk = Join-Path $releaseDir 'app-release-unsigned.apk'
$apkPath = if (Test-Path -LiteralPath $signedApk) { $signedApk } elseif (Test-Path -LiteralPath $unsignedApk) { $unsignedApk } else { throw "No release APK produced under $releaseDir" }
$isSigned = ($apkPath -eq $signedApk)

Write-Host '[3/5] Verifying 16 KB ELF LOAD alignment and APK zipalign...' -ForegroundColor Cyan
$sdkRoot = if ($env:ANDROID_HOME) { $env:ANDROID_HOME } elseif ($env:ANDROID_SDK_ROOT) { $env:ANDROID_SDK_ROOT } else { 'C:\app\android-sdk' }
$readelf = Get-ChildItem (Join-Path $sdkRoot 'ndk\*\toolchains\llvm\prebuilt\windows-x86_64\bin\llvm-readelf.exe') -ErrorAction SilentlyContinue |
    Sort-Object FullName | Select-Object -Last 1 -ExpandProperty FullName
if (-not $readelf) { throw "llvm-readelf.exe not found under $sdkRoot\ndk" }

foreach ($abi in ($Abis -split ',')) {
    $cleanAbi = $abi.Trim()
    $soPath = Join-Path $androidDir "app\src\main\jniLibs\$cleanAbi\libcnime_ffi.so"
    if (-not (Test-Path -LiteralPath $soPath)) { throw "Missing JNI shared library: $soPath" }
    $loads = & $readelf -lW $soPath | Select-String '^\s*LOAD\s+'
    if (-not $loads) { throw "No ELF LOAD segments found in $soPath" }
    foreach ($line in $loads) {
        if ($line.Line -notmatch '0x4000\s*$') {
            throw "Non-16KB aligned LOAD segment in ${soPath}: $($line.Line)"
        }
    }
}

$zipalign = Get-ChildItem (Join-Path $sdkRoot 'build-tools\*\zipalign.exe') -ErrorAction SilentlyContinue |
    Sort-Object FullName | Select-Object -Last 1 -ExpandProperty FullName
if (-not $zipalign) { throw "zipalign.exe not found under $sdkRoot\build-tools" }
& $zipalign -c -P 16 4 $apkPath
if ($LASTEXITCODE -ne 0) { throw "zipalign 16 KB page alignment check failed for $apkPath" }

Write-Host '[4/5] Verifying CE-only privacy manifest invariants...' -ForegroundColor Cyan
$mergedManifest = Join-Path $androidDir 'app\build\intermediates\merged_manifests\release\processReleaseManifest\AndroidManifest.xml'
if (-not (Test-Path -LiteralPath $mergedManifest)) {
    throw "Merged release manifest not found: $mergedManifest"
}
$manifestText = Get-Content -LiteralPath $mergedManifest -Raw
if ($manifestText -notmatch 'android:allowBackup="false"') {
    throw 'Merged release manifest missing android:allowBackup="false".'
}
if ($manifestText -match 'android:directBootAware="true"') {
    throw 'Merged release manifest violates ADR-02 (directBootAware must remain false).'
}

Write-Host '[5/5] Writing checksums and release summary...' -ForegroundColor Cyan
$apkFile = Get-Item -LiteralPath $apkPath
$sha256 = (Get-FileHash -LiteralPath $apkPath -Algorithm SHA256).Hash.ToLowerInvariant()
$tagLabel = if ($Abis -eq 'arm64-v8a') { 'arm64' } elseif ($Abis -eq 'x86_64') { 'x86_64' } else { 'universal' }
$signedLabel = if ($isSigned) { '' } else { '-unsigned' }
$releaseFileName = "MaNongIme-$VersionName-android-$tagLabel$signedLabel.apk"

$stagedApk = $apkPath
$checksumFile = ''
if (-not [string]::IsNullOrWhiteSpace($OutputRoot)) {
    New-Item -ItemType Directory -Path $OutputRoot -Force | Out-Null
    $stagedApk = Join-Path $OutputRoot $releaseFileName
    Copy-Item -LiteralPath $apkPath -Destination $stagedApk -Force
    $checksumFile = Join-Path $OutputRoot 'SHA256SUMS-android.txt'
    "$sha256  $releaseFileName`n" | Set-Content -LiteralPath $checksumFile -Encoding ascii -NoNewline
}

[ordered]@{
    passed = $true
    version_name = $VersionName
    version_code = $VersionCode
    abis = $Abis
    signed = $isSigned
    apk_path = $stagedApk
    apk_bytes = $apkFile.Length
    apk_mb = [math]::Round($apkFile.Length / 1MB, 2)
    sha256 = $sha256
    checksum_file = $checksumFile
    page_alignment_16kb = $true
} | ConvertTo-Json -Depth 4
