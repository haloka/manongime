[CmdletBinding()]
param(
    [string]$LmdgRoot,
    [string]$WanxiangRoot,
    [string]$GramPath,
    [string]$CasesPath,
    [string]$ProtocolPath,
    [string]$CnimeBaselineRoot,
    [string]$OutputRoot,
    [ValidateRange(1, 20)]
    [int]$Rounds = 5
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\resolve-tools.ps1')
$python = Resolve-CnimePython -ProjectRoot $projectRoot -Required
$cargo = Resolve-CnimeCargo -Required
$git = Resolve-CnimeGit -Required

$defaultSourceRoot = Join-Path $projectRoot '.cache\sources\rime-horizontal'
if ([string]::IsNullOrWhiteSpace($LmdgRoot)) {
    $LmdgRoot = Join-Path $defaultSourceRoot 'rime-lmdg'
}
if ([string]::IsNullOrWhiteSpace($WanxiangRoot)) {
    $WanxiangRoot = Join-Path $defaultSourceRoot 'rime-wanxiang'
}
if ([string]::IsNullOrWhiteSpace($GramPath)) {
    $GramPath = Join-Path $defaultSourceRoot 'assets\wanxiang-lts-zh-hans.gram'
}
if ([string]::IsNullOrWhiteSpace($CasesPath)) {
    $CasesPath = Join-Path $projectRoot 'benchmarks\data\keystroke-quality-v1.tsv'
}
if ([string]::IsNullOrWhiteSpace($ProtocolPath)) {
    $ProtocolPath = Join-Path $projectRoot 'benchmarks\rime-horizontal-v2.json'
}
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $projectRoot 'artifacts\quality'
}
if ([string]::IsNullOrWhiteSpace($CnimeBaselineRoot)) {
    $CnimeBaselineRoot = Join-Path $projectRoot (
        'artifacts\quality\20260725-073351-q0-engine-baseline'
    )
}

$lmdgRootFull = (Resolve-Path -LiteralPath $LmdgRoot).Path
$wanxiangRootFull = (Resolve-Path -LiteralPath $WanxiangRoot).Path
$gramPathFull = (Resolve-Path -LiteralPath $GramPath).Path
$casesPathFull = (Resolve-Path -LiteralPath $CasesPath).Path
$protocolPathFull = (Resolve-Path -LiteralPath $ProtocolPath).Path
$schemaCompare = Join-Path $lmdgRootFull 'rime-schema-compare'
$rimeLibrary = Join-Path $schemaCompare 'lib\rime.dll'
if (-not (Test-Path -LiteralPath $rimeLibrary -PathType Leaf)) {
    throw "rime.dll 不存在: $rimeLibrary"
}

$lock = Get-Content -LiteralPath (
    Join-Path $projectRoot 'benchmarks\rime-horizontal-assets.lock.json'
) -Raw | ConvertFrom-Json
$lmdgRevision = (& $git -c "safe.directory=$lmdgRootFull" -C $lmdgRootFull rev-parse HEAD).Trim()
$wanxiangRevision = (& $git -c "safe.directory=$wanxiangRootFull" -C $wanxiangRootFull rev-parse HEAD).Trim()
if ($lmdgRevision -ne $lock.repositories.'rime-lmdg'.revision) {
    throw "RIME-LMDG 修订不匹配: $lmdgRevision"
}
if ($wanxiangRevision -ne $lock.repositories.'rime-wanxiang'.revision) {
    throw "rime-wanxiang 修订不匹配: $wanxiangRevision"
}
$gramHash = (Get-FileHash -LiteralPath $gramPathFull -Algorithm SHA256).Hash.ToLowerInvariant()
if ($gramHash -ne $lock.assets.'wanxiang-lts-zh-hans.gram'.sha256) {
    throw "万象 Gram 哈希不匹配: $gramHash"
}
$protocol = Get-Content -LiteralPath $protocolPathFull -Raw | ConvertFrom-Json
$casesHash = (Get-FileHash -LiteralPath $casesPathFull -Algorithm SHA256).Hash.ToLowerInvariant()
$caseCount = (Import-Csv -LiteralPath $casesPathFull -Delimiter "`t").Count
if ($casesHash -ne $protocol.conversion_track.cases_sha256 -or
    $caseCount -ne $protocol.conversion_track.case_count) {
    throw "横评用例与冻结协议不匹配: count=$caseCount hash=$casesHash"
}

