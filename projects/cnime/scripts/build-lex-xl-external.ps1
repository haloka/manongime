[CmdletBinding()]
param(
    [string]$BaseRimeRoot = 'C:\tmp\cnime-rime-ice',

    [string]$ExpectedBaseRimeRevision = 'b681a34f788795034b3b288830f4861980bc8b0d',

    [string]$WanxiangRoot = 'C:\tmp\cnime-rime-wanxiang',

    [string]$ExpectedWanxiangRevision = '21e186ac97bf8b9deb55aaf85c1f67605aba13a0',

    [string]$SogouAssetManifest,

    [string]$SogouSourceLock = (
        Join-Path $PSScriptRoot '..\experiments\local-ceiling-v2\sogou-sources.tsv'
    ),

    [string]$DataRoot,

    [string]$PythonExe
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
if ([string]::IsNullOrWhiteSpace($SogouAssetManifest)) {
    $SogouAssetManifest = Join-Path $DataRoot (
        'sources\sogou-scel-research\' +
        'A631E437F8B54CB49B75D6CCBF98951F489E3608CD18879C335E0DFC974E7617\' +
        'manifest.json'
    )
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

if (-not (Test-Path -LiteralPath $WanxiangRoot -PathType Container)) {
    throw "Wanxiang source root does not exist: $WanxiangRoot"
}
$BaseRimeRoot = (Resolve-Path -LiteralPath $BaseRimeRoot).Path
$baseRimeGit = @('-c', "safe.directory=$BaseRimeRoot", '-C', $BaseRimeRoot)
$baseRimeRevision = (& git @baseRimeGit rev-parse HEAD).Trim()
if ($LASTEXITCODE -ne 0 -or $baseRimeRevision -ne $ExpectedBaseRimeRevision) {
    throw (
        'Base Rime revision mismatch: expected {0}, actual {1}' -f
        $ExpectedBaseRimeRevision, $baseRimeRevision
    )
}
if (@(& git @baseRimeGit status --porcelain).Count -ne 0) {
    throw 'Base Rime source tree must be clean for a reproducible external build'
}
$baseRimeSource = (Resolve-Path -LiteralPath (
    Join-Path $BaseRimeRoot 'rime_ice.dict.yaml'
)).Path
$WanxiangRoot = (Resolve-Path -LiteralPath $WanxiangRoot).Path
$wanxiangGit = @('-c', "safe.directory=$WanxiangRoot", '-C', $WanxiangRoot)
$wanxiangRevision = (& git @wanxiangGit rev-parse HEAD).Trim()
if ($LASTEXITCODE -ne 0 -or $wanxiangRevision -ne $ExpectedWanxiangRevision) {
    throw (
        'Wanxiang revision mismatch: expected {0}, actual {1}' -f
        $ExpectedWanxiangRevision, $wanxiangRevision
    )
}
if (@(& git @wanxiangGit status --porcelain).Count -ne 0) {
    throw 'Wanxiang source tree must be clean for a reproducible external build'
}
$wanxiangOrigin = (& git @wanxiangGit remote get-url origin).Trim()
if ($LASTEXITCODE -ne 0 -or
    $wanxiangOrigin -notmatch '(?i)amzxyz/rime-wanxiang(?:\.git)?$') {
    throw "Unexpected Wanxiang origin: $wanxiangOrigin"
}
$wanxiangLicense = Join-Path $WanxiangRoot 'LICENSE'
if (-not (Test-Path -LiteralPath $wanxiangLicense -PathType Leaf)) {
    throw 'Wanxiang CC-BY-4.0 license is missing'
}

$SogouAssetManifest = (Resolve-Path -LiteralPath $SogouAssetManifest).Path
$SogouSourceLock = (Resolve-Path -LiteralPath $SogouSourceLock).Path
$sogouAssetOutput = Invoke-Native $PythonExe @(
    (Join-Path $projectRoot 'scripts\cnime-data.py'),
    '--root', $DataRoot,
    'verify',
    '--manifest', $SogouAssetManifest
) 'Sogou source asset verification failed'
$sogouAsset = ($sogouAssetOutput -join [Environment]::NewLine) | ConvertFrom-Json
if ([string]$sogouAsset.asset_id -ne 'sogou-scel-research') {
    throw 'Unexpected Sogou source asset ID'
}
$sogouRoot = Join-Path (Split-Path -Parent $SogouAssetManifest) 'files'

$selectedNames = @(
    'jichu', 'duoyin', 'lianxiang', 'shici', 'diming',
    'yixue', 'huaxue', 'yaopin', 'wuzhong'
)
$selectedPaths = @($selectedNames | ForEach-Object {
    (Resolve-Path -LiteralPath (
        Join-Path $WanxiangRoot "dicts\$_.dict.yaml"
    )).Path
})
$versionPath = Join-Path $WanxiangRoot 'version.txt'
if (Test-Path -LiteralPath $versionPath -PathType Leaf) {
    $selectedPaths += (Resolve-Path -LiteralPath $versionPath).Path
}
$selectedPaths += $wanxiangLicense

$sourceMetadata = [ordered]@{
    release_eligible = $false
    source_family = 'rime-wanxiang-selected'
    revision = $wanxiangRevision
    license = 'CC-BY-4.0'
    attribution_required = $true
    excluded = @(
        'cuoyin', 'renming', 'yiren', 'mingren', 'taifeng', 'fangyan', 'zi'
    )
} | ConvertTo-Json -Compress
$importArguments = @(
    (Join-Path $projectRoot 'scripts\cnime-data.py'),
    '--root', $DataRoot,
    'import',
    '--kind', 'source',
    '--asset-id', 'lex-xl-wanxiang-selected',
    '--version', $wanxiangRevision.Substring(0, 12),
    '--storage-mode', 'hardlink',
    '--metadata-json', $sourceMetadata
)
foreach ($path in $selectedPaths) {
    $importArguments += @('--input', $path)
}
$wanxiangImportOutput = Invoke-Native $PythonExe $importArguments `
    'Selected Wanxiang source import failed'
$wanxiangAsset = ($wanxiangImportOutput -join [Environment]::NewLine) |
    ConvertFrom-Json
$wanxiangAssetManifest = Join-Path $DataRoot (
    'sources\lex-xl-wanxiang-selected\{0}\manifest.json' -f
    $wanxiangAsset.content_id
)

$runId = 'external-{0}-{1}' -f (Get-Date -Format 'yyyyMMdd-HHmmss'), $PID
$runRoot = Join-Path $DataRoot "runs\lex-xl\$runId"
$derivedRoot = Join-Path $runRoot 'derived'
$evidenceRoot = Join-Path $runRoot 'evidence'
New-Item -ItemType Directory -Path $evidenceRoot -ErrorAction Stop | Out-Null
$stopwatch = [Diagnostics.Stopwatch]::StartNew()
$buildOutput = Invoke-Native $PythonExe @(
    (Join-Path $projectRoot 'scripts\build-lex-xl-external.py'),
    '--base-rime-source', $baseRimeSource,
    '--wanxiang-root', $WanxiangRoot,
    '--sogou-root', $sogouRoot,
    '--sogou-lock', $SogouSourceLock,
    '--out', $derivedRoot
) 'LEX-XL reviewed external overlay build failed'
$stopwatch.Stop()
$buildOutput | Set-Content -LiteralPath (Join-Path $evidenceRoot 'build.stdout.json') `
    -Encoding utf8
$externalManifestPath = Join-Path $derivedRoot 'external-manifest.json'
$externalManifest = Get-Content -LiteralPath $externalManifestPath -Raw |
    ConvertFrom-Json
if ([int64]$externalManifest.totals.unique_rows -le 0 -or
    [int64]$externalManifest.output.bytes -ne (
        Get-Item -LiteralPath (Join-Path $derivedRoot 'external.tsv')
    ).Length) {
    throw 'LEX-XL reviewed external overlay failed count or size validation'
}

$derivedMetadata = [ordered]@{
    release_eligible = $false
    source_family = 'wanxiang-and-sogou-reviewed-external-overlay'
    wanxiang_content_id = $wanxiangAsset.content_id
    sogou_content_id = $sogouAsset.content_id
    purpose = 'lex-xl-candidate-pending-combined-gates'
} | ConvertTo-Json -Compress
$derivedImportOutput = Invoke-Native $PythonExe @(
    (Join-Path $projectRoot 'scripts\cnime-data.py'),
    '--root', $DataRoot,
    'import',
    '--kind', 'source',
    '--asset-id', 'lex-xl-reviewed-external-overlay',
    '--version', 'v1',
    '--input-dir', $derivedRoot,
    '--storage-mode', 'hardlink',
    '--metadata-json', $derivedMetadata
) 'LEX-XL reviewed external overlay import failed'
$derivedAsset = ($derivedImportOutput -join [Environment]::NewLine) | ConvertFrom-Json
$derivedAssetManifest = Join-Path $DataRoot (
    'sources\lex-xl-reviewed-external-overlay\{0}\manifest.json' -f
    $derivedAsset.content_id
)

$result = [ordered]@{
    status = 'passed'
    slice = 'LEX-XL-reviewed-external-overlay'
    release_eligible = $false
    elapsed_seconds = [Math]::Round($stopwatch.Elapsed.TotalSeconds, 3)
    wanxiang_revision = $wanxiangRevision
    base_rime_revision = $baseRimeRevision
    wanxiang_origin = $wanxiangOrigin
    wanxiang_asset_manifest = $wanxiangAssetManifest
    sogou_asset_manifest = $SogouAssetManifest
    derived_asset_manifest = $derivedAssetManifest
    accepted_before_dedupe = [int64](
        $externalManifest.totals.accepted_before_global_dedupe
    )
    unique_rows = [int64]$externalManifest.totals.unique_rows
    duplicate_rows = [int64]$externalManifest.totals.duplicate_rows
    external_overlay = Join-Path $derivedRoot 'external.tsv'
    external_manifest = $externalManifestPath
    run_root = $runRoot
}
$result | ConvertTo-Json -Depth 6 |
    Set-Content -LiteralPath (Join-Path $evidenceRoot 'build-result.json') -Encoding utf8
Write-Output ($result | ConvertTo-Json -Depth 6 -Compress)
