[CmdletBinding()]
param(
    [string]$InstallRoot = (Join-Path $env:ProgramFiles 'MaNongIme'),
    [string]$LexiconPath,
    [string]$LexiconManifestPath,
    [string]$InstallSetPath,
    [string]$SourcePayloadDirectory,
    [switch]$SkipBuild,
    [switch]$NoElevationPrompt
)

$arguments = @{
    Mode = 'Install'
    InstallRoot = $InstallRoot
    LexiconPath = $LexiconPath
    LexiconManifestPath = $LexiconManifestPath
    InstallSetPath = $InstallSetPath
    SourcePayloadDirectory = $SourcePayloadDirectory
    SkipBuild = $SkipBuild
    NoElevationPrompt = $NoElevationPrompt
}
& (Join-Path $PSScriptRoot 'deploy-m0-1.ps1') @arguments
exit $LASTEXITCODE
