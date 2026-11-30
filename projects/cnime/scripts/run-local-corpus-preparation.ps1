[CmdletBinding()]
param(
    [string]$SourcePath,
    [string]$AuditPath = 'data-local\runs\corpus-audit\corpus-audit.json',
    [string]$PreparedPath = 'data-local\runs\corpus-prepared',
    [string]$TokenizedPath = 'data-local\runs\corpus-tokenized',
    [string]$PythonPath
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\resolve-tools.ps1')
. (Join-Path $PSScriptRoot 'lib\cnime-data-layout.ps1')
function Resolve-ProjectPath([string]$Path) {
    if ([System.IO.Path]::IsPathRooted($Path)) { return $Path }
    return Join-Path $projectRoot $Path
}

if ([string]::IsNullOrWhiteSpace($PythonPath)) {
    $PythonPath = Resolve-CnimePython -ProjectRoot $projectRoot -Required
}
elseif (-not (Test-Path -LiteralPath $PythonPath -PathType Leaf)) {
    throw "PythonPath does not exist: $PythonPath"
}

$source = Resolve-CnimeDefaultSource `
    -ProjectRoot $projectRoot -SourcePath $SourcePath
$auditPath = Resolve-ProjectPath $AuditPath
$preparedPath = Resolve-ProjectPath $PreparedPath
$tokenizedPath = Resolve-ProjectPath $TokenizedPath
$audit = Get-Content -LiteralPath $auditPath -Raw | ConvertFrom-Json
$preparedManifestPath = Join-Path $preparedPath 'prepared-corpus.json'
$preparedReady = $false
if (Test-Path -LiteralPath $preparedManifestPath -PathType Leaf) {
    $prepared = Get-Content -LiteralPath $preparedManifestPath -Raw | ConvertFrom-Json
    if ($prepared.source_content_id -ne $audit.source_content_id) {
        throw 'Existing prepared corpus belongs to a different source content ID.'
    }
    $preparedReady = $true
    foreach ($split in @('train', 'validation', 'test')) {
        $path = Join-Path $preparedPath "$split.txt"
        if (-not (Test-Path -LiteralPath $path -PathType Leaf) -or
            (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne
                $prepared.splits.$split.sha256) {
            throw "Existing prepared corpus hash mismatch: $split"
        }
    }
}
if (-not $preparedReady) {
    & $PythonPath (Join-Path $PSScriptRoot 'prepare-corpus.py') `
        --source $source `
        --audit $auditPath `
        --out $preparedPath `
        --mode local-research-only
    if ($LASTEXITCODE -ne 0) { throw '语料清洗与切分失败。' }
}
else {
    Write-Host '已验证并复用完成的清洗/切分结果。' -ForegroundColor Cyan
}

$tokenizedManifestPath = Join-Path $tokenizedPath 'tokenized-corpus.json'
$tokenizedReady = $false
if (Test-Path -LiteralPath $tokenizedManifestPath -PathType Leaf) {
    $tokenized = Get-Content -LiteralPath $tokenizedManifestPath -Raw | ConvertFrom-Json
    $prepared = Get-Content -LiteralPath $preparedManifestPath -Raw | ConvertFrom-Json
    if ($tokenized.prepared_content_id -ne $prepared.prepared_content_id) {
        throw 'Existing tokenized corpus belongs to a different prepared content ID.'
    }
    $tokenizedReady = $true
    foreach ($split in @('train', 'validation', 'test')) {
        $path = Join-Path $tokenizedPath "$split.tokens.txt"
        if (-not (Test-Path -LiteralPath $path -PathType Leaf) -or
            (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne
                $tokenized.splits.$split.sha256) {
            throw "Existing tokenized corpus hash mismatch: $split"
        }
    }
}
if (-not $tokenizedReady) {
    & $PythonPath (Join-Path $PSScriptRoot 'tokenize-corpus.py') `
        --source $preparedPath `
        --out $tokenizedPath
    if ($LASTEXITCODE -ne 0) { throw '语料分词失败。' }
}
else {
    Write-Host '已验证并复用完成的分词结果。' -ForegroundColor Cyan
}

Write-Host '本地研究语料清洗、切分和分词完成。' -ForegroundColor Green
