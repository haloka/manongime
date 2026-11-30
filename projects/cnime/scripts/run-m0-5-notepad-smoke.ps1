[CmdletBinding()]
param(
    [switch]$SkipBuild,
    [switch]$ValidateOnly,
    [switch]$ReportedRegressionOnly,
    [switch]$M06LongSentenceOnly,
    [switch]$M061PrefixWordsOnly,
    [switch]$M07ToleranceOnly
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$runSuffix = if ($M07ToleranceOnly) {
    '-notepad-m07-tolerance'
} elseif ($M061PrefixWordsOnly) {
    '-notepad-m061-prefix-words'
} elseif ($M06LongSentenceOnly) {
    '-notepad-m06-long-sentence'
} elseif ($ReportedRegressionOnly) {
    '-notepad-m05-reported-regression'
} else {
    '-notepad-m05-rank'
}
$runId = [DateTime]::Now.ToString('yyyyMMdd-HHmmss') + $runSuffix
$artifactMilestone = if ($M07ToleranceOnly) {
    'm0-7'
} elseif ($M06LongSentenceOnly -or $M061PrefixWordsOnly) {
    'm0-6'
} else {
    'm0-5'
}
$artifactDirectory = Join-Path $projectRoot "artifacts\$artifactMilestone\$runId"
New-Item -ItemType Directory -Path $artifactDirectory -Force | Out-Null

$answers = [System.Collections.Generic.List[object]]::new()
$modelHost = $null
$modelHostGeneration = 0
$status = 'failed'
$reason = $null
$package = $null
$preflight = $null
$installedSet = $null
$installedVersion = $null
$installedHostWasRunning = $false
$startupBefore = $null
$hostStopBeforeTest = $null
$hostRestoreAfterTest = $null

function Save-Result {
    $claimed = $status -eq 'passed'
    [ordered]@{
        schema_version = 1
        run_id = $runId
        status = $status
        result_claimed = $claimed
        case_set = if ($M07ToleranceOnly) {
            'm0-7-tolerance'
        } elseif ($M061PrefixWordsOnly) {
            'm0-6-1-prefix-words'
        } elseif ($M06LongSentenceOnly) {
            'm0-6-long-sentence'
        } elseif ($ReportedRegressionOnly) {
            'reported-regression'
        } else {
            'full'
        }
        completed_utc = [DateTime]::UtcNow.ToString('o')
        reason = $reason
        package_payload_id = if ($null -ne $package) { [string]$package.payload_id } else { $null }
        package_directory = if ($null -ne $package) { [string]$package.package_directory } else { $null }
        preflight = $preflight
        installed_set_payload_id = if ($null -ne $installedSet) {
            [string]$installedSet.payload_id
        } else {
            $null
        }
        installed_version = $installedVersion
        installed_host_was_running = $installedHostWasRunning
        startup_before = $startupBefore
        host_stop_before_test = $hostStopBeforeTest
        host_restore_after_test = $hostRestoreAfterTest
        answers = @($answers)
    } | ConvertTo-Json -Depth 8 |
        Set-Content -LiteralPath (Join-Path $artifactDirectory 'manual-result.json') -Encoding utf8
}

function Read-Outcome {
    param(
        [Parameter(Mandatory)][string]$Id,
        [Parameter(Mandatory)][string]$Prompt
    )
    while ($true) {
        $rawValue = Read-Host "$Prompt`n结果：Y=通过  N=失败  S=跳过  Q=结束"
        if ($null -eq $rawValue) {
            throw 'Interactive input is unavailable; launch this smoke in a visible PowerShell window.'
        }
        $value = $rawValue.Trim().ToUpperInvariant()
        if ($value -in @('Y', 'N', 'S', 'Q')) {
            $answers.Add([ordered]@{
                id = $Id
                answer = $value
                recorded_utc = [DateTime]::UtcNow.ToString('o')
            })
            return $value
        }
    }
}

function Set-StatusFromAnswers {
    if (@($answers | Where-Object { $_.answer -eq 'N' }).Count -gt 0) {
        $script:status = 'failed'
        $script:reason = 'one or more operator-observed checks failed'
    }
    elseif (@($answers | Where-Object { $_.answer -eq 'S' }).Count -gt 0) {
        $script:status = 'skipped'
        $script:reason = 'one or more required checks were skipped'
    }
    else {
        $script:status = 'passed'
        $script:reason = 'all required operator-observed checks passed'
    }
}

function Stop-ExactModelHost {
    if ($null -ne $script:modelHost) {
        $script:modelHost.Refresh()
        if (-not $script:modelHost.HasExited) {
            Stop-Process -Id $script:modelHost.Id -Force
            if (-not $script:modelHost.WaitForExit(5000)) {
                throw "Model host PID $($script:modelHost.Id) did not exit."
            }
        }
    }
}

function Stop-ExactModelHostGracefully {
    if ($null -eq $script:modelHost) {
        return
    }
    $script:modelHost.Refresh()
    if ($script:modelHost.HasExited) {
        return
    }
    $shutdown = Stop-CnimeM05UserModelHost `
        -ModelHostPath $script:modelHost.Path `
        -TimeoutMilliseconds 3000
    if (-not [bool]$shutdown.stopped) {
        throw "Owned model host PID $($script:modelHost.Id) did not accept graceful shutdown."
    }
    if (-not $script:modelHost.WaitForExit(3000)) {
        throw "Owned model host PID $($script:modelHost.Id) did not exit after ShutdownAck."
    }
}

function Start-TestModelHost {
    param(
        [Parameter(Mandatory)][string]$PackageDirectory,
        [Parameter(Mandatory)][string]$RankProbe
    )
    $script:modelHostGeneration++
    $stdout = Join-Path $artifactDirectory "model-host-$($script:modelHostGeneration).stdout.txt"
    $stderr = Join-Path $artifactDirectory "model-host-$($script:modelHostGeneration).stderr.txt"
    $arguments = @(
        '--persistent', 'true',
        '--io-timeout-ms', '500',
        '--runtime', 'onnxruntime.dll',
        '--model', 'model/ranker.int8.onnx',
        '--config', 'model/config.json',
        '--vocab', 'model/vocab.json'
    )
    $traceBefore = [Environment]::GetEnvironmentVariable('CNIME_TRACE_RANK', 'Process')
    try {
        [Environment]::SetEnvironmentVariable('CNIME_TRACE_RANK', '1', 'Process')
        $script:modelHost = Start-Process `
            -FilePath (Join-Path $PackageDirectory 'ime-host-windows.exe') `
            -ArgumentList $arguments `
            -WorkingDirectory $PackageDirectory `
            -RedirectStandardOutput $stdout `
            -RedirectStandardError $stderr `
            -PassThru `
            -WindowStyle Hidden
    }
    finally {
        [Environment]::SetEnvironmentVariable('CNIME_TRACE_RANK', $traceBefore, 'Process')
    }

    $lastProbeText = ''
    for ($attempt = 0; $attempt -lt 50; $attempt++) {
        Start-Sleep -Milliseconds 100
        $script:modelHost.Refresh()
        if ($script:modelHost.HasExited) {
            $detail = if (Test-Path -LiteralPath $stderr) {
                Get-Content -LiteralPath $stderr -Raw
            } else {
                ''
            }
            throw "Model host exited before readiness (exit=$($script:modelHost.ExitCode)). $detail"
        }
        $probeOutput = @(& $RankProbe --count 4 --connect-timeout-ms 100 --io-timeout-ms 100 2>&1)
        $probeExit = $LASTEXITCODE
        $lastProbeText = ($probeOutput | ForEach-Object { [string]$_ }) -join [Environment]::NewLine
        if ($probeExit -eq 0) {
            return $lastProbeText | ConvertFrom-Json
        }
    }
    throw "Model host did not become ready. Last probe: $lastProbeText"
}

try {
    . (Join-Path $PSScriptRoot 'lib\m0-5-install-set.ps1')
    . (Join-Path $PSScriptRoot 'lib\m0-5-user-model-host.ps1')
    Push-Location $projectRoot
    try {
        if (-not $SkipBuild -and -not $ValidateOnly) {
            cargo build --release -p cnime-rank-ipc-probe --offline
            if ($LASTEXITCODE -ne 0) {
                throw 'Release build failed.'
            }
        }

        $rankProbe = Join-Path $projectRoot 'target\release\cnime-rank-ipc-probe.exe'
        foreach ($required in @($rankProbe)) {
            if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
                throw "Missing release file: $required"
            }
        }

        $deployResultPath = Join-Path $projectRoot 'artifacts\m0-1\deploy-last.json'
        if (-not (Test-Path -LiteralPath $deployResultPath -PathType Leaf)) {
            throw 'No successful development deployment record exists. Run update-m0-1.ps1 first.'
        }
        $deploy = Get-Content -LiteralPath $deployResultPath -Raw | ConvertFrom-Json
        if ([string]$deploy.status -ne 'succeeded' -or
            -not (Test-Path -LiteralPath ([string]$deploy.registered_dll) -PathType Leaf)) {
            throw 'The registered development TIP is not a complete successful deployment.'
        }
        # The installed content-addressed set is the test subject. A fresh PE relink can change
        # non-semantic build metadata, so comparing it with mutable target\release bytes would
        # reject a valid installed set and make ValidateOnly perform an unexpected build.
        $installedTool = Join-Path (Split-Path -Parent ([string]$deploy.registered_dll)) 'cnime-tipctl.exe'
        $registration = & $installedTool status --json | ConvertFrom-Json
        if ($LASTEXITCODE -ne 0 -or -not $registration.complete -or
            [IO.Path]::GetFullPath([string]$registration.path) -ne
            [IO.Path]::GetFullPath([string]$deploy.registered_dll)) {
            throw 'TSF registration does not point to the verified installed TIP.'
        }

        $installedVersion = Split-Path -Parent ([string]$deploy.registered_dll)
        $installedSet = Get-CnimeM05ValidatedInstallSet $installedVersion
        if ([string]$deploy.install_set_payload_id -ne [string]$installedSet.payload_id -or
            [string]$deploy.model_payload_id -ne [string]$installedSet.model_payload_id -or
            [IO.Path]::GetFullPath([string]$deploy.model_host) -ne
                [IO.Path]::GetFullPath([string]$installedSet.model_host)) {
            throw 'Deployment record does not identify the complete installed M0.5 set.'
        }
        $modelRuntimeDirectory = Join-Path $installedVersion 'model-runtime'
        $package = [pscustomobject]@{
            payload_id = [string]$installedSet.model_payload_id
            package_directory = $modelRuntimeDirectory
        }
        $startupBefore = Get-CnimeM05UserModelHostStartup
        $installedHostWasRunning = @(
            Get-CnimeM05OwnedModelHostProcesses $installedSet.model_host
        ).Count -gt 0

        if ($ValidateOnly) {
            $status = 'validated'
            $reason = 'installed M0.5 set, TIP registration, probe and host ownership preconditions passed; no host or window was started'
            return
        }

        $hostStopBeforeTest = Stop-CnimeM05UserModelHost $installedSet.model_host
        $preflight = Start-TestModelHost `
            -PackageDirectory $modelRuntimeDirectory `
            -RankProbe $rankProbe

        $testDocumentName = if ($M07ToleranceOnly) {
            'notepad-m0-7.txt'
        } else {
            'notepad-m0-5.txt'
        }
        $testDocument = Join-Path $artifactDirectory $testDocumentName
        New-Item -ItemType File -Path $testDocument -Force | Out-Null
        Start-Process -FilePath 'notepad.exe' -ArgumentList @($testDocument) | Out-Null
    }
    finally {
        Pop-Location
    }

    Write-Host ''
    $heading = if ($M07ToleranceOnly) {
        '当码农想要个输入法 M0.7 有界容错 Notepad 人工验收'
    } else {
        '当码农想要个输入法 M0.4/M0.5 Notepad 人工验收'
    }
    Write-Host $heading -ForegroundColor Cyan
    Write-Host '只在刚打开的 Notepad 测试文档中操作；不要在此 PowerShell 窗口输入测试文本。'
    Write-Host '先切到 CNIME，确认测试文档为空。'
    [void](Read-Host '准备好后按 Enter')

    if ($M07ToleranceOnly) {
        $outcome = Read-Outcome -Id 'neighbor_missing_exact_priority' -Prompt @'
依次完成四组短输入，每组之间清空文档：
1. 输入 nihso：候选第一项必须是“你好”，并显示“纠正为 nihao”；列表不能混入只消耗
   ni 的单字。按 Space 只提交一次“你好”，再按一次 Ctrl+Z 必须整体消失。
2. 输入 niho：同样出现带标记的“你好”，按 Escape 后 raw 和候选窗一起消失、零提交。
3. 输入 nih：单字前应先出现“你会、你好”等真实词补全，其中“你好”显示“补全 nihao”，
   随后仍保留“你、尼、泥”等 ni 单字；选择“你好”后只提交一次。
4. 输入正确的 nihao：第一项仍是“你好”，但不能显示任何补全/纠错标记；候选中可正常出现
   ni 单字回退。
'@
        if ($outcome -eq 'Q') { $status = 'skipped'; $reason = 'operator ended the smoke'; return }

        $outcome = Read-Outcome -Id 'correction_edit_generation_stability' -Prompt @'
清空文档，输入 nihso 看见纠错候选后：
1. 按 Backspace 删除末尾 o，再重新输入 o；候选必须按当前 raw 刷新，旧候选不能覆盖回来。
2. 快速继续输入任意字母再退格，preedit 中不得瞬时插入旧汉字/字母，候选窗不能闪烁、
   消失重建、跳位或失去焦点。
3. 最后按 Escape，composition 和候选窗必须一起消失，文档零提交。
'@
        if ($outcome -eq 'Q') { $status = 'skipped'; $reason = 'operator ended the smoke'; return }

        $outcome = Read-Outcome -Id 'm06_long_sentence_regression' -Prompt @'
清空文档，以正常速度连续输入 zhecixitongshiyongchangju：
1. 从首键到末键无可感知停顿，已显示汉字中不瞬时混入字母，候选窗不闪烁。
2. 最终第一项仍为“这次系统使用长句”，其后先是“这次”等真实前缀词，再是 zhe 单字；
   完整句不得带纠错标记，也不能重新出现多条 Beam 伪整词。
3. 按 Space 只提交一次，再按一次 Ctrl+Z 必须整体消失。
'@
        if ($outcome -eq 'Q') { $status = 'skipped'; $reason = 'operator ended the smoke'; return }

        Set-StatusFromAnswers
        return
    }

    if ($M061PrefixWordsOnly) {
        $outcome = Read-Outcome -Id 'decoded_sentence_prefix_word_tier' -Prompt @'
清空文档，连续输入 zhecixitongshiyongchangju，不加空格：
1. 第一项必须是完整“这次系统使用长句”，不得再显示“长巨、长举、长居”等完整 Beam 分支。
2. 完整句后必须先显示真实前缀词“这次”，然后才是“这、着、者”等 zhe 单字；
   低权重噪声“这词”不应出现在首屏。
3. 按数字 2 选择“这次”后，composition 必须成为“这次xitongshiyongchangju”；
   新列表第一项为“系统使用长句”，随后显示真实词“系统”，再显示 xi 单字。
4. 再按数字 2 选择“系统”后，composition 必须成为“这次系统shiyongchangju”；
   新列表应在完整尾句后显示“使用”等真实 shiyong 词，然后才是 shi 单字。
5. 按 Escape 必须取消整个 composition，文档中零提交，候选窗立即消失。
'@
        if ($outcome -eq 'Q') { $status = 'skipped'; $reason = 'operator ended the smoke'; return }

        Set-StatusFromAnswers
        return
    }

    if ($M06LongSentenceOnly) {
        $outcome = Read-Outcome -Id 'incremental_long_sentence_visual_latency' -Prompt @'
清空文档，以正常速度连续输入 zhecixitongshiyongchangju，不加空格：
1. 从首键到末键不得出现可感知停顿，尤其是最后 changju。
2. 已经显示的汉字中不得瞬时插入原始字母再消失；候选窗不得闪烁、消失重建或跳位。
3. 最终首选必须是“这次系统使用长句”。
4. 候选中只能有一条多字整句；第二项开始必须都是 zhe 对应的单字，不能再列
   “这次系统使用长巨、长举、长居”等 Beam 拼接路径。
5. 按 Space 只提交一次完整句子，再按一次 Ctrl+Z 必须整体消失。
'@
        if ($outcome -eq 'Q') { $status = 'skipped'; $reason = 'operator ended the smoke'; return }

        $outcome = Read-Outcome -Id 'incremental_tail_backspace_and_fast_burst' -Prompt @'
再次连续输入 zhecixitongshiyongchangju，然后退格删除末尾 ju，再重新输入 ju：
1. 退格和重新追加都应立即刷新活动尾部，前面的“这次系统使用”保持稳定。
2. 重新输入后首选恢复为“这次系统使用长句”，不得出现旧候选覆盖、字母夹入或明显卡顿。
3. 按 Escape 后拼音和候选窗必须一起消失，文档中零提交。
'@
        if ($outcome -eq 'Q') { $status = 'skipped'; $reason = 'operator ended the smoke'; return }

        Set-StatusFromAnswers
        return
    }

    if ($ReportedRegressionOnly) {
        $outcome = Read-Outcome -Id 'partial_selection_advances_remaining_pinyin' -Prompt @'
输入 shurufa，先按 PageDown 翻到非首页，找到单字“输”后按它当前显示的数字选择：
1. composition 必须变为“输rufa”。
2. 候选必须立即切到剩余 ru/rufa，例如“如法、入、如”；不能继续显示“舒、输、述”。
3. 新列表必须回到首页；候选窗不能闪烁、消失重建或失去输入焦点。观察后按 Escape 清空。
'@
        if ($outcome -eq 'Q') { $status = 'skipped'; $reason = 'operator ended the smoke'; return }

        $outcome = Read-Outcome -Id 'continuous_sentence_complete_decode' -Prompt @'
清空文档，连续输入 zhecixitongshiyongchangju，不加空格：
1. 从首键到末键不得出现可感知停顿，整句首选必须是“这次系统使用长句”。
2. 输入过程中，已经显示的汉字中不得瞬时插入原始字母再消失；候选中也不得混入 Z、H
   等字母或出现“这此系统是用”。
3. 按 Space 后必须只提交一次完整“这次系统使用长句”。
'@
        if ($outcome -eq 'Q') { $status = 'skipped'; $reason = 'operator ended the smoke'; return }

        $outcome = Read-Outcome -Id 'technology_context_variation' -Prompt @'
清空文档，重新输入并提交“这次系统使用”，紧接着输入 xianjin，并等待候选稳定（最多 1 秒）：
1. 完整词首选必须自动成为“先进”。
2. 列表中仍须保留“现金、现今、陷进、献金”等完整词，随后才是单字；候选窗不得闪烁或跳回“现金”。
'@
        if ($outcome -eq 'Q') { $status = 'skipped'; $reason = 'operator ended the smoke'; return }

        $outcome = Read-Outcome -Id 'finance_context_five_candidates' -Prompt @'
清空文档，先输入并提交“公司账户需要”，紧接着输入 xianjin，并等待候选稳定（最多 1 秒）：
1. 完整词首选必须自动成为“现金”。
2. 列表中仍须保留“先进、现今、陷进、献金”等完整词，随后才是单字。
3. 候选窗不得闪烁，也不能先显示“现金”后被旧结果跳回其他候选。
'@
        if ($outcome -eq 'Q') { $status = 'skipped'; $reason = 'operator ended the smoke'; return }

        Set-StatusFromAnswers
        return
    }

    $outcome = Read-Outcome -Id 'base_candidate_shape_and_flicker' -Prompt @'
输入 shurufa：
1. 完整词只能出现真实词条“输入法”，随后是单字（如“输、书、数”），不能出现任意拼接词。
2. 从开始输入到候选稳定，候选窗不得闪烁、消失重建或肉眼跳动。
3. 逐个选择单字后整段提交，按一次 Ctrl+Z 必须整段消失。
'@
    if ($outcome -eq 'Q') { $status = 'skipped'; $reason = 'operator ended the smoke'; return }

    $outcome = Read-Outcome -Id 'technology_context' -Prompt @'
清空文档，先输入并提交“这个系统使用”，紧接着输入 xianjin：
1. 完整词首选必须自动成为“先进”。
2. 列表中仍须保留“现金、现今、陷进、献金”等完整词，随后才是单字；候选窗不得闪烁。
'@
    if ($outcome -eq 'Q') { $status = 'skipped'; $reason = 'operator ended the smoke'; return }

    $outcome = Read-Outcome -Id 'finance_context' -Prompt @'
清空文档，先输入并提交“公司账户需要”，紧接着输入 xianjin：
1. 完整词首选必须自动成为“现金”。
2. 列表中仍须保留“先进、现今、陷进、献金”等完整词，随后才是单字；候选窗不得闪烁。
'@
    if ($outcome -eq 'Q') { $status = 'skipped'; $reason = 'operator ended the smoke'; return }

    $outcome = Read-Outcome -Id 'interaction_freeze' -Prompt @'
清空文档，输入上下文和 xianjin；候选出现后立即按 Down、数字键或点击候选：
1. 已开始交互后，模型迟到结果不得让高亮项或候选顺序跳动。
2. 最终只提交所选候选一次。
'@
    if ($outcome -eq 'Q') { $status = 'skipped'; $reason = 'operator ended the smoke'; return }

    Write-Host ''
    Write-Host '下一项会由脚本精确终止本轮模型宿主，不会关闭 Notepad。'
    Write-Host '按 Enter 后有 10 秒：请切回 Notepad，输入 xianjin 并保持候选窗打开。'
    [void](Read-Host '开始故障注入')
    Start-Sleep -Seconds 10
    Stop-ExactModelHost
    $outcome = Read-Outcome -Id 'host_loss_fallback' -Prompt @'
模型宿主已终止。请在 Notepad 中继续操作：
1. 当前拼音和基础候选仍在，候选不空白、不闪烁。
2. 单字续拼、Space 提交和 Esc 取消均正常。
3. 提交整段后按一次 Ctrl+Z，整段一次消失。
'@
    if ($outcome -eq 'Q') { $status = 'skipped'; $reason = 'operator ended the smoke'; return }

    $preflight = Start-TestModelHost `
        -PackageDirectory ([string]$package.package_directory) `
        -RankProbe (Join-Path $projectRoot 'target\release\cnime-rank-ipc-probe.exe')
    $outcome = Read-Outcome -Id 'host_restart_recovery' -Prompt @'
模型宿主已重新启动。清空文档后重新验证：
1. “这个系统使用” + xianjin 首选“先进”。
2. “公司账户需要” + xianjin 首选“现金”。
3. 无重复提交、残留拼音、候选窗闪烁或宿主卡死。
'@
    if ($outcome -eq 'Q') { $status = 'skipped'; $reason = 'operator ended the smoke'; return }

    Set-StatusFromAnswers
}
catch {
    $status = 'failed'
    $reason = $_.Exception.Message
    throw
}
finally {
    try {
        Stop-ExactModelHostGracefully
    }
    catch {
        $cleanupError = $_
        try {
            Stop-ExactModelHost
        }
        catch {
            Write-Warning "Forced owned-host cleanup also failed: $($_.Exception.Message)"
        }
        if ($status -eq 'passed') {
            $status = 'failed'
            $reason = "owned model-host graceful cleanup failed: $($cleanupError.Exception.Message)"
        }
    }
    $shouldRestoreInstalledHost = -not $ValidateOnly -and
        $null -ne $installedSet -and
        ($installedHostWasRunning -or
            ($null -ne $startupBefore -and [bool]$startupBefore.present))
    if ($shouldRestoreInstalledHost) {
        try {
            $hostRestoreAfterTest = Start-CnimeM05UserModelHost $installedVersion
        }
        catch {
            $hostRestoreAfterTest = [pscustomobject]@{
                started = $false
                error = $_.Exception.Message
            }
            if ($status -eq 'passed') {
                $status = 'failed'
                $reason = "installed model-host restoration failed: $($_.Exception.Message)"
            }
        }
    }
    Save-Result
    Write-Host "证据目录：$artifactDirectory"
    if (-not $ValidateOnly) {
        Write-Host '脚本不会自动关闭 Notepad，以免误伤未保存内容。'
    }
}
