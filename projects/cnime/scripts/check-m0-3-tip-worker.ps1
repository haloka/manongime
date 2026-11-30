[CmdletBinding()]
param(
    [ValidateRange(1, 10000)]
    [int]$Count = 100,

    [string]$OutputRoot,

    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\resolve-tools.ps1')
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $projectRoot 'artifacts\m0-3'
}

$runId = '{0}-tip-worker-health-{1}' -f (Get-Date -Format 'yyyyMMdd-HHmmss'), $Count
$artifactDir = Join-Path $OutputRoot $runId
New-Item -ItemType Directory -Path $artifactDir -Force | Out-Null
$cargo = Resolve-CnimeCargo -Required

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
    return [pscustomobject]@{
        Process = $process
        Stdout = $stdoutPath
        Stderr = $stderrPath
    }
}

Push-Location $projectRoot
$hostProcess = $null
try {
    if (-not $SkipBuild) {
        Invoke-CargoGate -Name 'tip-worker-tests' -Arguments @(
            'test',
            '-p', 'ime-tip-windows',
            '--all-targets',
            '--',
            '--test-threads=1'
        )
        Invoke-CargoGate -Name 'tip-worker-clippy' -Arguments @(
            'clippy',
            '-p', 'ime-tip-windows',
            '-p', 'cnime-tip-worker-probe',
            '--all-targets',
            '--',
            '-D', 'warnings'
        )
        Invoke-CargoGate -Name 'tip-worker-release-build' -Arguments @(
            'build',
            '--release',
            '-p', 'ime-host-windows',
            '-p', 'ime-tip-windows',
            '-p', 'cnime-tip-worker-probe'
        )
    }

    $hostExe = Join-Path $projectRoot 'target\release\ime-host-windows.exe'
    $probeExe = Join-Path $projectRoot 'target\release\cnime-tip-worker-probe.exe'
    foreach ($requiredExe in @($hostExe, $probeExe)) {
        if (-not (Test-Path -LiteralPath $requiredExe -PathType Leaf)) {
            throw "Missing executable: $requiredExe"
        }
    }

    $hostRun = Start-CapturedProcess `
        -FilePath $hostExe `
        -Arguments @(
            '--connections', '1',
            '--accept-timeout-ms', '10000',
            '--io-timeout-ms', '500'
        ) `
        -Prefix 'host'
    $hostProcess = $hostRun.Process

    $ready = $false
    $readyDeadline = [DateTime]::UtcNow.AddSeconds(10)
    while ([DateTime]::UtcNow -lt $readyDeadline) {
        if ($hostProcess.HasExited) {
            break
        }
        if ((Test-Path -LiteralPath $hostRun.Stdout) -and
            ((Get-Content -LiteralPath $hostRun.Stdout -Raw -ErrorAction SilentlyContinue) -match
                'ready pipe=')) {
            $ready = $true
            break
        }
        Start-Sleep -Milliseconds 25
    }
    if (-not $ready) {
        $hostStdout = Get-Content -LiteralPath $hostRun.Stdout -Raw -ErrorAction SilentlyContinue
        $hostStderr = Get-Content -LiteralPath $hostRun.Stderr -Raw -ErrorAction SilentlyContinue
        throw "IPC host did not become ready. stdout=$hostStdout stderr=$hostStderr"
    }

    $probeRun = Start-CapturedProcess `
        -FilePath $probeExe `
        -Arguments @(
            '--count', [string]$Count,
            '--result-timeout-ms', '500',
            '--expect', 'health'
        ) `
        -Prefix 'worker-probe'
    if (-not $probeRun.Process.WaitForExit(30000)) {
        Stop-Process -Id $probeRun.Process.Id -Force -ErrorAction SilentlyContinue
        throw 'TIP worker probe exceeded the 30 second component-test budget.'
    }
    $probeRun.Process.Refresh()
    if ($probeRun.Process.ExitCode -ne 0) {
        $stderr = Get-Content -LiteralPath $probeRun.Stderr -Raw -ErrorAction SilentlyContinue
        throw "TIP worker probe failed with exit code $($probeRun.Process.ExitCode): $stderr"
    }

    if (-not $hostProcess.WaitForExit(10000)) {
        throw 'IPC host did not exit within 10 seconds after worker Cancel.'
    }
    $hostProcess.Refresh()
    if ($hostProcess.ExitCode -ne 0) {
        $stderr = Get-Content -LiteralPath $hostRun.Stderr -Raw -ErrorAction SilentlyContinue
        throw "IPC host failed with exit code $($hostProcess.ExitCode): $stderr"
    }

    $probeLines = @(Get-Content -LiteralPath $probeRun.Stdout)
    if ($probeLines.Count -ne ($Count + 1)) {
        throw "Expected $($Count + 1) worker-probe lines, got $($probeLines.Count)."
    }
    $metrics = $probeLines[0] | ConvertFrom-Json
    if ($metrics.status -ne 'passed' -or
        $metrics.expectation -ne 'health' -or
        [int]$metrics.count -ne $Count) {
        throw 'Worker summary did not report the requested successful Health count.'
    }
    if ([int64]$metrics.end_to_end_max_us -gt 45000) {
        throw "Worker Health deadline exceeded: max_us=$($metrics.end_to_end_max_us), budget_us=45000."
    }
    if ([int64]$metrics.stop_us -gt 100000) {
        throw "Worker stop budget exceeded: stop_us=$($metrics.stop_us), budget_us=100000."
    }

    $hostText = Get-Content -LiteralPath $hostRun.Stdout -Raw
    if ($hostText -notmatch "health=$Count status=passed" -or
        $hostText -notmatch 'status=passed') {
        throw 'Host did not report the expected Health count and clean worker Cancel.'
    }

    $missingStarted = [Diagnostics.Stopwatch]::StartNew()
    $missingRun = Start-CapturedProcess `
        -FilePath $probeExe `
        -Arguments @(
            '--count', '1',
            '--result-timeout-ms', '500',
            '--expect', 'unavailable'
        ) `
        -Prefix 'service-missing'
    if (-not $missingRun.Process.WaitForExit(2000)) {
        Stop-Process -Id $missingRun.Process.Id -Force -ErrorAction SilentlyContinue
        throw 'Missing-service worker did not degrade within 2 seconds.'
    }
    $missingStarted.Stop()
    $missingRun.Process.Refresh()
    if ($missingRun.Process.ExitCode -ne 0) {
        $stderr = Get-Content -LiteralPath $missingRun.Stderr -Raw -ErrorAction SilentlyContinue
        throw "Missing-service worker failed its graceful-degradation check: $stderr"
    }
    $missingMetrics = (Get-Content -LiteralPath $missingRun.Stdout -TotalCount 1) | ConvertFrom-Json
    if ($missingMetrics.expectation -ne 'unavailable' -or
        $missingMetrics.failure -eq 'none' -or
        [int64]$missingMetrics.stop_us -gt 100000) {
        throw 'Missing-service worker did not report bounded degradation and clean stop.'
    }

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
        slice = 'M0.3c'
        health_count = $Count
        end_to_end_p50_us = [int64]$metrics.end_to_end_p50_us
        end_to_end_p95_us = [int64]$metrics.end_to_end_p95_us
        end_to_end_p99_us = [int64]$metrics.end_to_end_p99_us
        end_to_end_max_us = [int64]$metrics.end_to_end_max_us
        wire_p95_us = [int64]$metrics.wire_p95_us
        wire_max_us = [int64]$metrics.wire_max_us
        hard_deadline_us = 45000
        stop_us = [int64]$metrics.stop_us
        stop_budget_us = 100000
        host_exit_code = $hostProcess.ExitCode
        probe_exit_code = $probeRun.Process.ExitCode
        service_missing_exit_code = $missingRun.Process.ExitCode
        service_missing_failure = [string]$missingMetrics.failure
        service_missing_elapsed_ms = $missingStarted.ElapsedMilliseconds
        queue_capacity = 8
        result_capacity = 8
        artifact_dir = $artifactDir
    }
    $result | ConvertTo-Json -Depth 3 |
        Set-Content -LiteralPath (Join-Path $artifactDir 'result.json') -Encoding utf8

    Write-Output ($result | ConvertTo-Json -Compress)
}
finally {
    if ($null -ne $hostProcess -and -not $hostProcess.HasExited) {
        Stop-Process -Id $hostProcess.Id -Force -ErrorAction SilentlyContinue
    }
    Pop-Location
}
