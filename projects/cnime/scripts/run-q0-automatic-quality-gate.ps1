[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$EngineCurrentPath,
    [Parameter(Mandatory = $true)]
    [string]$InstallSetPath,
    [string]$BaseCasesPath = (Join-Path $PSScriptRoot '..\benchmarks\data\keystroke-quality-v1.tsv'),
    [string]$AdditionalCasesPath = (Join-Path $PSScriptRoot '..\benchmarks\data\keystroke-quality-q0-additions.tsv'),
    [string]$ExclusionsPath = (Join-Path $PSScriptRoot '..\benchmarks\data\keystroke-quality-exclusions-v1.json'),
    [string]$LabelReviewPath = (Join-Path $PSScriptRoot '..\benchmarks\data\keystroke-label-review-v1.json'),
    [ValidateRange(5, 20)]
    [int]$StressRounds = 5,
    [string]$OutputRoot,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\resolve-tools.ps1')
. (Join-Path $PSScriptRoot 'lib\m0-5-install-set.ps1')
$engineCurrent = (Resolve-Path -LiteralPath $EngineCurrentPath).Path
$installSet = (Resolve-Path -LiteralPath $InstallSetPath).Path
$validatedInstallSet = Get-CnimeM05ValidatedInstallSet $installSet
$baseCases = (Resolve-Path -LiteralPath $BaseCasesPath).Path
$additionalCases = (Resolve-Path -LiteralPath $AdditionalCasesPath).Path
$exclusionsFile = (Resolve-Path -LiteralPath $ExclusionsPath).Path
$labelReviewFile = (Resolve-Path -LiteralPath $LabelReviewPath).Path
$exclusionPolicy = Get-Content -LiteralPath $exclusionsFile -Raw | ConvertFrom-Json
if ([string]$exclusionPolicy.schema -ne 'cnime-keystroke-quality-exclusions-v1') {
    throw 'Q0 quality exclusion policy is incompatible.'
}
$excludedCaseIds = @($exclusionPolicy.cases | ForEach-Object { [string]$_.case_id })
$labelReview = Get-Content -LiteralPath $labelReviewFile -Raw | ConvertFrom-Json
if ([string]$labelReview.schema -ne 'cnime-keystroke-label-review-v1') {
    throw 'Q0 keystroke label review is incompatible.'
}
$baseSourceRows = @(Import-Csv -LiteralPath $baseCases -Delimiter "`t")
if ([int]$labelReview.reviewed_case_count -ne @($baseSourceRows).Count) {
    throw 'Q0 keystroke label review does not match the base corpus.'
}
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $projectRoot 'artifacts\quality'
}
$output = Join-Path ([IO.Path]::GetFullPath($OutputRoot)) (
    (Get-Date -Format 'yyyyMMdd-HHmmss') + '-q0-automatic-gate'
)
New-Item -ItemType Directory -Path $output -Force | Out-Null

$cargo = Resolve-CnimeCargo -Required
if (-not $SkipBuild) {
    Push-Location $projectRoot
    try {
        & $cargo build --release --offline `
            -p ime-host-windows `
            -p cnime-decode-ipc-probe `
            -p cnime-eval `
            -p cnime-lexicon
        if ($LASTEXITCODE -ne 0) {
            throw 'Q0 automatic gate tools failed to build.'
        }
    }
    finally {
        Pop-Location
    }
}

