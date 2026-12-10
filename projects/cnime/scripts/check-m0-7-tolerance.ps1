[CmdletBinding()]
param(
    [string]$ModelPath,
    [string]$OutputRoot,
    [ValidateRange(20, 5000)]
    [int]$Iterations = 200,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
if ([string]::IsNullOrWhiteSpace($ModelPath)) {
    $ModelPath = Join-Path $projectRoot 'artifacts\m0-4\current\system.lexicon'
}
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $projectRoot 'artifacts\m0-7'
}
$ModelPath = (Resolve-Path -LiteralPath $ModelPath).Path
$OutputRoot = [IO.Path]::GetFullPath($OutputRoot)
$runId = Get-Date -Format 'yyyyMMdd-HHmmss'
$artifactDir = Join-Path $OutputRoot "$runId-tolerance-gate"
$tool = Join-Path $projectRoot 'target\release\cnime-lexicon.exe'
New-Item -ItemType Directory -Path $artifactDir -Force | Out-Null

function Invoke-Cargo([string[]]$Arguments, [string]$Failure) {
    & cargo @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Failure (exit $LASTEXITCODE)"
    }
}

function Invoke-Tool([string[]]$Arguments, [string]$Failure) {
    $output = @(& $tool @Arguments)
    $exitCode = $LASTEXITCODE
    foreach ($line in $output) {
        Write-Host $line
    }
    if ($exitCode -ne 0) {
        throw "$Failure (exit $exitCode)"
    }
}

