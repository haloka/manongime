[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$BaseInstallSetPath,
    [string]$OutputRoot = (
        Join-Path $PSScriptRoot '..\artifacts\m0-5\runtime-hotfix-install-sets'
    ),
    [string]$AbbreviationLexiconPath = (
        Join-Path $PSScriptRoot '..\artifacts\abbreviation\abbreviation.lexicon'
    ),
    [string]$StructuredModelPath,
    [string]$StructuredConfigPath,
    [string]$StructuredVocabPath,
    [string]$LexiconPath,
    [string]$LexiconManifestPath,
    [string]$SyntaxFramePath,
    [string]$PrimaryLanguagePath,
    # Directory with primary-neural.onnx and primary-neural-vocab.json.
    [string]$PrimaryNeuralDirectory,
    # Directory with primary-p2c.onnx and primary-p2c-vocab.json (docs/112), and optionally
    # primary-p2c-r2l.onnx (the right-to-left model).
    [string]$PrimaryP2cDirectory,
    [string]$PhrasePlausibilityPath,
    [string]$HostPath,
    [switch]$HostOnly,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\m0-5-install-set.ps1')

$base = Get-CnimeM05ValidatedInstallSet $BaseInstallSetPath
$structuredInputs = @(
    $StructuredModelPath,
    $StructuredConfigPath,
    $StructuredVocabPath
) | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }
if ($structuredInputs.Count -notin @(0, 3)) {
    throw 'Structured model, config, and vocabulary must be supplied together.'
}
$lexiconInputs = @($LexiconPath, $LexiconManifestPath) |
    Where-Object { -not [string]::IsNullOrWhiteSpace($_) }
