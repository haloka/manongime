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

$runId = '{0}-win32-health-{1}' -f (Get-Date -Format 'yyyyMMdd-HHmmss'), $Count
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
        Invoke-CargoGate -Name 'protocol-and-transport-tests' -Arguments @(
            'test',
            '-p', 'ime-ipc-protocol',
            '-p', 'ime-ipc-windows'
        )
        Invoke-CargoGate -Name 'ipc-clippy' -Arguments @(
            'clippy',
            '-p', 'ime-ipc-protocol',
            '-p', 'ime-ipc-windows',
            '-p', 'ime-host-windows',
            '-p', 'cnime-ipc-probe',
            '--all-targets',
            '--',
            '-D', 'warnings'
        )
        Invoke-CargoGate -Name 'ipc-release-build' -Arguments @(
            'build',
            '--release',
            '-p', 'ime-host-windows',
            '-p', 'cnime-ipc-probe'
        )
    }

    $hostExe = Join-Path $projectRoot 'target\release\ime-host-windows.exe'
    $probeExe = Join-Path $projectRoot 'target\release\cnime-ipc-probe.exe'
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
            '--connect-timeout-ms', '500',
            '--io-timeout-ms', '500'
        ) `
        -Prefix 'probe'
    if (-not $probeRun.Process.WaitForExit(30000)) {
        Stop-Process -Id $probeRun.Process.Id -Force -ErrorAction SilentlyContinue
        throw 'IPC probe exceeded the 30 second component-test budget.'
    }
    $probeRun.Process.Refresh()
    if ($probeRun.Process.ExitCode -ne 0) {
        $probeStderr = Get-Content -LiteralPath $probeRun.Stderr -Raw -ErrorAction SilentlyContinue
        throw "IPC probe failed with exit code $($probeRun.Process.ExitCode): $probeStderr"
    }

    if (-not $hostProcess.WaitForExit(10000)) {
        throw 'IPC host did not exit within 10 seconds after Cancel.'
    }
    $hostProcess.Refresh()
    if ($hostProcess.ExitCode -ne 0) {
        $hostStderr = Get-Content -LiteralPath $hostRun.Stderr -Raw -ErrorAction SilentlyContinue
        throw "IPC host failed with exit code $($hostProcess.ExitCode): $hostStderr"
    }

    $probeLines = @(Get-Content -LiteralPath $probeRun.Stdout)
    if ($probeLines.Count -ne ($Count + 1)) {
        throw "Expected $($Count + 1) probe lines, got $($probeLines.Count)."
    }
    $metrics = $probeLines[0] | ConvertFrom-Json
    if ($metrics.status -ne 'passed' -or [int]$metrics.count -ne $Count) {
        throw 'Probe summary did not report the requested successful sample count.'
    }
    if ([int64]$metrics.max_us -gt 45000) {
        throw "Health hard deadline exceeded: max_us=$($metrics.max_us), budget_us=45000."
    }

    $hostText = Get-Content -LiteralPath $hostRun.Stdout -Raw
    if ($hostText -notmatch "health=$Count status=passed" -or
        $hostText -notmatch 'status=passed') {
        throw 'Host did not report the expected successful Health count and clean shutdown.'
    }

    $missingStarted = [Diagnostics.Stopwatch]::StartNew()
    $missingRun = Start-CapturedProcess `
        -FilePath $probeExe `
        -Arguments @(
            '--count', '1',
            '--connect-timeout-ms', '20',
            '--io-timeout-ms', '45'
        ) `
        -Prefix 'service-missing'
    if (-not $missingRun.Process.WaitForExit(2000)) {
        Stop-Process -Id $missingRun.Process.Id -Force -ErrorAction SilentlyContinue
        throw 'Missing-service probe did not fail within 2 seconds.'
    }
    $missingStarted.Stop()
    $missingRun.Process.Refresh()
    if ($missingRun.Process.ExitCode -eq 0) {
        throw 'Missing-service probe unexpectedly connected.'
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
        slice = 'M0.3b'
        health_count = $Count
        p50_us = [int64]$metrics.p50_us
        p95_us = [int64]$metrics.p95_us
        p99_us = [int64]$metrics.p99_us
        max_us = [int64]$metrics.max_us
        hard_deadline_us = 45000
        host_exit_code = $hostProcess.ExitCode
        probe_exit_code = $probeRun.Process.ExitCode
        service_missing_exit_code = $missingRun.Process.ExitCode
        service_missing_elapsed_ms = $missingStarted.ElapsedMilliseconds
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
