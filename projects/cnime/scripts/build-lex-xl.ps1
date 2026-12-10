[CmdletBinding()]
param(
    [string]$SourceRoot = 'C:\tmp\cnime-rime-ice',

    [string]$ExpectedRevision = 'b681a34f788795034b3b288830f4861980bc8b0d',

    [string[]]$DomainOverlayPath = @(
        (Join-Path $PSScriptRoot '..\assets\lexicon\cnime-product.tsv'),
        (
            Join-Path $PSScriptRoot `
                '..\artifacts\novel-lexicon\resolved\20260724-g2pw-v2\supplement-source.tsv'
        )
    ),

    [string[]]$ExternalOverlayPath = @(),

    [ValidateRange(0.01, 1.0)]
    [double]$TailWeightScale = 0.85,

    [ValidateRange(1, 12000000)]
    [int64]$ExpectedRecoveredRows = 982245,

    [ValidateRange(1, 1073741824)]
    [int64]$MaxCandidateBytes = 1GB,

    [string]$DataRoot,

    [string]$PythonExe,

    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
if ([string]::IsNullOrWhiteSpace($DataRoot)) {
    $DataRoot = Join-Path $projectRoot 'data-local'
}
$DataRoot = [IO.Path]::GetFullPath($DataRoot)
if ([string]::IsNullOrWhiteSpace($PythonExe)) {
    $candidatePython = Join-Path $projectRoot '.venv-cnime\Scripts\python.exe'
    $PythonExe = if (Test-Path -LiteralPath $candidatePython -PathType Leaf) {
        $candidatePython
    }
    else {
        'python'
    }
}

function Get-Sha256([string]$Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToUpperInvariant()
}

function Invoke-Native(
    [string]$Executable,
    [string[]]$Arguments,
    [string]$Failure
) {
    $output = @(& $Executable @Arguments 2>&1)
    $exitCode = $LASTEXITCODE
    if ($exitCode -ne 0) {
        throw "$Failure (exit $exitCode): $($output -join [Environment]::NewLine)"
    }
    return @($output)
}

if (-not (Test-Path -LiteralPath $SourceRoot -PathType Container)) {
    throw "rime-ice source root does not exist: $SourceRoot"
}
$SourceRoot = (Resolve-Path -LiteralPath $SourceRoot).Path
$sourceGit = @('-c', "safe.directory=$SourceRoot", '-C', $SourceRoot)
$sourceRevision = (& git @sourceGit rev-parse HEAD).Trim()
if ($LASTEXITCODE -ne 0 -or $sourceRevision -ne $ExpectedRevision) {
    throw "rime-ice revision mismatch: expected $ExpectedRevision, actual $sourceRevision"
}
$sourceDirty = @(& git @sourceGit status --porcelain)
if ($LASTEXITCODE -ne 0 -or $sourceDirty.Count -ne 0) {
    throw 'rime-ice source tree must be clean for a reproducible LEX-XL build'
}
$sourceOrigin = (& git @sourceGit remote get-url origin).Trim()
if ($LASTEXITCODE -ne 0 -or $sourceOrigin -notmatch '(?i)iDvel/rime-ice(?:\.git)?$') {
    throw "Unexpected rime-ice origin: $sourceOrigin"
}
$mainDictionary = Join-Path $SourceRoot 'rime_ice.dict.yaml'
$licensePath = Join-Path $SourceRoot 'LICENSE'
if (-not (Test-Path -LiteralPath $mainDictionary -PathType Leaf) -or
    -not (Test-Path -LiteralPath $licensePath -PathType Leaf)) {
    throw 'Pinned rime-ice dictionary or license is missing'
}
$resolvedOverlays = @($DomainOverlayPath | ForEach-Object {
    (Resolve-Path -LiteralPath $_).Path
})
$resolvedExternalOverlays = @($ExternalOverlayPath | ForEach-Object {
    (Resolve-Path -LiteralPath $_).Path
})

Invoke-Native $PythonExe @(
    (Join-Path $projectRoot 'scripts\cnime-data.py'),
    '--root', $DataRoot,
    'init'
) 'CNIME data-root initialization failed' | Out-Null

$runId = 'lex-xl-{0}-{1}' -f (Get-Date -Format 'yyyyMMdd-HHmmss'), $PID
$runRoot = Join-Path $DataRoot "runs\lex-xl\$runId"
$layersRoot = Join-Path $runRoot 'layers'
$candidateRoot = Join-Path $runRoot 'candidate'
$evidenceRoot = Join-Path $runRoot 'evidence'
New-Item -ItemType Directory -Path $candidateRoot, $evidenceRoot -ErrorAction Stop |
    Out-Null

$layerArguments = @(
    (Join-Path $projectRoot 'scripts\build-lex-xl-layers.py'),
    '--source', $mainDictionary,
    '--out', $layersRoot,
    '--tail-weight-scale', $TailWeightScale.ToString(
        [Globalization.CultureInfo]::InvariantCulture
    )
)
foreach ($overlay in $resolvedOverlays) {
    $layerArguments += @('--domain-overlay', $overlay)
}
foreach ($overlay in $resolvedExternalOverlays) {
    $layerArguments += @('--external-overlay', $overlay)
}
$layerStopwatch = [Diagnostics.Stopwatch]::StartNew()
$layerOutput = Invoke-Native $PythonExe $layerArguments 'LEX-XL layer build failed'
$layerStopwatch.Stop()
$layerOutput | Set-Content -LiteralPath (Join-Path $evidenceRoot 'layers.stdout.json') `
    -Encoding utf8
$layersManifestPath = Join-Path $layersRoot 'layers-manifest.json'
$layersManifest = Get-Content -LiteralPath $layersManifestPath -Raw | ConvertFrom-Json
if ([int64]$layersManifest.totals.recovered_rows -ne $ExpectedRecoveredRows) {
    throw (
        'Recovered row count mismatch: expected {0}, actual {1}' -f
        $ExpectedRecoveredRows, $layersManifest.totals.recovered_rows
    )
}

$version = '{0}-tail{1}-v1' -f $sourceRevision.Substring(0, 8), (
    [Math]::Round($TailWeightScale * 100).ToString('000')
)
$sourceMetadata = [ordered]@{
    release_eligible = $false
    source_family = 'rime-ice'
    revision = $sourceRevision
    license = 'GPL-3.0 repository license'
    purpose = 'reproducible-lex-xl-layer-source'
} | ConvertTo-Json -Compress
$sourceImportOutput = Invoke-Native $PythonExe @(
    (Join-Path $projectRoot 'scripts\cnime-data.py'),
    '--root', $DataRoot,
    'import',
    '--kind', 'source',
    '--asset-id', 'lex-xl-rime-ice-layers',
    '--version', $version,
    '--input-dir', $layersRoot,
    '--storage-mode', 'hardlink',
    '--metadata-json', $sourceMetadata
) 'LEX-XL source asset import failed'
$sourceAsset = ($sourceImportOutput -join [Environment]::NewLine) | ConvertFrom-Json
$sourceAssetManifest = Join-Path $DataRoot (
    'sources\lex-xl-rime-ice-layers\{0}\manifest.json' -f $sourceAsset.content_id
)

$tool = Join-Path $projectRoot 'target\release\cnime-lexicon.exe'
if (-not $SkipBuild) {
    Push-Location $projectRoot
    try {
        Invoke-Native 'cargo' @(
            'build', '--release', '-p', 'cnime-lexicon', '--offline'
        ) 'LEX-XL release compiler build failed' | ForEach-Object { Write-Host $_ }
    }
    finally {
        Pop-Location
    }
}
if (-not (Test-Path -LiteralPath $tool -PathType Leaf)) {
    throw "LEX-XL compiler is missing: $tool"
}

$modelPath = Join-Path $candidateRoot 'system.lexicon'
$startInfo = [Diagnostics.ProcessStartInfo]::new()
$startInfo.FileName = $tool
$startInfo.UseShellExecute = $false
$startInfo.CreateNoWindow = $true
$startInfo.RedirectStandardOutput = $true
$startInfo.RedirectStandardError = $true
foreach ($argument in @('compile', '--source', $layersRoot, '--out', $modelPath)) {
    $startInfo.ArgumentList.Add($argument)
}
$process = [Diagnostics.Process]::new()
$process.StartInfo = $startInfo
$compileStopwatch = [Diagnostics.Stopwatch]::StartNew()
if (-not $process.Start()) {
    throw 'Could not start the LEX-XL compiler'
}
$peakWorkingSet = 0L
$peakPrivateBytes = 0L
while (-not $process.HasExited) {
    $process.Refresh()
    $peakWorkingSet = [Math]::Max($peakWorkingSet, $process.WorkingSet64)
    $peakPrivateBytes = [Math]::Max($peakPrivateBytes, $process.PrivateMemorySize64)
    Start-Sleep -Milliseconds 25
}
$compileStopwatch.Stop()
$compileOutput = $process.StandardOutput.ReadToEnd()
$compileError = $process.StandardError.ReadToEnd()
$compileExitCode = $process.ExitCode
$process.Dispose()
$compileOutput | Set-Content -LiteralPath (Join-Path $evidenceRoot 'compile.stdout.txt') `
    -Encoding utf8
$compileError | Set-Content -LiteralPath (Join-Path $evidenceRoot 'compile.stderr.txt') `
    -Encoding utf8
if ($compileExitCode -ne 0) {
    throw "LEX-XL compiler failed (exit $compileExitCode): $compileError"
}
if ($compileOutput -notmatch (
    'compiled files=(\d+) rows=(\d+) accepted=(\d+) ' +
    'skipped_missing_pinyin=(\d+) duplicates=(\d+) entries=(\d+) bytes=(\d+)'
)) {
    throw 'Cannot parse LEX-XL compiler summary'
}
$compileSummary = [ordered]@{
    source_files = [int]$Matches[1]
    rows = [int64]$Matches[2]
    accepted = [int64]$Matches[3]
    skipped_missing_pinyin = [int64]$Matches[4]
    duplicates = [int64]$Matches[5]
    entries = [int64]$Matches[6]
    bytes = [int64]$Matches[7]
}
if ($compileSummary.rows -ne [int64]$layersManifest.totals.rows -or
    $compileSummary.accepted -ne $compileSummary.rows -or
    $compileSummary.skipped_missing_pinyin -ne 0) {
    throw 'LEX-XL compiler did not consume every generated source row'
}

$inspectOutput = Invoke-Native $tool @('inspect', '--model', $modelPath) `
    'LEX-XL candidate validation failed'
$statsOutput = Invoke-Native $tool @('stats', '--model', $modelPath) `
    'LEX-XL candidate statistics failed'
$inspectOutput | Set-Content -LiteralPath (Join-Path $evidenceRoot 'inspect.txt') `
    -Encoding utf8
$statsOutput | Set-Content -LiteralPath (Join-Path $evidenceRoot 'stats.tsv') `
    -Encoding utf8
$inspectText = $inspectOutput -join [Environment]::NewLine
$statsText = $statsOutput -join [Environment]::NewLine
$inspectMatch = [regex]::Match(
    $inspectText,
    'format=(\d+) entries=(\d+)(?: keys=\d+)? syllables=(\d+)'
)
$statsMatch = [regex]::Match($statsText, 'entries=(\d+) keys=(\d+) syllables=(\d+)')
if (-not $inspectMatch.Success -or -not $statsMatch.Success) {
    throw 'Cannot parse LEX-XL inspection or statistics summary'
}
$inspectedFormat = [int]$inspectMatch.Groups[1].Value
$inspectedEntries = [int64]$inspectMatch.Groups[2].Value
$keyCount = [int64]$statsMatch.Groups[2].Value
$syllableCount = [int]$statsMatch.Groups[3].Value
$modelInfo = Get-Item -LiteralPath $modelPath
if ($modelInfo.Length -ne $compileSummary.bytes -or
    $inspectedFormat -ne 3 -or
    $inspectedEntries -ne $compileSummary.entries -or
    $modelInfo.Length -gt $MaxCandidateBytes) {
    throw 'LEX-XL candidate violates size or count consistency gates'
}

$workspaceRevision = (& git -C $projectRoot rev-parse HEAD).Trim()
$workspaceDirty = @(& git -C $projectRoot status --porcelain).Count -ne 0
$sourceManifest = [ordered]@{
    schema = 'cnime-lex-xl-source-v1'
    created_utc = [DateTime]::UtcNow.ToString('o')
    format_version = $inspectedFormat
    release_eligible = $false
    promotion_state = 'candidate-only-pending-combined-quality-resource-gates'
    source = [ordered]@{
        project = 'iDvel/rime-ice'
        origin = $sourceOrigin
        revision = $sourceRevision
        clean = $true
        license_sha256 = Get-Sha256 $licensePath
        layered_asset_manifest = $sourceAssetManifest
        layered_asset_content_id = $sourceAsset.content_id
        layers_manifest_sha256 = Get-Sha256 $layersManifestPath
        domain_overlays = @($resolvedOverlays | ForEach-Object {
            [ordered]@{
                path = [IO.Path]::GetRelativePath($projectRoot, $_).Replace('\', '/')
                bytes = (Get-Item -LiteralPath $_).Length
                sha256 = Get-Sha256 $_
            }
        })
        external_overlays = @($resolvedExternalOverlays | ForEach-Object {
            [ordered]@{
                path = [IO.Path]::GetRelativePath($projectRoot, $_).Replace('\', '/')
                bytes = (Get-Item -LiteralPath $_).Length
                sha256 = Get-Sha256 $_
            }
        })
    }
    policy = [ordered]@{
        runtime_layout = 'single-compact-mmap'
        max_candidate_bytes = $MaxCandidateBytes
        tail_weight_scale = $TailWeightScale
        recovered_rows = $ExpectedRecoveredRows
        raw_source_excerpt_embedded = $false
        promotion_requires = @(
            'OOV', 'Recall@5', 'Top-1', 'pseudo-word-exposure',
            'P95-latency', 'mapped-bytes', 'process-memory'
        )
    }
    compiler = [ordered]@{
        workspace_revision = $workspaceRevision
        workspace_dirty = $workspaceDirty
        executable_sha256 = Get-Sha256 $tool
        command = 'cnime-lexicon compile --source <layers> --out system.lexicon'
        elapsed_seconds = [Math]::Round($compileStopwatch.Elapsed.TotalSeconds, 3)
        peak_working_set_bytes = $peakWorkingSet
        peak_private_bytes = $peakPrivateBytes
        summary = $compileSummary
    }
    output = [ordered]@{
        file = 'system.lexicon'
        bytes = $modelInfo.Length
        sha256 = Get-Sha256 $modelPath
        entries = $inspectedEntries
        keys = $keyCount
        syllables = $syllableCount
    }
}
$sourceManifestPath = Join-Path $candidateRoot 'source-manifest.json'
$sourceManifest | ConvertTo-Json -Depth 10 |
    Set-Content -LiteralPath $sourceManifestPath -Encoding utf8

$lexiconMetadata = [ordered]@{
    release_eligible = $false
    source_family = 'rime-ice-plus-reviewed-external-and-domain-overlays'
    revision = $sourceRevision
    purpose = 'lex-xl-candidate-pending-combined-gates'
    entries = $inspectedEntries
    bytes = $modelInfo.Length
} | ConvertTo-Json -Compress
$lexiconImportOutput = Invoke-Native $PythonExe @(
    (Join-Path $projectRoot 'scripts\cnime-data.py'),
    '--root', $DataRoot,
    'import',
    '--kind', 'lexicon',
    '--asset-id', 'lex-xl-system',
    '--version', $version,
    '--input-dir', $candidateRoot,
    '--storage-mode', 'hardlink',
    '--metadata-json', $lexiconMetadata
) 'LEX-XL candidate asset import failed'
$lexiconAsset = ($lexiconImportOutput -join [Environment]::NewLine) | ConvertFrom-Json
$lexiconAssetManifest = Join-Path $DataRoot (
    'lexicons\lex-xl-system\{0}\manifest.json' -f $lexiconAsset.content_id
)

$result = [ordered]@{
    status = 'passed'
    slice = 'LEX-XL-layered-candidate-build'
    release_eligible = $false
    source_revision = $sourceRevision
    layers_elapsed_seconds = [Math]::Round($layerStopwatch.Elapsed.TotalSeconds, 3)
    compile_elapsed_seconds = [Math]::Round($compileStopwatch.Elapsed.TotalSeconds, 3)
    recovered_rows = $ExpectedRecoveredRows
    entries = $inspectedEntries
    keys = $keyCount
    bytes = $modelInfo.Length
    under_one_gib = $modelInfo.Length -le 1GB
    compiler_peak_working_set_bytes = $peakWorkingSet
    run_root = $runRoot
    source_asset_manifest = $sourceAssetManifest
    lexicon_asset_manifest = $lexiconAssetManifest
}
$result | ConvertTo-Json -Depth 6 |
    Set-Content -LiteralPath (Join-Path $evidenceRoot 'build-result.json') -Encoding utf8
Write-Output ($result | ConvertTo-Json -Depth 6 -Compress)
