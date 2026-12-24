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
    param(
        [string]$ScopeName = $scope,
        [string]$StorePath = $userDataStore
    )
    if (Test-Path -LiteralPath $stdout) { Remove-Item -LiteralPath $stdout -Force }
    if (Test-Path -LiteralPath $stderr) { Remove-Item -LiteralPath $stderr -Force }
    $arguments = @(
        '--persistent', 'true',
        '--test-endpoint-scope', $ScopeName,
        '--io-timeout-ms', '500',
        '--engine-current', $EngineCurrentPath,
        '--user-data-store', $StorePath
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

function Stop-CnimePersonalizationHost(
    [Diagnostics.Process]$Process,
    [string]$ScopeName = $scope
) {
    $output = @(
        & $hostBinary `
            --shutdown-existing true `
            --test-endpoint-scope $ScopeName `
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

    # Campaign 3 (M3a + M3b) cross-long-sentence restart persistence, strong counter-context
    # protection, and DPAPI zero-plaintext storage check on an isolated subword store.
    $subwordScope = $scope + '-subword'
    $subwordStore = Join-Path $temporaryRoot 'subword-user-data.dpapi'
    $subwordPreIn = Join-Path $temporaryRoot 'subword-pre.jsonl'
    $subwordPreOut = Join-Path $temporaryRoot 'subword-pre-out.jsonl'
    $subwordTrainIn = Join-Path $temporaryRoot 'subword-train.jsonl'
    $subwordTrainOut = Join-Path $temporaryRoot 'subword-train-out.jsonl'
    $subwordProbeIn = Join-Path $temporaryRoot 'subword-probe.jsonl'
    $subwordProbeOut = Join-Path $temporaryRoot 'subword-probe-out.jsonl'

    $preRows = @(
        @{ case_id = 'pre-pz'; raw_pinyin = 'benjipeizhi'; context = '' },
        @{ case_id = 'pre-raw'; raw_pinyin = 'benji'; context = '' }
    ) | ForEach-Object { $_ | ConvertTo-Json -Compress }
    [IO.File]::WriteAllLines($subwordPreIn, $preRows, [Text.UTF8Encoding]::new($false))
    $hostProcess = Start-CnimePersonalizationHost -ScopeName $subwordScope -StorePath $subwordStore
    & $probeBinary `
        --test-endpoint-scope $subwordScope `
        --allow-late (($LatencyPolicy -eq 'ReportOnly').ToString().ToLowerInvariant()) `
        --batch-cases $subwordPreIn `
        --batch-out $subwordPreOut | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "Subword baseline probe failed with exit code $LASTEXITCODE."
    }
    Stop-CnimePersonalizationHost $hostProcess $subwordScope
    $hostProcess = $null

    $preResults = @{}
    foreach ($line in (Get-Content -LiteralPath $subwordPreOut -Encoding utf8)) {
        if ([string]::IsNullOrWhiteSpace($line)) { continue }
        $row = $line | ConvertFrom-Json
        $preResults[[string]$row.case_id] = @($row.primary | ForEach-Object { [string]$_.text })
    }
    $prePzCands = $preResults['pre-pz']
    $preRawCands = $preResults['pre-raw']
    # Pick a non-top1 same-frame 2-char rival to verify rank strictly improves after restart.
    $trainSubword = if (($prePzCands | Select-Object -First 1) -eq '本机配置') { '本季' } else { '本机' }
    $targetSentence = $trainSubword + '配置'
    $preTargetIdx = [Array]::IndexOf($prePzCands, $targetSentence)
    $preRawSubIdx = [Array]::IndexOf($preRawCands, $trainSubword)

    $trainRows = @(
        @{ case_id = 'm3a-1'; raw_pinyin = 'benji'; context = '关于'; select = $trainSubword; select_missing_ok = $true },
        @{ case_id = 'm3a-2'; raw_pinyin = 'benji'; context = '讨论'; select = $trainSubword; select_missing_ok = $true },
        @{ case_id = 'm3a-3'; raw_pinyin = 'benji'; context = '评价'; select = $trainSubword; select_missing_ok = $true },
        @{ case_id = 'm3a-4'; raw_pinyin = 'benji'; context = '分析'; select = $trainSubword; select_missing_ok = $true },
        @{ case_id = 'm3a-5'; raw_pinyin = 'benji'; context = '总结'; select = $trainSubword; select_missing_ok = $true }
    ) | ForEach-Object { $_ | ConvertTo-Json -Compress }
    [IO.File]::WriteAllLines($subwordTrainIn, $trainRows, [Text.UTF8Encoding]::new($false))

    $probeRows = @(
        @{ case_id = 'sub-pz'; raw_pinyin = 'benjipeizhi'; context = '' },
        @{ case_id = 'cc-gov'; raw_pinyin = 'benjirenminzhengfu'; context = '上报' },
        @{ case_id = 'cc-chem'; raw_pinyin = 'benjiguannengtuan'; context = '含有' }
    ) | ForEach-Object { $_ | ConvertTo-Json -Compress }
    [IO.File]::WriteAllLines($subwordProbeIn, $probeRows, [Text.UTF8Encoding]::new($false))

    $hostProcess = Start-CnimePersonalizationHost -ScopeName $subwordScope -StorePath $subwordStore
    & $probeBinary `
        --test-endpoint-scope $subwordScope `
        --allow-late (($LatencyPolicy -eq 'ReportOnly').ToString().ToLowerInvariant()) `
        --batch-cases $subwordTrainIn `
        --batch-out $subwordTrainOut | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "Subword M3a training probe failed with exit code $LASTEXITCODE."
    }
    Stop-CnimePersonalizationHost $hostProcess $subwordScope
    $hostProcess = $null

    $hostProcess = Start-CnimePersonalizationHost -ScopeName $subwordScope -StorePath $subwordStore
    & $probeBinary `
        --test-endpoint-scope $subwordScope `
        --allow-late (($LatencyPolicy -eq 'ReportOnly').ToString().ToLowerInvariant()) `
        --batch-cases $subwordProbeIn `
        --batch-out $subwordProbeOut | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "Subword restart probe failed with exit code $LASTEXITCODE."
    }
    Stop-CnimePersonalizationHost $hostProcess $subwordScope
    $hostProcess = $null

    $subResults = @{}
    foreach ($line in (Get-Content -LiteralPath $subwordProbeOut -Encoding utf8)) {
        if ([string]::IsNullOrWhiteSpace($line)) { continue }
        $row = $line | ConvertFrom-Json
        $subResults[[string]$row.case_id] = @($row.primary | ForEach-Object { [string]$_.text })
    }
    $pzCands = $subResults['sub-pz']
    $postTargetIdx = [Array]::IndexOf($pzCands, $targetSentence)
    if ($postTargetIdx -lt 0 -or ($preTargetIdx -ge 0 -and $postTargetIdx -ge $preTargetIdx)) {
        throw "Restarted host did not improve $targetSentence rank on benjipeizhi (preIdx=$preTargetIdx, postIdx=$postTargetIdx, got: $($pzCands -join ', '))."
    }
    if (($subResults['cc-gov'] | Select-Object -First 1) -ne '本级人民政府') {
        throw "Strong counter-context guard failed for 上报+benjirenminzhengfu (got: $($subResults['cc-gov'] -join ', '))."
    }
    if (($subResults['cc-chem'] | Select-Object -First 1) -ne '苯基官能团') {
        throw "Strong counter-context guard failed for 含有+benjiguannengtuan (got: $($subResults['cc-chem'] -join ', '))."
    }

    # M3b long-sentence-only cross-sentence persistence & namespace isolation check:
    # override 6 distinct multi-word sentences toward `$trainSubword` (NEVER typing standalone
    # `benji`, each in an isolated restart so session soft-carry cannot short-circuit `shown_rank > 1`),
    # then after restart assert:
    #   (1) unseen `benjipeizhi` strictly improves `$targetSentence` rank via `CNIME|subword-choice|v1|`,
    #   (2) standalone `benji` does NOT promote `$trainSubword` (namespace isolation from `CNIME|choice|v1|`),
    #   (3) strong counter-context guards (`史记高祖+benji -> 本纪`, `上报+benjirenminzhengfu -> 本级人民政府`) hold.
    $m3bScope = $scope + '-m3b'
    $m3bStore = Join-Path $temporaryRoot 'm3b-user-data.dpapi'
    $m3bProbeIn = Join-Path $temporaryRoot 'm3b-probe.jsonl'
    $m3bProbeOut = Join-Path $temporaryRoot 'm3b-probe-out.jsonl'
    $m3bSubword = $trainSubword
    $m3bTargetSentence = $m3bSubword + '配置'
    $m3bPreTargetIdx = [Array]::IndexOf($prePzCands, $m3bTargetSentence)
    $m3bPreRawSubIdx = [Array]::IndexOf($preRawCands, $m3bSubword)
    $m3bTrainSpecs = if ($m3bSubword -eq '本机') {
        @(
            @{ case_id = 'm3b-1'; raw_pinyin = 'benjiminglinghangbanben'; context = ''; select = '本机命令行版本'; select_missing_ok = $true },
            @{ case_id = 'm3b-2'; raw_pinyin = 'benjibanben'; context = ''; select = '本机版本'; select_missing_ok = $true },
            @{ case_id = 'm3b-3'; raw_pinyin = 'benjicaozuo'; context = ''; select = '本机操作'; select_missing_ok = $true },
            @{ case_id = 'm3b-4'; raw_pinyin = 'benjijiankong'; context = ''; select = '本机监控'; select_missing_ok = $true },
            @{ case_id = 'm3b-5'; raw_pinyin = 'benjizhuangtai'; context = ''; select = '本机状态'; select_missing_ok = $true }
        )
    } else {
        @(
            @{ case_id = 'm3b-1'; raw_pinyin = 'benjiminglinghang'; context = ''; select = ($m3bSubword + '命令行'); select_missing_ok = $true },
            @{ case_id = 'm3b-2'; raw_pinyin = 'benjiminglinghangbanben'; context = ''; select = ($m3bSubword + '命令行版本'); select_missing_ok = $true },
            @{ case_id = 'm3b-3'; raw_pinyin = 'benjixitong'; context = ''; select = ($m3bSubword + '系统'); select_missing_ok = $true },
            @{ case_id = 'm3b-4'; raw_pinyin = 'benjiwangluo'; context = ''; select = ($m3bSubword + '网络'); select_missing_ok = $true },
            @{ case_id = 'm3b-5'; raw_pinyin = 'benjichengxu'; context = ''; select = ($m3bSubword + '程序'); select_missing_ok = $true },
            @{ case_id = 'm3b-6'; raw_pinyin = 'benjibanben'; context = ''; select = ($m3bSubword + '版本'); select_missing_ok = $true }
        )
    }
    $m3bUpdatedCount = 0
    foreach ($spec in $m3bTrainSpecs) {
        $stepIn = Join-Path $temporaryRoot ($spec.case_id + '-in.jsonl')
        $stepOut = Join-Path $temporaryRoot ($spec.case_id + '-out.jsonl')
        [IO.File]::WriteAllLines($stepIn, @(($spec | ConvertTo-Json -Compress)), [Text.UTF8Encoding]::new($false))
        $hostProcess = Start-CnimePersonalizationHost -ScopeName $m3bScope -StorePath $m3bStore
        & $probeBinary `
            --test-endpoint-scope $m3bScope `
            --allow-late (($LatencyPolicy -eq 'ReportOnly').ToString().ToLowerInvariant()) `
            --batch-cases $stepIn `
            --batch-out $stepOut | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "Subword M3b training step $($spec.case_id) failed with exit code $LASTEXITCODE."
        }
        Stop-CnimePersonalizationHost $hostProcess $m3bScope
        $hostProcess = $null
        $stepRow = (Get-Content -LiteralPath $stepOut -Encoding utf8 | Where-Object { -not [string]::IsNullOrWhiteSpace($_) } | Select-Object -First 1) | ConvertFrom-Json
        if ([string]$stepRow.feedback -eq 'Updated') {
            $m3bUpdatedCount += 1
        }
    }
    if ($m3bUpdatedCount -lt 3) {
        throw "Expected >= 3 real M3b multi-word overrides to record Updated feedback, got $m3bUpdatedCount."
    }

    $m3bProbeRows = @(
        @{ case_id = 'm3b-pz'; raw_pinyin = 'benjipeizhi'; context = '' },
        @{ case_id = 'm3b-raw'; raw_pinyin = 'benji'; context = '' },
        @{ case_id = 'cc-shiji'; raw_pinyin = 'benji'; context = '史记高祖' },
        @{ case_id = 'cc-gov'; raw_pinyin = 'benjirenminzhengfu'; context = '上报' }
    ) | ForEach-Object { $_ | ConvertTo-Json -Compress }
    [IO.File]::WriteAllLines($m3bProbeIn, $m3bProbeRows, [Text.UTF8Encoding]::new($false))

    $hostProcess = Start-CnimePersonalizationHost -ScopeName $m3bScope -StorePath $m3bStore
    & $probeBinary `
        --test-endpoint-scope $m3bScope `
        --allow-late (($LatencyPolicy -eq 'ReportOnly').ToString().ToLowerInvariant()) `
        --batch-cases $m3bProbeIn `
        --batch-out $m3bProbeOut | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "Subword M3b restart probe failed with exit code $LASTEXITCODE."
    }
    Stop-CnimePersonalizationHost $hostProcess $m3bScope
    $hostProcess = $null

    $m3bResults = @{}
    foreach ($line in (Get-Content -LiteralPath $m3bProbeOut -Encoding utf8)) {
        if ([string]::IsNullOrWhiteSpace($line)) { continue }
        $row = $line | ConvertFrom-Json
        $m3bResults[[string]$row.case_id] = @($row.primary | ForEach-Object { [string]$_.text })
    }
    $m3bPzCands = $m3bResults['m3b-pz']
    $m3bPostTargetIdx = [Array]::IndexOf($m3bPzCands, $m3bTargetSentence)
    if ($m3bPostTargetIdx -lt 0 -or ($m3bPreTargetIdx -ge 0 -and $m3bPostTargetIdx -ge $m3bPreTargetIdx)) {
        throw "M3b-only restarted host did not improve unseen benjipeizhi rank for $m3bTargetSentence (preIdx=$m3bPreTargetIdx, postIdx=$m3bPostTargetIdx, got: $($m3bPzCands -join ', '))."
    }
    $m3bRawCands = $m3bResults['m3b-raw']
    $m3bRawSubIdx = [Array]::IndexOf($m3bRawCands, $m3bSubword)
    if ($m3bPreRawSubIdx -ge 0 -and $m3bRawSubIdx -ge 0 -and $m3bRawSubIdx -lt $m3bPreRawSubIdx) {
        throw "M3b polluted standalone benji ordering for $m3bSubword (preRawIdx=$m3bPreRawSubIdx, postRawIdx=$m3bRawSubIdx, got: $($m3bRawCands -join ', '))."
    }
    if (($m3bResults['cc-shiji'] | Select-Object -First 1) -ne '本纪') {
        throw "M3b namespace isolation failed for 史记高祖+benji (got: $($m3bResults['cc-shiji'] -join ', '))."
    }
    if (($m3bResults['cc-gov'] | Select-Object -First 1) -ne '本级人民政府') {
        throw "M3b counter-context guard failed for 上报+benjirenminzhengfu (got: $($m3bResults['cc-gov'] -join ', '))."
    }

    $subStoreBytes = [IO.File]::ReadAllBytes($subwordStore)
    $subStoreText = [Text.Encoding]::UTF8.GetString($subStoreBytes)
    $m3bStoreBytes = [IO.File]::ReadAllBytes($m3bStore)
    $m3bStoreText = [Text.Encoding]::UTF8.GetString($m3bStoreBytes)
    $subPlaintextExposed = $false
    foreach ($needle in @('benji', 'benjipeizhi', '本机', '本季', '本机配置', '本季配置')) {
        if ($subStoreText.Contains($needle) -or $m3bStoreText.Contains($needle)) {
            $subPlaintextExposed = $true
        }
    }
    if ($subPlaintextExposed) {
        throw 'Encrypted subword user store exposed plaintext learning data.'
    }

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
        subword_personalization = [ordered]@{
            passed = $true
            restart_benjipeizhi_top3 = @($pzCands | Select-Object -First 3)
            m3b_updated_overrides = $m3bUpdatedCount
            m3b_restart_unseen_benjipeizhi_top3 = @($m3bPzCands | Select-Object -First 3)
            m3b_standalone_benji_top3 = @($m3bRawCands | Select-Object -First 3)
            counter_context_gov_top1 = [string]($subResults['cc-gov'] | Select-Object -First 1)
            counter_context_chem_top1 = [string]($subResults['cc-chem'] | Select-Object -First 1)
            m3b_isolation_shiji_top1 = [string]($m3bResults['cc-shiji'] | Select-Object -First 1)
            encrypted_subword_store_bytes = $subStoreBytes.Length
            encrypted_m3b_store_bytes = $m3bStoreBytes.Length
            plaintext_in_subword_store = $false
        }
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
