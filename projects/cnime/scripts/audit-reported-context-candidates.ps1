[CmdletBinding()]
param(
    [string]$EngineCurrent = 'C:\Program Files\MaNongIme\engine-current.json',
    [string]$OutputRoot = (Join-Path $PSScriptRoot '..\artifacts\context-candidate-audit'),
    [int]$StartupWaitMilliseconds = 10000
)

# Read-only installed-engine audit. Each run uses a private endpoint and an empty
# personal store; only the explicit fixture text below is traced. No installation
# changes, real-user feedback, or real-user observation export is performed.
$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$enginePath = (Resolve-Path -LiteralPath $EngineCurrent).Path
$engine = Get-Content -LiteralPath $enginePath -Raw | ConvertFrom-Json
$installRoot = Split-Path $enginePath -Parent
$hostPath = Join-Path $installRoot $engine.files.'model-runtime/ime-host-windows.exe'.path
$lexiconPath = Join-Path $installRoot $engine.files.'system.lexicon'.path
$probePath = Join-Path $projectRoot 'target\release\cnime-decode-ipc-probe.exe'
$lexiconTool = Join-Path $projectRoot 'target\release\cnime-lexicon.exe'
$hostHash = (Get-FileHash -LiteralPath $hostPath -Algorithm SHA256).Hash
if ($hostHash -ne $engine.files.'model-runtime/ime-host-windows.exe'.sha256) {
    throw 'Installed host hash does not match engine-current.'
}
$scope = 'context-audit-' + [Guid]::NewGuid().ToString('N')
$output = Join-Path ([IO.Path]::GetFullPath($OutputRoot)) (
    [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss') + '-' + $scope
)
New-Item -ItemType Directory -Path $output | Out-Null
$cases = @(
    @{ id='analysis-empty'; input='laifenxi'; context=''; observed='来分享'; desired='来分析' },
    @{ id='analysis-screenshot'; input='laifenxi'; context='想要从日本J联赛的比赛回放'; observed='来分享'; desired='来分析' },
    @{ id='analysis-explicit'; input='laifenxi'; context='这些数据需要仔细研究，接下来'; observed='来分享'; desired='来分析' },
    @{ id='share-complete'; input='laifenxiang'; context='把你的经验拿出来'; observed='来分享'; desired='来分享' },
    @{ id='help-empty'; input='nibangwo'; context=''; observed='你绑我'; desired='你帮我' },
    @{ id='help-screenshot'; input='nibangwo'; context='输入时联想过度，还有很多不能根据上下文进行联想的怎么办？'; observed='你绑我'; desired='你帮我' },
    @{ id='help-explicit'; input='nibangwo'; context='这个问题我不会解决，请'; observed='你绑我'; desired='你帮我' },
    @{ id='bind-reverse-context'; input='nibangwo'; context='绳子就在这里，请'; observed='你绑我'; desired='你绑我' },
    @{ id='help-continuation'; input='nibangwokanxia'; context='这个问题我不会解决，请'; observed='你'; desired='你帮我看下' },
    @{ id='analyse-alone'; input='fenxi'; context=''; observed='分析'; desired='分析' },
    @{ id='help-alone'; input='bangwo'; context=''; observed='帮我'; desired='帮我' },
    @{ id='partial-niha'; input='niha'; context=''; observed='你好'; desired='你好' },
    @{ id='partial-duoshaopi'; input='duoshaopi'; context=''; observed='多少票'; desired='多少票' },
    @{ id='head-empty'; input='youfaxianlexinwenti'; context=''; observed='有发现了新问题'; desired='有发现了新问题' },
    @{ id='head-context'; input='youfaxianlexinwenti'; context='于是'; observed='又发现了新问题'; desired='又发现了新问题' },
    @{ id='domain-context'; input='daping'; context='继续分析，这场比赛'; observed='打平'; desired='打平' }
)
$cases | ConvertTo-Json -Depth 5 | Set-Content (Join-Path $output 'cases.json') -Encoding utf8
Copy-Item -LiteralPath $enginePath -Destination (Join-Path $output 'engine-current.json')
$info = [Diagnostics.ProcessStartInfo]::new()
$info.FileName = $hostPath
$info.UseShellExecute = $false
$info.CreateNoWindow = $true
$info.RedirectStandardOutput = $true
$info.RedirectStandardError = $true
$info.StandardOutputEncoding = [Text.Encoding]::UTF8
$info.StandardErrorEncoding = [Text.Encoding]::UTF8
foreach ($arg in @('--persistent','true','--test-endpoint-scope',$scope,
    '--engine-current',$enginePath,'--user-data-store',(Join-Path $output 'isolated-user-data.dpapi'),
    '--accept-timeout-ms','20000','--io-timeout-ms','1000')) {
    [void]$info.ArgumentList.Add($arg)
}
foreach ($flag in @('CNIME_TRACE_DECODE','CNIME_TRACE_BOUNDARIES','CNIME_TRACE_NEXTWORD')) {
    $info.Environment[$flag] = '1'
}
$results = [Collections.Generic.List[object]]::new()
$hostProcess = [Diagnostics.Process]::Start($info)
# Drain concurrently so fixture traces cannot fill redirected pipes.
$stdout = $hostProcess.StandardOutput.ReadToEndAsync()
$stderr = $hostProcess.StandardError.ReadToEndAsync()
try {
    Start-Sleep -Milliseconds $StartupWaitMilliseconds
    foreach ($case in $cases) {
        $probeInfo = [Diagnostics.ProcessStartInfo]::new()
        $probeInfo.FileName = $probePath
        $probeInfo.UseShellExecute = $false
        $probeInfo.CreateNoWindow = $true
        $probeInfo.RedirectStandardOutput = $true
        $probeInfo.RedirectStandardError = $true
        $probeInfo.StandardOutputEncoding = [Text.Encoding]::UTF8
        $probeInfo.StandardErrorEncoding = [Text.Encoding]::UTF8
        foreach ($arg in @('--test-endpoint-scope',$scope,'--pinyin',$case.input,
            '--expected-candidate','*','--left-context',$case.context,
            '--incremental','true')) {
            [void]$probeInfo.ArgumentList.Add([string]$arg)
        }
        $probe = [Diagnostics.Process]::Start($probeInfo)
        $probeOut = $probe.StandardOutput.ReadToEndAsync()
        $probeErr = $probe.StandardError.ReadToEndAsync()
        if (-not $probe.WaitForExit(30000)) {
            $probe.Kill()
            $probe.WaitForExit()
        }
        $outText = $probeOut.GetAwaiter().GetResult()
        $errText = $probeErr.GetAwaiter().GetResult()
        $outText | Set-Content (Join-Path $output ($case.id + '.json')) -Encoding utf8
        $errText | Set-Content (Join-Path $output ($case.id + '.stderr.txt')) -Encoding utf8
        if ($probe.ExitCode -ne 0) {
            $results.Add([pscustomobject]@{ id=$case.id; input=$case.input; context=$case.context; status='probe-failed'; error=$errText })
            Write-Output "$($case.id): probe-failed"
            continue
        }
        $result = $outText | ConvertFrom-Json
        $texts = @($result.candidates.text)
        $rank = [Array]::IndexOf($texts, [string]$case.desired) + 1
        $results.Add([pscustomobject][ordered]@{
            id=$case.id; input=$case.input; context=$case.context; status='observed';
            top=$result.top_candidate; desired=$case.desired; desired_rank=$rank;
            resolution=$result.resolution; candidates=$result.candidates;
            engine_elapsed_us=$result.engine_elapsed_us;
            incremental_deadline_steps=$result.incremental_deadline_steps
        })
        Write-Output "$($case.id): $($result.top_candidate), desired_rank=$rank, $($result.resolution)"
    }
}
finally {
    & $hostPath --shutdown-existing true --test-endpoint-scope $scope --accept-timeout-ms 3000 --io-timeout-ms 1000 | Out-Null
    if (-not $hostProcess.WaitForExit(5000)) {
        $hostProcess.Kill()
        $hostProcess.WaitForExit()
    }
    $stdout.GetAwaiter().GetResult() | Set-Content (Join-Path $output 'host.stdout.log') -Encoding utf8
    $stderr.GetAwaiter().GetResult() | Set-Content (Join-Path $output 'host.stderr.log') -Encoding utf8
}
foreach ($pinyin in @('laifenxi','nibangwo')) {
    foreach ($mode in @('segment','query','decode','resolve')) {
        $argsForTool = @($mode,'--model',$lexiconPath,'--pinyin',$pinyin)
        if ($mode -eq 'segment') { $argsForTool += @('--max-paths','12') }
        elseif ($mode -eq 'query') { $argsForTool += @('--top-k','16') }
        else { $argsForTool += @('--top-k','16','--beam-width','64') }
        $raw = & $lexiconTool @argsForTool 2>&1
        $raw | Set-Content (Join-Path $output ($pinyin + '-' + $mode + '.txt')) -Encoding utf8
        if ($LASTEXITCODE -ne 0) { throw "Lexicon audit failed: $mode $pinyin" }
    }
}
[ordered]@{
    schema='cnime-reported-context-audit-v1'; created_at_utc=[DateTime]::UtcNow.ToString('o');
    generation=$engine.generation_id; host_path=$hostPath;
    host_sha256=$hostHash;
    probe_sha256=(Get-FileHash -LiteralPath $probePath -Algorithm SHA256).Hash;
    lexicon_tool_sha256=(Get-FileHash -LiteralPath $lexiconTool -Algorithm SHA256).Hash;
    personal_store='isolated-empty-no-feedback'; evidence=$output; cases=@($results.ToArray())
} | ConvertTo-Json -Depth 8 | Set-Content (Join-Path $output 'result.json') -Encoding utf8
Write-Output "Evidence: $output"
