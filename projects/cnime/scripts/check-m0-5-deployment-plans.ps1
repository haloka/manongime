[CmdletBinding()]
param(
    [string]$InstallSetPath,
    [string]$ArtifactsRoot
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\m0-5-install-set.ps1')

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

$evidenceDirectory = Join-Path $ArtifactsRoot (
    [DateTime]::Now.ToString('yyyyMMdd-HHmmss') + '-deployment-plans'
)
New-Item -ItemType Directory -Path $evidenceDirectory | Out-Null
$sandbox = Join-Path $evidenceDirectory 'sandbox'
New-Item -ItemType Directory -Path $sandbox | Out-Null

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
        throw "M0.5 deployment-plan check failed: $Name"
    }
}

function Write-Json(
    [string]$Path,
    [object]$Value
) {
    $parent = Split-Path -Parent $Path
    New-Item -ItemType Directory -Path $parent -Force | Out-Null
    $Value | ConvertTo-Json -Depth 12 |
        Set-Content -LiteralPath $Path -Encoding utf8
}

function Invoke-PwshJson([string[]]$Arguments) {
    $engine = Join-Path $PSHOME 'pwsh.exe'
    if (-not (Test-Path -LiteralPath $engine -PathType Leaf)) {
        $engine = Join-Path $PSHOME 'powershell.exe'
    }
    $output = @(& $engine @Arguments 2>&1)
    $exitCode = $LASTEXITCODE
    $text = ($output | ForEach-Object { [string]$_ }) -join [Environment]::NewLine
    if ($exitCode -ne 0) {
        throw "Child plan command failed with exit $exitCode. $text"
    }
    return $text | ConvertFrom-Json
}

function Invoke-PwshExpectedFailure(
    [string]$Name,
    [string[]]$Arguments,
    [string]$MessageLike
) {
    $engine = Join-Path $PSHOME 'pwsh.exe'
    if (-not (Test-Path -LiteralPath $engine -PathType Leaf)) {
        $engine = Join-Path $PSHOME 'powershell.exe'
    }
    $output = @(& $engine @Arguments 2>&1)
    $exitCode = $LASTEXITCODE
    $text = ($output | ForEach-Object { [string]$_ }) -join [Environment]::NewLine
    Add-Test $Name (
        $exitCode -ne 0 -and $text -like $MessageLike
    ) ([ordered]@{
        exit_code = $exitCode
        output = $text
    })
}

function Get-SystemSnapshot {
    $installedStatePath = Join-Path $env:ProgramFiles 'MaNongIme\install-state.json'
    $installedState = if (Test-Path -LiteralPath $installedStatePath -PathType Leaf) {
        Get-Content -LiteralPath $installedStatePath -Raw | ConvertFrom-Json
    } else {
        $null
    }
    $installedDll = if ($null -ne $installedState) {
        [string]$installedState.current_dll
    } else {
        $null
    }
    $installedIdentity = if (-not [string]::IsNullOrWhiteSpace($installedDll) -and
        (Test-Path -LiteralPath $installedDll -PathType Leaf)) {
        [ordered]@{
            path = [IO.Path]::GetFullPath($installedDll)
            bytes = (Get-Item -LiteralPath $installedDll).Length
            sha256 = Get-CnimeM05FileSha256 $installedDll
        }
    } else {
        $null
    }
    $registryPath = 'Registry::HKEY_CLASSES_ROOT\CLSID\{98CC7BDB-F291-488C-A132-845D403D5DF9}\InprocServer32'
    $registeredDll = if (Test-Path -LiteralPath $registryPath) {
        [string](
            Get-ItemPropertyValue -LiteralPath $registryPath -Name '(default)'
        )
    } else {
        $null
    }
    $runPath = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    $runValue = $null
    if (Test-Path -LiteralPath $runPath) {
        try {
            $runValue = [string](
                Get-ItemPropertyValue `
                    -LiteralPath $runPath `
                    -Name 'MaNongImeModelHost'
            )
        }
        catch {
            $runValue = $null
        }
    }
    $scheduledStartup = $null
    try {
        $task = Get-ScheduledTask `
            -TaskName 'MaNongImeModelHost' `
            -TaskPath '\' `
            -ErrorAction Stop
        $action = @($task.Actions | Select-Object -First 1)
        $scheduledStartup = [ordered]@{
            execute = if ($action.Count -eq 1) { [string]$action[0].Execute } else { $null }
            arguments = if ($action.Count -eq 1) { [string]$action[0].Arguments } else { $null }
            working_directory = if ($action.Count -eq 1) {
                [string]$action[0].WorkingDirectory
            } else {
                $null
            }
            user_id = [string]$task.Principal.UserId
            restart_count = [int]$task.Settings.RestartCount
            restart_interval = [string]$task.Settings.RestartInterval
        }
    }
    catch {
        $scheduledStartup = $null
    }
    return [ordered]@{
        installed_dll = $installedIdentity
        registered_dll = $registeredDll
        run_value = $runValue
        scheduled_startup = $scheduledStartup
        model_host_pids = @(
            Get-Process -Name 'ime-host-windows','MaNongImeHost' -ErrorAction SilentlyContinue |
                Sort-Object Id |
                Select-Object -ExpandProperty Id
        )
    }
}

