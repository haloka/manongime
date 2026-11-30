[CmdletBinding()]
param(
    [string]$ArtifactRoot = (Join-Path $PSScriptRoot '..\artifacts\m0-5')
)

$ErrorActionPreference = 'Stop'
$runId = [DateTime]::Now.ToString('yyyyMMdd-HHmmss') + '-install-set-integrity'
$artifactDirectory = Join-Path ([IO.Path]::GetFullPath($ArtifactRoot)) $runId
$sandboxRoot = Join-Path $artifactDirectory 'sandbox'
New-Item -ItemType Directory -Path $sandboxRoot -Force | Out-Null

$builder = Join-Path $PSScriptRoot 'build-m0-5-install-set.ps1'
$source = & $builder -SkipBuild | ConvertFrom-Json
$sandboxPayload = Join-Path $sandboxRoot ([string]$source.payload_id)
$cases = [System.Collections.Generic.List[object]]::new()

function Get-TextSha256([string]$Value) {
    $algorithm = [Security.Cryptography.SHA256]::Create()
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes($Value)
        return -join ($algorithm.ComputeHash($bytes) | ForEach-Object { $_.ToString('X2') })
    }
    finally {
        $algorithm.Dispose()
    }
}

function Assert-SandboxPath([string]$Path) {
    $root = [IO.Path]::GetFullPath($sandboxRoot).TrimEnd('\') + '\'
    $full = [IO.Path]::GetFullPath($Path)
    if (-not $full.StartsWith($root, [StringComparison]::OrdinalIgnoreCase)) {
        throw "Refusing to mutate outside install-set sandbox: $full"
    }
    return $full
}

function Reset-Sandbox {
    if (Test-Path -LiteralPath $sandboxPayload -PathType Container) {
        Remove-Item -LiteralPath (Assert-SandboxPath $sandboxPayload) -Recurse -Force
    }
    Copy-Item -LiteralPath ([string]$source.package_directory) `
        -Destination (Assert-SandboxPath $sandboxPayload) -Recurse
}

function Assert-Rejected([string]$Id, [scriptblock]$Mutation) {
    Reset-Sandbox
    & $Mutation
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
        throw "Tampered M0.5 install set was accepted: $Id"
    }
    $cases.Add([ordered]@{
        id = $Id
        rejected = $true
        error = $message
    })
}

try {
    $sourceManifest = Get-Content -LiteralPath ([string]$source.manifest) -Raw |
        ConvertFrom-Json
    $identityLines = [System.Collections.Generic.List[string]]::new()
    $identityLines.Add('cnime-m0-5-install-set-v1')
    $identityLines.Add("model-payload=$($sourceManifest.model_payload_id)")
    foreach ($file in @($sourceManifest.files | Sort-Object path)) {
        $identityLines.Add("$($file.path)|$($file.bytes)|$($file.sha256)")
    }
    $contentAddress = Get-TextSha256 ($identityLines -join "`n")
    if ($contentAddress -ne [string]$source.payload_id) {
        throw 'Install-set payload ID does not cover every manifest file.'
    }

    Reset-Sandbox
    $baseline = & $builder -OutputRoot $sandboxRoot -SkipBuild | ConvertFrom-Json
    if (-not $baseline.passed -or -not $baseline.reused) {
        throw 'Untampered install-set sandbox did not pass immutable reuse validation.'
    }

    Assert-Rejected 'unexpected_file' {
        Set-Content -LiteralPath (Join-Path $sandboxPayload 'extra.bin') `
            -Value 'unexpected' -Encoding ascii
    }
    Assert-Rejected 'missing_model_runtime' {
        Remove-Item -LiteralPath (Assert-SandboxPath (
            Join-Path $sandboxPayload 'model-runtime\onnxruntime.dll'
        )) -Force
    }
    Assert-Rejected 'file_and_manifest_hash_tamper' {
        $target = Join-Path $sandboxPayload 'system.lexicon'
        $stream = [IO.File]::Open($target, [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite)
        try {
            $stream.Position = 0
            $first = $stream.ReadByte()
            $stream.Position = 0
            $stream.WriteByte(($first -bxor 0xFF) -band 0xFF)
        }
        finally {
            $stream.Dispose()
        }
        $manifestPath = Join-Path $sandboxPayload 'install-set-manifest.json'
        $manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
        $entry = @($manifest.files | Where-Object path -eq 'system.lexicon')
        $entry[0].sha256 = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash.ToUpperInvariant()
        $manifest | ConvertTo-Json -Depth 10 |
            Set-Content -LiteralPath $manifestPath -Encoding utf8
    }

    [ordered]@{
        schema_version = 1
        run_id = $runId
        install_set_payload_id = [string]$source.payload_id
        model_payload_id = [string]$source.model_payload_id
        cases = @($cases)
        passed = $cases.Count -eq 3
        completed_utc = [DateTime]::UtcNow.ToString('o')
    } | ConvertTo-Json -Depth 8 |
        Set-Content -LiteralPath (Join-Path $artifactDirectory 'result.json') -Encoding utf8
    Write-Host "M0.5 install-set integrity gate passed: $artifactDirectory\result.json"
}
finally {
    if (Test-Path -LiteralPath $sandboxPayload -PathType Container) {
        Remove-Item -LiteralPath (Assert-SandboxPath $sandboxPayload) -Recurse -Force
    }
    if ((Test-Path -LiteralPath $sandboxRoot -PathType Container) -and
        (Get-ChildItem -LiteralPath $sandboxRoot -Force | Measure-Object).Count -eq 0) {
        Remove-Item -LiteralPath $sandboxRoot -Force
    }
}
