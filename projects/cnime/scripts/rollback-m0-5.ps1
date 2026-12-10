[CmdletBinding()]
param(
    [string]$InstallRoot = (Join-Path $env:ProgramFiles 'MaNongIme'),
    [switch]$SkipStartNow,
    [switch]$PrepareOnly,
    [switch]$NoElevationPrompt
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\m0-5-install-set.ps1')
. (Join-Path $PSScriptRoot 'lib\m0-5-user-model-host.ps1')

function ConvertTo-CnimeM05RollbackArgument([string]$Value) {
    return '"' + $Value.Replace('"', '\"') + '"'
}

function Write-CnimeM05RollbackResult([object]$Value) {
    $path = Join-Path $projectRoot 'artifacts\m0-5\rollback-last.json'
    $parent = Split-Path -Parent $path
    New-Item -ItemType Directory -Path $parent -Force | Out-Null
    $temporary = Join-Path $parent (
        '.rollback-last.tmp-' + [Guid]::NewGuid().ToString('N')
    )
    try {
        $Value | ConvertTo-Json -Depth 10 |
            Set-Content -LiteralPath $temporary -Encoding utf8
        Move-Item -LiteralPath $temporary -Destination $path -Force
        $temporary = $null
    }
    finally {
        if ($null -ne $temporary -and
            (Test-Path -LiteralPath $temporary -PathType Leaf)) {
            Remove-Item -LiteralPath $temporary -Force
        }
    }
}

$InstallRoot = [IO.Path]::GetFullPath($InstallRoot).TrimEnd('\')
$statePath = Join-Path $InstallRoot 'install-state.json'
if (-not (Test-Path -LiteralPath $statePath -PathType Leaf)) {
    throw "M0.5 rollback state is missing: $statePath"
}
$state = Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
if ([string]::IsNullOrWhiteSpace([string]$state.previous_dll)) {
    throw 'M0.5 rollback requires a previous payload.'
}
$previousVersion = Split-Path -Parent ([string]$state.previous_dll)

if (-not [string]::IsNullOrWhiteSpace(
    [string]$state.previous_install_set_payload_id
)) {
    $previousSet = Get-CnimeM05ValidatedInstallSet $previousVersion
    if ([string]$previousSet.payload_id -ne
        [string]$state.previous_install_set_payload_id) {
        throw 'Previous M0.5 install-set identity does not match rollback state.'
    }
    try {
        & (Join-Path $PSScriptRoot 'deploy-m0-5.ps1') `
            -Mode Update `
            -InstallRoot $InstallRoot `
            -InstallSetPath $previousSet.root `
            -RestorePreviousGeneration `
            -SkipBuild `
            -SkipStartNow:$SkipStartNow `
            -PrepareOnly:$PrepareOnly `
            -NoElevationPrompt:$NoElevationPrompt
        exit 0
    }
    catch {
        [Console]::Error.WriteLine($_.Exception.ToString())
        exit 1
    }
}

$versionsRoot = [IO.Path]::GetFullPath(
    (Join-Path $InstallRoot 'versions')
).TrimEnd('\')
$previousVersion = [IO.Path]::GetFullPath($previousVersion).TrimEnd('\')
if (-not $previousVersion.StartsWith(
    $versionsRoot + '\',
    [StringComparison]::OrdinalIgnoreCase
)) {
    throw "Legacy rollback payload escapes the installed versions root: $previousVersion"
}
$legacyFiles = [ordered]@{
    dll = Join-Path $previousVersion 'ime_tip_windows.dll'
    tool = Join-Path $previousVersion 'cnime-tipctl.exe'
    lexicon = Join-Path $previousVersion 'system.lexicon'
    lexicon_manifest = Join-Path $previousVersion 'lexicon-source-manifest.json'
}
foreach ($file in $legacyFiles.Values) {
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) {
        throw "Legacy rollback payload is incomplete: $file"
    }
}
$hashChecks = @(
    @($legacyFiles.dll, [string]$state.previous_sha256),
    @($legacyFiles.tool, [string]$state.previous_tool_sha256),
    @($legacyFiles.lexicon, [string]$state.previous_lexicon_sha256),
    @($legacyFiles.lexicon_manifest, [string]$state.previous_lexicon_manifest_sha256)
)
foreach ($check in $hashChecks) {
    if ([string]::IsNullOrWhiteSpace([string]$check[1]) -or
        (Get-CnimeM05FileSha256 ([string]$check[0])) -ne [string]$check[1]) {
        throw "Legacy rollback payload hash is missing or changed: $($check[0])"
    }
}

$startupBefore = Get-CnimeM05UserModelHostStartup
$currentModelHost = [string]$state.current_model_host
$currentVersion = if (-not [string]::IsNullOrWhiteSpace($currentModelHost)) {
    Split-Path -Parent (Split-Path -Parent $currentModelHost)
} else {
    $null
}
if ($PrepareOnly) {
    $plan = [ordered]@{
        schema_version = 1
        status = 'prepared'
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        system_mutated = $false
        rollback_kind = 'legacy-m0-1-payload'
        install_root = $InstallRoot
        current_payload_id = [string]$state.current_payload_id
        previous_payload_id = [string]$state.previous_payload_id
        previous_version = $previousVersion
        startup_before = $startupBefore
    }
    Write-CnimeM05RollbackResult $plan
    $plan | ConvertTo-Json -Depth 8
    return
}

$stop = Stop-CnimeM05UserModelHost $currentModelHost
$startupRemoval = Remove-CnimeM05UserModelHostStartup
$engine = Join-Path $PSHOME 'pwsh.exe'
if (-not (Test-Path -LiteralPath $engine -PathType Leaf)) {
    $engine = Join-Path $PSHOME 'powershell.exe'
}
$arguments = @(
    '-NoProfile',
    '-ExecutionPolicy', 'Bypass',
    '-File', (ConvertTo-CnimeM05RollbackArgument (
        Join-Path $PSScriptRoot 'deploy-m0-1.ps1'
    )),
    '-Mode', 'Update',
    '-InstallRoot', (ConvertTo-CnimeM05RollbackArgument $InstallRoot),
    '-SourcePayloadDirectory', (ConvertTo-CnimeM05RollbackArgument $previousVersion),
    '-SkipBuild'
)
if ($NoElevationPrompt) {
    $arguments += '-NoElevationPrompt'
}
$process = Start-Process `
    -FilePath $engine `
    -ArgumentList ($arguments -join ' ') `
    -Wait `
    -PassThru
if ($process.ExitCode -eq 0) {
    Write-CnimeM05RollbackResult ([ordered]@{
        schema_version = 1
        status = 'succeeded'
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        rollback_kind = 'legacy-m0-1-payload'
        install_root = $InstallRoot
        restored_version = $previousVersion
        stopped_model_host = $stop
        startup_removal = $startupRemoval
    })
    Write-Host "Rolled back to deterministic legacy payload: $previousVersion"
    exit 0
}

$startupRestored = $false
$hostRestart = $null
try {
    Restore-CnimeM05UserModelHostStartup $startupBefore | Out-Null
    $startupRestored = $true
}
catch {
    Write-Warning "Could not restore model-host startup: $($_.Exception.Message)"
}
if ([bool]$stop.was_running -and
    -not [string]::IsNullOrWhiteSpace($currentVersion) -and
    (Test-Path -LiteralPath $currentVersion -PathType Container)) {
    try {
        $hostRestart = Start-CnimeM05UserModelHost $currentVersion
    }
    catch {
        Write-Warning "Could not restart the current model host: $($_.Exception.Message)"
    }
}
Write-CnimeM05RollbackResult ([ordered]@{
    schema_version = 1
    status = 'failed'
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
    rollback_kind = 'legacy-m0-1-payload'
    install_root = $InstallRoot
    child_exit_code = $process.ExitCode
    startup_restored = $startupRestored
    host_restart = $hostRestart
})
throw "Legacy M0.5 rollback failed with exit code $($process.ExitCode); current user-host restoration was attempted."
