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
$runId = '{0}-fault-matrix' -f (Get-Date -Format 'yyyyMMdd-HHmmss')
$artifactDir = Join-Path $OutputRoot $runId
New-Item -ItemType Directory -Path $artifactDir -Force | Out-Null
$cargo = Resolve-CnimeCargo -Required
$caseResults = [Collections.Generic.List[object]]::new()
$launchedProcesses = [Collections.Generic.List[Diagnostics.Process]]::new()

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

function Read-ProbeMetrics([object]$Run, [string]$Expectation, [int]$Count) {
    Wait-Exit $Run 15000 "probe $Expectation"
    if ($Run.Process.ExitCode -ne 0) {
        $stderr = Get-Content -LiteralPath $Run.Stderr -Raw -ErrorAction SilentlyContinue
        throw "Probe $Expectation failed with exit code $($Run.Process.ExitCode): $stderr"
    }
    $metrics = (Get-Content -LiteralPath $Run.Stdout -TotalCount 1) | ConvertFrom-Json
    if ($metrics.status -ne 'passed' -or
        $metrics.expectation -ne $Expectation -or
        [int]$metrics.count -ne $Count -or
        [int64]$metrics.stop_us -gt 100000) {
        throw "Probe $Expectation returned an invalid summary."
    }
    return $metrics
}

function Invoke-FaultCase {
    param(
        [Parameter(Mandatory)]
        [string]$Name,

        [Parameter(Mandatory)]
        [string]$Mode,

        [Parameter(Mandatory)]
        [string]$Expectation,

        [int]$Count = 1,
        [int]$Connections = 1,
        [int]$DelayMs = 100,
        [int]$LingerMs = 0,
        [switch]$ExpectHostCrash,
        [string]$ExpectedSequence
    )
    $hostRun = Start-CapturedProcess `
        -FilePath $faultHostExe `
        -Arguments @(
            '--mode', $Mode,
            '--connections', [string]$Connections,
            '--accept-timeout-ms', '10000',
            '--io-timeout-ms', '500',
            '--delay-ms', [string]$DelayMs,
            '--linger-ms', [string]$LingerMs
        ) `
        -Prefix "$Name-host"
    Wait-Ready $hostRun "$Name fault host"

    $probeRun = Start-CapturedProcess `
        -FilePath $workerProbeExe `
        -Arguments @(
            '--count', [string]$Count,
            '--result-timeout-ms', '2000',
            '--expect', $Expectation
        ) `
        -Prefix "$Name-probe"
    $metrics = Read-ProbeMetrics $probeRun $Expectation $Count
    Wait-Exit $hostRun 10000 "$Name fault host"
    if ($ExpectHostCrash) {
        if ($hostRun.Process.ExitCode -eq 0) {
            throw "$Name fault host was expected to crash but exited zero."
        }
    }
    elseif ($hostRun.Process.ExitCode -ne 0) {
        $stderr = Get-Content -LiteralPath $hostRun.Stderr -Raw -ErrorAction SilentlyContinue
        throw "$Name fault host failed with exit code $($hostRun.Process.ExitCode): $stderr"
    }
    $hostText = Get-Content -LiteralPath $hostRun.Stdout -Raw
    if ($hostText -notmatch "injected=$([regex]::Escape($Mode.Replace('-', '_')))" -and
        $hostText -notmatch "injected=$([regex]::Escape($Mode))") {
        throw "$Name host log does not contain its injected fault marker."
    }
    if (-not [string]::IsNullOrWhiteSpace($ExpectedSequence) -and
        $metrics.sequence -ne $ExpectedSequence) {
        throw "$Name sequence was '$($metrics.sequence)', expected '$ExpectedSequence'."
    }
    if ([int64]$metrics.end_to_end_max_us -gt 60000 -and $Expectation -ne 'protocol-fuse') {
        throw "$Name exceeded the 60ms failure-observation gate."
    }
    $caseResults.Add([ordered]@{
        name = $Name
        mode = $Mode
        status = 'passed'
        expectation = $Expectation
        sequence = [string]$metrics.sequence
        count = $Count
        max_us = [int64]$metrics.end_to_end_max_us
        stop_us = [int64]$metrics.stop_us
        protocol_failures = [int]$metrics.protocol_failures
        host_exit_code = $hostRun.Process.ExitCode
    })
}

