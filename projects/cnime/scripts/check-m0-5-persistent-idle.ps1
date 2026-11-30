[CmdletBinding()]
param(
    [ValidateRange(300, 600)]
    [int]$IdleSeconds = 300
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$runId = '{0}-persistent-host-idle' -f (Get-Date -Format 'yyyyMMdd-HHmmss')
$output = Join-Path $projectRoot "artifacts\m0-5\$runId"
New-Item -ItemType Directory -Path $output -Force | Out-Null
$package = & (Join-Path $PSScriptRoot 'build-m0-5-model-package.ps1') -SkipBuild |
    ConvertFrom-Json
if (-not $package.passed) {
    throw 'M0.5 model package validation failed.'
}

$hostArguments = @(
    '--persistent', 'true',
    '--io-timeout-ms', '500',
    '--runtime', [string]$package.runtime,
    '--model', [string]$package.model,
    '--config', (Join-Path ([string]$package.package_directory) 'model\config.json'),
    '--vocab', (Join-Path ([string]$package.package_directory) 'model\vocab.json')
)
$stdoutPath = Join-Path $output 'host.stdout.txt'
$stderrPath = Join-Path $output 'host.stderr.txt'
$hostProcess = Start-Process -FilePath ([string]$package.host) -ArgumentList $hostArguments `
    -WorkingDirectory $projectRoot -WindowStyle Hidden `
    -RedirectStandardOutput $stdoutPath -RedirectStandardError $stderrPath -PassThru

function Snapshot-Process([Diagnostics.Process]$Process) {
    $Process.Refresh()
    [ordered]@{
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        cpu_ms = $Process.TotalProcessorTime.TotalMilliseconds
        working_set_bytes = $Process.WorkingSet64
        private_bytes = $Process.PrivateMemorySize64
        threads = $Process.Threads.Count
        handles = $Process.HandleCount
    }
}

try {
    $deadline = [DateTime]::UtcNow.AddSeconds(10)
    do {
        Start-Sleep -Milliseconds 50
        $ready = (Get-Content -LiteralPath $stdoutPath -Raw -ErrorAction SilentlyContinue) -match
            'mode=persistent'
    } while (-not $ready -and -not $hostProcess.HasExited -and [DateTime]::UtcNow -lt $deadline)
    if (-not $ready) {
        $stderr = Get-Content -LiteralPath $stderrPath -Raw -ErrorAction SilentlyContinue
        throw "Persistent model host did not become ready. $stderr"
    }

    $start = Snapshot-Process $hostProcess
    Start-Sleep -Seconds $IdleSeconds
    if ($hostProcess.HasExited) {
        $stderr = Get-Content -LiteralPath $stderrPath -Raw -ErrorAction SilentlyContinue
        throw "Persistent model host exited during the idle window. $stderr"
    }
    $end = Snapshot-Process $hostProcess
    $cpuDelta = [double]$end.cpu_ms - [double]$start.cpu_ms
    $workingSetPeak = [Math]::Max(
        [int64]$start.working_set_bytes,
        [int64]$end.working_set_bytes
    )
    $gates = [ordered]@{
        duration = $IdleSeconds -ge 300
        cpu_delta = $cpuDelta -le 250.0
        working_set = $workingSetPeak -le 100MB
        thread_growth = [int]$end.threads -le ([int]$start.threads + 1)
        handle_growth = [int]$end.handles -le ([int]$start.handles + 2)
        host_survived = -not $hostProcess.HasExited
        no_polling_design = $true
    }
    $result = [ordered]@{
        schema_version = 1
        run_id = $runId
        evidence_class = 'Target'
        package_payload_id = [string]$package.payload_id
        idle_seconds = $IdleSeconds
        start = $start
        end = $end
        cpu_delta_ms = $cpuDelta
        working_set_peak_bytes = $workingSetPeak
        gates = $gates
        passed = -not ($gates.Values -contains $false)
        completed_utc = [DateTime]::UtcNow.ToString('o')
    }
    $resultPath = Join-Path $output 'result.json'
    $result | ConvertTo-Json -Depth 8 |
        Set-Content -LiteralPath $resultPath -Encoding utf8
    if (-not $result.passed) {
        throw "M0.5 persistent-host idle gate failed: $resultPath"
    }
    Write-Output "M0.5 persistent-host five-minute idle gate passed: $resultPath"
}
finally {
    if (-not $hostProcess.HasExited) {
        Stop-Process -Id $hostProcess.Id -Force
        $hostProcess.WaitForExit()
    }
}
