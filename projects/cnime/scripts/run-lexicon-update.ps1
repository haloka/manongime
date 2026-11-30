[CmdletBinding()]
param(
    [string]$SourceRoot = 'C:\tmp\cnime-rime-ice',
    [string]$ExpectedRevision,
    [string]$OutputRoot = 'artifacts\m0-4\lexicon-updates',
    [double]$MaximumEntryGrowthPercent = 25.0,
    [double]$MaximumFivePlusIncreasePercent = 2.0,
    [switch]$SkipBuild,
    [switch]$PromoteLocalResearch
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path

function Resolve-ProjectPath([string]$Path) {
    if ([IO.Path]::IsPathRooted($Path)) { return [IO.Path]::GetFullPath($Path) }
    return [IO.Path]::GetFullPath((Join-Path $projectRoot $Path))
}

function Read-Json([string]$Path) {
    return Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json
}

function Get-LexiconStatistics([string]$Tool, [string]$Model) {
    $output = @(& $Tool stats --model $Model 2>&1)
    if ($LASTEXITCODE -ne 0 -or $output[0] -notmatch
        '^entries=(\d+) keys=(\d+) syllables=(\d+)$') {
        throw "Cannot inspect lexicon statistics: $Model"
    }
    $entries = [int64]$Matches[1]
    $keys = [int64]$Matches[2]
    $syllables = [int]$Matches[3]
    $termRows = [Collections.Generic.List[object]]::new()
    $section = ''
    foreach ($line in $output) {
        if ($line -eq "term_characters`tentries") {
            $section = 'term'
            continue
        }
        if ($line -eq "pinyin_syllables`tentries") {
            $section = 'pinyin'
            continue
        }
        if ($section -ne 'term' -or $line -notmatch '^(\d+)\t(\d+)$') { continue }
        $termRows.Add([pscustomobject]@{
            length = [int]$Matches[1]
            entries = [int64]$Matches[2]
        })
    }
    $fivePlus = ($termRows | Where-Object length -ge 5 | Measure-Object entries -Sum).Sum
    return [ordered]@{
        entries = $entries
        keys = $keys
        syllables = $syllables
        term_characters = @($termRows)
        five_plus_entries = [int64]$fivePlus
        five_plus_percent = [Math]::Round(100.0 * $fivePlus / $entries, 4)
    }
}

$output = Resolve-ProjectPath $OutputRoot
$currentRoot = Resolve-ProjectPath 'artifacts\m0-4\current'
$currentModel = Join-Path $currentRoot 'system.lexicon'
$currentManifestPath = Join-Path $currentRoot 'source-manifest.json'
$tool = Resolve-ProjectPath 'target\release\cnime-lexicon.exe'

if ([string]::IsNullOrWhiteSpace($ExpectedRevision)) {
    $lockPath = Resolve-ProjectPath 'benchmarks\sources.lock.tsv'
    $sourceLock = Import-Csv -LiteralPath $lockPath -Delimiter "`t" |
        Where-Object source_id -eq 'rime-ice' |
        Select-Object -First 1
    if ($null -eq $sourceLock) { throw 'rime-ice source lock is missing.' }
    $ExpectedRevision = [string]$sourceLock.revision
}
if ($ExpectedRevision -notmatch '^[0-9a-fA-F]{40}$') {
    throw "ExpectedRevision must be a full Git commit: $ExpectedRevision"
}

$buildOutput = @(& (Join-Path $PSScriptRoot 'build-m0-4-lexicon.ps1') `
    -SourceRoot $SourceRoot `
    -ExpectedRevision $ExpectedRevision `
    -OutputRoot $output `
    -SkipBuild:$SkipBuild `
    -CandidateOnly)
if ($LASTEXITCODE -ne 0) { throw 'Candidate lexicon build failed.' }
$buildJson = $buildOutput | Where-Object { $_ -match '^\{.*\}$' } | Select-Object -Last 1
if ([string]::IsNullOrWhiteSpace($buildJson)) {
    throw 'Candidate lexicon build did not return its result.'
}
$build = $buildJson | ConvertFrom-Json
$candidateDirectory = [string]$build.artifact_dir
$candidateModel = Join-Path $candidateDirectory 'system.lexicon'
$candidateManifestPath = Join-Path $candidateDirectory 'source-manifest.json'

$gateStartedUtc = [DateTime]::UtcNow
& (Join-Path $PSScriptRoot 'check-m0-4-lexicon.ps1') `
    -ModelPath $candidateModel `
    -OutputRoot $output `
    -SkipBuild
if ($LASTEXITCODE -ne 0) { throw 'Candidate lexicon offline gates failed.' }
$gateDirectory = Get-ChildItem -LiteralPath $output -Directory |
    Where-Object {
        $_.Name -like '*-lexicon-gates' -and
        $_.LastWriteTimeUtc -ge $gateStartedUtc.AddSeconds(-2)
    } |
    Sort-Object LastWriteTimeUtc -Descending |
    Select-Object -First 1 -ExpandProperty FullName
if ([string]::IsNullOrWhiteSpace($gateDirectory)) {
    throw 'Candidate gate evidence directory was not reported.'
}
$gate = Read-Json (Join-Path $gateDirectory 'gate-result.json')

$currentStatistics = Get-LexiconStatistics $tool $currentModel
$candidateStatistics = Get-LexiconStatistics $tool $candidateModel
$entryGrowthPercent = [Math]::Round(
    100.0 * ($candidateStatistics.entries - $currentStatistics.entries) /
        $currentStatistics.entries,
    4
)
$fivePlusIncrease = [Math]::Round(
    $candidateStatistics.five_plus_percent - $currentStatistics.five_plus_percent,
    4
)
$distributionPassed = $entryGrowthPercent -le $MaximumEntryGrowthPercent -and
    $fivePlusIncrease -le $MaximumFivePlusIncreasePercent
if (-not $distributionPassed) {
    $message = (
        'Candidate lexicon distribution gate failed: entry growth {0}% (max {1}%), ' +
        '5+ character share delta {2}pp (max {3}pp).'
    ) -f $entryGrowthPercent, $MaximumEntryGrowthPercent,
        $fivePlusIncrease, $MaximumFivePlusIncreasePercent
    throw $message
}

$promoted = $false
if ($PromoteLocalResearch) {
    $candidateHash = (Get-FileHash -LiteralPath $candidateModel -Algorithm SHA256).Hash
    $temporaryModel = Join-Path $currentRoot "system.lexicon.tmp-$PID"
    $temporaryManifest = Join-Path $currentRoot "source-manifest.json.tmp-$PID"
    try {
        Copy-Item -LiteralPath $candidateModel -Destination $temporaryModel
        Copy-Item -LiteralPath $candidateManifestPath -Destination $temporaryManifest
        if ((Get-FileHash -LiteralPath $temporaryModel -Algorithm SHA256).Hash -ne
            $candidateHash) {
            throw 'Candidate lexicon promotion staging hash mismatch.'
        }
        Move-Item -LiteralPath $temporaryModel -Destination $currentModel -Force
        Move-Item -LiteralPath $temporaryManifest -Destination $currentManifestPath -Force
        $promoted = $true
    }
    finally {
        Remove-Item -LiteralPath $temporaryModel -Force -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $temporaryManifest -Force -ErrorAction SilentlyContinue
    }
}

$result = [ordered]@{
    schema = 'cnime-local-lexicon-update-v1'
    completed_at_utc = [DateTime]::UtcNow.ToString('o')
    source_revision = $ExpectedRevision.ToLowerInvariant()
    candidate_path = $candidateDirectory
    gate_path = $gateDirectory
    current = $currentStatistics
    candidate = $candidateStatistics
    comparison = [ordered]@{
        entry_growth_percent = $entryGrowthPercent
        five_plus_share_increase_percentage_points = $fivePlusIncrease
        maximum_entry_growth_percent = $MaximumEntryGrowthPercent
        maximum_five_plus_increase_percentage_points = $MaximumFivePlusIncreasePercent
        offline_quality_and_latency_passed = $gate.status -eq 'passed'
        distribution_passed = $distributionPassed
    }
    promoted_local_research = $promoted
    release_asset_allowed = $false
}
$resultPath = Join-Path $candidateDirectory 'update-result.json'
$result | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $resultPath -Encoding utf8
Write-Output ($result | ConvertTo-Json -Depth 10 -Compress)
Write-Host "词库候选更新完成：$resultPath" -ForegroundColor Green
