[CmdletBinding()]
param(
    [ValidateRange(5, 600)]
    [int]$IdleSeconds = 300
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$runId = '{0}-model-idle' -f (Get-Date -Format 'yyyyMMdd-HHmmss')
$output = Join-Path $projectRoot "artifacts\m0-5\$runId"
New-Item -ItemType Directory -Path $output -Force | Out-Null

$runtimeResult = & (Join-Path $PSScriptRoot 'fetch-m0-5-runtime.ps1') | ConvertFrom-Json
$runtime = $runtimeResult.runtime_dll
$modelDir = Join-Path $projectRoot 'artifacts\neural\transformer'
$model = Join-Path $modelDir 'ranker.int8.onnx'
$config = Join-Path $modelDir 'config.json'
$vocab = Join-Path $modelDir 'vocab.json'
foreach ($path in @($runtime, $model, $config, $vocab)) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "Missing M0.5 idle input: $path"
    }
}

$cargo = (Get-Command cargo -ErrorAction Stop).Source
& $cargo build --release -p cnime-ort-capi-probe --offline
if ($LASTEXITCODE -ne 0) {
    throw 'M0.5 idle probe release build failed.'
}
$probe = Join-Path $projectRoot 'target\release\cnime-ort-capi-probe.exe'
$stdoutPath = Join-Path $output 'process.stdout.txt'
$stderrPath = Join-Path $output 'process.stderr.txt'

$start = [Diagnostics.ProcessStartInfo]::new()
$start.FileName = $probe
$start.WorkingDirectory = $projectRoot
$start.UseShellExecute = $false
$start.CreateNoWindow = $true
$start.RedirectStandardOutput = $true
$start.RedirectStandardError = $true
foreach ($argument in @(
    $runtime, $model, $config, $vocab, [string]$IdleSeconds, 'ort-idle'
)) {
    $start.ArgumentList.Add($argument)
}

$process = [Diagnostics.Process]::new()
$process.StartInfo = $start
if (-not $process.Start()) {
    throw 'Could not start M0.5 idle probe.'
}
$stderrTask = $process.StandardError.ReadToEndAsync()
try {
    $readyTask = $process.StandardOutput.ReadLineAsync()
    if (-not $readyTask.Wait([TimeSpan]::FromSeconds(30))) {
        throw 'M0.5 idle probe did not become ready within 30 seconds.'
    }
    $readyLine = $readyTask.Result
    $ready = $readyLine | ConvertFrom-Json
    if ($ready.event -ne 'ready' -or
        $ready.selected -ne '先进' -or
        [int]$ready.measurement_seconds -ne $IdleSeconds) {
        throw 'M0.5 idle probe returned an invalid readiness record.'
    }
    $remainingStdoutTask = $process.StandardOutput.ReadToEndAsync()
    $process.Refresh()
    $startSnapshot = [ordered]@{
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        cpu_ms = $process.TotalProcessorTime.TotalMilliseconds
        working_set_bytes = $process.WorkingSet64
        private_bytes = $process.PrivateMemorySize64
        threads = $process.Threads.Count
        handles = $process.HandleCount
    }

    Start-Sleep -Seconds $IdleSeconds
    if ($process.HasExited) {
        throw 'M0.5 idle probe exited before the measurement window ended.'
    }
    $process.Refresh()
    $endSnapshot = [ordered]@{
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        cpu_ms = $process.TotalProcessorTime.TotalMilliseconds
        working_set_bytes = $process.WorkingSet64
        private_bytes = $process.PrivateMemorySize64
        threads = $process.Threads.Count
        handles = $process.HandleCount
    }
    $cpuDeltaMs = [double]$endSnapshot.cpu_ms - [double]$startSnapshot.cpu_ms
    $workingSetPeak = [Math]::Max(
        [int64]$startSnapshot.working_set_bytes,
        [int64]$endSnapshot.working_set_bytes
    )
    $gates = [ordered]@{
        duration = $IdleSeconds -ge 300
        cpu_delta = $cpuDeltaMs -le 250.0
        stable_working_set = $workingSetPeak -le 100MB
        thread_growth = [int]$endSnapshot.threads -le ([int]$startSnapshot.threads + 1)
        handle_growth = [int]$endSnapshot.handles -le ([int]$startSnapshot.handles + 2)
    }

    if (-not $process.WaitForExit(20000)) {
        throw 'M0.5 idle probe did not exit after its bounded hold interval.'
    }
    $remainingStdout = $remainingStdoutTask.GetAwaiter().GetResult()
    $stderr = $stderrTask.GetAwaiter().GetResult()
    Set-Content -LiteralPath $stdoutPath -Value ($readyLine + "`n" + $remainingStdout) -Encoding utf8
    Set-Content -LiteralPath $stderrPath -Value $stderr -Encoding utf8
    if ($process.ExitCode -ne 0) {
        throw "M0.5 idle probe failed: $stderr"
    }
    $finished = ($remainingStdout -split "`r?`n" |
        Where-Object { -not [string]::IsNullOrWhiteSpace($_) } |
        Select-Object -Last 1) | ConvertFrom-Json
    if ($finished.event -ne 'finished') {
        throw 'M0.5 idle probe omitted its finished record.'
    }

    $result = [ordered]@{
        schema_version = 1
        run_id = $runId
        evidence_class = 'Target'
        low_device_measured = $false
        idle_seconds = $IdleSeconds
        configured_intra_threads = 2
        configured_inter_threads = 1
        polling_loop = $false
        readiness = $ready
        start = $startSnapshot
        end = $endSnapshot
        cpu_delta_ms = $cpuDeltaMs
        working_set_peak_bytes = $workingSetPeak
        gates = $gates
        passed = -not ($gates.Values -contains $false)
        completed_utc = [DateTime]::UtcNow.ToString('o')
    }
    $resultPath = Join-Path $output 'result.json'
    $result | ConvertTo-Json -Depth 8 |
        Set-Content -LiteralPath $resultPath -Encoding utf8
    if (-not $result.passed) {
        throw "M0.5 idle gate failed: $resultPath"
    }
    Write-Output "M0.5 five-minute idle gate passed: $resultPath"
}
finally {
    if (-not $process.HasExited) {
        $process.Kill($true)
        $process.WaitForExit()
    }
    $process.Dispose()
}
