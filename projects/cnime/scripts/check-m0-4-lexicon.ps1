[CmdletBinding()]
param(
    [string]$ModelPath,
    [string]$CasesPath,
    [string]$OutputRoot,
    [ValidateRange(1, 10000)]
    [int]$Iterations = 200,
    [ValidateRange(1, 64)]
    [int]$TopK = 10,
    [ValidateRange(1, 128)]
    [int]$BeamWidth = 32,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
if ([string]::IsNullOrWhiteSpace($ModelPath)) {
    $ModelPath = Join-Path $projectRoot 'artifacts\m0-4\current\system.lexicon'
}
if ([string]::IsNullOrWhiteSpace($CasesPath)) {
    $CasesPath = Join-Path $projectRoot 'benchmarks\data\lexicon-smoke.tsv'
}
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $projectRoot 'artifacts\m0-4'
}
$ModelPath = (Resolve-Path -LiteralPath $ModelPath).Path
$CasesPath = (Resolve-Path -LiteralPath $CasesPath).Path
$OutputRoot = [IO.Path]::GetFullPath($OutputRoot)
$runId = Get-Date -Format 'yyyyMMdd-HHmmss'
$artifactDir = Join-Path $OutputRoot "$runId-lexicon-gates"
New-Item -ItemType Directory -Path $artifactDir -Force | Out-Null
$tool = Join-Path $projectRoot 'target\release\cnime-lexicon.exe'

function Invoke-Cargo([string[]]$Arguments, [string]$Failure) {
    & cargo @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Failure (exit $LASTEXITCODE)"
    }
}

function Invoke-Tool([string[]]$Arguments, [string]$Failure) {
    & $tool @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Failure (exit $LASTEXITCODE)"
    }
}

