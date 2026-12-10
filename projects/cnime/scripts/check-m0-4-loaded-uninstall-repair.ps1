[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$artifactDir = Join-Path $projectRoot (
    'artifacts\m0-4\{0}-loaded-uninstall-repair' -f (Get-Date -Format 'yyyyMMdd-HHmmss')
)
New-Item -ItemType Directory -Path $artifactDir -Force | Out-Null
$installRoot = 'C:\Program Files\CNIME-M0.1'
$statePath = Join-Path $installRoot 'install-state.json'
$engine = Join-Path $PSHOME 'pwsh.exe'
$targetTool = Join-Path $projectRoot 'target\release\cnime-tipctl.exe'
$tipId = '0804:{98CC7BDB-F291-488C-A132-845D403D5DF9}{B960E341-D89C-4189-BA51-DF9BA1B7912F}'

function Get-LanguageSnapshot {
    $languageList = Get-WinUserLanguageList
    $languages = @($languageList | ForEach-Object {
        [ordered]@{
            language_tag = [string]$_.LanguageTag
            input_method_tips = @($_.InputMethodTips | ForEach-Object { [string]$_ })
        }
    })
    $withoutCnime = @($languages | ForEach-Object {
        [ordered]@{
            language_tag = $_.language_tag
            input_method_tips = @($_.input_method_tips | Where-Object { $_ -ne $tipId })
        }
    })
    $override = Get-WinDefaultInputMethodOverride
    return [ordered]@{
        languages = $languages
        without_cnime = $withoutCnime
        cnime_occurrences = @($languages.input_method_tips | Where-Object { $_ -eq $tipId }).Count
        default_input_method = if ($null -eq $override) { '' } else { [string]$override.InputMethodTip }
    }
}

function Get-RegistrationStatus {
    $json = & $targetTool status --json
    if ($LASTEXITCODE -ne 0) {
        throw "Registration status failed with exit code $LASTEXITCODE"
    }
    return ($json -join [Environment]::NewLine) | ConvertFrom-Json
}

function Get-PayloadDisposition(
    [object]$InstalledState,
    [object]$UninstallRecord
) {
    $paths = [ordered]@{
        dll = [string]$InstalledState.current_dll
        tool = [string]$InstalledState.current_tool
        lexicon = [string]$InstalledState.current_lexicon
        lexicon_manifest = [string]$InstalledState.current_lexicon_manifest
    }
    $expectedHashes = [ordered]@{
        dll = [string]$InstalledState.current_sha256
        tool = [string]$InstalledState.current_tool_sha256
        lexicon = [string]$InstalledState.current_lexicon_sha256
        lexicon_manifest = [string]$InstalledState.current_lexicon_manifest_sha256
    }
    $originalDirectory = Split-Path -Parent $paths.dll
    $originalName = Split-Path -Leaf $originalDirectory
    $originalExists = Test-Path -LiteralPath $originalDirectory -PathType Container
    $filesComplete = $originalExists
    $hashesMatch = $originalExists
    $observedHashes = [ordered]@{}
    foreach ($name in $paths.Keys) {
        $path = $paths[$name]
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
            $filesComplete = $false
            $hashesMatch = $false
            $observedHashes[$name] = $null
            continue
        }
        $hash = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToUpperInvariant()
        $observedHashes[$name] = $hash
        if ($hash -ne $expectedHashes[$name]) {
            $hashesMatch = $false
        }
    }

    $matchingTombstones = @(
        @($UninstallRecord.locked_versions) |
            Where-Object {
                $leaf = Split-Path -Leaf ([string]$_)
                $leaf.StartsWith(
                    ".pending-delete-$originalName-",
                    [StringComparison]::OrdinalIgnoreCase
                )
            } |
            ForEach-Object { [string]$_ }
    )
    $preservedAtOriginalPath = $originalExists -and $filesComplete -and $hashesMatch
    $atomicallyDetached = -not $originalExists -and $matchingTombstones.Count -gt 0
    return [ordered]@{
        safe = $preservedAtOriginalPath -or $atomicallyDetached
        original_directory = $originalDirectory
        original_directory_exists = $originalExists
        files_complete = $filesComplete
        hashes_match = $hashesMatch
        observed_hashes = $observedHashes
        preserved_at_original_path = $preservedAtOriginalPath
        atomically_detached = $atomicallyDetached
        matching_pending_tombstones = $matchingTombstones
    }
}

