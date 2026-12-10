[CmdletBinding()]
param(
    [string]$SourceRoot = 'C:\tmp\cnime-rime-ice',

    [string]$ExpectedRevision = 'b681a34f788795034b3b288830f4861980bc8b0d',

    [string]$ProductOverlayPath = (Join-Path $PSScriptRoot '..\assets\lexicon\cnime-product.tsv'),

    [string]$ProcessedNovelOverlayPath = (
        Join-Path $PSScriptRoot '..\artifacts\novel-lexicon\resolved\20260724-g2pw-v2\supplement-source.tsv'
    ),

    [string]$OutputRoot,

    [switch]$SkipBuild,

    [switch]$CandidateOnly
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $projectRoot 'artifacts\m0-4'
}
$runId = '{0}-lexicon-build' -f (Get-Date -Format 'yyyyMMdd-HHmmss')
$artifactDir = Join-Path $OutputRoot $runId
$currentDir = Join-Path $OutputRoot 'current'
New-Item -ItemType Directory -Path $artifactDir -Force | Out-Null

function Get-ActiveRimeFiles([string]$MainPath) {
    $files = [Collections.Generic.List[string]]::new()
    $files.Add((Resolve-Path -LiteralPath $MainPath).Path)
    $parent = Split-Path -Parent $MainPath
    $inImports = $false
    foreach ($rawLine in Get-Content -LiteralPath $MainPath) {
        $trimmed = $rawLine.Trim()
        if ($trimmed -eq '...') { break }
        if ($trimmed -eq 'import_tables:') {
            $inImports = $true
            continue
        }
        if (-not $inImports -or $rawLine.TrimStart().StartsWith('#')) { continue }
        if (-not ($rawLine.StartsWith(' ') -or $rawLine.StartsWith("`t"))) {
            $inImports = $false
            continue
        }
        if (-not $trimmed.StartsWith('- ')) { continue }
        $value = (($trimmed.Substring(2) -split '#', 2)[0]).Trim()
        if ([string]::IsNullOrWhiteSpace($value)) { continue }
        $relative = $value.Replace('/', [IO.Path]::DirectorySeparatorChar)
        if ([IO.Path]::GetExtension($relative) -eq '') {
            $relative += '.dict.yaml'
        }
        $path = Join-Path $parent $relative
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
            throw "Active rime-ice import is missing: $path"
        }
        $files.Add((Resolve-Path -LiteralPath $path).Path)
    }
    return @($files | Sort-Object -Unique)
}

if (-not (Test-Path -LiteralPath $SourceRoot -PathType Container)) {
    throw "rime-ice source root does not exist: $SourceRoot"
}
$SourceRoot = (Resolve-Path -LiteralPath $SourceRoot).Path
$sourceGitArguments = @('-c', "safe.directory=$SourceRoot", '-C', $SourceRoot)
$sourceRevision = (& git @sourceGitArguments rev-parse HEAD).Trim()
if ($LASTEXITCODE -ne 0 -or $sourceRevision -ne $ExpectedRevision) {
    throw "rime-ice revision mismatch: expected $ExpectedRevision, actual $sourceRevision"
}
$sourceDirty = @(& git @sourceGitArguments status --porcelain)
if ($LASTEXITCODE -ne 0 -or $sourceDirty.Count -ne 0) {
    throw 'rime-ice source tree must be clean for a reproducible build'
}
$sourceOrigin = (& git @sourceGitArguments remote get-url origin).Trim()
if ($LASTEXITCODE -ne 0 -or $sourceOrigin -notmatch '(?i)iDvel/rime-ice(?:\.git)?$') {
    throw "Unexpected rime-ice origin: $sourceOrigin"
}
$mainDictionary = Join-Path $SourceRoot 'rime_ice.dict.yaml'
$sourceFiles = Get-ActiveRimeFiles $mainDictionary
$ProductOverlayPath = (Resolve-Path -LiteralPath $ProductOverlayPath).Path
$ProcessedNovelOverlayPath = (Resolve-Path -LiteralPath $ProcessedNovelOverlayPath).Path
$licensePath = Join-Path $SourceRoot 'LICENSE'
if (-not (Test-Path -LiteralPath $licensePath -PathType Leaf)) {
    throw 'rime-ice LICENSE file is missing'
}

$tool = Join-Path $projectRoot 'target\release\cnime-lexicon.exe'
if (-not $SkipBuild) {
    Push-Location $projectRoot
    try {
        cargo build --release -p cnime-lexicon --offline
        if ($LASTEXITCODE -ne 0) { throw 'cnime-lexicon release build failed' }
    }
    finally {
        Pop-Location
    }
}
if (-not (Test-Path -LiteralPath $tool -PathType Leaf)) {
    throw "Lexicon compiler is missing: $tool"
}