function Invoke-KeypathCase(
    [string]$Name,
    [string]$Pinyin,
    [string]$Expected,
    [bool]$ToleranceEnabled,
    [int]$ExpectedRankMax = 1
) {
    $caseDir = Join-Path $artifactDir $Name
    New-Item -ItemType Directory -Path $caseDir -Force | Out-Null
    Invoke-Tool @(
        'benchmark-core-keypath',
        '--model', $ModelPath,
        '--pinyin', $Pinyin,
        '--expected', $Expected,
        '--out', $caseDir,
        '--iterations', "$Iterations",
        '--expected-rank-max', "$ExpectedRankMax",
        '--tolerance', $(if ($ToleranceEnabled) { 'enabled' } else { 'disabled' })
    ) "M0.7 keypath case '$Name' failed"
    $report = Get-Content -LiteralPath (Join-Path $caseDir 'core-keypath-benchmark.json') -Raw |
        ConvertFrom-Json
    $candidates = @(Import-Csv -LiteralPath (Join-Path $caseDir 'core-final-candidates.tsv') `
        -Delimiter "`t")
    return [pscustomobject]@{
        name = $Name
        pinyin = $Pinyin
        expected = $Expected
        expected_rank_max = $ExpectedRankMax
        tolerance_enabled = $ToleranceEnabled
        report = $report
        candidates = $candidates
        artifact_dir = $caseDir
    }
}

Push-Location $projectRoot
try {
    if (-not $SkipBuild) {
        Invoke-Cargo @('build', '--release', '-p', 'cnime-lexicon', '--offline') `
            'M0.7 release keypath build failed'
    }
    if (-not (Test-Path -LiteralPath $tool -PathType Leaf)) {
        throw "Release keypath tool is missing: $tool"
    }

    Invoke-Cargo @(
        'test', '-p', 'ime-pinyin',
        'tolerant_', '--offline'
    ) 'M0.7 pinyin lattice tests failed'
    Invoke-Cargo @(
        'test', '-p', 'ime-pinyin',
        'completes_only_the_unfinished_active_syllable', '--offline'
    ) 'M0.7 active-syllable completion test failed'
    Invoke-Cargo @(
        'test', '-p', 'ime-lexicon',
        'tolerant_', '--offline'
    ) 'M0.7 lexicon resolution tests failed'
    Invoke-Cargo @(
        'test', '-p', 'ime-lexicon',
        'fuzzy_resolution_requires_an_explicit_rule_group', '--offline'
    ) 'M0.7 fuzzy rule isolation failed'
    Invoke-Cargo @(
        'test', '-p', 'ime-lexicon',
        'incremental_decoder_matches_stateless_append_and_backspace', '--offline'
    ) 'M0.6 disabled-tolerance equivalence failed'
    Invoke-Cargo @(
        'test', '-p', 'ime-lexicon',
        'disabled_policy_preserves_m06_and_product_completes_one_byte_tail', '--offline'
    ) 'M0.7 completion policy isolation failed'
    Invoke-Cargo @(
        'test', '-p', 'ime-core',
        'corrected_candidates_cover_all_raw_and_commit_once_without_partial_rows', '--offline'
    ) 'M0.7 Core consume/commit test failed'
    Invoke-Cargo @(
        'test', '-p', 'ime-core',
        'exact_input_has_no_correction_marker_and_disabled_policy_matches_m06', '--offline'
    ) 'M0.7 exact-priority regression test failed'
    Invoke-Cargo @(
        'test', '-p', 'ime-core',
        'model_rerank_preserves_correction_annotations', '--offline'
    ) 'M0.7 model annotation stability failed'
    Invoke-Cargo @(
        'test', '-p', 'ime-core',
        'incomplete_syllable_offers_real_word_completion_before_character_fallback', '--offline'
    ) 'M0.7 incomplete-syllable candidate structure failed'

    $cases = @(
        (Invoke-KeypathCase -Name 'neighbor-nihso' -Pinyin 'nihso' -Expected '你好' `
            -ToleranceEnabled $true),
        (Invoke-KeypathCase -Name 'missing-niha' -Pinyin 'niha' -Expected '你好' `
            -ToleranceEnabled $true),
        (Invoke-KeypathCase -Name 'exact-nihao' -Pinyin 'nihao' -Expected '你好' `
            -ToleranceEnabled $true),
        (Invoke-KeypathCase -Name 'prefix-nih' -Pinyin 'nih' -Expected '你好' `
            -ToleranceEnabled $true -ExpectedRankMax 10),
        (Invoke-KeypathCase -Name 'm06-disabled-long' `
            -Pinyin 'zhecixitongshiyongchangju' -Expected '这次系统使用长句' `
            -ToleranceEnabled $false),
        (Invoke-KeypathCase -Name 'product-long' `
            -Pinyin 'zhecixitongshiyongchangju' -Expected '这次系统使用长句' `
            -ToleranceEnabled $true)
    )

    foreach ($case in @($cases | Where-Object { $_.name -in @('neighbor-nihso', 'missing-niha') })) {
        $first = @($case.candidates)[0]
        if ([string]$first.text -ne '你好' -or
            [int]$first.consumed_input_bytes -ne $case.pinyin.Length -or
            [string]$first.annotation -ne '纠正为 nihao') {
            throw "Corrected case '$($case.name)' did not preserve text, raw coverage and annotation"
        }
        if (@($case.candidates | Where-Object {
            [int]$_.consumed_input_bytes -eq $case.pinyin.Length -and
            [string]::IsNullOrWhiteSpace([string]$_.annotation)
        }).Count -ne 0) {
            throw "Corrected case '$($case.name)' exposed an unmarked full-input candidate"
        }
        if (@($case.candidates | Where-Object {
            [int]$_.consumed_input_bytes -ne $case.pinyin.Length -and
            (-not [string]::IsNullOrWhiteSpace([string]$_.annotation) -or
                [int]$_.consumed_input_bytes -le 0 -or
                [int]$_.consumed_input_bytes -ge $case.pinyin.Length)
        }).Count -ne 0) {
            throw "Corrected case '$($case.name)' exposed an invalid raw-prefix fallback"
        }
        if ([int64]$case.report.latency_ns_p95 -gt 3000000 -or
            [int64]$case.report.latency_ns_p99 -gt 6000000) {
            throw "Corrected case '$($case.name)' exceeds the Target M0.7 latency budget"
        }
    }

    $exact = @($cases | Where-Object { $_.name -eq 'exact-nihao' })[0]
    if ([string]$exact.candidates[0].text -ne '你好' -or
        -not [string]::IsNullOrWhiteSpace([string]$exact.candidates[0].annotation)) {
        throw 'Valid exact nihao was incorrectly marked or reordered as a correction'
    }
    if ([int64]$exact.report.latency_ns_p95 -gt 1500000 -or
        [int64]$exact.report.latency_ns_p99 -gt 4000000) {
        throw 'Exact pinyin path regressed beyond the M0.6 Target callback sub-budget'
    }

    $prefix = @($cases | Where-Object { $_.name -eq 'prefix-nih' })[0]
    $nihaoCompletion = @($prefix.candidates | Where-Object {
        [string]$_.text -eq '你好' -and
        [int]$_.consumed_input_bytes -eq 3 -and
        [string]$_.annotation -eq '补全 nihao'
    })
    if ($nihaoCompletion.Count -ne 1 -or
        [int]$prefix.candidates[0].consumed_input_bytes -ne 3 -or
        -not ([string]$prefix.candidates[0].annotation).StartsWith('补全 ')) {
        throw 'Incomplete nih did not expose a dictionary-backed completion tier containing nihao'
    }
    if (@($prefix.candidates | Where-Object {
        [int]$_.consumed_input_bytes -eq 2 -and
        [string]::IsNullOrWhiteSpace([string]$_.annotation)
    }).Count -eq 0) {
        throw 'Incomplete nih completion removed the exact ni character fallback tier'
    }
    if ([int64]$prefix.report.latency_ns_p95 -gt 3000000 -or
        [int64]$prefix.report.latency_ns_p99 -gt 6000000) {
        throw 'Incomplete-syllable completion exceeds the M0.7 Target latency budget'
    }

    $disabledLong = @($cases | Where-Object { $_.name -eq 'm06-disabled-long' })[0]
    if ([int64]$disabledLong.report.latency_ns_p95 -gt 1500000 -or
        [int64]$disabledLong.report.latency_ns_p99 -gt 4000000 -or
        [int64]$disabledLong.report.maximum_prefix_latency_ns_p95 -gt 1500000) {
        throw 'Disabled tolerance no longer meets the M0.6 incremental Core budget'
    }
    if (-not [string]::IsNullOrWhiteSpace([string]$disabledLong.candidates[0].annotation)) {
        throw 'Disabled tolerance produced a correction annotation'
    }

    $productLong = @($cases | Where-Object { $_.name -eq 'product-long' })[0]
    if ([int64]$productLong.report.latency_ns_p95 -gt 3000000 -or
        [int64]$productLong.report.latency_ns_p99 -gt 6000000) {
        throw 'Product long-sentence path exceeds the M0.7 Target callback budget'
    }
    if (-not [string]::IsNullOrWhiteSpace([string]$productLong.candidates[0].annotation)) {
        throw 'Complete exact long pinyin was incorrectly marked as a correction'
    }

    $modelInfo = Get-Item -LiteralPath $ModelPath
    $processor = try {
        Get-CimInstance Win32_Processor | Select-Object -First 1 -ExpandProperty Name
    } catch {
        $env:PROCESSOR_IDENTIFIER
    }
    [ordered]@{
        schema = 'cnime-m0-7-environment-v1'
        observed_utc = [DateTime]::UtcNow.ToString('o')
        workspace_revision = (& git rev-parse HEAD).Trim()
        workspace_dirty = -not [string]::IsNullOrWhiteSpace((& git status --porcelain) -join '')
        rustc = (& rustc --version).Trim()
        cargo = (& cargo --version).Trim()
        processor = $processor
        model = $ModelPath
        model_bytes = $modelInfo.Length
        model_sha256 = (Get-FileHash -LiteralPath $ModelPath -Algorithm SHA256).Hash
        iterations = $Iterations
        measurement_scope = 'release in-process ImeCore key-down path; excludes TSF COM edit-session and paint'
        reference_tier_claim = 'Target developer machine only; Low hardware remains a separate gate'
    } | ConvertTo-Json -Depth 6 |
        Set-Content -LiteralPath (Join-Path $artifactDir 'environment.json') -Encoding utf8

    [ordered]@{
        schema = 'cnime-m0-7-tolerance-gate-v1'
        status = 'passed'
        artifact_dir = $artifactDir
        invariants = [ordered]@{
            maximum_edits = 1
            maximum_tolerant_input_bytes = 32
            maximum_paths = 16
            maximum_states_per_offset = 16
            maximum_expansions = 256
            maximum_active_completion_paths = 32
            exact_full_pinyin_corrections = 0
            corrected_candidates_consume_all_raw = $true
            completed_candidates_consume_typed_raw = $true
            fuzzy_default = 'disabled'
        }
        thresholds_ns = [ordered]@{
            exact_p95 = 1500000
            exact_p99 = 4000000
            corrected_p95 = 3000000
            corrected_p99 = 6000000
        }
        cases = $cases
        exclusions = @(
            'TSF COM RequestEditSession and candidate paint latency',
            'Low reference hardware',
            'multiple-edit and extra-key correction',
            'complete P0 host matrix'
        )
    } | ConvertTo-Json -Depth 10 |
        Set-Content -LiteralPath (Join-Path $artifactDir 'gate-result.json') -Encoding utf8

    Write-Host "M0.7 tolerance gate passed: $artifactDir" -ForegroundColor Green
}
finally {
    Pop-Location
}