function Invoke-CrashRestartRecovery {
    $gatePath = Join-Path $artifactDir 'crash-restart.gate'
    $faultRun = Start-CapturedProcess `
        -FilePath $faultHostExe `
        -Arguments @(
            '--mode', 'abort-on-health',
            '--connections', '1',
            '--accept-timeout-ms', '10000',
            '--io-timeout-ms', '500',
            '--delay-ms', '0',
            '--linger-ms', '0'
        ) `
        -Prefix 'crash-restart-fault-host'
    Wait-Ready $faultRun 'crash-restart fault host'
    $probeRun = Start-CapturedProcess `
        -FilePath $workerProbeExe `
        -Arguments @(
            '--count', '2',
            '--result-timeout-ms', '2000',
            '--expect', 'unavailable-then-health',
            '--gate-before-token', '2',
            '--gate-file', $gatePath
        ) `
        -Prefix 'crash-restart-probe'

    Wait-Exit $faultRun 5000 'crash-restart fault host'
    if ($faultRun.Process.ExitCode -eq 0) {
        throw 'Crash-restart fault host was expected to abort but exited zero.'
    }
    $faultText = Get-Content -LiteralPath $faultRun.Stdout -Raw
    if ($faultText -notmatch 'injected=abort_on_health') {
        throw 'Crash-restart fault host did not record the injected abort.'
    }

    $normalRun = Start-CapturedProcess `
        -FilePath $normalHostExe `
        -Arguments @(
            '--connections', '1',
            '--accept-timeout-ms', '10000',
            '--io-timeout-ms', '500'
        ) `
        -Prefix 'crash-restart-normal-host'
    Wait-Ready $normalRun 'crash-restart normal host'
    Set-Content -LiteralPath $gatePath -Value 'replacement-ready' -Encoding ascii
    $metrics = Read-ProbeMetrics $probeRun 'unavailable-then-health' 2
    Wait-Exit $normalRun 10000 'crash-restart normal host'
    if ($normalRun.Process.ExitCode -ne 0 -or
        $metrics.sequence -notmatch '^(service_unavailable|deadline_expired|backoff),health$') {
        throw "Same worker did not recover after host crash. sequence=$($metrics.sequence)"
    }
    $caseResults.Add([ordered]@{
        name = 'crash-restart-same-worker'
        mode = 'abort-then-normal-host'
        status = 'passed'
        expectation = 'unavailable-then-health'
        sequence = [string]$metrics.sequence
        count = 2
        max_us = [int64]$metrics.end_to_end_max_us
        stop_us = [int64]$metrics.stop_us
        protocol_failures = [int]$metrics.protocol_failures
        host_exit_code = $faultRun.Process.ExitCode
        replacement_host_exit_code = $normalRun.Process.ExitCode
    })
}

function Invoke-CircuitRestartRecovery {
    $gatePath = Join-Path $artifactDir 'circuit-restart.gate'
    $faultRun = Start-CapturedProcess `
        -FilePath $faultHostExe `
        -Arguments @(
            '--mode', 'bad-major',
            '--connections', '3',
            '--accept-timeout-ms', '10000',
            '--io-timeout-ms', '500',
            '--delay-ms', '0',
            '--linger-ms', '300'
        ) `
        -Prefix 'circuit-restart-fault-host'
    Wait-Ready $faultRun 'circuit-restart fault host'
    $probeRun = Start-CapturedProcess `
        -FilePath $workerProbeExe `
        -Arguments @(
            '--count', '5',
            '--result-timeout-ms', '2000',
            '--expect', 'protocol-fuse-then-health',
            '--gate-before-token', '5',
            '--gate-file', $gatePath
        ) `
        -Prefix 'circuit-restart-probe'

    Wait-Exit $faultRun 10000 'circuit-restart fault host'
    if ($faultRun.Process.ExitCode -ne 0) {
        $stderr = Get-Content -LiteralPath $faultRun.Stderr -Raw -ErrorAction SilentlyContinue
        throw "Circuit-restart fault host failed: $stderr"
    }
    $normalRun = Start-CapturedProcess `
        -FilePath $normalHostExe `
        -Arguments @(
            '--connections', '1',
            '--accept-timeout-ms', '10000',
            '--io-timeout-ms', '500'
        ) `
        -Prefix 'circuit-restart-normal-host'
    Wait-Ready $normalRun 'circuit-restart normal host'
    Set-Content -LiteralPath $gatePath -Value 'replacement-ready' -Encoding ascii
    $metrics = Read-ProbeMetrics $probeRun 'protocol-fuse-then-health' 5
    Wait-Exit $normalRun 10000 'circuit-restart normal host'
    $expected = 'protocol,protocol,protocol,circuit_open,health'
    if ($normalRun.Process.ExitCode -ne 0 -or $metrics.sequence -ne $expected) {
        throw "Same worker did not recover after circuit host replacement. sequence=$($metrics.sequence)"
    }
    $caseResults.Add([ordered]@{
        name = 'protocol-circuit-restart-same-worker'
        mode = 'bad-major-then-normal-host'
        status = 'passed'
        expectation = 'protocol-fuse-then-health'
        sequence = [string]$metrics.sequence
        count = 5
        max_us = [int64]$metrics.end_to_end_max_us
        stop_us = [int64]$metrics.stop_us
        protocol_failures = [int]$metrics.protocol_failures
        host_exit_code = $faultRun.Process.ExitCode
        replacement_host_exit_code = $normalRun.Process.ExitCode
    })
}

