[CmdletBinding()]
param(
    [string]$InstallRoot = (Join-Path $env:ProgramFiles 'MaNongIme'),
    [int]$StartupTimeoutMilliseconds = 60000,
    [switch]$PrepareOnly
)

# Re-registers the invoking user's logon task so that it runs the launcher (docs/148). A task
# registered before then may run Windows PowerShell, whose console window Windows Terminal keeps
# open, empty, for as long as the host runs. Nothing is elevated and only this user's task and
# host change; the installed files stay as they are.
$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\m0-5-user-model-host.ps1')

function Write-CnimeM05RepairResult([object]$Value) {
    $path = Join-Path $projectRoot 'artifacts\m0-5\repair-startup-last.json'
    New-Item -ItemType Directory -Path (Split-Path -Parent $path) -Force | Out-Null
    $Value | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $path -Encoding utf8
    $Value | ConvertTo-Json -Depth 10
}

# The program, arguments, and (for the old wrapper) the decoded script, as one searchable text.
function Get-CnimeM05StartupText($Startup) {
    $text = [string]$Startup.task_execute + ' ' + [string]$Startup.task_arguments + ' ' + [string]$Startup.command
    $encoded = [regex]::Match($text, '-EncodedCommand\s+([A-Za-z0-9+/=]+)')
    if ($encoded.Success) {
        $text += ' ' + [Text.Encoding]::Unicode.GetString([Convert]::FromBase64String($encoded.Groups[1].Value))
    }
    return $text
}

$InstallRoot = [IO.Path]::GetFullPath($InstallRoot).TrimEnd('\')
$statePath = Join-Path $InstallRoot 'install-state.json'
if (-not (Test-Path -LiteralPath $statePath -PathType Leaf)) {
    throw "Nothing is installed at $InstallRoot."
}
$state = Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
$modelHost = [string]$state.current_model_host
if ([string]::IsNullOrWhiteSpace($modelHost)) {
    throw "The installation at $InstallRoot records no model host."
}
$versionDirectory = Split-Path -Parent (Split-Path -Parent $modelHost)
$startupBefore = Get-CnimeM05UserModelHostStartup
# Only a startup that already belongs to this installation is changed, never another root's.
if (-not $startupBefore.present -or
    (Get-CnimeM05StartupText $startupBefore).IndexOf($InstallRoot + '\', [StringComparison]::OrdinalIgnoreCase) -lt 0) {
    throw "The model-host logon task does not start the host installed at $InstallRoot; deploy instead of repairing."
}
$windowlessBefore = $startupBefore.scheduled_present -and -not $startupBefore.run_present -and
    (Test-CnimeM05WindowsGuiProgram $startupBefore.task_execute)
$command = New-CnimeM05UserModelHostStartupCommand $versionDirectory

$plan = [ordered]@{
    schema_version = 1
    status = if ($windowlessBefore) { 'already-windowless' } else { 'prepared' }
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
    install_root = $InstallRoot
    version_directory = $versionDirectory
    startup_before = $startupBefore
    console_program_before = -not $windowlessBefore
    task_execute_after = [string]$command.execute
    task_arguments_after = [string]$command.task_arguments
    standalone_launcher = [bool]$command.standalone_launcher
}
if ($windowlessBefore -or $PrepareOnly) {
    if (-not $windowlessBefore) { $plan.system_mutated = $false }
    Write-CnimeM05RepairResult $plan
    return
}

# A graceful shutdown lets the old wrapper exit by itself (closing its window) with the host's
# exit code, so the task's restart-on-failure does not start it again.
$stop = Stop-CnimeM05UserModelHost ([string]$command.launch.host)
$deadline = [DateTime]::UtcNow.AddSeconds(15)
while ((Get-CnimeM05UserModelHostScheduledStartup).state -eq 'Running' -and [DateTime]::UtcNow -lt $deadline) {
    Start-Sleep -Milliseconds 100
}
$endedOldInstance = $false
if ((Get-CnimeM05UserModelHostScheduledStartup).state -eq 'Running') {
    Stop-ScheduledTask -TaskName $script:CnimeM05StartupTaskName -TaskPath $script:CnimeM05StartupTaskPath
    $endedOldInstance = $true
}

$startup = $null
$start = $null
try {
    $startup = Set-CnimeM05UserModelHostStartup $versionDirectory
    $start = Start-CnimeM05UserModelHost `
        -VersionDirectory $versionDirectory `
        -StartupTimeoutMilliseconds $StartupTimeoutMilliseconds
    if (-not (Test-CnimeM05WindowsGuiProgram ([string]$startup.task_execute))) {
        throw "The repaired logon task still starts a console program: $($startup.task_execute)"
    }
}
catch {
    $repairError = $_
    $restored = $false
    try {
        Restore-CnimeM05UserModelHostStartup $startupBefore | Out-Null
        $restored = $true
    }
    catch {
        Write-Warning "Could not restore the previous logon task: $($_.Exception.Message)"
    }
    if ([bool]$stop.was_running) {
        try {
            Start-CnimeM05UserModelHost -VersionDirectory $versionDirectory -StartupTimeoutMilliseconds $StartupTimeoutMilliseconds | Out-Null
        }
        catch {
            Write-Warning "Could not restart the model host: $($_.Exception.Message)"
        }
    }
    $plan.status = 'failed'
    $plan.startup_restored = $restored
    $plan.error = [string]$repairError.Exception.Message
    Write-CnimeM05RepairResult $plan | Out-Null
    throw $repairError
}

$plan.status = 'repaired'
$plan.stopped_model_host = $stop
$plan.ended_old_task_instance = $endedOldInstance
$plan.startup_after = $startup
$plan.start_now = $start
$plan.unused_launchers_removed = @(Remove-CnimeM05UnusedStandaloneLaunchers `
    ([string]$command.launch.data_root) `
    ([string]$startup.task_execute))
Write-CnimeM05RepairResult $plan
