. (Join-Path $PSScriptRoot 'm0-5-install-set.ps1')
. (Join-Path $PSScriptRoot 'm0-7-engine-current.ps1')

$script:CnimeM05RunKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$script:CnimeM05RunValueName = 'MaNongImeModelHost'
$script:CnimeM05StartupTaskName = 'MaNongImeModelHost'
$script:CnimeM05StartupTaskPath = '\'
# The launcher build that starts the host of an install set without a launcher (docs/148).
$script:CnimeM05ProjectRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
$script:CnimeM05LauncherName = 'MaNongImeLauncher.exe'

function ConvertTo-CnimeM05ProcessArgument([string]$Value) {
    if ($Value -notmatch '[\s"]') {
        return $Value
    }
    return '"' + $Value.Replace('"', '\"') + '"'
}

function Get-CnimeM05UserDataDirectory([string]$InstallRoot) {
    if ([string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
        throw 'LOCALAPPDATA is required for the per-user encrypted personalization store.'
    }
    return Join-Path $env:LOCALAPPDATA 'MaNongIme'
}

function Get-CnimeM05UserModelHostLogPaths($Launch) {
    $logRoot = Join-Path ([string]$Launch.data_root) 'logs'
    return [pscustomobject]@{
        root = $logRoot
        stdout = Join-Path $logRoot 'model-host.stdout.log'
        stderr = Join-Path $logRoot 'model-host.stderr.log'
    }
}

# The Task Scheduler gives a console program a console window. Windows Terminal, the default
# terminal on Windows 11, shows that window even when the program asks to be hidden, so the
# logon task must only ever start a Windows (GUI subsystem) program (docs/148).
function Test-CnimeM05WindowsGuiProgram([string]$Path) {
    if ([string]::IsNullOrWhiteSpace($Path) -or -not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        return $false
    }
    $stream = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]'ReadWrite, Delete')
    try {
        $reader = [IO.BinaryReader]::new($stream)
        if ($stream.Length -lt 64 -or $reader.ReadUInt16() -ne 0x5A4D) { return $false }
        $stream.Position = 0x3C
        $header = [long]$reader.ReadInt32()
        # Signature, file header (20 bytes), then Subsystem at offset 68 of the optional header.
        if ($header -lt 0 -or $header + 24 + 70 -gt $stream.Length) { return $false }
        $stream.Position = $header
        if ($reader.ReadUInt32() -ne 0x00004550) { return $false }
        $stream.Position = $header + 24 + 68
        return $reader.ReadUInt16() -eq 2
    }
    finally {
        $stream.Dispose()
    }
}

# An install set from before docs/124 has no launcher of its own. Its host is started by the
# static-CRT launcher build, copied into the user's data folder so the logon task never depends
# on the build tree; one folder per build keeps a running launcher from blocking an update.
function Get-CnimeM05StandaloneLauncherSource([switch]$Build) {
    $targetDirectory = Join-Path $script:CnimeM05ProjectRoot 'target\static-crt'
    if ($Build) {
        $previousFlags = $env:RUSTFLAGS
        Push-Location $script:CnimeM05ProjectRoot
        try {
            # The same separate target directory as build-app-local-runtime-install-set.ps1.
            $env:RUSTFLAGS = '-C target-feature=+crt-static'
            cargo build --release --offline -p manongime-launcher --target-dir $targetDirectory | Out-Host
            if ($LASTEXITCODE -ne 0) { throw 'The static-CRT model-host launcher failed to build.' }
        }
        finally {
            $env:RUSTFLAGS = $previousFlags
            Pop-Location
        }
    }
    $source = Join-Path $targetDirectory 'release\manongime-launcher.exe'
    if (-not (Test-Path -LiteralPath $source -PathType Leaf)) {
        throw "The install set has no launcher and the launcher build is missing: $source. Run deploy-m0-5.ps1 without -SkipBuild, or build-app-local-runtime-install-set.ps1."
    }
    return $source
}

function Get-CnimeM05StandaloneLauncherPath([string]$DataRoot, [string]$Source) {
    $build = (Get-CnimeM05FileSha256 $Source).Substring(0, 16)
    return Join-Path $DataRoot "launcher\$build\$script:CnimeM05LauncherName"
}

