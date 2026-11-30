[CmdletBinding()]
param(
    [string]$SourceLock = (
        Join-Path $PSScriptRoot '..\experiments\nextword-r12\frozen-sources.lock.json'
    ),
    [Parameter(Mandatory)]
    [string]$Out
)

$ErrorActionPreference = 'Stop'
$sourceLockPath = (Resolve-Path -LiteralPath $SourceLock).Path
$lock = Get-Content -LiteralPath $sourceLockPath -Raw | ConvertFrom-Json
if ($lock.schema -ne 'cnime-nextword-r12-multisource-lock-v1') {
    throw "Unsupported R12 source lock: $sourceLockPath"
}
if (
    $lock.created_before_local_r12_source_payload_download_or_parse -ne $true
) {
    throw 'R12 source lock was not created before payload access'
}

$outPath = [IO.Path]::GetFullPath($Out)
[IO.Directory]::CreateDirectory($outPath) | Out-Null
$receipts = @()
foreach ($source in $lock.sources) {
    $repoPath = [string]$source.path
    $localPath = ([string]$source.local_path).Replace('/', '\')
    $repoPathWindows = $repoPath.Replace('/', '\')
    if (-not $localPath.EndsWith($repoPathWindows)) {
        throw "R12 local path does not end in repository path: $localPath"
    }
    $prefixLength = $localPath.Length - $repoPathWindows.Length
    $prefix = $localPath.Substring(0, $prefixLength).TrimEnd('\')
    $localDir = if ($prefix) {
        Join-Path $outPath $prefix
    }
    else {
        $outPath
    }
    [IO.Directory]::CreateDirectory($localDir) | Out-Null
    $destination = Join-Path $outPath $localPath
    if (Test-Path -LiteralPath $destination) {
        throw "R12 source already exists; refusing to overwrite: $destination"
    }
    hf download $source.repository $repoPath `
        --repo-type dataset `
        --revision $source.revision `
        --local-dir $localDir
    if (-not (Test-Path -LiteralPath $destination -PathType Leaf)) {
        throw "HF download did not create the locked R12 file: $destination"
    }
    $bytes = (Get-Item -LiteralPath $destination).Length
    $sha256 = (
        Get-FileHash -LiteralPath $destination -Algorithm SHA256
    ).Hash.ToLowerInvariant()
    if ($bytes -ne [long]$source.bytes) {
        throw "R12 source byte mismatch: $destination"
    }
    if ($source.sha256 -and $sha256 -ne [string]$source.sha256) {
        throw "R12 source SHA-256 mismatch: $destination"
    }
    $receipts += [ordered]@{
        source_id = $source.source_id
        repository = $source.repository
        revision = $source.revision
        repository_path = $repoPath
        local_path = $destination
        bytes = $bytes
        sha256 = $sha256
    }
}

$receiptPath = Join-Path $outPath 'download.receipt.json'
[ordered]@{
    schema = 'cnime-nextword-r12-source-download-receipt-v1'
    milestone = 'M0.8/Q1.5-R12-01'
    source_lock = [ordered]@{
        path = $sourceLockPath
        sha256 = (
            Get-FileHash -LiteralPath $sourceLockPath -Algorithm SHA256
        ).Hash.ToLowerInvariant()
    }
    sources = $receipts
} | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $receiptPath -Encoding utf8
Get-Content -LiteralPath $receiptPath -Raw
