[CmdletBinding()]
param(
    [ValidateRange(1, 100)]
    [int]$Cycles = 3,

    [switch]$Formal,

    [switch]$ValidateOnly
)

$arguments = @{
    Cycles = $Cycles
    Formal = $Formal
    ValidateOnly = $ValidateOnly
    Scenario = 'Composition'
}
& (Join-Path $PSScriptRoot 'run-m0-1-focus-soak.ps1') @arguments
exit $LASTEXITCODE