# A launcher built before docs/148 rejects --host, and the logon task would then never start
# the host. A current one accepts the flag and reports the missing host it was given instead.
function Test-CnimeM05LauncherNamesHost([string]$Launcher) {
    $probe = Join-Path ([IO.Path]::GetTempPath()) ('cnime-launcher-probe-' + [Guid]::NewGuid().ToString('N'))
    try {
        $stderr = Join-Path $probe 'probe.stderr.log'
        $line = @(
            '--stdout', (Join-Path $probe 'probe.stdout.log'),
            '--stderr', $stderr,
            '--host', (Join-Path $probe 'missing\MaNongImeHost.exe'),
            '--'
        ) | ForEach-Object { ConvertTo-CnimeM05ProcessArgument $_ }
        $process = Start-Process -FilePath $Launcher -ArgumentList ($line -join ' ') -Wait -PassThru
        $text = if (Test-Path -LiteralPath $stderr -PathType Leaf) {
            [string](Get-Content -LiteralPath $stderr -Raw)
        } else {
            ''
        }
        return $process.ExitCode -eq 2 -and $text -like '*launcher error:*MaNongImeHost.exe*'
    }
    finally {
        if (Test-Path -LiteralPath $probe) {
            Remove-Item -LiteralPath $probe -Recurse -Force
        }
    }
}

function Install-CnimeM05StandaloneLauncher($Startup) {
    $target = [string]$Startup.execute
    $source = [string]$Startup.launcher_source
    $expected = Get-CnimeM05FileSha256 $source
    if (-not (Test-Path -LiteralPath $target -PathType Leaf) -or
        (Get-CnimeM05FileSha256 $target) -ne $expected) {
        New-Item -ItemType Directory -Path (Split-Path -Parent $target) -Force | Out-Null
        Copy-Item -LiteralPath $source -Destination $target -Force
        if ((Get-CnimeM05FileSha256 $target) -ne $expected) {
            throw "The model-host launcher copy differs from its build: $target"
        }
    }
    if (-not (Test-CnimeM05LauncherNamesHost $target)) {
        throw "The model-host launcher does not accept --host; rebuild it: $source"
    }
}

