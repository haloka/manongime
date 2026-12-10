[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$BaseInstallSetPath,
    [string]$OutputRoot = (
        Join-Path $PSScriptRoot '..\artifacts\m0-5\runtime-hotfix-install-sets'
    ),
    # Microsoft's app-local VC++ runtime (VS "Redist" folder); auto-discovered when omitted.
    [string]$VcRuntimeDirectory,
    [string]$StaticTargetDirectory = (Join-Path $PSScriptRoot '..\target\static-crt'),
    [switch]$SkipBuild
)

# Adds what an offline installer needs to run without PowerShell or a VC++ redistributable
# (docs/124): the logon-task launcher, the app-local VC++ runtime, and a TIP that links the CRT
# statically. The host, models, and data stay byte-identical to the base install set.
$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\m0-5-install-set.ps1')
. (Join-Path $PSScriptRoot 'lib\pe-dependents.ps1')

if ([string]::IsNullOrWhiteSpace($VcRuntimeDirectory)) {
    $msvcRedistRoots = [System.Collections.Generic.List[string]]::new()
    $vswhere = 'C:\Program Files (x86)\Microsoft Visual Studio\Installer\vswhere.exe'
    if (Test-Path -LiteralPath $vswhere -PathType Leaf) {
        foreach ($inst in @(& $vswhere -all -products * -property installationPath 2>$null)) {
            if (-not [string]::IsNullOrWhiteSpace($inst)) {
                $candidate = Join-Path $inst 'VC\Redist\MSVC'
                if (Test-Path -LiteralPath $candidate -PathType Container) { $msvcRedistRoots.Add($candidate) }
            }
        }
    }
    foreach ($programRoot in @('C:\Program Files\Microsoft Visual Studio', 'C:\Program Files (x86)\Microsoft Visual Studio')) {
        if (-not (Test-Path -LiteralPath $programRoot -PathType Container)) { continue }
        foreach ($found in Get-ChildItem -Path (Join-Path $programRoot '*\*\VC\Redist\MSVC') -Directory -ErrorAction SilentlyContinue) {
            if ($found.FullName -notin $msvcRedistRoots) { $msvcRedistRoots.Add($found.FullName) }
        }
    }
    foreach ($base in $msvcRedistRoots) {
        foreach ($ver in @(Get-ChildItem -LiteralPath $base -Directory -ErrorAction SilentlyContinue | Sort-Object Name -Descending)) {
            $x64Dir = Join-Path $ver.FullName 'x64'
            if (-not (Test-Path -LiteralPath $x64Dir -PathType Container)) { continue }
            foreach ($crt in @(Get-ChildItem -LiteralPath $x64Dir -Directory -Filter 'Microsoft.VC14*.CRT' -ErrorAction SilentlyContinue | Sort-Object Name -Descending)) {
                if (Test-Path -LiteralPath (Join-Path $crt.FullName 'vcruntime140.dll') -PathType Leaf) {
                    $VcRuntimeDirectory = $crt.FullName; break
                }
            }
            if (-not [string]::IsNullOrWhiteSpace($VcRuntimeDirectory)) { break }
        }
        if (-not [string]::IsNullOrWhiteSpace($VcRuntimeDirectory)) { break }
    }
    if ([string]::IsNullOrWhiteSpace($VcRuntimeDirectory)) {
        throw 'Could not auto-discover Visual Studio x64 Microsoft.VC14*.CRT Redist directory; pass -VcRuntimeDirectory.'
    }
}

$base = Get-CnimeM05ValidatedInstallSet $BaseInstallSetPath
$StaticTargetDirectory = [IO.Path]::GetFullPath($StaticTargetDirectory)
if (-not $SkipBuild) {
    . (Join-Path $PSScriptRoot 'lib\rust-build-env.ps1')
    $previousFlags = $env:RUSTFLAGS
    $previousEncodedFlags = $env:CARGO_ENCODED_RUSTFLAGS
    Push-Location $projectRoot
    try {
        # A separate target directory keeps the dynamic-CRT host build cache untouched.
        $env:RUSTFLAGS = $null
        $env:CARGO_ENCODED_RUSTFLAGS = Get-CnimeReleaseRustFlags -ExtraFlags @('-C', 'target-feature=+crt-static')
        cargo build --release --offline `
            -p ime-tip-windows -p manongime-launcher -p cnime-lexicon `
            --target-dir $StaticTargetDirectory
        if ($LASTEXITCODE -ne 0) { throw 'Static-CRT TIP, launcher, or lexicon inspector failed to build.' }
    }
    finally {
        $env:RUSTFLAGS = $previousFlags
        $env:CARGO_ENCODED_RUSTFLAGS = $previousEncodedFlags
        Pop-Location
    }
}

