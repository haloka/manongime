[CmdletBinding()]
param(
    [string]$BaselineInstallSetPath,
    [string]$OutputRoot = (Join-Path $PSScriptRoot '..\artifacts\m0-5\install-sets'),
    [string]$SkinPath = (Join-Path $PSScriptRoot '..\assets\skins\candidate-skin.json'),
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\m0-5-install-set.ps1')

if ([string]::IsNullOrWhiteSpace($BaselineInstallSetPath)) {
    $arguments = @{}
    if ($SkipBuild) {
        $arguments.SkipBuild = $true
    }
    $built = & (Join-Path $PSScriptRoot 'build-m0-5-install-set.ps1') @arguments |
        ConvertFrom-Json
    if (-not [bool]$built.passed) {
        throw 'Skin variant build could not obtain a baseline install set.'
    }
    $BaselineInstallSetPath = [string]$built.package_directory
}
if (-not [IO.Path]::IsPathFullyQualified($BaselineInstallSetPath)) {
    $BaselineInstallSetPath = Join-Path $projectRoot $BaselineInstallSetPath
}
$baseline = Get-CnimeM05ValidatedInstallSet $BaselineInstallSetPath

$skinSource = [IO.Path]::GetFullPath($SkinPath)
if (-not (Test-Path -LiteralPath $skinSource -PathType Leaf)) {
    throw "Candidate skin source does not exist: $skinSource"
}
$skinDocument = Get-Content -LiteralPath $skinSource -Raw | ConvertFrom-Json
if ([string]$skinDocument.schema -ne 'cnime-candidate-skin-v2' -or
    [int]$skinDocument.schema_version -ne 2 -or
    [string]::IsNullOrWhiteSpace([string]$skinDocument.name)) {
    throw "Candidate skin source is not a v2 skin document: $skinSource"
}

$outputRootFull = [IO.Path]::GetFullPath($OutputRoot)
New-Item -ItemType Directory -Path $outputRootFull -Force | Out-Null
$staging = Join-Path $outputRootFull ('.skin-staging-' + [Guid]::NewGuid().ToString('N'))
try {
    Copy-CnimeM05InstallSet $baseline $staging
    $skinPath = Join-Path $staging 'candidate-skin.json'
    Copy-Item -LiteralPath $skinSource -Destination $skinPath -Force

    $manifestPath = Join-Path $staging 'install-set-manifest.json'
    $manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
    $skinEntry = @($manifest.files | Where-Object path -eq 'candidate-skin.json')
    if ($skinEntry.Count -ne 1) {
        throw 'Baseline install set does not contain exactly one candidate skin.'
    }
    $skinEntry[0].bytes = (Get-Item -LiteralPath $skinPath).Length
    $skinEntry[0].sha256 = Get-CnimeM05FileSha256 $skinPath
    $manifest.payload_id = Get-CnimeM05InstallSetPayloadId `
        -ModelPayloadId ([string]$manifest.model_payload_id) `
        -Files @($manifest.files)
    $manifest.created_utc = [DateTime]::UtcNow.ToString('o')
    $manifest | ConvertTo-Json -Depth 10 |
        Set-Content -LiteralPath $manifestPath -Encoding utf8

    $payloadDirectory = Join-Path $outputRootFull ([string]$manifest.payload_id)
    if (Test-Path -LiteralPath $payloadDirectory -PathType Container) {
        $existing = Get-CnimeM05ValidatedInstallSet $payloadDirectory
        if ([string]$existing.payload_id -ne [string]$manifest.payload_id) {
            throw "Existing skin generation is inconsistent: $payloadDirectory"
        }
        Remove-Item -LiteralPath $staging -Recurse -Force
        $staging = $null
        $variant = $existing
        $reused = $true
    }
    else {
        Move-Item -LiteralPath $staging -Destination $payloadDirectory
        $staging = $null
        $variant = Get-CnimeM05ValidatedInstallSet $payloadDirectory
        $reused = $false
    }

    [ordered]@{
        schema_version = 1
        status = 'passed'
        payload_id = [string]$variant.payload_id
        model_payload_id = [string]$variant.model_payload_id
        package_directory = [string]$variant.root
        manifest = [string]$variant.manifest_path
        skin = [ordered]@{
            path = [string]$variant.skin
            sha256 = Get-CnimeM05FileSha256 ([string]$variant.skin)
            name = [string]$skinDocument.name
        }
        reused = $reused
    } | ConvertTo-Json -Depth 6
}
finally {
    if ($null -ne $staging -and (Test-Path -LiteralPath $staging -PathType Container)) {
        $resolved = [IO.Path]::GetFullPath($staging)
        if (-not $resolved.StartsWith(
            $outputRootFull.TrimEnd('\') + '\',
            [StringComparison]::OrdinalIgnoreCase
        )) {
            throw "Refusing to clean skin staging outside the output root: $resolved"
        }
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}
