[CmdletBinding()]
param(
    [string]$InstallRoot = (Join-Path $env:ProgramFiles 'MaNongIme'),
    [switch]$SkipBuild,
    [switch]$SkipStartNow,
    [switch]$NoElevationPrompt
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\cnime-data-layout.ps1')
. (Join-Path $PSScriptRoot 'lib\m0-5-install-set.ps1')
. (Join-Path $PSScriptRoot 'lib\m0-7-engine-current.ps1')

$resultPath = Join-Path $projectRoot 'artifacts\m0-5\update-latest-last.json'

function Write-CnimeLatestUpdateResult([object]$Value) {
    $parent = Split-Path -Parent $resultPath
    New-Item -ItemType Directory -Path $parent -Force | Out-Null
    $temporary = Join-Path $parent (
        '.update-latest-last.tmp-' + [Guid]::NewGuid().ToString('N')
    )
    try {
        $Value | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath $temporary -Encoding utf8
        Move-Item -LiteralPath $temporary -Destination $resultPath -Force
        $temporary = $null
    }
    finally {
        if ($null -ne $temporary -and
            (Test-Path -LiteralPath $temporary -PathType Leaf)) {
            Remove-Item -LiteralPath $temporary -Force
        }
    }
}

function Read-CnimeInstallState([string]$Root) {
    $path = Join-Path $Root 'install-state.json'
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        return $null
    }
    return Get-Content -LiteralPath $path -Raw | ConvertFrom-Json
}

