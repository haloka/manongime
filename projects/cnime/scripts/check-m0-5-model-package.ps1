[CmdletBinding()]
param(
    [string]$ArtifactRoot = (Join-Path $PSScriptRoot '..\artifacts\m0-5')
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$runId = [DateTime]::Now.ToString('yyyyMMdd-HHmmss') + '-model-package-integrity'
$artifactDirectory = Join-Path ([IO.Path]::GetFullPath($ArtifactRoot)) $runId
$sandboxRoot = Join-Path $artifactDirectory 'sandbox'
New-Item -ItemType Directory -Path $sandboxRoot -Force | Out-Null

$builder = Join-Path $PSScriptRoot 'build-m0-5-model-package.ps1'
$source = & $builder -SkipBuild | ConvertFrom-Json
$sandboxPayload = Join-Path $sandboxRoot ([string]$source.payload_id)
$cases = [System.Collections.Generic.List[object]]::new()

function Assert-SandboxPath([string]$Path) {
    $root = [IO.Path]::GetFullPath($sandboxRoot).TrimEnd('\') + '\'
    $full = [IO.Path]::GetFullPath($Path)
    if (-not $full.StartsWith($root, [StringComparison]::OrdinalIgnoreCase)) {
        throw "Refusing to mutate outside package-integrity sandbox: $full"
    }
    return $full
}

function Reset-SandboxPayload {
    if (Test-Path -LiteralPath $sandboxPayload -PathType Container) {
        Remove-Item -LiteralPath (Assert-SandboxPath $sandboxPayload) -Recurse -Force
    }
    Copy-Item -LiteralPath ([string]$source.package_directory) `
        -Destination (Assert-SandboxPath $sandboxPayload) -Recurse
}

function Invoke-RejectionCase {
    param(
        [Parameter(Mandatory)][string]$Id,
        [Parameter(Mandatory)][scriptblock]$Mutate
    )
    Reset-SandboxPayload
    & $Mutate
    $accepted = $false
    $message = $null
    try {
        & $builder -OutputRoot $sandboxRoot -SkipBuild | Out-Null
        $accepted = $true
    }
    catch {
        $message = $_.Exception.Message
    }
    if ($accepted) {
        throw "Tampered model package was accepted: $Id"
    }
    $cases.Add([ordered]@{
        id = $Id
        rejected = $true
        error = $message
    })
}

try {
    Reset-SandboxPayload
    $baseline = & $builder -OutputRoot $sandboxRoot -SkipBuild | ConvertFrom-Json
    if (-not $baseline.passed -or -not $baseline.reused) {
        throw 'Untampered sandbox model package did not validate as an immutable reuse.'
    }

    Invoke-RejectionCase -Id 'unexpected_file' -Mutate {
        Set-Content -LiteralPath (Join-Path $sandboxPayload 'unexpected.bin') `
            -Value 'unexpected' -Encoding ascii
    }

    Invoke-RejectionCase -Id 'missing_file' -Mutate {
        Remove-Item -LiteralPath (Assert-SandboxPath (
            Join-Path $sandboxPayload 'licenses\onnxruntime\LICENSE'
        )) -Force
    }

    Invoke-RejectionCase -Id 'policy_manifest_tamper' -Mutate {
        $manifestPath = Join-Path $sandboxPayload 'model-package-manifest.json'
        $manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
        $manifest.runtime.api = 23
        $manifest | ConvertTo-Json -Depth 10 |
            Set-Content -LiteralPath $manifestPath -Encoding utf8
    }

    Invoke-RejectionCase -Id 'file_and_manifest_hash_tamper' -Mutate {
        $target = Join-Path $sandboxPayload 'model\model-card.md'
        Add-Content -LiteralPath $target -Value 'tampered'
        $manifestPath = Join-Path $sandboxPayload 'model-package-manifest.json'
        $manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
        $entry = @($manifest.files | Where-Object path -eq 'model/model-card.md')
        $entry[0].sha256 = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash.ToUpperInvariant()
        $entry[0].bytes = (Get-Item -LiteralPath $target).Length
        $manifest | ConvertTo-Json -Depth 10 |
            Set-Content -LiteralPath $manifestPath -Encoding utf8
    }

    [ordered]@{
        schema_version = 1
        run_id = $runId
        package_payload_id = [string]$source.payload_id
        baseline_reused = $true
        cases = @($cases)
        passed = $cases.Count -eq 4
        completed_utc = [DateTime]::UtcNow.ToString('o')
    } | ConvertTo-Json -Depth 8 |
        Set-Content -LiteralPath (Join-Path $artifactDirectory 'result.json') -Encoding utf8
    Write-Host "M0.5 model package integrity gate passed: $artifactDirectory\result.json"
}
finally {
    if (Test-Path -LiteralPath $sandboxRoot -PathType Container) {
        Remove-Item -LiteralPath (Assert-SandboxPath $sandboxPayload) -Recurse -Force `
            -ErrorAction SilentlyContinue
        if ((Get-ChildItem -LiteralPath $sandboxRoot -Force | Measure-Object).Count -eq 0) {
            Remove-Item -LiteralPath $sandboxRoot -Force
        }
    }
}
