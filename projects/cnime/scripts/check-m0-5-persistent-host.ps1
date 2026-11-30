[CmdletBinding()]
param(
    [ValidateRange(2, 8)]
    [int]$ClientCount = 8,

    [ValidateRange(2, 1000)]
    [int]$RequestsPerClient = 100
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$runId = '{0}-persistent-model-host' -f (Get-Date -Format 'yyyyMMdd-HHmmss')
$output = Join-Path $projectRoot "artifacts\m0-5\$runId"
New-Item -ItemType Directory -Path $output -Force | Out-Null

$package = & (Join-Path $PSScriptRoot 'build-m0-5-model-package.ps1') | ConvertFrom-Json
if (-not $package.passed) {
    throw 'M0.5 model package validation failed.'
}
$probe = Join-Path $projectRoot 'target\release\cnime-rank-ipc-probe.exe'
$hostExe = [string]$package.host
$hostArguments = @(
    '--persistent', 'true',
    '--io-timeout-ms', '500',
    '--runtime', [string]$package.runtime,
    '--model', [string]$package.model,
    '--config', (Join-Path ([string]$package.package_directory) 'model\config.json'),
    '--vocab', (Join-Path ([string]$package.package_directory) 'model\vocab.json')
)
foreach ($path in @($probe, $hostExe)) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "Missing persistent-host gate executable: $path"
    }
}

function Wait-ForReady([Diagnostics.Process]$Process, [string]$StdoutPath) {
    $deadline = [DateTime]::UtcNow.AddSeconds(10)
    do {
        Start-Sleep -Milliseconds 50
        $text = Get-Content -LiteralPath $StdoutPath -Raw -ErrorAction SilentlyContinue
        if ($text -match 'mode=persistent') {
            return
        }
    } while (-not $Process.HasExited -and [DateTime]::UtcNow -lt $deadline)
    $stderrPath = [IO.Path]::ChangeExtension($StdoutPath, '.stderr.txt')
    $stderr = Get-Content -LiteralPath $stderrPath -Raw -ErrorAction SilentlyContinue
    throw "Persistent host did not become ready. $stderr"
}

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

$hostStdout = Join-Path $output 'host.stdout.txt'
$hostStderr = Join-Path $output 'host.stderr.txt'
$hostProcess = Start-Process -FilePath $hostExe -ArgumentList $hostArguments `
    -WorkingDirectory $projectRoot -WindowStyle Hidden `
    -RedirectStandardOutput $hostStdout -RedirectStandardError $hostStderr -PassThru
try {
    Wait-ForReady $hostProcess $hostStdout
    $readySnapshot = Snapshot-Process $hostProcess

    $secondStdout = Join-Path $output 'second-host.stdout.txt'
    $secondStderr = Join-Path $output 'second-host.stderr.txt'
    $second = Start-Process -FilePath $hostExe -ArgumentList $hostArguments `
        -WorkingDirectory $projectRoot -WindowStyle Hidden `
        -RedirectStandardOutput $secondStdout -RedirectStandardError $secondStderr -PassThru
    if (-not $second.WaitForExit(10000)) {
        Stop-Process -Id $second.Id -Force
        $second.WaitForExit()
        throw 'A second persistent host did not reject the occupied first-instance endpoint.'
    }
    if ($second.ExitCode -eq 0) {
        throw 'A second persistent host unexpectedly acquired the product endpoint.'
    }

    $probes = @()
    foreach ($index in 1..$ClientCount) {
        $stdout = Join-Path $output "client-$index.stdout.txt"
        $stderr = Join-Path $output "client-$index.stderr.txt"
        $probes += [pscustomobject]@{
            index = $index
            stdout = $stdout
            stderr = $stderr
            process = Start-Process -FilePath $probe -ArgumentList @(
                '--count', [string]$RequestsPerClient,
                '--connect-timeout-ms', '5000',
                '--io-timeout-ms', '2000'
            ) -WorkingDirectory $projectRoot -WindowStyle Hidden `
                -RedirectStandardOutput $stdout -RedirectStandardError $stderr -PassThru
        }
    }

    $clientResults = @()
    foreach ($item in $probes) {
        if (-not $item.process.WaitForExit(60000)) {
            Stop-Process -Id $item.process.Id -Force
            $item.process.WaitForExit()
            throw "Persistent-host client $($item.index) timed out."
        }
        if ($item.process.ExitCode -ne 0) {
            $stderr = Get-Content -LiteralPath $item.stderr -Raw -ErrorAction SilentlyContinue
            throw "Persistent-host client $($item.index) failed: $stderr"
        }
        $value = Get-Content -LiteralPath $item.stdout -Raw | ConvertFrom-Json
        if ($value.status -ne 'passed' -or
            [int]$value.count -ne $RequestsPerClient -or
            [int]$value.latency_us.p95 -gt 30000) {
            throw "Persistent-host client $($item.index) returned invalid results."
        }
        $clientResults += $value
    }
    Start-Sleep -Milliseconds 250
    if ($hostProcess.HasExited) {
        $stderr = Get-Content -LiteralPath $hostStderr -Raw -ErrorAction SilentlyContinue
        throw "Persistent host exited after concurrent clients: $stderr"
    }
    $afterSnapshot = Snapshot-Process $hostProcess
    $result = [ordered]@{
        schema_version = 1
        run_id = $runId
        evidence_class = 'Target'
        package_payload_id = [string]$package.payload_id
        max_pipe_instances = 8
        clients = $ClientCount
        requests_per_client = $RequestsPerClient
        total_rank_requests = $ClientCount * $RequestsPerClient
        second_instance_exit = $second.ExitCode
        ready = $readySnapshot
        after_clients = $afterSnapshot
        client_results = $clientResults
        gates = [ordered]@{
            single_persistent_host = $second.ExitCode -ne 0
            all_clients_passed = $clientResults.Count -eq $ClientCount
            all_client_p95_under_30ms = @(
                $clientResults | Where-Object { [int]$_.latency_us.p95 -gt 30000 }
            ).Count -eq 0
            host_survived = -not $hostProcess.HasExited
            thread_bound = [int]$afterSnapshot.threads -le 12
            working_set_under_100_mib_after_clients =
                [int64]$afterSnapshot.working_set_bytes -le 100MB
        }
        passed = $true
        completed_utc = [DateTime]::UtcNow.ToString('o')
    }
    if ($result.gates.Values -contains $false) {
        $result.passed = $false
    }
    $resultPath = Join-Path $output 'result.json'
    $result | ConvertTo-Json -Depth 10 |
        Set-Content -LiteralPath $resultPath -Encoding utf8
    if (-not $result.passed) {
        throw "M0.5 persistent-host gate failed: $resultPath"
    }
    Write-Output "M0.5 persistent-host gate passed: $resultPath"
}
finally {
    foreach ($item in @($probes)) {
        if ($null -ne $item.process -and -not $item.process.HasExited) {
            Stop-Process -Id $item.process.Id -Force
            $item.process.WaitForExit()
        }
    }
    if (-not $hostProcess.HasExited) {
        Stop-Process -Id $hostProcess.Id -Force
        $hostProcess.WaitForExit()
    }
}
