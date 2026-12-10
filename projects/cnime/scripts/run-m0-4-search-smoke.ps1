[CmdletBinding()]
param(
    [switch]$ValidateOnly
)

$ErrorActionPreference = 'Stop'
$script = Join-Path $PSScriptRoot 'run-m0-3-shell-smoke.ps1'
& $script -CaseSet M04Lexicon -ValidateOnly:$ValidateOnly
exit $LASTEXITCODE
