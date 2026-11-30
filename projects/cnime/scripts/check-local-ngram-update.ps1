[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$BaselineModelPath,
    [Parameter(Mandatory)]
    [string]$CandidateModelPath,
    [Parameter(Mandatory)]
    [string]$BaselineTokenizedManifestPath,
    [Parameter(Mandatory)]
    [string]$CandidateTokenizedManifestPath,
    [string]$OutputPath
)

$ErrorActionPreference = 'Stop'

function Read-Json([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "JSON file is missing: $Path"
    }
    return Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json
}

function Resolve-MetricPath([string]$Root, [string]$Stem) {
    foreach ($name in @("$Stem.json", "$Stem-union.json")) {
        $candidate = Join-Path $Root $name
        if (Test-Path -LiteralPath $candidate -PathType Leaf) { return $candidate }
    }
    return $null
}

function Read-Metric([string]$Root, [string]$Stem) {
    $path = Resolve-MetricPath $Root $Stem
    if ($null -eq $path) { return $null }
    return Read-Json $path
}

$baselineModel = [IO.Path]::GetFullPath($BaselineModelPath)
$candidateModel = [IO.Path]::GetFullPath($CandidateModelPath)
$baselineTokenized = Read-Json ([IO.Path]::GetFullPath($BaselineTokenizedManifestPath))
$candidateTokenized = Read-Json ([IO.Path]::GetFullPath($CandidateTokenizedManifestPath))
$candidateManifest = Read-Json (Join-Path $candidateModel 'training-manifest.json')
if ($candidateManifest.tokenized_content_id -ne $candidateTokenized.tokenized_content_id) {
    throw 'Candidate model and tokenized corpus IDs do not match.'
}

$candidateValidation = Read-Metric $candidateModel 'validation-order5'
$candidateTest = Read-Metric $candidateModel 'test-order5'
$candidateProtocol = Read-Metric (Join-Path $candidateModel 'protocol-cases') 'next-word-score'
$baselineValidation = Read-Metric $baselineModel 'validation-order5'
$baselineTest = Read-Metric $baselineModel 'test-order5'
$baselineProtocol = Read-Metric (Join-Path $baselineModel 'protocol-cases') 'next-word-score'
if ($null -eq $candidateValidation -or $null -eq $candidateProtocol -or
    $null -eq $baselineValidation -or $null -eq $baselineProtocol) {
    throw 'Baseline or candidate metrics are incomplete.'
}

$validationSourceIdentical =
    $baselineTokenized.splits.validation.sha256 -eq
        $candidateTokenized.splits.validation.sha256
$validationDenominatorIdentical =
    [int64]$baselineValidation.cases -eq [int64]$candidateValidation.cases
$validationComparable = $validationSourceIdentical -and $validationDenominatorIdentical
$protocolComparable =
    [int64]$baselineProtocol.cases -eq [int64]$candidateProtocol.cases
$protocolPassed = $protocolComparable -and
    [double]$candidateProtocol.coverage -ge [double]$baselineProtocol.coverage -and
    [double]$candidateProtocol.top1 -ge [double]$baselineProtocol.top1 -and
    [double]$candidateProtocol.recall_at_3 -ge [double]$baselineProtocol.recall_at_3 -and
    [double]$candidateProtocol.mrr -ge [double]$baselineProtocol.mrr
$sizePassed = [int64]$candidateManifest.measurements.runtime_bytes -le 32MB
$validationDirectionalPassed = $validationSourceIdentical -and
    [double]$candidateValidation.recall_at_3 + 0.003 -ge
        [double]$baselineValidation.recall_at_3 -and
    [double]$candidateValidation.mrr_at_3 + 0.003 -ge
        [double]$baselineValidation.mrr_at_3

$comparison = [ordered]@{
    schema = 'cnime-local-ngram-comparison-v2'
    baseline_path = $baselineModel
    candidate_path = $candidateModel
    candidate_model_content_id = $candidateManifest.model_content_id
    validation_source_identical = $validationSourceIdentical
    validation_denominator_identical = $validationDenominatorIdentical
    validation_exactly_comparable = $validationComparable
    protocol_exactly_comparable = $protocolComparable
    baseline = [ordered]@{
        validation_order5 = $baselineValidation
        test_order5 = $baselineTest
        protocol = $baselineProtocol
    }
    candidate = [ordered]@{
        validation_order5 = $candidateValidation
        test_order5 = $candidateTest
        protocol = $candidateProtocol
    }
    deltas = [ordered]@{
        validation_recall_at_1 = [double]$candidateValidation.recall_at_1 -
            [double]$baselineValidation.recall_at_1
        validation_recall_at_3 = [double]$candidateValidation.recall_at_3 -
            [double]$baselineValidation.recall_at_3
        validation_mrr_at_3 = [double]$candidateValidation.mrr_at_3 -
            [double]$baselineValidation.mrr_at_3
        protocol_top1 = [double]$candidateProtocol.top1 -
            [double]$baselineProtocol.top1
        protocol_recall_at_3 = [double]$candidateProtocol.recall_at_3 -
            [double]$baselineProtocol.recall_at_3
        protocol_mrr = [double]$candidateProtocol.mrr -
            [double]$baselineProtocol.mrr
    }
    gates = [ordered]@{
        under_32_mib = $sizePassed
        locked_protocol_top1_recall3_and_mrr_not_worse = $protocolPassed
        same_source_validation_not_worse_with_0_3pp_tolerance =
            $validationDirectionalPassed
        exact_validation_denominator_required = $validationComparable
        promotion_recommended = $sizePassed -and $protocolPassed -and
            $validationDirectionalPassed -and $validationComparable
    }
    note = if ($validationComparable) {
        'Validation source and scored denominator are identical; baseline deltas are directly comparable.'
    } elseif ($validationSourceIdentical) {
        'Validation token text is identical, but vocabulary/OOV changes altered the scored denominator; deltas are directional only.'
    } else {
        'Validation preprocessing or membership changed; validation/test deltas are directional only.'
    }
}

if (-not [string]::IsNullOrWhiteSpace($OutputPath)) {
    $resolvedOutput = [IO.Path]::GetFullPath($OutputPath)
    New-Item -ItemType Directory -Path (Split-Path -Parent $resolvedOutput) -Force |
        Out-Null
    $comparison | ConvertTo-Json -Depth 12 |
        Set-Content -LiteralPath $resolvedOutput -Encoding utf8
}
Write-Output ($comparison | ConvertTo-Json -Depth 12 -Compress)
