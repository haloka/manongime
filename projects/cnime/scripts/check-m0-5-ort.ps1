[CmdletBinding()]
param(
    [ValidateSet('transformer-int8', 'transformer-fp32', 'gru-int8', 'gru-fp32')]
    [string]$Variant = 'transformer-int8'
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$runId = '{0}-ort-adapter' -f (Get-Date -Format 'yyyyMMdd-HHmmss')
$output = Join-Path $projectRoot "artifacts\m0-5\$runId"
New-Item -ItemType Directory -Path $output -Force | Out-Null

$runtimeResult = & (Join-Path $PSScriptRoot 'fetch-m0-5-runtime.ps1') | ConvertFrom-Json
$runtime = $runtimeResult.runtime_dll
$variantParts = $Variant.Split('-')
$architecture = $variantParts[0]
$quantization = $variantParts[1]
$modelDir = Join-Path $projectRoot "artifacts\neural\$architecture"
$modelName = if ($quantization -eq 'int8') { 'ranker.int8.onnx' } else { 'ranker.onnx' }
$model = Join-Path $modelDir $modelName
$config = Join-Path $modelDir 'config.json'
$vocab = Join-Path $modelDir 'vocab.json'
$python = Join-Path $projectRoot '.venv-cnime\Scripts\python.exe'
foreach ($path in @($runtime, $model, $config, $vocab, $python)) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "Missing M0.5 adapter input: $path"
    }
}

$cargo = (Get-Command cargo -ErrorAction Stop).Source
& $cargo build --release -p cnime-model-probe --offline
if ($LASTEXITCODE -ne 0) {
    throw 'Rust model probe release build failed.'
}
$probe = Join-Path $projectRoot 'target\release\cnime-model-probe.exe'

function Invoke-BoundedProcess {
    param(
        [Parameter(Mandatory)][string]$FilePath,
        [Parameter(Mandatory)][string[]]$Arguments,
        [Parameter(Mandatory)][string]$Stem,
        [int]$TimeoutMs = 15000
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
    $start.Environment['PYTHONPATH'] = Join-Path $projectRoot 'python'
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
        StdoutPath = $stdout
        StderrPath = $stderr
    }
}

$contexts = @(
    [pscustomobject]@{ Id = 'technology'; Text = '这个系统使用'; Expected = '先进' },
    [pscustomobject]@{ Id = 'technology-variation'; Text = '这次系统使用'; Expected = '先进' },
    [pscustomobject]@{ Id = 'finance'; Text = '公司账户需要'; Expected = '现金' }
)
$parity = [Collections.Generic.List[object]]::new()
foreach ($case in $contexts) {
    $rust = Invoke-BoundedProcess -FilePath $probe -Arguments @(
        $runtime, $model, $config, $vocab, $case.Text
    ) -Stem "rust-$($case.Id)"
    if ($rust.ExitCode -ne 0) {
        throw "Rust probe failed for $($case.Id): $($rust.Stderr)"
    }
    $pythonRun = Invoke-BoundedProcess -FilePath $python -Arguments @(
        '-m', 'cnime_train.probe',
        '--model', $model,
        '--model-dir', $modelDir,
        '--context', $case.Text
    ) -Stem "python-$($case.Id)"
    if ($pythonRun.ExitCode -ne 0) {
        throw "Python parity probe failed for $($case.Id): $($pythonRun.Stderr)"
    }
    $rustValue = $rust.Stdout | ConvertFrom-Json
    $pythonValue = $pythonRun.Stdout | ConvertFrom-Json
    if (@($rustValue.scores).Count -ne 5 -or
        @($pythonValue.scores).Count -ne 5 -or
        $rustValue.selected_text -ne $case.Expected -or
        $pythonValue.selected_text -ne $case.Expected -or
        $rustValue.selected_text -ne $pythonValue.selected_text) {
        throw "Ranking parity failed for $($case.Id)."
    }
    $maximumError = 0.0
    foreach ($rustScore in $rustValue.scores) {
        $pythonScore = $pythonValue.scores | Where-Object { $_.text -eq $rustScore.text } | Select-Object -First 1
        if ($null -eq $pythonScore) {
            throw "Python output omitted candidate $($rustScore.text)."
        }
        $maximumError = [Math]::Max(
            $maximumError,
            [Math]::Abs([double]$rustScore.score - [double]$pythonScore.score)
        )
    }
    if ($maximumError -gt 0.05) {
        throw "Rust/Python score difference exceeds 0.05 for $($case.Id): $maximumError"
    }
    $parity.Add([pscustomobject]@{
        case_id = $case.Id
        expected = $case.Expected
        selected = $rustValue.selected_text
        candidate_count = @($rustValue.scores).Count
        rust_inference_us = [int64]$rustValue.inference_us
        python_runtime = $pythonValue.runtime_version
        maximum_score_error = $maximumError
    })
}

$missingRuntime = Invoke-BoundedProcess -FilePath $probe -Arguments @(
    (Join-Path $output 'missing-onnxruntime.dll'), $model, $config, $vocab, '这个系统使用'
) -Stem 'fault-missing-runtime'
if ($missingRuntime.ExitCode -eq 0) {
    throw 'Missing runtime unexpectedly succeeded.'
}

$corruptModel = Join-Path $output 'corrupt-model.onnx'
$modelBytes = [IO.File]::ReadAllBytes($model)
[IO.File]::WriteAllBytes($corruptModel, $modelBytes[0..127])
$corrupt = Invoke-BoundedProcess -FilePath $probe -Arguments @(
    $runtime, $corruptModel, $config, $vocab, '这个系统使用'
) -Stem 'fault-corrupt-model'
if ($corrupt.ExitCode -eq 0) {
    throw 'Corrupt model unexpectedly succeeded.'
}

$badConfig = Join-Path $output 'bad-config.json'
Set-Content -LiteralPath $badConfig -Value '{}' -Encoding utf8
$invalidConfig = Invoke-BoundedProcess -FilePath $probe -Arguments @(
    $runtime, $model, $badConfig, $vocab, '这个系统使用'
) -Stem 'fault-invalid-config'
if ($invalidConfig.ExitCode -eq 0) {
    throw 'Invalid config unexpectedly succeeded.'
}

$result = [ordered]@{
    schema_version = 1
    run_id = $runId
    variant = $Variant
    rust_binding = 'ort 2.0.0-rc.12'
    rust_msrv = '1.88'
    runtime_version = '1.24.4'
    runtime_dll = $runtime
    runtime_sha256 = (Get-FileHash -LiteralPath $runtime -Algorithm SHA256).Hash.ToUpperInvariant()
    model = $model
    model_sha256 = (Get-FileHash -LiteralPath $model -Algorithm SHA256).Hash.ToUpperInvariant()
    config_sha256 = (Get-FileHash -LiteralPath $config -Algorithm SHA256).Hash.ToUpperInvariant()
    vocab_sha256 = (Get-FileHash -LiteralPath $vocab -Algorithm SHA256).Hash.ToUpperInvariant()
    parity = @($parity)
    faults = [ordered]@{
        missing_runtime_exit = $missingRuntime.ExitCode
        corrupt_model_exit = $corrupt.ExitCode
        invalid_config_exit = $invalidConfig.ExitCode
    }
    passed = $true
    completed_utc = [DateTime]::UtcNow.ToString('o')
}
$resultPath = Join-Path $output 'result.json'
$result | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $resultPath -Encoding utf8
Write-Output "M0.5 ORT adapter gate passed: $resultPath"
