[CmdletBinding()]
param(
    [string]$EnvironmentPath = '.venv-g2pw',
    [string]$ModelOutputPath = 'artifacts\g2pw'
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
function Resolve-ProjectPath([string]$Path) {
    if ([IO.Path]::IsPathRooted($Path)) { return [IO.Path]::GetFullPath($Path) }
    return [IO.Path]::GetFullPath((Join-Path $projectRoot $Path))
}

$environment = Resolve-ProjectPath $EnvironmentPath
$python = Join-Path $environment 'Scripts\python.exe'
if (-not (Test-Path -LiteralPath $python -PathType Leaf)) {
    $launcher = Get-Command py.exe -ErrorAction SilentlyContinue
    if ($null -eq $launcher) { throw 'Python launcher py.exe is required.' }
    & $launcher.Source -3.10 -m venv $environment
    if ($LASTEXITCODE -ne 0) { throw 'Creating the Python 3.10 G2PW environment failed.' }
}
$version = & $python -c 'import sys; print(f"{sys.version_info.major}.{sys.version_info.minor}")'
if ($LASTEXITCODE -ne 0 -or $version.Trim() -ne '3.10') {
    throw "G2PW environment must use Python 3.10; found $version"
}
& $python -m pip install -r (Join-Path $projectRoot 'python\requirements-g2pw.txt')
if ($LASTEXITCODE -ne 0) { throw 'Installing pinned G2PW dependencies failed.' }
& $python -m pip check
if ($LASTEXITCODE -ne 0) { throw 'G2PW dependency consistency check failed.' }
& (Join-Path $PSScriptRoot 'download-g2pw.ps1') -OutputPath $ModelOutputPath
if ($LASTEXITCODE -ne 0) { throw 'Downloading or verifying G2PW assets failed.' }

$modelRoot = Resolve-ProjectPath $ModelOutputPath
$env:PYTHONPATH = Join-Path $projectRoot 'python'
$env:HF_HUB_OFFLINE = '1'
$env:TRANSFORMERS_OFFLINE = '1'
& $python (Join-Path $PSScriptRoot 'probe-g2pw.py') `
    --model-dir (Join-Path $modelRoot 'G2PWModel') `
    --vocab (Join-Path $modelRoot 'downloads\vocab.txt') `
    --out (Join-Path $modelRoot 'probe.json')
if ($LASTEXITCODE -ne 0) { throw 'G2PW probe failed.' }
Write-Host "G2PW 离线构建环境已就绪：$environment" -ForegroundColor Green
