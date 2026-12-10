[CmdletBinding()]
param(
    [string]$InstallRoot = (Join-Path $env:ProgramFiles 'MaNongIme'),

    [string]$ToolPath,

    [switch]$RegistrationOnly,

    [switch]$NoElevationPrompt,

    # Internal flag used by the elevated child. The invoking account already
    # removed its own switcher entry before UAC, so an over-the-shoulder
    # administrator's language list must not be touched.
    [switch]$MachineOnly
)

$ErrorActionPreference = 'Stop'
$productId = 'CNIME-M0.1-ENGINEERING'
$markerName = '.cnime-m0-1-root.json'
$stateName = 'install-state.json'
. (Join-Path $PSScriptRoot 'lib\m0-1-user-language.ps1')
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$uninstallResultPath = Join-Path $projectRoot 'artifacts\m0-1\uninstall-last.json'

function Write-UninstallResult([object]$Value) {
    $directory = Split-Path -Parent $uninstallResultPath
    New-Item -ItemType Directory -Path $directory -Force | Out-Null
    $temporary = "$uninstallResultPath.$PID.tmp"
    $Value | ConvertTo-Json -Depth 8 |
        Set-Content -LiteralPath $temporary -Encoding utf8
    Move-Item -LiteralPath $temporary -Destination $uninstallResultPath -Force
}

function Test-Administrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]::new($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Quote-ProcessArgument([string]$Value) {
    return '"' + $Value.Replace('"', '\"') + '"'
}

function Invoke-ElevatedSelf(
    [bool]$RestoreProfileOnFailure,
    [bool]$RestoreTipOnFailure
) {
    $engine = Join-Path $PSHOME 'pwsh.exe'
    if (-not (Test-Path -LiteralPath $engine -PathType Leaf)) {
        $engine = Join-Path $PSHOME 'powershell.exe'
    }
    $parts = [System.Collections.Generic.List[string]]::new()
    @(
        '-NoProfile',
        '-ExecutionPolicy', 'Bypass',
        '-File', (Quote-ProcessArgument $PSCommandPath),
        '-InstallRoot', (Quote-ProcessArgument $InstallRoot),
        '-NoElevationPrompt',
        '-MachineOnly'
    ) | ForEach-Object { $parts.Add($_) }
    if (-not [string]::IsNullOrWhiteSpace($ToolPath)) {
        $parts.Add('-ToolPath')
        $parts.Add((Quote-ProcessArgument $ToolPath))
    }
    if ($RegistrationOnly) {
        $parts.Add('-RegistrationOnly')
    }
    try {
        $process = Start-Process -FilePath $engine -ArgumentList ($parts -join ' ') -Verb RunAs -Wait -PassThru
    }
    catch {
        Restore-CnimeCurrentUser `
            -RestoreProfile $RestoreProfileOnFailure `
            -RestoreTip $RestoreTipOnFailure
        throw
    }
    $elevatedExitCode = $process.ExitCode
    if ($process.ExitCode -ne 0 -and
        -not [string]::IsNullOrWhiteSpace($ToolPath) -and
        (Test-Path -LiteralPath $ToolPath -PathType Leaf)) {
        # Best-effort restoration when UAC is cancelled or elevated removal fails
        # before the machine profile is removed.
        Restore-CnimeCurrentUser `
            -RestoreProfile $RestoreProfileOnFailure `
            -RestoreTip $RestoreTipOnFailure
    }
    exit $elevatedExitCode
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

function Get-RegistrationStatus([string]$Path) {
    $json = & $Path status --json
    if ($LASTEXITCODE -ne 0) {
        throw "Registration status failed with exit code $LASTEXITCODE"
    }
    return ($json -join [Environment]::NewLine) | ConvertFrom-Json
}

function Restore-CnimeCurrentUser(
    [bool]$RestoreProfile,
    [bool]$RestoreTip
) {
    try {
        if ($RestoreProfile) {
            & $ToolPath enable-current-user
            if ($LASTEXITCODE -ne 0) {
                throw "profile enablement returned exit code $LASTEXITCODE"
            }
        }
        if ($RestoreTip) {
            Set-CnimeM01UserInputMethod -Present $true | Out-Null
        }
    }
    catch {
        Write-Warning "Could not restore the current user's CNIME state: $($_.Exception.Message)"
    }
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
            # The directory rename is atomic. If a loaded image blocks it, the
            # complete payload remains available at its original path.
            return $validatedPath
        }
    }

    try {
        Remove-Item -LiteralPath $tombstone -Recurse -Force
        return $null
    }
    catch {
        # Only a detached tombstone may be partially removed.
        return $tombstone
    }
}

$InstallRoot = Assert-SafeInstallRoot $InstallRoot
$markerPath = Join-Path $InstallRoot $markerName
$statePath = Join-Path $InstallRoot $stateName
$versionsRoot = Join-Path $InstallRoot 'versions'
$marker = Read-JsonFile $markerPath
$state = Read-JsonFile $statePath

