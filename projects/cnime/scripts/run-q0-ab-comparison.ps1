[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$BaselineEngineCurrentPath,
    [Parameter(Mandatory = $true)]
    [string]$CandidateEngineCurrentPath,
    [string]$CasesPath = (Join-Path $PSScriptRoot '..\benchmarks\data\keystroke-quality-v1.tsv'),
    [string]$ExclusionsPath = (Join-Path $PSScriptRoot '..\benchmarks\data\keystroke-quality-exclusions-v1.json'),
    [ValidateRange(5, 15)]
    [int]$Rounds = 5,
    [string]$OutputPath,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$baselineEngine = (Resolve-Path -LiteralPath $BaselineEngineCurrentPath).Path
$candidateEngine = (Resolve-Path -LiteralPath $CandidateEngineCurrentPath).Path
$sourceCases = (Resolve-Path -LiteralPath $CasesPath).Path
$exclusionsFile = (Resolve-Path -LiteralPath $ExclusionsPath).Path
if ([string]::IsNullOrWhiteSpace($OutputPath)) {
    $OutputPath = Join-Path $projectRoot (
        'artifacts\quality\{0}-q0-five-round-ab' -f (Get-Date -Format 'yyyyMMdd-HHmmss')
    )
}
$output = [IO.Path]::GetFullPath($OutputPath)
New-Item -ItemType Directory -Path $output -Force | Out-Null
$exclusionPolicy = Get-Content -LiteralPath $exclusionsFile -Raw | ConvertFrom-Json
if ([string]$exclusionPolicy.schema -ne 'cnime-keystroke-quality-exclusions-v1') {
    throw 'Q0 A/B exclusion policy is incompatible.'
}
$excludedCaseIds = @($exclusionPolicy.cases | ForEach-Object { [string]$_.case_id })
$sourceLines = @(Get-Content -LiteralPath $sourceCases)
$cases = Join-Path $output 'active-cases.tsv'
@(
    $sourceLines[0]
    $sourceLines[1..($sourceLines.Count - 1)] |
        Where-Object { ($_ -split "`t", 2)[0] -notin $excludedCaseIds }
) | Set-Content -LiteralPath $cases -Encoding utf8

if (-not $SkipBuild) {
    Push-Location $projectRoot
    try {
        cargo build --release --offline -p cnime-decode-ipc-probe -p cnime-eval
        if ($LASTEXITCODE -ne 0) { throw 'Q0 A/B tools failed to build.' }
    }
    finally {
        Pop-Location
    }
}

function Get-Median([double[]]$Values) {
    if ($Values.Count -eq 0) { throw 'Cannot calculate a median from an empty sample.' }
    $ordered = @($Values | Sort-Object)
    $middle = [Math]::Floor($ordered.Count / 2)
    if ($ordered.Count % 2 -eq 1) { return [double]$ordered[$middle] }
    return ([double]$ordered[$middle - 1] + [double]$ordered[$middle]) / 2.0
}

function Get-Metric([object]$Score, [string]$Metric) {
    switch ($Metric) {
        'overall_top1' { return [double]$Score.overall.final_top1 }
        'overall_recall5' { return [double]$Score.overall.final_recall_at_5 }
        'overall_mrr5' { return [double]$Score.overall.final_mrr_at_5 }
        'keystroke_saving' { return [double]$Score.overall.keystroke_saving_rate }
        'exact_top1' { return [double]$Score.by_input_mode.exact.final_top1 }
        'typo_top1' { return [double]$Score.by_input_mode.typo.final_top1 }
        'typo_recall5' { return [double]$Score.by_input_mode.typo.final_recall_at_5 }
        'latency_p50_us' { return [double]$Score.overall.latency_us.p50 }
        'latency_p95_us' { return [double]$Score.overall.latency_us.p95 }
        'latency_p99_us' { return [double]$Score.overall.latency_us.p99 }
        default { throw "Unknown Q0 A/B metric: $Metric" }
    }
}

$variants = [ordered]@{
    baseline = $baselineEngine
    candidate = $candidateEngine
}
$metrics = @(
    'overall_top1',
    'overall_recall5',
    'overall_mrr5',
    'keystroke_saving',
    'exact_top1',
    'typo_top1',
    'typo_recall5',
    'latency_p50_us',
    'latency_p95_us',
    'latency_p99_us'
)
$samples = [Collections.Generic.List[object]]::new()
$sampleLines = [Collections.Generic.List[string]]::new()
$sampleLines.Add(
    "round`torder`tvariant`tgeneration`tmetric`tvalue`tevidence_directory"
)

for ($round = 1; $round -le $Rounds; $round++) {
    $order = if ($round % 2 -eq 1) {
        @('baseline', 'candidate')
    } else {
        @('candidate', 'baseline')
    }
    for ($orderIndex = 0; $orderIndex -lt $order.Count; $orderIndex++) {
        $variant = $order[$orderIndex]
        $runDirectory = Join-Path $output (
            'round-{0:D2}-{1:D2}-{2}' -f $round, ($orderIndex + 1), $variant
        )
        & (Join-Path $PSScriptRoot 'run-q0-quality-baseline.ps1') `
            -EngineCurrentPath $variants[$variant] `
            -CasesPath $cases `
            -OutputPath $runDirectory `
            -SkipBuild
        if ($LASTEXITCODE -ne 0) {
            throw "Q0 A/B $variant round $round failed."
        }
        $score = Get-Content -LiteralPath (Join-Path $runDirectory 'keystroke-score.json') -Raw |
            ConvertFrom-Json
        $manifest = Get-Content -LiteralPath (Join-Path $runDirectory 'run-manifest.json') -Raw |
            ConvertFrom-Json
        foreach ($metric in $metrics) {
            $value = Get-Metric $score $metric
            $samples.Add([pscustomobject]@{
                round = $round
                order = $orderIndex + 1
                variant = $variant
                generation = [string]$manifest.engine_generation
                metric = $metric
                value = $value
                evidence_directory = $runDirectory
            })
            $sampleLines.Add(
                "$round`t$($orderIndex + 1)`t$variant`t$($manifest.engine_generation)" +
                "`t$metric`t$($value.ToString('R', [Globalization.CultureInfo]::InvariantCulture))" +
                "`t$runDirectory"
            )
        }
    }
}
$sampleLines | Set-Content -LiteralPath (Join-Path $output 'samples.tsv') -Encoding utf8

$summary = [ordered]@{}
foreach ($variant in $variants.Keys) {
    $metricSummary = [ordered]@{}
    foreach ($metric in $metrics) {
        $values = @(
            $samples |
                Where-Object { $_.variant -eq $variant -and $_.metric -eq $metric } |
                ForEach-Object { [double]$_.value }
        )
        $metricSummary[$metric] = [ordered]@{
            median = Get-Median $values
            min = ($values | Measure-Object -Minimum).Minimum
            max = ($values | Measure-Object -Maximum).Maximum
            samples = $values
        }
    }
    $summary[$variant] = $metricSummary
}

$paired = [ordered]@{}
foreach ($metric in $metrics) {
    $deltas = for ($round = 1; $round -le $Rounds; $round++) {
        $baseline = [double](
            $samples |
                Where-Object {
                    $_.round -eq $round -and
                    $_.variant -eq 'baseline' -and
                    $_.metric -eq $metric
                } |
                Select-Object -ExpandProperty value -First 1
        )
        $candidate = [double](
            $samples |
                Where-Object {
                    $_.round -eq $round -and
                    $_.variant -eq 'candidate' -and
                    $_.metric -eq $metric
                } |
                Select-Object -ExpandProperty value -First 1
        )
        $candidate - $baseline
    }
    $paired[$metric] = [ordered]@{
        median_delta = Get-Median $deltas
        deltas = @($deltas)
    }
}

$gates = @(
    [ordered]@{
        name = 'candidate-typo-top1-improves'
        passed = $summary.candidate.typo_top1.median -gt $summary.baseline.typo_top1.median
        detail = "baseline=$($summary.baseline.typo_top1.median) candidate=$($summary.candidate.typo_top1.median)"
    },
    [ordered]@{
        name = 'candidate-recall5-does-not-regress'
        passed =
            $summary.candidate.overall_recall5.median -ge
            $summary.baseline.overall_recall5.median
        detail = "baseline=$($summary.baseline.overall_recall5.median) candidate=$($summary.candidate.overall_recall5.median)"
    },
    [ordered]@{
        name = 'candidate-exact-top1-does-not-regress'
        passed = $summary.candidate.exact_top1.median -ge $summary.baseline.exact_top1.median
        detail = "baseline=$($summary.baseline.exact_top1.median) candidate=$($summary.candidate.exact_top1.median)"
    },
    [ordered]@{
        name = 'candidate-overall-p95-under-3ms'
        passed = $summary.candidate.latency_p95_us.median -le 3000
        detail = "candidate_median_us=$($summary.candidate.latency_p95_us.median)"
    },
    [ordered]@{
        name = 'candidate-overall-p99-under-25ms'
        passed = $summary.candidate.latency_p99_us.median -le 25000
        detail = "candidate_median_us=$($summary.candidate.latency_p99_us.median)"
    }
)
$passed = @($gates | Where-Object { -not $_.passed }).Count -eq 0
$result = [ordered]@{
    schema = 'cnime-q0-five-round-ab-v1'
    status = if ($passed) { 'passed' } else { 'failed' }
    measured_utc = [DateTime]::UtcNow.ToString('o')
    rounds = $Rounds
    interleaving = 'odd=baseline,candidate; even=candidate,baseline'
    cases = $cases
    cases_sha256 = (Get-FileHash -LiteralPath $cases -Algorithm SHA256).Hash
    source_cases = $sourceCases
    excluded_case_ids = $excludedCaseIds
    variants = $variants
    summary = $summary
    paired = $paired
    gates = $gates
    evidence_directory = $output
}
$result | ConvertTo-Json -Depth 12 |
    Set-Content -LiteralPath (Join-Path $output 'result.json') -Encoding utf8
if (-not $passed) {
    throw "Q0 five-round A/B gates failed; see $output"
}
Write-Output ($result | ConvertTo-Json -Depth 12 -Compress)
