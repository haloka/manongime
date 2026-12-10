[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$InstallSetPath,
    [switch]$PrepareOnly
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'lib\product-identity.ps1')
. (Join-Path $PSScriptRoot 'lib\m0-5-user-model-host.ps1')
$root = Join-Path $env:ProgramFiles 'MaNongIme'
$package = Get-CnimeM05ValidatedInstallSet $InstallSetPath
if ([IO.Path]::GetFileName($package.model_host) -ne 'MaNongImeHost.exe') { throw 'This installer requires the MaNongIme entry points.' }
$newStatePath = Join-Path $root 'install-state.json'
$current = if (Test-Path -LiteralPath $newStatePath) { Get-Content -LiteralPath $newStatePath -Raw | ConvertFrom-Json } else { $null }
if ($null -ne $current -and $current.current_install_set_payload_id -ne $package.payload_id) { throw 'A different MaNongIme generation is installed; use the quality-gated update workflow.' }
if ($PrepareOnly) {
    [ordered]@{ status='prepared'; system_mutated=$false; install_root=$root; user_data_destination=(Join-Path $env:LOCALAPPDATA 'MaNongIme'); payload_id=$package.payload_id } | ConvertTo-Json
    return
}
& (Join-Path $PSScriptRoot 'deploy-m0-5.ps1') -Mode Install -InstallRoot $root -InstallSetPath $package.root -SkipBuild
