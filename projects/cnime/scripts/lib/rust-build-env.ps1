function Get-CnimeReleaseRustFlags {
    [CmdletBinding()]
    param(
        [string[]]$ExtraFlags = @()
    )

    $flags = [System.Collections.Generic.List[string]]::new()

    $userHome = if (-not [string]::IsNullOrWhiteSpace($env:USERPROFILE)) {
        $env:USERPROFILE
    }
    elseif (-not [string]::IsNullOrWhiteSpace($env:HOME)) {
        $env:HOME
    }
    else {
        [Environment]::GetFolderPath('UserProfile')
    }

    $cargoHome = if (-not [string]::IsNullOrWhiteSpace($env:CARGO_HOME)) {
        $env:CARGO_HOME
    }
    elseif (-not [string]::IsNullOrWhiteSpace($userHome)) {
        Join-Path $userHome '.cargo'
    }
    else {
        ''
    }

    $rustupHome = if (-not [string]::IsNullOrWhiteSpace($env:RUSTUP_HOME)) {
        $env:RUSTUP_HOME
    }
    elseif (-not [string]::IsNullOrWhiteSpace($userHome)) {
        Join-Path $userHome '.rustup'
    }
    else {
        ''
    }

    $repoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..\..\..')).Path

    # Order from general to specific because rustc applies the last matching prefix.
    $mappings = @(
        @{ From = $userHome; To = '/user' },
        @{ From = $cargoHome; To = '/cargo' },
        @{ From = $rustupHome; To = '/rustup' },
        @{ From = $repoRoot; To = '/src' }
    )

    foreach ($entry in $mappings) {
        if (-not [string]::IsNullOrWhiteSpace($entry.From)) {
            $full = [IO.Path]::GetFullPath($entry.From).TrimEnd('\', '/')
            if (-not [string]::IsNullOrWhiteSpace($full)) {
                $flags.Add("--remap-path-prefix=$full=$($entry.To)")
            }
        }
    }

    foreach ($flag in $ExtraFlags) {
        if (-not [string]::IsNullOrWhiteSpace($flag)) {
            $flags.Add($flag)
        }
    }

    return ($flags -join [string][char]0x1f)
}