$InstallRoot = [IO.Path]::GetFullPath($InstallRoot).TrimEnd('\')
$stateBefore = Read-CnimeInstallState $InstallRoot
$startedAt = [DateTime]::UtcNow
$base = $null
$pipeline = $null
$candidatePointer = $null
$candidateSet = $null

try {
    $baseArguments = @{}
    if ($SkipBuild) {
        $baseArguments.SkipBuild = $true
    }
    $base = & (Join-Path $PSScriptRoot 'build-m0-5-install-set.ps1') `
        @baseArguments |
        ConvertFrom-Json
    if (-not [bool]$base.passed) {
        throw 'Latest base install-set build did not pass.'
    }
    $validatedBase = Get-CnimeM05ValidatedInstallSet (
        [string]$base.package_directory
    )

    $pipelineArguments = @{
        BaseInstallSetPath = [string]$validatedBase.root
    }
    if ($SkipBuild) {
        $pipelineArguments.SkipBuild = $true
    }
    $pipeline = & (Join-Path $PSScriptRoot 'run-cnime-product-data-pipeline.ps1') `
        @pipelineArguments |
        ConvertFrom-Json
    if ([string]$pipeline.status -ne 'quality-gated-candidate-promoted' -or
        [bool]$pipeline.product_current_changed) {
        throw 'Latest product generation did not stop at a validated candidate.'
    }

    $dataRoot = Resolve-CnimeDataRoot -ProjectRoot $projectRoot
    $candidatePointerPath = Join-Path $dataRoot 'channels\product-candidate.json'
    $candidatePointer = Get-Content -LiteralPath $candidatePointerPath -Raw |
        ConvertFrom-Json
    if ([string]$candidatePointer.schema -ne 'cnime-data-channel-v1' -or
        [string]$candidatePointer.channel -ne 'product-candidate' -or
        -not [bool]$candidatePointer.release_eligible -or
        [string]$candidatePointer.content_id -ne [string]$pipeline.release_content_id) {
        throw 'Product candidate pointer does not identify this pipeline run.'
    }
    $candidateManifestPath = [IO.Path]::GetFullPath(
        [string]$candidatePointer.asset_manifest
    )
    $candidateManifest = Get-Content -LiteralPath $candidateManifestPath -Raw |
        ConvertFrom-Json
    if ([string]$candidateManifest.schema -ne 'cnime-data-asset-v1' -or
        [string]$candidateManifest.kind -ne 'release' -or
        [string]$candidateManifest.asset_id -ne 'product-generation' -or
        [string]$candidateManifest.content_id -ne [string]$candidatePointer.content_id -or
        [string]$candidateManifest.version -ne [string]$pipeline.candidate_generation) {
        throw 'Product candidate release manifest is inconsistent.'
    }
    $candidatePayload = Join-Path (
        Split-Path -Parent $candidateManifestPath
    ) 'files'
    $candidateSet = Get-CnimeM05ValidatedInstallSet $candidatePayload
    if ([string]$candidateSet.payload_id -ne [string]$pipeline.candidate_generation -or
        $null -eq $candidateSet.nextword_runtime -or
        $null -eq $candidateSet.nextword_runtime.tokenizer -or
        $null -eq $candidateSet.composition_ranker -or
        $null -eq $candidateSet.exact_context_ranker -or
        $null -eq $candidateSet.exact_context_index) {
        throw 'Product candidate install set is incomplete or has the wrong identity.'
    }

    $deployArguments = @{
        Mode = 'Update'
        InstallRoot = $InstallRoot
        InstallSetPath = [string]$candidateSet.root
        SkipBuild = $true
    }
    if ($SkipStartNow) {
        $deployArguments.SkipStartNow = $true
    }
    if ($NoElevationPrompt) {
        $deployArguments.NoElevationPrompt = $true
    }
    & (Join-Path $PSScriptRoot 'deploy-m0-5.ps1') @deployArguments | Out-Null

    $stateAfter = Read-CnimeInstallState $InstallRoot
    if ($null -eq $stateAfter -or
        [string]$stateAfter.current_install_set_payload_id -ne
            [string]$candidateSet.payload_id -or
        [string]$stateAfter.current_engine_generation_id -ne
            [string]$candidateSet.payload_id) {
        throw 'Deployment completed without selecting the candidate generation.'
    }
    $engineCurrent = Get-CnimeM071ValidatedEngineCurrent $InstallRoot
    if ([string]$engineCurrent.generation_id -ne [string]$candidateSet.payload_id) {
        throw 'engine-current does not select the installed candidate generation.'
    }
    $deployReceiptPath = Join-Path $projectRoot 'artifacts\m0-5\deploy-last.json'
    $deployReceipt = Get-Content -LiteralPath $deployReceiptPath -Raw |
        ConvertFrom-Json
    if ([string]$deployReceipt.status -ne 'succeeded' -or
        [string]$deployReceipt.install_set_payload_id -ne
            [string]$candidateSet.payload_id) {
        throw 'Deployment receipt does not confirm the candidate generation.'
    }

    $result = [ordered]@{
        schema = 'cnime-update-latest-v1'
        status = 'succeeded'
        started_at_utc = $startedAt.ToString('o')
        completed_at_utc = [DateTime]::UtcNow.ToString('o')
        install_root = $InstallRoot
        previous_generation = if ($null -ne $stateBefore) {
            [string]$stateBefore.current_install_set_payload_id
        } else {
            $null
        }
        installed_generation = [string]$candidateSet.payload_id
        base_generation = [string]$validatedBase.payload_id
        release_content_id = [string]$candidatePointer.content_id
        candidate_manifest = $candidateManifestPath
        product_candidate_updated = $true
        product_current_channel_changed = $false
        system_install_updated = $true
        p0_host_gate_pending = $true
        composition_ranker_present = $true
        exact_context_runtime_present = $true
        nextword_runtime_present = $true
        nextword_tokenizer_present = $true
        deploy_receipt = $deployReceiptPath
    }
    Write-CnimeLatestUpdateResult $result
    $result | ConvertTo-Json -Depth 10
}
catch {
    $stateAfterFailure = Read-CnimeInstallState $InstallRoot
    $failure = [ordered]@{
        schema = 'cnime-update-latest-v1'
        status = 'failed'
        started_at_utc = $startedAt.ToString('o')
        completed_at_utc = [DateTime]::UtcNow.ToString('o')
        install_root = $InstallRoot
        previous_generation = if ($null -ne $stateBefore) {
            [string]$stateBefore.current_install_set_payload_id
        } else {
            $null
        }
        observed_generation = if ($null -ne $stateAfterFailure) {
            [string]$stateAfterFailure.current_install_set_payload_id
        } else {
            $null
        }
        requested_generation = if ($null -ne $candidateSet) {
            [string]$candidateSet.payload_id
        } else {
            $null
        }
        system_install_changed = $null -ne $stateBefore -and
            $null -ne $stateAfterFailure -and
            [string]$stateBefore.current_install_set_payload_id -ne
                [string]$stateAfterFailure.current_install_set_payload_id
        error = [string]$_.Exception.Message
    }
    Write-CnimeLatestUpdateResult $failure
    throw
}