function Invoke-MissingServiceCase {
    $run = Start-CapturedProcess `
        -FilePath $workerProbeExe `
        -Arguments @(
            '--count', '1',
            '--result-timeout-ms', '2000',
            '--expect', 'unavailable'
        ) `
        -Prefix 'missing-service-probe'
    $metrics = Read-ProbeMetrics $run 'unavailable' 1
    $caseResults.Add([ordered]@{
        name = 'missing-service'
        mode = 'no-host'
        status = 'passed'
        expectation = 'unavailable'
        sequence = [string]$metrics.sequence
        count = 1
        max_us = [int64]$metrics.end_to_end_max_us
        stop_us = [int64]$metrics.stop_us
        protocol_failures = [int]$metrics.protocol_failures
        host_exit_code = $null
    })
}

function Invoke-ReactivationRecovery {
    $hostRun = Start-CapturedProcess `
        -FilePath $normalHostExe `
        -Arguments @(
            '--connections', '1',
            '--accept-timeout-ms', '10000',
            '--io-timeout-ms', '500'
        ) `
        -Prefix 'reactivation-recovery-host'
    Wait-Ready $hostRun 'reactivation recovery host'
    $probeRun = Start-CapturedProcess `
        -FilePath $workerProbeExe `
        -Arguments @(
            '--count', '1',
            '--result-timeout-ms', '2000',
            '--expect', 'health'
        ) `
        -Prefix 'reactivation-recovery-probe'
    $metrics = Read-ProbeMetrics $probeRun 'health' 1
    Wait-Exit $hostRun 10000 'reactivation recovery host'
    if ($hostRun.Process.ExitCode -ne 0) {
        throw 'Fresh worker did not recover against a restarted normal host.'
    }
    $caseResults.Add([ordered]@{
        name = 'deactivate-reactivate-recovery'
        mode = 'normal-host'
        status = 'passed'
        expectation = 'health'
        sequence = [string]$metrics.sequence
        count = 1
        max_us = [int64]$metrics.end_to_end_max_us
        stop_us = [int64]$metrics.stop_us
        protocol_failures = [int]$metrics.protocol_failures
        host_exit_code = $hostRun.Process.ExitCode
    })
}

Push-Location $projectRoot
try {
    $existing = @(Get-Process -Name 'ime-host-windows', 'cnime-ipc-fault-host' -ErrorAction SilentlyContinue)
    if ($existing.Count -gt 0) {
        throw "An IPC host is already running: $($existing.Id -join ', ')."
    }
    if (-not $SkipBuild) {
        Invoke-CargoGate -Name 'fault-tests' -Arguments @(
            'test',
            '-p', 'ime-ipc-protocol',
            '-p', 'ime-ipc-windows',
            '-p', 'ime-tip-windows',
            '--',
            '--test-threads=1'
        )
        Invoke-CargoGate -Name 'fault-clippy' -Arguments @(
            'clippy',
            '-p', 'ime-ipc-windows',
            '-p', 'ime-tip-windows',
            '-p', 'cnime-ipc-fault-host',
            '-p', 'cnime-tip-worker-probe',
            '--all-targets',
            '--',
            '-D', 'warnings'
        )
        Invoke-CargoGate -Name 'fault-release-build' -Arguments @(
            'build',
            '--release',
            '-p', 'ime-host-windows',
            '-p', 'cnime-ipc-fault-host',
            '-p', 'cnime-tip-worker-probe'
        )
    }

    $normalHostExe = Join-Path $projectRoot 'target\release\ime-host-windows.exe'
    $faultHostExe = Join-Path $projectRoot 'target\release\cnime-ipc-fault-host.exe'
    $workerProbeExe = Join-Path $projectRoot 'target\release\cnime-tip-worker-probe.exe'
    foreach ($requiredExe in @($normalHostExe, $faultHostExe, $workerProbeExe)) {
        if (-not (Test-Path -LiteralPath $requiredExe -PathType Leaf)) {
            throw "Missing executable: $requiredExe"
        }
    }

    Invoke-MissingServiceCase
    Invoke-FaultCase -Name 'bad-magic' -Mode 'bad-magic' -Expectation 'protocol' `
        -ExpectedSequence 'protocol'
    Invoke-FaultCase -Name 'bad-major' -Mode 'bad-major' -Expectation 'protocol' `
        -ExpectedSequence 'protocol'
    Invoke-FaultCase -Name 'unknown-kind' -Mode 'unknown-kind' -Expectation 'protocol' `
        -ExpectedSequence 'protocol'
    Invoke-FaultCase -Name 'bad-flags' -Mode 'bad-flags' -Expectation 'protocol' `
        -ExpectedSequence 'protocol'
    Invoke-FaultCase -Name 'close-after-ack' -Mode 'close-after-ack' -Expectation 'unavailable'
    Invoke-FaultCase -Name 'bad-server-pid' -Mode 'bad-server-pid' -Expectation 'protocol' `
        -ExpectedSequence 'protocol'
    Invoke-FaultCase -Name 'slow-health' -Mode 'slow-health' -Expectation 'unavailable' `
        -DelayMs 100 -ExpectedSequence 'deadline_expired'
    Invoke-FaultCase -Name 'bad-health-payload' -Mode 'bad-health-payload' `
        -Expectation 'protocol' -ExpectedSequence 'protocol'
    Invoke-FaultCase -Name 'replay-health' -Mode 'replay-health' `
        -Expectation 'health-then-protocol' -Count 2 -ExpectedSequence 'health,protocol'
    Invoke-FaultCase -Name 'abort-on-health' -Mode 'abort-on-health' `
        -Expectation 'unavailable' -ExpectHostCrash
    Invoke-FaultCase -Name 'upgrade-disconnect' -Mode 'upgrade-disconnect' `
        -Expectation 'unavailable'
    Invoke-FaultCase -Name 'protocol-fuse' -Mode 'bad-major' `
        -Expectation 'protocol-fuse' -Count 4 -Connections 3 `
        -LingerMs 1000 `
        -ExpectedSequence 'protocol,protocol,protocol,circuit_open'
    Invoke-CrashRestartRecovery
    Invoke-CircuitRestartRecovery
    Invoke-ReactivationRecovery

    $environment = [ordered]@{
        captured_at = (Get-Date).ToString('o')
        computer_name = $env:COMPUTERNAME
        os = (Get-CimInstance Win32_OperatingSystem).Caption
        os_version = [Environment]::OSVersion.VersionString
        process_architecture = [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture.ToString()
        rustc = (& rustc -V)
        cargo = (& $cargo -V)
    }
    $environment | ConvertTo-Json -Depth 3 |
        Set-Content -LiteralPath (Join-Path $artifactDir 'environment.json') -Encoding utf8

    $result = [ordered]@{
        status = 'passed'
        slice = 'M0.3d-component-faults'
        case_count = $caseResults.Count
        cases = $caseResults
        health_deadline_us = 45000
        failure_observation_gate_us = 60000
        stop_budget_us = 100000
        text_captured = $false
        artifact_dir = $artifactDir
    }
    $result | ConvertTo-Json -Depth 6 |
        Set-Content -LiteralPath (Join-Path $artifactDir 'result.json') -Encoding utf8
    Write-Output ($result | ConvertTo-Json -Depth 6 -Compress)
}
finally {
    foreach ($process in $launchedProcesses) {
        if (-not $process.HasExited) {
            Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
        }
    }
    Pop-Location
}
