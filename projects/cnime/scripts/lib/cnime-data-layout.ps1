Set-StrictMode -Version Latest

function Resolve-CnimeDataRoot {
    param(
        [Parameter(Mandatory = $true)]
        [string]$ProjectRoot
    )
    $candidate = if ([string]::IsNullOrWhiteSpace($env:CNIME_DATA_ROOT)) {
        Join-Path $ProjectRoot 'data-local'
    }
    else {
        $env:CNIME_DATA_ROOT
    }
    $resolved = [IO.Path]::GetFullPath($candidate)
    $layout = Join-Path $resolved 'layout.json'
    if (-not (Test-Path -LiteralPath $layout -PathType Leaf)) {
        throw "CNIME data root is not initialized: $resolved"
    }
    return $resolved
}

function Resolve-CnimeDataChannel {
    param(
        [Parameter(Mandatory = $true)]
        [string]$ProjectRoot,
        [Parameter(Mandatory = $true)]
        [string]$Channel
    )
    if ($Channel -notmatch '^[A-Za-z0-9][A-Za-z0-9._-]{0,79}$') {
        throw "Invalid CNIME data channel: $Channel"
    }
    $dataRoot = Resolve-CnimeDataRoot -ProjectRoot $ProjectRoot
    $pointerPath = Join-Path $dataRoot "channels\$Channel.json"
    if (-not (Test-Path -LiteralPath $pointerPath -PathType Leaf)) {
        throw "CNIME data channel is missing: $pointerPath"
    }
    $pointer = Get-Content -LiteralPath $pointerPath -Raw | ConvertFrom-Json
    if ($pointer.schema -ne 'cnime-data-channel-v1' -or
        $pointer.channel -ne $Channel) {
        throw "CNIME data channel pointer is invalid: $pointerPath"
    }
    $manifestPath = [IO.Path]::GetFullPath([string]$pointer.asset_manifest)
    if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
        throw "CNIME data channel manifest is missing: $manifestPath"
    }
    $manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
    if ($manifest.schema -ne 'cnime-data-asset-v1' -or
        $manifest.content_id -ne $pointer.content_id) {
        throw "CNIME data channel content identity is invalid: $pointerPath"
    }
    $payload = Join-Path (Split-Path -Parent $manifestPath) 'files'
    if (-not (Test-Path -LiteralPath $payload -PathType Container)) {
        throw "CNIME data channel payload is missing: $payload"
    }
    return [IO.Path]::GetFullPath($payload)
}

function Resolve-CnimeDefaultSource {
    param(
        [Parameter(Mandatory = $true)]
        [string]$ProjectRoot,
        [string]$SourcePath,
        [string]$Channel = 'research-novels-current'
    )
    if (-not [string]::IsNullOrWhiteSpace($SourcePath)) {
        if ([IO.Path]::IsPathRooted($SourcePath)) {
            return [IO.Path]::GetFullPath($SourcePath)
        }
        return [IO.Path]::GetFullPath((Join-Path $ProjectRoot $SourcePath))
    }
    return Resolve-CnimeDataChannel -ProjectRoot $ProjectRoot -Channel $Channel
}
