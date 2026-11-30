[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\m0-5-loaded-tip-hosts.ps1')

function Assert-True([bool]$Condition, [string]$Message) {
    if (-not $Condition) {
        throw $Message
    }
}

$expected = 'C:\Program Files\MaNongIme\versions\CURRENT\ime_tip_windows.dll'
$fixture = @(
    [pscustomobject]@{
        process_name = 'notepad'
        process_id = 101
        loaded_dll = 'c:\program files\cnime-m0.1\versions\current\ime_tip_windows.dll'
    },
    [pscustomobject]@{
        process_name = 'Code'
        process_id = 202
        loaded_dll = 'C:\Program Files\MaNongIme\versions\OLD\ime_tip_windows.dll'
    }
)
$mixed = Compare-CnimeM05LoadedTipHosts -ExpectedDll $expected -LoadedHosts $fixture
Assert-True ($mixed.scanned_host_count -eq 2) 'Expected both fixture hosts to be classified.'
Assert-True ($mixed.current_hosts.Count -eq 1) 'Expected one current fixture host.'
Assert-True ($mixed.stale_hosts.Count -eq 1) 'Expected one stale fixture host.'
Assert-True ([bool]$mixed.restart_required) 'A stale fixture host must require restart.'
Assert-True ($mixed.stale_hosts[0].process_name -eq 'Code') 'Expected Code to be the stale fixture host.'

$empty = Compare-CnimeM05LoadedTipHosts -ExpectedDll $expected -LoadedHosts @()
Assert-True ($empty.scanned_host_count -eq 0) 'Expected an empty host scan.'
Assert-True (-not [bool]$empty.restart_required) 'An empty host scan must not require restart.'

$installedStatePath = Join-Path $env:ProgramFiles 'MaNongIme\install-state.json'
$liveExpected = if (Test-Path -LiteralPath $installedStatePath -PathType Leaf) {
    [string](
        Get-Content -LiteralPath $installedStatePath -Raw |
            ConvertFrom-Json
    ).current_dll
}
else {
    $expected
}
$liveScan = Get-CnimeM05LoadedTipHostScan $liveExpected
Assert-True ($liveScan.loaded_host_count -ge 0) 'Live scan did not return a valid host count.'
Assert-True ($liveScan.scan_error_count -ge 0) 'Live scan did not return a valid error count.'

$result = [ordered]@{
    schema_version = 1
    passed = $true
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
    fixture_checks = 7
    live_scan_read_only = $true
    live_scan = $liveScan
}
$artifactDirectory = Join-Path $projectRoot 'artifacts\m0-5'
New-Item -ItemType Directory -Path $artifactDirectory -Force | Out-Null
$resultPath = Join-Path $artifactDirectory 'loaded-tip-hosts-check-last.json'
$result | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $resultPath -Encoding utf8
$result | ConvertTo-Json -Depth 8
