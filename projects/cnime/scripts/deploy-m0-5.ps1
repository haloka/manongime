[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [ValidateSet('Install', 'Update')]
    [string]$Mode,

    [string]$InstallRoot = (Join-Path $env:ProgramFiles 'MaNongIme'),

    [string]$InstallSetPath,

    [string]$QualityEngineCurrent,

    [string]$AcceptedKnownFailureReport,

    [string]$KnownMeasurementExceptionPath,

    # The user requested ordinary latency overruns be recorded, not block installation.
    [ValidateSet('Strict','ReportOnly')][string]$LatencyPolicy = 'ReportOnly',

    [switch]$RestorePreviousGeneration,

    # Explicit latest-only deployments must not switch back on a failed update.
    [switch]$ForwardOnly,

    # The user may waive the pre-deployment quality gate for an update (2026-10-05: a Host that only
    # requests high QoS); the receipt records the waiver instead of a quality status.
    [switch]$SkipQualityGate,

    [switch]$SkipBuild,

    [switch]$SkipStartNow,

    [switch]$PrepareOnly,

    [switch]$NoElevationPrompt
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\m0-5-install-set.ps1')
. (Join-Path $PSScriptRoot 'lib\m0-5-user-model-host.ps1')
. (Join-Path $PSScriptRoot 'lib\m0-5-loaded-tip-hosts.ps1')
. (Join-Path $PSScriptRoot 'lib\m0-7-engine-current.ps1')
. (Join-Path $PSScriptRoot 'lib\input-config-compatibility.ps1')

function ConvertTo-CnimeM05DeployArgument([string]$Value) {
    return '"' + $Value.Replace('"', '\"') + '"'
}

function Read-CnimeM05LegacyInstallState([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        return $null
    }
    return Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json
}

function Write-CnimeM05DeployResult([object]$Value) {
    $path = Join-Path $projectRoot 'artifacts\m0-5\deploy-last.json'
    $parent = Split-Path -Parent $path
    New-Item -ItemType Directory -Path $parent -Force | Out-Null
    $temporary = Join-Path $parent (
        '.deploy-last.tmp-' + [Guid]::NewGuid().ToString('N')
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

if ([string]::IsNullOrWhiteSpace($InstallSetPath)) {
    $buildArguments = @{}
    if ($SkipBuild) {
        $buildArguments.SkipBuild = $true
    }
    $built = & (Join-Path $PSScriptRoot 'build-m0-5-install-set.ps1') @buildArguments |
        ConvertFrom-Json
    if (-not [bool]$built.passed) {
        throw 'M0.5 install-set build/reuse failed.'
    }
    $InstallSetPath = [string]$built.package_directory
}
if (-not [IO.Path]::IsPathFullyQualified($InstallSetPath)) {
    $InstallSetPath = Join-Path $projectRoot $InstallSetPath
}
$installSet = Get-CnimeM05ValidatedInstallSet $InstallSetPath
$InstallRoot = [IO.Path]::GetFullPath($InstallRoot).TrimEnd('\')
$statePath = Join-Path $InstallRoot 'install-state.json'
$stateBefore = Read-CnimeM05LegacyInstallState $statePath
if ($null -ne $stateBefore -and $stateBefore.retention_policy -eq 'latest-only') { $ForwardOnly = $true }
if ($RestorePreviousGeneration) {
    if ($ForwardOnly) { throw 'ForwardOnly cannot restore a previous generation.' }
    # A failed update must be able to restore its already installed predecessor.
    # This is bound to the actual retained generation, never an arbitrary new package.
    if ($Mode -ne 'Update' -or $null -eq $stateBefore -or
        $installSet.payload_id -ne $stateBefore.previous_install_set_payload_id -or
        $installSet.payload_id -ne $stateBefore.previous_engine_generation_id -or
        [IO.Path]::GetFullPath($installSet.root).TrimEnd('\') -ne
            [IO.Path]::GetFullPath((Split-Path -Parent $stateBefore.previous_dll)).TrimEnd('\')) {
        throw 'Rollback restore must name the validated, retained previous installed generation.'
    }
}
$startupBefore = Get-CnimeM05UserModelHostStartup
if ($PrepareOnly) {
    $plan = [ordered]@{
        schema_version = 1
        status = 'prepared'
        mode = $Mode
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        system_mutated = $false
        install_root = $InstallRoot
        version_directory = Join-Path (
            Join-Path $InstallRoot 'versions'
        ) ([string]$installSet.payload_id)
        install_set_path = [string]$installSet.root
        install_set_payload_id = [string]$installSet.payload_id
        model_payload_id = [string]$installSet.model_payload_id
        current_payload_id = if ($null -ne $stateBefore) {
            [string]$stateBefore.current_payload_id
        } else {
            $null
        }
        current_registered_dll = if ($null -ne $stateBefore) {
            [string]$stateBefore.current_dll
        } else {
            $null
        }
        startup_before = $startupBefore
        next_actions = @(
            'Stop the authenticated same-user/session CNIME model host through ShutdownRequest/ShutdownAck, even when it is an older version than install-state.',
            'Run the existing elevated TSF deployment transaction with this immutable install set.',
            'Verify the installed set and atomically switch engine-current.json.',
            'Update and trigger the invoking user logon task, remove the legacy oversized Run entry, and keep the task supervising the new host.',
            $(if ($ForwardOnly) { 'On failure, retain diagnostics and repair the new generation without restoring an older version.' } else { 'On pre-deployment failure, restore the previous host; on post-deployment host failure, retain raw TIP composition safety.' })
        )
    }
    Write-CnimeM05DeployResult $plan
    $plan | ConvertTo-Json -Depth 8
    return
}
# An install set without its own launcher starts its host through the launcher build (docs/148).
# It must exist and accept --host before anything on the machine changes.
if ($null -eq $installSet.launcher) {
    $standaloneLauncher = Get-CnimeM05StandaloneLauncherSource -Build:(-not $SkipBuild)
    if (-not (Test-CnimeM05LauncherNamesHost $standaloneLauncher)) {
        throw "The model-host launcher build does not accept --host; rerun without -SkipBuild: $standaloneLauncher"
    }
}
# Updates must check the actionable primary list and incremental latency before stopping the
# current service or launching the machine transaction. The historical reranked gate is separate.
if ($Mode -eq 'Update' -and -not $RestorePreviousGeneration -and -not $SkipQualityGate) {
    if ([string]::IsNullOrWhiteSpace($QualityEngineCurrent)) {
        $QualityEngineCurrent = Join-Path $InstallRoot 'engine-current.json'
    }
    $qualityEngine = Get-Content -LiteralPath $QualityEngineCurrent -Raw | ConvertFrom-Json
    if ($null -ne $installSet.quantity_syntax -and
        'model-runtime/quantity-syntax.json' -notin @($qualityEngine.files.PSObject.Properties.Name)) {
        throw 'Quantity syntax must be present in the quality engine manifest. Validate this package before deployment.'
    }
    foreach ($property in $qualityEngine.files.PSObject.Properties) {
        # The nested runtime manifest includes the replaced Host hash/payload ID. Its data
        # files are checked individually; install-set validation checks its launch contract.
        if ($property.Name -in @('candidate-skin.json','model-runtime/ime-host-windows.exe','model-runtime/model-package-manifest.json')) { continue }
        $packageFile = @($installSet.files | Where-Object path -eq $property.Name)
        if ($packageFile.Count -ne 1 -or [string]$packageFile[0].sha256 -ne [string]$property.Value.sha256) {
            throw "Quality engine data differs from the install set: $($property.Name). Validate using this package's isolated engine manifest."
        }
    }
    $quality = & (Join-Path $PSScriptRoot 'check-runtime-release-quality.ps1') `
        -HostPath (Join-Path $installSet.root 'model-runtime\ime-host-windows.exe') `
        -EngineCurrent $QualityEngineCurrent `
        -AcceptedKnownFailureReport $AcceptedKnownFailureReport `
        -KnownMeasurementExceptionPath $KnownMeasurementExceptionPath -LatencyPolicy $LatencyPolicy | ConvertFrom-Json
    if ($quality.installation_gate_status -ne 'passed' -and $quality.installation_authorized_with_known_failures -ne $true) {
        throw 'Primary candidate/latency quality gate did not pass.'
    }
}
$oldModelHost = if ($null -ne $stateBefore) {
    [string]$stateBefore.current_model_host
} else {
    $null
}
$oldVersion = if ($null -ne $stateBefore -and
    -not [string]::IsNullOrWhiteSpace([string]$stateBefore.current_model_host)) {
    Split-Path -Parent (Split-Path -Parent ([string]$stateBefore.current_model_host))
} else {
    $null
}
$stop = Stop-CnimeM05UserModelHost $oldModelHost

$engine = Join-Path $PSHOME 'pwsh.exe'
if (-not (Test-Path -LiteralPath $engine -PathType Leaf)) {
    $engine = Join-Path $PSHOME 'powershell.exe'
}
$argumentParts = [System.Collections.Generic.List[string]]::new()
@(
    '-NoProfile',
    '-ExecutionPolicy', 'Bypass',
    '-File', (ConvertTo-CnimeM05DeployArgument (
        Join-Path $PSScriptRoot 'deploy-m0-1.ps1'
    )),
    '-Mode', $Mode,
    '-InstallRoot', (ConvertTo-CnimeM05DeployArgument $InstallRoot),
    '-InstallSetPath', (ConvertTo-CnimeM05DeployArgument $installSet.root),
    '-SkipBuild'
) | ForEach-Object { $argumentParts.Add($_) }
if ($NoElevationPrompt) {
    $argumentParts.Add('-NoElevationPrompt')
}
if ($ForwardOnly) { $argumentParts.Add('-ForwardOnly') }

$deploymentProcess = $null
$configurationCompatibility = $null
try {
    if ($RestorePreviousGeneration) {
        $targetManifest = Get-Content -LiteralPath $installSet.model_manifest -Raw | ConvertFrom-Json
        $configurationCompatibility = Convert-CnimeConfigurationForPreviousHost `
            -Path (Join-Path $env:LOCALAPPDATA 'MaNongIme\input-config.json') `
            -SupportsPreferences ($targetManifest.management.preferences_schema -eq 1) `
            -ProtocolMinor $installSet.model_ipc_minor_max
    }
    $deploymentProcess = Start-Process `
        -FilePath $engine `
        -WindowStyle Hidden `
        -ArgumentList ($argumentParts -join ' ') `
        -Wait `
        -PassThru
    if ($deploymentProcess.ExitCode -ne 0) {
        throw "M0.5 machine/TIP deployment failed with exit code $($deploymentProcess.ExitCode)."
    }
}
catch {
    $deploymentError = $_
    Restore-CnimeConfigurationAfterFailedRollback $configurationCompatibility
    if (-not $ForwardOnly -and [bool]$stop.was_running -and
        -not [string]::IsNullOrWhiteSpace($oldVersion) -and
        (Test-Path -LiteralPath $oldVersion -PathType Container)) {
        try {
            Start-CnimeM05UserModelHost $oldVersion | Out-Null
        }
        catch {
            Write-Warning "Could not restart the previous model host: $($_.Exception.Message)"
        }
    }
    Write-CnimeM05DeployResult ([ordered]@{
        schema_version = 1
        status = 'failed'
        mode = $Mode
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        install_root = $InstallRoot
        install_set_payload_id = [string]$installSet.payload_id
        stopped_previous_host = $stop
        error = [string]$deploymentError.Exception.Message
    })
    throw $deploymentError
}

$stateAfter = $null
$installedSet = $null
$startup = $null
$start = $null
$engineCurrent = $null
try {
    $stateAfter = Read-CnimeM05LegacyInstallState $statePath
    if ($null -eq $stateAfter -or
        [string]$stateAfter.current_install_set_payload_id -ne [string]$installSet.payload_id -or
        [string]$stateAfter.current_engine_generation_id -ne [string]$installSet.payload_id -or
        [string]::IsNullOrWhiteSpace([string]$stateAfter.current_engine_manifest) -or
        [string]::IsNullOrWhiteSpace([string]$stateAfter.current_model_host) -or
        (-not [string]::IsNullOrWhiteSpace([string]$installSet.model_manifest) -and
            [string]::IsNullOrWhiteSpace([string]$stateAfter.current_model_manifest))) {
        throw 'M0.5 deployment returned success, but the installed state is incomplete.'
    }
    $installedVersion = Split-Path -Parent ([string]$stateAfter.current_dll)
    $installedSet = Get-CnimeM05ValidatedInstallSet $installedVersion
    if ([string]$installedSet.payload_id -ne [string]$installSet.payload_id) {
        throw 'Installed M0.5 payload does not match the requested install set.'
    }
    $engineCurrent = Get-CnimeM071ValidatedEngineCurrent `
        $InstallRoot `
        ([string]$stateAfter.current_engine_manifest)
    if ([string]$engineCurrent.generation_id -ne [string]$installedSet.payload_id) {
        throw 'Installed engine-current manifest does not select the requested generation.'
    }

    $startup = Set-CnimeM05UserModelHostStartup $installedVersion
    $start = if ($SkipStartNow) {
        [pscustomobject]@{
            started = $false
            already_running = $false
            skipped = $true
        }
    }
    else {
        Start-CnimeM05UserModelHost $installedVersion
    }
}
catch {
    $postDeploymentError = $_
    Restore-CnimeConfigurationAfterFailedRollback $configurationCompatibility
    $startupRestored = $false
    $previousHostRestart = $null
    try {
        if (-not $ForwardOnly) {
            Restore-CnimeM05UserModelHostStartup $startupBefore | Out-Null
            $startupRestored = $true
        }
    }
    catch {
        Write-Warning "Could not restore the previous startup entry: $($_.Exception.Message)"
    }
    if (-not $ForwardOnly -and [bool]$stop.was_running -and
        -not [string]::IsNullOrWhiteSpace($oldVersion) -and
        (Test-Path -LiteralPath $oldVersion -PathType Container)) {
        try {
            $previousHostRestart = Start-CnimeM05UserModelHost $oldVersion
        }
        catch {
            Write-Warning "Could not restart the previous model host: $($_.Exception.Message)"
        }
    }
    Write-CnimeM05DeployResult ([ordered]@{
        schema_version = 1
        status = 'degraded'
        mode = $Mode
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        install_root = $InstallRoot
        install_set_payload_id = [string]$installSet.payload_id
        machine_deployment_succeeded = $true
        raw_tip_composition_safety_available = $true
        stopped_previous_host = $stop
        startup_restored = $startupRestored
        previous_host_restart = $previousHostRestart
        error = [string]$postDeploymentError.Exception.Message
    })
    throw $postDeploymentError
}

$loadedTipHosts = Get-CnimeM05LoadedTipHostScan ([string]$stateAfter.current_dll)
# Nothing restores the earlier task from here on, so launcher copies it may have named can go.
$unusedLaunchersRemoved = @(Remove-CnimeM05UnusedStandaloneLaunchers `
    (Get-CnimeM05UserDataDirectory $InstallRoot) `
    ([string]$startup.task_execute))
Write-CnimeM05DeployResult ([ordered]@{
    schema_version = 1
    status = 'succeeded'
    mode = $Mode
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
    install_root = $InstallRoot
    install_set_payload_id = [string]$installedSet.payload_id
    model_payload_id = [string]$installedSet.model_payload_id
    registered_dll = [string]$stateAfter.current_dll
    model_host = [string]$stateAfter.current_model_host
    model_manifest = [string]$stateAfter.current_model_manifest
    engine_manifest = [string]$engineCurrent.manifest_path
    engine_generation_id = [string]$engineCurrent.generation_id
    forward_only = [bool]$ForwardOnly
    previous_engine_generation_id = [string]$engineCurrent.previous_generation_id
    quality_status = if ($null -ne $quality) { $quality.status } elseif ($SkipQualityGate) { 'skipped-by-user' } else { 'rollback-not-remeasured' }
    latency_policy = $LatencyPolicy
    accepted_known_failure_report_sha256 = if ($null -ne $quality) { $quality.accepted_known_failure_report_sha256 } else { $null }
    known_measurement_exception_sha256 = if ($null -ne $quality) { $quality.known_measurement_exception_sha256 } else { $null }
    stopped_previous_host = $stop
    startup = $startup
    start_now = $start
    unused_launchers_removed = $unusedLaunchersRemoved
    loaded_tip_hosts = $loadedTipHosts
})

Write-Host "$Mode M0.5 development deployment completed."
Write-Host "Install-set payload: $($installedSet.payload_id)"
Write-Host "Model payload: $($installedSet.model_payload_id)"
Write-Host "Engine generation: $($engineCurrent.generation_id)"
Write-Host "Registered DLL: $($stateAfter.current_dll)"
Write-Host "Per-user model-host startup: $($startup.name)"
if ($SkipStartNow) {
    Write-Host 'Model-host immediate start was explicitly skipped.'
}
else {
    Write-Host "Model-host PID: $($start.process_id)"
}
foreach ($hostEntry in @($loadedTipHosts.stale_hosts)) {
    Write-Warning (
        "{0} (PID {1}) is still using an older CNIME TIP. Save work, fully exit that app, and reopen it. Loaded DLL: {2}" -f
        $hostEntry.process_name,
        $hostEntry.process_id,
        $hostEntry.loaded_dll
    )
}
if ($loadedTipHosts.scan_error_count -gt 0) {
    Write-Host (
        "TIP module scan could not inspect {0} protected process(es); deployment remains successful." -f
        $loadedTipHosts.scan_error_count
    )
}
