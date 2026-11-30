[CmdletBinding()]
param(
    [string]$InstallSetPath,
    [string]$ArtifactsRoot
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\m0-5-install-set.ps1')
. (Join-Path $PSScriptRoot 'lib\m0-5-user-model-host.ps1')

if ([string]::IsNullOrWhiteSpace($ArtifactsRoot)) {
    $ArtifactsRoot = Join-Path $projectRoot 'artifacts\m0-5'
}
if (-not [IO.Path]::IsPathFullyQualified($ArtifactsRoot)) {
    $ArtifactsRoot = Join-Path $projectRoot $ArtifactsRoot
}
$ArtifactsRoot = [IO.Path]::GetFullPath($ArtifactsRoot).TrimEnd('\')
New-Item -ItemType Directory -Path $ArtifactsRoot -Force | Out-Null

if ([string]::IsNullOrWhiteSpace($InstallSetPath)) {
    $built = & (Join-Path $PSScriptRoot 'build-m0-5-install-set.ps1') -SkipBuild |
        ConvertFrom-Json
    if (-not [bool]$built.passed) {
        throw 'M0.5 install-set build/reuse did not pass.'
    }
    $InstallSetPath = [string]$built.package_directory
}
if (-not [IO.Path]::IsPathFullyQualified($InstallSetPath)) {
    $InstallSetPath = Join-Path $projectRoot $InstallSetPath
}
$installSet = Get-CnimeM05ValidatedInstallSet $InstallSetPath

$runId = [DateTime]::Now.ToString('yyyyMMdd-HHmmss') + '-human-readiness'
$evidenceDirectory = Join-Path $ArtifactsRoot $runId
New-Item -ItemType Directory -Path $evidenceDirectory | Out-Null
$resultPath = Join-Path $evidenceDirectory 'result.json'

function Read-JsonRequired([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "Required readiness evidence is missing: $Path"
    }
    return Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json
}

function Get-ScriptParseErrors([string]$Path) {
    $errors = $null
    [void][Management.Automation.Language.Parser]::ParseFile(
        $Path,
        [ref]$null,
        [ref]$errors
    )
    return @($errors | ForEach-Object { $_.Message })
}

$automaticEvidenceSpecs = @(
    @{
        relative = 'artifacts\m0-5\20260723-200636-model-host-rank\result.json'
        identity_field = 'package_payload_id'
        identity = [string]$installSet.model_payload_id
    },
    @{
        relative = 'artifacts\m0-5\20260723-200505-persistent-model-host\result.json'
        identity_field = 'package_payload_id'
        identity = [string]$installSet.model_payload_id
    },
    @{
        relative = 'artifacts\m0-5\20260723-200639-persistent-host-shutdown\result.json'
        identity_field = 'package_payload_id'
        identity = [string]$installSet.model_payload_id
    },
    @{
        relative = 'artifacts\m0-5\20260723-200650-persistent-host-idle\result.json'
        identity_field = 'package_payload_id'
        identity = [string]$installSet.model_payload_id
    },
    @{
        relative = 'artifacts\m0-5\20260723-201016-model-package-integrity\result.json'
        identity_field = 'package_payload_id'
        identity = [string]$installSet.model_payload_id
    },
    @{
        relative = 'artifacts\m0-5\20260723-201528-install-set-integrity\result.json'
        identity_field = 'install_set_payload_id'
        identity = [string]$installSet.payload_id
    },
    @{
        relative = 'artifacts\m0-5\20260723-202512-install-store\result.json'
        identity_field = 'install_set_payload_id'
        identity = [string]$installSet.payload_id
    },
    @{
        relative = 'artifacts\m0-5\20260723-203655-user-model-host\result.json'
        identity_field = 'install_set_payload_id'
        identity = [string]$installSet.payload_id
    },
    @{
        relative = 'artifacts\m0-5\20260723-204636-deployment-plans\result.json'
        identity_field = 'install_set_payload_id'
        identity = [string]$installSet.payload_id
    }
)
$automaticEvidence = [System.Collections.Generic.List[object]]::new()
foreach ($spec in $automaticEvidenceSpecs) {
    $path = Join-Path $projectRoot ([string]$spec.relative)
    $record = Read-JsonRequired $path
    $identityField = [string]$spec.identity_field
    $identity = [string]$record.$identityField
    $valid = [bool]$record.passed -and $identity -eq [string]$spec.identity
    $automaticEvidence.Add([ordered]@{
        path = $path
        passed = [bool]$record.passed
        identity_field = $identityField
        identity = $identity
        expected_identity = [string]$spec.identity
        valid = $valid
    })
}

$manualDeferrals = @(
    (Join-Path $projectRoot (
        'artifacts\m0-4\20260723-181756-notepad-m04candidateregression\manual-status.json'
    ))
    (Join-Path $projectRoot (
        'artifacts\m0-5\20260723-201626-manual-deferred\manual-status.json'
    ))
)
$manualStatus = @(
    foreach ($path in $manualDeferrals) {
        $record = Read-JsonRequired $path
        [ordered]@{
            path = $path
            status = [string]$record.status
            result_claimed = [bool]$record.result_claimed
            correctly_deferred = (
                [string]$record.status -eq 'skipped' -and
                -not [bool]$record.result_claimed
            )
        }
    }
)

$interactiveScripts = @(
    'update-m0-5.ps1',
    'run-m0-1-p0-smoke.ps1',
    'run-m0-5-notepad-smoke.ps1',
    'run-m0-4-search-smoke.ps1',
    'rollback-m0-5.ps1',
    'uninstall-m0-5.ps1',
    'install-m0-5.ps1'
)
$scriptChecks = @(
    foreach ($name in $interactiveScripts) {
        $path = Join-Path $PSScriptRoot $name
        $parseErrors = Get-ScriptParseErrors $path
        [ordered]@{
            name = $name
            path = $path
            exists = Test-Path -LiteralPath $path -PathType Leaf
            parse_errors = $parseErrors
            valid = (
                (Test-Path -LiteralPath $path -PathType Leaf) -and
                $parseErrors.Count -eq 0
            )
        }
    }
)

$installedStatePath = Join-Path $env:ProgramFiles 'MaNongIme\install-state.json'
$installedState = Read-JsonRequired $installedStatePath
$installedDll = [string]$installedState.current_dll
if (-not (Test-Path -LiteralPath $installedDll -PathType Leaf)) {
    throw "Current installed DLL is missing: $installedDll"
}
$registeredPath = 'Registry::HKEY_CLASSES_ROOT\CLSID\{98CC7BDB-F291-488C-A132-845D403D5DF9}\InprocServer32'
$registeredDll = [string](
    Get-ItemPropertyValue -LiteralPath $registeredPath -Name '(default)'
)
$installedHash = Get-CnimeM05FileSha256 $installedDll
$targetTipHash = Get-CnimeM05FileSha256 $installSet.tip
$releaseTip = Join-Path $projectRoot 'target\release\ime_tip_windows.dll'
$releaseTipHash = Get-CnimeM05FileSha256 $releaseTip
$startup = Get-CnimeM05UserModelHostStartup
$modelHostPids = @(
    Get-Process -Name 'ime-host-windows','MaNongImeHost' -ErrorAction SilentlyContinue |
        Sort-Object Id |
        Select-Object -ExpandProperty Id
)

$preInstallInvariants = [ordered]@{
    installed_state_and_registry_match = (
        [IO.Path]::GetFullPath($installedDll) -eq
        [IO.Path]::GetFullPath($registeredDll)
    )
    installed_hash_matches_state = (
        $installedHash -eq [string]$installedState.current_sha256
    )
    target_install_set_matches_release_tip = (
        $targetTipHash -eq $releaseTipHash
    )
    target_not_deployed_yet = (
        $installedHash -ne $targetTipHash -or
        [string]$installedState.current_install_set_payload_id -ne
            [string]$installSet.payload_id
    )
    model_host_not_running = $modelHostPids.Count -eq 0
    model_host_startup_not_registered = -not [bool]$startup.present
}

$interactiveSteps = @(
    [ordered]@{
        order = 1
        id = 'install_m0_5'
        command = 'pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\update-m0-5.ps1 -SkipBuild'
        interaction = 'UAC'
        purpose = 'Install the exact immutable M0.5 set and start its per-user model host.'
    },
    [ordered]@{
        order = 2
        id = 'notepad_candidate_regression'
        command = 'pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-1-p0-smoke.ps1 -HostName Notepad -CaseSet M04CandidateRegression'
        interaction = 'Notepad observations and Y/N answers'
        purpose = 'Prove bounded whole candidates, following single-character fallback, no flicker, and one-step undo.'
    },
    [ordered]@{
        order = 3
        id = 'notepad_model_rank'
        command = 'pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-5-notepad-smoke.ps1 -SkipBuild'
        interaction = 'Notepad observations and Y/N answers'
        purpose = 'Prove technical/financial context rerank, interaction freeze, loss fallback and restart.'
    },
    [ordered]@{
        order = 4
        id = 'windows_search_boundary'
        command = 'pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-4-search-smoke.ps1'
        interaction = 'Windows Search observations and Y/N answers'
        purpose = 'Reprove base candidates, selection and cancellation without claiming model IPC.'
    },
    [ordered]@{
        order = 5
        id = 'legacy_rollback'
        command = 'pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\rollback-m0-5.ps1'
        interaction = 'UAC'
        purpose = 'Prove first-upgrade rollback to the exact deterministic legacy payload.'
    },
    [ordered]@{
        order = 6
        id = 'restore_m0_5'
        command = 'pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\update-m0-5.ps1 -SkipBuild'
        interaction = 'UAC'
        purpose = 'Restore the target M0.5 set after rollback.'
    },
    [ordered]@{
        order = 7
        id = 'clean_uninstall'
        command = 'pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\uninstall-m0-5.ps1'
        interaction = 'UAC'
        purpose = 'Prove graceful host shutdown, startup removal, TSF unregister and file cleanup.'
    },
    [ordered]@{
        order = 8
        id = 'final_reinstall'
        command = 'pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\install-m0-5.ps1 -SkipBuild'
        interaction = 'UAC'
        purpose = 'Leave the development machine on the verified M0.5 target set.'
    },
    [ordered]@{
        order = 9
        id = 'final_noninteractive_preflight'
        command = 'pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\run-m0-5-notepad-smoke.ps1 -SkipBuild -ValidateOnly'
        interaction = 'none'
        purpose = 'Verify the final installed set, registration, probe and host ownership without opening Notepad.'
    }
)

$automaticReady = (
    @($automaticEvidence | Where-Object { -not $_.valid }).Count -eq 0 -and
    @($manualStatus | Where-Object { -not $_.correctly_deferred }).Count -eq 0 -and
    @($scriptChecks | Where-Object { -not $_.valid }).Count -eq 0 -and
    @(
        $preInstallInvariants.GetEnumerator() |
            Where-Object { -not [bool]$_.Value }
    ).Count -eq 0
)

$result = [ordered]@{
    schema_version = 1
    check = 'cnime-m0-5-human-readiness'
    run_id = $runId
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
    system_mutated = $false
    ready_for_human_acceptance = $automaticReady
    m0_5_complete = $false
    completion_blockers = @(
        'Current M0.5 install set has not been deployed to Program Files.',
        'Current one-whole-plus-singles and no-flicker fixes lack post-update Notepad observation.',
        'M0.5 contextual rerank, interaction freeze, loss fallback and restart lack Notepad observation.',
        'Windows Search base boundary has not been rerun against the target build.',
        'Real UAC install, legacy rollback, update, uninstall and reinstall lifecycle is unproven.',
        'Low Windows 11 x64 4C/8T 8 GiB evidence and OD-002 closure remain external.'
    )
    install_set = [ordered]@{
        payload_id = [string]$installSet.payload_id
        model_payload_id = [string]$installSet.model_payload_id
        path = [string]$installSet.root
        tip_sha256 = $targetTipHash
    }
    current_install = [ordered]@{
        payload_id = [string]$installedState.current_payload_id
        install_set_payload_id = [string]$installedState.current_install_set_payload_id
        dll = $installedDll
        dll_sha256 = $installedHash
        registered_dll = $registeredDll
        startup = $startup
        model_host_pids = $modelHostPids
    }
    pre_install_invariants = $preInstallInvariants
    automatic_evidence = @($automaticEvidence)
    manual_deferrals = $manualStatus
    interactive_scripts = $scriptChecks
    interactive_steps = $interactiveSteps
    passed = $automaticReady
}
$result | ConvertTo-Json -Depth 12 |
    Set-Content -LiteralPath $resultPath -Encoding utf8
$result | ConvertTo-Json -Depth 12
if (-not $automaticReady) {
    exit 1
}