if ($lexiconInputs.Count -notin @(0, 2)) {
    throw 'Lexicon and lexicon source manifest must be supplied together.'
}
if (-not $SkipBuild) {
    Push-Location $projectRoot
    try {
        if ($HostOnly) {
            cargo build --release --offline -p ime-host-windows
        }
        else {
            cargo build --release --offline `
                -p ime-host-windows `
                -p ime-tip-windows `
                -p cnime-tipctl
        }
        if ($LASTEXITCODE -ne 0) {
            throw 'CNIME runtime hotfix binaries failed to build.'
        }
    }
    finally {
        Pop-Location
    }
}

$hostSource = if ([string]::IsNullOrWhiteSpace($HostPath)) {
    Join-Path $projectRoot 'target\release\ime-host-windows.exe'
} else {
    (Resolve-Path -LiteralPath $HostPath).Path
}
$tipSource = Join-Path $projectRoot 'target\release\ime_tip_windows.dll'
$toolSource = Join-Path $projectRoot 'target\release\cnime-tipctl.exe'
$lexiconTool = Join-Path $projectRoot 'target\release\cnime-lexicon.exe'
$requiredInputs = @($hostSource, $AbbreviationLexiconPath) +
    @($structuredInputs) + @($lexiconInputs)
if (-not [string]::IsNullOrWhiteSpace($SyntaxFramePath)) {
    $requiredInputs += $SyntaxFramePath
}
if (-not [string]::IsNullOrWhiteSpace($PrimaryLanguagePath)) {
    $requiredInputs += $PrimaryLanguagePath
}
if (-not [string]::IsNullOrWhiteSpace($PhrasePlausibilityPath)) {
    $requiredInputs += $PhrasePlausibilityPath
}
$primaryNeuralInputs = @()
if (-not [string]::IsNullOrWhiteSpace($PrimaryNeuralDirectory)) {
    $primaryNeuralInputs = @(
        (Join-Path $PrimaryNeuralDirectory 'primary-neural.onnx'),
        (Join-Path $PrimaryNeuralDirectory 'primary-neural-vocab.json')
    )
    $requiredInputs += $primaryNeuralInputs
}
$primaryP2cInputs = @()
if (-not [string]::IsNullOrWhiteSpace($PrimaryP2cDirectory)) {
    $primaryP2cInputs = @(
        (Join-Path $PrimaryP2cDirectory 'primary-p2c.onnx'),
        (Join-Path $PrimaryP2cDirectory 'primary-p2c-vocab.json')
    )
    $p2cReverse = Join-Path $PrimaryP2cDirectory 'primary-p2c-r2l.onnx'
    if (Test-Path -LiteralPath $p2cReverse -PathType Leaf) { $primaryP2cInputs += $p2cReverse }
    $requiredInputs += $primaryP2cInputs
}
if (-not $HostOnly) {
    $requiredInputs += @($tipSource, $toolSource)
}
foreach ($required in $requiredInputs) {
    if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
        throw "Missing runtime hotfix input: $required"
    }
}
if ($lexiconInputs.Count -eq 2) {
    & $lexiconTool inspect --model $LexiconPath | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw 'Runtime hotfix lexicon failed validation.'
    }
    $lexiconManifest = Get-Content -LiteralPath $LexiconManifestPath -Raw | ConvertFrom-Json
    if (-not (Test-CnimeLexiconSourceManifest $lexiconManifest $LexiconPath)) {
        throw 'Runtime hotfix lexicon source manifest does not match the lexicon.'
    }
}

$outputRootFull = [IO.Path]::GetFullPath($OutputRoot)
New-Item -ItemType Directory -Path $outputRootFull -Force | Out-Null
$staging = Join-Path $outputRootFull (
    '.runtime-hotfix-staging-' + [Guid]::NewGuid().ToString('N')
)
$destination = $null
try {
    Copy-CnimeM05InstallSet $base $staging
    $stagedHost = Join-Path $staging 'model-runtime\ime-host-windows.exe'
    $stagedAbbreviationLexicon = Join-Path $staging 'abbreviation.lexicon'
    $stagedTip = Join-Path $staging 'ime_tip_windows.dll'
    $stagedTool = Join-Path $staging 'cnime-tipctl.exe'
    $stagedStructuredRoot = Join-Path $staging 'model-runtime\structured'
    Copy-Item -LiteralPath $hostSource -Destination $stagedHost -Force
    Copy-Item -LiteralPath $AbbreviationLexiconPath `
        -Destination $stagedAbbreviationLexicon -Force
    if (-not [string]::IsNullOrWhiteSpace($SyntaxFramePath)) {
        Copy-Item -LiteralPath $SyntaxFramePath `
            -Destination (Join-Path $staging 'model-runtime\quantity-syntax.json') -Force
    }
    if (-not [string]::IsNullOrWhiteSpace($PrimaryLanguagePath)) {
        Copy-Item -LiteralPath $PrimaryLanguagePath `
            -Destination (Join-Path $staging 'model-runtime\primary-language.bin') -Force
    }
    if (-not [string]::IsNullOrWhiteSpace($PhrasePlausibilityPath)) {
        Copy-Item -LiteralPath $PhrasePlausibilityPath `
            -Destination (Join-Path $staging 'model-runtime\phrase-plausibility.onnx') -Force
    }
    foreach ($source in $primaryNeuralInputs + $primaryP2cInputs) {
        Copy-Item -LiteralPath $source `
            -Destination (Join-Path $staging 'model-runtime') -Force
    }
    # A P2C directory without the right-to-left model replaces the base set's one, if any.
    $stagedReverse = Join-Path $staging 'model-runtime\primary-p2c-r2l.onnx'
    if ($primaryP2cInputs.Count -eq 2 -and (Test-Path -LiteralPath $stagedReverse)) {
        Remove-Item -LiteralPath $stagedReverse -Force -Confirm:$false
    }
    if (-not $HostOnly) {
        Copy-Item -LiteralPath $tipSource -Destination $stagedTip -Force
        Copy-Item -LiteralPath $toolSource -Destination $stagedTool -Force
    }
    if ($structuredInputs.Count -eq 3) {
        New-Item -ItemType Directory -Path $stagedStructuredRoot -Force | Out-Null
        Copy-Item -LiteralPath $StructuredModelPath `
            -Destination (Join-Path $stagedStructuredRoot 'ranker.int8.onnx') -Force
        Copy-Item -LiteralPath $StructuredConfigPath `
            -Destination (Join-Path $stagedStructuredRoot 'config.json') -Force
        Copy-Item -LiteralPath $StructuredVocabPath `
            -Destination (Join-Path $stagedStructuredRoot 'vocab.json') -Force
    }
    if ($lexiconInputs.Count -eq 2) {
        Copy-Item -LiteralPath $LexiconPath `
            -Destination (Join-Path $staging 'system.lexicon') -Force
        Copy-Item -LiteralPath $LexiconManifestPath `
            -Destination (Join-Path $staging 'lexicon-source-manifest.json') -Force
    }

    $modelManifestPath = Join-Path (
        $staging
    ) 'model-runtime\model-package-manifest.json'
    $modelManifest = Get-Content -LiteralPath $modelManifestPath -Raw |
        ConvertFrom-Json
    $modelManifest.product = '当码农想要个输入法 engineering'
    $modelManifest.model | Add-Member -Force `
        -NotePropertyName product_ranking_enabled -NotePropertyValue $false
    $hostEntry = @(
        $modelManifest.files | Where-Object path -eq 'ime-host-windows.exe'
    )
    if ($hostEntry.Count -ne 1) {
        throw 'Nested model manifest has no unique host entry.'
    }
    $hostEntry[0].bytes = (Get-Item -LiteralPath $stagedHost).Length
    $hostEntry[0].sha256 = Get-CnimeM05FileSha256 $stagedHost
    $modelManifest.compatibility.ipc_minor_max = 10
    $modelManifest.launch | Add-Member -Force -NotePropertyName supervisor -NotePropertyValue 'backoff-circuit-v1'
    $modelManifest.launch | Add-Member -Force -NotePropertyName pipe_instance_limit -NotePropertyValue 'unlimited'
    $modelManifest.launch | Add-Member -Force -NotePropertyName connection_model -NotePropertyValue 'shared-per-tip-process'
    $modelManifest.launch.PSObject.Properties.Remove('max_clients')
    $modelManifest.launch.arguments = @(
        '--supervise', 'true',
        '--persistent', 'true',
        '--io-timeout-ms', '500',
        '--engine-current', '<install-root>/engine-current.json'
    )
    $modelManifest.management | Add-Member -Force -NotePropertyName input_config -NotePropertyValue $true
    $modelManifest.management | Add-Member -Force -NotePropertyName preferences_schema -NotePropertyValue 1
    $modelManifest.management | Add-Member -Force -NotePropertyName frontend_status -NotePropertyValue $true

    $modelHashes = @{}
    foreach ($file in @($modelManifest.files)) {
        $modelHashes[[string]$file.path] = [string]$file.sha256
    }
    $policy =
        'cnime-m0-5-model-payload-v1|supervisor=backoff-circuit-v1|' +
        'persistent=true|pipe-instances=unlimited|connection=shared-per-tip-process|ipc=1.0-1.10|rank=1|input-config=1|frontend-status=1|sensitive-base-decode=1|' +
        'graceful-shutdown=1|control-endpoint=1|' +
        'engine-current=1'
    $modelManifest.payload_id = Get-CnimeM05TextSha256 (@(
        $policy,
        $modelHashes['ime-host-windows.exe'],
        $modelHashes['onnxruntime.dll'],
        $modelHashes['licenses/onnxruntime/LICENSE'],
        $modelHashes['licenses/onnxruntime/ThirdPartyNotices.txt'],
        $modelHashes['model/ranker.int8.onnx'],
        $modelHashes['model/config.json'],
        $modelHashes['model/vocab.json'],
        $modelHashes['model/model-card.md']
    ) -join "`n")
    $modelManifest.created_utc = [DateTime]::UtcNow.ToString('o')
    $modelManifest | ConvertTo-Json -Depth 12 |
        Set-Content -LiteralPath $modelManifestPath -Encoding utf8

    $manifestPath = Join-Path $staging 'install-set-manifest.json'
    $manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
    if (-not (Test-Path -LiteralPath $stagedReverse)) {
        $manifest.files = @($manifest.files | Where-Object path -ne $script:CnimeM05PrimaryP2cReverseInstallSetFile)
    }
    $manifest.product = '当码农想要个输入法 engineering'
    $manifest.model_payload_id = [string]$modelManifest.payload_id
    $settingsSource = Join-Path $projectRoot 'target\release\cnime-settings.exe'
    if (-not (Test-Path -LiteralPath $settingsSource -PathType Leaf)) { throw 'Build cnime-settings before packaging the native settings window.' }
    $settingsTarget = Join-Path $staging 'cnime-settings.exe'
    Copy-Item -LiteralPath $settingsSource -Destination $settingsTarget -Force
    $settingsEntry = @($manifest.files | Where-Object path -eq 'cnime-settings.exe')
    if ($settingsEntry.Count -gt 1) { throw 'Duplicate settings launcher entry.' }
    $settingsIdentity = [pscustomobject]@{path='cnime-settings.exe';bytes=(Get-Item -LiteralPath $settingsTarget).Length;sha256=Get-CnimeM05FileSha256 $settingsTarget}
    if ($settingsEntry.Count -eq 0) { $manifest.files += $settingsIdentity }
    else { $settingsEntry[0].bytes=$settingsIdentity.bytes; $settingsEntry[0].sha256=$settingsIdentity.sha256 }
    if (-not $HostOnly) {
        foreach ($notice in @(
            @{ source = 'docs/licenses/Apache-2.0.txt'; path = 'licenses/opencc/LICENSE.txt' },
            @{ source = 'docs/licenses/OpenCC-NOTICE.txt'; path = 'licenses/opencc/NOTICE.txt' }
        )) {
            $full = Join-Path $staging $notice.path
            New-Item -ItemType Directory -Force -Path (Split-Path -Parent $full) | Out-Null
            Copy-Item -LiteralPath (Join-Path $projectRoot $notice.source) -Destination $full -Force
            $entry = @($manifest.files | Where-Object path -eq $notice.path)
            if ($entry.Count -gt 1) { throw "Duplicate license entry: $($notice.path)" }
            $identity = [pscustomobject][ordered]@{
                path = $notice.path
                bytes = (Get-Item -LiteralPath $full).Length
                sha256 = Get-CnimeM05FileSha256 $full
            }
            if ($entry.Count -eq 0) { $manifest.files += $identity }
            else { $entry[0].bytes = $identity.bytes; $entry[0].sha256 = $identity.sha256 }
        }
    }
    if (-not [string]::IsNullOrWhiteSpace($SyntaxFramePath)) {
        $relative = 'model-runtime/quantity-syntax.json'
        $full = Join-Path $staging $relative
        $entry = @($manifest.files | Where-Object path -eq $relative)
        if ($entry.Count -gt 1) { throw 'Duplicate quantity syntax asset.' }
        $identity = [pscustomobject][ordered]@{
            path = $relative
            bytes = (Get-Item -LiteralPath $full).Length
            sha256 = Get-CnimeM05FileSha256 $full
        }
        if ($entry.Count -eq 0) { $manifest.files += $identity }
        else { $entry[0].bytes = $identity.bytes; $entry[0].sha256 = $identity.sha256 }
    }
    if (-not [string]::IsNullOrWhiteSpace($PrimaryLanguagePath)) {
        $relative = 'model-runtime/primary-language.bin'
        $full = Join-Path $staging $relative
        $entry = @($manifest.files | Where-Object path -eq $relative)
        if ($entry.Count -gt 1) { throw 'Duplicate primary language asset.' }
        $identity = [pscustomobject][ordered]@{
            path = $relative
            bytes = (Get-Item -LiteralPath $full).Length
            sha256 = Get-CnimeM05FileSha256 $full
        }
        if ($entry.Count -eq 0) { $manifest.files += $identity }
        else { $entry[0].bytes = $identity.bytes; $entry[0].sha256 = $identity.sha256 }
    }
    $neuralAssets = @()
    if ($primaryNeuralInputs.Count -ne 0) { $neuralAssets += $script:CnimeM05PrimaryNeuralInstallSetFiles }
    if ($primaryP2cInputs.Count -ne 0) { $neuralAssets += $script:CnimeM05PrimaryP2cInstallSetFiles }
    if ($primaryP2cInputs.Count -eq 3) { $neuralAssets += $script:CnimeM05PrimaryP2cReverseInstallSetFile }
    if (-not [string]::IsNullOrWhiteSpace($PhrasePlausibilityPath)) { $neuralAssets += $script:CnimeM05PhrasePlausibilityInstallSetFile }
    if ($neuralAssets.Count -ne 0) {
        foreach ($relative in $neuralAssets) {
            $full = Join-Path $staging $relative.Replace('/', '\')
            $entry = @($manifest.files | Where-Object path -eq $relative)
            if ($entry.Count -gt 1) { throw "Duplicate neural language asset: $relative" }
            $identity = [pscustomobject][ordered]@{
                path = $relative
                bytes = (Get-Item -LiteralPath $full).Length
                sha256 = Get-CnimeM05FileSha256 $full
            }
            if ($entry.Count -eq 0) { $manifest.files += $identity }
            else { $entry[0].bytes = $identity.bytes; $entry[0].sha256 = $identity.sha256 }
        }
    }
    # Public executables use the product name; the internal ABI names remain for old manifests.
    $publicAliases = @{
        'MaNongIme.exe' = 'cnime-settings.exe'
        'MaNongImeControl.exe' = 'cnime-tipctl.exe'
        'MaNongImeTip.dll' = 'ime_tip_windows.dll'
        'model-runtime/MaNongImeHost.exe' = 'model-runtime/ime-host-windows.exe'
    }
    foreach ($alias in $publicAliases.Keys) {
        $source = Join-Path $staging $publicAliases[$alias]
        $target = Join-Path $staging $alias
        Copy-Item -LiteralPath $source -Destination $target -Force
        $manifest.files = @($manifest.files | Where-Object path -ne $alias)
        $manifest.files += [pscustomobject]@{ path=$alias; bytes=(Get-Item -LiteralPath $target).Length; sha256=Get-CnimeM05FileSha256 $target }
    }
    $updatedOuterFiles = @(
        'model-runtime/ime-host-windows.exe',
        'model-runtime/model-package-manifest.json',
        'abbreviation.lexicon'
    )
    $abbreviationEntry = @(
        $manifest.files | Where-Object path -eq 'abbreviation.lexicon'
    )
    if ($abbreviationEntry.Count -eq 0) {
        $manifest.files += [pscustomobject][ordered]@{
            path = 'abbreviation.lexicon'
            bytes = (Get-Item -LiteralPath $stagedAbbreviationLexicon).Length
            sha256 = Get-CnimeM05FileSha256 $stagedAbbreviationLexicon
        }
    }
    elseif ($abbreviationEntry.Count -ne 1) {
        throw 'Outer manifest has no unique abbreviation lexicon entry.'
    }
    if (-not $HostOnly) {
        $updatedOuterFiles = @(
            'ime_tip_windows.dll',
            'cnime-tipctl.exe'
        ) + $updatedOuterFiles
    }
    if ($structuredInputs.Count -eq 3) {
        foreach ($relative in $script:CnimeM05StructuredShadowInstallSetFiles) {
            $entry = @($manifest.files | Where-Object path -eq $relative)
            $full = Join-Path $staging $relative.Replace('/', '\')
            if ($entry.Count -eq 0) {
                $manifest.files += [pscustomobject][ordered]@{
                    path = $relative
                    bytes = (Get-Item -LiteralPath $full).Length
                    sha256 = Get-CnimeM05FileSha256 $full
                }
            }
            elseif ($entry.Count -eq 1) {
                $entry[0].bytes = (Get-Item -LiteralPath $full).Length
                $entry[0].sha256 = Get-CnimeM05FileSha256 $full
            }
            else {
                throw "Outer manifest has no unique structured shadow entry: $relative"
            }
        }
    }
    if ($lexiconInputs.Count -eq 2) {
        $updatedOuterFiles += @('system.lexicon', 'lexicon-source-manifest.json')
    }
    foreach ($relative in $updatedOuterFiles) {
        $entry = @($manifest.files | Where-Object path -eq $relative)
        if ($entry.Count -ne 1) {
            throw "Outer manifest has no unique entry: $relative"
        }
        $full = Join-Path $staging $relative.Replace('/', '\')
        $entry[0].bytes = (Get-Item -LiteralPath $full).Length
        $entry[0].sha256 = Get-CnimeM05FileSha256 $full
    }
    $manifest.payload_id = Get-CnimeM05InstallSetPayloadId `
        -ModelPayloadId ([string]$manifest.model_payload_id) `
        -Files @($manifest.files)
    $manifest.created_utc = [DateTime]::UtcNow.ToString('o')
    $manifest | ConvertTo-Json -Depth 12 |
        Set-Content -LiteralPath $manifestPath -Encoding utf8

    Get-CnimeM05ValidatedInstallSet $staging | Out-Null
    $destination = Join-Path $outputRootFull ([string]$manifest.payload_id)
    if (Test-Path -LiteralPath $destination -PathType Container) {
        Get-CnimeM05ValidatedInstallSet $destination | Out-Null
    }
    else {
        Move-Item -LiteralPath $staging -Destination $destination
        $staging = $null
    }
}
finally {
    if ($null -ne $staging -and
        (Test-Path -LiteralPath $staging -PathType Container)) {
        $resolved = [IO.Path]::GetFullPath($staging)
        $prefix = $outputRootFull.TrimEnd('\') + '\'
        if (-not $resolved.StartsWith(
            $prefix,
            [StringComparison]::OrdinalIgnoreCase
        )) {
            throw "Refusing to clean runtime hotfix staging outside root: $resolved"
        }
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}

$validated = Get-CnimeM05ValidatedInstallSet $destination
[ordered]@{
    schema = 'cnime-runtime-hotfix-install-set-v1'
    status = 'passed'
    host_only = [bool]$HostOnly
    base_payload_id = [string]$base.payload_id
    payload_id = [string]$validated.payload_id
    model_payload_id = [string]$validated.model_payload_id
    package_directory = [string]$validated.root
    host_sha256 = Get-CnimeM05FileSha256 $validated.model_host
    tip_sha256 = Get-CnimeM05FileSha256 $validated.tip
    tool_sha256 = Get-CnimeM05FileSha256 $validated.tool
    structured_shadow = $null -ne $validated.structured_shadow
    quantity_syntax = $null -ne $validated.quantity_syntax
    primary_language = $null -ne $validated.primary_language
    primary_neural = $null -ne $validated.primary_neural
    primary_p2c = $null -ne $validated.primary_p2c
    lexicon_updated = $lexiconInputs.Count -eq 2
} | ConvertTo-Json -Depth 5