if (Test-Path -LiteralPath $InstallRoot -PathType Container) {
    if ($null -eq $marker) {
        throw "Refusing to delete an unmarked directory: $InstallRoot"
    }
    if ($marker.product_id -ne $productId) {
        throw "InstallRoot belongs to a different product: $InstallRoot"
    }
}

if ([string]::IsNullOrWhiteSpace($ToolPath)) {
    if ($null -ne $state -and
        -not [string]::IsNullOrWhiteSpace([string]$state.current_tool) -and
        (Test-Path -LiteralPath ([string]$state.current_tool) -PathType Leaf)) {
        $ToolPath = [string]$state.current_tool
    }
    elseif (Test-Path -LiteralPath $versionsRoot -PathType Container) {
        $ToolPath = Get-ChildItem -LiteralPath $versionsRoot -Recurse -Filter cnime-tipctl.exe -File |
            Sort-Object LastWriteTimeUtc -Descending |
            Select-Object -First 1 -ExpandProperty FullName
    }
    else {
        $projectFallback = Join-Path (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path 'target\release\cnime-tipctl.exe'
        if (Test-Path -LiteralPath $projectFallback -PathType Leaf) {
            $ToolPath = $projectFallback
        }
    }
}

if ([string]::IsNullOrWhiteSpace($ToolPath) -or
    -not (Test-Path -LiteralPath $ToolPath -PathType Leaf)) {
    throw 'cnime-tipctl.exe was not found; pass -ToolPath with an absolute path'
}
$ToolPath = (Resolve-Path -LiteralPath $ToolPath).Path

if (-not (Test-Administrator)) {
    if ($NoElevationPrompt) {
        throw 'Administrator rights are required to unregister TSF and remove Program Files assets'
    }
    $invokingRegistrationBefore = Get-RegistrationStatus $ToolPath
    $invokingUserLanguageBefore = Get-CnimeM01UserLanguageStatus
    $invokingProfileDisabled = $false
    try {
        # Disable the invoking user's profile before UAC; an over-the-shoulder
        # administrator has a different HKCU hive.
        & $ToolPath disable-current-user
        if ($LASTEXITCODE -ne 0) {
            throw "Current-user profile disablement failed with exit code $LASTEXITCODE"
        }
        $invokingProfileDisabled = $true
        Set-CnimeM01UserInputMethod -Present $false | Out-Null
        Invoke-ElevatedSelf `
            -RestoreProfileOnFailure $invokingRegistrationBefore.profile_enabled `
            -RestoreTipOnFailure $invokingUserLanguageBefore.tip_present
    }
    catch {
        if ($invokingProfileDisabled) {
            Restore-CnimeCurrentUser `
                -RestoreProfile $invokingRegistrationBefore.profile_enabled `
                -RestoreTip $invokingUserLanguageBefore.tip_present
        }
        throw
    }
}

$registrationBefore = Get-RegistrationStatus $ToolPath
$rollbackDll = if ($registrationBefore.com -and
    -not [string]::IsNullOrWhiteSpace([string]$registrationBefore.path) -and
    (Test-Path -LiteralPath ([string]$registrationBefore.path) -PathType Leaf)) {
    [string]$registrationBefore.path
} else {
    $null
}
$userLanguageBefore = if ($MachineOnly) {
    $null
} else {
    Get-CnimeM01UserLanguageStatus
}
if (-not $MachineOnly -and $userLanguageBefore.tip_present) {
    Set-CnimeM01UserInputMethod -Present $false | Out-Null
}
$stage = 'unregister'
$registration = $null
$userLanguageAfter = $null
$unregisterOutput = @()
try {
    $unregisterOutput = @(& $ToolPath unregister 2>&1)
    $unregisterExitCode = $LASTEXITCODE
    $unregisterOutput | ForEach-Object { Write-Host $_ }
    if ($unregisterExitCode -ne 0) {
        $detail = ($unregisterOutput | ForEach-Object { [string]$_ }) -join ' | '
        throw "TSF unregister failed with exit code $unregisterExitCode; files were not removed. $detail"
    }
    $stage = 'registration-residue-verification'
    $registration = Get-RegistrationStatus $ToolPath
    if ($registration.com -or
        $registration.profile -or
        $registration.profile_default_enabled -or
        $registration.profile_enabled -or
        $registration.category_keyboard -or
        $registration.category_display_attribute -or
        $registration.category_ui_element -or
        $registration.category_immersive) {
        throw 'Registration residue remains; files were not removed'
    }
    $stage = 'user-language-residue-verification'
    if (-not $MachineOnly) {
        $userLanguageAfter = Get-CnimeM01UserLanguageStatus
        if ($userLanguageAfter.tip_present) {
            throw 'The current-user input-method switcher entry remains; files were not removed'
        }
    }
}
catch {
    $unregisterError = $_
    $rollbackSucceeded = $false
    $rollbackOutput = @()
    if ($null -ne $rollbackDll) {
        try {
            $rollbackOutput = @(& $ToolPath register --dll $rollbackDll 2>&1)
            $rollbackExitCode = $LASTEXITCODE
            $rollbackOutput | ForEach-Object { Write-Host $_ }
            if ($rollbackExitCode -ne 0) {
                $detail = ($rollbackOutput | ForEach-Object { [string]$_ }) -join ' | '
                throw "registration rollback returned exit code $rollbackExitCode. $detail"
            }
            $rollbackSucceeded = $true
        }
        catch {
            Write-Warning "Could not restore machine registration: $($_.Exception.Message)"
        }
    }
    Restore-CnimeCurrentUser `
        -RestoreProfile $registrationBefore.profile_enabled `
        -RestoreTip (-not $MachineOnly -and $userLanguageBefore.tip_present)
    Write-UninstallResult ([ordered]@{
        product_id = $productId
        status = 'failed'
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        stage = $stage
        registration_only = [bool]$RegistrationOnly
        error = [string]$unregisterError.Exception.Message
        unregister_output = @($unregisterOutput | ForEach-Object { [string]$_ })
        rollback_output = @($rollbackOutput | ForEach-Object { [string]$_ })
        registration_before = $registrationBefore
        registration_after = $registration
        user_language_before = $userLanguageBefore
        user_language_after = $userLanguageAfter
        rollback_dll = $rollbackDll
        rollback_succeeded = $rollbackSucceeded
    })
    throw $unregisterError
}

if ($RegistrationOnly) {
    Write-UninstallResult ([ordered]@{
        product_id = $productId
        status = 'succeeded'
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        stage = 'registration-only-complete'
        registration_only = $true
        registration_before = $registrationBefore
        registration_after = $registration
        user_language_before = $userLanguageBefore
        user_language_after = $userLanguageAfter
    })
    Write-Host 'Registration removed. Program Files assets were intentionally retained.'
    exit 0
}

if (-not (Test-Path -LiteralPath $InstallRoot -PathType Container)) {
    Write-Host 'Registration removed; the product directory was already absent.'
    exit 0
}

$pending = [System.Collections.Generic.List[string]]::new()
if (Test-Path -LiteralPath $versionsRoot -PathType Container) {
    foreach ($version in Get-ChildItem -LiteralPath $versionsRoot -Directory) {
        $versionPath = Assert-ChildPath $versionsRoot $version.FullName
        $pendingPath = Remove-VersionDirectorySafely $versionsRoot $versionPath
        if ($null -ne $pendingPath) {
            $pending.Add([string]$pendingPath)
        }
    }
}

if ($pending.Count -gt 0) {
    $pendingPath = Join-Path $InstallRoot 'uninstall-pending.json'
    [ordered]@{
        product_id = $productId
        unregistered_utc = [DateTime]::UtcNow.ToString('o')
        locked_versions = @($pending)
        action = 'Close applications using CNIME, then run uninstall-m0-1.ps1 again.'
    } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $pendingPath -Encoding utf8
    Write-UninstallResult ([ordered]@{
        product_id = $productId
        status = 'pending'
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        stage = 'loaded-version-cleanup'
        registration_only = $false
        registration_after = $registration
        user_language_after = $userLanguageAfter
        locked_versions = @($pending)
    })
    Write-Warning 'TSF registration is removed, but loaded DLL versions were left intact:'
    $pending | ForEach-Object { Write-Warning "  $_" }
    Write-Warning 'Close affected applications (or sign out/restart) and run this script again.'
    exit 3
}

foreach ($file in @(
    (Join-Path $InstallRoot 'uninstall-pending.json'),
    $statePath,
    $markerPath
)) {
    if (Test-Path -LiteralPath $file -PathType Leaf) {
        $validatedFile = Assert-ChildPath $InstallRoot $file
        Remove-Item -LiteralPath $validatedFile -Force
    }
}
if (Test-Path -LiteralPath $versionsRoot -PathType Container) {
    $validatedVersions = Assert-ChildPath $InstallRoot $versionsRoot
    Remove-Item -LiteralPath $validatedVersions -Force
}
if ((Get-ChildItem -LiteralPath $InstallRoot -Force | Measure-Object).Count -eq 0) {
    Remove-Item -LiteralPath $InstallRoot -Force
}
else {
    Write-Warning "Unexpected files remain under $InstallRoot; the directory was not recursively deleted."
}

Write-UninstallResult ([ordered]@{
    product_id = $productId
    status = 'succeeded'
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
    stage = 'complete'
    registration_only = $false
    registration_after = $registration
    user_language_after = $userLanguageAfter
    product_directory_removed = -not (Test-Path -LiteralPath $InstallRoot)
    user_dictionary_deleted = $false
})
Write-Host 'CNIME M0.1 registration and installed program files were removed.'
if ($MachineOnly) {
    Write-Host 'The invoking account removed its own switcher entry before elevation; no elevated-account language list was changed.'
}
else {
    Write-Host 'The CNIME input-method switcher entry was removed; no user dictionary data was deleted.'
}
