[CmdletBinding()]
param(
    [string]$EngineCurrent = 'C:\Program Files\MaNongIme\engine-current.json',
    [string]$HostPath = (Join-Path $PSScriptRoot '..\target\release\ime-host-windows.exe'),
    [string]$OutputRoot = (Join-Path $PSScriptRoot '..\artifacts\context-comparison')
)
$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$scope = 'context-column-' + [Guid]::NewGuid().ToString('N')
$output = Join-Path ([IO.Path]::GetFullPath($OutputRoot)) ([DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss') + '-' + $scope)
New-Item -ItemType Directory -Path $output | Out-Null
$info = [Diagnostics.ProcessStartInfo]::new()
$info.FileName = (Resolve-Path $HostPath).Path
$info.UseShellExecute = $false
$info.CreateNoWindow = $true
$info.RedirectStandardOutput = $true
$info.RedirectStandardError = $true
foreach($arg in @('--persistent','true','--test-endpoint-scope',$scope,'--engine-current',(Resolve-Path $EngineCurrent).Path,
    '--user-data-store',(Join-Path $output 'test-user-data.dpapi'),'--accept-timeout-ms','20000','--io-timeout-ms','1000')) {
    [void]$info.ArgumentList.Add($arg)
}
$info.Environment['CNIME_TRACE_STRUCTURED_SHADOW'] = '1'
$process = [Diagnostics.Process]::Start($info)
$stdout = $process.StandardOutput.ReadToEndAsync()
$stderr = $process.StandardError.ReadToEndAsync()
$cases = @(
    @{id='help'; raw='nibangwo'; context='这个问题我不会解决，请'},
    @{id='analysis'; raw='laifenxi'; context='想要从日本J联赛的比赛回放'},
    @{id='previous-sentence'; raw='nibangwo'; context='输入时联想过度，还有很多不能根据上下文进行联想的怎么办？'}
)
$results = [Collections.Generic.List[object]]::new()
try {
    Start-Sleep -Seconds 10
    foreach($case in $cases) {
        $raw = & (Join-Path $projectRoot 'target/release/cnime-decode-ipc-probe.exe') --test-endpoint-scope $scope `
            --pinyin $case.raw --left-context $case.context --expected-candidate '*' --context-preview true
        if($LASTEXITCODE -ne 0){throw "Context preview failed: $($case.id)"}
        $result = $raw | ConvertFrom-Json
        if($result.context_preview.status -ne 'ready'){throw 'No real model output'}
        $raw | Set-Content (Join-Path $output ($case.id+'.json')) -Encoding utf8
        $results.Add($result)
        Write-Output "$($case.id): baseline=$($result.top_candidate); model=$($result.context_preview.candidates[0].text)"
    }
    $worker = & (Join-Path $projectRoot 'target/release/cnime-tip-worker-probe.exe') --test-endpoint-scope $scope `
        --expect decode --count 5 --preflight-health true --context-preview true
    if($LASTEXITCODE -ne 0){throw 'TIP asynchronous context preview failed'}
    $worker | Set-Content (Join-Path $output 'tip-worker.txt') -Encoding utf8
}
finally {
    & $HostPath --shutdown-existing true --test-endpoint-scope $scope --accept-timeout-ms 3000 --io-timeout-ms 1000 | Out-Null
    if(-not $process.WaitForExit(5000)){ $process.Kill(); $process.WaitForExit() }
    $stdout.GetAwaiter().GetResult() | Set-Content (Join-Path $output 'host.stdout.log') -Encoding utf8
    $stderr.GetAwaiter().GetResult() | Set-Content (Join-Path $output 'host.stderr.log') -Encoding utf8
}
[ordered]@{schema='cnime-context-comparison-gate-v1';status='passed';cases=$results.Count;tip_worker_passed=$true;
    engine_current=(Resolve-Path $EngineCurrent).Path;host_sha256=(Get-FileHash $HostPath).Hash;evidence=$output} |
    ConvertTo-Json | Set-Content (Join-Path $output 'result.json') -Encoding utf8
Write-Output "Evidence: $output"
