[CmdletBinding()]
param(
    [switch]$ValidateOnly,
    [switch]$SkipUpdate
)

$ErrorActionPreference = 'Stop'
$roundScript = Join-Path $PSScriptRoot 'run-m0-2-mouse-round.ps1'
& $roundScript -CaseSet M02Display -ValidateOnly:$ValidateOnly -SkipUpdate:$SkipUpdate
exit $LASTEXITCODE