$release = Join-Path $StaticTargetDirectory 'release'
$tipSource = Join-Path $release 'ime_tip_windows.dll'
$launcherSource = Join-Path $release 'manongime-launcher.exe'
$runtimeNames = @('vcruntime140.dll', 'vcruntime140_1.dll', 'msvcp140.dll', 'msvcp140_1.dll')
foreach ($required in @($tipSource, $launcherSource) + @($runtimeNames | ForEach-Object { Join-Path $VcRuntimeDirectory $_ })) {
    if (-not (Test-Path -LiteralPath $required -PathType Leaf)) { throw "Missing app-local runtime input: $required" }
}
foreach ($name in $runtimeNames) {
    $signature = Get-AuthenticodeSignature -LiteralPath (Join-Path $VcRuntimeDirectory $name)
    if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation') {
        throw "The VC++ runtime file is not validly signed by Microsoft: $name"
    }
}
foreach ($binary in @($tipSource, $launcherSource)) {
    $runtimeImports = @(Get-CnimePeDependents $binary | Where-Object { Test-CnimeVcRuntimeName $_ })
    if ($runtimeImports.Count -ne 0) {
        throw "$([IO.Path]::GetFileName($binary)) must link the CRT statically but imports $($runtimeImports -join ', ')."
    }
}

$outputRootFull = [IO.Path]::GetFullPath($OutputRoot)
New-Item -ItemType Directory -Path $outputRootFull -Force | Out-Null
$staging = Join-Path $outputRootFull ('.app-local-runtime-staging-' + [Guid]::NewGuid().ToString('N'))
$destination = $null
try {
    Copy-CnimeM05InstallSet $base $staging
    $placements = [ordered]@{
        'ime_tip_windows.dll' = $tipSource
        'MaNongImeTip.dll' = $tipSource
        'vcruntime140.dll' = Join-Path $VcRuntimeDirectory 'vcruntime140.dll'
        'model-runtime/MaNongImeLauncher.exe' = $launcherSource
    }
    foreach ($name in $runtimeNames) {
        $placements["model-runtime/$name"] = Join-Path $VcRuntimeDirectory $name
    }
    $manifestPath = Join-Path $staging 'install-set-manifest.json'
    $manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
    foreach ($relative in $placements.Keys) {
        $target = Join-Path $staging $relative.Replace('/', '\')
        Copy-Item -LiteralPath $placements[$relative] -Destination $target -Force
        $identity = [pscustomobject][ordered]@{
            path = $relative
            bytes = (Get-Item -LiteralPath $target).Length
            sha256 = Get-CnimeM05FileSha256 $target
        }
        $entry = @($manifest.files | Where-Object path -eq $relative)
        if ($entry.Count -gt 1) { throw "Duplicate install-set entry: $relative" }
        if ($entry.Count -eq 0) { $manifest.files += $identity }
        else { $entry[0].bytes = $identity.bytes; $entry[0].sha256 = $identity.sha256 }
    }
    $manifest.payload_id = Get-CnimeM05InstallSetPayloadId `
        -ModelPayloadId ([string]$manifest.model_payload_id) `
        -Files @($manifest.files)
    $manifest.created_utc = [DateTime]::UtcNow.ToString('o')
    $manifest | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $manifestPath -Encoding utf8

    $validated = Get-CnimeM05ValidatedInstallSet $staging
    if ($null -eq $validated.launcher -or -not $validated.app_local_runtime) {
        throw 'The staged install set does not expose the launcher and app-local runtime.'
    }
    $closure = Test-CnimePeDependencyClosure $staging
    if (-not $closure.passed) {
        throw "Unresolved DLL imports: $(@($closure.unresolved | ForEach-Object { "$($_.binary) -> $($_.dll)" }) -join '; ')"
    }
    $destination = Join-Path $outputRootFull ([string]$manifest.payload_id)
    if (Test-Path -LiteralPath $destination -PathType Container) {
        Get-CnimeM05ValidatedInstallSet $destination | Out-Null
    }
    else {
        Move-Item -LiteralPath $staging -Destination $destination
        $staging = $null
    }
}
finally {
    if ($null -ne $staging -and (Test-Path -LiteralPath $staging -PathType Container)) {
        $resolved = [IO.Path]::GetFullPath($staging)
        if (-not $resolved.StartsWith($outputRootFull.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) {
            throw "Refusing to clean staging outside the output root: $resolved"
        }
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}

$result = Get-CnimeM05ValidatedInstallSet $destination
$changed = @($placements.Keys)
[ordered]@{
    schema = 'cnime-app-local-runtime-install-set-v1'
    status = 'passed'
    base_payload_id = [string]$base.payload_id
    payload_id = [string]$result.payload_id
    model_payload_id = [string]$result.model_payload_id
    package_directory = [string]$result.root
    changed_files = $changed
    unchanged_files = @($result.files | Where-Object { $_.path -notin $changed } | ForEach-Object path).Count
    host_sha256 = Get-CnimeM05FileSha256 $result.model_host
    tip_sha256 = Get-CnimeM05FileSha256 $result.tip
    launcher_sha256 = Get-CnimeM05FileSha256 $result.launcher
    dependency_closure = Test-CnimePeDependencyClosure $result.root
} | ConvertTo-Json -Depth 6
