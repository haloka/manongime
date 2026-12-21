[CmdletBinding()]
param(
    # Directory containing the compiled first-party binaries:
    # MaNongImeTip.dll, MaNongImeHost.exe, MaNongImeLauncher.exe, MaNongIme.exe, MaNongImeControl.exe.
    [Parameter(Mandatory = $true)]
    [string]$BinariesDirectory,
    # Extracted, SHA-256-verified data directory from fetch-build-assets.ps1.
    [Parameter(Mandatory = $true)]
    [string]$DataDirectory,
    # ONNX Runtime output JSON or root directory from fetch-m0-5-runtime.ps1.
    [Parameter(Mandatory = $true)]
    [string]$OnnxRuntimeRoot,
    [string]$SkinPath = (Join-Path $PSScriptRoot '..\assets\skins\candidate-skin.json'),
    [string]$ClassicsPath = (Join-Path $PSScriptRoot '..\assets\lexicon\cnime-classics.bin'),
    [string]$SpokenCollocationsPath = (Join-Path $PSScriptRoot '..\assets\lexicon\cnime-spoken-collocations.bin'),
    # Auto-discovered from Visual Studio 2022 Redist when omitted.
    [string]$VcRuntimeDirectory,
    [string]$OutputRoot = (Join-Path $PSScriptRoot '..\artifacts\m0-5\release-install-sets'),
    # Require every first-party binary to carry a valid Authenticode signature.
    [switch]$RequireSignedBinaries
)

# Assembles a validated, content-addressed, app-local-runtime install set from:
#   1) First-party binaries, copying byte-identical internal compatibility aliases so timestamps
#      and hashes always match;
#   2) SHA-256-verified data assets from fetch-build-assets.ps1;
#   3) Microsoft-signed onnxruntime.dll and app-local VC++ runtime DLLs (never re-signed).
$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion.Major -lt 7) { throw 'Run using PowerShell 7.' }
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\m0-5-install-set.ps1')
. (Join-Path $PSScriptRoot 'lib\pe-dependents.ps1')

function Resolve-VcRuntimeDirectory([string]$Explicit) {
    if (-not [string]::IsNullOrWhiteSpace($Explicit)) {
        return [IO.Path]::GetFullPath($Explicit)
    }
    $msvcRedistRoots = [System.Collections.Generic.List[string]]::new()
    $vswhere = 'C:\Program Files (x86)\Microsoft Visual Studio\Installer\vswhere.exe'
    if (Test-Path -LiteralPath $vswhere -PathType Leaf) {
        $installPaths = @(& $vswhere -all -products * -property installationPath 2>$null)
        foreach ($inst in $installPaths) {
            if (-not [string]::IsNullOrWhiteSpace($inst)) {
                $candidate = Join-Path $inst 'VC\Redist\MSVC'
                if (Test-Path -LiteralPath $candidate -PathType Container) {
                    $msvcRedistRoots.Add($candidate)
                }
            }
        }
    }
    foreach ($programRoot in @('C:\Program Files\Microsoft Visual Studio', 'C:\Program Files (x86)\Microsoft Visual Studio')) {
        if (-not (Test-Path -LiteralPath $programRoot -PathType Container)) { continue }
        foreach ($found in Get-ChildItem -Path (Join-Path $programRoot '*\*\VC\Redist\MSVC') -Directory -ErrorAction SilentlyContinue) {
            if ($found.FullName -notin $msvcRedistRoots) {
                $msvcRedistRoots.Add($found.FullName)
            }
        }
    }
    $required = @('vcruntime140.dll', 'vcruntime140_1.dll', 'msvcp140.dll', 'msvcp140_1.dll')
    foreach ($base in $msvcRedistRoots) {
        $versionDirs = @(Get-ChildItem -LiteralPath $base -Directory -ErrorAction SilentlyContinue | Sort-Object Name -Descending)
        foreach ($ver in $versionDirs) {
            $x64Dir = Join-Path $ver.FullName 'x64'
            if (-not (Test-Path -LiteralPath $x64Dir -PathType Container)) { continue }
            $crtDirs = @(Get-ChildItem -LiteralPath $x64Dir -Directory -Filter 'Microsoft.VC14*.CRT' -ErrorAction SilentlyContinue | Sort-Object Name -Descending)
            foreach ($crt in $crtDirs) {
                $allPresent = $true
                foreach ($dll in $required) {
                    if (-not (Test-Path -LiteralPath (Join-Path $crt.FullName $dll) -PathType Leaf)) {
                        $allPresent = $false
                        break
                    }
                }
                if ($allPresent) { return $crt.FullName }
            }
        }
    }
    throw 'Could not locate Microsoft Visual Studio x64 Microsoft.VC14*.CRT Redist directory; pass -VcRuntimeDirectory.'
}

