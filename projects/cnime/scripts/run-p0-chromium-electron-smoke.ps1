[CmdletBinding()]
param(
    [string]$ArtifactRoot = (Join-Path $PSScriptRoot '..\artifacts\p0-hosts')
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\m0-5-loaded-tip-hosts.ps1')

$statePath = Join-Path $env:ProgramFiles 'MaNongIme\install-state.json'
if (-not (Test-Path -LiteralPath $statePath -PathType Leaf)) {
    throw "CNIME install state does not exist: $statePath"
}
$state = Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
$expectedDll = [string]$state.current_dll
$runId = [DateTime]::Now.ToString('yyyyMMdd-HHmmss') + '-chromium-electron'
$artifactDirectory = Join-Path ([IO.Path]::GetFullPath($ArtifactRoot)) $runId
New-Item -ItemType Directory -Path $artifactDirectory -Force | Out-Null

function Read-SmokeResult([string]$Prompt) {
    while ($true) {
        $answer = (Read-Host "$Prompt  Y=通过  N=失败  S=跳过").Trim().ToUpperInvariant()
        if ($answer -in @('Y', 'N', 'S')) {
            return $answer
        }
    }
}

function Get-TargetLoadedHosts([object]$Scan, [string]$ProcessName) {
    return @(
        @($Scan.current_hosts) |
            Where-Object { $_.process_name -ieq $ProcessName }
    )
}

$before = Get-CnimeM05LoadedTipHostScan $expectedDll
$fixturePath = Join-Path $artifactDirectory 'vscode-host-smoke.txt'
Set-Content -LiteralPath $fixturePath -Encoding utf8 -Value ''

Write-Host '当码农想要个输入法 P0：Chrome / VS Code 宿主冒烟'
Write-Host "当前注册 DLL：$expectedDll"
Write-Host ''
Write-Host '此脚本不会结束任何应用。若应用在输入法更新前已经打开，请先保存内容并完整退出，再重新打开。'
Write-Host ''
Write-Host 'VS Code：'
Write-Host "1. 用 VS Code 打开：$fixturePath"
Write-Host '2. 在普通文本编辑器中切换到 CNIME，输入 nihao。'
Write-Host '3. 必须出现含“你好”的候选框；按 Space 后必须提交“你好”，原始拼音消失。'
$codeManual = Read-SmokeResult 'VS Code 结果'
$afterCode = Get-CnimeM05LoadedTipHostScan $expectedDll
$codeHosts = Get-TargetLoadedHosts $afterCode 'Code'

Write-Host ''
Write-Host 'Chrome：'
Write-Host '1. 打开一个普通 Chrome 窗口，聚焦地址栏。'
Write-Host '2. 切换到 CNIME，输入 nihao。'
Write-Host '3. 必须出现含“你好”的候选框；按 Space 后必须提交“你好”，原始拼音消失。'
Write-Host '4. 按 Esc 清空地址栏，不要执行搜索。'
$chromeManual = Read-SmokeResult 'Chrome 结果'
$afterChrome = Get-CnimeM05LoadedTipHostScan $expectedDll
$chromeHosts = Get-TargetLoadedHosts $afterChrome 'chrome'

$codePassed = $codeManual -eq 'Y' -and $codeHosts.Count -gt 0
$chromePassed = $chromeManual -eq 'Y' -and $chromeHosts.Count -gt 0
$result = [ordered]@{
    schema_version = 1
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
    status = if ($codePassed -and $chromePassed) {
        'passed'
    }
    elseif ($codeManual -eq 'S' -or $chromeManual -eq 'S') {
        'incomplete'
    }
    else {
        'failed'
    }
    expected_dll = $expectedDll
    vscode = [ordered]@{
        manual_result = $codeManual
        current_tip_hosts = @($codeHosts)
        passed = $codePassed
    }
    chrome = [ordered]@{
        manual_result = $chromeManual
        current_tip_hosts = @($chromeHosts)
        passed = $chromePassed
    }
    scan_before = $before
    scan_after_vscode = $afterCode
    scan_after_chrome = $afterChrome
}
$resultPath = Join-Path $artifactDirectory 'result.json'
$result | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $resultPath -Encoding utf8

Write-Host ''
Write-Host "证据目录：$artifactDirectory"
if ($result.status -eq 'passed') {
    Write-Host 'Chrome / VS Code P0 宿主冒烟通过。' -ForegroundColor Green
    exit 0
}
Write-Warning 'Chrome / VS Code P0 宿主冒烟未闭环；请保留证据目录供诊断。'
exit 1
