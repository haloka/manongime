[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$artifactDir = Join-Path $projectRoot (
    'artifacts\m0-1\{0}-registration-cycle' -f (Get-Date -Format 'yyyyMMdd-HHmmss')
)
New-Item -ItemType Directory -Path $artifactDir -Force | Out-Null
$tipId = '0804:{98CC7BDB-F291-488C-A132-845D403D5DF9}{B960E341-D89C-4189-BA51-DF9BA1B7912F}'
$installStatePath = 'C:\Program Files\MaNongIme\install-state.json'
$engine = Join-Path $PSHOME 'pwsh.exe'

function Get-LanguageSnapshot {
    # The cmdlet emits its List<T> as one pipeline object; assign first so the
    # subsequent pipeline enumerates individual WinUserLanguage entries.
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
        default_input_method = if ($null -eq $override) {
            ''
        } else {
            [string]$override.InputMethodTip
        }
    }
}

function Get-RegistrationStatus([string]$ToolPath) {
    $json = & $ToolPath status --json
    if ($LASTEXITCODE -ne 0) {
        throw "Registration status failed with exit code $LASTEXITCODE"
    }
    return ($json -join [Environment]::NewLine) | ConvertFrom-Json
}

$state = Get-Content -LiteralPath $installStatePath -Raw | ConvertFrom-Json
$tool = [string]$state.current_tool
$before = Get-LanguageSnapshot
$uninstallExit = $null
$updateExit = $null
$afterUninstall = $null
$registrationAfterUninstall = $null
try {
    & $engine -NoProfile -ExecutionPolicy Bypass -File `
        (Join-Path $PSScriptRoot 'uninstall-m0-1.ps1') -RegistrationOnly
    $uninstallExit = $LASTEXITCODE
    $afterUninstall = Get-LanguageSnapshot
    $registrationAfterUninstall = Get-RegistrationStatus $tool
}
finally {
    & $engine -NoProfile -ExecutionPolicy Bypass -File `
        (Join-Path $PSScriptRoot 'update-m0-1.ps1') -SkipBuild
    $updateExit = $LASTEXITCODE
}

$afterReinstall = Get-LanguageSnapshot
$restoredState = Get-Content -LiteralPath $installStatePath -Raw | ConvertFrom-Json
$registrationAfterReinstall = Get-RegistrationStatus ([string]$restoredState.current_tool)
$otherMethodsUnchanged =
    (ConvertTo-Json $before.without_cnime -Depth 6 -Compress) -eq
    (ConvertTo-Json $afterUninstall.without_cnime -Depth 6 -Compress) -and
    (ConvertTo-Json $before.without_cnime -Depth 6 -Compress) -eq
    (ConvertTo-Json $afterReinstall.without_cnime -Depth 6 -Compress)
$defaultUnchanged =
    $before.default_input_method -eq $afterUninstall.default_input_method -and
    $before.default_input_method -eq $afterReinstall.default_input_method
$unregistered =
    $uninstallExit -eq 0 -and
    $afterUninstall.cnime_occurrences -eq 0 -and
    -not $registrationAfterUninstall.com -and
    -not $registrationAfterUninstall.profile -and
    -not $registrationAfterUninstall.category_keyboard -and
    -not $registrationAfterUninstall.category_display_attribute -and
    -not $registrationAfterUninstall.category_ui_element -and
    -not $registrationAfterUninstall.category_immersive
$restored =
    $updateExit -eq 0 -and
    $afterReinstall.cnime_occurrences -eq 1 -and
    [bool]$registrationAfterReinstall.complete
$passed =
    $before.cnime_occurrences -eq 1 -and
    $unregistered -and
    $restored -and
    $otherMethodsUnchanged -and
    $defaultUnchanged

$result = [ordered]@{
    status = if ($passed) { 'passed' } else { 'failed' }
    slice = 'M0.1-registration-only-uninstall-reinstall'
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
    uninstall_exit_code = $uninstallExit
    reinstall_exit_code = $updateExit
    cnime_occurrences = [ordered]@{
        before = $before.cnime_occurrences
        after_uninstall = $afterUninstall.cnime_occurrences
        after_reinstall = $afterReinstall.cnime_occurrences
    }
    other_input_methods_unchanged = $otherMethodsUnchanged
    default_input_method_unchanged = $defaultUnchanged
    registration_after_uninstall = $registrationAfterUninstall
    registration_after_reinstall = $registrationAfterReinstall
    before = $before
    after_uninstall = $afterUninstall
    after_reinstall = $afterReinstall
    artifact_dir = $artifactDir
}
$result | ConvertTo-Json -Depth 9 |
    Set-Content -LiteralPath (Join-Path $artifactDir 'result.json') -Encoding utf8
$result | ConvertTo-Json -Depth 5 -Compress
if (-not $passed) {
    throw "Registration cycle failed; inspect $artifactDir"
}
