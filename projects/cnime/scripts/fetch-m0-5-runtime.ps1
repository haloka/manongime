[CmdletBinding()]
param(
    [string]$OutputRoot = (Join-Path $PSScriptRoot '..\artifacts\m0-5\runtime')
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$lockPath = Join-Path $projectRoot 'benchmarks\m0-5-runtime.lock.tsv'
$lock = @(Import-Csv -LiteralPath $lockPath -Delimiter "`t")
if ($lock.Count -ne 1) {
    throw 'M0.5 runtime lock must contain exactly one component row.'
}
$item = $lock[0]
$versionRoot = Join-Path ([IO.Path]::GetFullPath($OutputRoot)) (
    '{0}-{1}' -f $item.component.ToLowerInvariant(), $item.version
)
$packagePath = Join-Path $versionRoot ('{0}.{1}.nupkg' -f $item.component.ToLowerInvariant(), $item.version)
$dllPath = Join-Path $versionRoot 'package\runtimes\win-x64\native\onnxruntime.dll'
$licensePath = Join-Path $versionRoot ('package\' + $item.license_file)
$noticesPath = Join-Path $versionRoot ('package\' + $item.notices_file)
$manifestPath = Join-Path $versionRoot 'runtime-manifest.json'

function Assert-Hash {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$Expected,
        [Parameter(Mandatory)][string]$Label
    )
    $actual = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToUpperInvariant()
    if ($actual -ne $Expected.ToUpperInvariant()) {
        throw "$Label SHA-256 mismatch: expected=$Expected actual=$actual"
    }
    $actual
}

function Test-CompleteRuntime {
    if (-not (Test-Path -LiteralPath $packagePath -PathType Leaf) -or
        -not (Test-Path -LiteralPath $dllPath -PathType Leaf) -or
        -not (Test-Path -LiteralPath $licensePath -PathType Leaf) -or
        -not (Test-Path -LiteralPath $noticesPath -PathType Leaf) -or
        -not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
        return $false
    }
    Assert-Hash -Path $packagePath -Expected $item.package_sha256 -Label 'NuGet package' | Out-Null
    Assert-Hash -Path $dllPath -Expected $item.x64_dll_sha256 -Label 'x64 runtime DLL' | Out-Null
    Assert-Hash -Path $licensePath -Expected $item.license_sha256 -Label 'runtime license' | Out-Null
    Assert-Hash -Path $noticesPath -Expected $item.notices_sha256 -Label 'runtime notices' | Out-Null
    if ((Get-Item -LiteralPath $dllPath).Length -ne [int64]$item.x64_dll_bytes) {
        throw 'ONNX Runtime DLL length does not match the frozen lock.'
    }
    if ((Get-AuthenticodeSignature -LiteralPath $dllPath).Status.ToString() -ne $item.authenticode) {
        throw 'ONNX Runtime DLL Authenticode status does not match the frozen lock.'
    }
    return $true
}

if (-not (Test-CompleteRuntime)) {
    if (Test-Path -LiteralPath $versionRoot) {
        throw "Incomplete runtime directory already exists; inspect it before retrying: $versionRoot"
    }
    $parent = Split-Path -Parent $versionRoot
    New-Item -ItemType Directory -Path $parent -Force | Out-Null
    $staging = Join-Path $parent ('.staging-{0}' -f [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $staging | Out-Null
    try {
        $stagingPackage = Join-Path $staging (Split-Path -Leaf $packagePath)
        Invoke-WebRequest -Uri $item.source_url -OutFile $stagingPackage
        Assert-Hash -Path $stagingPackage -Expected $item.package_sha256 -Label 'NuGet package' | Out-Null
        $stagingPackageRoot = Join-Path $staging 'package'
        Expand-Archive -LiteralPath $stagingPackage -DestinationPath $stagingPackageRoot
        $stagingDll = Join-Path $stagingPackageRoot 'runtimes\win-x64\native\onnxruntime.dll'
        $stagingLicense = Join-Path $stagingPackageRoot $item.license_file
        $stagingNotices = Join-Path $stagingPackageRoot $item.notices_file
        Assert-Hash -Path $stagingDll -Expected $item.x64_dll_sha256 -Label 'x64 runtime DLL' | Out-Null
        Assert-Hash -Path $stagingLicense -Expected $item.license_sha256 -Label 'runtime license' | Out-Null
        Assert-Hash -Path $stagingNotices -Expected $item.notices_sha256 -Label 'runtime notices' | Out-Null
        if ((Get-Item -LiteralPath $stagingDll).Length -ne [int64]$item.x64_dll_bytes) {
            throw 'ONNX Runtime DLL length does not match the frozen lock.'
        }
        $signature = Get-AuthenticodeSignature -LiteralPath $stagingDll
        if ($signature.Status.ToString() -ne $item.authenticode) {
            throw "ONNX Runtime DLL signature is not frozen status $($item.authenticode): $($signature.Status)"
        }
        [ordered]@{
            schema_version = 1
            component = $item.component
            version = $item.version
            source_url = $item.source_url
            package_sha256 = $item.package_sha256
            dll_sha256 = $item.x64_dll_sha256
            dll_bytes = [int64]$item.x64_dll_bytes
            dll_file_version = (Get-Item -LiteralPath $stagingDll).VersionInfo.FileVersion
            authenticode = $signature.Status.ToString()
            license_file = $item.license_file
            license_sha256 = $item.license_sha256
            notices_file = $item.notices_file
            notices_sha256 = $item.notices_sha256
            rust_binding = $item.rust_binding
            rust_binding_version = $item.rust_binding_version
            ort_api = [int]$item.ort_api
            msrv = $item.msrv
            fetched_utc = [DateTime]::UtcNow.ToString('o')
        } | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $staging 'runtime-manifest.json') -Encoding utf8
        Move-Item -LiteralPath $staging -Destination $versionRoot
    } catch {
        if (Test-Path -LiteralPath $staging) {
            $resolvedStaging = [IO.Path]::GetFullPath($staging)
            $resolvedParent = [IO.Path]::GetFullPath($parent).TrimEnd('\') + '\'
            if (-not $resolvedStaging.StartsWith($resolvedParent, [StringComparison]::OrdinalIgnoreCase)) {
                throw "Refusing to clean staging outside runtime output: $resolvedStaging"
            }
            Remove-Item -LiteralPath $resolvedStaging -Recurse -Force
        }
        throw
    }
}

if (-not (Test-CompleteRuntime)) {
    throw 'Frozen ONNX Runtime did not pass final validation.'
}

[ordered]@{
    runtime_root = $versionRoot
    runtime_dll = $dllPath
    license = $licensePath
    notices = $noticesPath
    manifest = $manifestPath
    package_sha256 = $item.package_sha256
    dll_sha256 = $item.x64_dll_sha256
    dll_bytes = [int64]$item.x64_dll_bytes
    signature = (Get-AuthenticodeSignature -LiteralPath $dllPath).Status.ToString()
} | ConvertTo-Json -Depth 4
