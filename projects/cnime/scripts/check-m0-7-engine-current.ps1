[CmdletBinding()]
param(
    [string]$InstallSetPath,
    [string]$ArtifactsRoot,
    # Match Start-CnimeM05UserModelHost's production cold-start allowance.
    # This is separate from the unchanged 45 ms per-keystroke deadline.
    [ValidateRange(1, 30000)]
    [int]$StartupWaitMilliseconds = 10000,
    [string]$ContextProbePinyin,
    [string]$ContextProbeExpectedCandidate,
    [string]$ContextProbeLeftContext,
    [ValidateSet('none', 'keyboard-neighbor', 'missing-letter', 'fuzzy-initial', 'fuzzy-final')]
    [string]$ContextProbeExpectedCorrection,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\m0-7-engine-current.ps1')

$contextProbeValues = @(
    $ContextProbePinyin,
    $ContextProbeExpectedCandidate,
    $ContextProbeLeftContext,
    $ContextProbeExpectedCorrection
)
$providedContextProbeValues = @(
    $contextProbeValues | Where-Object { -not [string]::IsNullOrWhiteSpace([string]$_) }
)
if ($providedContextProbeValues.Count -notin @(0, 4)) {
    throw 'Context probe requires pinyin, expected candidate, left context, and correction together.'
}

if (-not $SkipBuild) {
    Push-Location $projectRoot
    try {
        cargo build `
            --release `
            -p ime-host-windows `
            -p cnime-tip-worker-probe `
            -p cnime-decode-ipc-probe `
            --offline
        if ($LASTEXITCODE -ne 0) {
            throw 'M0.7 engine-current runtime tools failed to build.'
        }
    }
    finally {
        Pop-Location
    }
}

if ([string]::IsNullOrWhiteSpace($ArtifactsRoot)) {
    $ArtifactsRoot = Join-Path $projectRoot 'artifacts\m0-7'
}
$ArtifactsRoot = [IO.Path]::GetFullPath($ArtifactsRoot)
New-Item -ItemType Directory -Path $ArtifactsRoot -Force | Out-Null

if ([string]::IsNullOrWhiteSpace($InstallSetPath)) {
    $built = & (Join-Path $PSScriptRoot 'build-m0-5-install-set.ps1') -SkipBuild |
        ConvertFrom-Json
    if (-not [bool]$built.passed) {
        throw 'M0.7 engine-current check could not obtain a validated install set.'
    }
    $InstallSetPath = [string]$built.package_directory
}
$baseline = Get-CnimeM05ValidatedInstallSet $InstallSetPath

$evidenceDirectory = Join-Path $ArtifactsRoot (
    [DateTime]::Now.ToString('yyyyMMdd-HHmmss') + '-engine-current'
)
$sandbox = Join-Path $evidenceDirectory 'sandbox'
$installRoot = Join-Path $sandbox 'install'
$versionsRoot = Join-Path $installRoot 'versions'
New-Item -ItemType Directory -Path $versionsRoot -Force | Out-Null

$tests = [System.Collections.Generic.List[object]]::new()
function Add-Test(
    [string]$Name,
    [bool]$Passed,
    [object]$Detail
) {
    $script:tests.Add([ordered]@{
        name = $Name
        passed = $Passed
        detail = $Detail
    })
    if (-not $Passed) {
        throw "M0.7 engine-current check failed: $Name"
    }
}

function Write-FixtureJson(
    [string]$Path,
    [object]$Value
) {
    $Value | ConvertTo-Json -Depth 12 |
        Set-Content -LiteralPath $Path -Encoding utf8
}

function New-InstallSetVariant(
    [string]$SourcePath,
    [string]$Destination,
    [string]$Tag
) {
    $source = Get-CnimeM05ValidatedInstallSet $SourcePath
    Copy-CnimeM05InstallSet $source $Destination

    $modelCardPath = Join-Path $Destination 'model-runtime\model\model-card.md'
    Add-Content -LiteralPath $modelCardPath -Value "`nEngine-current fixture: $Tag" -Encoding utf8
    $skinPath = Join-Path $Destination 'candidate-skin.json'
    $skin = Get-Content -LiteralPath $skinPath -Raw | ConvertFrom-Json
    $skin.name = "engine-current-$Tag"
    $skin.layout.width = 468
    $skin.colors.selected_start = '#7C3AED'
    $skin.colors.selected_end = '#5B21B6'
    Write-FixtureJson $skinPath $skin

    $modelManifestPath = Join-Path $Destination 'model-runtime\model-package-manifest.json'
    $modelManifest = Get-Content -LiteralPath $modelManifestPath -Raw | ConvertFrom-Json
    $modelCard = @($modelManifest.files | Where-Object path -eq 'model/model-card.md')
    if ($modelCard.Count -ne 1) {
        throw 'Fixture model package does not contain exactly one model card.'
    }
    $modelCard[0].bytes = (Get-Item -LiteralPath $modelCardPath).Length
    $modelCard[0].sha256 = Get-CnimeM05FileSha256 $modelCardPath

    $hashes = @{}
    foreach ($file in @($modelManifest.files)) {
        $hashes[[string]$file.path] = [string]$file.sha256
    }
    $policy = "cnime-m0-5-model-payload-v1|persistent=true|pipe-instances=unlimited|connection=shared-per-tip-process|ipc=1.0-1.$([int]$modelManifest.compatibility.ipc_minor_max)|rank=1|graceful-shutdown=1|control-endpoint=1|engine-current=1"
    $modelManifest.payload_id = Get-CnimeM05TextSha256 (@(
        $policy,
        $hashes['ime-host-windows.exe'],
        $hashes['onnxruntime.dll'],
        $hashes['licenses/onnxruntime/LICENSE'],
        $hashes['licenses/onnxruntime/ThirdPartyNotices.txt'],
        $hashes['model/ranker.int8.onnx'],
        $hashes['model/config.json'],
        $hashes['model/vocab.json'],
        $hashes['model/model-card.md']
    ) -join "`n")
    Write-FixtureJson $modelManifestPath $modelManifest

    $outerManifestPath = Join-Path $Destination 'install-set-manifest.json'
    $outer = Get-Content -LiteralPath $outerManifestPath -Raw | ConvertFrom-Json
    $outer.model_payload_id = [string]$modelManifest.payload_id
    foreach ($relative in @(
        'candidate-skin.json',
        'model-runtime/model/model-card.md',
        'model-runtime/model-package-manifest.json'
    )) {
        $entry = @($outer.files | Where-Object path -eq $relative)
        if ($entry.Count -ne 1) {
            throw "Fixture outer manifest does not contain exactly one $relative."
        }
        $full = Join-Path $Destination $relative.Replace('/', '\')
        $entry[0].bytes = (Get-Item -LiteralPath $full).Length
        $entry[0].sha256 = Get-CnimeM05FileSha256 $full
    }
    $outer.payload_id = Get-CnimeM05InstallSetPayloadId `
        -ModelPayloadId ([string]$outer.model_payload_id) `
        -Files @($outer.files)
    Write-FixtureJson $outerManifestPath $outer
    return Get-CnimeM05ValidatedInstallSet $Destination
}

$resultPath = Join-Path $evidenceDirectory 'result.json'
$failure = $null
try {
    Push-Location $projectRoot
    try {
        $latestDecodeQueueOutput = @(
            & cargo test `
                -p ime-tip-windows `
                'ipc_worker::tests::newest_decode_command_replaces_queued_older_generations' `
                --offline 2>&1
        )
        $latestDecodeQueueExitCode = $LASTEXITCODE
        Add-Test 'tip_worker_keeps_only_latest_queued_decode' (
            $latestDecodeQueueExitCode -eq 0
        ) @($latestDecodeQueueOutput | ForEach-Object { [string]$_ })

        $tipMergeOutput = @(
            & cargo test `
                -p ime-tip-windows `
                'service::tests::m071c_' `
                --offline 2>&1
        )
        $tipMergeExitCode = $LASTEXITCODE
        Add-Test 'tip_owner_merges_only_matching_unlocked_decode_and_preserves_raw_bridge' (
            $tipMergeExitCode -eq 0
        ) @($tipMergeOutput | ForEach-Object { [string]$_ })
    }
    finally {
        Pop-Location
    }

    $baselineDirectory = Join-Path $versionsRoot ([string]$baseline.payload_id)
    Copy-CnimeM05InstallSet $baseline $baselineDirectory
    $installedBaseline = Get-CnimeM05ValidatedInstallSet $baselineDirectory

    $first = Set-CnimeM071EngineCurrent `
        $installRoot `
        $installedBaseline.root `
        $null
    Add-Test 'baseline_generation_validates' (
        [string]$first.generation_id -eq [string]$baseline.payload_id -and
        [string]::IsNullOrWhiteSpace([string]$first.previous_generation_id)
    ) $first.manifest
    # Exercise the immutable package under review, including its runtime schema.
    # A shared build-directory binary may belong to a different generation.
    $hostValidator = [string]$installedBaseline.model_host
    $hostValidationOutput = @(
        & $hostValidator `
            --validate-engine-current true `
            --engine-current ([string]$first.manifest_path) 2>&1
    )
    Add-Test 'host_consumes_and_hash_validates_current_manifest' (
        $LASTEXITCODE -eq 0 -and
        (@($hostValidationOutput | Where-Object {
            [string]$_ -like "status=passed generation=$($first.generation_id) *product_ranker=shadow-only*"
        }).Count -eq 1)
    ) @($hostValidationOutput | ForEach-Object { [string]$_ })

    $scope = 'm071-engine-' + [Guid]::NewGuid().ToString('N')
    $hostStdout = Join-Path $evidenceDirectory 'host.stdout.log'
    $hostStderr = Join-Path $evidenceDirectory 'host.stderr.log'
    $hostProcess = $null
    try {
        $hostArguments = @(
            '--persistent', 'true',
            '--engine-current', ([string]$first.manifest_path),
            '--test-endpoint-scope', $scope,
            '--io-timeout-ms', '500'
        )
        $structuredShadowExpected = $null -ne $installedBaseline.structured_shadow
        if ($structuredShadowExpected) {
            $hostArguments += @(
                '--structured-runtime', (Join-Path $installedBaseline.root 'model-runtime\onnxruntime.dll'),
                '--structured-model', ([string]$installedBaseline.structured_shadow.model),
                '--structured-config', ([string]$installedBaseline.structured_shadow.config),
                '--structured-vocab', ([string]$installedBaseline.structured_shadow.vocab)
            )
        }
        $previousStructuredTrace = $env:CNIME_TRACE_STRUCTURED_SHADOW
        try {
            if ($structuredShadowExpected) {
                $env:CNIME_TRACE_STRUCTURED_SHADOW = '1'
            }
            $hostProcess = Start-Process `
                -FilePath $hostValidator `
                -ArgumentList $hostArguments `
                -WorkingDirectory (Split-Path -Parent $hostValidator) `
                -WindowStyle Hidden `
                -RedirectStandardOutput $hostStdout `
                -RedirectStandardError $hostStderr `
                -PassThru
        }
        finally {
            if ($null -eq $previousStructuredTrace) {
                Remove-Item Env:CNIME_TRACE_STRUCTURED_SHADOW -ErrorAction SilentlyContinue
            }
            else {
                $env:CNIME_TRACE_STRUCTURED_SHADOW = $previousStructuredTrace
            }
        }
        $readyDeadline = [DateTime]::UtcNow.AddMilliseconds($StartupWaitMilliseconds)
        do {
            Start-Sleep -Milliseconds 25
            $hostProcess.Refresh()
            if ($hostProcess.HasExited) {
                $hostError = if (Test-Path -LiteralPath $hostStderr) {
                    Get-Content -LiteralPath $hostStderr -Raw
                } else {
                    ''
                }
                throw "Scoped engine host exited before readiness. $hostError"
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
            throw "Scoped engine host did not become ready within $StartupWaitMilliseconds ms."
        }
        $readyCapabilities = if ($readyText -match 'capabilities=(\d+)') {
            [int64]$Matches[1]
        }
        else {
            -1
        }

        $workerProbe = Join-Path $projectRoot 'target\release\cnime-tip-worker-probe.exe'
        $probeOutput = @(
            & $workerProbe `
                --count 4 `
                --expect health `
                --result-timeout-ms 1000 `
                --test-endpoint-scope $scope 2>&1
        )
        $probeExitCode = $LASTEXITCODE
        $probeResult = @(
            $probeOutput |
                Where-Object { [string]$_ -like '{"status":*' } |
                Select-Object -First 1
        )
        $probeJson = if ($probeResult.Count -eq 1) {
            [string]$probeResult[0] | ConvertFrom-Json
        } else {
            $null
        }
        Add-Test 'integration_fixture_is_shadow_only_and_host_stays_healthy' (
            $probeExitCode -eq 0 -and
            $null -ne $probeJson -and
            [string]$probeJson.expectation -eq 'health' -and
            [int]$probeJson.negotiated_protocol_minor -eq
                [int]$first.manifest.compatibility.bridge_protocol_minor -and
            $readyCapabilities -ge 0 -and
            ($readyCapabilities -band 2) -eq 0
        ) @($probeOutput | ForEach-Object { [string]$_ })

        $decodeProbe = Join-Path $projectRoot 'target\release\cnime-decode-ipc-probe.exe'
        $decodeOutput = @(
            & $decodeProbe `
                --test-endpoint-scope $scope `
                --pinyin nihao `
                --expected-candidate 你好 `
                --connect-timeout-ms 3000 `
                --io-timeout-ms 3000 `
                --result-timeout-ms 1000 2>&1
        )
        $decodeExitCode = $LASTEXITCODE
        $decodeResult = @(
            $decodeOutput |
                Where-Object { [string]$_ -like '{*' } |
                Select-Object -First 1
        )
        $decodeJson = if ($decodeResult.Count -eq 1) {
            [string]$decodeResult[0] | ConvertFrom-Json
        } else {
            $null
        }
        Add-Test 'scoped_engine_decodes_and_rejects_unavailable_generation' (
            $decodeExitCode -eq 0 -and
            $null -ne $decodeJson -and
            [string]$decodeJson.status -eq 'passed' -and
            [int]$decodeJson.protocol_minor -eq
                [int]$first.manifest.compatibility.bridge_protocol_minor -and
            [string]$decodeJson.engine_generation -eq [string]$first.generation_id -and
            [bool]$decodeJson.pinned_generation -and
            [bool]$decodeJson.generation_unavailable -and
            [int]$decodeJson.candidate_count -gt 0 -and
            [int64]$decodeJson.engine_elapsed_us -le 45000 -and
            [string]$decodeJson.expected_candidate -eq '你好'
        ) @($decodeOutput | ForEach-Object { [string]$_ })

        if ($structuredShadowExpected) {
            $shadowDeadline = [DateTime]::UtcNow.AddSeconds(5)
            do {
                Start-Sleep -Milliseconds 25
                $shadowText = if (Test-Path -LiteralPath $hostStdout) {
                    [string](Get-Content -LiteralPath $hostStdout -Raw)
                }
                else {
                    ''
                }
            } while (
                -not ($shadowText -match '(?m)^trace=structured_shadow .*inference_us=\d+$') -and
                [DateTime]::UtcNow -lt $shadowDeadline
            )
            Add-Test 'structured_model_loads_and_infers_in_shadow_only_mode' (
                $shadowText -match '(?m)^trace=structured_shadow .*inference_us=\d+$'
            ) @($shadowText -split '\r?\n' | Where-Object { $_ -like 'trace=structured_shadow *' })
        }

        $laiDecodeOutput = @(
            & $decodeProbe `
                --test-endpoint-scope $scope `
                --pinyin lai `
                --expected-candidate 来 `
                --expected-top-candidate 来 `
                --left-context 按照上面的 `
                --connect-timeout-ms 3000 `
                --io-timeout-ms 3000 `
                --result-timeout-ms 1000 2>&1
        )
        $laiDecodeExitCode = $LASTEXITCODE
        $laiDecodeResult = @(
            $laiDecodeOutput |
                Where-Object { [string]$_ -like '{*' } |
                Select-Object -First 1
        )
        $laiDecodeJson = if ($laiDecodeResult.Count -eq 1) {
            [string]$laiDecodeResult[0] | ConvertFrom-Json
        }
        else {
            $null
        }
        Add-Test 'exact_lai_keeps_lai_top_candidate' (
            $laiDecodeExitCode -eq 0 -and
            $null -ne $laiDecodeJson -and
            [string]$laiDecodeJson.status -eq 'passed' -and
            [string]$laiDecodeJson.engine_generation -eq [string]$first.generation_id -and
            [string]$laiDecodeJson.top_candidate -eq '来' -and
            [string]$laiDecodeJson.correction -eq 'None' -and
            [int64]$laiDecodeJson.engine_elapsed_us -le 45000
        ) @($laiDecodeOutput | ForEach-Object { [string]$_ })

        if ($providedContextProbeValues.Count -eq 4) {
            $contextDecodeOutput = @(
                & $decodeProbe `
                    --test-endpoint-scope $scope `
                    --pinyin $ContextProbePinyin `
                    --expected-candidate $ContextProbeExpectedCandidate `
                    --expected-top-candidate $ContextProbeExpectedCandidate `
                    --expected-correction $ContextProbeExpectedCorrection `
                    --left-context $ContextProbeLeftContext `
                    --connect-timeout-ms 3000 `
                    --io-timeout-ms 3000 `
                    --result-timeout-ms 1000 2>&1
            )
            $contextDecodeExitCode = $LASTEXITCODE
            $contextDecodeResult = @(
                $contextDecodeOutput |
                    Where-Object { [string]$_ -like '{*' } |
                    Select-Object -First 1
            )
            $contextDecodeJson = if ($contextDecodeResult.Count -eq 1) {
                [string]$contextDecodeResult[0] | ConvertFrom-Json
            } else {
                $null
            }
            Add-Test 'contextual_correction_ranker_selects_expected_top_candidate' (
                $contextDecodeExitCode -eq 0 -and
                $null -ne $contextDecodeJson -and
                [string]$contextDecodeJson.status -eq 'passed' -and
                [string]$contextDecodeJson.engine_generation -eq [string]$first.generation_id -and
                [string]$contextDecodeJson.top_candidate -eq $ContextProbeExpectedCandidate -and
                [int64]$contextDecodeJson.engine_elapsed_us -le 45000
            ) @($contextDecodeOutput | ForEach-Object { [string]$_ })
        }

        $workerDecodeOutput = @(
            & $workerProbe `
                --count 5 `
                --expect decode `
                --preflight-health true `
                --result-timeout-ms 1000 `
                --test-endpoint-scope $scope 2>&1
        )
        $workerDecodeExitCode = $LASTEXITCODE
        $workerDecodeResult = @(
            $workerDecodeOutput |
                Where-Object { [string]$_ -like '{"status":*' } |
                Select-Object -First 1
        )
        $workerDecodeJson = if ($workerDecodeResult.Count -eq 1) {
            [string]$workerDecodeResult[0] | ConvertFrom-Json
        } else {
            $null
        }
        Add-Test 'scoped_tip_worker_incremental_decode_is_pinned_and_bounded' (
            $workerDecodeExitCode -eq 0 -and
            $null -ne $workerDecodeJson -and
            [string]$workerDecodeJson.status -eq 'passed' -and
            [string]$workerDecodeJson.expectation -eq 'decode' -and
            [int]$workerDecodeJson.count -eq 5 -and
            [bool]$workerDecodeJson.preflight_health -and
            [int64]$workerDecodeJson.preflight_health_end_to_end_us -le 45000 -and
            [int64]$workerDecodeJson.preflight_health_wire_us -le 45000 -and
            [int]$workerDecodeJson.completed_requests -eq 6 -and
            [int]$workerDecodeJson.negotiated_protocol_minor -eq
                [int]$first.manifest.compatibility.bridge_protocol_minor -and
            [string]$workerDecodeJson.engine_generation -eq [string]$first.generation_id -and
            [int]$workerDecodeJson.decode_candidate_count -gt 0 -and
            [bool]$workerDecodeJson.decode_contains_expected -and
            [int64]$workerDecodeJson.end_to_end_max_us -le 45000 -and
            [int64]$workerDecodeJson.wire_max_us -le 45000
        ) @($workerDecodeOutput | ForEach-Object { [string]$_ })

        $shutdownOutput = @(
            & $hostValidator `
                --shutdown-existing true `
                --test-endpoint-scope $scope `
                --accept-timeout-ms 500 `
                --io-timeout-ms 500 2>&1
        )
        $shutdownExitCode = $LASTEXITCODE
        if (-not $hostProcess.WaitForExit(2000)) {
            throw 'Scoped engine host acknowledged shutdown but did not exit.'
        }
        Add-Test 'scoped_engine_host_shutdown_uses_control_endpoint' (
            $shutdownExitCode -eq 0 -and
            $hostProcess.ExitCode -eq 0 -and
            @($shutdownOutput | Where-Object {
                [string]$_ -like 'status=shutdown_requested * endpoint=control'
            }).Count -eq 1
        ) @($shutdownOutput | ForEach-Object { [string]$_ })
    }
    finally {
        if ($null -ne $hostProcess) {
            $hostProcess.Refresh()
            if (-not $hostProcess.HasExited) {
                $expectedHost = [IO.Path]::GetFullPath($hostValidator)
                $actualHost = try {
                    [IO.Path]::GetFullPath($hostProcess.Path)
                }
                catch {
                    $null
                }
                if ([string]::Equals(
                    $expectedHost,
                    $actualHost,
                    [StringComparison]::OrdinalIgnoreCase
                )) {
                    Stop-Process -Id $hostProcess.Id -Force
                }
            }
            $hostProcess.Dispose()
        }
    }

    $variantStaging = Join-Path $sandbox 'variant-source'
    $variant = New-InstallSetVariant $baseline.root $variantStaging 'generation-b'
    $variantDirectory = Join-Path $versionsRoot ([string]$variant.payload_id)
    Copy-CnimeM05InstallSet $variant $variantDirectory
    $installedVariant = Get-CnimeM05ValidatedInstallSet $variantDirectory

    $interruption = $null
    try {
        Set-CnimeM071EngineCurrent `
            $installRoot `
            $installedVariant.root `
            $installedBaseline.payload_id `
            -FailPoint AfterTempWrite |
            Out-Null
    }
    catch {
        $interruption = $_.Exception.Message
    }
    $afterInterruption = Get-CnimeM071ValidatedEngineCurrent $installRoot
    $temporaryResidue = @(
        Get-ChildItem -LiteralPath $installRoot -Force -File |
            Where-Object Name -like '.engine-current.json.tmp-*'
    )
    Add-Test 'pre_replace_interruption_keeps_old_generation' (
        $interruption -eq 'Injected engine-current failure after temporary manifest write.' -and
        [string]$afterInterruption.generation_id -eq [string]$installedBaseline.payload_id -and
        $temporaryResidue.Count -eq 0
    ) ([ordered]@{
        error = $interruption
        generation = $afterInterruption.generation_id
        temporary_residue = @($temporaryResidue | ForEach-Object FullName)
    })

    $switched = Set-CnimeM071EngineCurrent `
        $installRoot `
        $installedVariant.root `
        $installedBaseline.payload_id
    Add-Test 'atomic_switch_retains_previous_generation' (
        [string]$switched.generation_id -eq [string]$installedVariant.payload_id -and
        [string]$switched.previous_generation_id -eq [string]$installedBaseline.payload_id
    ) $switched.manifest

    $rolledBack = Set-CnimeM071EngineCurrent `
        $installRoot `
        $installedBaseline.root `
        $installedVariant.payload_id
    Add-Test 'explicit_rollback_restores_previous_generation' (
        [string]$rolledBack.generation_id -eq [string]$installedBaseline.payload_id -and
        [string]$rolledBack.previous_generation_id -eq [string]$installedVariant.payload_id
    ) $rolledBack.manifest

    for ($index = 0; $index -lt 25; $index++) {
        $target = if ($index % 2 -eq 0) { $installedBaseline } else { $installedVariant }
        $previous = if ($index % 2 -eq 0) {
            [string]$installedVariant.payload_id
        } else {
            [string]$installedBaseline.payload_id
        }
        Set-CnimeM071EngineCurrent $installRoot $target.root $previous | Out-Null
        Get-CnimeM071ValidatedEngineCurrent $installRoot | Out-Null
    }
    Add-Test 'repeated_atomic_switches_never_expose_partial_json' $true 25

    $current = Get-CnimeM071ValidatedEngineCurrent $installRoot
    $currentLexicon = [string]$current.manifest.files.'system.lexicon'.path
    $currentLexiconPath = Resolve-CnimeM05ManifestPath $installRoot $currentLexicon
    $originalBytes = [IO.File]::ReadAllBytes($currentLexiconPath)
    try {
        Add-Content -LiteralPath $currentLexiconPath -Value 'tamper' -Encoding ascii
        $tamperRejected = $false
        try {
            Get-CnimeM071ValidatedEngineCurrent $installRoot | Out-Null
        }
        catch {
            $tamperRejected = $true
        }
        Add-Test 'referenced_file_hash_tamper_is_rejected' $tamperRejected $currentLexiconPath
    }
    finally {
        [IO.File]::WriteAllBytes($currentLexiconPath, $originalBytes)
    }
    Get-CnimeM071ValidatedEngineCurrent $installRoot | Out-Null

    if ($null -ne $installedBaseline.quantity_syntax) {
        $syntaxIdentity = $current.manifest.files.'model-runtime/quantity-syntax.json'
        $syntaxPath = Resolve-CnimeM05ManifestPath $installRoot ([string]$syntaxIdentity.path)
        $syntaxOriginal = [IO.File]::ReadAllBytes($syntaxPath)
        try {
            $modified = [byte[]]$syntaxOriginal.Clone()
            $modified[0] = $modified[0] -bxor 1
            [IO.File]::WriteAllBytes($syntaxPath, $modified)
            $syntaxRejected = $false
            try { Get-CnimeM071ValidatedEngineCurrent $installRoot | Out-Null }
            catch { $syntaxRejected = $true }
            $syntaxHostOutput = @(& $hostValidator --validate-engine-current true --engine-current $current.manifest_path 2>&1)
            $syntaxHostExit = $LASTEXITCODE
            Add-Test 'quantity_syntax_tamper_rejected_by_manifest_and_host' (
                $syntaxRejected -and $syntaxHostExit -ne 0 -and
                ($syntaxHostOutput -join ' ') -match 'hash mismatch'
            ) @($syntaxHostOutput | ForEach-Object { [string]$_ })
        }
        finally { [IO.File]::WriteAllBytes($syntaxPath, $syntaxOriginal) }
        Get-CnimeM071ValidatedEngineCurrent $installRoot | Out-Null
    }
}
catch {
    $failure = $_
}

$result = [ordered]@{
    schema_version = 1
    milestone = 'M0.7.1b/M0.7.1c-3'
    status = if ($null -eq $failure) { 'passed' } else { 'failed' }
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
    evidence_directory = $evidenceDirectory
    baseline_generation = [string]$baseline.payload_id
    startup_wait_milliseconds = $StartupWaitMilliseconds
    tests = @($tests)
    error = if ($null -eq $failure) { $null } else { [string]$failure.Exception.Message }
}
$result | ConvertTo-Json -Depth 12 |
    Set-Content -LiteralPath $resultPath -Encoding utf8
$result | ConvertTo-Json -Depth 12
if ($null -ne $failure) {
    throw $failure
}
