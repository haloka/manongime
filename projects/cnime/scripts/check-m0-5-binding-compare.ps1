[CmdletBinding()]
param(
    [ValidateRange(100, 10000)]
    [int]$Iterations = 1000
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$runId = '{0}-ort-binding-compare' -f (Get-Date -Format 'yyyyMMdd-HHmmss')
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
        throw "Missing M0.5 binding-comparison input: $path"
    }
}

$cargo = (Get-Command cargo -ErrorAction Stop).Source
& $cargo build --release -p cnime-ort-capi-probe --offline
if ($LASTEXITCODE -ne 0) {
    throw 'C API comparison probe release build failed.'
}
$probe = Join-Path $projectRoot 'target\release\cnime-ort-capi-probe.exe'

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

$comparisonRun = Invoke-BoundedProcess -FilePath $probe -Arguments @(
    $runtime, $model, $config, $vocab, [string]$Iterations
) -Stem 'comparison'
if ($comparisonRun.ExitCode -ne 0) {
    throw "Binding comparison failed: $($comparisonRun.Stderr)"
}
$comparison = $comparisonRun.Stdout | ConvertFrom-Json
if ($comparison.runtime_version -ne '1.24.4' -or
    [int]$comparison.runtime_api_version -ne 24 -or
    [int]$comparison.required_c_api_function_count -ne 28) {
    throw 'Binding comparison used an unexpected runtime or C API surface.'
}
if ([int64]$comparison.ort_session_load_us -gt 1200000 -or
    [int64]$comparison.direct_c_api_session_load_us -gt 1200000) {
    throw 'A binding session load exceeded the 1.2 second M0.5 gate.'
}
foreach ($case in $comparison.cases) {
    if ($case.selected -ne $case.expected -or [double]$case.maximum_score_error -gt 0.00001) {
        throw "Binding parity failed for $($case.case_id)."
    }
    if ([int64]$case.ort.p95_us -gt 30000 -or
        [int64]$case.direct_c_api.p95_us -gt 30000) {
        throw "Binding hot P95 exceeded 30 ms for $($case.case_id)."
    }
}

$coldProcesses = [Collections.Generic.List[object]]::new()
for ($round = 1; $round -le 3; $round++) {
    $order = if ($round % 2 -eq 1) {
        @('direct-cold', 'ort-cold')
    }
    else {
        @('ort-cold', 'direct-cold')
    }
    foreach ($backend in $order) {
        $coldRun = Invoke-BoundedProcess -FilePath $probe -Arguments @(
            $runtime, $model, $config, $vocab, '1', $backend
        ) -Stem ('cold-{0}-round-{1:D2}' -f $backend, $round)
        if ($coldRun.ExitCode -ne 0) {
            throw "$backend cold process failed in round ${round}: $($coldRun.Stderr)"
        }
        $cold = $coldRun.Stdout | ConvertFrom-Json
        if ($cold.selected -ne '先进' -or
            [int64]$cold.service_ready_us -gt 1200000) {
            throw "$backend cold process failed its result or 1.2 second gate in round $round."
        }
        $coldProcesses.Add([pscustomobject]@{
            round = $round
            backend = $backend
            session_load_us = [int64]$cold.session_load_us
            first_inference_us = [int64]$cold.first_inference_us
            service_ready_us = [int64]$cold.service_ready_us
            selected = $cold.selected
        })
    }
}

$missingRuntime = Invoke-BoundedProcess -FilePath $probe -Arguments @(
    (Join-Path $output 'missing-onnxruntime.dll'), $model, $config, $vocab, '1'
) -Stem 'fault-missing-runtime'
if ($missingRuntime.ExitCode -eq 0) {
    throw 'Direct C API probe unexpectedly accepted a missing runtime.'
}

$corruptModel = Join-Path $output 'corrupt-model.onnx'
$modelBytes = [IO.File]::ReadAllBytes($model)
[IO.File]::WriteAllBytes($corruptModel, $modelBytes[0..127])
$corrupt = Invoke-BoundedProcess -FilePath $probe -Arguments @(
    $runtime, $corruptModel, $config, $vocab, '1'
) -Stem 'fault-corrupt-model'
if ($corrupt.ExitCode -eq 0) {
    throw 'Direct C API probe unexpectedly accepted a corrupt model.'
}

$source = Join-Path $projectRoot 'tools\cnime-ort-capi-probe\src\main.rs'
$sourceLines = @(Get-Content -LiteralPath $source)
$unsafeBlockCount = @(
    Select-String -LiteralPath $source -Pattern '\bunsafe\s*\{' -AllMatches |
        ForEach-Object { $_.Matches }
).Count
$safetyCommentCount = @(
    Select-String -LiteralPath $source -Pattern 'SAFETY:' -AllMatches |
        ForEach-Object { $_.Matches }
).Count
if ($unsafeBlockCount -eq 0 -or $safetyCommentCount -lt $unsafeBlockCount) {
    throw 'Direct C API unsafe audit scope is missing SAFETY documentation.'
}

$ortTreePath = Join-Path $output 'ort-dependency-tree.txt'
$directTreePath = Join-Path $output 'comparison-harness-dependency-tree.txt'
(& $cargo tree -p ime-model-ort --offline | Out-String) |
    Set-Content -LiteralPath $ortTreePath -Encoding utf8
(& $cargo tree -p cnime-ort-capi-probe --offline | Out-String) |
    Set-Content -LiteralPath $directTreePath -Encoding utf8
if ($LASTEXITCODE -ne 0) {
    throw 'Could not record binding dependency trees.'
}

$result = [ordered]@{
    schema_version = 1
    run_id = $runId
    condition = [ordered]@{
        machine = $env:COMPUTERNAME
        runtime_version = '1.24.4'
        runtime_api_version = 24
        runtime_sha256 = (Get-FileHash -LiteralPath $runtime -Algorithm SHA256).Hash.ToUpperInvariant()
        model_sha256 = (Get-FileHash -LiteralPath $model -Algorithm SHA256).Hash.ToUpperInvariant()
        config_sha256 = (Get-FileHash -LiteralPath $config -Algorithm SHA256).Hash.ToUpperInvariant()
        vocab_sha256 = (Get-FileHash -LiteralPath $vocab -Algorithm SHA256).Hash.ToUpperInvariant()
        iterations_per_case = $Iterations
        warmup_requests_per_case = [int]$comparison.warmup_requests_per_case
        interleaved = [bool]$comparison.interleaved
    }
    comparison = $comparison
    cold_processes = @($coldProcesses)
    direct_c_api_audit = [ordered]@{
        raw_declaration_source = 'ort-sys 2.0.0-rc.12; project owns loading, RAII, errors, tensors, schema checks, and calls'
        required_function_count = [int]$comparison.required_c_api_function_count
        probe_source_lines = $sourceLines.Count
        unsafe_block_count = $unsafeBlockCount
        safety_comment_count = $safetyCommentCount
        runtime_dependencies = @('libloading 0.9.0', 'ort-sys 2.0.0-rc.12')
        note = 'The comparison harness also links the community ort adapter so both paths run interleaved in one process.'
    }
    faults = [ordered]@{
        missing_runtime_exit = $missingRuntime.ExitCode
        corrupt_model_exit = $corrupt.ExitCode
    }
    passed = $true
    completed_utc = [DateTime]::UtcNow.ToString('o')
}
$resultPath = Join-Path $output 'result.json'
$result | ConvertTo-Json -Depth 12 |
    Set-Content -LiteralPath $resultPath -Encoding utf8
Write-Output "M0.5 binding comparison passed: $resultPath"