$output = Join-Path ([IO.Path]::GetFullPath($OutputRoot)) (
    (Get-Date -Format 'yyyyMMdd-HHmmss') + '-rime-horizontal-v2'
)
New-Item -ItemType Directory -Path $output -Force | Out-Null
$workRoot = Join-Path $output '_vendor-work'
New-Item -ItemType Directory -Path $workRoot -Force | Out-Null

$vendorSpecs = @(
    [pscustomobject]@{
        id = 'wanxiang'
        work = Join-Path $workRoot 'wanxiang-base'
        gram = $false
    },
    [pscustomobject]@{
        id = 'rime_wanxiang_with_gram'
        work = Join-Path $workRoot 'wanxiang-gram'
        gram = $true
    }
)
foreach ($spec in $vendorSpecs) {
    New-Item -ItemType Directory -Path $spec.work -Force | Out-Null
    Get-ChildItem -LiteralPath $wanxiangRootFull -Force |
        Where-Object Name -ne '.git' |
        Copy-Item -Destination $spec.work -Recurse -Force
    if ($spec.gram) {
        Copy-Item -LiteralPath $gramPathFull -Destination (
            Join-Path $spec.work 'wanxiang-lts-zh-hans.gram'
        ) -Force
    }
}

$env:PYTHONPATH = Join-Path $projectRoot 'python'
foreach ($spec in $vendorSpecs) {
    $vendorOut = Join-Path $output "vendors\$($spec.id)"
    foreach ($round in 1..$Rounds) {
        $roundOut = Join-Path $vendorOut ('round-{0:D2}' -f $round)
        & $python (Join-Path $projectRoot 'scripts\evaluate-rime-keystrokes.py') `
            --schema-compare $schemaCompare `
            --vendor $spec.id `
            --vendor-dir $spec.work `
            --vendor-revision $wanxiangRevision `
            --schema-id wanxiang `
            --cases $casesPathFull `
            --out $roundOut `
            --round $round `
            --candidate-width 5 `
            --warmup-cases 12 `
            --rime-library $rimeLibrary
        if ($LASTEXITCODE -ne 0) {
            throw "万象回放失败: vendor=$($spec.id) round=$round"
        }
        $scoreOut = Join-Path $roundOut 'score'
        & $cargo run --quiet -p cnime-eval -- score-keystrokes `
            --cases $casesPathFull `
            --snapshots (Join-Path $roundOut 'snapshots.tsv') `
            --out $scoreOut
        if ($LASTEXITCODE -ne 0) {
            throw "万象评分失败: vendor=$($spec.id) round=$round"
        }
    }
}

$assetAudit = Join-Path $output 'asset-audit.json'
& $python (Join-Path $projectRoot 'scripts\audit-rime-lmdg-assets.py') `
    --lmdg-root $lmdgRootFull `
    --wanxiang-root $wanxiangRootFull `
    --cases $casesPathFull `
    --gram $gramPathFull `
    --out $assetAudit
if ($LASTEXITCODE -ne 0) { throw 'RIME-LMDG 数据资产审计失败。' }

$summaryArgs = @(
    (Join-Path $projectRoot 'scripts\summarize-rime-horizontal.py'),
    '--root', $output,
    '--cases', $casesPathFull,
    '--asset-audit', $assetAudit,
    '--protocol', $protocol.protocol_id,
    '--out', $output
)
$cnimeScore = Join-Path $CnimeBaselineRoot 'keystroke-score.json'
$cnimeCases = Join-Path $CnimeBaselineRoot 'keystroke-score-cases.tsv'
$cnimeSnapshots = Join-Path $CnimeBaselineRoot 'engine-snapshots.tsv'
if ((Test-Path -LiteralPath $cnimeScore) -and
    (Test-Path -LiteralPath $cnimeCases) -and
    (Test-Path -LiteralPath $cnimeSnapshots)) {
    $summaryArgs += @(
        '--cnime-score', $cnimeScore,
        '--cnime-case-score', $cnimeCases,
        '--cnime-snapshots', $cnimeSnapshots
    )
}
& $python @summaryArgs
if ($LASTEXITCODE -ne 0) { throw '横向评测汇总失败。' }

Write-Host "横向评测完成: $output" -ForegroundColor Green