$modelPath = Join-Path $artifactDir 'system.lexicon'
$compileLog = Join-Path $artifactDir 'compile.txt'
$stopwatch = [Diagnostics.Stopwatch]::StartNew()
$compileOutput = @(
    & $tool compile `
        --source $mainDictionary `
        --overlay $ProductOverlayPath `
        --processed-overlay $ProcessedNovelOverlayPath `
        --out $modelPath 2>&1
)
$compileExitCode = $LASTEXITCODE
$stopwatch.Stop()
$compileOutput | Set-Content -LiteralPath $compileLog -Encoding utf8
$compileOutput | ForEach-Object { Write-Host $_ }
if ($compileExitCode -ne 0) {
    throw "Lexicon compiler failed with exit code $compileExitCode"
}
$inspectOutput = @(& $tool inspect --model $modelPath 2>&1)
if ($LASTEXITCODE -ne 0) { throw 'Compiled lexicon validation failed' }
$inspectOutput | Set-Content -LiteralPath (Join-Path $artifactDir 'inspect.txt') -Encoding utf8
$statsOutput = @(& $tool stats --model $modelPath 2>&1)
if ($LASTEXITCODE -ne 0) { throw 'Compiled lexicon statistics failed' }
$statsOutput | Set-Content -LiteralPath (Join-Path $artifactDir 'stats.tsv') -Encoding utf8
$compileText = $compileOutput -join [Environment]::NewLine
$inspectText = $inspectOutput -join [Environment]::NewLine
if ($compileText -notmatch
    'compiled files=(\d+) rows=(\d+) accepted=(\d+) skipped_missing_pinyin=(\d+) duplicates=(\d+) entries=(\d+) bytes=(\d+)') {
    throw 'Cannot parse compiler summary'
}
$compileSummary = [ordered]@{
    source_files = [int]$Matches[1]
    source_rows = [int64]$Matches[2]
    accepted_rows = [int64]$Matches[3]
    skipped_missing_pinyin = [int64]$Matches[4]
    duplicate_rows = [int64]$Matches[5]
    entries = [int64]$Matches[6]
    bytes = [int64]$Matches[7]
}
if ($inspectText -notmatch 'entries=(\d+) syllables=(\d+)') {
    throw 'Cannot parse lexicon inspection summary'
}
$inspectedEntries = [int64]$Matches[1]
$inspectedSyllables = [int]$Matches[2]
$termLengthRows = [Collections.Generic.List[object]]::new()
$pinyinLengthRows = [Collections.Generic.List[object]]::new()
$section = ''
foreach ($line in $statsOutput) {
    if ($line -eq "term_characters`tentries") {
        $section = 'term'
        continue
    }
    if ($line -eq "pinyin_syllables`tentries") {
        $section = 'pinyin'
        continue
    }
    if ($line -notmatch '^(\d+)\t(\d+)$') { continue }
    $row = [pscustomobject]@{ length = [int]$Matches[1]; entries = [int64]$Matches[2] }
    if ($section -eq 'term') { $termLengthRows.Add($row) }
    elseif ($section -eq 'pinyin') { $pinyinLengthRows.Add($row) }
}
if (($termLengthRows | Measure-Object entries -Sum).Sum -ne $inspectedEntries -or
    ($pinyinLengthRows | Measure-Object entries -Sum).Sum -ne $inspectedEntries) {
    throw 'Lexicon length distributions do not match the inspected entry count'
}
$fivePlusEntries = (
    $termLengthRows | Where-Object length -ge 5 | Measure-Object entries -Sum
).Sum
$lengthStatistics = [ordered]@{
    term_characters = @($termLengthRows)
    pinyin_syllables = @($pinyinLengthRows)
    five_plus_entries = [int64]$fivePlusEntries
    five_plus_percent = [Math]::Round(100.0 * $fivePlusEntries / $inspectedEntries, 4)
}
$modelFile = Get-Item -LiteralPath $modelPath
$modelHash = (Get-FileHash -LiteralPath $modelPath -Algorithm SHA256).Hash.ToUpperInvariant()
if ($modelFile.Length -gt 80MB -or
    $modelFile.Length -ne $compileSummary.bytes -or
    $inspectedEntries -ne $compileSummary.entries) {
    throw 'Compiled lexicon violates size or count consistency gates'
}

