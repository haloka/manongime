[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$UpdatedInstallSetPath,
    [string]$InstallRoot = (Join-Path $env:ProgramFiles 'MaNongIme'),
    [string]$ArtifactRoot = (Join-Path $PSScriptRoot '..\artifacts\m0-7'),
    [int]$SwitchDelaySeconds = 12,
    [ValidateSet('Chrome', 'Edge')]
    [string]$BrowserHost = 'Chrome'
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$browserProcessName = if ($BrowserHost -eq 'Edge') { 'msedge' } else { 'chrome' }
$requiredProcessNames = @('Notepad', $browserProcessName, 'Code')
. (Join-Path $PSScriptRoot 'lib\m0-5-install-set.ps1')
. (Join-Path $PSScriptRoot 'lib\m0-5-loaded-tip-hosts.ps1')
. (Join-Path $PSScriptRoot 'lib\m0-7-engine-current.ps1')

$principal = [Security.Principal.WindowsPrincipal]::new(
    [Security.Principal.WindowsIdentity]::GetCurrent()
)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'P0 hot-update harness must run in an elevated PowerShell window.'
}

if (-not [IO.Path]::IsPathFullyQualified($UpdatedInstallSetPath)) {
    $UpdatedInstallSetPath = Join-Path $projectRoot $UpdatedInstallSetPath
}
$updatedSet = Get-CnimeM05ValidatedInstallSet $UpdatedInstallSetPath
$statePath = Join-Path $InstallRoot 'install-state.json'
if (-not (Test-Path -LiteralPath $statePath -PathType Leaf)) {
    throw "CNIME install state is missing: $statePath"
}
$stateBefore = Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
$baselineDll = [string]$stateBefore.current_dll
$baselineGeneration = Get-CnimeM071ValidatedEngineCurrent $InstallRoot
$baselineSkin = [string]$baselineGeneration.manifest.files.'candidate-skin.json'.path
$baselineSkinPath = Resolve-CnimeM05ManifestPath $InstallRoot $baselineSkin
$baselineSkinHash = Get-CnimeM05FileSha256 $baselineSkinPath

$runId = [DateTime]::Now.ToString('yyyyMMdd-HHmmss') + '-p0-hot-update'
$artifactDirectory = Join-Path ([IO.Path]::GetFullPath($ArtifactRoot)) $runId
New-Item -ItemType Directory -Path $artifactDirectory -Force | Out-Null
$fixturePath = Join-Path $artifactDirectory 'vscode-hot-update.txt'
Set-Content -LiteralPath $fixturePath -Encoding utf8 -Value ''

function Read-Gate([string]$Prompt) {
    while ($true) {
        $answer = (Read-Host "$Prompt  Y=通过  N=失败  S=跳过").Trim().ToUpperInvariant()
        if ($answer -in @('Y', 'N', 'S')) {
            return $answer
        }
    }
}

function Get-HostRows([object]$Scan) {
    return @(
        @($Scan.current_hosts) + @($Scan.stale_hosts) |
            Where-Object { $_.process_name -iin $requiredProcessNames } |
            Sort-Object process_name, process_id
    )
}

function Get-HostIdentity([object[]]$Rows) {
    return @($Rows | ForEach-Object {
        [ordered]@{
            process_name = [string]$_.process_name
            process_id = [int]$_.process_id
            loaded_dll = [string]$_.loaded_dll
            dll_sha256 = if (Test-Path -LiteralPath ([string]$_.loaded_dll) -PathType Leaf) {
                (Get-FileHash -LiteralPath ([string]$_.loaded_dll) -Algorithm SHA256).Hash
            } else {
                $null
            }
        }
    })
}

Write-Host '当码农想要个输入法 P0 三宿主人工热更新门'
Write-Host "VS Code 测试文件：$fixturePath"
Write-Host ''
Write-Host "先让 Notepad、$BrowserHost、VS Code 全部保持打开："
Write-Host '0. Notepad 必须是 Windows 11 记事本（Notepad.exe），不能用 Notepad++ 代替。'
Write-Host '1. 三个宿主都切到 CNIME，分别输入 nihao。'
Write-Host '2. 均应出现当前皮肤候选框并含“你好”；Space 提交“你好”。'
Write-Host "3. $BrowserHost 必须使用地址栏；CNIME 候选出现后，浏览器建议下拉必须收起，不能重叠、闪烁或来回抢弹窗。"
Write-Host '4. VS Code 必须使用普通文本编辑器。'
$baselineManual = Read-Gate '更新前三宿主结果'
$scanBefore = Get-CnimeM05LoadedTipHostScan $baselineDll
$hostsBefore = Get-HostIdentity (Get-HostRows $scanBefore)
$missingBefore = @(
    $requiredProcessNames |
        Where-Object {
            $requiredName = $_
            @($hostsBefore | Where-Object process_name -ieq $requiredName).Count -lt 1
        }
)
if ($missingBefore.Count -gt 0) {
    throw "P0 热更新前没有观测到以下真实宿主已加载当前 CNIME TIP：$($missingBefore -join ', ')"
}

Write-Host ''
Write-Host '候选会话边界检查：'
Write-Host '1. 此刻不要在 Notepad 留未提交候选；先让本 PowerShell 窗口保持焦点。'
Write-Host "2. 回车启动 $SwitchDelaySeconds 秒倒计时后，立即切到 Notepad 输入 nihao。"
Write-Host '3. 候选框出现后保持 Notepad 焦点，不要再点 PowerShell，也不要提交。'
Write-Host '4. 脚本会在后台切换引擎与新皮肤；切焦点造成的正常取消不计为热更新结果。'
Read-Host '准备好切回 Notepad 后，在这里按 Enter'
for ($remaining = $SwitchDelaySeconds; $remaining -gt 0; $remaining--) {
    Write-Host "将在 $remaining 秒后切换..."
    Start-Sleep -Seconds 1
}

