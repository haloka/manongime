[CmdletBinding()]
param(
    [ValidateRange(1, 10)]
    [int]$Cycles = 3
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$m01ArtifactRoot = Join-Path $projectRoot 'artifacts\m0-1'
$m03ArtifactRoot = Join-Path $projectRoot 'artifacts\m0-3'
$runId = '{0}-notepad-fault-degrade-{1:D2}' -f (Get-Date -Format 'yyyyMMdd-HHmmss'), $Cycles
$artifactDir = Join-Path $m03ArtifactRoot $runId
New-Item -ItemType Directory -Path $artifactDir -Force | Out-Null

$faultHostExe = Join-Path $projectRoot 'target\release\cnime-ipc-fault-host.exe'
$builtDll = Join-Path $projectRoot 'target\release\ime_tip_windows.dll'
$deployResultPath = Join-Path $m01ArtifactRoot 'deploy-last.json'
foreach ($requiredFile in @($faultHostExe, $builtDll, $deployResultPath)) {
    if (-not (Test-Path -LiteralPath $requiredFile -PathType Leaf)) {
        throw "Missing M0.3d smoke prerequisite: $requiredFile"
    }
}

$deploy = Get-Content -LiteralPath $deployResultPath -Raw | ConvertFrom-Json
$builtHash = (Get-FileHash -LiteralPath $builtDll -Algorithm SHA256).Hash
if ($deploy.status -ne 'succeeded' -or $deploy.dll_sha256 -ne $builtHash) {
    throw 'Installed TIP is not the current Release DLL. Run scripts\update-m0-1.ps1 -SkipBuild first.'
}

$hostStdout = Join-Path $artifactDir 'fault-host.stdout.txt'
$hostStderr = Join-Path $artifactDir 'fault-host.stderr.txt'
$hostProcess = $null
$startedAt = Get-Date
try {
    $hostProcess = Start-Process `
        -FilePath $faultHostExe `
        -ArgumentList @(
            '--mode', 'abort-on-health',
            '--connections', '1',
            '--accept-timeout-ms', '600000',
            '--io-timeout-ms', '600000',
            '--delay-ms', '0',
            '--linger-ms', '0'
        ) `
        -WorkingDirectory $projectRoot `
        -WindowStyle Hidden `
        -RedirectStandardOutput $hostStdout `
        -RedirectStandardError $hostStderr `
        -PassThru

    $ready = $false
    $readyDeadline = [DateTime]::UtcNow.AddSeconds(10)
    while ([DateTime]::UtcNow -lt $readyDeadline) {
        if ($hostProcess.HasExited) {
            break
        }
        if ((Test-Path -LiteralPath $hostStdout) -and
            ((Get-Content -LiteralPath $hostStdout -Raw -ErrorAction SilentlyContinue) -match
                'ready pipe=')) {
            $ready = $true
            break
        }
        Start-Sleep -Milliseconds 25
    }
    if (-not $ready) {
        throw 'M0.3d fault host did not become ready for the real TIP smoke.'
    }

    Write-Host ''
    Write-Host '当码农想要个输入法 M0.3d：真实故障降级冒烟' -ForegroundColor Cyan
    Write-Host '测试会打开一个空白 Notepad，并在 TIP 首次联机时故意让后台宿主崩溃。'
    Write-Host '只需按窗口提示切换到 CNIME、按 Enter 开始；采集器会验证输入、候选和提交仍正常。'
    Write-Host '完成后切走 CNIME、关闭 Notepad，再按 Enter。'
    Write-Host ''

    & pwsh -NoProfile -ExecutionPolicy Bypass -File `
        (Join-Path $PSScriptRoot 'run-m0-1-composition-soak.ps1') `
        -Cycles $Cycles
    if ($LASTEXITCODE -ne 0) {
        throw "Notepad composition fault smoke failed with exit code $LASTEXITCODE."
    }

    $soakDir = Get-ChildItem -LiteralPath $m01ArtifactRoot -Directory |
        Where-Object {
            $_.Name -like "*-notepad-composition-$('{0:D4}' -f $Cycles)" -and
            $_.LastWriteTime -ge $startedAt
        } |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1
    if ($null -eq $soakDir) {
        throw 'Cannot locate the new Notepad composition evidence directory.'
    }
    $soakSummary = Get-Content -LiteralPath (Join-Path $soakDir.FullName 'summary.json') `
        -Raw | ConvertFrom-Json
    if ($soakSummary.status -ne 'passed' -or
        [int]$soakSummary.completed_cycles -ne $Cycles -or
        -not [bool]$soakSummary.final_diagnostics_quiescent) {
        throw 'Notepad composition did not survive the fault or diagnostics did not quiesce.'
    }

    if (-not $hostProcess.WaitForExit(10000)) {
        throw 'Fault host did not terminate within 10 seconds after the injected abort.'
    }
    $hostProcess.Refresh()
    if ($hostProcess.ExitCode -eq 0) {
        throw 'Fault host was expected to abort but exited zero.'
    }
    $hostText = Get-Content -LiteralPath $hostStdout -Raw
    if ($hostText -notmatch 'injected=abort_on_health request_id=1') {
        throw 'Fault host did not record the expected first-Health abort.'
    }
    $clientPid = if ($hostText -match '(?m)^connection=\d+ client_pid=(\d+)') {
        [int]$Matches[1]
    } else {
        0
    }
    $writerPids = @($soakSummary.diagnostic_writers | ForEach-Object { [int]$_.pid })
    if ($clientPid -eq 0 -or $clientPid -notin $writerPids) {
        throw 'Faulting pipe client PID does not match the Notepad TIP diagnostic writer.'
    }

    $result = [ordered]@{
        status = 'passed'
        slice = 'M0.3d-real-fault-degradation-smoke'
        cycles = $Cycles
        committed_text_fixture = '你好'
        injected_fault = 'abort-on-health'
        actual_tip_client_pid = $clientPid
        diagnostic_writer_pids = $writerPids
        host_exit_code = $hostProcess.ExitCode
        final_diagnostics_quiescent = [bool]$soakSummary.final_diagnostics_quiescent
        installed_dll = [string]$deploy.registered_dll
        installed_dll_sha256 = [string]$deploy.dll_sha256
        composition_evidence = $soakDir.FullName
        artifact_dir = $artifactDir
    }
    $result | ConvertTo-Json -Depth 4 |
        Set-Content -LiteralPath (Join-Path $artifactDir 'result.json') -Encoding utf8
    Write-Host ''
    Write-Host 'M0.3d 真实故障降级冒烟通过，可以关闭本窗口。' -ForegroundColor Green
    Write-Output ($result | ConvertTo-Json -Compress)
}
catch {
    $_ | Out-String | Set-Content -LiteralPath (Join-Path $artifactDir 'failure.txt') -Encoding utf8
    Write-Host ''
    Write-Host "M0.3d 真实故障降级冒烟失败：$($_.Exception.Message)" -ForegroundColor Red
    Write-Host "证据目录：$artifactDir"
    [void](Read-Host '按 Enter 关闭本窗口')
    exit 1
}
finally {
    if ($null -ne $hostProcess -and -not $hostProcess.HasExited) {
        Stop-Process -Id $hostProcess.Id -Force -ErrorAction SilentlyContinue
    }
}
