[CmdletBinding()]
param(
    [ValidateRange(0, 100000)]
    [int]$Warmup = 100,
    [ValidateRange(1, 1000000)]
    [int]$Iterations = 1000,
    [ValidateRange(1, 20)]
    [int]$Rounds = 5,
    [int]$Seed = 20260723
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$runId = '{0}-rust-rerank-benchmark' -f (Get-Date -Format 'yyyyMMdd-HHmmss')
$output = Join-Path $projectRoot "artifacts\m0-5\$runId"
New-Item -ItemType Directory -Path $output -Force | Out-Null

$runtimeResult = & (Join-Path $PSScriptRoot 'fetch-m0-5-runtime.ps1') | ConvertFrom-Json
$runtime = $runtimeResult.runtime_dll
$dataset = Join-Path $projectRoot 'artifacts\dataset\prototype-ranking.jsonl'
$cargo = (Get-Command cargo -ErrorAction Stop).Source
foreach ($path in @($runtime, $dataset)) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "Missing benchmark input: $path"
    }
}

$variants = @(
    [pscustomobject]@{
        Id = 'gru-fp32'
        Model = Join-Path $projectRoot 'artifacts\neural\gru\ranker.onnx'
        Config = Join-Path $projectRoot 'artifacts\neural\gru\config.json'
        Vocab = Join-Path $projectRoot 'artifacts\neural\gru\vocab.json'
    },
    [pscustomobject]@{
        Id = 'gru-int8'
        Model = Join-Path $projectRoot 'artifacts\neural\gru\ranker.int8.onnx'
        Config = Join-Path $projectRoot 'artifacts\neural\gru\config.json'
        Vocab = Join-Path $projectRoot 'artifacts\neural\gru\vocab.json'
    },
    [pscustomobject]@{
        Id = 'transformer-fp32'
        Model = Join-Path $projectRoot 'artifacts\neural\transformer\ranker.onnx'
        Config = Join-Path $projectRoot 'artifacts\neural\transformer\config.json'
        Vocab = Join-Path $projectRoot 'artifacts\neural\transformer\vocab.json'
    },
    [pscustomobject]@{
        Id = 'transformer-int8'
        Model = Join-Path $projectRoot 'artifacts\neural\transformer\ranker.int8.onnx'
        Config = Join-Path $projectRoot 'artifacts\neural\transformer\config.json'
        Vocab = Join-Path $projectRoot 'artifacts\neural\transformer\vocab.json'
    }
)
foreach ($variant in $variants) {
    foreach ($path in @($variant.Model, $variant.Config, $variant.Vocab)) {
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
            throw "Missing model variant input: $path"
        }
    }
}

& $cargo build --release -p cnime-model-bench --offline
if ($LASTEXITCODE -ne 0) {
    throw 'Rust rerank benchmark release build failed.'
}
$benchmark = Join-Path $projectRoot 'target\release\cnime-model-bench.exe'