$deployScript = Join-Path $PSScriptRoot 'deploy-m0-5.ps1'
& $deployScript `
    -Mode Update `
    -InstallRoot $InstallRoot `
    -InstallSetPath $updatedSet.root `
    -SkipBuild `
    -NoElevationPrompt

Write-Host ''
Write-Host '现在人工确认：'
Write-Host '1. Notepad 已打开的候选会话在切换瞬间没有消失、改色或改宽；Space 仍提交“你好”。'
Write-Host '2. Notepad 新输入 nihao 后显示颜色/尺寸可识别的新皮肤并提交“你好”。'
Write-Host "3. 不退出 $BrowserHost，在地址栏重复上述新皮肤/提交检查；浏览器建议下拉须保持收起，无重叠、闪烁或抢弹窗，然后 Esc 清空。"
Write-Host '4. 不退出 VS Code，在普通编辑器重复上述新皮肤/提交检查。'
$notepadManual = Read-Gate 'Notepad 会话边界与更新后结果'
$browserManual = Read-Gate "$BrowserHost 地址栏更新后结果"
$vscodeManual = Read-Gate 'VS Code 编辑器更新后结果'

$stateAfter = Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
$currentDll = [string]$stateAfter.current_dll
$generationAfter = Get-CnimeM071ValidatedEngineCurrent $InstallRoot
$updatedSkin = [string]$generationAfter.manifest.files.'candidate-skin.json'.path
$updatedSkinPath = Resolve-CnimeM05ManifestPath $InstallRoot $updatedSkin
$scanAfter = Get-CnimeM05LoadedTipHostScan $currentDll
$hostsAfter = Get-HostIdentity (Get-HostRows $scanAfter)

$continuity = @($hostsBefore | ForEach-Object {
    $before = $_
    $matches = @($hostsAfter | Where-Object {
        $_.process_name -ieq $before.process_name -and
        [int]$_.process_id -eq [int]$before.process_id
    })
    [ordered]@{
        process_name = [string]$before.process_name
        process_id = [int]$before.process_id
        same_pid_after_update = $matches.Count -eq 1
        loaded_dll_unchanged = $matches.Count -eq 1 -and
            [string]::Equals(
                [string]$matches[0].loaded_dll,
                [string]$before.loaded_dll,
                [StringComparison]::OrdinalIgnoreCase
            )
        stable_bridge_hash_matches_registered = $matches.Count -eq 1 -and
            [string]$before.dll_sha256 -eq
            (Get-FileHash -LiteralPath $currentDll -Algorithm SHA256).Hash
    }
})
$requiredProcesses = $requiredProcessNames
$hostCoverage = @($requiredProcesses | ForEach-Object {
    $processName = $_
    [ordered]@{
        process_name = $processName
        before_count = @($hostsBefore | Where-Object process_name -ieq $processName).Count
        continuous_count = @($continuity | Where-Object {
            $_.process_name -ieq $processName -and
            $_.same_pid_after_update -and
            $_.loaded_dll_unchanged -and
            $_.stable_bridge_hash_matches_registered
        }).Count
    }
})
$automatedPassed =
    [string]$generationAfter.generation_id -eq [string]$updatedSet.payload_id -and
    $baselineSkinHash -ne
        (Get-CnimeM05FileSha256 $updatedSkinPath) -and
    @($hostCoverage | Where-Object {
        $_.before_count -lt 1 -or $_.continuous_count -lt 1
    }).Count -eq 0
$manualPassed =
    $baselineManual -eq 'Y' -and
    $notepadManual -eq 'Y' -and
    $browserManual -eq 'Y' -and
    $vscodeManual -eq 'Y'
$skipped = @($baselineManual, $notepadManual, $browserManual, $vscodeManual) -contains 'S'

$result = [ordered]@{
    schema_version = 1
    milestone = 'M0.7.1c-P0-three-host-hot-update'
    status = if ($automatedPassed -and $manualPassed) {
        'passed'
    } elseif ($skipped) {
        'incomplete'
    } else {
        'failed'
    }
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
    baseline = [ordered]@{
        generation_id = [string]$baselineGeneration.generation_id
        skin_path = $baselineSkinPath
        skin_sha256 = $baselineSkinHash
        manual_result = $baselineManual
    }
    updated = [ordered]@{
        generation_id = [string]$generationAfter.generation_id
        previous_generation_id = [string]$generationAfter.previous_generation_id
        skin_path = $updatedSkinPath
        skin_sha256 = Get-CnimeM05FileSha256 $updatedSkinPath
    }
    manual = [ordered]@{
        notepad_session_boundary = $notepadManual
        browser = $BrowserHost
        browser_process = $browserProcessName
        browser_address_bar = $browserManual
        vscode_editor = $vscodeManual
    }
    automated_passed = $automatedPassed
    hosts_before = $hostsBefore
    hosts_after = $hostsAfter
    continuity = $continuity
    host_coverage = $hostCoverage
    scan_before = $scanBefore
    scan_after = $scanAfter
}
$resultPath = Join-Path $artifactDirectory 'result.json'
$result | ConvertTo-Json -Depth 12 |
    Set-Content -LiteralPath $resultPath -Encoding utf8

Write-Host ''
Write-Host "证据：$resultPath"
if ($result.status -eq 'passed') {
    Write-Host 'P0 三宿主人工热更新门通过。' -ForegroundColor Green
    exit 0
}
Write-Warning 'P0 三宿主人工热更新门未闭环。'
exit 1