$systemBefore = Get-SystemSnapshot
$failure = $null
try {
    $commonPrefix = @(
        '-NoProfile',
        '-ExecutionPolicy', 'Bypass',
        '-File'
    )

    $updateRoot = Join-Path $sandbox 'update root'
    New-Item -ItemType Directory -Path $updateRoot | Out-Null
    $updatePlan = Invoke-PwshJson (
        $commonPrefix +
        (Join-Path $PSScriptRoot 'update-m0-5.ps1') +
        @(
            '-InstallRoot', $updateRoot,
            '-InstallSetPath', $installSet.root,
            '-SkipBuild',
            '-PrepareOnly'
        )
    )
    Add-Test 'update_prepare_only_is_non_mutating' (
        [string]$updatePlan.status -eq 'prepared' -and
        -not [bool]$updatePlan.system_mutated -and
        [string]$updatePlan.install_set_payload_id -eq [string]$installSet.payload_id -and
        -not (Test-Path -LiteralPath (Join-Path $updateRoot 'versions'))
    ) $updatePlan

    $uninstallState = [ordered]@{
        current_payload_id = [string]$installSet.payload_id
        current_dll = Join-Path $updateRoot 'versions\not-created\ime_tip_windows.dll'
        current_model_host = Join-Path $updateRoot 'versions\not-created\model-runtime\ime-host-windows.exe'
    }
    Write-Json (Join-Path $updateRoot 'install-state.json') $uninstallState
    $uninstallPlan = Invoke-PwshJson (
        $commonPrefix +
        (Join-Path $PSScriptRoot 'uninstall-m0-5.ps1') +
        @(
            '-InstallRoot', $updateRoot,
            '-PrepareOnly'
        )
    )
    Add-Test 'uninstall_prepare_only_is_non_mutating' (
        [string]$uninstallPlan.status -eq 'prepared' -and
        -not [bool]$uninstallPlan.system_mutated -and
        (Test-Path -LiteralPath (Join-Path $updateRoot 'install-state.json'))
    ) $uninstallPlan

    $fullRollbackRoot = Join-Path $sandbox 'full rollback root'
    $fullPrevious = Join-Path (
        Join-Path $fullRollbackRoot 'versions'
    ) ([string]$installSet.payload_id)
    New-Item -ItemType Directory -Path (
        Split-Path -Parent $fullPrevious
    ) -Force | Out-Null
    Copy-CnimeM05InstallSet $installSet $fullPrevious
    Write-Json (Join-Path $fullRollbackRoot 'install-state.json') ([ordered]@{
        current_payload_id = ('A' * 64)
        current_dll = Join-Path $fullRollbackRoot 'versions\current\ime_tip_windows.dll'
        current_model_host = ''
        previous_payload_id = [string]$installSet.payload_id
        previous_dll = Join-Path $fullPrevious 'ime_tip_windows.dll'
        previous_install_set_payload_id = [string]$installSet.payload_id
    })
    $fullRollbackPlan = Invoke-PwshJson (
        $commonPrefix +
        (Join-Path $PSScriptRoot 'rollback-m0-5.ps1') +
        @(
            '-InstallRoot', $fullRollbackRoot,
            '-SkipStartNow',
            '-PrepareOnly'
        )
    )
    Add-Test 'full_install_set_rollback_plan_validates' (
        [string]$fullRollbackPlan.status -eq 'prepared' -and
        -not [bool]$fullRollbackPlan.system_mutated -and
        [string]$fullRollbackPlan.install_set_payload_id -eq [string]$installSet.payload_id
    ) $fullRollbackPlan

    $badFullRoot = Join-Path $sandbox 'bad full rollback root'
    $badFullPrevious = Join-Path $badFullRoot 'versions\previous'
    New-Item -ItemType Directory -Path (
        Split-Path -Parent $badFullPrevious
    ) -Force | Out-Null
    Copy-CnimeM05InstallSet $installSet $badFullPrevious
    Write-Json (Join-Path $badFullRoot 'install-state.json') ([ordered]@{
        current_payload_id = ('A' * 64)
        current_dll = Join-Path $badFullRoot 'versions\current\ime_tip_windows.dll'
        current_model_host = ''
        previous_payload_id = [string]$installSet.payload_id
        previous_dll = Join-Path $badFullPrevious 'ime_tip_windows.dll'
        previous_install_set_payload_id = ('F' * 64)
    })
    Invoke-PwshExpectedFailure `
        'full_rollback_identity_mismatch_rejected' `
        (
            $commonPrefix +
            (Join-Path $PSScriptRoot 'rollback-m0-5.ps1') +
            @(
                '-InstallRoot', $badFullRoot,
                '-PrepareOnly'
            )
        ) `
        '*Previous M0.5 install-set identity does not match rollback state.*'

    $legacyRoot = Join-Path $sandbox 'legacy rollback root'
    $legacyVersion = Join-Path $legacyRoot 'versions\legacy'
    New-Item -ItemType Directory -Path $legacyVersion -Force | Out-Null
    foreach ($relative in @(
        'ime_tip_windows.dll',
        'cnime-tipctl.exe',
        'system.lexicon',
        'lexicon-source-manifest.json'
    )) {
        Copy-Item `
            -LiteralPath (Join-Path $installSet.root $relative) `
            -Destination (Join-Path $legacyVersion $relative)
    }
    $legacyState = [ordered]@{
        current_payload_id = [string]$installSet.payload_id
        current_dll = Join-Path $legacyRoot 'versions\current\ime_tip_windows.dll'
        current_model_host = ''
        previous_payload_id = 'LEGACY-FIXTURE'
        previous_dll = Join-Path $legacyVersion 'ime_tip_windows.dll'
        previous_sha256 = Get-CnimeM05FileSha256 (
            Join-Path $legacyVersion 'ime_tip_windows.dll'
        )
        previous_tool_sha256 = Get-CnimeM05FileSha256 (
            Join-Path $legacyVersion 'cnime-tipctl.exe'
        )
        previous_lexicon_sha256 = Get-CnimeM05FileSha256 (
            Join-Path $legacyVersion 'system.lexicon'
        )
        previous_lexicon_manifest_sha256 = Get-CnimeM05FileSha256 (
            Join-Path $legacyVersion 'lexicon-source-manifest.json'
        )
        previous_install_set_payload_id = $null
    }
    Write-Json (Join-Path $legacyRoot 'install-state.json') $legacyState
    $legacyRollbackPlan = Invoke-PwshJson (
        $commonPrefix +
        (Join-Path $PSScriptRoot 'rollback-m0-5.ps1') +
        @(
            '-InstallRoot', $legacyRoot,
            '-PrepareOnly'
        )
    )
    Add-Test 'legacy_deterministic_rollback_plan_validates' (
        [string]$legacyRollbackPlan.status -eq 'prepared' -and
        -not [bool]$legacyRollbackPlan.system_mutated -and
        [string]$legacyRollbackPlan.rollback_kind -eq 'legacy-m0-1-payload' -and
        [string]$legacyRollbackPlan.previous_version -eq [IO.Path]::GetFullPath(
            $legacyVersion
        ).TrimEnd('\')
    ) $legacyRollbackPlan

    $badLegacyRoot = Join-Path $sandbox 'bad legacy rollback root'
    $badLegacyVersion = Join-Path $badLegacyRoot 'versions\legacy'
    New-Item -ItemType Directory -Path $badLegacyVersion -Force | Out-Null
    foreach ($relative in @(
        'ime_tip_windows.dll',
        'cnime-tipctl.exe',
        'system.lexicon',
        'lexicon-source-manifest.json'
    )) {
        Copy-Item `
            -LiteralPath (Join-Path $legacyVersion $relative) `
            -Destination (Join-Path $badLegacyVersion $relative)
    }
    $badLegacyState = [ordered]@{}
    foreach ($entry in $legacyState.GetEnumerator()) {
        $badLegacyState[$entry.Key] = $entry.Value
    }
    $badLegacyState.previous_dll = Join-Path $badLegacyVersion 'ime_tip_windows.dll'
    $badLegacyState.previous_sha256 = ('0' * 64)
    $badLegacyState.previous_tool_sha256 = Get-CnimeM05FileSha256 (
        Join-Path $badLegacyVersion 'cnime-tipctl.exe'
    )
    $badLegacyState.previous_lexicon_sha256 = Get-CnimeM05FileSha256 (
        Join-Path $badLegacyVersion 'system.lexicon'
    )
    $badLegacyState.previous_lexicon_manifest_sha256 = Get-CnimeM05FileSha256 (
        Join-Path $badLegacyVersion 'lexicon-source-manifest.json'
    )
    Write-Json (Join-Path $badLegacyRoot 'install-state.json') $badLegacyState
    Invoke-PwshExpectedFailure `
        'legacy_rollback_hash_mismatch_rejected' `
        (
            $commonPrefix +
            (Join-Path $PSScriptRoot 'rollback-m0-5.ps1') +
            @(
                '-InstallRoot', $badLegacyRoot,
                '-PrepareOnly'
            )
        ) `
        '*Legacy rollback payload hash is missing or changed:*'

    $escapeRoot = Join-Path $sandbox 'escape rollback root'
    New-Item -ItemType Directory -Path $escapeRoot -Force | Out-Null
    Write-Json (Join-Path $escapeRoot 'install-state.json') ([ordered]@{
        current_payload_id = [string]$installSet.payload_id
        current_dll = Join-Path $escapeRoot 'versions\current\ime_tip_windows.dll'
        current_model_host = ''
        previous_payload_id = 'ESCAPE-FIXTURE'
        previous_dll = Join-Path $legacyVersion 'ime_tip_windows.dll'
        previous_install_set_payload_id = $null
    })
    Invoke-PwshExpectedFailure `
        'legacy_rollback_path_escape_rejected' `
        (
            $commonPrefix +
            (Join-Path $PSScriptRoot 'rollback-m0-5.ps1') +
            @(
                '-InstallRoot', $escapeRoot,
                '-PrepareOnly'
            )
        ) `
        '*Legacy rollback payload escapes the installed versions root:*'
}
catch {
    $failure = $_
}

$systemAfter = Get-SystemSnapshot
$systemUnchanged = (
    ($systemBefore | ConvertTo-Json -Depth 6 -Compress) -eq
    ($systemAfter | ConvertTo-Json -Depth 6 -Compress)
)
if ($null -eq $failure) {
    try {
        Add-Test 'all_prepare_plans_leave_system_unchanged' $systemUnchanged ([ordered]@{
            before = $systemBefore
            after = $systemAfter
        })
    }
    catch {
        $failure = $_
    }
}

$resultPath = Join-Path $evidenceDirectory 'result.json'
$result = [ordered]@{
    schema_version = 1
    check = 'cnime-m0-5-deployment-plans'
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
    install_set_payload_id = [string]$installSet.payload_id
    test_count = $tests.Count
    tests = @($tests)
    system_before = $systemBefore
    system_after = $systemAfter
    system_unchanged = $systemUnchanged
    sandbox_cleaned = $false
    error = if ($null -ne $failure) {
        [string]$failure.Exception.Message
    } else {
        $null
    }
    passed = $null -eq $failure
}

$sandboxFull = [IO.Path]::GetFullPath($sandbox)
$evidenceFull = [IO.Path]::GetFullPath($evidenceDirectory).TrimEnd('\') + '\'
if (-not $sandboxFull.StartsWith(
    $evidenceFull,
    [StringComparison]::OrdinalIgnoreCase
)) {
    throw "Refusing to clean sandbox outside evidence directory: $sandboxFull"
}
if (Test-Path -LiteralPath $sandboxFull -PathType Container) {
    Remove-Item -LiteralPath $sandboxFull -Recurse -Force
}
$result.sandbox_cleaned = -not (Test-Path -LiteralPath $sandboxFull)
if (-not $result.sandbox_cleaned -and $null -eq $failure) {
    $result.passed = $false
    $result.error = 'Deployment-plan sandbox cleanup failed.'
}
$result | ConvertTo-Json -Depth 12 |
    Set-Content -LiteralPath $resultPath -Encoding utf8
$result | ConvertTo-Json -Depth 12
if (-not [bool]$result.passed) {
    exit 1
}
