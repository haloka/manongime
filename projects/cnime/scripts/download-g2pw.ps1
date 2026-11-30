[CmdletBinding()]
param(
    [string]$OutputPath = 'artifacts\g2pw'
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
function Resolve-ProjectPath([string]$Path) {
    if ([IO.Path]::IsPathRooted($Path)) { return [IO.Path]::GetFullPath($Path) }
    return [IO.Path]::GetFullPath((Join-Path $projectRoot $Path))
}
function Get-VerifiedDownload(
    [string]$Uri,
    [string]$Path,
    [string]$ExpectedSha256
) {
    if (Test-Path -LiteralPath $Path -PathType Leaf) {
        $existingHash = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash
        if ($existingHash -eq $ExpectedSha256) { return }
        throw "Existing download has the wrong SHA-256: $Path"
    }
    $temporary = "$Path.tmp-$PID"
    Invoke-WebRequest -Uri $Uri -OutFile $temporary -UseBasicParsing
    $actual = (Get-FileHash -LiteralPath $temporary -Algorithm SHA256).Hash
    if ($actual -ne $ExpectedSha256) {
        throw "Downloaded SHA-256 mismatch for $Uri; expected $ExpectedSha256, got $actual"
    }
    Move-Item -LiteralPath $temporary -Destination $Path
}

$output = Resolve-ProjectPath $OutputPath
$downloads = Join-Path $output 'downloads'
$model = Join-Path $output 'G2PWModel'
New-Item -ItemType Directory -Path $downloads -Force | Out-Null
$archive = Join-Path $downloads 'G2PWModel-v2-onnx.zip'
$vocab = Join-Path $downloads 'vocab.txt'
Get-VerifiedDownload `
    -Uri 'https://storage.googleapis.com/esun-ai/g2pW/G2PWModel-v2-onnx.zip' `
    -Path $archive `
    -ExpectedSha256 '699F3C1FD7FB0E2C2D49ED2486826FD5BFF233FEE7759350A91C3B49AEDC4ED2'
Get-VerifiedDownload `
    -Uri 'https://huggingface.co/google-bert/bert-base-chinese/resolve/main/vocab.txt' `
    -Path $vocab `
    -ExpectedSha256 '45BBAC6B341C319ADC98A532532882E91A9CEFC0329AA57BAC9AE761C27B291C'

if (Test-Path -LiteralPath (Join-Path $model 'g2pw.onnx') -PathType Leaf) {
    $modelHash = (Get-FileHash -LiteralPath (Join-Path $model 'g2pw.onnx') -Algorithm SHA256).Hash
    if ($modelHash -ne 'BB40C8C7B5BAA755B2ACD317C6BC5A65E4AF7B80C40A569247FBD76989299999') {
        throw 'Existing extracted G2PW ONNX has the wrong SHA-256.'
    }
}
else {
    $staging = Join-Path $output "extracting-$PID"
    if (Test-Path -LiteralPath $staging) {
        throw "Extraction staging path already exists: $staging"
    }
    Expand-Archive -LiteralPath $archive -DestinationPath $staging
    $stagedModel = Join-Path $staging 'G2PWModel'
    $stagedHash = (Get-FileHash -LiteralPath (
        Join-Path $stagedModel 'g2pw.onnx'
    ) -Algorithm SHA256).Hash
    if ($stagedHash -ne 'BB40C8C7B5BAA755B2ACD317C6BC5A65E4AF7B80C40A569247FBD76989299999') {
        throw 'Extracted G2PW ONNX has the wrong SHA-256.'
    }
    Move-Item -LiteralPath $stagedModel -Destination $model
    $resolvedStaging = (Resolve-Path -LiteralPath $staging).Path
    $resolvedOutput = (Resolve-Path -LiteralPath $output).Path
    if (-not $resolvedStaging.StartsWith(
        $resolvedOutput + [IO.Path]::DirectorySeparatorChar,
        [StringComparison]::OrdinalIgnoreCase
    )) {
        throw "Refusing to remove unexpected staging path: $resolvedStaging"
    }
    Remove-Item -LiteralPath $resolvedStaging -Recurse -Force
}

[pscustomobject]@{
    model = $model
    model_bytes = (Get-Item -LiteralPath (Join-Path $model 'g2pw.onnx')).Length
    model_sha256 = (Get-FileHash -LiteralPath (
        Join-Path $model 'g2pw.onnx'
    ) -Algorithm SHA256).Hash
    vocab = $vocab
    vocab_sha256 = (Get-FileHash -LiteralPath $vocab -Algorithm SHA256).Hash
} | ConvertTo-Json
