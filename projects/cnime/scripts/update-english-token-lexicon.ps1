[CmdletBinding()]
param(
    [string]$CoreDictionaryPath,
    [string]$ExtendedDictionaryPath,
    [string]$UpstreamCommit,
    [string]$PolicyPath = (Join-Path $PSScriptRoot '..\assets\lexicon\cnime-english-token-policy.tsv'),
    [string]$OutputPath = (Join-Path $PSScriptRoot '..\assets\lexicon\cnime-english-tokens.tsv'),
    [string]$ManifestPath = (Join-Path $PSScriptRoot '..\assets\lexicon\cnime-english-tokens.manifest.json')
)

$ErrorActionPreference = 'Stop'
$sourceRepository = 'https://github.com/iDvel/rime-ice'
$coreRelative = 'en_dicts/en.dict.yaml'
$extendedRelative = 'en_dicts/en_ext.dict.yaml'
$temporaryRoot = $null

function Get-CnimeEnglishTokenSha256([string]$Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash
}

function Get-CnimeRimeDictionaryRows(
    [string]$Path,
    [string]$SourceTier,
    [hashtable]$Policy
) {
    $rows = [Collections.Generic.List[object]]::new()
    foreach ($line in Get-Content -LiteralPath $Path) {
        if ([string]::IsNullOrWhiteSpace($line) -or
            $line.StartsWith('#') -or
            $line -in @('---', '...') -or
            $line -match '^(name|version|sort):') {
            continue
        }
        $fields = $line -split "`t"
        if ($fields.Count -lt 2) {
            continue
        }
        $surface = $fields[0].Trim()
        $code = $fields[1].Trim()
        if ($code -notmatch '^[A-Za-z]{2,32}$' -or
            $surface -notmatch '^[A-Za-z][A-Za-z0-9._+-]{1,47}$') {
            continue
        }
        $key = $code.ToLowerInvariant()
        $policyKey = "$key`0$surface"
        $policyPriority = if ($Policy.ContainsKey($policyKey)) {
            [int]$Policy[$policyKey]
        }
        elseif ($Policy.ContainsKey($key)) {
            [int]$Policy[$key]
        }
        else {
            0
        }
        $isUpperAcronym = $surface -cmatch '^[A-Z]{2,8}$'
        $priority = if ($policyPriority -gt 0) {
            $policyPriority
        }
        elseif ($SourceTier -eq 'extended' -and $isUpperAcronym) {
            78
        }
        elseif ($SourceTier -eq 'extended') {
            64
        }
        elseif ($isUpperAcronym) {
            70
        }
        else {
            30
        }
        $tier = if ($policyPriority -gt 0) {
            'strong'
        }
        elseif ($SourceTier -eq 'extended' -or $isUpperAcronym -or $surface -cmatch '[A-Z].*[a-z]|[a-z].*[A-Z]') {
            'technical'
        }
        else {
            'core'
        }
        $rows.Add([pscustomobject]@{
            key = $key
            surface = $surface
            tier = $tier
            priority = $priority
            source = $SourceTier
        })
    }
    return $rows
}

