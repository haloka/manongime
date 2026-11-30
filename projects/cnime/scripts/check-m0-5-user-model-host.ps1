[CmdletBinding()]
param(
    [string]$InstallSetPath,
    [string]$ArtifactsRoot
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\m0-5-user-model-host.ps1')

if ([string]::IsNullOrWhiteSpace($ArtifactsRoot)) {
    $ArtifactsRoot = Join-Path $projectRoot 'artifacts\m0-5'
}
if (-not [IO.Path]::IsPathFullyQualified($ArtifactsRoot)) {
    $ArtifactsRoot = Join-Path $projectRoot $ArtifactsRoot
}
$ArtifactsRoot = [IO.Path]::GetFullPath($ArtifactsRoot).TrimEnd('\')
New-Item -ItemType Directory -Path $ArtifactsRoot -Force | Out-Null

if ([string]::IsNullOrWhiteSpace($InstallSetPath)) {
    $built = & (Join-Path $PSScriptRoot 'build-m0-5-install-set.ps1') -SkipBuild |
        ConvertFrom-Json
    if (-not [bool]$built.passed) {
        throw 'M0.5 install-set build/reuse did not pass.'
    }
    $InstallSetPath = [string]$built.package_directory
}
if (-not [IO.Path]::IsPathFullyQualified($InstallSetPath)) {
    $InstallSetPath = Join-Path $projectRoot $InstallSetPath
}
$installSet = Get-CnimeM05ValidatedInstallSet $InstallSetPath

$evidenceDirectory = Join-Path $ArtifactsRoot (
    [DateTime]::Now.ToString('yyyyMMdd-HHmmss') + '-user-model-host'
)
$testEndpointScope = 'm05-user-model-' + [Guid]::NewGuid().ToString('N')
New-Item -ItemType Directory -Path $evidenceDirectory | Out-Null
$sandbox = Join-Path $evidenceDirectory 'sandbox'
$versionWithSpaces = Join-Path $sandbox 'versions\installed version with spaces'
$logsWithSpaces = Join-Path $sandbox 'logs with spaces'
New-Item -ItemType Directory -Path $sandbox | Out-Null

function Get-InstalledTipIdentity {
    $statePath = Join-Path $env:ProgramFiles 'MaNongIme\install-state.json'
    if (-not (Test-Path -LiteralPath $statePath -PathType Leaf)) {
        return $null
    }
    $state = Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
    $dll = [string]$state.current_dll
    if ([string]::IsNullOrWhiteSpace($dll) -or
        -not (Test-Path -LiteralPath $dll -PathType Leaf)) {
        return $null
    }
    return [ordered]@{
        path = [IO.Path]::GetFullPath($dll)
        bytes = (Get-Item -LiteralPath $dll).Length
        sha256 = Get-CnimeM05FileSha256 $dll
    }
}

$tests = [System.Collections.Generic.List[object]]::new()
function Add-Test(
    [string]$Name,
    [bool]$Passed,
    [object]$Detail
) {
    $script:tests.Add([ordered]@{
        name = $Name
        passed = $Passed
        detail = $Detail
    })
    if (-not $Passed) {
        throw "M0.5 user-model-host check failed: $Name"
    }
}

$startupBefore = Get-CnimeM05UserModelHostStartup
$tipBefore = Get-InstalledTipIdentity
$testHostPath = Join-Path $versionWithSpaces 'model-runtime\ime-host-windows.exe'
$hostProcessesBefore = @(Get-CnimeM05OwnedModelHostProcesses $testHostPath)
$start = $null
$stop = $null
$failure = $null
try {
    Add-Test 'no_preexisting_test_model_host' (
        $hostProcessesBefore.Count -eq 0
    ) $hostProcessesBefore
    Copy-CnimeM05InstallSet $installSet $versionWithSpaces
    $copied = Get-CnimeM05ValidatedInstallSet $versionWithSpaces
    Add-Test 'space_path_copy_validates' (
        [string]$copied.payload_id -eq [string]$installSet.payload_id
    ) $copied.root
    $sandboxEngine = Set-CnimeM071EngineCurrent `
        -InstallRoot $sandbox `
        -VersionDirectory $copied.root
    Add-Test 'space_path_engine_current_validates' (
        [string]$sandboxEngine.generation_id -eq [string]$copied.payload_id
    ) $sandboxEngine.manifest_path

    $startupCommand = New-CnimeM05UserModelHostStartupCommand $copied.root
    # A console program in the logon task is an empty window at every logon (docs/148).
    $launcherProgram = if ($startupCommand.standalone_launcher) {
        [string]$startupCommand.launcher_source
    } else {
        [string]$startupCommand.execute
    }
    Add-Test 'startup_runs_the_windowless_launcher' (
        [IO.Path]::GetFileName([string]$startupCommand.execute) -eq 'MaNongImeLauncher.exe' -and
        (Test-CnimeM05WindowsGuiProgram $launcherProgram) -and
        $startupCommand.command -notmatch '(?i)powershell|-EncodedCommand'
    ) ([ordered]@{
        command = $startupCommand.command
        launcher_program = $launcherProgram
    })
    Add-Test 'console_programs_are_refused_for_the_logon_task' (
        -not (Test-CnimeM05WindowsGuiProgram (Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe')) -and
        -not (Test-CnimeM05WindowsGuiProgram $copied.model_host)
    ) $copied.model_host
    $hostFlag = ' --host ' + (ConvertTo-CnimeM05ProcessArgument $copied.model_host) + ' -- '
    Add-Test 'startup_names_the_host_only_without_an_own_launcher' (
        ($null -ne $copied.launcher -and -not $startupCommand.standalone_launcher -and
            $startupCommand.task_arguments -notlike '*--host*') -or
        ($null -eq $copied.launcher -and $startupCommand.standalone_launcher -and
            $startupCommand.task_arguments.Contains($hostFlag) -and
            (Test-CnimeM05LauncherNamesHost $launcherProgram))
    ) ([ordered]@{
        install_set_launcher = $copied.launcher
        task_arguments = $startupCommand.task_arguments
    })
    Add-Test 'scheduled_startup_restarts_failed_task_three_times' (
        [int]$startupCommand.task_restart_count -eq 3 -and
        [string]$startupCommand.task_restart_interval -eq 'PT1M'
    ) ([ordered]@{
        restart_count = [int]$startupCommand.task_restart_count
        restart_interval = [string]$startupCommand.task_restart_interval
    })
    Add-Test 'startup_command_contains_absolute_space_paths' (
        $startupCommand.task_arguments.Contains([string]$sandboxEngine.manifest_path) -and
        $startupCommand.task_arguments.Contains([string]$startupCommand.stdout) -and
        (-not $startupCommand.standalone_launcher -or
            $startupCommand.task_arguments.Contains('"' + $copied.model_host + '"'))
    ) $startupCommand.task_arguments

    $start = Start-CnimeM05UserModelHost `
        -VersionDirectory $copied.root `
        -StartupTimeoutMilliseconds 3000 `
        -LogRoot $logsWithSpaces `
        -TestEndpointScope $testEndpointScope `
        -TestStateRoot (Join-Path $sandbox 'state')
    Add-Test 'host_reports_ready_from_space_path' (
        [bool]$start.started -and
        [string]$start.ready_line -like (
            'ready pipe=*mode=persistent*pipe_instance_limit=255*connection_model=shared-per-tip-process*capabilities=31*' +
            "engine_generation=$($copied.payload_id)*"
        )
    ) $start

    $stop = Stop-CnimeM05UserModelHost `
        -ModelHostPath $copied.model_host `
        -TimeoutMilliseconds 3000 `
        -TestEndpointScope $testEndpointScope
    Add-Test 'host_gracefully_stops_by_protocol' (
        [bool]$stop.stopped -and
        (@($stop.output) -join "`n") -like 'status=shutdown_requested server_pid=*'
    ) $stop
    $residueDeadline = [DateTime]::UtcNow.AddSeconds(3)
    do {
        $ownedResidue = @(Get-CnimeM05OwnedModelHostProcesses $copied.model_host)
        if ($ownedResidue.Count -eq 0) {
            break
        }
        Start-Sleep -Milliseconds 50
    } while ([DateTime]::UtcNow -lt $residueDeadline)
    Add-Test 'exact_test_host_has_no_residue' (
        $ownedResidue.Count -eq 0
    ) $copied.model_host
}
catch {
    $failure = $_
}
finally {
    if ($null -ne $start -and
        @(Get-CnimeM05OwnedModelHostProcesses $start.host).Count -gt 0) {
        try {
            Stop-CnimeM05UserModelHost `
                -ModelHostPath $start.host `
                -TimeoutMilliseconds 3000 `
                -TestEndpointScope $testEndpointScope |
                Out-Null
        }
        catch {
            if ($null -eq $failure) {
                $failure = $_
            }
        }
    }
    $isolatedResidue = if ($null -ne $start) {
        @(Get-CnimeM05OwnedModelHostProcesses $start.host)
    } else {
        @()
    }
    if ($isolatedResidue.Count -gt 0) {
        $sandboxRoot = [IO.Path]::GetFullPath($sandbox).TrimEnd('\') + '\'
        foreach ($process in $isolatedResidue) {
            $processPath = [IO.Path]::GetFullPath([string]$process.Path)
            if (-not $processPath.StartsWith(
                $sandboxRoot,
                [StringComparison]::OrdinalIgnoreCase
            )) {
                throw "Refusing to terminate model host outside test sandbox: $processPath"
            }
            Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
        }
        if ($null -eq $failure) {
            $failure = [pscustomobject]@{
                Exception = [InvalidOperationException]::new(
                    'Isolated model host required forced cleanup after graceful shutdown failed.'
                )
            }
        }
    }
}

$startupAfter = Get-CnimeM05UserModelHostStartup
$tipAfter = Get-InstalledTipIdentity
if ($null -eq $failure) {
    try {
        Add-Test 'startup_registration_was_not_changed' (
            ($startupBefore | ConvertTo-Json -Compress) -eq
            ($startupAfter | ConvertTo-Json -Compress)
        ) ([ordered]@{
            before = $startupBefore
            after = $startupAfter
        })
        Add-Test 'installed_tip_was_not_changed' (
            ($tipBefore | ConvertTo-Json -Compress) -eq
            ($tipAfter | ConvertTo-Json -Compress)
        ) ([ordered]@{
            before = $tipBefore
            after = $tipAfter
        })
    }
    catch {
        $failure = $_
    }
}

$resultPath = Join-Path $evidenceDirectory 'result.json'
$result = [ordered]@{
    schema_version = 1
    check = 'cnime-m0-5-user-model-host'
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
    install_set_payload_id = [string]$installSet.payload_id
    test_count = $tests.Count
    tests = @($tests)
    startup_before = $startupBefore
    startup_after = $startupAfter
    installed_tip_before = $tipBefore
    installed_tip_after = $tipAfter
    sandbox_cleaned = $false
    error = if ($null -ne $failure) {
        [string]$failure.Exception.Message
    } else {
        $null
    }
    passed = $null -eq $failure
}

$sandboxFull = [IO.Path]::GetFullPath($sandbox)
$evidenceFull = [IO.Path]::GetFullPath($evidenceDirectory).TrimEnd('\') + '\'
if (-not $sandboxFull.StartsWith(
    $evidenceFull,
    [StringComparison]::OrdinalIgnoreCase
)) {
    throw "Refusing to clean sandbox outside evidence directory: $sandboxFull"
}
if (Test-Path -LiteralPath $sandboxFull -PathType Container) {
    Remove-Item -LiteralPath $sandboxFull -Recurse -Force
}
$result.sandbox_cleaned = -not (Test-Path -LiteralPath $sandboxFull)
if (-not $result.sandbox_cleaned -and $null -eq $failure) {
    $result.passed = $false
    $result.error = 'User-model-host sandbox cleanup failed.'
}
$result | ConvertTo-Json -Depth 12 |
    Set-Content -LiteralPath $resultPath -Encoding utf8
$result | ConvertTo-Json -Depth 12
if (-not [bool]$result.passed) {
    exit 1
}
