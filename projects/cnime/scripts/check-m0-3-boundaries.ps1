[CmdletBinding()]
param(
    [string]$OutputRoot,

    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\resolve-tools.ps1')
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $projectRoot 'artifacts\m0-3'
}
$runId = '{0}-security-boundaries' -f (Get-Date -Format 'yyyyMMdd-HHmmss')
$artifactDir = Join-Path $OutputRoot $runId
New-Item -ItemType Directory -Path $artifactDir -Force | Out-Null
$cargo = Resolve-CnimeCargo -Required
$launchedProcesses = [Collections.Generic.List[Diagnostics.Process]]::new()
$caseResults = [Collections.Generic.List[object]]::new()

function Invoke-CargoGate {
    param(
        [Parameter(Mandatory)]
        [string]$Name,

        [Parameter(Mandatory)]
        [string[]]$Arguments
    )
    $logPath = Join-Path $artifactDir "$Name.txt"
    & $cargo @Arguments 2>&1 | Tee-Object -FilePath $logPath
    if ($LASTEXITCODE -ne 0) {
        throw "$Name failed with exit code $LASTEXITCODE. See $logPath"
    }
}

function Start-CapturedProcess {
    param(
        [Parameter(Mandatory)]
        [string]$FilePath,

        [Parameter(Mandatory)]
        [string[]]$Arguments,

        [Parameter(Mandatory)]
        [string]$Prefix
    )
    $stdoutPath = Join-Path $artifactDir "$Prefix.stdout.txt"
    $stderrPath = Join-Path $artifactDir "$Prefix.stderr.txt"
    $process = Start-Process `
        -FilePath $FilePath `
        -ArgumentList $Arguments `
        -WorkingDirectory $projectRoot `
        -WindowStyle Hidden `
        -RedirectStandardOutput $stdoutPath `
        -RedirectStandardError $stderrPath `
        -PassThru
    $launchedProcesses.Add($process)
    return [pscustomobject]@{
        Process = $process
        Stdout = $stdoutPath
        Stderr = $stderrPath
    }
}

function Wait-Ready([object]$Run, [string]$Label) {
    $deadline = [DateTime]::UtcNow.AddSeconds(10)
    while ([DateTime]::UtcNow -lt $deadline) {
        if ($Run.Process.HasExited) { break }
        if ((Test-Path -LiteralPath $Run.Stdout) -and
            ((Get-Content -LiteralPath $Run.Stdout -Raw -ErrorAction SilentlyContinue) -match
                'ready pipe=')) {
            return
        }
        Start-Sleep -Milliseconds 20
    }
    $stdout = Get-Content -LiteralPath $Run.Stdout -Raw -ErrorAction SilentlyContinue
    $stderr = Get-Content -LiteralPath $Run.Stderr -Raw -ErrorAction SilentlyContinue
    throw "$Label did not become ready. stdout=$stdout stderr=$stderr"
}

function Wait-Exit([object]$Run, [int]$Milliseconds, [string]$Label) {
    if (-not $Run.Process.WaitForExit($Milliseconds)) {
        throw "$Label did not exit within $Milliseconds ms."
    }
    $Run.Process.Refresh()
}

function Read-JsonLine([string]$Path) {
    $line = Get-Content -LiteralPath $Path |
        Where-Object { $_.TrimStart().StartsWith('{') } |
        Select-Object -Last 1
    if ([string]::IsNullOrWhiteSpace($line)) {
        throw "No JSON line found in $Path"
    }
    return $line | ConvertFrom-Json
}

function Get-NetworkEndpointCount([int]$ProcessId) {
    $tcp = @(Get-NetTCPConnection -OwningProcess $ProcessId -ErrorAction SilentlyContinue)
    $udp = @(Get-NetUDPEndpoint -OwningProcess $ProcessId -ErrorAction SilentlyContinue)
    return [ordered]@{
        tcp = $tcp.Count
        udp = $udp.Count
        total = $tcp.Count + $udp.Count
    }
}

function Invoke-NormalControl {
    $hostRun = Start-CapturedProcess `
        -FilePath $hostExe `
        -Arguments @(
            '--connections', '1',
            '--accept-timeout-ms', '15000',
            '--io-timeout-ms', '500'
        ) `
        -Prefix 'normal-host'
    Wait-Ready $hostRun 'normal host'

    Start-Sleep -Milliseconds 500
    $hostRun.Process.Refresh()
    $cpuBefore = $hostRun.Process.TotalProcessorTime
    $workingSet = $hostRun.Process.WorkingSet64
    $privateBytes = $hostRun.Process.PrivateMemorySize64
    $threadCount = $hostRun.Process.Threads.Count
    $network = Get-NetworkEndpointCount $hostRun.Process.Id
    Start-Sleep -Milliseconds 500
    $hostRun.Process.Refresh()
    $idleCpuMs = ($hostRun.Process.TotalProcessorTime - $cpuBefore).TotalMilliseconds

    $probeRun = Start-CapturedProcess `
        -FilePath $ipcProbeExe `
        -Arguments @(
            '--count', '1',
            '--connect-timeout-ms', '500',
            '--io-timeout-ms', '500'
        ) `
        -Prefix 'normal-probe'
    Wait-Exit $probeRun 10000 'normal probe'
    Wait-Exit $hostRun 10000 'normal host'
    if ($probeRun.Process.ExitCode -ne 0 -or $hostRun.Process.ExitCode -ne 0) {
        throw 'Normal Win32 control did not complete a Health/Cancel round.'
    }
    $probe = Read-JsonLine $probeRun.Stdout
    $hostText = Get-Content -LiteralPath $hostRun.Stdout -Raw
    if ($probe.status -ne 'passed' -or
        $hostText -notmatch 'health=1 status=passed' -or
        $network.total -ne 0 -or
        $workingSet -gt 100MB -or
        $privateBytes -gt 100MB -or
        $idleCpuMs -gt 50) {
        throw 'Normal control violated IPC, network, memory, or idle CPU gates.'
    }
    $caseResults.Add([ordered]@{
        name = 'normal-win32-control'
        status = 'passed'
        probe_exit_code = $probeRun.Process.ExitCode
        host_exit_code = $hostRun.Process.ExitCode
        working_set_bytes = $workingSet
        private_bytes = $privateBytes
        thread_count = $threadCount
        idle_window_ms = 500
        idle_cpu_ms = [Math]::Round($idleCpuMs, 3)
        network = $network
    })
}

function Invoke-RestrictedCase {
    param(
        [Parameter(Mandatory)]
        [string]$Name,

        [Parameter(Mandatory)]
        [ValidateSet('low', 'appcontainer')]
        [string]$Mode,

        [Parameter(Mandatory)]
        [object]$ControlContext
    )
    $hostRun = Start-CapturedProcess `
        -FilePath $hostExe `
        -Arguments @(
            '--connections', '1',
            '--accept-timeout-ms', '1500',
            '--io-timeout-ms', '500'
        ) `
        -Prefix "$Name-host"
    Wait-Ready $hostRun "$Name host"
    $network = Get-NetworkEndpointCount $hostRun.Process.Id

    $launcherArguments = if ($Mode -eq 'low') {
        @(
            'launch-low',
            '--timeout-ms', '5000',
            '--',
            $ipcProbeExe,
            '--count', '1',
            '--connect-timeout-ms', '300',
            '--io-timeout-ms', '500'
        )
    } else {
        @(
            'launch-appcontainer',
            '--name', 'CNIME.M03.BoundaryProbe',
            '--timeout-ms', '5000',
            '--',
            $ipcProbeExe,
            '--count', '1',
            '--connect-timeout-ms', '300',
            '--io-timeout-ms', '500'
        )
    }
    $launcherRun = Start-CapturedProcess `
        -FilePath $boundaryProbeExe `
        -Arguments $launcherArguments `
        -Prefix "$Name-launcher"
    Wait-Exit $launcherRun 10000 "$Name launcher"
    Wait-Exit $hostRun 5000 "$Name host"

    if ($launcherRun.Process.ExitCode -ne 0) {
        $stderr = Get-Content -LiteralPath $launcherRun.Stderr -Raw -ErrorAction SilentlyContinue
        throw "$Name launcher failed: $stderr"
    }
    $result = Read-JsonLine $launcherRun.Stdout
    $hostText = Get-Content -LiteralPath $hostRun.Stdout -Raw
    $hostError = Get-Content -LiteralPath $hostRun.Stderr -Raw
    $expectedAppContainer = $Mode -eq 'appcontainer'
    if ($result.status -ne 'passed' -or
        [uint32]$result.child_exit_code -eq 0 -or
        [bool]$result.timed_out -or
        [string]$result.child.integrity_name -ne 'low' -or
        [bool]$result.child.is_app_container -ne $expectedAppContainer -or
        [string]$result.child.user_sid -ne [string]$ControlContext.user_sid -or
        [int]$result.child.session_id -ne [int]$ControlContext.session_id -or
        $hostRun.Process.ExitCode -eq 0 -or
        $hostText -match '(?m)^connection=\d+ client_pid=' -or
        $hostError -notmatch 'Timeout' -or
        $network.total -ne 0) {
        throw "$Name did not prove a same-user/session low-integrity rejection."
    }
    if ($expectedAppContainer -and
        ([string]::IsNullOrWhiteSpace([string]$result.child.app_container_sid) -or
         [string]$result.profile_sid -ne [string]$result.child.app_container_sid)) {
        throw "$Name did not run under the requested AppContainer SID."
    }
    $caseResults.Add([ordered]@{
        name = $Name
        status = 'passed'
        expected_outcome = 'pipe-unreachable'
        launcher_exit_code = $launcherRun.Process.ExitCode
        child_exit_code = [uint32]$result.child_exit_code
        host_exit_code = $hostRun.Process.ExitCode
        child_security_context = $result.child
        profile_name = [string]$result.profile_name
        profile_sid = [string]$result.profile_sid
        network = $network
    })
}

function Get-ShellSecurityContexts {
    $names = @(
        'SearchHost',
        'StartMenuExperienceHost',
        'ShellExperienceHost',
        'TextInputHost'
    )
    $contexts = [Collections.Generic.List[object]]::new()
    foreach ($name in $names) {
        foreach ($process in @(Get-Process -Name $name -ErrorAction SilentlyContinue)) {
            $stdoutPath = Join-Path $artifactDir "inspect-$name-$($process.Id).txt"
            & $boundaryProbeExe inspect --pid $process.Id |
                Set-Content -LiteralPath $stdoutPath -Encoding utf8
            if ($LASTEXITCODE -ne 0) {
                throw "Cannot inspect $name PID $($process.Id)."
            }
            $security = Read-JsonLine $stdoutPath
            $file = Get-Item -LiteralPath $process.Path -ErrorAction Stop
            $contexts.Add([ordered]@{
                process_name = $name
                executable = $process.Path
                file_version = $file.VersionInfo.FileVersion
                product_version = $file.VersionInfo.ProductVersion
                security = $security
            })
        }
    }
    $search = @($contexts | Where-Object { $_.process_name -eq 'SearchHost' })
    if ($search.Count -eq 0 -or
        -not [bool]$search[0].security.is_app_container -or
        [string]$search[0].security.integrity_name -ne 'low' -or
        [string]::IsNullOrWhiteSpace([string]$search[0].security.app_container_sid) -or
        [string]::IsNullOrWhiteSpace([string]$search[0].security.package_family_name)) {
        throw 'This Windows build did not expose a low-integrity AppContainer SearchHost boundary.'
    }
    return $contexts
}

Push-Location $projectRoot
try {
    $existing = @(Get-Process -Name 'ime-host-windows','MaNongImeHost' -ErrorAction SilentlyContinue)
    if ($existing.Count -gt 0) {
        throw "An IPC host is already running: $($existing.Id -join ', ')."
    }
    if (-not $SkipBuild) {
        Invoke-CargoGate -Name 'boundary-tests' -Arguments @(
            'test',
            '-p', 'ime-ipc-windows',
            '-p', 'cnime-boundary-probe',
            '-p', 'cnime-ipc-probe'
        )
        Invoke-CargoGate -Name 'boundary-clippy' -Arguments @(
            'clippy',
            '-p', 'ime-ipc-windows',
            '-p', 'ime-host-windows',
            '-p', 'cnime-boundary-probe',
            '-p', 'cnime-ipc-probe',
            '--all-targets',
            '--',
            '-D', 'warnings'
        )
        Invoke-CargoGate -Name 'boundary-release-build' -Arguments @(
            'build',
            '--release',
            '-p', 'ime-host-windows',
            '-p', 'cnime-boundary-probe',
            '-p', 'cnime-ipc-probe'
        )
    }

    $hostExe = Join-Path $projectRoot 'target\release\ime-host-windows.exe'
    $boundaryProbeExe = Join-Path $projectRoot 'target\release\cnime-boundary-probe.exe'
    $ipcProbeExe = Join-Path $projectRoot 'target\release\cnime-ipc-probe.exe'
    foreach ($requiredExe in @($hostExe, $boundaryProbeExe, $ipcProbeExe)) {
        if (-not (Test-Path -LiteralPath $requiredExe -PathType Leaf)) {
            throw "Missing executable: $requiredExe"
        }
    }

    $controlPath = Join-Path $artifactDir 'inspect-control.txt'
    & $boundaryProbeExe inspect --pid $PID |
        Set-Content -LiteralPath $controlPath -Encoding utf8
    if ($LASTEXITCODE -ne 0) {
        throw 'Cannot inspect the control PowerShell process.'
    }
    $controlContext = Read-JsonLine $controlPath
    if ([string]$controlContext.integrity_name -ne 'medium' -or
        [bool]$controlContext.is_app_container) {
        throw 'The control process is not a medium-integrity desktop process.'
    }

    $shellContexts = Get-ShellSecurityContexts
    Invoke-NormalControl
    Invoke-RestrictedCase `
        -Name 'low-integrity-rejected' `
        -Mode 'low' `
        -ControlContext $controlContext
    Invoke-RestrictedCase `
        -Name 'appcontainer-rejected' `
        -Mode 'appcontainer' `
        -ControlContext $controlContext

    $os = Get-CimInstance Win32_OperatingSystem
    $computer = Get-CimInstance Win32_ComputerSystem
    $environment = [ordered]@{
        captured_at = (Get-Date).ToString('o')
        computer_name = $env:COMPUTERNAME
        os_caption = $os.Caption
        os_version = $os.Version
        os_build = $os.BuildNumber
        process_architecture =
            [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture.ToString()
        cpu = (Get-CimInstance Win32_Processor |
            Select-Object Name, NumberOfCores, NumberOfLogicalProcessors)
        memory_bytes = [uint64]$computer.TotalPhysicalMemory
        rustc = (& rustc -V)
        cargo = (& $cargo -V)
        control_security_context = $controlContext
        shell_processes = $shellContexts
    }
    $environment | ConvertTo-Json -Depth 8 |
        Set-Content -LiteralPath (Join-Path $artifactDir 'environment.json') -Encoding utf8

    $result = [ordered]@{
        status = 'passed'
        slice = 'M0.3e-component-security-boundaries'
        case_count = $caseResults.Count
        cases = $caseResults
        search_host_boundary = 'low-integrity-appcontainer'
        low_integrity_outcome = 'pipe-unreachable'
        appcontainer_outcome = 'pipe-unreachable'
        network_endpoint_count = 0
        text_captured = $false
        artifact_dir = $artifactDir
    }
    $result | ConvertTo-Json -Depth 8 |
        Set-Content -LiteralPath (Join-Path $artifactDir 'result.json') -Encoding utf8
    Write-Output ($result | ConvertTo-Json -Depth 8 -Compress)
}
finally {
    foreach ($process in $launchedProcesses) {
        if (-not $process.HasExited) {
            Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
        }
    }
    Pop-Location
}
