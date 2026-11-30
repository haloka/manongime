[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$FtrlResultPath,
    [Parameter(Mandatory = $true)]
    [string]$NeuralModelDirectory,
    [Parameter(Mandatory = $true)]
    [string]$InstallSetPath,
    [Parameter(Mandatory = $true)]
    [string]$EngineCheckResultPath,
    [Parameter(Mandatory = $true)]
    [string]$AutomaticGateResultPath,
    [string]$OutputRoot
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\m0-5-install-set.ps1')
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $projectRoot 'artifacts\quality'
}
$output = Join-Path ([IO.Path]::GetFullPath($OutputRoot)) (
    (Get-Date -Format 'yyyyMMdd-HHmmss') + '-q0-ranker-engineering-closure'
)
New-Item -ItemType Directory -Path $output -Force | Out-Null

$ftrlPath = (Resolve-Path -LiteralPath $FtrlResultPath).Path
$neuralRoot = (Resolve-Path -LiteralPath $NeuralModelDirectory).Path
$installRoot = (Resolve-Path -LiteralPath $InstallSetPath).Path
$enginePath = (Resolve-Path -LiteralPath $EngineCheckResultPath).Path
$automaticPath = (Resolve-Path -LiteralPath $AutomaticGateResultPath).Path
$metricsPath = Join-Path $neuralRoot 'metrics.json'
$quantizationPath = Join-Path $neuralRoot 'ranker.int8.quantize.json'
foreach ($path in @($metricsPath, $quantizationPath)) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "Q0 ranker closure input is missing: $path"
    }
}

$ftrl = Get-Content -LiteralPath $ftrlPath -Raw | ConvertFrom-Json
$metrics = Get-Content -LiteralPath $metricsPath -Raw | ConvertFrom-Json
$quantization = Get-Content -LiteralPath $quantizationPath -Raw | ConvertFrom-Json
$engine = Get-Content -LiteralPath $enginePath -Raw | ConvertFrom-Json
$automatic = Get-Content -LiteralPath $automaticPath -Raw | ConvertFrom-Json
$install = Get-CnimeM05ValidatedInstallSet $installRoot

function Test-EngineCase([string]$Name) {
    return @(
        $engine.tests |
            Where-Object { $_.name -eq $Name -and [bool]$_.passed }
    ).Count -eq 1
}

$checks = @(
    [ordered]@{
        name = 'ftrl-baseline-trained-evaluated-and-calibrated'
        passed =
            [string]$ftrl.status -eq 'engineering-passed' -and
            [int]$ftrl.feature_schema -eq 2 -and
            $null -ne $ftrl.test.calibration
        detail = $ftrlPath
    },
    [ordered]@{
        name = 'dataset-governance-blocks-synthetic-promotion'
        passed =
            [string]$ftrl.product_quality_promotion -eq 'blocked' -and
            -not [bool]$metrics.dataset_governance.eligible_for_product_quality_claim
        detail = "blockers=$(@($metrics.dataset_governance.promotion_blockers).Count)"
    },
    [ordered]@{
        name = 'transformer-trained-on-frozen-splits'
        passed =
            [string]$metrics.architecture -eq 'transformer' -and
            [int]$metrics.parameter_count -gt 0 -and
            [int]$metrics.splits.test.cases -gt 0
        detail =
            "parameters=$($metrics.parameter_count) best_epoch=$($metrics.best_epoch) " +
            "test_top1=$($metrics.splits.test.top1)"
    },
    [ordered]@{
        name = 'onnx-int8-export-parity'
        passed =
            [bool]$quantization.sample_top1_equal -and
            [int64]$quantization.int8_bytes -lt [int64]$quantization.float_bytes
        detail =
            "int8_bytes=$($quantization.int8_bytes) " +
            "ratio=$($quantization.size_ratio) max_abs_error=$($quantization.max_abs_error)"
    },
    [ordered]@{
        name = 'content-addressed-package-validates'
        passed =
            [string]$install.payload_id -eq
                (Split-Path -Leaf $installRoot) -and
            [string]$automatic.install_set -eq $installRoot
        detail = $installRoot
    },
    [ordered]@{
        name = 'runtime-loads-pinned-generation'
        passed =
            [string]$engine.status -eq 'passed' -and
            (Test-EngineCase 'host_consumes_and_hash_validates_current_manifest') -and
            (Test-EngineCase 'scoped_engine_decodes_and_rejects_unavailable_generation')
        detail = [string]$engine.evidence_directory
    },
    [ordered]@{
        name = 'hot-switch-and-explicit-rollback'
        passed =
            (Test-EngineCase 'atomic_switch_retains_previous_generation') -and
            (Test-EngineCase 'explicit_rollback_restores_previous_generation') -and
            (Test-EngineCase 'repeated_atomic_switches_never_expose_partial_json')
        detail = [string]$engine.evidence_directory
    },
    [ordered]@{
        name = 'corruption-and-interruption-keep-serviceable-generation'
        passed =
            (Test-EngineCase 'pre_replace_interruption_keeps_old_generation') -and
            (Test-EngineCase 'referenced_file_hash_tamper_is_rejected')
        detail = [string]$engine.evidence_directory
    },
    [ordered]@{
        name = 'expanded-runtime-quality-gate-passes'
        passed =
            [string]$automatic.status -eq 'passed' -and
            [double]$automatic.stress_score.final_recall_at_5 -eq 1.0
        detail = $automaticPath
    }
)
$passed = @($checks | Where-Object { -not [bool]$_.passed }).Count -eq 0
$result = [ordered]@{
    schema = 'cnime-q0-ranker-engineering-closure-v1'
    status = if ($passed) { 'engineering-passed' } else { 'failed' }
    product_quality_promotion = 'blocked'
    product_quality_claim = $false
    promotion_blockers = @($metrics.dataset_governance.promotion_blockers)
    model = [ordered]@{
        architecture = [string]$metrics.architecture
        parameter_count = [int]$metrics.parameter_count
        int8_bytes = [int64]$quantization.int8_bytes
        model_payload_id = [string]$install.manifest.model_payload_id
        install_set_payload_id = [string]$install.payload_id
    }
    checks = $checks
    evidence = [ordered]@{
        ftrl = $ftrlPath
        neural = $neuralRoot
        install_set = $installRoot
        engine = $enginePath
        automatic_gate = $automaticPath
    }
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
    evidence_directory = $output
}
$resultPath = Join-Path $output 'result.json'
$result | ConvertTo-Json -Depth 10 |
    Set-Content -LiteralPath $resultPath -Encoding utf8
if (-not $passed) {
    throw "Q0 ranker engineering closure failed; see $resultPath"
}
$result | ConvertTo-Json -Depth 10 -Compress