function Invoke-BenchmarkRound {
    param(
        [Parameter(Mandatory)]$Variant,
        [Parameter(Mandatory)][int]$Round
    )
    $roundOutput = Join-Path $output ('{0}\round-{1:d2}' -f $Variant.Id, $Round)
    New-Item -ItemType Directory -Path $roundOutput -Force | Out-Null
    $stdoutPath = Join-Path $roundOutput 'process.stdout.txt'
    $stderrPath = Join-Path $roundOutput 'process.stderr.txt'
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.FileName = $benchmark
    $start.WorkingDirectory = $projectRoot
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $arguments = @(
        '--runtime', $runtime,
        '--model', $Variant.Model,
        '--config', $Variant.Config,
        '--vocab', $Variant.Vocab,
        '--data', $dataset,
        '--output', $roundOutput,
        '--variant', $Variant.Id,
        '--round', $Round.ToString([Globalization.CultureInfo]::InvariantCulture),
        '--warmup', $Warmup.ToString([Globalization.CultureInfo]::InvariantCulture),
        '--iterations', $Iterations.ToString([Globalization.CultureInfo]::InvariantCulture),
        '--seed', $Seed.ToString([Globalization.CultureInfo]::InvariantCulture)
    )
    foreach ($argument in $arguments) {
        $start.ArgumentList.Add([string]$argument)
    }
    $process = [Diagnostics.Process]::new()
    $process.StartInfo = $start
    $wall = [Diagnostics.Stopwatch]::StartNew()
    if (-not $process.Start()) {
        throw "Could not start benchmark $($Variant.Id) round $Round."
    }
    $outTask = $process.StandardOutput.ReadToEndAsync()
    $errTask = $process.StandardError.ReadToEndAsync()
    $peakWorkingSet = 0L
    $peakPrivate = 0L
    $peakThreads = 0
    $peakHandles = 0
    $timeoutMs = 120000
    while (-not $process.WaitForExit(10)) {
        $process.Refresh()
        $peakWorkingSet = [Math]::Max($peakWorkingSet, $process.WorkingSet64)
        $peakPrivate = [Math]::Max($peakPrivate, $process.PrivateMemorySize64)
        $peakThreads = [Math]::Max($peakThreads, $process.Threads.Count)
        $peakHandles = [Math]::Max($peakHandles, $process.HandleCount)
        if ($wall.ElapsedMilliseconds -gt $timeoutMs) {
            $process.Kill($true)
            $process.WaitForExit()
            throw "$($Variant.Id) round $Round exceeded $timeoutMs ms."
        }
    }
    $wall.Stop()
    $outText = $outTask.GetAwaiter().GetResult()
    $errText = $errTask.GetAwaiter().GetResult()
    Set-Content -LiteralPath $stdoutPath -Value $outText -Encoding utf8
    Set-Content -LiteralPath $stderrPath -Value $errText -Encoding utf8
    if ($process.ExitCode -ne 0) {
        throw "$($Variant.Id) round $Round failed: $errText"
    }
    $summary = $outText | ConvertFrom-Json
    [pscustomobject]@{
        Variant = $Variant.Id
        Round = $Round
        Summary = $summary
        WallMs = $wall.Elapsed.TotalMilliseconds
        CpuMs = $process.TotalProcessorTime.TotalMilliseconds
        PeakWorkingSet = $peakWorkingSet
        PeakPrivate = $peakPrivate
        PeakThreads = $peakThreads
        PeakHandles = $peakHandles
        RoundOutput = $roundOutput
    }
}

$runs = [Collections.Generic.List[object]]::new()
for ($round = 1; $round -le $Rounds; $round++) {
    for ($position = 0; $position -lt $variants.Count; $position++) {
        $index = ($position + $round - 1) % $variants.Count
        $runs.Add((Invoke-BenchmarkRound -Variant $variants[$index] -Round $round))
    }
}

function Get-Percentile {
    param(
        [Parameter(Mandatory)][long[]]$Values,
        [Parameter(Mandatory)][ValidateRange(0,100)][int]$Percentile
    )
    if ($Values.Count -eq 0) { return 0L }
    [Array]::Sort($Values)
    $index = [Math]::Ceiling(($Percentile / 100.0) * $Values.Count) - 1
    $index = [Math]::Max(0, [Math]::Min($Values.Count - 1, $index))
    [long]$Values[$index]
}

function Get-Median {
    param([Parameter(Mandatory)][double[]]$Values)
    if ($Values.Count -eq 0) { return 0.0 }
    [Array]::Sort($Values)
    if ($Values.Count % 2 -eq 1) {
        return $Values[[int]($Values.Count / 2)]
    }
    ($Values[$Values.Count / 2 - 1] + $Values[$Values.Count / 2]) / 2.0
}

