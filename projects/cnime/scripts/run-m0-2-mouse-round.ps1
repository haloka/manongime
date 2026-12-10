[CmdletBinding()]
param(
    [ValidateSet('M02Mouse', 'M02Display', 'M02Pacing')]
    [string]$CaseSet = 'M02Mouse',

    [switch]$ValidateOnly,
    [switch]$SkipUpdate
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$releaseDll = Join-Path $projectRoot 'target\release\ime_tip_windows.dll'
$statePath = Join-Path $env:ProgramFiles 'MaNongIme\install-state.json'
$updateScript = Join-Path $PSScriptRoot 'update-m0-1.ps1'
$collectorScript = Join-Path $PSScriptRoot 'run-m0-1-p0-smoke.ps1'

function Read-InstallState {
    if (-not (Test-Path -LiteralPath $statePath -PathType Leaf)) {
        throw "Installed state is missing: $statePath"
    }
    return Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
}

function Get-UpperSha256([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "Required file is missing: $Path"
    }
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToUpperInvariant()
}

$releaseHash = Get-UpperSha256 $releaseDll
$state = Read-InstallState
$installedHash = [string]$state.current_sha256
$needsUpdate = $installedHash -ne $releaseHash

if ($ValidateOnly) {
    $collectorJson = & $collectorScript -CaseSet $CaseSet -ValidateOnly
    if ($LASTEXITCODE -ne 0) {
        throw "M0.2 mouse collector validation failed with exit code $LASTEXITCODE"
    }
    [ordered]@{
        validation = 'passed'
        release_dll = $releaseDll
        release_sha256 = $releaseHash
        installed_dll = [string]$state.current_dll
        installed_sha256 = $installedHash
        needs_update = $needsUpdate
        case_set = $CaseSet
        collector = (($collectorJson -join [Environment]::NewLine) | ConvertFrom-Json)
        launches_gui = $false
        requests_elevation = $false
    } | ConvertTo-Json -Depth 8
    exit 0
}

if ($needsUpdate) {
    if ($SkipUpdate) {
        throw "Installed DLL $installedHash does not match release DLL $releaseHash"
    }
    Write-Host "Updating installed TIP to release SHA-256 $releaseHash" -ForegroundColor Cyan
    & $updateScript -SkipBuild
    if ($LASTEXITCODE -ne 0) {
        throw "TIP update failed with exit code $LASTEXITCODE"
    }
}

$state = Read-InstallState
$verifiedInstalledHash = Get-UpperSha256 ([string]$state.current_dll)
if ([string]$state.current_sha256 -ne $releaseHash -or
    $verifiedInstalledHash -ne $releaseHash) {
    throw "Post-update verification failed: release=$releaseHash state=$($state.current_sha256) file=$verifiedInstalledHash"
}

Write-Host "Installed DLL matches the gated release. Starting the $CaseSet smoke collector." -ForegroundColor Green
& $collectorScript -CaseSet $CaseSet
exit $LASTEXITCODE
