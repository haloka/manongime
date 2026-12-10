[CmdletBinding()]
param(
    [string]$InstallRoot = (Join-Path $env:ProgramFiles 'MaNongIme'),
    [string]$InstallSetPath,
    [switch]$SkipBuild,
    [switch]$SkipStartNow,
    [switch]$PrepareOnly,
    [switch]$NoElevationPrompt
)

$ErrorActionPreference = 'Stop'
try {
    & (Join-Path $PSScriptRoot 'deploy-m0-5.ps1') `
        -Mode Install `
        -InstallRoot $InstallRoot `
        -InstallSetPath $InstallSetPath `
        -SkipBuild:$SkipBuild `
        -SkipStartNow:$SkipStartNow `
        -PrepareOnly:$PrepareOnly `
        -NoElevationPrompt:$NoElevationPrompt
    exit 0
}
catch {
    [Console]::Error.WriteLine($_.Exception.ToString())
    exit 1
}