$BinariesDirectory = [IO.Path]::GetFullPath($BinariesDirectory)
$DataDirectory = [IO.Path]::GetFullPath($DataDirectory)
$OnnxRuntimeRoot = [IO.Path]::GetFullPath($OnnxRuntimeRoot)
$SkinPath = [IO.Path]::GetFullPath($SkinPath)
$VcRuntimeDirectory = Resolve-VcRuntimeDirectory $VcRuntimeDirectory

$ownedBinaries = [ordered]@{
    tip = Join-Path $BinariesDirectory 'MaNongImeTip.dll'
    host = Join-Path $BinariesDirectory 'MaNongImeHost.exe'
    launcher = Join-Path $BinariesDirectory 'MaNongImeLauncher.exe'
    settings = Join-Path $BinariesDirectory 'MaNongIme.exe'
    control = Join-Path $BinariesDirectory 'MaNongImeControl.exe'
}
foreach ($key in $ownedBinaries.Keys) {
    $path = $ownedBinaries[$key]
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "Missing first-party binary ($key): $path"
    }
    if ($RequireSignedBinaries) {
        $sig = Get-AuthenticodeSignature -LiteralPath $path
        if ($sig.Status -ne 'Valid') {
            throw "First-party binary is not validly signed: $path (status=$($sig.Status))"
        }
    }
}

# Static-CRT contract: TIP and Launcher must never depend on VC++ runtime DLLs.
foreach ($staticBin in @($ownedBinaries.tip, $ownedBinaries.launcher)) {
    $imports = @(Get-CnimePeDependents $staticBin | Where-Object { Test-CnimeVcRuntimeName $_ })
    if ($imports.Count -ne 0) {
        throw "$([IO.Path]::GetFileName($staticBin)) must link the CRT statically but imports $($imports -join ', ')."
    }
}

# Verify Microsoft signatures on app-local VC++ runtime DLLs and ONNX Runtime DLL.
$vcNames = @('vcruntime140.dll', 'vcruntime140_1.dll', 'msvcp140.dll', 'msvcp140_1.dll')
foreach ($name in $vcNames) {
    $dll = Join-Path $VcRuntimeDirectory $name
    if (-not (Test-Path -LiteralPath $dll -PathType Leaf)) { throw "Missing VC++ runtime DLL: $dll" }
    $sig = Get-AuthenticodeSignature -LiteralPath $dll
    if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation') {
        throw "VC++ runtime DLL is not validly signed by Microsoft: $dll"
    }
}

$onnxDll = Join-Path $OnnxRuntimeRoot 'package\runtimes\win-x64\native\onnxruntime.dll'
$onnxLicense = Join-Path $OnnxRuntimeRoot 'package\LICENSE'
$onnxNotices = Join-Path $OnnxRuntimeRoot 'package\ThirdPartyNotices.txt'
$onnxManifestPath = Join-Path $OnnxRuntimeRoot 'runtime-manifest.json'
foreach ($f in @($onnxDll, $onnxLicense, $onnxNotices, $onnxManifestPath, $SkinPath)) {
    if (-not (Test-Path -LiteralPath $f -PathType Leaf)) { throw "Missing runtime/skin input: $f" }
}
$onnxSig = Get-AuthenticodeSignature -LiteralPath $onnxDll
if ($onnxSig.Status -ne 'Valid' -or $onnxSig.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation') {
    throw "ONNX Runtime DLL is not validly signed by Microsoft: $onnxDll"
}
$onnxManifest = Get-Content -LiteralPath $onnxManifestPath -Raw | ConvertFrom-Json

