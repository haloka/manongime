[CmdletBinding()]
param(
    [ValidateRange(1, 10)]
    [int]$Cycles = 3
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$m01ArtifactRoot = Join-Path $projectRoot 'artifacts\m0-1'
$m03ArtifactRoot = Join-Path $projectRoot 'artifacts\m0-3'
$runId = '{0}-notepad-tip-worker-{1:D2}' -f (Get-Date -Format 'yyyyMMdd-HHmmss'), $Cycles
$artifactDir = Join-Path $m03ArtifactRoot $runId
New-Item -ItemType Directory -Path $artifactDir -Force | Out-Null

$hostExe = Join-Path $projectRoot 'target\release\ime-host-windows.exe'
$builtDll = Join-Path $projectRoot 'target\release\ime_tip_windows.dll'
$deployResultPath = Join-Path $m01ArtifactRoot 'deploy-last.json'
foreach ($requiredFile in @($hostExe, $builtDll, $deployResultPath)) {
    if (-not (Test-Path -LiteralPath $requiredFile -PathType Leaf)) {
        throw "Missing M0.3c smoke prerequisite: $requiredFile"
    }
}

$deploy = Get-Content -LiteralPath $deployResultPath -Raw | ConvertFrom-Json
$builtHash = (Get-FileHash -LiteralPath $builtDll -Algorithm SHA256).Hash
if ($deploy.status -ne 'succeeded' -or $deploy.dll_sha256 -ne $builtHash) {
    throw 'Installed TIP is not the current Release DLL. Run scripts\update-m0-1.ps1 -SkipBuild first.'
}

$hostStdout = Join-Path $artifactDir 'host.stdout.txt'
$hostStderr = Join-Path $artifactDir 'host.stderr.txt'
$hostProcess = $null
$startedAt = Get-Date
try {
    $hostProcess = Start-Process `
        -FilePath $hostExe `
        -ArgumentList @(
            '--connections', '1',
            '--accept-timeout-ms', '600000',
            # The host may remain idle while the human completes the controlled Notepad round.
            # Client-side Health still has its independent 45ms hard deadline.
            '--io-timeout-ms', '600000'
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
        throw 'M0.3c host did not become ready for the real TIP smoke.'
    }

    Write-Host ''
    Write-Host 'MaNongIme / CNIME M0.3c：真实 TIP 冒烟' -ForegroundColor Cyan
    Write-Host '接下来的受控脚本会打开一个空白 Notepad。'
    Write-Host '只需按窗口提示切换到 CNIME、按 Enter 开始；完成后切走 CNIME、关闭 Notepad，再按 Enter。'
    Write-Host '中间的输入、候选、提交和计数均由采集器自动验证。'
    Write-Host ''

    & pwsh -NoProfile -ExecutionPolicy Bypass -File `
        (Join-Path $PSScriptRoot 'run-m0-1-composition-soak.ps1') `
        -Cycles $Cycles
    if ($LASTEXITCODE -ne 0) {
        throw "Notepad composition smoke failed with exit code $LASTEXITCODE."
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
    $soakSummaryPath = Join-Path $soakDir.FullName 'summary.json'
    $soakSummary = Get-Content -LiteralPath $soakSummaryPath -Raw | ConvertFrom-Json
    if ($soakSummary.status -ne 'passed' -or
        [int]$soakSummary.completed_cycles -ne $Cycles -or
        -not [bool]$soakSummary.final_diagnostics_quiescent) {
        throw 'Notepad composition summary did not pass or did not reach diagnostic quiescence.'
    }

    if (-not $hostProcess.WaitForExit(10000)) {
        throw 'Actual TIP worker did not disconnect the host within 10 seconds after Deactivate.'
    }
    $hostProcess.Refresh()
    if ($hostProcess.ExitCode -ne 0) {
        $stderr = Get-Content -LiteralPath $hostStderr -Raw -ErrorAction SilentlyContinue
        throw "Actual TIP host failed with exit code $($hostProcess.ExitCode): $stderr"
    }
    $hostText = Get-Content -LiteralPath $hostStdout -Raw
    if ($hostText -notmatch 'health=1 status=passed' -or $hostText -notmatch 'status=passed') {
        throw 'Actual TIP did not complete exactly one activation Health and clean Cancel.'
    }
    $clientPid = if ($hostText -match '(?m)^connection=\d+ client_pid=(\d+)') {
        [int]$Matches[1]
    } else {
        0
    }
    $writerPids = @($soakSummary.diagnostic_writers | ForEach-Object { [int]$_.pid })
    if ($clientPid -eq 0 -or $clientPid -notin $writerPids) {
        throw 'Pipe client PID does not match the Notepad process that published TIP diagnostics.'
    }

    $result = [ordered]@{
        status = 'passed'
        slice = 'M0.3c-real-tip-smoke'
        cycles = $Cycles
        committed_text_fixture = '你好'
        actual_tip_client_pid = $clientPid
        diagnostic_writer_pids = $writerPids
        health_count = 1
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
    Write-Host 'M0.3c 真实 TIP 冒烟通过，可以关闭本窗口。' -ForegroundColor Green
    Write-Output ($result | ConvertTo-Json -Compress)
}
catch {
    $_ | Out-String | Set-Content -LiteralPath (Join-Path $artifactDir 'failure.txt') -Encoding utf8
    Write-Host ''
    Write-Host "M0.3c 真实 TIP 冒烟失败：$($_.Exception.Message)" -ForegroundColor Red
    Write-Host "证据目录：$artifactDir"
    [void](Read-Host '按 Enter 关闭本窗口')
    exit 1
}
finally {
    if ($null -ne $hostProcess -and -not $hostProcess.HasExited) {
        Stop-Process -Id $hostProcess.Id -Force -ErrorAction SilentlyContinue
    }
}
