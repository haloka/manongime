[CmdletBinding()]
param(
    [string]$SourceChannel = 'research-novels-current',
    [string]$SourcePath,
    [switch]$SkipTraining,
    [switch]$PromoteLocalResearch,
    [switch]$VerifyOnly
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\resolve-tools.ps1')
. (Join-Path $PSScriptRoot 'lib\cnime-data-layout.ps1')
$python = Resolve-CnimePython -ProjectRoot $projectRoot -Required
$dataRoot = Resolve-CnimeDataRoot -ProjectRoot $projectRoot
$cli = Join-Path $PSScriptRoot 'cnime-data.py'

function Read-Channel([string]$Channel) {
    $path = Join-Path $dataRoot "channels\$Channel.json"
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "CNIME data channel is missing: $Channel"
    }
    return Get-Content -LiteralPath $path -Raw | ConvertFrom-Json
}

function Verify-Channel([string]$Channel) {
    $pointer = Read-Channel $Channel
    & $python $cli verify --manifest ([string]$pointer.asset_manifest) | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "CNIME data channel verification failed: $Channel"
    }
    return $pointer
}

$source = if ([string]::IsNullOrWhiteSpace($SourcePath)) {
    Verify-Channel $SourceChannel | Out-Null
    Resolve-CnimeDataChannel -ProjectRoot $projectRoot -Channel $SourceChannel
}
else {
    Resolve-CnimeDefaultSource `
        -ProjectRoot $projectRoot -SourcePath $SourcePath
}
Verify-Channel 'local-ngram-baseline-current' | Out-Null
Verify-Channel 'g2pw-helper-current' | Out-Null

$runId = '{0}-{1}' -f (Get-Date -Format 'yyyyMMdd-HHmmss'), $PID
$receiptDirectory = Join-Path $dataRoot 'evidence\pipeline-runs'
New-Item -ItemType Directory -Path $receiptDirectory -Force | Out-Null
$receiptPath = Join-Path $receiptDirectory "$runId.json"

if ($VerifyOnly) {
    $receipt = [ordered]@{
        schema = 'cnime-data-pipeline-receipt-v1'
        run_id = $runId
        status = 'verified'
        source = $source
        source_channel = if ([string]::IsNullOrWhiteSpace($SourcePath)) {
            $SourceChannel
        } else {
            $null
        }
        data_root = $dataRoot
        training_started = $false
    }
    $receipt | ConvertTo-Json -Depth 8 |
        Set-Content -LiteralPath $receiptPath -Encoding utf8
    Write-Output ($receipt | ConvertTo-Json -Depth 8 -Compress)
    return
}

$arguments = @{
    SourcePath = $source
}
if ($SkipTraining) { $arguments.SkipTraining = $true }
if ($PromoteLocalResearch) { $arguments.PromoteLocalResearch = $true }
$output = & (Join-Path $PSScriptRoot 'run-local-corpus-update.ps1') @arguments
if ($LASTEXITCODE -ne 0) { throw 'CNIME corpus update pipeline failed.' }
$update = @($output)[-1] | ConvertFrom-Json

$corpusVersion = [string]$update.corpus_version.tokenized_content_id
$corpusJson = & $python $cli import `
    --kind dataset `
    --asset-id local-corpus `
    --version $corpusVersion `
    --input-dir ([string]$update.corpus_version_path) `
    --storage-mode hardlink `
    --metadata-json '{"release_eligible":false,"usage":"local-research-corpus-version"}'
if ($LASTEXITCODE -ne 0) { throw 'Importing the corpus version failed.' }
$corpusAsset = $corpusJson | ConvertFrom-Json
$corpusManifest = Join-Path $dataRoot (
    "datasets\local-corpus\$($corpusAsset.content_id)\manifest.json"
)
& $python $cli promote `
    --channel local-corpus-current `
    --manifest $corpusManifest `
    --allow-research-only | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'Promoting the corpus channel failed.' }

$modelAsset = $null
if (-not [string]::IsNullOrWhiteSpace([string]$update.model_path)) {
    $modelJson = & $python $cli import `
        --kind model `
        --asset-id local-ngram-candidate `
        --version ([string]$update.model_content_id) `
        --input-dir ([string]$update.model_path) `
        --storage-mode hardlink `
        --metadata-json '{"release_eligible":false,"usage":"local-research-candidate"}'
    if ($LASTEXITCODE -ne 0) { throw 'Importing the candidate model failed.' }
    $modelAsset = $modelJson | ConvertFrom-Json
    if ($PromoteLocalResearch -and $update.promoted_local_research) {
        $modelManifest = Join-Path $dataRoot (
            "models\local-ngram-candidate\$($modelAsset.content_id)\manifest.json"
        )
        & $python $cli promote `
            --channel local-ngram-current `
            --manifest $modelManifest `
            --allow-research-only | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw 'Promoting the research model channel failed.'
        }
    }
}

$receipt = [ordered]@{
    schema = 'cnime-data-pipeline-receipt-v1'
    run_id = $runId
    status = 'completed'
    source = $source
    source_channel = if ([string]::IsNullOrWhiteSpace($SourcePath)) {
        $SourceChannel
    } else {
        $null
    }
    data_root = $dataRoot
    corpus_content_id = $corpusAsset.content_id
    model_content_id = if ($null -ne $modelAsset) {
        $modelAsset.content_id
    } else {
        $null
    }
    promoted_local_research = [bool]$update.promoted_local_research
    release_promotion = 'prohibited-by-this-research-pipeline'
    update_report = $update
}
$receipt | ConvertTo-Json -Depth 16 |
    Set-Content -LiteralPath $receiptPath -Encoding utf8
Write-Output ($receipt | ConvertTo-Json -Depth 16 -Compress)
