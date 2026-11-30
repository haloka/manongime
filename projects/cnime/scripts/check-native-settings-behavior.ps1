[CmdletBinding()]
param(
    [string]$HostPath = (Join-Path $PSScriptRoot '..\target\release\ime-host-windows.exe'),
    [string]$EngineCurrent = 'C:\Program Files\MaNongIme\engine-current.json',
    [string]$OutputRoot = (Join-Path $PSScriptRoot '..\artifacts\settings-window-20260916\behavior')
)
$ErrorActionPreference = 'Stop'
$HostPath = [IO.Path]::GetFullPath($HostPath)
$OutputRoot = [IO.Path]::GetFullPath($OutputRoot)
if (Test-Path -LiteralPath $OutputRoot) { throw 'Use a new immutable behavior output directory.' }
New-Item -ItemType Directory -Path $OutputRoot | Out-Null
. (Join-Path $PSScriptRoot 'lib\input-config-compatibility.ps1')
$probe = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\target\release\cnime-decode-ipc-probe.exe'))
$config = [ordered]@{schema_version=1;revision=7;chinese_mode=$true;full_width_punctuation=$true;shift_toggle=$true;traditional=$true;preferences=@{general=@{correction=$false};phrases=@(@{code='cspz';text='设置窗口验证'});appearance=@{page_size=9}}}
$path = Join-Path $OutputRoot 'input-config.json'
$config | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $path -Encoding utf8NoBOM
$original = [IO.File]::ReadAllBytes($path)
$receipt = Convert-CnimeConfigurationForPreviousHost $path $false 9
$downgraded = Get-Content -LiteralPath $path -Raw | ConvertFrom-Json -AsHashtable
if ($downgraded.ContainsKey('preferences') -or $downgraded.ContainsKey('traditional')) { throw 'Legacy downgrade retained unsupported fields.' }
Restore-CnimeConfigurationAfterFailedRollback $receipt
if ([Convert]::ToBase64String([IO.File]::ReadAllBytes($path)) -ne [Convert]::ToBase64String($original)) { throw 'Failed rollback did not restore original bytes.' }
# Retain a legacy basic file plus preferences sidecar; the new host must recover it.
$receipt = Convert-CnimeConfigurationForPreviousHost $path $false 10
$cases = Join-Path $OutputRoot 'cases.jsonl'
@(
    @{case_id='custom';raw_pinyin='cspz';context=''},
    @{case_id='correction-disabled';raw_pinyin='hoxuancide';context='可以，加上吧，另外'}
) | ForEach-Object { $_ | ConvertTo-Json -Compress } | Set-Content -LiteralPath $cases -Encoding utf8NoBOM
$scope = 'settings-' + [Guid]::NewGuid().ToString('N')
$info = [Diagnostics.ProcessStartInfo]::new()
$info.FileName=$HostPath
$info.UseShellExecute=$false
$info.CreateNoWindow=$true
$info.RedirectStandardOutput=$true
$info.RedirectStandardError=$true
foreach($argument in @('--persistent','true','--test-endpoint-scope',$scope,'--engine-current',$EngineCurrent,'--input-config',$path,'--user-data-store',(Join-Path $OutputRoot 'user-data.dpapi'),'--accept-timeout-ms','20000','--io-timeout-ms','1000')){[void]$info.ArgumentList.Add($argument)}
$process=[Diagnostics.Process]::Start($info)
$stdout=$process.StandardOutput.ReadToEndAsync()
$stderr=$process.StandardError.ReadToEndAsync()
try {
    Start-Sleep -Seconds 8
    if ($process.HasExited) {throw 'Scoped settings host exited before probing.'}
    & $probe --test-endpoint-scope $scope --batch-cases $cases --batch-out (Join-Path $OutputRoot 'results.jsonl') --connect-timeout-ms 2000 --io-timeout-ms 1000 --result-timeout-ms 3000 | Set-Content (Join-Path $OutputRoot 'probe.json')
    if ($LASTEXITCODE -ne 0) {throw 'Scoped settings decode probe failed.'}
    $results=@(Get-Content (Join-Path $OutputRoot 'results.jsonl') | ForEach-Object {$_ | ConvertFrom-Json})
    if ($results[0].primary[0].text -ne '设置窗口验证' -or $results[0].primary[0].consumed_input_bytes -ne 4) {throw 'Configured phrase was not returned with complete consumption.'}
    if (@($results[1].primary.text) -contains '候选词的') {throw 'Disabled typo correction still repaired the input.'}
    $restored=Get-Content -LiteralPath $path -Raw | ConvertFrom-Json
    if ($restored.preferences.appearance.page_size -ne 9 -or $restored.preferences.phrases[0].text -ne '设置窗口验证' -or -not $restored.traditional) {throw 'Upgrade did not restore preferences and preserve basic state.'}
    @{status='passed';custom_phrase=$true;correction_disabled=$true;rollback_bytes=$true;upgrade_restored=$true;host_sha256=(Get-FileHash $HostPath).Hash;results=$results} | ConvertTo-Json -Depth 15 | Set-Content (Join-Path $OutputRoot 'verification.json')
    Write-Output 'Native settings behavior gate passed.'
} finally {
    & $HostPath --shutdown-existing true --test-endpoint-scope $scope --accept-timeout-ms 3000 --io-timeout-ms 1000 | Out-Null
    if (-not $process.WaitForExit(5000)) { $process.Kill();$process.WaitForExit() }
    $stdout.GetAwaiter().GetResult() | Set-Content (Join-Path $OutputRoot 'host.stdout.log')
    $stderr.GetAwaiter().GetResult() | Set-Content (Join-Path $OutputRoot 'host.stderr.log')
}