function New-CombinedCases {
    param(
        [string]$Base,
        [string]$Additional,
        [string]$Destination,
        [string[]]$ExcludedCaseIds,
        [pscustomobject]$LabelReview
    )
    $baseLines = @(Get-Content -LiteralPath $Base)
    $additionalLines = @(Get-Content -LiteralPath $Additional)
    if ($baseLines.Count -lt 2 -or
        $additionalLines.Count -lt 2 -or
        $baseLines[0] -ne $additionalLines[0]) {
        throw 'Q0 corpus headers are missing or incompatible.'
    }
    @(
        $baseLines[0]
        @($baseLines[1..($baseLines.Count - 1)] +
            $additionalLines[1..($additionalLines.Count - 1)]) |
            Where-Object { ($_ -split "`t", 2)[0] -notin $ExcludedCaseIds }
    ) |
        Set-Content -LiteralPath $Destination -Encoding utf8
    $rows = @(Import-Csv -LiteralPath $Destination -Delimiter "`t")
    foreach ($correction in @($LabelReview.gold_corrections)) {
        $reviewedRows = @(
            $rows | Where-Object { [string]$_.case_id -eq [string]$correction.case_id }
        )
        if (@($reviewedRows).Count -ne 1) {
            throw "Q0 label correction references a missing or duplicate case: $($correction.case_id)"
        }
        $reviewed = $reviewedRows[0]
        if (([string]$reviewed.actions).Replace('|', '') -ne [string]$correction.input -or
            [string]$reviewed.target_text -ne [string]$correction.previous -or
            [string]::IsNullOrWhiteSpace([string]$correction.corrected)) {
            throw "Q0 label correction no longer matches its source case: $($correction.case_id)"
        }
        $reviewed.target_text = [string]$correction.corrected
    }
    $columns = $baseLines[0] -split "`t"
    $reviewedLines = [Collections.Generic.List[string]]::new()
    $reviewedLines.Add($baseLines[0])
    foreach ($row in $rows) {
        $fields = @($columns | ForEach-Object { [string]$row.$_ })
        if (@($fields | Where-Object { $_.Contains("`t") -or $_.Contains("`r") -or $_.Contains("`n") }).Count -ne 0) {
            throw 'Q0 reviewed corpus contains an invalid field.'
        }
        $reviewedLines.Add($fields -join "`t")
    }
    $reviewedLines | Set-Content -LiteralPath $Destination -Encoding utf8
    $duplicates = @(
        $rows |
            Group-Object case_id |
            Where-Object Count -gt 1
    )
    if ($duplicates.Count -ne 0) {
        throw "Q0 corpus contains duplicate case IDs: $($duplicates.Name -join ', ')"
    }
    return $rows
}

function New-StressCases {
    param(
        [string]$Source,
        [string]$Destination,
        [int]$Rounds
    )
    $lines = @(Get-Content -LiteralPath $Source)
    $outputLines = [Collections.Generic.List[string]]::new()
    $outputLines.Add($lines[0])
    for ($round = 1; $round -le $Rounds; $round++) {
        foreach ($line in $lines[1..($lines.Count - 1)]) {
            $fields = $line -split "`t", 2
            $outputLines.Add(
                ('{0}-STRESS-{1:D2}' -f $fields[0], $round) + "`t" + $fields[1]
            )
        }
    }
    $outputLines | Set-Content -LiteralPath $Destination -Encoding utf8
}

function Invoke-CheckedCargoTest {
    param(
        [string]$Name,
        [string[]]$Arguments,
        [Collections.Generic.List[string]]$Log
    )
    $Log.Add("=== $Name ===")
    Push-Location $projectRoot
    try {
        $testOutput = @(& $cargo @Arguments 2>&1)
        $exitCode = $LASTEXITCODE
    }
    finally {
        Pop-Location
    }
    foreach ($line in $testOutput) {
        $Log.Add([string]$line)
    }
    if ($exitCode -ne 0) {
        throw "Q0 safety test failed: $Name"
    }
}

$combinedCases = Join-Path $output 'keystroke-quality-q0.tsv'
$rows = @(New-CombinedCases $baseCases $additionalCases $combinedCases $excludedCaseIds $labelReview)
$stressCases = Join-Path $output 'keystroke-quality-q0-stress.tsv'
New-StressCases $combinedCases $stressCases $StressRounds
$stressRows = @(Import-Csv -LiteralPath $stressCases -Delimiter "`t")

$semanticOutput = Join-Path $output 'semantic'
& (Join-Path $PSScriptRoot 'run-q0-quality-baseline.ps1') `
    -EngineCurrentPath $engineCurrent `
    -CasesPath $combinedCases `
    -OutputPath $semanticOutput `
    -SkipBuild
if ($LASTEXITCODE -ne 0) { throw 'Q0 semantic quality replay failed.' }

$stressOutput = Join-Path $output 'stress'
& (Join-Path $PSScriptRoot 'run-q0-quality-baseline.ps1') `
    -EngineCurrentPath $engineCurrent `
    -CasesPath $stressCases `
    -OutputPath $stressOutput `
    -SkipBuild
if ($LASTEXITCODE -ne 0) { throw 'Q0 stress quality replay failed.' }

$semanticScore = Get-Content -LiteralPath (Join-Path $semanticOutput 'keystroke-score.json') -Raw |
    ConvertFrom-Json