$sourceFileManifest = @($sourceFiles | ForEach-Object {
    $file = Get-Item -LiteralPath $_
    [ordered]@{
        relative_path = [IO.Path]::GetRelativePath($SourceRoot, $file.FullName).Replace('\', '/')
        bytes = $file.Length
        sha256 = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToUpperInvariant()
    }
})
$workspaceRevision = (& git -C $projectRoot rev-parse HEAD).Trim()
$workspaceDirty = @(& git -C $projectRoot status --porcelain).Count -ne 0
$manifest = [ordered]@{
    schema = 'cnime-m0-4-lexicon-source-v1'
    created_utc = [DateTime]::UtcNow.ToString('o')
    format_version = 3
    source = [ordered]@{
        project = 'iDvel/rime-ice'
        origin = $sourceOrigin
        revision = $sourceRevision
        clean = $true
        license = 'GPL-3.0 repository license; redistribution subject to GPL-3.0 compliance'
        license_sha256 =
            (Get-FileHash -LiteralPath $licensePath -Algorithm SHA256).Hash.ToUpperInvariant()
        files = $sourceFileManifest
        product_overlay = [ordered]@{
            relative_path = (
                [IO.Path]::GetRelativePath($projectRoot, $ProductOverlayPath)
            ).Replace('\', '/')
            bytes = (Get-Item -LiteralPath $ProductOverlayPath).Length
            sha256 = (
                Get-FileHash -LiteralPath $ProductOverlayPath -Algorithm SHA256
            ).Hash.ToUpperInvariant()
            license = 'MIT project-authored'
        }
        processed_novel_overlay = [ordered]@{
            relative_path = (
                [IO.Path]::GetRelativePath($projectRoot, $ProcessedNovelOverlayPath)
            ).Replace('\', '/')
            bytes = (Get-Item -LiteralPath $ProcessedNovelOverlayPath).Length
            sha256 = (
                Get-FileHash -LiteralPath $ProcessedNovelOverlayPath -Algorithm SHA256
            ).Hash.ToUpperInvariant()
            source_channel = 'research-novels-current'
            artifact_class = 'compiled-lexicon-source'
            content_policy = 'processed-generic-terms-only; raw text and excerpts excluded'
        }
    }
    compiler = [ordered]@{
        workspace_revision = $workspaceRevision
        workspace_dirty = $workspaceDirty
        executable_sha256 =
            (Get-FileHash -LiteralPath $tool -Algorithm SHA256).Hash.ToUpperInvariant()
        command =
            'cnime-lexicon compile --source rime_ice.dict.yaml --overlay assets/lexicon/cnime-product.tsv --processed-overlay artifacts/novel-lexicon/resolved/20260724-g2pw-v2/supplement-source.tsv --out system.lexicon'
    }
    output = [ordered]@{
        file = 'system.lexicon'
        bytes = $modelFile.Length
        sha256 = $modelHash
        entries = $inspectedEntries
        syllables = $inspectedSyllables
        compile_elapsed_seconds = [Math]::Round($stopwatch.Elapsed.TotalSeconds, 3)
        compile = $compileSummary
        length_statistics = $lengthStatistics
    }
    distribution_policy = 'processed-novel-derived-lexicon-release-permitted-raw-source-excluded'
}
$manifestPath = Join-Path $artifactDir 'source-manifest.json'
$manifest | ConvertTo-Json -Depth 8 |
    Set-Content -LiteralPath $manifestPath -Encoding utf8

$compileResult = [ordered]@{
    status = 'passed'
    slice = 'M0.4b-full-rime-ice-lexicon-build'
    source_revision = $sourceRevision
    format_version = 3
    entries = $inspectedEntries
    syllables = $inspectedSyllables
    bytes = $modelFile.Length
    sha256 = $modelHash
    elapsed_seconds = [Math]::Round($stopwatch.Elapsed.TotalSeconds, 3)
    under_80_mib = $modelFile.Length -le 80MB
    release_asset_allowed = $true
    promoted_current = -not $CandidateOnly
    artifact_dir = $artifactDir
}
$compileResult | ConvertTo-Json -Depth 5 |
    Set-Content -LiteralPath (Join-Path $artifactDir 'compile-result.json') -Encoding utf8

if (-not $CandidateOnly) {
    New-Item -ItemType Directory -Path $currentDir -Force | Out-Null
    $currentModel = Join-Path $currentDir 'system.lexicon'
    $currentManifest = Join-Path $currentDir 'source-manifest.json'
    $temporaryModel = "$currentModel.tmp-$PID"
    $temporaryManifest = "$currentManifest.tmp-$PID"
    try {
        Copy-Item -LiteralPath $modelPath -Destination $temporaryModel
        Copy-Item -LiteralPath $manifestPath -Destination $temporaryManifest
        if ((Get-FileHash -LiteralPath $temporaryModel -Algorithm SHA256).Hash -ne $modelHash) {
            throw 'Current lexicon staging hash mismatch'
        }
        Move-Item -LiteralPath $temporaryModel -Destination $currentModel -Force
        Move-Item -LiteralPath $temporaryManifest -Destination $currentManifest -Force
    }
    finally {
        Remove-Item -LiteralPath $temporaryModel -Force -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $temporaryManifest -Force -ErrorAction SilentlyContinue
    }
}

Write-Output ($compileResult | ConvertTo-Json -Depth 5 -Compress)