$outputRootFull = [IO.Path]::GetFullPath($OutputRoot)
New-Item -ItemType Directory -Path $outputRootFull -Force | Out-Null
$staging = Join-Path $outputRootFull ('.release-staging-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $staging -Force | Out-Null
try {
    $entries = [System.Collections.Generic.List[object]]::new()
    function Add-StagedFile([string]$Relative, [string]$Source) {
        $rel = $Relative.Replace('\', '/')
        $dst = Join-Path $staging $rel.Replace('/', '\')
        New-Item -ItemType Directory -Path (Split-Path -Parent $dst) -Force | Out-Null
        Copy-Item -LiteralPath $Source -Destination $dst -Force
        for ($i = $entries.Count - 1; $i -ge 0; $i--) {
            if ($entries[$i].path -eq $rel) { $entries.RemoveAt($i) }
        }
        $entries.Add([pscustomobject][ordered]@{
            path = $rel
            bytes = [int64](Get-Item -LiteralPath $dst).Length
            sha256 = Get-CnimeM05FileSha256 $dst
        })
    }

    # 1. All verified data files from the data bundle.
    foreach ($file in Get-ChildItem -LiteralPath $DataDirectory -Recurse -File) {
        $rel = [IO.Path]::GetRelativePath($DataDirectory, $file.FullName).Replace('\', '/')
        if ($rel -match '\.(exe|dll|pdb)$') {
            throw "Data bundle must not contain executable binaries: $rel"
        }
        Add-StagedFile $rel $file.FullName
    }
    if (@($entries | Where-Object path -eq 'model-runtime/cnime-classics.bin').Count -eq 0) {
        if (-not [string]::IsNullOrWhiteSpace($ClassicsPath) -and (Test-Path -LiteralPath $ClassicsPath -PathType Leaf)) {
            Add-StagedFile 'model-runtime/cnime-classics.bin' ([IO.Path]::GetFullPath($ClassicsPath))
        }
        else {
            Write-Warning "model-runtime/cnime-classics.bin not found in DataDirectory ($DataDirectory) or ClassicsPath ($ClassicsPath); classics literature layer will be inactive in this install set."
        }
    }
    if (@($entries | Where-Object path -eq 'model-runtime/cnime-spoken-collocations.bin').Count -eq 0) {
        if (-not [string]::IsNullOrWhiteSpace($SpokenCollocationsPath) -and (Test-Path -LiteralPath $SpokenCollocationsPath -PathType Leaf)) {
            Add-StagedFile 'model-runtime/cnime-spoken-collocations.bin' ([IO.Path]::GetFullPath($SpokenCollocationsPath))
        }
        else {
            Write-Warning "model-runtime/cnime-spoken-collocations.bin not found in DataDirectory ($DataDirectory) or SpokenCollocationsPath ($SpokenCollocationsPath); spoken collocations layer will be inactive in this install set."
        }
    }

    # 2. Candidate skin from the source repo.
    Add-StagedFile 'candidate-skin.json' $SkinPath

    # 3. First-party binaries (primary + byte-identical internal compatibility aliases).
    Add-StagedFile 'MaNongImeTip.dll' $ownedBinaries.tip
    Add-StagedFile 'ime_tip_windows.dll' $ownedBinaries.tip
    Add-StagedFile 'MaNongImeControl.exe' $ownedBinaries.control
    Add-StagedFile 'cnime-tipctl.exe' $ownedBinaries.control
    Add-StagedFile 'MaNongIme.exe' $ownedBinaries.settings
    Add-StagedFile 'cnime-settings.exe' $ownedBinaries.settings
    Add-StagedFile 'model-runtime/MaNongImeHost.exe' $ownedBinaries.host
    Add-StagedFile 'model-runtime/ime-host-windows.exe' $ownedBinaries.host
    Add-StagedFile 'model-runtime/MaNongImeLauncher.exe' $ownedBinaries.launcher

    # 4. Microsoft-signed third-party runtime DLLs (never re-signed).
    Add-StagedFile 'model-runtime/onnxruntime.dll' $onnxDll
    Add-StagedFile 'model-runtime/licenses/onnxruntime/LICENSE' $onnxLicense
    Add-StagedFile 'model-runtime/licenses/onnxruntime/ThirdPartyNotices.txt' $onnxNotices
    $cldrLicense = Join-Path $ProjectRoot 'platforms/android/app/src/main/assets/licenses/cldr-LICENSE.txt'
    if (Test-Path -LiteralPath $cldrLicense) {
        Add-StagedFile 'licenses/cldr/LICENSE.txt' $cldrLicense
    }
    $pinyinDataLicense = Join-Path $ProjectRoot 'platforms/android/app/src/main/assets/licenses/pinyin-data-LICENSE.txt'
    if (Test-Path -LiteralPath $pinyinDataLicense) {
        Add-StagedFile 'licenses/pinyin-data/LICENSE.txt' $pinyinDataLicense
    }
    Add-StagedFile 'vcruntime140.dll' (Join-Path $VcRuntimeDirectory 'vcruntime140.dll')
    foreach ($name in $vcNames) {
        Add-StagedFile "model-runtime/$name" (Join-Path $VcRuntimeDirectory $name)
    }

    # 5. Compute model payload ID from active runtime + model hashes (no legacy model-package-manifest).
    $hostHash = @($entries | Where-Object path -eq 'model-runtime/MaNongImeHost.exe')[0].sha256
    $ortHash = @($entries | Where-Object path -eq 'model-runtime/onnxruntime.dll')[0].sha256
    $latticeMatch = @($entries | Where-Object path -eq 'model-runtime/lattice-lm.bin')
    $neuralMatch = @($entries | Where-Object path -eq 'model-runtime/primary-neural.onnx')
    $modelPayloadId = Get-CnimeM05TextSha256 (@(
        'cnime-phase5-model-v1',
        $hostHash,
        $ortHash,
        $(if ($latticeMatch.Count -eq 1) { [string]$latticeMatch[0].sha256 } else { 'none' }),
        $(if ($neuralMatch.Count -eq 1) { [string]$neuralMatch[0].sha256 } else { 'none' })
    ) -join "`n")

    # 6. Write content-addressed install-set-manifest.json and validate everything.
    $sortedEntries = @($entries | Sort-Object path)
    $payloadId = Get-CnimeM05InstallSetPayloadId -ModelPayloadId $modelPayloadId -Files $sortedEntries
    $lexiconManifest = Get-Content -LiteralPath (Join-Path $staging 'lexicon-source-manifest.json') -Raw | ConvertFrom-Json
    [ordered]@{
        schema = 'cnime-m0-5-install-set-v1'
        payload_id = $payloadId
        product = '当码农想要个输入法'
        distribution_status = 'engineering-only'
        windows_arch = 'x86_64'
        lexicon_format_version = [int]$lexiconManifest.format_version
        model_payload_id = $modelPayloadId
        files = @($sortedEntries | ForEach-Object {
            [ordered]@{ path = $_.path; bytes = $_.bytes; sha256 = $_.sha256 }
        })
        created_utc = [DateTime]::UtcNow.ToString('o')
    } | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath (Join-Path $staging 'install-set-manifest.json') -Encoding utf8

    & (Join-Path $staging 'MaNongImeControl.exe') self-check --dll (Join-Path $staging 'MaNongImeTip.dll') | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Staged TIP self-check failed.' }

    $closure = Test-CnimePeDependencyClosure $staging
    if (-not $closure.passed) {
        throw "Unresolved DLL imports: $(@($closure.unresolved | ForEach-Object { "$($_.binary) -> $($_.dll)" }) -join '; ')"
    }
    Get-CnimeM05ValidatedInstallSet -Path $staging | Out-Null

    $destination = Join-Path $outputRootFull $payloadId
    if (Test-Path -LiteralPath $destination) {
        Remove-Item -LiteralPath $staging -Recurse -Force
        $staging = $null
        Get-CnimeM05ValidatedInstallSet -Path $destination | Out-Null
        $reused = $true
    }
    else {
        Move-Item -LiteralPath $staging -Destination $destination
        $staging = $null
        $reused = $false
    }

    [ordered]@{
        passed = $true
        reused = $reused
        payload_id = $payloadId
        model_payload_id = $modelPayloadId
        package_directory = $destination
        file_count = $sortedEntries.Count
        vc_runtime_directory = $VcRuntimeDirectory
    } | ConvertTo-Json -Depth 4
}
finally {
    if ($null -ne $staging -and (Test-Path -LiteralPath $staging)) {
        Remove-Item -LiteralPath $staging -Recurse -Force
    }
}
