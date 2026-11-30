[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$InstallSetPath,
    # A launcher outside the install set, which names the host with --host (docs/148).
    [string]$LauncherPath,
    [string]$OutputRoot = (
        Join-Path $PSScriptRoot ('..\artifacts\launcher-check\' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
    ),
    [int]$ReadyTimeoutSeconds = 60
)

# Runs the logon-task launcher (docs/124) against the real host in an isolated install root,
# endpoint scope, and state directory, so the user's running input method is not touched.
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'lib\m0-5-user-model-host.ps1')

$set = Get-CnimeM05ValidatedInstallSet $InstallSetPath
$standalone = -not [string]::IsNullOrWhiteSpace($LauncherPath)
if ($null -eq $set.launcher -and -not $standalone) { throw 'The install set has no MaNongImeLauncher.exe; pass -LauncherPath.' }
$OutputRoot = [IO.Path]::GetFullPath($OutputRoot)
if (Test-Path -LiteralPath $OutputRoot) { throw 'Choose a new output directory.' }
$root = Join-Path $OutputRoot 'install-root'
$version = Join-Path $root "versions\$($set.payload_id)"
# Hard links keep the isolated copy cheap; validation still hashes every file.
foreach ($relative in @($set.files | ForEach-Object path) + 'install-set-manifest.json') {
    $target = Join-Path $version $relative.Replace('/', '\')
    New-Item -ItemType Directory -Path (Split-Path -Parent $target) -Force | Out-Null
    New-Item -ItemType HardLink -Path $target -Target (Join-Path $set.root $relative.Replace('/', '\')) | Out-Null
}
Set-CnimeM071EngineCurrent $root $version $null | Out-Null
$launch = Get-CnimeM05ModelHostLaunch $version
$launcher = if ($standalone) { [IO.Path]::GetFullPath($LauncherPath) } else { $launch.version.launcher }
$hostPath = $launch.host
$hostFlag = if ($standalone) { @('--host', $hostPath) } else { @() }
$scope = 'launcher-check-' + [Guid]::NewGuid().ToString('N').Substring(0, 12)
$state = Join-Path $OutputRoot 'state'
$logs = Join-Path $OutputRoot 'logs'
New-Item -ItemType Directory -Path $state | Out-Null
$overrides = @{
    '--user-data-store' = Join-Path $state 'user-data.dpapi'
    '--daily-use-log' = Join-Path $state 'daily-use-observations.dpapi'
    '--input-config' = Join-Path $state 'input-config.json'
}
# The host allows one supervisor per session and the user's own is running, so the check starts
# the worker directly; the launcher treats both the same.
$hostArguments = [System.Collections.Generic.List[string]]::new()
for ($index = 0; $index -lt $launch.arguments.Count; $index += 1) {
    if ([string]$launch.arguments[$index] -eq '--supervise') { $index += 1; continue }
    $hostArguments.Add([string]$launch.arguments[$index])
}
$hostArguments = @($hostArguments)
for ($index = 0; $index -lt $hostArguments.Count - 1; $index += 1) {
    if ($overrides.ContainsKey([string]$hostArguments[$index])) {
        $hostArguments[$index + 1] = $overrides[[string]$hostArguments[$index]]
        $index += 1
    }
}
$hostArguments += @('--test-endpoint-scope', $scope)
$stdout = Join-Path $logs 'model-host.stdout.log'
$stderr = Join-Path $logs 'model-host.stderr.log'
function Join-LauncherArguments([string[]]$Values) {
    return @($Values | ForEach-Object { ConvertTo-CnimeM05ProcessArgument $_ }) -join ' '
}
$line = Join-LauncherArguments (@('--stdout', $stdout, '--stderr', $stderr) + $hostFlag + @('--') + $hostArguments)
$checks = [ordered]@{}
$first = $null
$second = $null
try {
    $first = Start-Process -FilePath $launcher -ArgumentList $line -WorkingDirectory (Split-Path -Parent $launcher) -PassThru
    $deadline = [DateTime]::UtcNow.AddSeconds($ReadyTimeoutSeconds)
    $ready = $null
    while ([DateTime]::UtcNow -lt $deadline -and -not $first.HasExited) {
        Start-Sleep -Milliseconds 200
        if (Test-Path -LiteralPath $stdout) {
            $ready = @(Get-Content -LiteralPath $stdout | Where-Object { $_ -like 'ready pipe=*' }) | Select-Object -First 1
            if ($ready) { break }
        }
    }
    $hosts = @(Get-CnimeM05OwnedModelHostProcesses $hostPath)
    $checks.host_ready = [bool]$ready
    $checks.ready_line = $ready
    $checks.host_processes = $hosts.Count
    $checks.launcher_waits_for_host = -not $first.HasExited
    $hostParents = @($hosts | ForEach-Object {
        (Get-CimInstance Win32_Process -Filter "ProcessId=$($_.Id)").ParentProcessId
    })
    $checks.host_started_by_launcher = $first.Id -in $hostParents

    # A second start, as the task's restart or an installer would do, supervises the same host.
    $second = Start-Process -FilePath $launcher -ArgumentList $line -WorkingDirectory (Split-Path -Parent $launcher) -PassThru
    Start-Sleep -Seconds 3
    $checks.second_launcher_waits = -not $second.HasExited
    $checks.second_start_reused_host = @(Get-CnimeM05OwnedModelHostProcesses $hostPath).Count -eq $hosts.Count

    $shutdown = @(& $hostPath --shutdown-existing true --accept-timeout-ms 500 --io-timeout-ms 500 --test-endpoint-scope $scope 2>&1)
    $checks.shutdown_exit_code = $LASTEXITCODE
    $checks.both_launchers_exited = $first.WaitForExit(15000) -and $second.WaitForExit(15000)
    $checks.first_exit_code = if ($first.HasExited) { $first.ExitCode } else { $null }
    $checks.second_exit_code = if ($second.HasExited) { $second.ExitCode } else { $null }
    $checks.hosts_after_shutdown = @(Get-CnimeM05OwnedModelHostProcesses $hostPath).Count

    # A host that fails at startup returns its own exit code through the launcher.
    $badLine = Join-LauncherArguments (@('--stdout', (Join-Path $logs 'bad.stdout.log'), '--stderr', (Join-Path $logs 'bad.stderr.log')) + $hostFlag + @('--',
        '--persistent', 'true', '--engine-current', (Join-Path $state 'missing-engine-current.json'), '--test-endpoint-scope', ($scope + '-bad')))
    $bad = Start-Process -FilePath $launcher -ArgumentList $badLine -PassThru
    $badHost = Start-Process -FilePath $hostPath -ArgumentList ($badLine -replace '^.*? -- ', '') -PassThru -WindowStyle Hidden
    $invalid = Start-Process -FilePath $launcher -ArgumentList '--stdout relative.log --' -PassThru
    foreach ($process in @($bad, $badHost, $invalid)) {
        if (-not $process.WaitForExit(30000)) { $process.Kill(); throw "A failure-path process did not exit: $($process.Id)" }
    }
    $checks.failed_host_exit_code = $bad.ExitCode
    $checks.failed_host_direct_exit_code = $badHost.ExitCode
    $checks.invalid_arguments_exit_code = $invalid.ExitCode
    # --host accepts only a model host, never another program (docs/148).
    $notHost = Start-Process -FilePath $launcher -PassThru -ArgumentList (Join-LauncherArguments @(
        '--stdout', (Join-Path $logs 'not-host.stdout.log'), '--stderr', (Join-Path $logs 'not-host.stderr.log'),
        '--host', (Join-Path $env:SystemRoot 'System32\cmd.exe'), '--'))
    if (-not $notHost.WaitForExit(30000)) { $notHost.Kill(); throw 'The launcher did not refuse a host that is not a model host.' }
    $checks.not_a_host_exit_code = $notHost.ExitCode
    $checks.not_a_host_logged = Test-Path -LiteralPath (Join-Path $logs 'not-host.stderr.log')
    $checks.launcher_is_windows_program = Test-CnimeM05WindowsGuiProgram $launcher
}
finally {
    foreach ($process in @($first, $second)) {
        if ($null -ne $process -and -not $process.HasExited) { $process.Kill() }
    }
    foreach ($leftover in @(Get-CnimeM05OwnedModelHostProcesses $hostPath)) { $leftover.Kill() }
}
$passed = $checks.host_ready -and $checks.host_processes -ge 1 -and $checks.launcher_waits_for_host -and
    $checks.host_started_by_launcher -and $checks.second_launcher_waits -and $checks.second_start_reused_host -and
    $checks.shutdown_exit_code -eq 0 -and $checks.both_launchers_exited -and
    $checks.first_exit_code -eq $checks.second_exit_code -and $checks.hosts_after_shutdown -eq 0 -and
    $checks.failed_host_exit_code -ne 0 -and $checks.failed_host_exit_code -eq $checks.failed_host_direct_exit_code -and
    $checks.invalid_arguments_exit_code -eq 2 -and
    $checks.not_a_host_exit_code -eq 2 -and -not $checks.not_a_host_logged -and $checks.launcher_is_windows_program
$result = [ordered]@{
    schema = 'cnime-launcher-check-v1'
    passed = [bool]$passed
    install_set_payload_id = [string]$set.payload_id
    launcher = $launcher
    host_named_by_flag = $standalone
    launcher_sha256 = Get-CnimeM05FileSha256 $launcher
    endpoint_scope = $scope
    host_mode = 'worker-without-supervisor'
    checks = $checks
}
Remove-Item -LiteralPath $root -Recurse -Force
$result | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $OutputRoot 'result.json') -Encoding utf8
$result | ConvertTo-Json -Depth 5
if (-not $passed) { exit 1 }
