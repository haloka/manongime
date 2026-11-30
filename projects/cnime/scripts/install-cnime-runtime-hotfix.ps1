[CmdletBinding()]
param(
    [string]$InstallRoot = (Join-Path $env:ProgramFiles 'MaNongIme'),
    [string]$ExpectedPinyin = 'taijiuyuan',
    [string]$ExpectedCandidate = '太久远',
    [string]$ContextProbeLeftContext = '这个说法已经',
    [ValidateSet('none', 'keyboard-neighbor', 'missing-letter', 'fuzzy-initial', 'fuzzy-final')]
    [string]$ExpectedCorrection = 'none',
    [string[]]$CandidateGateExcludeCase = @(),
    [string]$AcceptedKnownFailureReport,
    [string]$KnownMeasurementExceptionPath,
    [ValidateSet('Strict','ReportOnly')][string]$LatencyPolicy = 'ReportOnly',
    [string]$SyntaxFramePath,
    [switch]$PrepareOnly,
    [switch]$SkipSourceGates,
    [switch]$KeepPackages,
    [switch]$KeepEngineSandbox,
    [switch]$SkipStartNow,
    [switch]$NoElevationPrompt
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$InstallRoot = [IO.Path]::GetFullPath($InstallRoot).TrimEnd('\')
$artifactsRoot = Join-Path $projectRoot 'artifacts\m0-5\runtime-hotfix-runs'
$runId = [DateTime]::Now.ToString('yyyyMMdd-HHmmss') + '-' +
    [Guid]::NewGuid().ToString('N').Substring(0, 8)
$runRoot = Join-Path $artifactsRoot $runId
$packageRoot = Join-Path $runRoot 'packages'
$engineEvidenceArchive = Join-Path $runRoot 'engine-current'
$engineScratchBase = Join-Path ([IO.Path]::GetPathRoot($projectRoot)) 'cnime-hotfix-gates'
$engineArtifacts = Join-Path $engineScratchBase $runId
$resultPath = Join-Path $runRoot 'result.json'
$latestResultPath = Join-Path $artifactsRoot 'last-result.json'

function Assert-CnimeHotfixChildPath(
    [string]$Parent,
    [string]$Child
) {
    $parentFull = [IO.Path]::GetFullPath($Parent).TrimEnd('\')
    $childFull = [IO.Path]::GetFullPath($Child).TrimEnd('\')
    $prefix = $parentFull + '\'
    if (-not $childFull.StartsWith(
        $prefix,
        [StringComparison]::OrdinalIgnoreCase
    )) {
        throw "Runtime-hotfix cleanup target is outside its run root: $childFull"
    }
    return $childFull
}

function Write-CnimeHotfixResult([object]$Value) {
    foreach ($path in @($resultPath, $latestResultPath)) {
        $parent = Split-Path -Parent $path
        New-Item -ItemType Directory -Path $parent -Force | Out-Null
        $temporary = Join-Path $parent (
            '.runtime-hotfix-result-' + [Guid]::NewGuid().ToString('N')
        )
        try {
            $Value | ConvertTo-Json -Depth 12 |
                Set-Content -LiteralPath $temporary -Encoding utf8
            Move-Item -LiteralPath $temporary -Destination $path -Force
            $temporary = $null
        }
        finally {
            if ($null -ne $temporary -and
                (Test-Path -LiteralPath $temporary -PathType Leaf)) {
                Remove-Item -LiteralPath $temporary -Force
            }
        }
    }
}

function Invoke-CnimeCargo([string[]]$Arguments) {
    & cargo @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "cargo failed: cargo $($Arguments -join ' ')"
    }
}

function Read-CnimeHotfixInstallState() {
    $statePath = Join-Path $InstallRoot 'install-state.json'
    if (-not (Test-Path -LiteralPath $statePath -PathType Leaf)) {
        throw "CNIME install state does not exist: $statePath"
    }
    return Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
}

if ([string]::IsNullOrWhiteSpace($ExpectedPinyin) -or
    [string]::IsNullOrWhiteSpace($ExpectedCandidate) -or
    [string]::IsNullOrWhiteSpace($ContextProbeLeftContext)) {
    throw 'Expected pinyin, candidate, and context probe text must be non-empty.'
}

New-Item -ItemType Directory -Path $runRoot -Force | Out-Null
$startedAt = [DateTime]::UtcNow
$stateBefore = $null
$built = $null
$engineGate = $null
$sourceGate = $null
$installedGate = $null
$loadedTipHosts = $null
$cleanup = [ordered]@{
    packages_removed = $false
    engine_sandbox_removed = $false
    failed_run_count = 0
    failed_run_bytes_removed = 0
}

try {
    $stateBefore = Read-CnimeHotfixInstallState
    $baseInstallSetPath = Split-Path -Parent ([string]$stateBefore.current_dll)
    if (-not (Test-Path -LiteralPath $baseInstallSetPath -PathType Container)) {
        throw "Installed base generation does not exist: $baseInstallSetPath"
    }

    Push-Location $projectRoot
    try {
        if (-not $SkipSourceGates) {
            Write-Host '[1/7] Checking source formatting and host tests...'
            Invoke-CnimeCargo @('fmt', '--all', '--', '--check')
            Invoke-CnimeCargo @('test', '--offline', '-p', 'ime-host-windows')
        }

        Write-Host '[2/7] Building release deployment and probe tools...'
        Invoke-CnimeCargo @(
            'build', '--release', '--offline',
            '-p', 'ime-host-windows',
            '-p', 'ime-tip-windows',
            '-p', 'cnime-tipctl',
            '-p', 'cnime-lexicon',
            '-p', 'cnime-decode-ipc-probe',
            '-p', 'cnime-tip-worker-probe'
        )

        if (-not $SkipSourceGates) {
            Write-Host '[3/7] Running the release-host candidate regression...'
            $sourceGateArguments = @{
                EngineCurrent = Join-Path $InstallRoot 'engine-current.json'
                HostPath = Join-Path $projectRoot 'target\release\ime-host-windows.exe'
                StartupWaitMilliseconds = 10000
            }
            if (@($CandidateGateExcludeCase).Count -gt 0) {
                $sourceGateArguments.ExcludeCaseFilter = $CandidateGateExcludeCase
            }
            if (-not [string]::IsNullOrWhiteSpace($SyntaxFramePath)) {
                $sourceGateArguments.SyntaxFramePath = $SyntaxFramePath
            }
            $sourceGate = & (Join-Path $PSScriptRoot 'check-product-candidate-tiers.ps1') `
                @sourceGateArguments |
                ConvertFrom-Json
            if ([string]$sourceGate.status -ne 'passed') {
                throw 'Release-host candidate regression did not pass.'
            }
        }

        Write-Host '[4/7] Building an immutable runtime install set...'
        $installedAbbreviationLexicon = Join-Path $baseInstallSetPath 'abbreviation.lexicon'
        $built = & (Join-Path $PSScriptRoot 'build-cnime-runtime-hotfix-install-set.ps1') `
            -BaseInstallSetPath $baseInstallSetPath `
            -OutputRoot $packageRoot `
            -AbbreviationLexiconPath $installedAbbreviationLexicon `
            -SyntaxFramePath $SyntaxFramePath `
            -SkipBuild |
            ConvertFrom-Json
        if ([string]$built.status -ne 'passed') {
            throw 'Runtime-hotfix install-set build did not pass.'
        }

        Write-Host '[5/7] Checking atomic switch, rollback, repetition, and tamper rejection...'
        $engineGate = & (Join-Path $PSScriptRoot 'check-m0-7-engine-current.ps1') `
            -InstallSetPath ([string]$built.package_directory) `
            -ArtifactsRoot $engineArtifacts `
            -ContextProbePinyin $ExpectedPinyin `
            -ContextProbeExpectedCandidate $ExpectedCandidate `
            -ContextProbeLeftContext $ContextProbeLeftContext `
            -ContextProbeExpectedCorrection $ExpectedCorrection `
            -SkipBuild |
            ConvertFrom-Json
        if ([string]$engineGate.status -ne 'passed') {
            throw 'Engine-current sandbox gate did not pass.'
        }
        if ($PrepareOnly) {
            $prepared = [ordered]@{
                schema = 'cnime-runtime-hotfix-prepared-v1'
                status = 'prepared'
                run_root = $runRoot
                system_mutated = $false
                built = $built
                source_gate = $sourceGate
                engine_gate = $engineGate
                previous_generation = [string]$stateBefore.current_engine_generation_id
            }
            Write-CnimeHotfixResult $prepared
            $prepared | ConvertTo-Json -Depth 12
            return
        }

        Write-Host '[6/7] Installing the validated generation with rollback retained...'
        $deployArguments = @{
            Mode = 'Update'
            InstallRoot = $InstallRoot
            InstallSetPath = [string]$built.package_directory
            QualityEngineCurrent = Join-Path ([string]$engineGate.evidence_directory) 'sandbox\install\engine-current.json'
            SkipBuild = $true
        }
        if (-not [string]::IsNullOrWhiteSpace($AcceptedKnownFailureReport)) {
            $deployArguments.AcceptedKnownFailureReport = [IO.Path]::GetFullPath($AcceptedKnownFailureReport)
        }
        $deployArguments.LatencyPolicy = $LatencyPolicy
        if (-not [string]::IsNullOrWhiteSpace($KnownMeasurementExceptionPath)) {
            $deployArguments.KnownMeasurementExceptionPath = [IO.Path]::GetFullPath($KnownMeasurementExceptionPath)
        }
        if ($SkipStartNow) {
            $deployArguments.SkipStartNow = $true
        }
        if ($NoElevationPrompt) {
            $deployArguments.NoElevationPrompt = $true
        }
        & (Join-Path $PSScriptRoot 'deploy-m0-5.ps1') @deployArguments

        Write-Host '[7/7] Verifying installed hashes, candidates, and loaded TIP modules...'
        $stateAfter = Read-CnimeHotfixInstallState
        if ([string]$stateAfter.current_install_set_payload_id -ne [string]$built.payload_id -or
            [string]$stateAfter.current_engine_generation_id -ne [string]$built.payload_id) {
            throw 'Installed state does not select the validated hotfix generation.'
        }
        $releaseHost = Join-Path $projectRoot 'target\release\ime-host-windows.exe'
        $releaseHostHash = (Get-FileHash -LiteralPath $releaseHost -Algorithm SHA256).Hash
        $installedHostHash = (
            Get-FileHash -LiteralPath ([string]$stateAfter.current_model_host) -Algorithm SHA256
        ).Hash
        if ($releaseHostHash -ne $installedHostHash -or
            $installedHostHash -ne [string]$built.host_sha256) {
            throw 'Installed model-host hash does not match the release/install-set hash.'
        }
        $releaseTip = Join-Path $projectRoot 'target\release\ime_tip_windows.dll'
        $releaseTipHash = (Get-FileHash -LiteralPath $releaseTip -Algorithm SHA256).Hash
        $installedTipHash = (
            Get-FileHash -LiteralPath ([string]$stateAfter.current_dll) -Algorithm SHA256
        ).Hash
        if ($releaseTipHash -ne $installedTipHash -or
            $installedTipHash -ne [string]$built.tip_sha256) {
            throw 'Installed TIP hash does not match the release/install-set hash.'
        }
        $releaseTool = Join-Path $projectRoot 'target\release\cnime-tipctl.exe'
        $releaseToolHash = (Get-FileHash -LiteralPath $releaseTool -Algorithm SHA256).Hash
        $installedToolHash = (
            Get-FileHash -LiteralPath ([string]$stateAfter.current_tool) -Algorithm SHA256
        ).Hash
        if ($releaseToolHash -ne $installedToolHash -or
            $installedToolHash -ne [string]$built.tool_sha256) {
            throw 'Installed TIP control-tool hash does not match the release/install-set hash.'
        }

        $installedGateArguments = @{
            EngineCurrent = Join-Path $InstallRoot 'engine-current.json'
            HostPath = [string]$stateAfter.current_model_host
            StartupWaitMilliseconds = 10000
        }
        if (@($CandidateGateExcludeCase).Count -gt 0) {
            $installedGateArguments.ExcludeCaseFilter = $CandidateGateExcludeCase
        }
        $installedGate = & (Join-Path $PSScriptRoot 'check-product-candidate-tiers.ps1') `
            @installedGateArguments |
            ConvertFrom-Json
        if ([string]$installedGate.status -ne 'passed') {
            throw 'Installed-binary candidate regression did not pass.'
        }
        $loadedTipHosts = & (Join-Path $PSScriptRoot 'check-loaded-tip-hosts.ps1') `
            -InstallRoot $InstallRoot `
            -Json |
            ConvertFrom-Json

        if (-not $KeepPackages -and
            (Test-Path -LiteralPath $packageRoot -PathType Container)) {
            $safePackageRoot = Assert-CnimeHotfixChildPath $runRoot $packageRoot
            Remove-Item -LiteralPath $safePackageRoot -Recurse -Force
            $cleanup.packages_removed = -not (Test-Path -LiteralPath $safePackageRoot)
        }
        if (-not $KeepEngineSandbox -and $null -ne $engineGate) {
            New-Item -ItemType Directory -Path $engineEvidenceArchive -Force | Out-Null
            foreach ($evidenceFile in @(
                Get-ChildItem -LiteralPath ([string]$engineGate.evidence_directory) `
                    -File -ErrorAction SilentlyContinue
            )) {
                Copy-Item -LiteralPath $evidenceFile.FullName `
                    -Destination (Join-Path $engineEvidenceArchive $evidenceFile.Name) `
                    -Force
            }
            if (Test-Path -LiteralPath $engineArtifacts -PathType Container) {
                $safeEngineArtifacts = Assert-CnimeHotfixChildPath `
                    $engineScratchBase `
                    $engineArtifacts
                Remove-Item -LiteralPath $safeEngineArtifacts -Recurse -Force
                $cleanup.engine_sandbox_removed = -not (
                    Test-Path -LiteralPath $safeEngineArtifacts
                )
            }
        }
        $failedRunCleanup = & (
            Join-Path $PSScriptRoot 'cleanup-cnime-runtime-hotfix-runs.ps1'
        ) -RunsRoot $artifactsRoot -ExceptRunRoot $runRoot |
            ConvertFrom-Json
        if ([string]$failedRunCleanup.status -ne 'passed') {
            throw 'Failed runtime-hotfix run cleanup did not pass.'
        }
        $cleanup.failed_run_count = [int]$failedRunCleanup.removed_run_count
        $cleanup.failed_run_bytes_removed = [int64]$failedRunCleanup.removed_bytes

        $result = [ordered]@{
            schema = 'cnime-runtime-hotfix-run-v1'
            status = 'passed'
            started_at_utc = $startedAt.ToString('o')
            completed_at_utc = [DateTime]::UtcNow.ToString('o')
            run_root = $runRoot
            install_root = $InstallRoot
            previous_generation = [string]$stateBefore.current_engine_generation_id
            installed_generation = [string]$stateAfter.current_engine_generation_id
            rollback_generation = [string]$stateAfter.previous_engine_generation_id
            candidate_gate_excluded_cases = @($CandidateGateExcludeCase)
            host_sha256 = $installedHostHash
            tip_sha256 = $installedTipHash
            tool_sha256 = $installedToolHash
            source_gate = $sourceGate
            engine_gate_evidence = if ($KeepEngineSandbox) {
                [string]$engineGate.evidence_directory
            } else {
                $engineEvidenceArchive
            }
            installed_gate = $installedGate
            loaded_tip_hosts = $loadedTipHosts
            cleanup = $cleanup
        }
        Write-CnimeHotfixResult $result
        $result | ConvertTo-Json -Depth 12
    }
    finally {
        Pop-Location
    }
}
catch {
    $failure = [ordered]@{
        schema = 'cnime-runtime-hotfix-run-v1'
        status = 'failed'
        started_at_utc = $startedAt.ToString('o')
        completed_at_utc = [DateTime]::UtcNow.ToString('o')
        run_root = $runRoot
        install_root = $InstallRoot
        previous_generation = if ($null -eq $stateBefore) {
            $null
        } else {
            [string]$stateBefore.current_engine_generation_id
        }
        requested_generation = if ($null -eq $built) {
            $null
        } else {
            [string]$built.payload_id
        }
        cleanup = $cleanup
        error = [string]$_.Exception.Message
    }
    Write-CnimeHotfixResult $failure
    throw
}
