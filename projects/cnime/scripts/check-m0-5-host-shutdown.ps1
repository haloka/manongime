[CmdletBinding()]
param(
    [string]$ArtifactRoot = (Join-Path $PSScriptRoot '..\artifacts\m0-5'),
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$runId = [DateTime]::Now.ToString('yyyyMMdd-HHmmss') + '-persistent-host-shutdown'
$artifactDirectory = Join-Path ([IO.Path]::GetFullPath($ArtifactRoot)) $runId
New-Item -ItemType Directory -Path $artifactDirectory -Force | Out-Null

if (-not $SkipBuild) {
    Push-Location $projectRoot
    try {
        cargo build --release -p cnime-rank-ipc-probe --offline
        if ($LASTEXITCODE -ne 0) {
            throw 'M0.5 shutdown release build failed.'
        }
    }
    finally {
        Pop-Location
    }
}

$packageArguments = @{}
if ($SkipBuild) {
    $packageArguments.SkipBuild = $true
}
$package = & (Join-Path $PSScriptRoot 'build-m0-5-model-package.ps1') @packageArguments |
    ConvertFrom-Json
$hostPath = [string]$package.host
$rankProbe = Join-Path $projectRoot 'target\release\cnime-rank-ipc-probe.exe'
foreach ($required in @($hostPath, $rankProbe)) {
    if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
        throw "Missing M0.5 shutdown test file: $required"
    }
}

$hostArguments = @(
    '--persistent', 'true',
    '--io-timeout-ms', '500',
    '--runtime', 'onnxruntime.dll',
    '--model', 'model/ranker.int8.onnx',
    '--config', 'model/config.json',
    '--vocab', 'model/vocab.json'
)
$cycles = [System.Collections.Generic.List[object]]::new()
$ownedHost = $null

function Start-OwnedHost([int]$Cycle) {
    $stdout = Join-Path $artifactDirectory "host-$Cycle.stdout.txt"
    $stderr = Join-Path $artifactDirectory "host-$Cycle.stderr.txt"
    $script:ownedHost = Start-Process `
        -FilePath $hostPath `
        -ArgumentList $hostArguments `
        -WorkingDirectory ([string]$package.package_directory) `
        -RedirectStandardOutput $stdout `
        -RedirectStandardError $stderr `
        -WindowStyle Hidden `
        -PassThru

    $lastProbe = ''
    for ($attempt = 0; $attempt -lt 50; $attempt++) {
        Start-Sleep -Milliseconds 100
        $script:ownedHost.Refresh()
        if ($script:ownedHost.HasExited) {
            $detail = if (Test-Path -LiteralPath $stderr) {
                Get-Content -LiteralPath $stderr -Raw
            } else {
                ''
            }
            throw "Test host exited before readiness (exit=$($script:ownedHost.ExitCode)). $detail"
        }
        $probeOutput = @(& $rankProbe --count 4 --connect-timeout-ms 100 --io-timeout-ms 100 2>&1)
        $probeExit = $LASTEXITCODE
        $lastProbe = ($probeOutput | ForEach-Object { [string]$_ }) -join [Environment]::NewLine
        if ($probeExit -eq 0) {
            return $lastProbe | ConvertFrom-Json
        }
    }
    throw "Test host did not become ready. Last probe: $lastProbe"
}

try {
    foreach ($cycle in 1..2) {
        $probe = Start-OwnedHost $cycle
        $expectedPid = $ownedHost.Id
        $started = [Diagnostics.Stopwatch]::StartNew()
        $shutdownOutput = @(
            & $hostPath `
                --shutdown-existing true `
                --accept-timeout-ms 500 `
                --io-timeout-ms 500 2>&1
        )
        $shutdownExit = $LASTEXITCODE
        if ($shutdownExit -ne 0) {
            $detail = ($shutdownOutput | ForEach-Object { [string]$_ }) -join ' | '
            throw "Graceful shutdown client failed with exit $shutdownExit. $detail"
        }
        if (-not $ownedHost.WaitForExit(3000)) {
            throw "Persistent model host PID $expectedPid did not exit within 3 seconds."
        }
        $started.Stop()
        $ownedHost.Refresh()
        if ($ownedHost.ExitCode -ne 0) {
            throw "Persistent model host PID $expectedPid exited $($ownedHost.ExitCode)."
        }
        $outputText = ($shutdownOutput | ForEach-Object { [string]$_ }) -join [Environment]::NewLine
        if ($outputText -notmatch "status=shutdown_requested server_pid=$expectedPid(?:\D|$)") {
            throw 'Shutdown acknowledgement did not identify the exact owned host PID.'
        }
        $cycles.Add([ordered]@{
            cycle = $cycle
            host_pid = $expectedPid
            shutdown_client_exit = $shutdownExit
            host_exit = $ownedHost.ExitCode
            shutdown_ms = $started.Elapsed.TotalMilliseconds
            rank_preflight = $probe
        })
        $ownedHost = $null
    }

    $afterOutput = @(
        & $hostPath `
            --shutdown-existing true `
            --accept-timeout-ms 100 `
            --io-timeout-ms 100 2>&1
    )
    $afterExit = $LASTEXITCODE
    if ($afterExit -eq 0) {
        throw 'A model host still accepted shutdown after both owned hosts exited.'
    }

    $result = [ordered]@{
        schema_version = 1
        run_id = $runId
        evidence_class = 'Target'
        package_payload_id = [string]$package.payload_id
        cycles = @($cycles)
        no_server_after_exit = $true
        absent_server_probe_exit = $afterExit
        passed = $true
        completed_utc = [DateTime]::UtcNow.ToString('o')
    }
    $result | ConvertTo-Json -Depth 10 |
        Set-Content -LiteralPath (Join-Path $artifactDirectory 'result.json') -Encoding utf8
    Write-Host "M0.5 graceful host shutdown gate passed: $artifactDirectory\result.json"
}
finally {
    if ($null -ne $ownedHost) {
        $ownedHost.Refresh()
        if (-not $ownedHost.HasExited) {
            Stop-Process -Id $ownedHost.Id -Force -ErrorAction SilentlyContinue
        }
    }
}
