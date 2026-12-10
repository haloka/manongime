[CmdletBinding()]
param(
    [string]$InstallRoot = (Join-Path $env:ProgramFiles 'MaNongIme'),
    [string]$LogPath = (Join-Path $env:LOCALAPPDATA 'MaNongIme\daily-use-observations.dpapi'),
    [string]$HostPath
)

$ErrorActionPreference = 'Stop'
if ([string]::IsNullOrWhiteSpace($HostPath)) {
    $engineCurrentPath = Join-Path $InstallRoot 'engine-current.json'
    if (-not (Test-Path -LiteralPath $engineCurrentPath -PathType Leaf)) {
        throw "CNIME engine-current.json was not found: $engineCurrentPath"
    }
    $engineCurrent = Get-Content -LiteralPath $engineCurrentPath -Raw | ConvertFrom-Json
    $hostRelative = [string](
        $engineCurrent.files.'model-runtime/ime-host-windows.exe'.path
    )
    if ([string]::IsNullOrWhiteSpace($hostRelative)) {
        throw 'The active engine manifest has no model-host path.'
    }
    $HostPath = Join-Path $InstallRoot $hostRelative.Replace('/', '\')
}
$modelHost = [IO.Path]::GetFullPath($HostPath)
if (-not (Test-Path -LiteralPath $modelHost -PathType Leaf)) {
    throw "The active model host was not found: $modelHost"
}

& $modelHost --daily-use-report $LogPath
if ($LASTEXITCODE -ne 0) {
    throw "Daily-use report failed with exit code $LASTEXITCODE."
}