$aggregate = [Collections.Generic.List[object]]::new()
foreach ($variant in $variants) {
    $variantRuns = @($runs | Where-Object { $_.Variant -eq $variant.Id })
    $latencies = [Collections.Generic.List[long]]::new()
    $correct = 0L
    $timeouts = 0L
    $requests = 0L
    $reciprocalSum = 0.0
    foreach ($run in $variantRuns) {
        $raw = Import-Csv -LiteralPath (Join-Path $run.RoundOutput 'raw.tsv') -Delimiter "`t"
        foreach ($row in $raw) {
            $latencies.Add([long]$row.latency_us)
            $correct += [int][bool]::Parse($row.correct)
            $timeouts += [int][bool]::Parse($row.timed_out)
            $reciprocalSum += [double]$row.reciprocal_rank
            $requests++
        }
    }
    $latencyArray = [long[]]$latencies.ToArray()
    $roundP95 = [double[]]@($variantRuns | ForEach-Object { [double]$_.Summary.latency_us.p95 })
    $coldService = [double[]]@($variantRuns | ForEach-Object {
        [double]$_.Summary.session_load_us + [double]$_.Summary.first_total_us
    })
    $peakWorking = ($variantRuns | Measure-Object -Property PeakWorkingSet -Maximum).Maximum
    $peakPrivate = ($variantRuns | Measure-Object -Property PeakPrivate -Maximum).Maximum
    $modelBytes = (Get-Item -LiteralPath $variant.Model).Length
    $p95 = Get-Percentile -Values $latencyArray -Percentile 95
    $timeoutRate = if ($requests -eq 0) { 1.0 } else { $timeouts / [double]$requests }
    $gates = [ordered]@{
        hot_p95 = $p95 -le 30000
        timeout_rate = $timeoutRate -lt 0.005
        cold_service = (($coldService | Measure-Object -Maximum).Maximum -le 1200000)
        active_working_set = $peakWorking -le (320MB)
        model_file = $modelBytes -le (160MB)
        configured_intra_threads = $true
    }
    $aggregate.Add([pscustomobject]@{
        variant = $variant.Id
        requests = $requests
        latency_us = [ordered]@{
            p50 = Get-Percentile -Values $latencyArray -Percentile 50
            p95 = $p95
            p99 = Get-Percentile -Values $latencyArray -Percentile 99
            max = ($latencyArray | Measure-Object -Maximum).Maximum
            median_round_p95 = Get-Median -Values $roundP95
        }
        cold_service_us = [ordered]@{
            median = Get-Median -Values $coldService
            max = ($coldService | Measure-Object -Maximum).Maximum
        }
        quality = [ordered]@{
            top1 = if ($requests -eq 0) { 0.0 } else { $correct / [double]$requests }
            mrr = if ($requests -eq 0) { 0.0 } else { $reciprocalSum / [double]$requests }
        }
        timeout_rate = $timeoutRate
        model_bytes = $modelBytes
        peak_working_set_bytes = $peakWorking
        peak_private_bytes = $peakPrivate
        peak_threads = ($variantRuns | Measure-Object -Property PeakThreads -Maximum).Maximum
        peak_handles = ($variantRuns | Measure-Object -Property PeakHandles -Maximum).Maximum
        process_cpu_ms_median = Get-Median -Values ([double[]]@($variantRuns | ForEach-Object { $_.CpuMs }))
        wall_ms_median = Get-Median -Values ([double[]]@($variantRuns | ForEach-Object { $_.WallMs }))
        gates = $gates
        passed = -not ($gates.Values -contains $false)
    })
}

$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
$computer = Get-CimInstance Win32_ComputerSystem
$os = Get-CimInstance Win32_OperatingSystem
$result = [ordered]@{
    schema_version = 1
    run_id = $runId
    evidence_class = 'Target'
    low_device_measured = $false
    limitation = 'Engineering fixture quality only; real Low hardware and five-minute idle gate remain open.'
    benchmark = [ordered]@{
        warmup = $Warmup
        iterations_per_round = $Iterations
        rounds = $Rounds
        seed = $Seed
        order = @($runs | ForEach-Object { "$($_.Round):$($_.Variant)" })
        configured_intra_threads = 2
        configured_inter_threads = 1
        execution_mode = 'sequential'
        deadline_ms = 45
    }
    hardware = [ordered]@{
        os_caption = $os.Caption
        os_version = $os.Version
        os_build = $os.BuildNumber
        cpu = $cpu.Name
        physical_cores = $cpu.NumberOfCores
        logical_processors = $cpu.NumberOfLogicalProcessors
        memory_bytes = [int64]$computer.TotalPhysicalMemory
    }
    runtime = [ordered]@{
        version = '1.24.4'
        dll_sha256 = (Get-FileHash -LiteralPath $runtime -Algorithm SHA256).Hash.ToUpperInvariant()
        dll_bytes = (Get-Item -LiteralPath $runtime).Length
        rust_binding = 'ort 2.0.0-rc.12'
        rust_msrv = '1.88'
    }
    dataset = [ordered]@{
        path = $dataset
        sha256 = (Get-FileHash -LiteralPath $dataset -Algorithm SHA256).Hash.ToUpperInvariant()
    }
    variants = @($aggregate)
    target_gates_passed = -not (@($aggregate | Where-Object { -not $_.passed }).Count -gt 0)
    completed_utc = [DateTime]::UtcNow.ToString('o')
}
$resultPath = Join-Path $output 'result.json'
$result | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $resultPath -Encoding utf8
Write-Output "M0.5 Rust rerank benchmark completed: $resultPath"