Push-Location $projectRoot
try {
    if (-not $SkipBuild) {
        Invoke-Cargo @('build', '--release', '-p', 'cnime-lexicon', '--offline') `
            'Release lexicon tool build failed'
    }
    if (-not (Test-Path -LiteralPath $tool -PathType Leaf)) {
        throw "Release lexicon tool is missing: $tool"
    }

    Invoke-Cargo @(
        'test', '-p', 'ime-lexicon',
        'corruption_matrix_rejects_structural_and_semantic_damage',
        '--offline'
    ) 'Structural corruption matrix failed'
    Invoke-Cargo @(
        'test', '-p', 'ime-lexicon',
        'deterministic_random_bad_inputs_never_panic_or_validate',
        '--offline'
    ) 'Random bad-input gate failed'

    @(
        "case`tstatus`tevidence"
        "every_small_fixture_truncation`tpassed`tRust exact test"
        "bad_magic_version_header_length`tpassed`tRust exact test"
        "declared_length_and_trailing_bytes`tpassed`tRust exact test"
        "zero_or_excessive_counts`tpassed`tRust exact test"
        "noncanonical_section_offsets`tpassed`tRust exact test"
        "reserved_header_and_records`tpassed`tRust exact test"
        "empty_key_entry_range`tpassed`tRust exact test"
        "wrong_stable_candidate_id_with_valid_crc`tpassed`tRust exact test"
        "out_of_bounds_term_offset_with_valid_crc`tpassed`tRust exact test"
        "nan_weight_with_valid_crc`tpassed`tRust exact test"
        "invalid_utf8_with_valid_crc`tpassed`tRust exact test"
        "deterministic_random_bytes_0_to_4096`tpassed`tRust exact test"
    ) | Set-Content -LiteralPath (Join-Path $artifactDir 'corruption-cases.tsv') -Encoding utf8

    Invoke-Tool @('inspect', '--model', $ModelPath) 'Lexicon inspection failed'
    Invoke-Tool @(
        'evaluate',
        '--model', $ModelPath,
        '--cases', $CasesPath,
        '--out', $artifactDir,
        '--top-k', "$TopK",
        '--beam-width', "$BeamWidth"
    ) 'Lexicon quality evaluation failed'

    $benchmarkOutput = Join-Path $artifactDir 'benchmark.stdout.txt'
    $benchmarkError = Join-Path $artifactDir 'benchmark.stderr.txt'
    $startInfo = [Diagnostics.ProcessStartInfo]::new()
    $startInfo.FileName = $tool
    $startInfo.UseShellExecute = $false
    $startInfo.CreateNoWindow = $true
    $startInfo.RedirectStandardOutput = $true
    $startInfo.RedirectStandardError = $true
    foreach ($argument in @(
        'benchmark',
        '--model', $ModelPath,
        '--cases', $CasesPath,
        '--out', $artifactDir,
        '--load-iterations', '5',
        '--iterations', "$Iterations",
        '--top-k', "$TopK",
        '--beam-width', "$BeamWidth"
    )) {
        $startInfo.ArgumentList.Add($argument)
    }
    $process = [Diagnostics.Process]::new()
    $process.StartInfo = $startInfo
    if (-not $process.Start()) {
        throw 'Could not start lexicon benchmark'
    }
    $peakWorkingSet = 0L
    $peakPrivate = 0L
    while (-not $process.HasExited) {
        $process.Refresh()
        $peakWorkingSet = [Math]::Max($peakWorkingSet, $process.WorkingSet64)
        $peakPrivate = [Math]::Max($peakPrivate, $process.PrivateMemorySize64)
        Start-Sleep -Milliseconds 10
    }
    $stdout = $process.StandardOutput.ReadToEnd()
    $stderr = $process.StandardError.ReadToEnd()
    $exitCode = $process.ExitCode
    $process.Dispose()
    $stdout | Set-Content -LiteralPath $benchmarkOutput -Encoding utf8
    $stderr | Set-Content -LiteralPath $benchmarkError -Encoding utf8
    if ($exitCode -ne 0) {
        throw "Lexicon benchmark failed (exit $exitCode): $stderr"
    }
    Write-Host $stdout.Trim()

    $quality = Get-Content -LiteralPath (Join-Path $artifactDir 'quality.json') -Raw |
        ConvertFrom-Json
    $benchmark = Get-Content -LiteralPath (Join-Path $artifactDir 'benchmark.json') -Raw |
        ConvertFrom-Json
    if ($quality.coverage_percent -lt 100.0 -or
        $quality.top1_percent -lt 90.0 -or
        $quality.recall_at_3_percent -lt 95.0 -or
        $quality.recall_at_10_percent -lt 99.0) {
        throw 'Lexicon quality is below the M0.4 engineering gate'
    }
    if ($benchmark.latency_ns_p95 -gt 12000000 -or
        $benchmark.latency_ns_p99 -gt 20000000) {
        throw 'Basic recall latency is above the PERF-001 numeric gate'
    }

    $modelInfo = Get-Item -LiteralPath $ModelPath
    $cpu = Get-CimInstance Win32_Processor |
        Select-Object -First 1 Name, NumberOfCores, NumberOfLogicalProcessors
    $computer = Get-CimInstance Win32_ComputerSystem |
        Select-Object -First 1 Manufacturer, Model, TotalPhysicalMemory
    $operatingSystem = Get-CimInstance Win32_OperatingSystem |
        Select-Object -First 1 Caption, Version, BuildNumber, OSArchitecture
    $powerPlan = (& powercfg /getactivescheme 2>&1) -join ' '
    [ordered]@{
        schema = 'cnime-m0-4-resource-v1'
        measurement_scope = 'offline release lexicon tool; not a TIP private-working-set result'
        process_peak_working_set_bytes = $peakWorkingSet
        process_peak_private_bytes = $peakPrivate
        mapped_lexicon_bytes = $modelInfo.Length
        tip_private_working_set_delta = 'not_measured_until_real_host_smoke'
        cpu = $cpu
        computer = $computer
        os = $operatingSystem
        power_plan = $powerPlan
    } | ConvertTo-Json -Depth 6 |
        Set-Content -LiteralPath (Join-Path $artifactDir 'resource.json') -Encoding utf8

    $workspaceRevision = (& git rev-parse HEAD).Trim()
    $workspaceDirty = -not [string]::IsNullOrWhiteSpace((& git status --porcelain) -join '')
    [ordered]@{
        schema = 'cnime-m0-4-environment-v1'
        observed_utc = [DateTime]::UtcNow.ToString('o')
        workspace_revision = $workspaceRevision
        workspace_dirty = $workspaceDirty
        rustc = (& rustc --version).Trim()
        cargo = (& cargo --version).Trim()
        target = (& rustc -vV | Select-String '^host:').ToString().Split(':', 2)[1].Trim()
        cpu = $cpu
        computer = $computer
        os = $operatingSystem
        power_plan = $powerPlan
        model = $ModelPath
        model_bytes = $modelInfo.Length
        model_sha256 = (Get-FileHash -LiteralPath $ModelPath -Algorithm SHA256).Hash
        cases = $CasesPath
        cases_sha256 = (Get-FileHash -LiteralPath $CasesPath -Algorithm SHA256).Hash
        top_k = $TopK
        beam_width = $BeamWidth
        iterations = $Iterations
        reference_tier_claim = 'none; measured hardware is recorded and Low remains a separate gate'
    } | ConvertTo-Json -Depth 6 |
        Set-Content -LiteralPath (Join-Path $artifactDir 'environment.json') -Encoding utf8

    [ordered]@{
        status = 'passed'
        slice = 'M0.4d-offline-lexicon-gates'
        artifact_dir = $artifactDir
        quality = $quality
        benchmark = $benchmark
        file_bytes = $modelInfo.Length
        under_80_mib = $modelInfo.Length -le (80 * 1024 * 1024)
        low_reference_machine_gate = 'pending'
        real_tip_private_memory_gate = 'pending'
    } | ConvertTo-Json -Depth 8 |
        Set-Content -LiteralPath (Join-Path $artifactDir 'gate-result.json') -Encoding utf8

    Write-Host "M0.4 offline lexicon gates passed: $artifactDir" -ForegroundColor Green
}
finally {
    Pop-Location
}