try {
    if ([string]::IsNullOrWhiteSpace($CoreDictionaryPath) -or
        [string]::IsNullOrWhiteSpace($ExtendedDictionaryPath)) {
        if ([string]::IsNullOrWhiteSpace($UpstreamCommit) -or
            $UpstreamCommit -notmatch '^[0-9a-fA-F]{40}$') {
            throw 'Downloading dictionaries requires a pinned 40-character UpstreamCommit.'
        }
        $temporaryRoot = Join-Path ([IO.Path]::GetTempPath()) (
            'cnime-english-token-update-' + [Guid]::NewGuid().ToString('N')
        )
        New-Item -ItemType Directory -Path $temporaryRoot -Force | Out-Null
        $CoreDictionaryPath = Join-Path $temporaryRoot 'en.dict.yaml'
        $ExtendedDictionaryPath = Join-Path $temporaryRoot 'en_ext.dict.yaml'
        Invoke-WebRequest `
            -Uri "https://raw.githubusercontent.com/iDvel/rime-ice/$UpstreamCommit/$coreRelative" `
            -OutFile $CoreDictionaryPath
        Invoke-WebRequest `
            -Uri "https://raw.githubusercontent.com/iDvel/rime-ice/$UpstreamCommit/$extendedRelative" `
            -OutFile $ExtendedDictionaryPath
    }
    $core = (Resolve-Path -LiteralPath $CoreDictionaryPath).Path
    $extended = (Resolve-Path -LiteralPath $ExtendedDictionaryPath).Path
    $policyFile = (Resolve-Path -LiteralPath $PolicyPath).Path
    if ([string]::IsNullOrWhiteSpace($UpstreamCommit)) {
        throw 'UpstreamCommit is required for provenance.'
    }

    $policy = @{}
    foreach ($line in Get-Content -LiteralPath $policyFile) {
        if ([string]::IsNullOrWhiteSpace($line) -or $line.StartsWith('#')) {
            continue
        }
        $fields = $line -split "`t"
        if ($fields.Count -ne 3 -or $fields[0] -notmatch '^[a-z]{2,32}$') {
            throw "Invalid English token policy row: $line"
        }
        $policy[$fields[0]] = [int]$fields[2]
        $policy["$($fields[0])`0$($fields[1])"] = [int]$fields[2]
    }

    $allRows = [Collections.Generic.List[object]]::new()
    $allRows.AddRange(@(Get-CnimeRimeDictionaryRows $core 'core' $policy))
    $allRows.AddRange(@(Get-CnimeRimeDictionaryRows $extended 'extended' $policy))
    foreach ($line in Get-Content -LiteralPath $policyFile) {
        if ([string]::IsNullOrWhiteSpace($line) -or $line.StartsWith('#')) {
            continue
        }
        $fields = $line -split "`t"
        $allRows.Add([pscustomobject]@{
            key = $fields[0]
            surface = $fields[1]
            tier = 'strong'
            priority = [int]$fields[2]
            source = 'policy'
        })
    }

    $deduplicated = @($allRows |
        Group-Object key, surface |
        ForEach-Object {
            $_.Group |
                Sort-Object @{Expression='priority'; Descending=$true}, @{Expression='source'; Descending=$true} |
                Select-Object -First 1
        } |
        Sort-Object key, @{Expression='priority'; Descending=$true}, surface)
    $outputFull = [IO.Path]::GetFullPath($OutputPath)
    $manifestFull = [IO.Path]::GetFullPath($ManifestPath)
    New-Item -ItemType Directory -Path ([IO.Path]::GetDirectoryName($outputFull)) -Force | Out-Null
    $lines = [Collections.Generic.List[string]]::new()
    $lines.Add('# cnime-english-token-lexicon-v1')
    $lines.Add('# key<TAB>surface<TAB>tier<TAB>priority<TAB>source')
    foreach ($row in $deduplicated) {
        $lines.Add("$($row.key)`t$($row.surface)`t$($row.tier)`t$($row.priority)`t$($row.source)")
    }
    $utf8NoBom = [Text.UTF8Encoding]::new($false)
    [IO.File]::WriteAllText($outputFull, ($lines -join "`n") + "`n", $utf8NoBom)

    $manifest = [ordered]@{
        schema = 'cnime-english-token-source-v1'
        generated_utc = [DateTime]::UtcNow.ToString('o')
        upstream_repository = $sourceRepository
        upstream_commit = $UpstreamCommit.ToLowerInvariant()
        sources = @(
            [ordered]@{
                path = $coreRelative
                sha256 = Get-CnimeEnglishTokenSha256 $core
            },
            [ordered]@{
                path = $extendedRelative
                sha256 = Get-CnimeEnglishTokenSha256 $extended
            }
        )
        policy = [ordered]@{
            path = 'assets/lexicon/cnime-english-token-policy.tsv'
            sha256 = Get-CnimeEnglishTokenSha256 $policyFile
        }
        output = [ordered]@{
            path = 'assets/lexicon/cnime-english-tokens.tsv'
            rows = $deduplicated.Count
            sha256 = Get-CnimeEnglishTokenSha256 $outputFull
        }
    }
    $manifestJson = ($manifest | ConvertTo-Json -Depth 8).Replace("`r`n", "`n") + "`n"
    [IO.File]::WriteAllText($manifestFull, $manifestJson, $utf8NoBom)
    [pscustomobject]@{
        status = 'passed'
        rows = $deduplicated.Count
        strong = @($deduplicated | Where-Object tier -eq 'strong').Count
        technical = @($deduplicated | Where-Object tier -eq 'technical').Count
        core = @($deduplicated | Where-Object tier -eq 'core').Count
        output = $outputFull
        manifest = $manifestFull
    } | ConvertTo-Json -Depth 4
}
finally {
    if ($null -ne $temporaryRoot -and (Test-Path -LiteralPath $temporaryRoot -PathType Container)) {
        $resolvedTemporary = (Resolve-Path -LiteralPath $temporaryRoot).Path
        $expectedPrefix = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\') + '\'
        if (-not $resolvedTemporary.StartsWith($expectedPrefix, [StringComparison]::OrdinalIgnoreCase)) {
            throw "Refusing to clean English-token staging outside TEMP: $resolvedTemporary"
        }
        Remove-Item -LiteralPath $resolvedTemporary -Recurse -Force
    }
}