if (-not (Test-Path -LiteralPath $statePath -PathType Leaf)) {
    throw 'An installed M0.4 payload is required'
}
$state = Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
if ([int]$state.current_lexicon_format_version -ne 2) {
    throw 'Installed payload is not an M0.4 v2 lexicon payload'
}
$ownerJson = & $engine -NoProfile -ExecutionPolicy Bypass -File `
    (Join-Path $PSScriptRoot 'get-file-lock-owners.ps1') -Path ([string]$state.current_dll)
if ($LASTEXITCODE -ne 0) {
    throw 'Could not enumerate loaded DLL owners'
}
$owners = ($ownerJson -join [Environment]::NewLine) | ConvertFrom-Json
$owners | ConvertTo-Json -Depth 6 |
    Set-Content -LiteralPath (Join-Path $artifactDir 'owners-before.json') -Encoding utf8
if ([int]$owners.owner_count -eq 0) {
    throw 'No loaded DLL owner exists; use the clean full-uninstall gate instead of the pending-repair gate'
}

$before = Get-LanguageSnapshot
$uninstallExit = $null
$repairExit = $null
$afterUninstall = $null
$registrationAfterUninstall = $null
$uninstallRecord = $null
$payloadDispositionAfterUninstall = $null
try {
    & $engine -NoProfile -ExecutionPolicy Bypass -File `
        (Join-Path $PSScriptRoot 'uninstall-m0-1.ps1')
    $uninstallExit = $LASTEXITCODE
    $afterUninstall = Get-LanguageSnapshot
    $registrationAfterUninstall = Get-RegistrationStatus
    $uninstallRecord = Get-Content -LiteralPath `
        (Join-Path $projectRoot 'artifacts\m0-1\uninstall-last.json') -Raw |
        ConvertFrom-Json
    $payloadDispositionAfterUninstall = Get-PayloadDisposition $state $uninstallRecord
}
finally {
    & $engine -NoProfile -ExecutionPolicy Bypass -File `
        (Join-Path $PSScriptRoot 'update-m0-1.ps1') -SkipBuild
    $repairExit = $LASTEXITCODE
}

$afterRepair = Get-LanguageSnapshot
$restoredState = Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
$registrationAfterRepair = Get-RegistrationStatus
$otherMethodsUnchanged =
    (ConvertTo-Json $before.without_cnime -Depth 6 -Compress) -eq
    (ConvertTo-Json $afterUninstall.without_cnime -Depth 6 -Compress) -and
    (ConvertTo-Json $before.without_cnime -Depth 6 -Compress) -eq
    (ConvertTo-Json $afterRepair.without_cnime -Depth 6 -Compress)
$defaultUnchanged =
    $before.default_input_method -eq $afterUninstall.default_input_method -and
    $before.default_input_method -eq $afterRepair.default_input_method
$pendingWasSafe =
    $uninstallExit -eq 3 -and
    $uninstallRecord.status -eq 'pending' -and
    $afterUninstall.cnime_occurrences -eq 0 -and
    -not [bool]$registrationAfterUninstall.complete -and
    [bool]$payloadDispositionAfterUninstall.safe
$repairPassed =
    $repairExit -eq 0 -and
    $afterRepair.cnime_occurrences -eq 1 -and
    [bool]$registrationAfterRepair.complete -and
    [int]$restoredState.current_lexicon_format_version -eq 2 -and
    [string]$restoredState.current_lexicon_sha256 -eq [string]$state.current_lexicon_sha256
$passed =
    $before.cnime_occurrences -eq 1 -and
    $pendingWasSafe -and
    $repairPassed -and
    $otherMethodsUnchanged -and
    $defaultUnchanged

$result = [ordered]@{
    status = if ($passed) { 'passed' } else { 'failed' }
    slice = 'M0.4-loaded-full-uninstall-pending-and-repair'
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
    uninstall_exit_code = $uninstallExit
    repair_exit_code = $repairExit
    loaded_dll_owners_before = $owners
    uninstall_record = $uninstallRecord
    pending_cleanup_safe = $pendingWasSafe
    payload_disposition_after_uninstall = $payloadDispositionAfterUninstall
    repair_passed = $repairPassed
    cnime_occurrences = [ordered]@{
        before = $before.cnime_occurrences
        after_uninstall = $afterUninstall.cnime_occurrences
        after_repair = $afterRepair.cnime_occurrences
    }
    other_input_methods_unchanged = $otherMethodsUnchanged
    default_input_method_unchanged = $defaultUnchanged
    registration_after_uninstall = $registrationAfterUninstall
    registration_after_repair = $registrationAfterRepair
    lexicon_format_version_after_repair = [int]$restoredState.current_lexicon_format_version
    lexicon_sha256_after_repair = [string]$restoredState.current_lexicon_sha256
    artifact_dir = $artifactDir
}
$result | ConvertTo-Json -Depth 10 |
    Set-Content -LiteralPath (Join-Path $artifactDir 'result.json') -Encoding utf8
$result | ConvertTo-Json -Depth 5 -Compress
if (-not $passed) {
    throw "Loaded uninstall/repair cycle failed; inspect $artifactDir"
}
