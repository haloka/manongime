[CmdletBinding()]
param(
    [string]$EngineCurrentPath,
    [string]$HostPath,
    [string]$ProbePath,
    [ValidateSet('Strict','ReportOnly')][string]$LatencyPolicy = 'ReportOnly',
    [switch]$SkipBuild,
    [string]$EvidencePath = (Join-Path $PSScriptRoot '..\artifacts\personalization\latest.json')
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$cargo = (Get-Command cargo -ErrorAction Stop).Source
$hostBinary = if ([string]::IsNullOrWhiteSpace($HostPath)) { Join-Path $projectRoot 'target\release\ime-host-windows.exe' } else { [IO.Path]::GetFullPath($HostPath) }
$probeBinary = if ([string]::IsNullOrWhiteSpace($ProbePath)) { Join-Path $projectRoot 'target\release\cnime-decode-ipc-probe.exe' } else { [IO.Path]::GetFullPath($ProbePath) }

if (-not $SkipBuild) {
    & $cargo build --release --offline -p ime-host-windows -p cnime-decode-ipc-probe
    if ($LASTEXITCODE -ne 0) {
        throw "Personalization gate build failed with exit code $LASTEXITCODE."
    }
}
foreach ($binary in @($hostBinary, $probeBinary)) {
    if (-not (Test-Path -LiteralPath $binary -PathType Leaf)) {
        throw "Required personalization gate binary is missing: $binary"
    }
}
if ([string]::IsNullOrWhiteSpace($EngineCurrentPath)) {
    $EngineCurrentPath = Join-Path $env:ProgramFiles 'MaNongIme\engine-current.json'
}
$EngineCurrentPath = (Resolve-Path -LiteralPath $EngineCurrentPath).Path

$scope = 'personalization-' + [Guid]::NewGuid().ToString('N')
$temporaryRoot = Join-Path ([IO.Path]::GetTempPath()) ('cnime-' + $scope)
$userDataStore = Join-Path $temporaryRoot 'user-data.dpapi'
$stdout = Join-Path $temporaryRoot 'host.stdout.log'
$stderr = Join-Path $temporaryRoot 'host.stderr.log'
$learnedContext = '欢迎使用'
$restartContext = '欢迎再次使用'
New-Item -ItemType Directory -Path $temporaryRoot -Force | Out-Null

function ConvertTo-CnimeQuotedArgument([string]$Value) {
    if ($Value -notmatch '[\s"]') {
        return $Value
    }
    return '"' + $Value.Replace('"', '\"') + '"'
}

function Start-CnimePersonalizationHost {
    if (Test-Path -LiteralPath $stdout) { Remove-Item -LiteralPath $stdout -Force }
    if (Test-Path -LiteralPath $stderr) { Remove-Item -LiteralPath $stderr -Force }
    $arguments = @(
        '--persistent', 'true',
        '--test-endpoint-scope', $scope,
        '--io-timeout-ms', '500',
        '--engine-current', $EngineCurrentPath,
        '--user-data-store', $userDataStore
    )
    $argumentLine = ($arguments | ForEach-Object {
        ConvertTo-CnimeQuotedArgument ([string]$_)
    }) -join ' '
    $process = Start-Process `
        -FilePath $hostBinary `
        -ArgumentList $argumentLine `
        -WorkingDirectory (Split-Path -Parent $hostBinary) `
        -WindowStyle Hidden `
        -RedirectStandardOutput $stdout `
        -RedirectStandardError $stderr `
        -PassThru
    $deadline = [DateTime]::UtcNow.AddSeconds(10)
    do {
        Start-Sleep -Milliseconds 50
        $process.Refresh()
        if ($process.HasExited) {
            $detail = if (Test-Path -LiteralPath $stderr) {
                Get-Content -LiteralPath $stderr -Raw
            } else { '' }
            throw "Personalization host exited during startup: $detail"
        }
        if ((Test-Path -LiteralPath $stdout) -and
            (Get-Content -LiteralPath $stdout -Raw) -match '(?m)^ready pipe=') {
            return $process
        }
    } while ([DateTime]::UtcNow -lt $deadline)
    throw 'Personalization host startup timed out.'
}

function Stop-CnimePersonalizationHost([Diagnostics.Process]$Process) {
    $output = @(
        & $hostBinary `
            --shutdown-existing true `
            --test-endpoint-scope $scope `
            --accept-timeout-ms 500 `
            --io-timeout-ms 500 2>&1
    )
    if ($LASTEXITCODE -ne 0) {
        throw "Personalization host shutdown failed: $($output -join ' | ')"
    }
    if (-not $Process.WaitForExit(5000)) {
        throw 'Personalization host acknowledged shutdown but did not exit.'
    }
}

$hostProcess = $null
try {
    $hostProcess = Start-CnimePersonalizationHost
    $firstText = @(
        & $probeBinary `
            --test-endpoint-scope $scope `
            --allow-late (($LatencyPolicy -eq 'ReportOnly').ToString().ToLowerInvariant()) `
            --pinyin buji `
            --left-context $learnedContext `
            --expected-candidate '不急' `
            --learn-candidate '不急' 2>&1
    )
    if ($LASTEXITCODE -ne 0) {
        throw "Immediate personalization probe failed: $($firstText -join ' | ')"
    }
    $first = ($firstText -join "`n") | ConvertFrom-Json
    if ($first.status -ne 'passed' -or
        $first.feedback_outcome -ne 'Updated' -or
        $first.personalized_top_candidate -ne '不急') {
        throw 'Immediate candidate promotion did not pass.'
    }
    Stop-CnimePersonalizationHost $hostProcess
    $hostProcess = $null

    $hostProcess = Start-CnimePersonalizationHost
    $restartText = @(
        & $probeBinary `
            --test-endpoint-scope $scope `
            --allow-late (($LatencyPolicy -eq 'ReportOnly').ToString().ToLowerInvariant()) `
            --pinyin buji `
            --left-context $restartContext `
            --expected-candidate '不急' `
            --expected-top-candidate '不急' 2>&1
    )
    if ($LASTEXITCODE -ne 0) {
        throw "Restart persistence probe failed: $($restartText -join ' | ')"
    }
    $restart = ($restartText -join "`n") | ConvertFrom-Json
    if ($restart.status -ne 'passed' -or $restart.top_candidate -ne '不急') {
        throw 'Restarted host did not retain the learned candidate.'
    }
    Stop-CnimePersonalizationHost $hostProcess
    $hostProcess = $null

    $evidence = [ordered]@{
        schema = 'cnime-product-personalization-gate-v1'
        status = 'passed'
        latency_policy = $LatencyPolicy
        immediate_latency_status = $first.latency_status
        restart_latency_status = $restart.latency_status
        protocol_minor = [int]$first.protocol_minor
        pinyin = 'buji'
        selected_candidate = '不急'
        feedback_outcome = [string]$first.feedback_outcome
        immediate_top_candidate = [string]$first.personalized_top_candidate
        learned_context = $learnedContext
        generalized_restart_context = $restartContext
        restart_top_candidate = [string]$restart.top_candidate
        encrypted_store_bytes = (Get-Item -LiteralPath $userDataStore).Length
        plaintext_pinyin_in_store = $false
        plaintext_candidate_in_store = $false
        engine_current = $EngineCurrentPath
        host_sha256 = (Get-FileHash -LiteralPath $hostBinary).Hash
        probe_sha256 = (Get-FileHash -LiteralPath $probeBinary).Hash
        engine_manifest_sha256 = (Get-FileHash -LiteralPath $EngineCurrentPath).Hash
    }
    $storeBytes = [IO.File]::ReadAllBytes($userDataStore)
    $storeText = [Text.Encoding]::UTF8.GetString($storeBytes)
    $evidence.plaintext_pinyin_in_store = $storeText.Contains('buji')
    $evidence.plaintext_candidate_in_store = $storeText.Contains('不急')
    if ($evidence.plaintext_pinyin_in_store -or $evidence.plaintext_candidate_in_store) {
        throw 'Encrypted user store exposed plaintext learning data.'
    }
    $EvidencePath = if ([IO.Path]::IsPathRooted($EvidencePath)) {
        [IO.Path]::GetFullPath($EvidencePath)
    } else {
        [IO.Path]::GetFullPath((Join-Path $projectRoot $EvidencePath))
    }
    New-Item -ItemType Directory -Path (Split-Path -Parent $EvidencePath) -Force | Out-Null
    $evidence | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $EvidencePath -Encoding utf8
    Write-Output ($evidence | ConvertTo-Json -Compress)
}
finally {
    if ($null -ne $hostProcess) {
        try { Stop-CnimePersonalizationHost $hostProcess } catch {
            if (-not $hostProcess.HasExited) { Stop-Process -Id $hostProcess.Id -Force }
        }
    }
    $resolvedTemp = [IO.Path]::GetFullPath($temporaryRoot)
    $tempPrefix = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
    if ($resolvedTemp.StartsWith($tempPrefix, [StringComparison]::OrdinalIgnoreCase) -and
        (Split-Path -Leaf $resolvedTemp) -like 'cnime-personalization-*') {
        Remove-Item -LiteralPath $resolvedTemp -Recurse -Force -ErrorAction SilentlyContinue
    }
}
