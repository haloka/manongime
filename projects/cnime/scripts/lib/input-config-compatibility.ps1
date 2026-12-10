# The older Host rejects unknown JSON fields. Downgrade only after its writer has
# stopped; retain a byte-exact rollback copy and a sidecar for the next upgrade.
function Write-CnimeAtomicConfiguration([string]$Path, [byte[]]$Bytes) {
    $temporary = $Path + '.new-' + [Guid]::NewGuid().ToString('N')
    try {
        [IO.File]::WriteAllBytes($temporary, $Bytes)
        if ([IO.File]::Exists($Path)) { [IO.File]::Replace($temporary, $Path, [NullString]::Value) }
        else { [IO.File]::Move($temporary, $Path) }
    }
    finally { if ([IO.File]::Exists($temporary)) { [IO.File]::Delete($temporary) } }
}

function Convert-CnimeConfigurationForPreviousHost(
    [string]$Path, [bool]$SupportsPreferences, [int]$ProtocolMinor
) {
    if (-not [IO.File]::Exists($Path)) { return $null }
    $original = [IO.File]::ReadAllBytes($Path)
    $document = [Text.Encoding]::UTF8.GetString($original) | ConvertFrom-Json -AsHashtable
    $changed = $false
    if (-not $SupportsPreferences -and $document.ContainsKey('preferences')) {
        $document.Remove('preferences') | Out-Null
        $changed = $true
    }
    if ($ProtocolMinor -lt 10 -and $document.ContainsKey('traditional')) {
        $document.Remove('traditional') | Out-Null
        $changed = $true
    }
    if (-not $changed) { return $null }
    $backup = $Path + '.before-rollback-' + [Guid]::NewGuid().ToString('N') + '.json'
    [IO.File]::WriteAllBytes($backup, $original)
    # A missing preferences member must not replace a more complete saved copy.
    if (([Text.Encoding]::UTF8.GetString($original) | ConvertFrom-Json -AsHashtable).ContainsKey('preferences')) {
        Write-CnimeAtomicConfiguration ([IO.Path]::ChangeExtension($Path, 'saved-preferences.json')) $original
    }
    $document.revision = [uint64]$document.revision + 1
    $bytes = [Text.UTF8Encoding]::new($false).GetBytes(($document | ConvertTo-Json -Depth 20) + "`n")
    Write-CnimeAtomicConfiguration $Path $bytes
    return [pscustomobject]@{ path = $Path; backup = $backup; converted = $true }
}

function Restore-CnimeConfigurationAfterFailedRollback([object]$Receipt) {
    if ($null -ne $Receipt) {
        Write-CnimeAtomicConfiguration $Receipt.path ([IO.File]::ReadAllBytes($Receipt.backup))
    }
}
