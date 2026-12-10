[CmdletBinding()]
param(
    [string]$SourcePath,
    [string]$PreviousAuditPath = 'data-local\evidence\corpus-audit-current.json',
    [string]$BaselineModelPath,
    [string]$CorpusStorePath = 'data-local\datasets\local-corpus-versions',
    [string]$CandidateStorePath = 'data-local\models\local-ngram-candidates',
    [string]$UpdateReportPath = 'data-local\evidence\corpus-updates',
    [int]$MinimumTokenCount = 2,
    [int]$MaximumVocabulary = 200000,
    [string]$Thresholds = '1,3,5,8,12',
    [int]$TopK = 3,
    [string]$ResumeStagingPath,
    [switch]$SkipTraining,
    [switch]$PromoteLocalResearch
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\cnime-data-layout.ps1')

function Resolve-ProjectPath([string]$Path) {
    if ([IO.Path]::IsPathRooted($Path)) {
        return [IO.Path]::GetFullPath($Path)
    }
    return [IO.Path]::GetFullPath((Join-Path $projectRoot $Path))
}

function Read-Json([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "JSON file is missing: $Path"
    }
    return Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json
}

function Remove-VerifiedStaging([string]$Path, [string]$Root) {
    $resolvedPath = [IO.Path]::GetFullPath($Path)
    $resolvedRoot = [IO.Path]::GetFullPath($Root)
    $prefix = $resolvedRoot.TrimEnd([IO.Path]::DirectorySeparatorChar) +
        [IO.Path]::DirectorySeparatorChar
    if (-not $resolvedPath.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) {
        throw "Refusing to remove a path outside the staging root: $resolvedPath"
    }
    if (Test-Path -LiteralPath $resolvedPath) {
        Remove-Item -LiteralPath $resolvedPath -Recurse -Force
    }
}

function Compare-Audits($Previous, $Current) {
    if ($null -eq $Previous) {
        return [ordered]@{
            previous_available = $false
            unchanged = 0
            added = @($Current.files).Count
            changed_same_path = 0
            removed = 0
            added_bytes = [int64]$Current.summary.bytes
        }
    }
    $previousByPath = @{}
    foreach ($row in @($Previous.files)) { $previousByPath[[string]$row.path] = $row }
    $currentByPath = @{}
    foreach ($row in @($Current.files)) { $currentByPath[[string]$row.path] = $row }
    $unchanged = 0
    $added = 0
    $changed = 0
    $addedBytes = [int64]0
    foreach ($row in @($Current.files)) {
        if (-not $previousByPath.ContainsKey([string]$row.path)) {
            $added++
            $addedBytes += [int64]$row.bytes
        }
        elseif ($previousByPath[[string]$row.path].sha256 -eq $row.sha256) {
            $unchanged++
        }
        else {
            $changed++
        }
    }
    $removed = 0
    foreach ($row in @($Previous.files)) {
        if (-not $currentByPath.ContainsKey([string]$row.path)) { $removed++ }
    }
    return [ordered]@{
        previous_available = $true
        unchanged = $unchanged
        added = $added
        changed_same_path = $changed
        removed = $removed
        added_bytes = $addedBytes
    }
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

$source = Resolve-CnimeDefaultSource `
    -ProjectRoot $projectRoot -SourcePath $SourcePath
$previousAuditFile = Resolve-ProjectPath $PreviousAuditPath
$baselineModel = if ([string]::IsNullOrWhiteSpace($BaselineModelPath)) {
    Resolve-CnimeDataChannel `
        -ProjectRoot $projectRoot -Channel 'local-ngram-baseline-current'
} else {
    Resolve-ProjectPath $BaselineModelPath
}
$corpusStore = Resolve-ProjectPath $CorpusStorePath
$candidateStore = Resolve-ProjectPath $CandidateStorePath
$updateReports = Resolve-ProjectPath $UpdateReportPath
$stagingRoot = Join-Path (Split-Path -Parent $corpusStore) 'staging'
$runId = '{0}-{1}' -f (Get-Date -Format 'yyyyMMdd-HHmmss'), $PID
$staging = if ([string]::IsNullOrWhiteSpace($ResumeStagingPath)) {
    Join-Path $stagingRoot $runId
} else {
    Resolve-ProjectPath $ResumeStagingPath
}
$stagingPrefix = [IO.Path]::GetFullPath($stagingRoot).TrimEnd(
    [IO.Path]::DirectorySeparatorChar
) + [IO.Path]::DirectorySeparatorChar
if (-not ([IO.Path]::GetFullPath($staging)).StartsWith(
    $stagingPrefix, [StringComparison]::OrdinalIgnoreCase
)) {
    throw "ResumeStagingPath must stay under $stagingRoot"
}
$auditDirectory = Join-Path $staging 'audit'
$preparedDirectory = Join-Path $staging 'prepared'
$tokenizedDirectory = Join-Path $staging 'tokenized'
New-Item -ItemType Directory -Path $auditDirectory -Force | Out-Null

$auditFile = Join-Path $auditDirectory 'corpus-audit.json'
if (Test-Path -LiteralPath $auditFile -PathType Leaf) {
    Write-Host '已验证恢复目录中的语料审计结果。' -ForegroundColor Cyan
}
else {
    & (Join-Path $PSScriptRoot 'run-corpus-audit.ps1') `
        -SourcePath $source `
        -OutputPath $auditDirectory `
        -LicenseStatus unverified `
        -IntendedUse local-research-only
    if ($LASTEXITCODE -ne 0) { throw 'Corpus audit failed.' }
}

$audit = Read-Json $auditFile
$sourceContentId = [string]$audit.source_content_id
if ($sourceContentId -notmatch '^[0-9A-F]{64}$') {
    throw 'Corpus audit did not produce a valid source content ID.'
}
$previousAudit = if (Test-Path -LiteralPath $previousAuditFile -PathType Leaf) {
    Read-Json $previousAuditFile
} else {
    $null
}
$sourceDelta = Compare-Audits $previousAudit $audit

& (Join-Path $PSScriptRoot 'run-local-corpus-preparation.ps1') `
    -SourcePath $source `
    -AuditPath (Join-Path $auditDirectory 'corpus-audit.json') `
    -PreparedPath $preparedDirectory `
    -TokenizedPath $tokenizedDirectory
if ($LASTEXITCODE -ne 0) { throw 'Corpus preparation failed.' }

$prepared = Read-Json (Join-Path $preparedDirectory 'prepared-corpus.json')
$tokenized = Read-Json (Join-Path $tokenizedDirectory 'tokenized-corpus.json')
$tokenizedContentId = [string]$tokenized.tokenized_content_id
if ($tokenizedContentId -notmatch '^[0-9A-F]{64}$' -or
    $tokenized.source_content_id -ne $sourceContentId) {
    throw 'Tokenized corpus content identity is invalid.'
}

$versionManifest = [ordered]@{
    schema = 'cnime-local-corpus-version-v1'
    created_at_utc = [DateTime]::UtcNow.ToString('o')
    version_id = $tokenizedContentId
    source_content_id = $sourceContentId
    prepared_content_id = $prepared.prepared_content_id
    tokenized_content_id = $tokenizedContentId
    source_delta = $sourceDelta
    audit_summary = $audit.summary
    split_algorithm = $prepared.split_algorithm
    split_seed = $prepared.split_seed
    splits = $tokenized.splits
    tokenizer = [ordered]@{
        name = $tokenized.tokenizer
        version = $tokenized.tokenizer_version
        hmm = [bool]$tokenized.hmm
    }
    mode = 'local-research-only'
    release_asset_allowed = $false
}
$versionManifest | ConvertTo-Json -Depth 10 |
    Set-Content -LiteralPath (Join-Path $staging 'corpus-version.json') -Encoding utf8

$versionDirectory = Join-Path $corpusStore $tokenizedContentId
if (Test-Path -LiteralPath $versionDirectory) {
    $existing = Read-Json (Join-Path $versionDirectory 'corpus-version.json')
    if ($existing.tokenized_content_id -ne $tokenizedContentId -or
        $existing.source_content_id -ne $sourceContentId) {
        throw "Corpus version collision: $versionDirectory"
    }
    Remove-VerifiedStaging -Path $staging -Root $stagingRoot
}
else {
    New-Item -ItemType Directory -Path $corpusStore -Force | Out-Null
    Move-Item -LiteralPath $staging -Destination $versionDirectory
}

$modelDirectory = $null
$modelManifest = $null
$comparison = $null
if (-not $SkipTraining) {
    $recipeSlug = 'o5-t{0}-k{1}-v{2}-c{3}' -f `
        ($Thresholds -replace '[^0-9]+', '-'), $TopK, $MaximumVocabulary, $MinimumTokenCount
    $modelDirectory = Join-Path $candidateStore "$tokenizedContentId-$recipeSlug"
    $workDirectory = Join-Path (Split-Path -Parent $candidateStore) "work\$tokenizedContentId-$recipeSlug"
    if (Test-Path -LiteralPath $modelDirectory) {
        $modelManifest = Read-Json (Join-Path $modelDirectory 'training-manifest.json')
        if ($modelManifest.tokenized_content_id -ne $tokenizedContentId) {
            throw "N-gram candidate identity mismatch: $modelDirectory"
        }
    }
    else {
        & (Join-Path $PSScriptRoot 'run-local-ngram.ps1') `
            -TokenizedPath (Join-Path $versionDirectory 'tokenized') `
            -WorkPath $workDirectory `
            -ModelPath $modelDirectory `
            -MinimumTokenCount $MinimumTokenCount `
            -MaximumVocabulary $MaximumVocabulary `
            -Thresholds $Thresholds `
            -TopK $TopK `
            -RequireEmptyOutput
        if ($LASTEXITCODE -ne 0) { throw 'N-gram candidate training failed.' }
        $modelManifest = Read-Json (Join-Path $modelDirectory 'training-manifest.json')
    }

    $candidateValidation = Read-Metric $modelDirectory 'validation-order5'
    $candidateTest = Read-Metric $modelDirectory 'test-order5'
    $candidateProtocol = Read-Metric (Join-Path $modelDirectory 'protocol-cases') 'next-word-score'
    $baselineValidation = Read-Metric $baselineModel 'validation-order5'
    $baselineTest = Read-Metric $baselineModel 'test-order5'
    $baselineProtocol = Read-Metric (Join-Path $baselineModel 'protocol-cases') 'next-word-score'
    $baselineCorpus = Resolve-CnimeDataChannel `
        -ProjectRoot $projectRoot -Channel 'local-corpus-current'
    $baselineTokenizedPath = Join-Path $baselineCorpus `
        'tokenized\tokenized-corpus.json'
    $baselineTokenized = if (Test-Path -LiteralPath $baselineTokenizedPath -PathType Leaf) {
        Read-Json $baselineTokenizedPath
    } else {
        $null
    }
    $validationSourceIdentical = $null -ne $baselineTokenized -and
        $baselineTokenized.splits.validation.sha256 -eq $tokenized.splits.validation.sha256
    $validationDenominatorIdentical = $null -ne $baselineValidation -and
        $null -ne $candidateValidation -and
        [int64]$baselineValidation.cases -eq [int64]$candidateValidation.cases
    $validationComparable = $validationSourceIdentical -and $validationDenominatorIdentical
    $protocolComparable = $null -ne $baselineProtocol -and $null -ne $candidateProtocol
    $protocolPassed = $protocolComparable -and
        [double]$candidateProtocol.coverage -ge [double]$baselineProtocol.coverage -and
        [double]$candidateProtocol.top1 -ge [double]$baselineProtocol.top1 -and
        [double]$candidateProtocol.recall_at_3 -ge [double]$baselineProtocol.recall_at_3 -and
        [double]$candidateProtocol.mrr -ge [double]$baselineProtocol.mrr
    $sizePassed = [int64]$modelManifest.measurements.runtime_bytes -le 32MB
    $validationDirectionalPassed = $validationSourceIdentical -and
        [double]$candidateValidation.recall_at_3 + 0.003 -ge
            [double]$baselineValidation.recall_at_3 -and
        [double]$candidateValidation.mrr_at_3 + 0.003 -ge
            [double]$baselineValidation.mrr_at_3
    $comparison = [ordered]@{
        schema = 'cnime-local-ngram-comparison-v1'
        baseline_path = $baselineModel
        candidate_path = $modelDirectory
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
}

New-Item -ItemType Directory -Path $updateReports -Force | Out-Null
$updateResult = [ordered]@{
    schema = 'cnime-local-corpus-update-v1'
    completed_at_utc = [DateTime]::UtcNow.ToString('o')
    run_id = $runId
    corpus_version = $versionManifest
    corpus_version_path = $versionDirectory
    model_path = $modelDirectory
    model_content_id = if ($null -ne $modelManifest) { $modelManifest.model_content_id } else { $null }
    comparison = $comparison
    promoted_local_research = $false
}

if ($PromoteLocalResearch) {
    if ($null -eq $comparison -or -not $comparison.gates.promotion_recommended) {
        throw 'Local research promotion was requested, but the comparison gates did not pass.'
    }
    $channelDirectory = Join-Path (Split-Path -Parent $candidateStore) 'channels'
    New-Item -ItemType Directory -Path $channelDirectory -Force | Out-Null
    $channel = [ordered]@{
        schema = 'cnime-local-ngram-channel-v1'
        channel = 'local-research-current'
        promoted_at_utc = [DateTime]::UtcNow.ToString('o')
        model_content_id = $modelManifest.model_content_id
        model_path = $modelDirectory
        corpus_version_id = $tokenizedContentId
        release_asset_allowed = $false
    }
    $temporaryChannel = Join-Path $channelDirectory "local-research-current.json.tmp-$PID"
    $channel | ConvertTo-Json -Depth 6 |
        Set-Content -LiteralPath $temporaryChannel -Encoding utf8
    Move-Item -LiteralPath $temporaryChannel `
        -Destination (Join-Path $channelDirectory 'local-research-current.json') -Force
    $updateResult.promoted_local_research = $true
}

$reportFile = Join-Path $updateReports "$runId.json"
$updateResult | ConvertTo-Json -Depth 14 |
    Set-Content -LiteralPath $reportFile -Encoding utf8
$auditEvidence = Split-Path -Parent $previousAuditFile
New-Item -ItemType Directory -Path $auditEvidence -Force | Out-Null
Copy-Item -LiteralPath (Join-Path $versionDirectory 'audit\corpus-audit.json') `
    -Destination $previousAuditFile -Force
Write-Output ($updateResult | ConvertTo-Json -Depth 14 -Compress)
Write-Host "本地语料更新完成：$reportFile" -ForegroundColor Green
