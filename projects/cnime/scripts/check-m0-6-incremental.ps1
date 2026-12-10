[CmdletBinding()]
param(
    [string]$ModelPath,
    [string]$OutputRoot,
    [string]$Pinyin = 'zhecixitongshiyongchangju',
    [string]$Expected = '这次系统使用长句',
    [string]$ExpectedPrefixWord = '这次',
    [string]$ForbiddenPrefixWord = '这词',
    [ValidateRange(10, 10000)]
    [int]$Iterations = 200,
    [ValidateRange(1, 64)]
    [int]$TopK = 16,
    [ValidateRange(1, 128)]
    [int]$BeamWidth = 32,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
if ([string]::IsNullOrWhiteSpace($ModelPath)) {
    $ModelPath = Join-Path $projectRoot 'artifacts\m0-4\current\system.lexicon'
}
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $projectRoot 'artifacts\m0-6'
}
$ModelPath = (Resolve-Path -LiteralPath $ModelPath).Path
$OutputRoot = [IO.Path]::GetFullPath($OutputRoot)
$runId = Get-Date -Format 'yyyyMMdd-HHmmss'
$artifactDir = Join-Path $OutputRoot "$runId-incremental-gate"
$tool = Join-Path $projectRoot 'target\release\cnime-lexicon.exe'
New-Item -ItemType Directory -Path $artifactDir -Force | Out-Null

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
            'Release keypath benchmark build failed'
    }
    if (-not (Test-Path -LiteralPath $tool -PathType Leaf)) {
        throw "Release keypath benchmark is missing: $tool"
    }

    Invoke-Cargo @(
        'test', '-p', 'ime-lexicon',
        'incremental_decoder_matches_stateless_append_and_backspace',
        '--offline'
    ) 'Incremental append/backspace equivalence failed'
    Invoke-Cargo @(
        'test', '-p', 'ime-lexicon',
        'continuous_sentence_prefers_complete_multi_syllable_words',
        '--offline'
    ) 'Continuous sentence quality regression failed'

    Invoke-Tool @(
        'benchmark-keypath',
        '--model', $ModelPath,
        '--pinyin', $Pinyin,
        '--out', $artifactDir,
        '--iterations', "$Iterations",
        '--top-k', "$TopK",
        '--beam-width', "$BeamWidth"
    ) 'Incremental decoder keypath benchmark failed'
    Invoke-Tool @(
        'benchmark-core-keypath',
        '--model', $ModelPath,
        '--pinyin', $Pinyin,
        '--expected', $Expected,
        '--out', $artifactDir,
        '--iterations', "$Iterations",
        '--tolerance', 'disabled'
    ) 'Core keypath benchmark or final candidate check failed'

    $decoder = Get-Content -LiteralPath (Join-Path $artifactDir 'keypath-benchmark.json') -Raw |
        ConvertFrom-Json
    $core = Get-Content -LiteralPath (Join-Path $artifactDir 'core-keypath-benchmark.json') -Raw |
        ConvertFrom-Json
    $visible = @(Import-Csv -LiteralPath (Join-Path $artifactDir 'core-final-candidates.tsv') `
        -Delimiter "`t")

    $wholeRows = @($visible | Where-Object {
        [int]$_.consumed_input_bytes -eq $Pinyin.Length
    })
    if ($wholeRows.Count -ne 1 -or [string]$wholeRows[0].text -ne $Expected) {
        throw 'Decoded sentence visibility must contain exactly one whole-input row'
    }
    if (-not [string]::IsNullOrWhiteSpace($ExpectedPrefixWord) -and
        ($visible.Count -lt 2 -or [string]$visible[1].text -ne $ExpectedPrefixWord)) {
        throw "Expected real prefix word '$ExpectedPrefixWord' in visible slot 2"
    }
    if (-not [string]::IsNullOrWhiteSpace($ForbiddenPrefixWord) -and
        @($visible | Where-Object { [string]$_.text -eq $ForbiddenPrefixWord }).Count -ne 0) {
        throw "Low-weight prefix noise '$ForbiddenPrefixWord' entered the visible list"
    }

    if ([int64]$core.latency_ns_p95 -gt 1500000 -or
        [int64]$core.latency_ns_p99 -gt 4000000 -or
        [int64]$core.maximum_prefix_latency_ns_p95 -gt 1500000) {
        throw 'Core incremental keypath exceeds the Target PERF-001 callback sub-budget'
    }
    if ([int64]$decoder.latency_ns_p95 -gt 1000000 -or
        [int64]$decoder.maximum_prefix_latency_ns_p95 -gt 1000000) {
        throw 'Incremental decoder exceeds its one-millisecond Target sub-budget'
    }

    $modelInfo = Get-Item -LiteralPath $ModelPath
    [ordered]@{
        schema = 'cnime-m0-6-environment-v1'
        observed_utc = [DateTime]::UtcNow.ToString('o')
        workspace_revision = (& git rev-parse HEAD).Trim()
        workspace_dirty = -not [string]::IsNullOrWhiteSpace((& git status --porcelain) -join '')
        rustc = (& rustc --version).Trim()
        cargo = (& cargo --version).Trim()
        model = $ModelPath
        model_bytes = $modelInfo.Length
        model_sha256 = (Get-FileHash -LiteralPath $ModelPath -Algorithm SHA256).Hash
        pinyin = $Pinyin
        expected = $Expected
        expected_prefix_word = $ExpectedPrefixWord
        forbidden_prefix_word = $ForbiddenPrefixWord
        iterations = $Iterations
        top_k = $TopK
        beam_width = $BeamWidth
        measurement_scope = 'release in-process decoder and ImeCore key-down path; excludes TSF COM edit-session application'
        reference_tier_claim = 'Target developer machine only; Low hardware remains a separate gate'
    } | ConvertTo-Json -Depth 5 |
        Set-Content -LiteralPath (Join-Path $artifactDir 'environment.json') -Encoding utf8

    [ordered]@{
        schema = 'cnime-m0-6-incremental-gate-v1'
        status = 'passed'
        artifact_dir = $artifactDir
        pinyin = $Pinyin
        expected = $Expected
        expected_prefix_word = $ExpectedPrefixWord
        forbidden_prefix_word = $ForbiddenPrefixWord
        visible_candidates = $visible
        decoder = $decoder
        core = $core
        thresholds_ns = [ordered]@{
            decoder_p95 = 1000000
            decoder_maximum_prefix_p95 = 1000000
            core_p95 = 1500000
            core_p99 = 4000000
            core_maximum_prefix_p95 = 1500000
        }
        exclusions = @(
            'TSF COM RequestEditSession and host paint latency',
            'Low reference hardware',
            'M0.7 typo-tolerant lattice'
        )
    } | ConvertTo-Json -Depth 8 |
        Set-Content -LiteralPath (Join-Path $artifactDir 'gate-result.json') -Encoding utf8

    Write-Host "M0.6 incremental gate passed: $artifactDir" -ForegroundColor Green
}
finally {
    Pop-Location
}
