[CmdletBinding()]
param(
    [ValidateRange(10, 10000)]
    [int]$Count = 100
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$runId = '{0}-model-host-rank' -f (Get-Date -Format 'yyyyMMdd-HHmmss')
$output = Join-Path $projectRoot "artifacts\m0-5\$runId"
New-Item -ItemType Directory -Path $output -Force | Out-Null

$cargo = (Get-Command cargo -ErrorAction Stop).Source
& $cargo build --release -p cnime-rank-ipc-probe -p cnime-tip-worker-probe --offline
if ($LASTEXITCODE -ne 0) {
    throw 'M0.5 model-host probes failed to build.'
}
$package = & (Join-Path $PSScriptRoot 'build-m0-5-model-package.ps1') | ConvertFrom-Json
$hostExe = [string]$package.host
$runtime = [string]$package.runtime
$model = [string]$package.model
$config = Join-Path ([string]$package.package_directory) 'model\config.json'
$vocab = Join-Path ([string]$package.package_directory) 'model\vocab.json'
$wireProbeExe = Join-Path $projectRoot 'target\release\cnime-rank-ipc-probe.exe'
$workerProbeExe = Join-Path $projectRoot 'target\release\cnime-tip-worker-probe.exe'
$modelArguments = @(
    '--runtime', $runtime,
    '--model', $model,
    '--config', $config,
    '--vocab', $vocab
)

function Start-ModelHost {
    param(
        [Parameter(Mandatory)][string]$Stem
    )
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.FileName = $hostExe
    $start.WorkingDirectory = $projectRoot
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    foreach ($argument in @(
        '--connections', '1',
        '--accept-timeout-ms', '10000',
        '--io-timeout-ms', '1000'
    ) + $modelArguments) {
        $start.ArgumentList.Add([string]$argument)
    }
    $process = [Diagnostics.Process]::new()
    $process.StartInfo = $start
    if (-not $process.Start()) {
        throw "Could not start model host for $Stem."
    }
    $stderrTask = $process.StandardError.ReadToEndAsync()
    $readyTask = $process.StandardOutput.ReadLineAsync()
    if (-not $readyTask.Wait([TimeSpan]::FromSeconds(10))) {
        $process.Kill($true)
        $process.WaitForExit()
        throw "Model host did not become ready for $Stem."
    }
    $ready = $readyTask.Result
    if ($ready -notmatch 'capabilities=3$') {
        $process.Kill($true)
        $process.WaitForExit()
        throw "Model host did not advertise health+rank for $Stem."
    }
    [pscustomobject]@{
        Stem = $Stem
        Process = $process
        Ready = $ready
        StderrTask = $stderrTask
    }
}

function Complete-ModelHost {
    param(
        [Parameter(Mandatory)]$Handle
    )
    $remainingTask = $Handle.Process.StandardOutput.ReadToEndAsync()
    if (-not $Handle.Process.WaitForExit(10000)) {
        $Handle.Process.Kill($true)
        $Handle.Process.WaitForExit()
        throw "Model host did not exit for $($Handle.Stem)."
    }
    $remaining = $remainingTask.GetAwaiter().GetResult()
    $stderr = $Handle.StderrTask.GetAwaiter().GetResult()
    Set-Content -LiteralPath (Join-Path $output "$($Handle.Stem)-host.stdout.txt") `
        -Value ($Handle.Ready + "`n" + $remaining) -Encoding utf8
    Set-Content -LiteralPath (Join-Path $output "$($Handle.Stem)-host.stderr.txt") `
        -Value $stderr -Encoding utf8
    if ($Handle.Process.ExitCode -ne 0 -or -not [string]::IsNullOrWhiteSpace($stderr)) {
        throw "Model host failed for $($Handle.Stem): $stderr"
    }
    [pscustomobject]@{
        ExitCode = $Handle.Process.ExitCode
        Remaining = $remaining.Trim()
    }
}

function Invoke-BoundedProcess {
    param(
        [Parameter(Mandatory)][string]$FilePath,
        [Parameter(Mandatory)][string[]]$Arguments,
        [Parameter(Mandatory)][string]$Stem,
        [int]$TimeoutMs = 30000
    )
    $stdout = Join-Path $output "$Stem.stdout.txt"
    $stderr = Join-Path $output "$Stem.stderr.txt"
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.FileName = $FilePath
    $start.WorkingDirectory = $projectRoot
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    foreach ($argument in $Arguments) {
        $start.ArgumentList.Add($argument)
    }
    $process = [Diagnostics.Process]::new()
    $process.StartInfo = $start
    if (-not $process.Start()) {
        throw "Could not start $Stem."
    }
    $outTask = $process.StandardOutput.ReadToEndAsync()
    $errTask = $process.StandardError.ReadToEndAsync()
    if (-not $process.WaitForExit($TimeoutMs)) {
        $process.Kill($true)
        $process.WaitForExit()
        throw "$Stem exceeded $TimeoutMs ms."
    }
    $outText = $outTask.GetAwaiter().GetResult()
    $errText = $errTask.GetAwaiter().GetResult()
    Set-Content -LiteralPath $stdout -Value $outText -Encoding utf8
    Set-Content -LiteralPath $stderr -Value $errText -Encoding utf8
    [pscustomobject]@{
        ExitCode = $process.ExitCode
        Stdout = $outText
        Stderr = $errText
    }
}

$wireHost = Start-ModelHost -Stem 'wire'
try {
    $wireRun = Invoke-BoundedProcess -FilePath $wireProbeExe -Arguments @(
        '--count', [string]$Count,
        '--connect-timeout-ms', '2000',
        '--io-timeout-ms', '1000'
    ) -Stem 'wire-probe'
    if ($wireRun.ExitCode -ne 0) {
        throw "Wire rank probe failed: $($wireRun.Stderr)"
    }
    $wire = $wireRun.Stdout | ConvertFrom-Json
    if ($wire.status -ne 'passed' -or [int64]$wire.latency_us.p95 -gt 45000) {
        throw 'Wire rank result or 45 ms gate failed.'
    }
    $wireHostResult = Complete-ModelHost -Handle $wireHost
}
finally {
    if (-not $wireHost.Process.HasExited) {
        $wireHost.Process.Kill($true)
        $wireHost.Process.WaitForExit()
    }
}

$workerHost = Start-ModelHost -Stem 'worker'
try {
    $workerRun = Invoke-BoundedProcess -FilePath $workerProbeExe -Arguments @(
        '--expect', 'rank',
        '--count', [string]$Count,
        '--result-timeout-ms', '1000'
    ) -Stem 'worker-probe'
    if ($workerRun.ExitCode -ne 0) {
        throw "TIP worker rank probe failed: $($workerRun.Stderr)"
    }
    $workerLine = ($workerRun.Stdout -split "`r?`n" |
        Where-Object { $_ -like '{*' } |
        Select-Object -First 1)
    $worker = $workerLine | ConvertFrom-Json
    if ($worker.status -ne 'passed' -or
        $worker.sequence -match 'failed|protocol|unavailable' -or
        [int64]$worker.wire_p95_us -gt 45000) {
        throw 'TIP worker rank result or 45 ms gate failed.'
    }
    $workerHostResult = Complete-ModelHost -Handle $workerHost
}
finally {
    if (-not $workerHost.Process.HasExited) {
        $workerHost.Process.Kill($true)
        $workerHost.Process.WaitForExit()
    }
}

$gateDirectory = Join-Path $output 'host-kill'
New-Item -ItemType Directory -Path $gateDirectory -Force | Out-Null
$gateFile = Join-Path $gateDirectory 'continue.gate'
$readyFile = Join-Path $gateDirectory 'waiting.ready'
$killHost = Start-ModelHost -Stem 'host-kill'
$probeStart = [Diagnostics.ProcessStartInfo]::new()
$probeStart.FileName = $workerProbeExe
$probeStart.WorkingDirectory = $projectRoot
$probeStart.UseShellExecute = $false
$probeStart.CreateNoWindow = $true
$probeStart.RedirectStandardOutput = $true
$probeStart.RedirectStandardError = $true
foreach ($argument in @(
    '--expect', 'rank-then-unavailable',
    '--count', '2',
    '--result-timeout-ms', '5000',
    '--gate-before-token', '2',
    '--gate-file', $gateFile,
    '--gate-ready-file', $readyFile
)) {
    $probeStart.ArgumentList.Add($argument)
}
$killProbe = [Diagnostics.Process]::new()
$killProbe.StartInfo = $probeStart
if (-not $killProbe.Start()) {
    $killHost.Process.Kill($true)
    throw 'Could not start host-kill TIP worker probe.'
}
$killOutTask = $killProbe.StandardOutput.ReadToEndAsync()
$killErrTask = $killProbe.StandardError.ReadToEndAsync()
$gateDeadline = [DateTime]::UtcNow.AddSeconds(10)
while (-not (Test-Path -LiteralPath $readyFile -PathType Leaf)) {
    if ([DateTime]::UtcNow -gt $gateDeadline) {
        $killProbe.Kill($true)
        $killHost.Process.Kill($true)
        throw 'Host-kill probe did not reach its deterministic gate.'
    }
    Start-Sleep -Milliseconds 20
}
$killHost.Process.Kill($true)
$killHost.Process.WaitForExit()
New-Item -ItemType File -Path $gateFile -Force | Out-Null
if (-not $killProbe.WaitForExit(10000)) {
    $killProbe.Kill($true)
    throw 'Host-kill TIP worker probe did not exit.'
}
$killOut = $killOutTask.GetAwaiter().GetResult()
$killErr = $killErrTask.GetAwaiter().GetResult()
Set-Content -LiteralPath (Join-Path $output 'host-kill-probe.stdout.txt') `
    -Value $killOut -Encoding utf8
Set-Content -LiteralPath (Join-Path $output 'host-kill-probe.stderr.txt') `
    -Value $killErr -Encoding utf8
$killLine = ($killOut -split "`r?`n" |
    Where-Object { $_ -like '{*' } |
    Select-Object -First 1)
$killResult = $killLine | ConvertFrom-Json
if ($killProbe.ExitCode -ne 0 -or
    $killResult.status -ne 'passed' -or
    $killResult.sequence -ne 'rank,service_unavailable') {
    throw "Host-kill fallback failed: $killErr"
}

$missingRuntime = Invoke-BoundedProcess -FilePath $hostExe -Arguments @(
    '--connections', '1',
    '--accept-timeout-ms', '100',
    '--io-timeout-ms', '100',
    '--runtime', (Join-Path $output 'missing-onnxruntime.dll'),
    '--model', $model,
    '--config', $config,
    '--vocab', $vocab
) -Stem 'fault-missing-runtime' -TimeoutMs 10000
if ($missingRuntime.ExitCode -eq 0) {
    throw 'Model host unexpectedly accepted a missing runtime.'
}

$corruptModel = Join-Path $output 'corrupt-model.onnx'
$modelBytes = [IO.File]::ReadAllBytes($model)
[IO.File]::WriteAllBytes($corruptModel, $modelBytes[0..127])
$corrupt = Invoke-BoundedProcess -FilePath $hostExe -Arguments @(
    '--connections', '1',
    '--accept-timeout-ms', '100',
    '--io-timeout-ms', '100',
    '--runtime', $runtime,
    '--model', $corruptModel,
    '--config', $config,
    '--vocab', $vocab
) -Stem 'fault-corrupt-model' -TimeoutMs 10000
if ($corrupt.ExitCode -eq 0) {
    throw 'Model host unexpectedly accepted a corrupt model.'
}

$result = [ordered]@{
    schema_version = 1
    run_id = $runId
    package_payload_id = [string]$package.payload_id
    runtime_sha256 = (Get-FileHash -LiteralPath $runtime -Algorithm SHA256).Hash.ToUpperInvariant()
    model_sha256 = (Get-FileHash -LiteralPath $model -Algorithm SHA256).Hash.ToUpperInvariant()
    count = $Count
    wire = $wire
    worker = $worker
    host_kill = [ordered]@{
        sequence = $killResult.sequence
        failure = $killResult.failure
        worker_stop_us = [int64]$killResult.stop_us
        protocol_failures = [int64]$killResult.protocol_failures
    }
    faults = [ordered]@{
        missing_runtime_exit = $missingRuntime.ExitCode
        corrupt_model_exit = $corrupt.ExitCode
    }
    passed = $true
    completed_utc = [DateTime]::UtcNow.ToString('o')
}
$resultPath = Join-Path $output 'result.json'
$result | ConvertTo-Json -Depth 10 |
    Set-Content -LiteralPath $resultPath -Encoding utf8
Write-Output "M0.5 model-host rank gate passed: $resultPath"
