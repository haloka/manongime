[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [ValidateSet('Install', 'Update')]
    [string]$Mode,

    [string]$InstallRoot = (Join-Path $env:ProgramFiles 'MaNongIme'),

    [string]$LexiconPath,

    [string]$LexiconManifestPath,

    [string]$InstallSetPath,

    [string]$SourcePayloadDirectory,

    [switch]$SkipBuild,

    [switch]$NoElevationPrompt,

    [switch]$ForwardOnly,

    # Internal flag used by the elevated child. Per-user language-list changes
    # are deferred to the original, non-elevated account.
    [switch]$MachineOnly
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$sourceDll = Join-Path $projectRoot 'target\release\ime_tip_windows.dll'
$sourceTool = Join-Path $projectRoot 'target\release\cnime-tipctl.exe'
$sourceLexiconTool = Join-Path $projectRoot 'target\release\cnime-lexicon.exe'
$productId = 'CNIME-M0.1-ENGINEERING'
$markerName = '.cnime-m0-1-root.json'
$stateName = 'install-state.json'
$deployResultPath = Join-Path $projectRoot 'artifacts\m0-1\deploy-last.json'
. (Join-Path $PSScriptRoot 'lib\m0-1-user-language.ps1')
. (Join-Path $PSScriptRoot 'lib\m0-5-install-set.ps1')
. (Join-Path $PSScriptRoot 'lib\m0-7-engine-current.ps1')

function Test-Administrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]::new($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Quote-ProcessArgument([string]$Value) {
    return '"' + $Value.Replace('"', '\"') + '"'
}

function Invoke-ElevatedSelf {
    $engine = Join-Path $PSHOME 'pwsh.exe'
    if (-not (Test-Path -LiteralPath $engine -PathType Leaf)) {
        $engine = Join-Path $PSHOME 'powershell.exe'
    }
    $arguments = @(
        '-NoProfile',
        '-ExecutionPolicy', 'Bypass',
        '-File', (Quote-ProcessArgument $PSCommandPath),
        '-Mode', $Mode,
        '-InstallRoot', (Quote-ProcessArgument $InstallRoot),
        '-LexiconPath', (Quote-ProcessArgument $LexiconPath),
        '-LexiconManifestPath', (Quote-ProcessArgument $LexiconManifestPath),
        '-InstallSetPath', (Quote-ProcessArgument $InstallSetPath),
        '-SourcePayloadDirectory', (Quote-ProcessArgument $SourcePayloadDirectory),
        '-SkipBuild',
        '-NoElevationPrompt',
        '-MachineOnly'
        if ($ForwardOnly) { '-ForwardOnly' }
    ) -join ' '
    $process = Start-Process -FilePath $engine -ArgumentList $arguments -Verb RunAs -WindowStyle Hidden -Wait -PassThru
    if ($process.ExitCode -ne 0) {
        exit $process.ExitCode
    }

    # UAC can run under a different account. Return to the invoking user before
    # writing the per-user TSF enablement; this never activates or sets a default.
    $state = Read-JsonFile (Join-Path $InstallRoot $stateName)
    if ($null -eq $state -or
        [string]::IsNullOrWhiteSpace([string]$state.current_tool) -or
        -not (Test-Path -LiteralPath ([string]$state.current_tool) -PathType Leaf)) {
        throw 'Deployment succeeded, but the installed tool could not be found for current-user enablement'
    }
    & ([string]$state.current_tool) enable-current-user
    if ($LASTEXITCODE -ne 0) {
        Write-DeployResult ([ordered]@{
            product_id = $productId
            status = 'current_user_enable_failed'
            mode = $Mode
            timestamp_utc = [DateTime]::UtcNow.ToString('o')
            install_root = $InstallRoot
            installed_tool = [string]$state.current_tool
        })
        throw "Current-user profile enablement failed with exit code $LASTEXITCODE"
    }
    $currentUserStatus = Get-RegistrationStatus ([string]$state.current_tool)
    if (-not $currentUserStatus.profile_enabled) {
        throw 'Current-user profile enablement verification failed'
    }
    $userLanguage = Set-CnimeM01UserInputMethod -Present $true
    Write-DeployResult ([ordered]@{
        product_id = $productId
        status = 'succeeded'
        mode = $Mode
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        install_root = $InstallRoot
        registered_dll = [string]$state.current_dll
        payload_id = [string]$state.current_payload_id
        dll_sha256 = [string]$state.current_sha256
        tool_sha256 = [string]$state.current_tool_sha256
        lexicon = [string]$state.current_lexicon
        lexicon_sha256 = [string]$state.current_lexicon_sha256
        lexicon_format_version = [int]$state.current_lexicon_format_version
        lexicon_manifest = [string]$state.current_lexicon_manifest
        lexicon_manifest_sha256 = [string]$state.current_lexicon_manifest_sha256
        install_set_payload_id = [string]$state.current_install_set_payload_id
        model_payload_id = [string]$state.current_model_payload_id
        model_host = [string]$state.current_model_host
        model_manifest = [string]$state.current_model_manifest
        user_language = $userLanguage
    })
    Write-Host 'Current-user profile enabled and CNIME was added to the input-method switcher.'
    Write-Host 'The active/default input method was not changed.'
    exit 0
}

function Get-NormalizedPath([string]$Path) {
    return [IO.Path]::GetFullPath($Path).TrimEnd('\')
}

function Assert-SafeInstallRoot([string]$Path) {
    $full = Get-NormalizedPath $Path
    $programFiles = (Get-NormalizedPath $env:ProgramFiles) + '\'
    if (-not $full.StartsWith($programFiles, [StringComparison]::OrdinalIgnoreCase)) {
        throw "InstallRoot must stay below Program Files: $full"
    }
    if ([IO.Path]::GetPathRoot($full).TrimEnd('\') -eq $full) {
        throw "Refusing to use a drive root as InstallRoot: $full"
    }
    return $full
}

function Assert-ChildPath([string]$Parent, [string]$Child) {
    $parentFull = (Get-NormalizedPath $Parent) + '\'
    $childFull = Get-NormalizedPath $Child
    if (-not $childFull.StartsWith($parentFull, [StringComparison]::OrdinalIgnoreCase)) {
        throw "Path escapes the product root: $childFull"
    }
    return $childFull
}

function Read-JsonFile([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        return $null
    }
    return Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json
}

function Write-JsonAtomically([string]$Path, [object]$Value) {
    $temporary = "$Path.tmp-$PID"
    $Value | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $temporary -Encoding utf8
    Move-Item -LiteralPath $temporary -Destination $Path -Force
}

function Write-DeployResult([object]$Value) {
    try {
        $directory = Split-Path -Parent $deployResultPath
        New-Item -ItemType Directory -Path $directory -Force | Out-Null
        Write-JsonAtomically $deployResultPath $Value
    }
    catch {
        Write-Warning "Could not write deployment result to ${deployResultPath}: $($_.Exception.Message)"
    }
}

function Get-RegistrationStatus([string]$ToolPath) {
    $json = & $ToolPath status --json
    if ($LASTEXITCODE -ne 0) {
        throw "Registration status failed with exit code $LASTEXITCODE"
    }
    return ($json -join [Environment]::NewLine) | ConvertFrom-Json
}

function Remove-VersionDirectorySafely(
    [string]$Parent,
    [string]$Path
) {
    if (-not (Test-Path -LiteralPath $Path -PathType Container)) {
        return $null
    }

    $validatedPath = Assert-ChildPath $Parent $Path
    $name = Split-Path -Leaf $validatedPath
    if ($name.StartsWith('.pending-delete-', [StringComparison]::OrdinalIgnoreCase)) {
        $tombstone = $validatedPath
    }
    else {
        $tombstoneName = '.pending-delete-' + $name + '-' + [Guid]::NewGuid().ToString('N')
        $tombstone = Assert-ChildPath $Parent (Join-Path $Parent $tombstoneName)
        try {
            Move-Item -LiteralPath $validatedPath -Destination $tombstone
        }
        catch {
            # Renaming a directory is all-or-nothing. If a loaded image prevents
            # the rename, preserve the complete payload at its original path.
            return $validatedPath
        }
    }

    try {
        Remove-Item -LiteralPath $tombstone -Recurse -Force
        return $null
    }
    catch {
        # Partial removal is acceptable only after the directory has been
        # detached from its immutable payload name.
        return $tombstone
    }
}

function Get-PayloadId(
    [string]$DllHash,
    [string]$ToolHash,
    [string]$LexiconHash,
    [string]$LexiconManifestHash
) {
    $algorithm = [Security.Cryptography.SHA256]::Create()
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes(
            "${DllHash}`n${ToolHash}`n${LexiconHash}`n${LexiconManifestHash}"
        )
        return -join ($algorithm.ComputeHash($bytes) | ForEach-Object { $_.ToString('X2') })
    }
    finally {
        $algorithm.Dispose()
    }
}

if (-not $SkipBuild) {
    Push-Location $projectRoot
    try {
        cargo build --release -p ime-tip-windows -p cnime-tipctl -p cnime-lexicon --offline
        if ($LASTEXITCODE -ne 0) {
            throw 'Release build failed'
        }
        & $sourceTool self-check --dll $sourceDll
        if ($LASTEXITCODE -ne 0) {
            throw 'Source DLL self-check failed'
        }
    }
    finally {
        Pop-Location
    }
}

$validatedInstallSet = $null
if (-not [string]::IsNullOrWhiteSpace($InstallSetPath) -and
    -not [string]::IsNullOrWhiteSpace($SourcePayloadDirectory)) {
    throw 'InstallSetPath and SourcePayloadDirectory are mutually exclusive.'
}
if (-not [string]::IsNullOrWhiteSpace($InstallSetPath)) {
    if (-not [IO.Path]::IsPathFullyQualified($InstallSetPath)) {
        $InstallSetPath = Join-Path $projectRoot $InstallSetPath
    }
    $InstallSetPath = [IO.Path]::GetFullPath($InstallSetPath)
    $validatedInstallSet = Get-CnimeM05ValidatedInstallSet $InstallSetPath
    $sourceDll = [string]$validatedInstallSet.tip
    $sourceTool = [string]$validatedInstallSet.tool
    $LexiconPath = [string]$validatedInstallSet.lexicon
    $LexiconManifestPath = [string]$validatedInstallSet.lexicon_manifest
}
elseif (-not [string]::IsNullOrWhiteSpace($SourcePayloadDirectory)) {
    if (-not [IO.Path]::IsPathFullyQualified($SourcePayloadDirectory)) {
        $SourcePayloadDirectory = Join-Path $projectRoot $SourcePayloadDirectory
    }
    $SourcePayloadDirectory = [IO.Path]::GetFullPath(
        $SourcePayloadDirectory
    ).TrimEnd('\')
    $sourceRoot = [IO.Path]::GetFullPath($InstallRoot).TrimEnd('\')
    $sourceVersionsRoot = Join-Path $sourceRoot 'versions'
    $sourcePrefix = [IO.Path]::GetFullPath($sourceVersionsRoot).TrimEnd('\') + '\'
    if (-not $SourcePayloadDirectory.StartsWith(
        $sourcePrefix,
        [StringComparison]::OrdinalIgnoreCase
    )) {
        throw "Legacy rollback source must stay below the installed versions directory: $SourcePayloadDirectory"
    }
    $sourceDll = Join-Path $SourcePayloadDirectory 'ime_tip_windows.dll'
    $sourceTool = Join-Path $SourcePayloadDirectory 'cnime-tipctl.exe'
    $LexiconPath = Join-Path $SourcePayloadDirectory 'system.lexicon'
    $LexiconManifestPath = Join-Path $SourcePayloadDirectory 'lexicon-source-manifest.json'
}
elseif ([string]::IsNullOrWhiteSpace($LexiconPath)) {
    $LexiconPath = Join-Path $projectRoot 'artifacts\m0-4\current\system.lexicon'
}
if ($null -eq $validatedInstallSet -and
    [string]::IsNullOrWhiteSpace($LexiconManifestPath)) {
    $LexiconManifestPath = Join-Path $projectRoot 'artifacts\m0-4\current\source-manifest.json'
}
if (-not [IO.Path]::IsPathFullyQualified($LexiconPath)) {
    $LexiconPath = Join-Path $projectRoot $LexiconPath
}
if (-not [IO.Path]::IsPathFullyQualified($LexiconManifestPath)) {
    $LexiconManifestPath = Join-Path $projectRoot $LexiconManifestPath
}
$LexiconPath = [IO.Path]::GetFullPath($LexiconPath)
$LexiconManifestPath = [IO.Path]::GetFullPath($LexiconManifestPath)

if (-not (Test-Path -LiteralPath $sourceDll -PathType Leaf) -or
    -not (Test-Path -LiteralPath $sourceTool -PathType Leaf) -or
    -not (Test-Path -LiteralPath $sourceLexiconTool -PathType Leaf)) {
    throw 'Release DLL, registration tool, or lexicon inspector is missing; run without -SkipBuild first'
}
if (-not (Test-Path -LiteralPath $LexiconPath -PathType Leaf) -or
    -not (Test-Path -LiteralPath $LexiconManifestPath -PathType Leaf)) {
    throw 'M0.4 lexicon or source manifest is missing; run scripts\build-m0-4-lexicon.ps1 first'
}
& $sourceLexiconTool inspect --model $LexiconPath
if ($LASTEXITCODE -ne 0) { throw 'Source system lexicon validation failed' }
$sourceLexiconManifest = Get-Content -LiteralPath $LexiconManifestPath -Raw | ConvertFrom-Json
if (-not (Test-CnimeLexiconSourceManifest $sourceLexiconManifest $LexiconPath)) {
    throw 'Lexicon source manifest schema, policy, hash, or byte length is inconsistent'
}
$sourceLexiconFormatVersion = [int]$sourceLexiconManifest.format_version

$InstallRoot = Assert-SafeInstallRoot $InstallRoot

if (-not (Test-Administrator)) {
    if ($NoElevationPrompt) {
        throw 'Administrator rights are required to deploy under Program Files and register TSF'
    }
    Invoke-ElevatedSelf
}

$markerPath = Join-Path $InstallRoot $markerName
$statePath = Join-Path $InstallRoot $stateName
$versionsRoot = Join-Path $InstallRoot 'versions'
$existingMarker = Read-JsonFile $markerPath

if ($Mode -eq 'Update' -and $null -eq $existingMarker) {
    throw "Update requires an existing M0.1 installation marker at $markerPath"
}
if ($null -ne $existingMarker -and $existingMarker.product_id -ne $productId) {
    throw "InstallRoot belongs to a different product: $InstallRoot"
}

$sourceDllHash = (Get-FileHash -LiteralPath $sourceDll -Algorithm SHA256).Hash.ToUpperInvariant()
$sourceToolHash = (Get-FileHash -LiteralPath $sourceTool -Algorithm SHA256).Hash.ToUpperInvariant()
$sourceLexiconHash = (Get-FileHash -LiteralPath $LexiconPath -Algorithm SHA256).Hash.ToUpperInvariant()
$sourceLexiconManifestHash = (Get-FileHash -LiteralPath $LexiconManifestPath -Algorithm SHA256).Hash.ToUpperInvariant()
$payloadId = if ($null -ne $validatedInstallSet) {
    [string]$validatedInstallSet.payload_id
}
else {
    Get-PayloadId $sourceDllHash $sourceToolHash $sourceLexiconHash $sourceLexiconManifestHash
}
$canonicalVersionDirectory = Assert-ChildPath $versionsRoot (Join-Path $versionsRoot $payloadId)
$versionDirectory = $canonicalVersionDirectory
$previousState = Read-JsonFile $statePath
if ($null -ne $previousState -and $previousState.retention_policy -eq 'latest-only') { $ForwardOnly = $true }
$newInstall = $null -eq $existingMarker
$versionPreexisting = $false
$payloadRecovery = $null

New-Item -ItemType Directory -Path $versionsRoot -Force | Out-Null

if (Test-Path -LiteralPath $canonicalVersionDirectory -PathType Container) {
    $canonicalDll = Join-Path $canonicalVersionDirectory 'ime_tip_windows.dll'
    $canonicalTool = Join-Path $canonicalVersionDirectory 'cnime-tipctl.exe'
    $canonicalLexicon = Join-Path $canonicalVersionDirectory 'system.lexicon'
    $canonicalLexiconManifest = Join-Path $canonicalVersionDirectory 'lexicon-source-manifest.json'
    $canonicalMatches = $false
    $canonicalValidationError = $null
    if ($null -ne $validatedInstallSet) {
        try {
            $canonicalSet = Get-CnimeM05ValidatedInstallSet $canonicalVersionDirectory
            $canonicalMatches =
                [string]$canonicalSet.payload_id -eq $payloadId
        }
        catch {
            $canonicalValidationError = $_.Exception.Message
        }
        $canonicalComplete = $null -eq $canonicalValidationError
    }
    else {
        $canonicalComplete =
            (Test-Path -LiteralPath $canonicalDll -PathType Leaf) -and
            (Test-Path -LiteralPath $canonicalTool -PathType Leaf) -and
            (Test-Path -LiteralPath $canonicalLexicon -PathType Leaf) -and
            (Test-Path -LiteralPath $canonicalLexiconManifest -PathType Leaf)
    }
    if ($null -eq $validatedInstallSet -and $canonicalComplete) {
        $canonicalDllHash = (Get-FileHash -LiteralPath $canonicalDll -Algorithm SHA256).Hash.ToUpperInvariant()
        $canonicalToolHash = (Get-FileHash -LiteralPath $canonicalTool -Algorithm SHA256).Hash.ToUpperInvariant()
        $canonicalLexiconHash = (Get-FileHash -LiteralPath $canonicalLexicon -Algorithm SHA256).Hash.ToUpperInvariant()
        $canonicalLexiconManifestHash = (Get-FileHash -LiteralPath $canonicalLexiconManifest -Algorithm SHA256).Hash.ToUpperInvariant()
        $canonicalMatches =
            $canonicalDllHash -eq $sourceDllHash -and
            $canonicalToolHash -eq $sourceToolHash -and
            $canonicalLexiconHash -eq $sourceLexiconHash -and
            $canonicalLexiconManifestHash -eq $sourceLexiconManifestHash
    }

    if ($canonicalMatches) {
        $versionPreexisting = $true
    }
    else {
        $recoveryName = $payloadId + '-repair-' +
            [DateTime]::UtcNow.ToString('yyyyMMddHHmmss') + '-' +
            [Guid]::NewGuid().ToString('N').Substring(0, 8)
        $versionDirectory = Assert-ChildPath $versionsRoot (Join-Path $versionsRoot $recoveryName)
        $payloadRecovery = [ordered]@{
            canonical_path = $canonicalVersionDirectory
            reason = if ($canonicalComplete) { 'hash_mismatch' } else { 'incomplete' }
            recovery_path = $versionDirectory
            validation_error = $canonicalValidationError
        }
    }
}

$installedDll = Join-Path $versionDirectory $(if ($null -ne $validatedInstallSet) { Split-Path -Leaf $validatedInstallSet.tip } else { 'ime_tip_windows.dll' })
$installedTool = Join-Path $versionDirectory $(if ($null -ne $validatedInstallSet) { Split-Path -Leaf $validatedInstallSet.tool } else { 'cnime-tipctl.exe' })
$installedLexicon = Join-Path $versionDirectory 'system.lexicon'
$installedLexiconManifest = Join-Path $versionDirectory 'lexicon-source-manifest.json'
$installedModelHost = if ($null -ne $validatedInstallSet) {
    Join-Path (Join-Path $versionDirectory 'model-runtime') (Split-Path -Leaf $validatedInstallSet.model_host)
} else {
    $null
}
$installedModelManifest = if ($null -ne $validatedInstallSet -and -not [string]::IsNullOrWhiteSpace([string]$validatedInstallSet.model_manifest)) {
    Join-Path $versionDirectory 'model-runtime\model-package-manifest.json'
} else {
    $null
}
$engineCurrentPath = if ($null -ne $validatedInstallSet) {
    Join-Path $InstallRoot 'engine-current.json'
} else {
    $null
}
$idempotentRedeploy = $null -ne $previousState -and
    [string]$previousState.current_payload_id -eq $payloadId
$rollbackStatePrefix = if ($idempotentRedeploy) { 'previous_' } else { 'current_' }
$previousEngineGenerationId = if ($null -ne $previousState) {
    $engineProperty = if ($idempotentRedeploy) {
        'previous_engine_generation_id'
    }
    else {
        'current_engine_generation_id'
    }
    $fallbackProperty = if ($idempotentRedeploy) {
        'previous_install_set_payload_id'
    }
    else {
        'current_install_set_payload_id'
    }
    if (-not [string]::IsNullOrWhiteSpace(
        [string]$previousState.PSObject.Properties[$engineProperty].Value
    )) {
        [string]$previousState.PSObject.Properties[$engineProperty].Value
    }
    else {
        [string]$previousState.PSObject.Properties[$fallbackProperty].Value
    }
}
else {
    $null
}

if (-not $versionPreexisting) {
    $staging = Assert-ChildPath $versionsRoot (Join-Path $versionsRoot ('.staging-' + [Guid]::NewGuid().ToString('N')))
    try {
        if ($null -ne $validatedInstallSet) {
            Copy-CnimeM05InstallSet $validatedInstallSet $staging
            $stagedSet = Get-CnimeM05ValidatedInstallSet $staging
            if ([string]$stagedSet.payload_id -ne $payloadId) {
                throw 'Staged M0.5 install-set identity changed during copy'
            }
        }
        else {
            New-Item -ItemType Directory -Path $staging | Out-Null
            Copy-Item -LiteralPath $sourceDll -Destination (Join-Path $staging 'ime_tip_windows.dll')
            Copy-Item -LiteralPath $sourceTool -Destination (Join-Path $staging 'cnime-tipctl.exe')
            Copy-Item -LiteralPath $LexiconPath -Destination (Join-Path $staging 'system.lexicon')
            Copy-Item -LiteralPath $LexiconManifestPath -Destination (Join-Path $staging 'lexicon-source-manifest.json')
        }
        $stagedDllHash = (Get-FileHash -LiteralPath (Join-Path $staging 'ime_tip_windows.dll') -Algorithm SHA256).Hash.ToUpperInvariant()
        $stagedToolHash = (Get-FileHash -LiteralPath (Join-Path $staging 'cnime-tipctl.exe') -Algorithm SHA256).Hash.ToUpperInvariant()
        $stagedLexiconHash = (Get-FileHash -LiteralPath (Join-Path $staging 'system.lexicon') -Algorithm SHA256).Hash.ToUpperInvariant()
        $stagedLexiconManifestHash = (Get-FileHash -LiteralPath (Join-Path $staging 'lexicon-source-manifest.json') -Algorithm SHA256).Hash.ToUpperInvariant()
        if ($stagedDllHash -ne $sourceDllHash -or
            $stagedToolHash -ne $sourceToolHash -or
            $stagedLexiconHash -ne $sourceLexiconHash -or
            $stagedLexiconManifestHash -ne $sourceLexiconManifestHash) {
            throw 'Staged payload hashes do not match the release sources'
        }
        & (Join-Path $staging 'cnime-tipctl.exe') self-check --dll (Join-Path $staging 'ime_tip_windows.dll')
        if ($LASTEXITCODE -ne 0) {
            throw 'Staged DLL self-check failed'
        }
        & $sourceLexiconTool inspect --model (Join-Path $staging 'system.lexicon')
        if ($LASTEXITCODE -ne 0) {
            throw 'Staged system lexicon validation failed'
        }
        Move-Item -LiteralPath $staging -Destination $versionDirectory
        $staging = $null
    }
    finally {
        if ($null -ne $staging -and (Test-Path -LiteralPath $staging)) {
            $validatedStaging = Assert-ChildPath $versionsRoot $staging
            Remove-Item -LiteralPath $validatedStaging -Recurse -Force
        }
    }
}

& $installedTool self-check --dll $installedDll
if ($LASTEXITCODE -ne 0) {
    throw 'Installed DLL self-check failed before registration'
}
if ($newInstall) {
    Write-JsonAtomically $markerPath ([ordered]@{
        product_id = $productId
        tip_clsid = '{98CC7BDB-F291-488C-A132-845D403D5DF9}'
        created_utc = [DateTime]::UtcNow.ToString('o')
    })
}

$before = Get-RegistrationStatus $installedTool
$previousRegisteredDll = if ($before.com -and $null -ne $before.path) { [string]$before.path } else { $null }
$userLanguage = $null
try {
    $registrationOutput = @(& $installedTool register --dll $installedDll 2>&1)
    $registrationExitCode = $LASTEXITCODE
    $registrationOutput | ForEach-Object { Write-Host $_ }
    if ($registrationExitCode -ne 0) {
        $registrationDetail = ($registrationOutput | ForEach-Object { [string]$_ }) -join ' | '
        throw "Registration failed with exit code $registrationExitCode. $registrationDetail"
    }
    $after = Get-RegistrationStatus $installedTool
    $registeredPath = if ($null -ne $after.path) { Get-NormalizedPath ([string]$after.path) } else { $null }
    if (-not $after.complete -or
        $registeredPath -ne (Get-NormalizedPath $installedDll)) {
        throw 'Post-registration verification did not point to the new installed DLL'
    }
    if (-not $MachineOnly) {
        $userLanguage = Set-CnimeM01UserInputMethod -Present $true
    }
}
catch {
    $deploymentError = $_
    if (-not $ForwardOnly -and $null -ne $previousRegisteredDll -and
        (Test-Path -LiteralPath $previousRegisteredDll -PathType Leaf)) {
        Write-Warning "Registration failed; attempting rollback to $previousRegisteredDll"
        $rollbackOutput = @(& $installedTool register --dll $previousRegisteredDll 2>&1)
        $rollbackExitCode = $LASTEXITCODE
        $rollbackOutput | ForEach-Object { Write-Host $_ }
        if ($rollbackExitCode -ne 0) {
            Write-Warning 'Registration rollback also failed; the new payload will be retained.'
        }
    }
    $rollbackStatus = $null
    try {
        $rollbackStatus = Get-RegistrationStatus $installedTool
    }
    catch {
        Write-Warning 'Could not verify rollback state; the staged version was retained.'
    }
    # Unknown or partial TSF state must retain the payload and management tool.
    # Deleting them would make a failed registration harder to repair safely.
    $registrationResidueOrUnknown = $null -eq $rollbackStatus -or
        $rollbackStatus.com -or
        $rollbackStatus.profile -or
        $rollbackStatus.profile_default_enabled -or
        $rollbackStatus.profile_enabled -or
        $rollbackStatus.category_keyboard -or
        $rollbackStatus.category_display_attribute -or
        $rollbackStatus.category_ui_element -or
        $rollbackStatus.category_immersive
    if (-not $ForwardOnly -and -not $registrationResidueOrUnknown) {
        if (-not $versionPreexisting -and
            (Test-Path -LiteralPath $versionDirectory -PathType Container)) {
            $pendingRollbackCleanup = Remove-VersionDirectorySafely $versionsRoot $versionDirectory
            if ($null -ne $pendingRollbackCleanup) {
                Write-Warning "Rollback payload cleanup is pending: $pendingRollbackCleanup"
            }
        }
        if ($newInstall -and (Test-Path -LiteralPath $markerPath -PathType Leaf)) {
            Remove-Item -LiteralPath (Assert-ChildPath $InstallRoot $markerPath) -Force
        }
        if ((Test-Path -LiteralPath $versionsRoot -PathType Container) -and
            (Get-ChildItem -LiteralPath $versionsRoot -Force | Measure-Object).Count -eq 0) {
            Remove-Item -LiteralPath (Assert-ChildPath $InstallRoot $versionsRoot) -Force
        }
        if ((Test-Path -LiteralPath $InstallRoot -PathType Container) -and
            (Get-ChildItem -LiteralPath $InstallRoot -Force | Measure-Object).Count -eq 0) {
            Remove-Item -LiteralPath $InstallRoot -Force
        }
    }
    Write-DeployResult ([ordered]@{
        product_id = $productId
        status = 'failed'
        mode = $Mode
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        install_root = $InstallRoot
        attempted_dll = $installedDll
        payload_id = $payloadId
        dll_sha256 = $sourceDllHash
        tool_sha256 = $sourceToolHash
        lexicon_sha256 = $sourceLexiconHash
        lexicon_manifest_sha256 = $sourceLexiconManifestHash
        install_set_payload_id = if ($null -ne $validatedInstallSet) { $payloadId } else { $null }
        model_payload_id = if ($null -ne $validatedInstallSet) {
            [string]$validatedInstallSet.model_payload_id
        } else {
            $null
        }
        error = $deploymentError.Exception.Message
        rollback_status = $rollbackStatus
        payload_retained = $registrationResidueOrUnknown
        payload_recovery = $payloadRecovery
    })
    throw $deploymentError
}

$state = [ordered]@{
    retention_policy = if ($ForwardOnly) { 'latest-only' } else { 'current-and-previous' }
    product_id = $productId
    mode = $Mode
    installed_utc = [DateTime]::UtcNow.ToString('o')
    current_payload_id = $payloadId
    current_sha256 = $sourceDllHash
    current_tool_sha256 = $sourceToolHash
    current_lexicon_sha256 = $sourceLexiconHash
    current_lexicon_format_version = $sourceLexiconFormatVersion
    current_lexicon_manifest_sha256 = $sourceLexiconManifestHash
    current_dll = $installedDll
    current_tool = $installedTool
    current_lexicon = $installedLexicon
    current_lexicon_manifest = $installedLexiconManifest
    current_install_set_payload_id = if ($null -ne $validatedInstallSet) { $payloadId } else { $null }
    current_model_payload_id = if ($null -ne $validatedInstallSet) {
        [string]$validatedInstallSet.model_payload_id
    } else {
        $null
    }
    current_model_host = $installedModelHost
    current_model_manifest = $installedModelManifest
    current_engine_manifest = $engineCurrentPath
    current_engine_generation_id = if ($null -ne $validatedInstallSet) {
        $payloadId
    } else {
        $null
    }
    previous_payload_id = if ($null -ne $previousState) {
        $previousState.PSObject.Properties[$rollbackStatePrefix + 'payload_id'].Value
    } else { $null }
    previous_sha256 = if ($null -ne $previousState) {
        $previousState.PSObject.Properties[$rollbackStatePrefix + 'sha256'].Value
    } else { $null }
    previous_tool_sha256 = if ($null -ne $previousState) {
        $previousState.PSObject.Properties[$rollbackStatePrefix + 'tool_sha256'].Value
    } else { $null }
    previous_lexicon_sha256 = if ($null -ne $previousState) {
        $previousState.PSObject.Properties[$rollbackStatePrefix + 'lexicon_sha256'].Value
    } else { $null }
    previous_lexicon_format_version = if ($null -ne $previousState) {
        $previousState.PSObject.Properties[
            $rollbackStatePrefix + 'lexicon_format_version'
        ].Value
    } else { $null }
    previous_lexicon_manifest_sha256 = if ($null -ne $previousState) {
        $previousState.PSObject.Properties[
            $rollbackStatePrefix + 'lexicon_manifest_sha256'
        ].Value
    } else { $null }
    previous_dll = if ($null -ne $previousState) {
        $previousState.PSObject.Properties[$rollbackStatePrefix + 'dll'].Value
    } else { $previousRegisteredDll }
    previous_tool = if ($null -ne $previousState) {
        $previousState.PSObject.Properties[$rollbackStatePrefix + 'tool'].Value
    } else { $null }
    previous_lexicon = if ($null -ne $previousState) {
        $previousState.PSObject.Properties[$rollbackStatePrefix + 'lexicon'].Value
    } else { $null }
    previous_lexicon_manifest = if ($null -ne $previousState) {
        $previousState.PSObject.Properties[
            $rollbackStatePrefix + 'lexicon_manifest'
        ].Value
    } else {
        $null
    }
    previous_install_set_payload_id = if ($null -ne $previousState) {
        $previousState.PSObject.Properties[
            $rollbackStatePrefix + 'install_set_payload_id'
        ].Value
    } else {
        $null
    }
    previous_model_payload_id = if ($null -ne $previousState) {
        $previousState.PSObject.Properties[
            $rollbackStatePrefix + 'model_payload_id'
        ].Value
    } else {
        $null
    }
    previous_model_host = if ($null -ne $previousState) {
        $previousState.PSObject.Properties[$rollbackStatePrefix + 'model_host'].Value
    } else {
        $null
    }
    previous_model_manifest = if ($null -ne $previousState) {
        $previousState.PSObject.Properties[
            $rollbackStatePrefix + 'model_manifest'
        ].Value
    } else {
        $null
    }
    previous_engine_generation_id = $previousEngineGenerationId
    payload_recovery = $payloadRecovery
    signature = 'not_verified'
}
Write-JsonAtomically $statePath $state
$engineCurrent = if ($null -ne $validatedInstallSet) {
    Set-CnimeM071EngineCurrent `
        $InstallRoot `
        $versionDirectory `
        $previousEngineGenerationId
}
else {
    $null
}
Write-DeployResult ([ordered]@{
    product_id = $productId
    status = 'succeeded'
    mode = $Mode
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
    install_root = $InstallRoot
    registered_dll = $installedDll
    payload_id = $payloadId
    dll_sha256 = $sourceDllHash
    tool_sha256 = $sourceToolHash
    lexicon = $installedLexicon
    lexicon_sha256 = $sourceLexiconHash
    lexicon_format_version = $sourceLexiconFormatVersion
    lexicon_manifest = $installedLexiconManifest
    lexicon_manifest_sha256 = $sourceLexiconManifestHash
    install_set_payload_id = if ($null -ne $validatedInstallSet) { $payloadId } else { $null }
    model_payload_id = if ($null -ne $validatedInstallSet) {
        [string]$validatedInstallSet.model_payload_id
    } else {
        $null
    }
    model_host = $installedModelHost
    model_manifest = $installedModelManifest
    engine_manifest = if ($null -ne $engineCurrent) {
        [string]$engineCurrent.manifest_path
    } else {
        $null
    }
    engine_generation_id = if ($null -ne $engineCurrent) {
        [string]$engineCurrent.generation_id
    } else {
        $null
    }
    previous_engine_generation_id = if ($null -ne $engineCurrent) {
        [string]$engineCurrent.previous_generation_id
    } else {
        $null
    }
    user_language = $userLanguage
    payload_recovery = $payloadRecovery
})

# Retain the exact previous engine/install generation named by the newly
# published state. Directory timestamps are not an identity: choosing the
# "newest" directory can delete the generation still pinned by a live
# composition and referenced by engine-current.json.
$oldVersions = Get-ChildItem -LiteralPath $versionsRoot -Directory |
    Where-Object {
        (Get-NormalizedPath $_.FullName) -ne (Get-NormalizedPath $versionDirectory) -and
        -not $_.Name.StartsWith('.staging-') -and
        -not $_.Name.StartsWith('.pending-delete-')
    } |
    Sort-Object Name
$retainedGenerationIds = @(
    [string]$previousEngineGenerationId
    if ($null -ne $previousState) {
        [string]$previousState.current_payload_id
        [string]$previousState.current_install_set_payload_id
    }
) | Where-Object {
    -not [string]::IsNullOrWhiteSpace($_)
} | Sort-Object -Unique
$retained = @($oldVersions | Where-Object {
    $_.Name -in $retainedGenerationIds
})
$cleanupCandidates = @(
    @(Get-ChildItem -LiteralPath $versionsRoot -Directory |
        Where-Object { $_.Name.StartsWith('.pending-delete-') })
    @($oldVersions | Where-Object { $_.Name -notin $retainedGenerationIds })
)
$pendingCleanup = [System.Collections.Generic.List[string]]::new()
foreach ($candidate in $cleanupCandidates) {
    $candidatePath = Assert-ChildPath $versionsRoot $candidate.FullName
    $pendingPath = Remove-VersionDirectorySafely $versionsRoot $candidatePath
    if ($null -ne $pendingPath) {
        $pendingCleanup.Add([string]$pendingPath)
    }
}

Write-Host "$Mode completed."
Write-Host "Registered DLL: $installedDll"
Write-Host "Payload ID: $payloadId"
Write-Host "DLL SHA-256: $sourceDllHash"
Write-Host "Tool SHA-256: $sourceToolHash"
Write-Host "System lexicon: $installedLexicon"
Write-Host "Lexicon SHA-256: $sourceLexiconHash"
Write-Host "Lexicon source manifest SHA-256: $sourceLexiconManifestHash"
if ($MachineOnly) {
    Write-Host 'Current-user input-method switcher update was deferred to the invoking account.'
}
elseif ($null -ne $userLanguage) {
    Write-Host "Input-method switcher TIP: $($userLanguage.tip_id)"
}
foreach ($retainedVersion in $retained) {
    Write-Host "Previous generation retained: $($retainedVersion.FullName)"
}
if ($pendingCleanup.Count -gt 0) {
    Write-Warning "Old versions still loaded or locked; they were not deleted:"
    $pendingCleanup | ForEach-Object { Write-Warning "  $_" }
}
Write-Host 'No default input method setting was changed.'
