Set-StrictMode -Version Latest

function Resolve-CnimeTool {
    param(
        [Parameter(Mandatory)]
        [string]$DisplayName,

        [Parameter(Mandatory)]
        [string]$EnvironmentVariable,

        [string[]]$CandidatePaths = @(),

        [string[]]$CommandNames = @(),

        [switch]$Required
    )

    $explicitPath = [Environment]::GetEnvironmentVariable($EnvironmentVariable)
    if (-not [string]::IsNullOrWhiteSpace($explicitPath)) {
        if (Test-Path -LiteralPath $explicitPath -PathType Leaf) {
            return (Resolve-Path -LiteralPath $explicitPath).Path
        }
        throw "$EnvironmentVariable points to a missing ${DisplayName}: $explicitPath"
    }

    foreach ($candidate in $CandidatePaths) {
        if (-not [string]::IsNullOrWhiteSpace($candidate) -and
            (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            return (Resolve-Path -LiteralPath $candidate).Path
        }
    }

    foreach ($commandName in $CommandNames) {
        $command = Get-Command $commandName -ErrorAction SilentlyContinue |
            Select-Object -First 1
        if ($null -ne $command) {
            return $command.Source
        }
    }

    if ($Required) {
        throw "Cannot find $DisplayName. Set $EnvironmentVariable or add it to PATH."
    }
    return $null
}

function Resolve-CnimeCargo {
    param([switch]$Required)

    $userCargo = if ([string]::IsNullOrWhiteSpace($env:USERPROFILE)) {
        $null
    }
    else {
        Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
    }
    return Resolve-CnimeTool `
        -DisplayName 'Cargo' `
        -EnvironmentVariable 'CNIME_CARGO' `
        -CandidatePaths @($userCargo) `
        -CommandNames @('cargo') `
        -Required:$Required
}

function Resolve-CnimeGit {
    param([switch]$Required)

    return Resolve-CnimeTool `
        -DisplayName 'Git' `
        -EnvironmentVariable 'CNIME_GIT' `
        -CommandNames @('git') `
        -Required:$Required
}

function Resolve-CnimePython {
    param(
        [Parameter(Mandatory)]
        [string]$ProjectRoot,

        [switch]$Required
    )

    return Resolve-CnimeTool `
        -DisplayName 'Python' `
        -EnvironmentVariable 'CNIME_PYTHON' `
        -CandidatePaths @(
            (Join-Path $ProjectRoot '.venv-cnime\Scripts\python.exe')
        ) `
        -CommandNames @('python', 'python3') `
        -Required:$Required
}
