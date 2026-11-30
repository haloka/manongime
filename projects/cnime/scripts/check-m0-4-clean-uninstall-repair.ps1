[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$runId = Get-Date -Format 'yyyyMMdd-HHmmss'
$artifactDir = Join-Path $projectRoot "artifacts\m0-4\$runId-clean-uninstall-repair"
$gateRoot = Join-Path $env:ProgramFiles "CNIME-M0.1-CLEAN-GATE-$runId"
$mainRoot = Join-Path $env:ProgramFiles 'MaNongIme'
$targetTool = Join-Path $projectRoot 'target\release\cnime-tipctl.exe'
$engine = Join-Path $PSHOME 'pwsh.exe'
$tipId = '0804:{98CC7BDB-F291-488C-A132-845D403D5DF9}{B960E341-D89C-4189-BA51-DF9BA1B7912F}'
New-Item -ItemType Directory -Path $artifactDir -Force | Out-Null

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

function Copy-ResultIfPresent(
    [string]$Source,
    [string]$Destination
) {
    if (Test-Path -LiteralPath $Source -PathType Leaf) {
        Copy-Item -LiteralPath $Source -Destination $Destination -Force
    }
}

if (-not (Test-Path -LiteralPath (Join-Path $mainRoot 'install-state.json') -PathType Leaf)) {
    throw 'The main M0.4 installation is required before the clean uninstall gate'
}
if (Test-Path -LiteralPath $gateRoot) {
    throw "Refusing to reuse an existing clean gate root: $gateRoot"
}

$deployResult = Join-Path $projectRoot 'artifacts\m0-1\deploy-last.json'
$uninstallResult = Join-Path $projectRoot 'artifacts\m0-1\uninstall-last.json'
$before = Get-LanguageSnapshot
$registrationBefore = Get-RegistrationStatus
$installExit = $null
$uninstallExit = $null
$repairExit = $null
$afterInstall = $null
$afterUninstall = $null
$registrationAfterInstall = $null
$registrationAfterUninstall = $null

try {
    & $engine -NoProfile -ExecutionPolicy Bypass -File `
        (Join-Path $PSScriptRoot 'deploy-m0-1.ps1') `
        -Mode Install `
        -InstallRoot $gateRoot `
        -SkipBuild
    $installExit = $LASTEXITCODE
    Copy-ResultIfPresent $deployResult (Join-Path $artifactDir 'gate-install.json')
    $afterInstall = Get-LanguageSnapshot
    $registrationAfterInstall = Get-RegistrationStatus

    & $engine -NoProfile -ExecutionPolicy Bypass -File `
        (Join-Path $PSScriptRoot 'uninstall-m0-1.ps1') `
        -InstallRoot $gateRoot
    $uninstallExit = $LASTEXITCODE
    Copy-ResultIfPresent $uninstallResult (Join-Path $artifactDir 'gate-uninstall.json')
    $afterUninstall = Get-LanguageSnapshot
    $registrationAfterUninstall = Get-RegistrationStatus
}
finally {
    & $engine -NoProfile -ExecutionPolicy Bypass -File `
        (Join-Path $PSScriptRoot 'update-m0-1.ps1') `
        -InstallRoot $mainRoot `
        -SkipBuild
    $repairExit = $LASTEXITCODE
    Copy-ResultIfPresent $deployResult (Join-Path $artifactDir 'main-repair.json')
}

$afterRepair = Get-LanguageSnapshot
$registrationAfterRepair = Get-RegistrationStatus
$otherMethodsUnchanged =
    (ConvertTo-Json $before.without_cnime -Depth 6 -Compress) -eq
    (ConvertTo-Json $afterInstall.without_cnime -Depth 6 -Compress) -and
    (ConvertTo-Json $before.without_cnime -Depth 6 -Compress) -eq
    (ConvertTo-Json $afterUninstall.without_cnime -Depth 6 -Compress) -and
    (ConvertTo-Json $before.without_cnime -Depth 6 -Compress) -eq
    (ConvertTo-Json $afterRepair.without_cnime -Depth 6 -Compress)
$defaultUnchanged =
    $before.default_input_method -eq $afterInstall.default_input_method -and
    $before.default_input_method -eq $afterUninstall.default_input_method -and
    $before.default_input_method -eq $afterRepair.default_input_method
$installPassed =
    $installExit -eq 0 -and
    $afterInstall.cnime_occurrences -eq 1 -and
    [bool]$registrationAfterInstall.complete -and
    ([string]$registrationAfterInstall.path).StartsWith(
        $gateRoot,
        [StringComparison]::OrdinalIgnoreCase
    )
$uninstallPassed =
    $uninstallExit -eq 0 -and
    -not (Test-Path -LiteralPath $gateRoot) -and
    $afterUninstall.cnime_occurrences -eq 0 -and
    -not [bool]$registrationAfterUninstall.complete
$repairPassed =
    $repairExit -eq 0 -and
    $afterRepair.cnime_occurrences -eq 1 -and
    [bool]$registrationAfterRepair.complete -and
    ([string]$registrationAfterRepair.path).StartsWith(
        $mainRoot,
        [StringComparison]::OrdinalIgnoreCase
    )
$passed =
    $before.cnime_occurrences -eq 1 -and
    [bool]$registrationBefore.complete -and
    $installPassed -and
    $uninstallPassed -and
    $repairPassed -and
    $otherMethodsUnchanged -and
    $defaultUnchanged

$result = [ordered]@{
    status = if ($passed) { 'passed' } else { 'failed' }
    slice = 'M0.4-clean-full-uninstall-and-main-repair'
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
    isolated_install_root = $gateRoot
    install_exit_code = $installExit
    uninstall_exit_code = $uninstallExit
    repair_exit_code = $repairExit
    isolated_root_removed = -not (Test-Path -LiteralPath $gateRoot)
    install_passed = $installPassed
    clean_uninstall_passed = $uninstallPassed
    main_repair_passed = $repairPassed
    cnime_occurrences = [ordered]@{
        before = $before.cnime_occurrences
        after_install = $afterInstall.cnime_occurrences
        after_uninstall = $afterUninstall.cnime_occurrences
        after_repair = $afterRepair.cnime_occurrences
    }
    other_input_methods_unchanged = $otherMethodsUnchanged
    default_input_method_unchanged = $defaultUnchanged
    registration_before = $registrationBefore
    registration_after_install = $registrationAfterInstall
    registration_after_uninstall = $registrationAfterUninstall
    registration_after_repair = $registrationAfterRepair
    artifact_dir = $artifactDir
}
$result | ConvertTo-Json -Depth 10 |
    Set-Content -LiteralPath (Join-Path $artifactDir 'result.json') -Encoding utf8
$result | ConvertTo-Json -Depth 5 -Compress
if (-not $passed) {
    throw "Clean uninstall/repair gate failed; inspect $artifactDir"
}
