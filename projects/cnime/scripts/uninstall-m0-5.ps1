[CmdletBinding()]
param(
    [string]$InstallRoot = (Join-Path $env:ProgramFiles 'MaNongIme'),
    [switch]$RegistrationOnly,
    [switch]$PrepareOnly,
    [switch]$NoElevationPrompt
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\m0-5-user-model-host.ps1')

function ConvertTo-CnimeM05UninstallArgument([string]$Value) {
    return '"' + $Value.Replace('"', '\"') + '"'
}

function Write-CnimeM05UninstallResult([object]$Value) {
    $path = Join-Path $projectRoot 'artifacts\m0-5\uninstall-last.json'
    $parent = Split-Path -Parent $path
    New-Item -ItemType Directory -Path $parent -Force | Out-Null
    $temporary = Join-Path $parent (
        '.uninstall-last.tmp-' + [Guid]::NewGuid().ToString('N')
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
$state = if (Test-Path -LiteralPath $statePath -PathType Leaf) {
    Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
} else {
    $null
}
$modelHost = if ($null -ne $state) {
    [string]$state.current_model_host
} else {
    $null
}
$versionDirectory = if (-not [string]::IsNullOrWhiteSpace($modelHost)) {
    Split-Path -Parent (Split-Path -Parent $modelHost)
} else {
    $null
}
$startupBefore = Get-CnimeM05UserModelHostStartup

if ($PrepareOnly) {
    $plan = [ordered]@{
        schema_version = 1
        status = 'prepared'
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        system_mutated = $false
        install_root = $InstallRoot
        registration_only = [bool]$RegistrationOnly
        current_payload_id = if ($null -ne $state) {
            [string]$state.current_payload_id
        } else {
            $null
        }
        current_model_host = $modelHost
        startup_before = $startupBefore
        next_actions = @(
            'Request graceful shutdown only from the exact installed model host.',
            'Remove the invoking user model-host Run value.',
            'Run the existing TSF uninstall transaction in a child process.',
            'Restore startup and the previous host if uninstall fails before reaching pending cleanup.'
        )
    }
    Write-CnimeM05UninstallResult $plan
    $plan | ConvertTo-Json -Depth 8
    return
}

$stop = Stop-CnimeM05UserModelHost $modelHost
$startupRemoval = Remove-CnimeM05UserModelHostStartup

$engine = Join-Path $PSHOME 'pwsh.exe'
if (-not (Test-Path -LiteralPath $engine -PathType Leaf)) {
    $engine = Join-Path $PSHOME 'powershell.exe'
}
$argumentParts = [System.Collections.Generic.List[string]]::new()
@(
    '-NoProfile',
    '-ExecutionPolicy', 'Bypass',
    '-File', (ConvertTo-CnimeM05UninstallArgument (
        Join-Path $PSScriptRoot 'uninstall-m0-1.ps1'
    )),
    '-InstallRoot', (ConvertTo-CnimeM05UninstallArgument $InstallRoot)
) | ForEach-Object { $argumentParts.Add($_) }
if ($RegistrationOnly) {
    $argumentParts.Add('-RegistrationOnly')
}
if ($NoElevationPrompt) {
    $argumentParts.Add('-NoElevationPrompt')
}

$process = Start-Process `
    -FilePath $engine `
    -ArgumentList ($argumentParts -join ' ') `
    -Wait `
    -PassThru
if ($process.ExitCode -eq 0) {
    # The startup is gone for good, and with it any launcher copy it ran (docs/148).
    $launchersRemoved = @(Remove-CnimeM05UnusedStandaloneLaunchers (Get-CnimeM05UserDataDirectory $InstallRoot) $null)
    Write-CnimeM05UninstallResult ([ordered]@{
        schema_version = 1
        status = 'succeeded'
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        install_root = $InstallRoot
        registration_only = [bool]$RegistrationOnly
        stopped_model_host = $stop
        startup_removal = $startupRemoval
        launchers_removed = $launchersRemoved
    })
    Write-Host 'M0.5 development uninstall completed without an active model host or startup entry.'
    exit 0
}
if ($process.ExitCode -eq 3) {
    Write-CnimeM05UninstallResult ([ordered]@{
        schema_version = 1
        status = 'pending'
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        install_root = $InstallRoot
        registration_only = [bool]$RegistrationOnly
        stopped_model_host = $stop
        startup_removal = $startupRemoval
        child_exit_code = 3
        action = 'Close hosts still loading the TIP and rerun uninstall-m0-5.ps1.'
    })
    Write-Warning 'TSF is unregistered, but loaded files remain pending cleanup. Startup was not restored.'
    exit 3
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
    -not [string]::IsNullOrWhiteSpace($versionDirectory) -and
    (Test-Path -LiteralPath $versionDirectory -PathType Container)) {
    try {
        $hostRestart = Start-CnimeM05UserModelHost $versionDirectory
    }
    catch {
        Write-Warning "Could not restart the previous model host: $($_.Exception.Message)"
    }
}
Write-CnimeM05UninstallResult ([ordered]@{
    schema_version = 1
    status = 'failed'
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
    install_root = $InstallRoot
    registration_only = [bool]$RegistrationOnly
    child_exit_code = $process.ExitCode
    startup_restored = $startupRestored
    host_restart = $hostRestart
})
throw "M0.5 uninstall failed with exit code $($process.ExitCode); previous user-host state restoration was attempted."
