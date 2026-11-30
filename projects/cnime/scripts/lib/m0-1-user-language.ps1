$script:CnimeM01LanguageTag = 'zh-Hans-CN'
$script:CnimeM01TipId = '0804:{98CC7BDB-F291-488C-A132-845D403D5DF9}{B960E341-D89C-4189-BA51-DF9BA1B7912F}'

function Get-CnimeM01TipId {
    return $script:CnimeM01TipId
}

function Get-CnimeM01UserLanguageStatus {
    $languageList = Get-WinUserLanguageList
    $languages = @($languageList | Where-Object {
        $_.LanguageTag -eq $script:CnimeM01LanguageTag
    })
    if ($languages.Count -gt 1) {
        throw "The current user language list contains duplicate $($script:CnimeM01LanguageTag) entries."
    }

    $tips = if ($languages.Count -eq 1) {
        @($languages[0].InputMethodTips)
    }
    else {
        @()
    }
    $matches = @($tips | Where-Object {
        $_ -eq $script:CnimeM01TipId
    })

    return [pscustomobject][ordered]@{
        language_tag = $script:CnimeM01LanguageTag
        language_present = $languages.Count -eq 1
        tip_id = $script:CnimeM01TipId
        tip_present = $matches.Count -eq 1
        tip_occurrences = $matches.Count
        input_method_tips = $tips
    }
}

function Set-CnimeM01UserInputMethod {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)]
        [bool]$Present
    )

    $originalList = Get-WinUserLanguageList
    $workingList = Get-WinUserLanguageList
    $defaultBefore = [string](Get-WinDefaultInputMethodOverride)
    $languages = @($workingList | Where-Object {
        $_.LanguageTag -eq $script:CnimeM01LanguageTag
    })
    if ($languages.Count -gt 1) {
        throw "The current user language list contains duplicate $($script:CnimeM01LanguageTag) entries."
    }

    $changed = $false
    $languageAdded = $false
    if ($Present) {
        if ($languages.Count -eq 0) {
            $newLanguageList = New-WinUserLanguageList -Language $script:CnimeM01LanguageTag
            $language = $newLanguageList[0]
            $language.InputMethodTips.Clear()
            [void]$language.InputMethodTips.Add($script:CnimeM01TipId)
            [void]$workingList.Add($language)
            $languageAdded = $true
            $changed = $true
        }
        else {
            $language = $languages[0]
            if (@($language.InputMethodTips) -notcontains $script:CnimeM01TipId) {
                [void]$language.InputMethodTips.Add($script:CnimeM01TipId)
                $changed = $true
            }
        }
    }
    elseif ($languages.Count -eq 1) {
        $language = $languages[0]
        for ($index = $language.InputMethodTips.Count - 1; $index -ge 0; $index--) {
            if ($language.InputMethodTips[$index] -eq $script:CnimeM01TipId) {
                $language.InputMethodTips.RemoveAt($index)
                $changed = $true
            }
        }
    }

    if ($changed) {
        try {
            Set-WinUserLanguageList -LanguageList $workingList -Force | Out-Null
            $status = Get-CnimeM01UserLanguageStatus
            if ($status.tip_present -ne $Present) {
                throw "Windows did not persist the requested CNIME input-method list state."
            }
            $defaultAfter = [string](Get-WinDefaultInputMethodOverride)
            if ($defaultAfter -ne $defaultBefore) {
                throw "Windows changed the default input method override while updating the user language list."
            }
        }
        catch {
            $changeError = $_
            try {
                Set-WinUserLanguageList -LanguageList $originalList -Force | Out-Null
            }
            catch {
                throw "$($changeError.Exception.Message) User-language rollback also failed: $($_.Exception.Message)"
            }
            throw $changeError
        }
    }

    $finalStatus = Get-CnimeM01UserLanguageStatus
    if ($finalStatus.tip_present -ne $Present) {
        throw "CNIME input-method list verification failed."
    }

    return [pscustomobject][ordered]@{
        changed = $changed
        language_added = $languageAdded
        language_tag = $finalStatus.language_tag
        language_present = $finalStatus.language_present
        tip_id = $finalStatus.tip_id
        tip_present = $finalStatus.tip_present
        tip_occurrences = $finalStatus.tip_occurrences
        default_input_method_changed = $false
    }
}
