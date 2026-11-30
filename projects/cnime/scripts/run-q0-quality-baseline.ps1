[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$EngineCurrentPath,
    [string]$CasesPath,
    [string]$OutputPath,
    [ValidateRange(1000, 60000)]
    [int]$StartupTimeoutMs = 15000,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\resolve-tools.ps1')

$engineCurrent = (Resolve-Path -LiteralPath $EngineCurrentPath).Path
$engineRoot = Split-Path -Parent $engineCurrent
$manifest = Get-Content -LiteralPath $engineCurrent -Raw | ConvertFrom-Json
if ([string]$manifest.schema -ne 'cnime-engine-current-v1' -or
    [string]::IsNullOrWhiteSpace([string]$manifest.generation_id)) {
    throw "不是兼容的 engine-current manifest: $engineCurrent"
}

$hostIdentity = $manifest.files.'model-runtime/ime-host-windows.exe'
if ($null -eq $hostIdentity -or [string]::IsNullOrWhiteSpace([string]$hostIdentity.path)) {
    throw 'engine-current manifest 缺少进程外引擎路径。'
}
$hostPath = [IO.Path]::GetFullPath((Join-Path $engineRoot ([string]$hostIdentity.path)))
if (-not $hostPath.StartsWith(
        $engineRoot + [IO.Path]::DirectorySeparatorChar,
        [StringComparison]::OrdinalIgnoreCase
    ) -or
    -not (Test-Path -LiteralPath $hostPath -PathType Leaf)) {
    throw "进程外引擎路径越界或不存在: $hostPath"
}

if ([string]::IsNullOrWhiteSpace($CasesPath)) {
    $CasesPath = Join-Path $projectRoot 'benchmarks\data\keystroke-quality-smoke.tsv'
}
$cases = (Resolve-Path -LiteralPath $CasesPath).Path
if ([string]::IsNullOrWhiteSpace($OutputPath)) {
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $OutputPath = Join-Path $projectRoot "artifacts\quality\$stamp-q0-engine-baseline"
}
$output = [IO.Path]::GetFullPath($OutputPath)
New-Item -ItemType Directory -Path $output -Force | Out-Null

$cargo = Resolve-CnimeCargo -Required
if (-not $SkipBuild) {
    & $cargo build --release --offline -p cnime-decode-ipc-probe -p cnime-eval
    if ($LASTEXITCODE -ne 0) {
        throw 'Q0 轨迹探针或评分器构建失败。'
    }
}

$probe = Join-Path $projectRoot 'target\release\cnime-decode-ipc-probe.exe'
$evaluator = Join-Path $projectRoot 'target\release\cnime-eval.exe'
foreach ($tool in @($probe, $evaluator)) {
    if (-not (Test-Path -LiteralPath $tool -PathType Leaf)) {
        throw "缺少 Q0 工具: $tool"
    }
}

$validationOutput = @(
    & $hostPath --validate-engine-current true --engine-current $engineCurrent 2>&1 |
        ForEach-Object { $_ }
)
if ($LASTEXITCODE -ne 0 -or
    @($validationOutput | Where-Object { [string]$_ -like 'status=passed generation=*' }).Count -ne 1) {
    throw "engine-current 验证失败: $($validationOutput -join ' ')"
}

$scope = 'q0-quality-' + [Guid]::NewGuid().ToString('N')
$hostStdout = Join-Path $output 'host.stdout.log'
$hostStderr = Join-Path $output 'host.stderr.log'
$snapshots = Join-Path $output 'engine-snapshots.tsv'
$deadlines = Join-Path $output 'engine-deadlines.tsv'
$hostProcess = $null
$shutdownSucceeded = $false

try {
    $startupStopwatch = [Diagnostics.Stopwatch]::StartNew()
    $hostProcess = Start-Process `
        -FilePath $hostPath `
        -ArgumentList @(
            '--persistent', 'true',
            '--engine-current', ('"' + $engineCurrent.Replace('"', '\"') + '"'),
            '--test-endpoint-scope', $scope,
            '--io-timeout-ms', '500'
        ) `
        -WorkingDirectory (Split-Path -Parent $hostPath) `
        -WindowStyle Hidden `
        -RedirectStandardOutput $hostStdout `
        -RedirectStandardError $hostStderr `
        -PassThru

    $readyDeadline = [DateTime]::UtcNow.AddMilliseconds($StartupTimeoutMs)
    do {
        Start-Sleep -Milliseconds 25
        $hostProcess.Refresh()
        if ($hostProcess.HasExited) {
            $hostError = if (Test-Path -LiteralPath $hostStderr) {
                Get-Content -LiteralPath $hostStderr -Raw
            } else {
                ''
            }
            throw "Q0 隔离引擎在就绪前退出。$hostError"
        }
        $readyText = if (Test-Path -LiteralPath $hostStdout) {
            [string](Get-Content -LiteralPath $hostStdout -Raw)
        } else {
            ''
        }
    } while (
        -not ($readyText -match '(?m)^ready pipe=') -and
        [DateTime]::UtcNow -lt $readyDeadline
    )
    if (-not ($readyText -match '(?m)^ready pipe=')) {
        throw "Q0 隔离引擎在 ${StartupTimeoutMs}ms 内未就绪。"
    }
    $startupStopwatch.Stop()
    $startupReadyMs = [int64]$startupStopwatch.ElapsedMilliseconds
    $hostProcess.Refresh()
    $readyWorkingSet = [int64]$hostProcess.WorkingSet64
    $readyPrivateBytes = [int64]$hostProcess.PrivateMemorySize64

    $probeOutput = @(
        & $probe `
            --test-endpoint-scope $scope `
            --cases $cases `
            --snapshots-out $snapshots `
            --deadlines-out $deadlines `
            --left-context '' `
            --result-timeout-ms 1000 2>&1
    )
    if ($LASTEXITCODE -ne 0) {
        throw "Q0 真实 IPC 轨迹回放失败: $($probeOutput -join ' ')"
    }
    $probeResultLine = @(
        $probeOutput |
            Where-Object { [string]$_ -like '{"case_count":*' } |
            Select-Object -First 1
    )
    if ($probeResultLine.Count -ne 1) {
        throw 'Q0 真实 IPC 轨迹回放没有机器可读结果。'
    }
    $probeResult = [string]$probeResultLine[0] | ConvertFrom-Json
    if ([string]$probeResult.status -ne 'passed' -or
        [string]$probeResult.engine_generation -ne [string]$manifest.generation_id) {
        throw 'Q0 轨迹回放使用了错误的引擎 generation。'
    }

    & $evaluator score-keystrokes --cases $cases --snapshots $snapshots --out $output
    if ($LASTEXITCODE -ne 0) {
        throw 'Q0 当前引擎轨迹评分失败。'
    }
    $score = Get-Content -LiteralPath (Join-Path $output 'keystroke-score.json') -Raw |
        ConvertFrom-Json
    $hostProcess.Refresh()
    $peakWorkingSet = [int64]$hostProcess.PeakWorkingSet64
    $postRunPrivateBytes = [int64]$hostProcess.PrivateMemorySize64

    $shutdownOutput = @(
        & $hostPath `
            --shutdown-existing true `
            --test-endpoint-scope $scope `
            --accept-timeout-ms 500 `
            --io-timeout-ms 500 2>&1
    )
    if ($LASTEXITCODE -ne 0 -or -not $hostProcess.WaitForExit(2000)) {
        throw "Q0 隔离引擎没有正常关闭: $($shutdownOutput -join ' ')"
    }
    $shutdownSucceeded = $hostProcess.ExitCode -eq 0
    if (-not $shutdownSucceeded) {
        throw "Q0 隔离引擎退出码异常: $($hostProcess.ExitCode)"
    }

    [ordered]@{
        schema = 'cnime-q0-quality-baseline-v1'
        status = 'passed'
        measured_utc = [DateTime]::UtcNow.ToString('o')
        engine_generation = [string]$manifest.generation_id
        engine_current = $engineCurrent
        engine_current_sha256 = (Get-FileHash -LiteralPath $engineCurrent -Algorithm SHA256).Hash
        cases = $cases
        cases_sha256 = (Get-FileHash -LiteralPath $cases -Algorithm SHA256).Hash
        snapshots = $snapshots
        snapshots_sha256 = (Get-FileHash -LiteralPath $snapshots -Algorithm SHA256).Hash
        deadlines = $deadlines
        deadlines_sha256 = (Get-FileHash -LiteralPath $deadlines -Algorithm SHA256).Hash
        measurement_boundary = 'scoped_named_pipe_roundtrip'
        startup_ready_ms = $startupReadyMs
        startup_timeout_ms = $StartupTimeoutMs
        score = $score.overall
        probe = $probeResult
        host_resources = [ordered]@{
            ready_working_set_bytes = $readyWorkingSet
            ready_private_bytes = $readyPrivateBytes
            peak_working_set_bytes = $peakWorkingSet
            post_run_private_bytes = $postRunPrivateBytes
        }
        isolated_host_shutdown = $shutdownSucceeded
    } |
        ConvertTo-Json -Depth 8 |
        Set-Content -LiteralPath (Join-Path $output 'run-manifest.json') -Encoding utf8
}
finally {
    if ($null -ne $hostProcess) {
        $hostProcess.Refresh()
        if (-not $hostProcess.HasExited) {
            Stop-Process -Id $hostProcess.Id -Force -ErrorAction SilentlyContinue
            $hostProcess.WaitForExit(2000) | Out-Null
        }
    }
}

Write-Host "Q0 当前引擎基线完成: $output" -ForegroundColor Green