# Launcher copies the logon task no longer runs. Call it only once nothing will restore an
# earlier task, since a restored task may still name an older copy.
function Remove-CnimeM05UnusedStandaloneLaunchers([string]$DataRoot, [string]$InUse) {
    $root = Join-Path $DataRoot 'launcher'
    $removed = @()
    if (-not (Test-Path -LiteralPath $root -PathType Container)) {
        return $removed
    }
    $keep = if ([string]::IsNullOrWhiteSpace($InUse)) {
        $null
    } else {
        [IO.Path]::GetFullPath((Split-Path -Parent $InUse)).TrimEnd('\')
    }
    foreach ($folder in @(Get-ChildItem -LiteralPath $root -Directory -Force)) {
        if ($null -ne $keep -and
            [string]::Equals($folder.FullName.TrimEnd('\'), $keep, [StringComparison]::OrdinalIgnoreCase)) {
            continue
        }
        try {
            Remove-Item -LiteralPath $folder.FullName -Recurse -Force
            $removed += $folder.FullName
        }
        catch {
            Write-Warning "Could not remove an unused model-host launcher: $($folder.FullName): $($_.Exception.Message)"
        }
    }
    if (@(Get-ChildItem -LiteralPath $root -Force).Count -eq 0) {
        Remove-Item -LiteralPath $root -Force
    }
    return $removed
}

function Get-CnimeM05ModelHostLaunch([string]$VersionDirectory) {
    $version = Get-CnimeM05ValidatedInstallSet $VersionDirectory
    $installRoot = Split-Path -Parent (Split-Path -Parent $version.root)
    $engineCurrent = Get-CnimeM071ValidatedEngineCurrent $installRoot
    if ([string]$engineCurrent.generation_id -ne [string]$version.payload_id) {
        throw 'Requested model-host version is not the active engine generation.'
    }
    $runtimeRoot = Join-Path $version.root 'model-runtime'
    $dataRoot = Get-CnimeM05UserDataDirectory $installRoot
    $userDataStore = Join-Path $dataRoot 'user-data.dpapi'
    $inputConfig = Join-Path $dataRoot 'input-config.json'
    $dailyUseLog = Join-Path $dataRoot 'daily-use-observations.dpapi'
    $arguments = @(
        '--persistent', 'true',
        '--io-timeout-ms', '500',
        '--engine-current', ([string]$engineCurrent.manifest_path),
        '--user-data-store', $userDataStore,
        '--personalization-learning', 'false',
        '--daily-use-log', $dailyUseLog
    )
    if ([int]$version.model_ipc_minor_max -ge 4) {
        $arguments = @('--supervise', 'true') + $arguments + @(
            '--input-config', $inputConfig
        )
    }
    if ($null -ne $version.structured_shadow) {
        $arguments += @(
            '--structured-runtime', (Join-Path $runtimeRoot 'onnxruntime.dll'),
            '--structured-model', ([string]$version.structured_shadow.model),
            '--structured-config', ([string]$version.structured_shadow.config),
            '--structured-vocab', ([string]$version.structured_shadow.vocab)
        )
    }
    $argumentLine = @(
        $arguments | ForEach-Object {
            ConvertTo-CnimeM05ProcessArgument ([string]$_)
        }
    ) -join ' '
    return [pscustomobject]@{
        version = $version
        engine_current = $engineCurrent
        runtime_root = $runtimeRoot
        host = [string]$version.model_host
        data_root = $dataRoot
        user_data_store = $userDataStore
        input_config = $inputConfig
        daily_use_log = $dailyUseLog
        personalization_learning = $false
        structured_shadow = $version.structured_shadow
        arguments = $arguments
        argument_line = $argumentLine
    }
}

function Get-CnimeM05OwnedModelHostProcesses([string]$ModelHostPath) {
    if ([string]::IsNullOrWhiteSpace($ModelHostPath)) {
        return @()
    }
    $expected = [IO.Path]::GetFullPath($ModelHostPath)
    return @(
        Get-Process -Name 'ime-host-windows','MaNongImeHost' -ErrorAction SilentlyContinue |
            Where-Object {
                try {
                    [string]::Equals(
                        [IO.Path]::GetFullPath($_.Path),
                        $expected,
                        [StringComparison]::OrdinalIgnoreCase
                    )
                }
                catch {
                    $false
                }
            }
    )
}

function Stop-CnimeM05UserModelHost(
    [string]$ModelHostPath,
    [int]$TimeoutMilliseconds = 3000,
    [string]$TestEndpointScope
) {
    if ([string]::IsNullOrWhiteSpace($ModelHostPath) -or
        -not (Test-Path -LiteralPath $ModelHostPath -PathType Leaf)) {
        return [pscustomobject]@{
            stopped = $false
            was_running = $false
            reason = 'host-not-installed'
        }
    }
    $ownedBefore = @(Get-CnimeM05OwnedModelHostProcesses $ModelHostPath)
    $currentSessionId = [Diagnostics.Process]::GetCurrentProcess().SessionId
    $sameSessionHosts = @(
        Get-Process -Name 'ime-host-windows','MaNongImeHost' -ErrorAction SilentlyContinue |
            Where-Object { $_.SessionId -eq $currentSessionId }
    )

    $shutdownArguments = @(
        '--shutdown-existing', 'true',
        '--accept-timeout-ms', '500',
        '--io-timeout-ms', '500'
    )
    if (-not [string]::IsNullOrWhiteSpace($TestEndpointScope)) {
        $shutdownArguments += @('--test-endpoint-scope', $TestEndpointScope)
    }
    $output = @(& $ModelHostPath @shutdownArguments 2>&1)
    $exitCode = $LASTEXITCODE
    if ($exitCode -ne 0) {
        # The persistent host may exit after process discovery but before the shutdown client
        # completes its pipe handshake. Process teardown is not instantaneous on Windows, so
        # observe the same bounded deadline used by the acknowledged shutdown path before
        # deciding that a live same-session host remains.
        $exitDeadline = [DateTime]::UtcNow.AddMilliseconds($TimeoutMilliseconds)
        do {
            $sameSessionRemaining = @(
                Get-Process -Name 'ime-host-windows','MaNongImeHost' -ErrorAction SilentlyContinue |
                    Where-Object { $_.SessionId -eq $currentSessionId }
            )
            if ($sameSessionRemaining.Count -eq 0) {
                return [pscustomobject]@{
                    stopped = $ownedBefore.Count -gt 0 -or $sameSessionHosts.Count -gt 0
                    was_running = $ownedBefore.Count -gt 0 -or $sameSessionHosts.Count -gt 0
                    reason = if ($ownedBefore.Count -gt 0 -or $sameSessionHosts.Count -gt 0) {
                        'exited-during-shutdown'
                    } else {
                        'host-not-running'
                    }
                    output = @($output | ForEach-Object { [string]$_ })
                }
            }
            Start-Sleep -Milliseconds 50
        } while ([DateTime]::UtcNow -lt $exitDeadline)
        throw "Graceful same-session model-host shutdown failed with exit code $exitCode. $(
            ($output | ForEach-Object { [string]$_ }) -join ' | '
        )"
    }

    $serverPidText = @(
        $output |
            ForEach-Object { [string]$_ } |
            Where-Object { $_ -match 'server_pid=(\d+)' } |
            Select-Object -First 1
    )
    if ($serverPidText.Count -ne 1) {
        throw 'Model host acknowledged shutdown without reporting its authenticated server PID.'
    }
    $serverPid = [int]([regex]::Match($serverPidText[0], 'server_pid=(\d+)').Groups[1].Value)
    $deadline = [DateTime]::UtcNow.AddMilliseconds($TimeoutMilliseconds)
    do {
        $remaining = @(Get-Process -Id $serverPid -ErrorAction SilentlyContinue)
        $ownedRemaining = @(Get-CnimeM05OwnedModelHostProcesses $ModelHostPath)
        if ($remaining.Count -eq 0 -and $ownedRemaining.Count -eq 0) {
            return [pscustomobject]@{
                stopped = $true
                was_running = $true
                reason = 'shutdown-acknowledged'
                process_id = $serverPid
                output = @($output | ForEach-Object { [string]$_ })
            }
        }
        Start-Sleep -Milliseconds 50
    } while ([DateTime]::UtcNow -lt $deadline)

    throw "Model host acknowledged shutdown but did not exit within $TimeoutMilliseconds ms."
}

function Start-CnimeM05UserModelHost(
    [string]$VersionDirectory,
    [int]$StartupTimeoutMilliseconds = 10000,
    [string]$LogRoot,
    [string]$TestEndpointScope,
    [string]$TestStateRoot
) {
    if ([string]::IsNullOrWhiteSpace($LogRoot) -and
        [string]::IsNullOrWhiteSpace($TestEndpointScope) -and
        [string]::IsNullOrWhiteSpace($TestStateRoot)) {
        return Start-CnimeM05UserModelHostScheduledStartup `
            -VersionDirectory $VersionDirectory `
            -StartupTimeoutMilliseconds $StartupTimeoutMilliseconds
    }
    $launch = Get-CnimeM05ModelHostLaunch $VersionDirectory
    if (-not [string]::IsNullOrWhiteSpace($TestStateRoot)) {
        if ([string]::IsNullOrWhiteSpace($TestEndpointScope)) {
            throw 'Test state overrides require an isolated test endpoint scope.'
        }
        $testState = [IO.Path]::GetFullPath($TestStateRoot)
        New-Item -ItemType Directory -Path $testState -Force | Out-Null
        $overrides = @{
            '--user-data-store' = Join-Path $testState 'user-data.dpapi'
            '--daily-use-log' = Join-Path $testState 'daily-use-observations.dpapi'
            '--input-config' = Join-Path $testState 'input-config.json'
        }
        for ($index = 0; $index -lt $launch.arguments.Count - 1; $index += 1) {
            $flag = [string]$launch.arguments[$index]
            if ($overrides.ContainsKey($flag)) {
                $launch.arguments[$index + 1] = [string]$overrides[$flag]
                $index += 1
            }
        }
    }
    if (-not [string]::IsNullOrWhiteSpace($TestEndpointScope)) {
        $launch.arguments += @('--test-endpoint-scope', $TestEndpointScope)
    }
    if (-not [string]::IsNullOrWhiteSpace($TestEndpointScope) -or
        -not [string]::IsNullOrWhiteSpace($TestStateRoot)) {
        $launch.argument_line = @(
            $launch.arguments | ForEach-Object {
                ConvertTo-CnimeM05ProcessArgument ([string]$_)
            }
        ) -join ' '
    }
    $existing = @(Get-CnimeM05OwnedModelHostProcesses $launch.host)
    if ($existing.Count -gt 0) {
        return [pscustomobject]@{
            started = $false
            already_running = $true
            process_id = $existing[0].Id
            host = $launch.host
        }
    }

    if ([string]::IsNullOrWhiteSpace($LogRoot)) {
        $LogRoot = Join-Path (Split-Path -Parent $launch.input_config) 'logs'
    }
    $LogRoot = [IO.Path]::GetFullPath($LogRoot)
    New-Item -ItemType Directory -Path $LogRoot -Force | Out-Null
    $stdout = Join-Path $LogRoot 'model-host.stdout.log'
    $stderr = Join-Path $LogRoot 'model-host.stderr.log'
    $process = Start-Process `
        -FilePath $launch.host `
        -ArgumentList $launch.argument_line `
        -WorkingDirectory $launch.runtime_root `
        -WindowStyle Hidden `
        -RedirectStandardOutput $stdout `
        -RedirectStandardError $stderr `
        -PassThru

    $deadline = [DateTime]::UtcNow.AddMilliseconds($StartupTimeoutMilliseconds)
    do {
        Start-Sleep -Milliseconds 50
        $process.Refresh()
        if ($process.HasExited) {
            $detail = if (Test-Path -LiteralPath $stderr -PathType Leaf) {
                Get-Content -LiteralPath $stderr -Raw
            } else {
                ''
            }
            throw "Model host exited during startup with code $($process.ExitCode). $detail"
        }
        $readyText = if (Test-Path -LiteralPath $stdout -PathType Leaf) {
            Get-Content -LiteralPath $stdout -Raw
        } else {
            ''
        }
        if ($readyText -match '(?m)^ready pipe=') {
            return [pscustomobject]@{
                started = $true
                already_running = $false
                process_id = $process.Id
                host = $launch.host
                stdout = $stdout
                stderr = $stderr
                ready_line = @(
                    $readyText -split '\r?\n' |
                        Where-Object { $_ -like 'ready pipe=*' } |
                        Select-Object -First 1
                )[0]
            }
        }
    } while ([DateTime]::UtcNow -lt $deadline)

    throw "Model host did not become observable within $StartupTimeoutMilliseconds ms."
}

function Get-CnimeM05UserModelHostStartup {
    $value = $null
    if (Test-Path -LiteralPath $script:CnimeM05RunKey) {
        try {
            $value = [string](
                Get-ItemPropertyValue `
                    -LiteralPath $script:CnimeM05RunKey `
                    -Name $script:CnimeM05RunValueName
            )
        }
        catch {
            $value = $null
        }
    }
    $scheduled = Get-CnimeM05UserModelHostScheduledStartup
    $runPresent = -not [string]::IsNullOrWhiteSpace($value)
    return [pscustomobject]@{
        present = $runPresent -or [bool]$scheduled.present
        run_present = $runPresent
        scheduled_present = [bool]$scheduled.present
        command = $value
        key = $script:CnimeM05RunKey
        name = $script:CnimeM05RunValueName
        task_name = [string]$scheduled.task_name
        task_path = [string]$scheduled.task_path
        task_execute = [string]$scheduled.execute
        task_arguments = [string]$scheduled.arguments
        task_working_directory = [string]$scheduled.working_directory
        task_user_id = [string]$scheduled.user_id
        task_state = [string]$scheduled.state
        task_restart_count = [int]$scheduled.restart_count
        task_restart_interval = [string]$scheduled.restart_interval
    }
}

function New-CnimeM05UserModelHostStartupCommand([string]$VersionDirectory) {
    $launch = Get-CnimeM05ModelHostLaunch $VersionDirectory
    $logs = Get-CnimeM05UserModelHostLogPaths $launch
    # The logon task runs the launcher, never Windows PowerShell or another console program
    # (docs/148). It keeps the old wrapper's contract without a script host (docs/124); an
    # install set without its own launcher gets the launcher build, told which host to start.
    $flags = @('--stdout', $logs.stdout, '--stderr', $logs.stderr)
    $source = $null
    if ($null -ne $launch.version.launcher) {
        $launcher = [string]$launch.version.launcher
    }
    else {
        $source = Get-CnimeM05StandaloneLauncherSource
        $launcher = Get-CnimeM05StandaloneLauncherPath $launch.data_root $source
        $flags += @('--host', [string]$launch.host)
    }
    $taskArguments = @(
        @($flags) + @('--') + @($launch.arguments) |
            ForEach-Object { ConvertTo-CnimeM05ProcessArgument ([string]$_) }
    ) -join ' '
    return [pscustomobject]@{
        command = '"' + $launcher + '" ' + $taskArguments
        task_arguments = $taskArguments
        launch = $launch
        execute = $launcher
        standalone_launcher = $null -ne $source
        launcher_source = $source
        stdout = $logs.stdout
        stderr = $logs.stderr
        task_restart_count = 3
        task_restart_interval = 'PT1M'
    }
}

function Get-CnimeM05UserModelHostScheduledStartup {
    $task = $null
    try {
        $task = Get-ScheduledTask `
            -TaskName $script:CnimeM05StartupTaskName `
            -TaskPath $script:CnimeM05StartupTaskPath `
            -ErrorAction Stop
    }
    catch {
        $task = $null
    }
    if ($null -eq $task) {
        return [pscustomobject]@{
            present = $false
            task_name = $script:CnimeM05StartupTaskName
            task_path = $script:CnimeM05StartupTaskPath
            execute = $null
            arguments = $null
            working_directory = $null
            user_id = $null
            state = $null
            restart_count = 0
            restart_interval = $null
        }
    }
    $action = @($task.Actions | Select-Object -First 1)
    return [pscustomobject]@{
        present = $action.Count -eq 1
        task_name = [string]$task.TaskName
        task_path = [string]$task.TaskPath
        execute = if ($action.Count -eq 1) { [string]$action[0].Execute } else { $null }
        arguments = if ($action.Count -eq 1) { [string]$action[0].Arguments } else { $null }
        working_directory = if ($action.Count -eq 1) {
            [string]$action[0].WorkingDirectory
        } else {
            $null
        }
        user_id = [string]$task.Principal.UserId
        state = [string]$task.State
        restart_count = [int]$task.Settings.RestartCount
        restart_interval = [string]$task.Settings.RestartInterval
    }
}

function New-CnimeM05UserModelHostScheduledTaskSettings(
    [int]$RestartCount = 3,
    [string]$RestartInterval = 'PT1M'
) {
    $settingsArguments = @{
        AllowStartIfOnBatteries = $true
        DontStopIfGoingOnBatteries = $true
        StartWhenAvailable = $true
        ExecutionTimeLimit = [TimeSpan]::Zero
        MultipleInstances = 'IgnoreNew'
    }
    if ($RestartCount -gt 0) {
        if ([string]::IsNullOrWhiteSpace($RestartInterval)) {
            throw 'Scheduled model-host restart interval is required when restart count is positive.'
        }
        $settingsArguments.RestartCount = $RestartCount
        $settingsArguments.RestartInterval = [Xml.XmlConvert]::ToTimeSpan($RestartInterval)
    }
    New-ScheduledTaskSettingsSet @settingsArguments
}

function Set-CnimeM05UserModelHostScheduledStartup($Startup) {
    if ([bool]$Startup.standalone_launcher) {
        Install-CnimeM05StandaloneLauncher $Startup
    }
    if (-not (Test-CnimeM05WindowsGuiProgram ([string]$Startup.execute))) {
        throw "The logon task must not start a console program, which opens a window at every logon: $($Startup.execute)"
    }
    $currentUser = [Security.Principal.WindowsIdentity]::GetCurrent().Name
    $action = New-ScheduledTaskAction `
        -Execute ([string]$Startup.execute) `
        -Argument ([string]$Startup.task_arguments) `
        -WorkingDirectory ([string]$Startup.launch.runtime_root)
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User $currentUser
    $trigger.Delay = 'PT10S'
    $principal = New-ScheduledTaskPrincipal `
        -UserId $currentUser `
        -LogonType Interactive `
        -RunLevel Limited
    $settings = New-CnimeM05UserModelHostScheduledTaskSettings `
        -RestartCount ([int]$Startup.task_restart_count) `
        -RestartInterval ([string]$Startup.task_restart_interval)
    Register-ScheduledTask `
        -TaskName $script:CnimeM05StartupTaskName `
        -TaskPath $script:CnimeM05StartupTaskPath `
        -Action $action `
        -Trigger $trigger `
        -Principal $principal `
        -Settings $settings `
        -Description 'Starts the per-user MaNongIme model host after logon.' `
        -Force |
        Out-Null
    $after = Get-CnimeM05UserModelHostScheduledStartup
    if (-not $after.present -or
        -not [string]::Equals(
            [IO.Path]::GetFullPath([string]$after.execute),
            [IO.Path]::GetFullPath([string]$Startup.execute),
            [StringComparison]::OrdinalIgnoreCase
        ) -or
        [string]$after.arguments -ne [string]$Startup.task_arguments -or
        -not [string]::Equals(
            [IO.Path]::GetFullPath([string]$after.working_directory),
            [IO.Path]::GetFullPath([string]$Startup.launch.runtime_root),
            [StringComparison]::OrdinalIgnoreCase
        ) -or
        [int]$after.restart_count -ne 3 -or
        [string]$after.restart_interval -ne 'PT1M') {
        throw 'Per-user model-host scheduled startup verification failed.'
    }
    return $after
}

function Start-CnimeM05UserModelHostScheduledStartup(
    [string]$VersionDirectory,
    [int]$StartupTimeoutMilliseconds = 10000
) {
    $launch = Get-CnimeM05ModelHostLaunch $VersionDirectory
    $scheduled = Get-CnimeM05UserModelHostScheduledStartup
    if (-not $scheduled.present) {
        throw 'Per-user model-host scheduled startup is not registered.'
    }
    $existingBefore = @(Get-CnimeM05OwnedModelHostProcesses $launch.host)
    $wasRunning = [string]$scheduled.state -eq 'Running'
    $startedAtUtc = [DateTime]::UtcNow
    if (-not $wasRunning) {
        Start-ScheduledTask `
            -TaskName $script:CnimeM05StartupTaskName `
            -TaskPath $script:CnimeM05StartupTaskPath
    }

    $startup = Get-CnimeM05UserModelHostLogPaths $launch
    $deadline = [DateTime]::UtcNow.AddMilliseconds($StartupTimeoutMilliseconds)
    do {
        Start-Sleep -Milliseconds 50
        $processes = @(Get-CnimeM05OwnedModelHostProcesses $launch.host)
        $task = Get-ScheduledTask `
            -TaskName $script:CnimeM05StartupTaskName `
            -TaskPath $script:CnimeM05StartupTaskPath `
            -ErrorAction Stop
        $readyLog = if (Test-Path -LiteralPath $startup.stdout -PathType Leaf) {
            Get-Item -LiteralPath $startup.stdout
        } else {
            $null
        }
        $readyText = if ($null -ne $readyLog) {
            [string](Get-Content -LiteralPath $readyLog.FullName -Raw)
        } else {
            ''
        }
        $readyIsCurrent = $wasRunning -or
            $existingBefore.Count -gt 0 -or
            ($null -ne $readyLog -and
                $readyLog.LastWriteTimeUtc -ge $startedAtUtc.AddSeconds(-1))
        if ($processes.Count -gt 0 -and
            [string]$task.State -eq 'Running' -and
            $readyIsCurrent -and
            $readyText -match '(?m)^ready pipe=') {
            return [pscustomobject]@{
                started = -not $wasRunning
                already_running = $wasRunning
                process_id = $processes[0].Id
                host = $launch.host
                task_state = [string]$task.State
                stdout = $startup.stdout
                stderr = $startup.stderr
                ready_line = @(
                    $readyText -split '\r?\n' |
                        Where-Object { $_ -like 'ready pipe=*' } |
                        Select-Object -Last 1
                )[0]
            }
        }
        if ([string]$task.State -eq 'Ready') {
            $taskInfo = Get-ScheduledTaskInfo `
                -TaskName $script:CnimeM05StartupTaskName `
                -TaskPath $script:CnimeM05StartupTaskPath
            if ($taskInfo.LastTaskResult -ne 0) {
                throw "Per-user model-host task exited during startup with result $($taskInfo.LastTaskResult)."
            }
        }
    } while ([DateTime]::UtcNow -lt $deadline)

    throw "Scheduled model host did not become observable within $StartupTimeoutMilliseconds ms."
}

function Remove-CnimeM05UserModelHostScheduledStartup {
    $before = Get-CnimeM05UserModelHostScheduledStartup
    if ($before.present) {
        Unregister-ScheduledTask `
            -TaskName $script:CnimeM05StartupTaskName `
            -TaskPath $script:CnimeM05StartupTaskPath `
            -Confirm:$false
    }
    $after = Get-CnimeM05UserModelHostScheduledStartup
    if ($after.present) {
        throw 'Per-user model-host scheduled startup remains after removal.'
    }
    return [pscustomobject]@{
        removed = $before.present
        before = $before
        after = $after
    }
}

function Set-CnimeM05UserModelHostStartup([string]$VersionDirectory) {
    $startup = New-CnimeM05UserModelHostStartupCommand $VersionDirectory
    $before = Get-CnimeM05UserModelHostStartup
    if ($before.run_present) {
        Remove-ItemProperty `
            -LiteralPath $script:CnimeM05RunKey `
            -Name $script:CnimeM05RunValueName
    }
    $scheduled = Set-CnimeM05UserModelHostScheduledStartup $startup
    $after = Get-CnimeM05UserModelHostStartup
    if ($after.run_present -or
        -not $after.scheduled_present -or
        [string]$scheduled.arguments -ne [string]$startup.task_arguments) {
        throw 'Per-user model-host startup registration verification failed.'
    }
    $settingsLauncher = Join-Path $VersionDirectory 'MaNongIme.exe'
    if (-not (Test-Path -LiteralPath $settingsLauncher)) { $settingsLauncher = Join-Path $VersionDirectory 'cnime-settings.exe' }
    if (Test-Path -LiteralPath $settingsLauncher -PathType Leaf) {
        $shortcutDirectory = Join-Path ([Environment]::GetFolderPath('Programs')) '当码农想要个输入法'
        New-Item -ItemType Directory -Path $shortcutDirectory -Force | Out-Null
        $shell = New-Object -ComObject WScript.Shell
        $shortcut = $shell.CreateShortcut((Join-Path $shortcutDirectory '设置.lnk'))
        $shortcut.TargetPath = $settingsLauncher
        $shortcut.WorkingDirectory = $VersionDirectory
        $shortcut.Description = '输入法设置'
        $shortcut.IconLocation = $settingsLauncher + ',0'
        $shortcut.Save()
    }
    return $after
}

function Remove-CnimeM05UserModelHostStartup {
    $before = Get-CnimeM05UserModelHostStartup
    if ($before.run_present) {
        Remove-ItemProperty `
            -LiteralPath $script:CnimeM05RunKey `
            -Name $script:CnimeM05RunValueName
    }
    $scheduledRemoval = Remove-CnimeM05UserModelHostScheduledStartup
    $after = Get-CnimeM05UserModelHostStartup
    if ($after.present) {
        throw 'Per-user model-host startup registration remains after removal.'
    }
    return [pscustomobject]@{
        removed = $before.present
        run_removed = [bool]$before.run_present
        scheduled_removed = [bool]$scheduledRemoval.removed
        before = $before
        after = $after
    }
}

function Restore-CnimeM05UserModelHostStartup($Snapshot) {
    $expectedRunPresent = $null -ne $Snapshot -and (
        ($Snapshot.PSObject.Properties.Name -contains 'run_present' -and
            [bool]$Snapshot.run_present) -or
        ($Snapshot.PSObject.Properties.Name -notcontains 'run_present' -and
            [bool]$Snapshot.present -and
            -not [string]::IsNullOrWhiteSpace([string]$Snapshot.command))
    )
    $expectedScheduledPresent = $null -ne $Snapshot -and
        $Snapshot.PSObject.Properties.Name -contains 'scheduled_present' -and
        [bool]$Snapshot.scheduled_present
    $expectedRestartCount = if ($expectedScheduledPresent -and
        $Snapshot.PSObject.Properties.Name -contains 'task_restart_count') {
        [int]$Snapshot.task_restart_count
    } else {
        0
    }
    $expectedRestartInterval = if ($expectedScheduledPresent -and
        $Snapshot.PSObject.Properties.Name -contains 'task_restart_interval') {
        [string]$Snapshot.task_restart_interval
    } else {
        ''
    }

    if ($expectedRunPresent) {
        New-Item -Path $script:CnimeM05RunKey -Force | Out-Null
        New-ItemProperty `
            -LiteralPath $script:CnimeM05RunKey `
            -Name $script:CnimeM05RunValueName `
            -Value ([string]$Snapshot.command) `
            -PropertyType String `
            -Force |
            Out-Null
    }
    else {
        $current = Get-CnimeM05UserModelHostStartup
        if ($current.run_present) {
            Remove-ItemProperty `
                -LiteralPath $script:CnimeM05RunKey `
                -Name $script:CnimeM05RunValueName
        }
    }

    if ($expectedScheduledPresent) {
        foreach ($required in @(
            'task_execute',
            'task_arguments',
            'task_working_directory',
            'task_user_id'
        )) {
            if ($Snapshot.PSObject.Properties.Name -notcontains $required -or
                [string]::IsNullOrWhiteSpace([string]$Snapshot.$required)) {
                throw "Cannot restore model-host scheduled startup without $required."
            }
        }
        $action = New-ScheduledTaskAction `
            -Execute ([string]$Snapshot.task_execute) `
            -Argument ([string]$Snapshot.task_arguments) `
            -WorkingDirectory ([string]$Snapshot.task_working_directory)
        $trigger = New-ScheduledTaskTrigger `
            -AtLogOn `
            -User ([string]$Snapshot.task_user_id)
        $trigger.Delay = 'PT10S'
        $principal = New-ScheduledTaskPrincipal `
            -UserId ([string]$Snapshot.task_user_id) `
            -LogonType Interactive `
            -RunLevel Limited
        $settings = New-CnimeM05UserModelHostScheduledTaskSettings `
            -RestartCount $expectedRestartCount `
            -RestartInterval $expectedRestartInterval
        Register-ScheduledTask `
            -TaskName $script:CnimeM05StartupTaskName `
            -TaskPath $script:CnimeM05StartupTaskPath `
            -Action $action `
            -Trigger $trigger `
            -Principal $principal `
            -Settings $settings `
            -Description 'Starts the per-user MaNongIme model host after logon.' `
            -Force |
            Out-Null
    }
    else {
        Remove-CnimeM05UserModelHostScheduledStartup | Out-Null
    }
    $after = Get-CnimeM05UserModelHostStartup
    $expectedCommand = if ($expectedRunPresent) {
        [string]$Snapshot.command
    } else {
        $null
    }
    if ($after.run_present -ne $expectedRunPresent -or
        $after.scheduled_present -ne $expectedScheduledPresent -or
        ($expectedRunPresent -and $after.command -ne $expectedCommand) -or
        ($expectedScheduledPresent -and (
            [string]$after.task_execute -ne [string]$Snapshot.task_execute -or
            [string]$after.task_arguments -ne [string]$Snapshot.task_arguments -or
            [int]$after.task_restart_count -ne $expectedRestartCount -or
            ($expectedRestartCount -gt 0 -and
                [string]$after.task_restart_interval -ne $expectedRestartInterval)
        ))) {
        throw 'Per-user model-host startup restoration verification failed.'
    }
    return $after
}