$stressScore = Get-Content -LiteralPath (Join-Path $stressOutput 'keystroke-score.json') -Raw |
    ConvertFrom-Json
$stressManifest = Get-Content -LiteralPath (Join-Path $stressOutput 'run-manifest.json') -Raw |
    ConvertFrom-Json

$termAuditInput = Join-Path $output 'target-terms.tsv'
$termAuditLines = [Collections.Generic.List[string]]::new()
$termAuditLines.Add("case_id`tterm")
foreach ($row in $rows) {
    $caseId = [string]$row.case_id
    $term = [string]$row.target_text
    if ([string]::IsNullOrWhiteSpace($caseId) -or
        [string]::IsNullOrWhiteSpace($term) -or
        $caseId.Contains("`t") -or
        $term.Contains("`t")) {
        throw 'Q0 target term audit contains an invalid field.'
    }
    $termAuditLines.Add($caseId + "`t" + $term)
}
$termAuditLines | Set-Content -LiteralPath $termAuditInput -Encoding utf8
$termAuditOutput = Join-Path $output 'lexical-oov'
$lexiconTool = Join-Path $projectRoot 'target\release\cnime-lexicon.exe'
$termAuditText = @(
    & $lexiconTool audit-terms `
        --model ([string]$validatedInstallSet.lexicon) `
        --terms $termAuditInput `
        --out $termAuditOutput 2>&1
)
if ($LASTEXITCODE -ne 0) {
    throw "Q0 lexical OOV audit failed: $($termAuditText -join ' ')"
}
$termAuditJson = @(
    $termAuditText |
        Where-Object { [string]$_ -like '{*' } |
        Select-Object -Last 1
)
if ($termAuditJson.Count -ne 1) {
    throw 'Q0 lexical OOV audit did not return a machine-readable result.'
}
$lexicalOov = [string]$termAuditJson[0] | ConvertFrom-Json

$candidateTierText = @(
    & (Join-Path $PSScriptRoot 'check-product-candidate-tiers.ps1') `
        -EngineCurrent $engineCurrent `
        -StartupWaitMilliseconds 10000
)
if ($LASTEXITCODE -ne 0) {
    throw "Q0 product candidate-tier gate failed: $($candidateTierText -join ' ')"
}
$candidateTierJoined = $candidateTierText -join "`n"
$candidateTier = $candidateTierJoined | ConvertFrom-Json
$candidateTierPath = Join-Path $output 'candidate-tier.json'
$candidateTier | ConvertTo-Json -Depth 8 |
    Set-Content -LiteralPath $candidateTierPath -Encoding utf8

$safetyLog = [Collections.Generic.List[string]]::new()
Invoke-CheckedCargoTest 'pinyin-malicious-and-oversized' @(
    'test', '--offline', '-p', 'ime-pinyin', 'invalid_and_oversized_inputs_are_bounded'
) $safetyLog
Invoke-CheckedCargoTest 'mixed-english-inline-uppercase' @(
    'test', '--offline', '-p', 'ime-core', 'inline_uppercase_ascii_stays_inside_chinese_composition'
) $safetyLog
Invoke-CheckedCargoTest 'raw-composition-limit' @(
    'test', '--offline', '-p', 'ime-core', 'raw_input_is_bounded'
) $safetyLog
Invoke-CheckedCargoTest 'protocol-buffer-limit' @(
    'test', '--offline', '-p', 'ime-ipc-protocol', 'decoder_buffer_is_hard_bounded'
) $safetyLog
Invoke-CheckedCargoTest 'deterministic-arbitrary-protocol-bytes' @(
    'test', '--offline', '-p', 'ime-ipc-protocol',
    'typed_payload_decoders_do_not_panic_on_deterministic_arbitrary_bytes'
) $safetyLog
$safetyLogPath = Join-Path $output 'safety-tests.log'
$safetyLog | Set-Content -LiteralPath $safetyLogPath -Encoding utf8

$userDataOutput = @(
    & (Join-Path $PSScriptRoot 'run-q0-user-data-check.ps1') -OutputRoot $output
)
$userDataJson = @(
    $userDataOutput |
        Where-Object { [string]$_ -like '{*' } |
        Select-Object -Last 1
)
if ($userDataJson.Count -ne 1) {
    throw 'Q0 user-data check did not return a machine-readable result.'
}
$userData = [string]$userDataJson[0] | ConvertFrom-Json

$engineCheckOutput = @(
    & (Join-Path $PSScriptRoot 'check-m0-7-engine-current.ps1') `
        -InstallSetPath $installSet `
        -ArtifactsRoot (Join-Path $output 'engine-current') `
        -SkipBuild
)
$engineCheckJson = @(
    $engineCheckOutput |
        Where-Object { [string]$_ -like '{*' } |
        Select-Object -Last 1
)
if ($engineCheckJson.Count -ne 1) {
    throw 'Q0 engine-current check did not return a machine-readable result.'
}
$engineCheck = [string]$engineCheckJson[0] | ConvertFrom-Json

function Test-EngineCase([string]$Name) {
    return @(
        $engineCheck.tests |
            Where-Object { $_.name -eq $Name -and [bool]$_.passed }
    ).Count -eq 1
}

$gates = @(
    [ordered]@{
        name = 'semantic-corpus-expanded'
        passed = $rows.Count -ge 110
        detail = "cases=$($rows.Count)"
    },
    [ordered]@{
        name = 'overall-top1-at-least-90-percent'
        passed = [double]$semanticScore.overall.final_top1 -ge 0.90
        detail = "top1=$($semanticScore.overall.final_top1)"
    },
    [ordered]@{
        name = 'overall-recall-at-5-complete'
        passed = [double]$semanticScore.overall.final_recall_at_5 -eq 1.0
        detail = "recall5=$($semanticScore.overall.final_recall_at_5)"
    },
    [ordered]@{
        name = 'lexical-oov-under-10-percent'
        passed =
            [string]$lexicalOov.status -eq 'passed' -and
            [int]$lexicalOov.terms -eq $rows.Count -and
            [double]$lexicalOov.oov_rate -le 0.10
        detail =
            "present=$($lexicalOov.present) oov=$($lexicalOov.oov) " +
            "rate=$($lexicalOov.oov_rate)"
    },
    [ordered]@{
        name = 'unresolved-oov-at-5-zero'
        passed = [double]$semanticScore.overall.final_recall_at_5 -eq 1.0
        detail =
            "unresolved=$($rows.Count - [int]([double]$semanticScore.overall.final_recall_at_5 * $rows.Count))"
    },
    [ordered]@{
        name = 'historical-pseudoword-exposure-zero'
        passed =
            [string]$candidateTier.status -eq 'passed' -and
            [int]$candidateTier.pseudoword_opportunities -ge 25 -and
            [int]$candidateTier.pseudoword_exposures -eq 0 -and
            [double]$candidateTier.pseudoword_exposure_rate -eq 0.0
        detail =
            "cases=$($candidateTier.pseudoword_case_count) " +
            "opportunities=$($candidateTier.pseudoword_opportunities) " +
            "exposures=$($candidateTier.pseudoword_exposures)"
    },
    [ordered]@{
        name = 'product-candidate-tiers'
        passed =
            [string]$candidateTier.status -eq 'passed' -and
            [int]$candidateTier.case_count -ge 13 -and
            [int64]$candidateTier.maximum_engine_elapsed_us -le 45000
        detail =
            "cases=$($candidateTier.case_count) " +
            "max_us=$($candidateTier.maximum_engine_elapsed_us)"
    },
    [ordered]@{
        name = 'proper-and-sentence-recall-at-5'
        passed =
            [double]$semanticScore.by_domain.proper.final_recall_at_5 -ge 0.98 -and
            [double]$semanticScore.by_domain.sentence.final_recall_at_5 -ge 0.95
        detail =
            "proper=$($semanticScore.by_domain.proper.final_recall_at_5) " +
            "sentence=$($semanticScore.by_domain.sentence.final_recall_at_5)"
    },
    [ordered]@{
        name = 'typo-recall-at-5'
        passed = [double]$semanticScore.by_input_mode.typo.final_recall_at_5 -ge 0.98
        detail = "recall5=$($semanticScore.by_input_mode.typo.final_recall_at_5)"
    },
    [ordered]@{
        name = 'large-deterministic-stress-replay'
        passed =
            $stressRows.Count -ge 500 -and
            [double]$stressScore.overall.final_recall_at_5 -eq
                [double]$semanticScore.overall.final_recall_at_5
        detail =
            "stress_cases=$($stressRows.Count) " +
            "recall5=$($stressScore.overall.final_recall_at_5)"
    },
    [ordered]@{
        name = 'latency-p95-under-3ms'
        passed = [double]$stressScore.overall.latency_us.p95 -le 3000
        detail = "p95_us=$($stressScore.overall.latency_us.p95)"
    },
    [ordered]@{
        name = 'latency-p99-under-25ms'
        passed = [double]$stressScore.overall.latency_us.p99 -le 25000
        detail = "p99_us=$($stressScore.overall.latency_us.p99)"
    },
    [ordered]@{
        name = 'host-memory-under-512mib'
        passed =
            [int64]$stressManifest.host_resources.peak_working_set_bytes -le 512MB -and
            [int64]$stressManifest.host_resources.post_run_private_bytes -le 512MB
        detail =
            "peak_working_set=$($stressManifest.host_resources.peak_working_set_bytes) " +
            "post_private=$($stressManifest.host_resources.post_run_private_bytes)"
    },
    [ordered]@{
        name = 'malicious-mixed-english-and-fuzz-tests'
        passed = $true
        detail = $safetyLogPath
    },
    [ordered]@{
        name = 'encrypted-user-data-recovery'
        passed =
            [string]$userData.status -eq 'engineering-passed' -and
            [string]$userData.product_backend -eq 'engineering-passed'
        detail = [string]$userData.evidence_directory
    },
    [ordered]@{
        name = 'interrupted-update-keeps-old-generation'
        passed = Test-EngineCase 'pre_replace_interruption_keeps_old_generation'
        detail = [string]$engineCheck.evidence_directory
    },
    [ordered]@{
        name = 'explicit-rollback-restores-previous-generation'
        passed = Test-EngineCase 'explicit_rollback_restores_previous_generation'
        detail = [string]$engineCheck.evidence_directory
    },
    [ordered]@{
        name = 'corrupt-payload-is-rejected'
        passed = Test-EngineCase 'referenced_file_hash_tamper_is_rejected'
        detail = [string]$engineCheck.evidence_directory
    }
)

$passed = @($gates | Where-Object { -not [bool]$_.passed }).Count -eq 0
$result = [ordered]@{
    schema = 'cnime-q0-automatic-quality-gate-v1'
    status = if ($passed) { 'passed' } else { 'failed' }
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
    engine_current = $engineCurrent
    install_set = $installSet
    coverage = [ordered]@{
        semantic_cases = $rows.Count
        stress_rounds = $StressRounds
        stress_cases = $stressRows.Count
        domains = @($rows.domain | Sort-Object -Unique)
        input_modes = @($rows.input_mode | Sort-Object -Unique)
        mixed_english_boundary = 'ime-core deterministic inline-uppercase test'
        malicious_inputs = 'pinyin and IPC deterministic arbitrary-byte tests'
        exclusions_sha256 = (Get-FileHash -LiteralPath $exclusionsFile -Algorithm SHA256).Hash
        excluded_case_ids = $excludedCaseIds
    }
    semantic_score = $semanticScore.overall
    stress_score = $stressScore.overall
    lexical_oov = $lexicalOov
    unresolved_oov_at_5 = $rows.Count - [int](
        [double]$semanticScore.overall.final_recall_at_5 * $rows.Count
    )
    pseudoword_exposure = [ordered]@{
        cases = [int]$candidateTier.pseudoword_case_count
        opportunities = [int]$candidateTier.pseudoword_opportunities
        exposures = [int]$candidateTier.pseudoword_exposures
        rate = [double]$candidateTier.pseudoword_exposure_rate
    }
    candidate_tier = $candidateTier
    host_resources = $stressManifest.host_resources
    gates = $gates
    evidence = [ordered]@{
        semantic = $semanticOutput
        stress = $stressOutput
        lexical_oov = $termAuditOutput
        candidate_tier = $candidateTierPath
        safety_log = $safetyLogPath
        user_data = [string]$userData.evidence_directory
        engine_current = [string]$engineCheck.evidence_directory
    }
    product_quality_claim = $false
    quality_claim_note = 'Synthetic deterministic coverage is an engineering regression gate, not proof of superiority over production IMEs.'
    evidence_directory = $output
}
$resultPath = Join-Path $output 'result.json'
$result | ConvertTo-Json -Depth 12 |
    Set-Content -LiteralPath $resultPath -Encoding utf8
if (-not $passed) {
    throw "Q0 automatic quality gates failed; see $resultPath"
}
$result | ConvertTo-Json -Depth 12 -Compress
