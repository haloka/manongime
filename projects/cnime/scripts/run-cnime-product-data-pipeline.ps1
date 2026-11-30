[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$BaseInstallSetPath,
    [string]$PreparedInstallSetPath,
    [string]$ContextEvaluationRunPath,
    [string]$ContextFusionReceiptPath,
    [string]$QualityGateReceiptPath,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
. (Join-Path $PSScriptRoot 'lib\resolve-tools.ps1')
. (Join-Path $PSScriptRoot 'lib\cnime-data-layout.ps1')
. (Join-Path $PSScriptRoot 'lib\m0-5-install-set.ps1')
$python = Resolve-CnimePython -ProjectRoot $projectRoot -Required
$dataRoot = Resolve-CnimeDataRoot -ProjectRoot $projectRoot
$dataCli = Join-Path $PSScriptRoot 'cnime-data.py'

& (Join-Path $PSScriptRoot 'run-cnime-data-pipeline.ps1') -VerifyOnly |
    Out-Null
if ($LASTEXITCODE -ne 0) {
    throw 'CNIME data root verification failed.'
}

$compositionPointerPath = Join-Path $dataRoot 'channels\composition-ranker-current.json'
$compositionPointer = Get-Content -LiteralPath $compositionPointerPath -Raw |
    ConvertFrom-Json
if ([string]$compositionPointer.schema -ne 'cnime-data-channel-v1' -or
    [string]$compositionPointer.channel -ne 'composition-ranker-current' -or
    -not [bool]$compositionPointer.release_eligible) {
    throw 'Current composition ranker channel is not release eligible.'
}
$compositionPayload = Resolve-CnimeDataChannel `
    -ProjectRoot $projectRoot `
    -Channel 'composition-ranker-current'
$compositionModel = Join-Path $compositionPayload 'composition-ranker.ftrl'
$endBoundaryIndex = Join-Path $compositionPayload 'end-boundary-index.bin'
if (-not (Test-Path -LiteralPath $compositionModel -PathType Leaf)) {
    throw 'Current composition ranker payload is incomplete.'
}
$compositionSha256 = Get-CnimeM05FileSha256 $compositionModel

$built = if ([string]::IsNullOrWhiteSpace($PreparedInstallSetPath)) {
    $compositionArguments = @{
        BaseInstallSetPath = $BaseInstallSetPath
        ModelPath = $compositionModel
        ModelRole = 'composition'
    }
    if (Test-Path -LiteralPath $endBoundaryIndex -PathType Leaf) {
        $compositionArguments.EndBoundaryIndexPath = $endBoundaryIndex
    }
    if ($SkipBuild) {
        $compositionArguments.SkipBuild = $true
    }
    $composed = & (Join-Path $PSScriptRoot 'build-q0-correction-ftrl-install-set.ps1') `
        @compositionArguments |
        ConvertFrom-Json
    if ([string]$composed.status -ne 'passed' -or
        [string]$composed.composition_ranker_sha256 -ne $compositionSha256) {
        throw 'Current composition ranker could not be attached to the product generation.'
    }
    $arguments = @{
        BaseInstallSetPath = [string]$composed.package_directory
    }
    if ($SkipBuild) {
        $arguments.SkipBuild = $true
    }
    & (Join-Path $PSScriptRoot 'build-nextword-product-generation.ps1') `
        @arguments |
        ConvertFrom-Json
}
else {
    $prepared = Get-CnimeM05ValidatedInstallSet $PreparedInstallSetPath
    if ($null -eq $prepared.composition_ranker -or
        (Get-CnimeM05FileSha256 $prepared.composition_ranker) -ne $compositionSha256) {
        throw 'Prepared product generation does not contain the current composition ranker.'
    }
    if ((Test-Path -LiteralPath $endBoundaryIndex -PathType Leaf) -and
        $null -eq $prepared.end_boundary_index) {
        throw 'Prepared product generation lost the current composition-end boundary index.'
    }
    [pscustomobject]@{
        schema = 'cnime-nextword-product-generation-build-v1'
        status = 'reused'
        payload_id = [string]$prepared.payload_id
        package_directory = [string]$prepared.root
    }
}
if ([string]$built.status -notin @('passed', 'reused')) {
    throw 'Nextword product generation build failed.'
}
$installSet = Get-CnimeM05ValidatedInstallSet (
    [string]$built.package_directory
)
if ($null -eq $installSet.nextword_runtime) {
    throw 'Built generation has no nextword runtime.'
}
if ($null -eq $installSet.nextword_runtime.tokenizer) {
    throw 'Built generation has no training-compatible nextword tokenizer.'
}
if ($null -eq $installSet.composition_ranker -or
    (Get-CnimeM05FileSha256 $installSet.composition_ranker) -ne $compositionSha256) {
    throw 'Built generation lost the current composition ranker.'
}
if ($null -eq $installSet.exact_context_ranker -or
    $null -eq $installSet.exact_context_index) {
    throw 'Built generation has no exact-context product runtime.'
}

$shadow = & (Join-Path $PSScriptRoot 'check-nextword-product-generation.ps1') `
    -InstallSetPath $installSet.root `
    -SkipBuild |
    ConvertFrom-Json
if ([string]$shadow.status -ne 'passed') {
    throw 'Nextword isolated product shadow failed.'
}
$shadowRun = Split-Path -Parent ([string]$shadow.engine_current)
$shadowRoot = [IO.Path]::GetFullPath(
    (Join-Path $dataRoot 'runs\nextword-product-shadow')
).TrimEnd('\')
$shadowRunFull = [IO.Path]::GetFullPath($shadowRun).TrimEnd('\')
if (-not $shadowRunFull.StartsWith(
    $shadowRoot + '\',
    [StringComparison]::OrdinalIgnoreCase
)) {
    throw "Refusing to clean product shadow outside its run root: $shadowRunFull"
}
$shadowCleanupPending = $true
trap {
    $capturedError = $_
    if ($shadowCleanupPending -and
        (Test-Path -LiteralPath $shadowRunFull -PathType Container)) {
        Remove-Item -LiteralPath $shadowRunFull -Recurse -Force
        $shadowCleanupPending = $false
    }
    throw $capturedError
}
$contextFusionReceipt = if ([string]::IsNullOrWhiteSpace($ContextFusionReceiptPath)) {
    $arguments = @{
        InstallSetPath = [string]$installSet.root
        OutputRoot = Join-Path $dataRoot 'evidence\context-fusion-gates'
    }
    if (-not [string]::IsNullOrWhiteSpace($ContextEvaluationRunPath)) {
        $arguments.EvaluationRunPath = $ContextEvaluationRunPath
    }
    if ($SkipBuild) {
        $arguments.SkipBuild = $true
    }
    $outputLines = @(
        & (Join-Path $PSScriptRoot 'check-product-context-fusion.ps1') @arguments
    )
    $jsonLine = @(
        $outputLines |
            Where-Object {
                ([string]$_).Trim().StartsWith(
                    '{"schema":"cnime-product-context-fusion-gate-v1"',
                    [StringComparison]::Ordinal
                )
            } |
            Select-Object -Last 1
    )
    if ($jsonLine.Count -ne 1) {
        throw 'Product context fusion gate returned no receipt.'
    }
    [string]$jsonLine[0] | ConvertFrom-Json
}
else {
    Get-Content -LiteralPath (
        (Resolve-Path -LiteralPath $ContextFusionReceiptPath).Path
    ) -Raw | ConvertFrom-Json
}
if ([string]$contextFusionReceipt.schema -ne
        'cnime-product-context-fusion-gate-v1' -or
    [string]$contextFusionReceipt.status -ne 'passed' -or
    [string]$contextFusionReceipt.generation_id -ne [string]$installSet.payload_id -or
    [double]$contextFusionReceipt.validation.model_top1 -lt
        [double]$contextFusionReceipt.validation.base_top1 -or
    [double]$contextFusionReceipt.test.model_top1 -lt
        [double]$contextFusionReceipt.test.base_top1) {
    throw 'Product context fusion receipt is incompatible or regressed.'
}
$contextFusionEvidenceProperty = $contextFusionReceipt.PSObject.Properties['evidence']
$contextFusionEvidenceCandidate = if (
    $null -eq $contextFusionEvidenceProperty -or
    [string]::IsNullOrWhiteSpace([string]$contextFusionEvidenceProperty.Value)
) {
    $ContextFusionReceiptPath
}
else {
    [string]$contextFusionEvidenceProperty.Value
}
$contextFusionEvidence = (Resolve-Path -LiteralPath (
    $contextFusionEvidenceCandidate
)).Path

$qualityGate = if ([string]::IsNullOrWhiteSpace($QualityGateReceiptPath)) {
    $arguments = @{
        EngineCurrentPath = [string]$shadow.engine_current
        InstallSetPath = [string]$installSet.root
        OutputRoot = Join-Path $dataRoot 'evidence\product-quality-gates'
        StressRounds = 5
    }
    if ($SkipBuild) {
        $arguments.SkipBuild = $true
    }
    $outputLines = @(
        & (Join-Path $PSScriptRoot 'run-q0-automatic-quality-gate.ps1') @arguments
    )
    $jsonLine = @(
        $outputLines |
            Where-Object {
                ([string]$_).Trim().StartsWith(
                    '{"schema":"cnime-q0-automatic-quality-gate-v1"',
                    [StringComparison]::Ordinal
                )
            } |
            Select-Object -Last 1
    )
    if ($jsonLine.Count -ne 1) {
        throw 'Unified product quality gate returned no receipt.'
    }
    [string]$jsonLine[0] | ConvertFrom-Json
}
else {
    Get-Content -LiteralPath (
        (Resolve-Path -LiteralPath $QualityGateReceiptPath).Path
    ) -Raw | ConvertFrom-Json
}
$qualityEngine = Get-Content -LiteralPath ([string]$qualityGate.engine_current) -Raw |
    ConvertFrom-Json
if ([string]$qualityGate.schema -ne 'cnime-q0-automatic-quality-gate-v1' -or
    [string]$qualityGate.status -ne 'passed' -or
    [string]$qualityEngine.generation_id -ne [string]$installSet.payload_id -or
    @($qualityGate.gates | Where-Object { -not [bool]$_.passed }).Count -ne 0 -or
    [bool]$qualityGate.product_quality_claim) {
    throw 'Unified product quality receipt is incompatible or incomplete.'
}
$qualityGateEvidence = (Resolve-Path -LiteralPath (
    Join-Path ([string]$qualityGate.evidence_directory) 'result.json'
)).Path
$tierGate = $qualityGate.candidate_tier
$shadowSummary = [ordered]@{
    schema = [string]$shadow.schema
    status = [string]$shadow.status
    generation_id = [string]$shadow.generation_id
    host_output = @($shadow.host_output)
    install_set_sha256 = [string]$shadow.install_set_sha256
    runtime_manifest_sha256 = [string]$shadow.runtime_manifest_sha256
    tokenizer_sha256 = [string]$shadow.tokenizer_sha256
    sandbox_retained = $false
}

$restrictedPointerPath = Join-Path $dataRoot 'channels\research-novels-current.json'
$restrictedPointer = Get-Content -LiteralPath $restrictedPointerPath -Raw |
    ConvertFrom-Json
if ([string]$restrictedPointer.schema -ne 'cnime-data-channel-v1' -or
    [string]$restrictedPointer.channel -ne 'research-novels-current') {
    throw 'Restricted novel source channel is incompatible.'
}
$contentPolicyDirectory = Join-Path $dataRoot 'evidence\release-content-policy'
New-Item -ItemType Directory -Path $contentPolicyDirectory -Force | Out-Null
$contentPolicyPath = Join-Path $contentPolicyDirectory (
    [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss') + '-' +
    [Guid]::NewGuid().ToString('N') + '.json'
)
& $python (Join-Path $PSScriptRoot 'check-release-content-policy.py') `
    --install-set ([string]$installSet.root) `
    --restricted-source-manifest ([string]$restrictedPointer.asset_manifest) `
    --out $contentPolicyPath | Out-Null
if ($LASTEXITCODE -ne 0) {
    throw "Restricted training output policy blocked release: $contentPolicyPath"
}
$contentPolicy = Get-Content -LiteralPath $contentPolicyPath -Raw |
    ConvertFrom-Json
if ([string]$contentPolicy.status -ne 'passed') {
    throw "Restricted training output policy did not pass: $contentPolicyPath"
}

$lexiconSourceManifestPath = Join-Path $installSet.root 'lexicon-source-manifest.json'
$lexiconSourceManifest = Get-Content -LiteralPath $lexiconSourceManifestPath -Raw |
    ConvertFrom-Json
if ([string]$lexiconSourceManifest.schema -ne 'cnime-lex-xl-source-v1' -or
    [bool]$lexiconSourceManifest.release_eligible -or
    [string]$lexiconSourceManifest.promotion_state -ne
        'candidate-only-pending-combined-quality-resource-gates') {
    throw 'Lexicon source manifest is not in the immutable pre-promotion state.'
}
$attestationDirectory = Join-Path $dataRoot 'evidence\product-promotion-attestations'
New-Item -ItemType Directory -Path $attestationDirectory -Force | Out-Null
$attestationPath = Join-Path $attestationDirectory (
    [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss') + '-' +
    [Guid]::NewGuid().ToString('N') + '.json'
)
$attestation = [ordered]@{
    schema = 'cnime-product-promotion-attestation-v1'
    status = 'quality-gated-candidate-release-eligible'
    created_at_utc = [DateTime]::UtcNow.ToString('o')
    generation_id = [string]$installSet.payload_id
    install_set_manifest_sha256 = Get-CnimeM05FileSha256 $installSet.manifest_path
    lexicon_source_manifest = [ordered]@{
        sha256 = Get-CnimeM05FileSha256 $lexiconSourceManifestPath
        immutable_input_release_eligible = $false
        immutable_input_promotion_state = [string]$lexiconSourceManifest.promotion_state
    }
    unified_quality_gate = [ordered]@{
        sha256 = Get-CnimeM05FileSha256 $qualityGateEvidence
        evidence = $qualityGateEvidence
        top1 = [double]$qualityGate.semantic_score.final_top1
        recall_at_5 = [double]$qualityGate.semantic_score.final_recall_at_5
        pseudoword_exposures = [int]$qualityGate.pseudoword_exposure.exposures
        p95_us = [int64]$qualityGate.stress_score.latency_us.p95
        peak_working_set_bytes = [int64]$qualityGate.host_resources.peak_working_set_bytes
    }
    context_fusion_gate = [ordered]@{
        sha256 = Get-CnimeM05FileSha256 $contextFusionEvidence
        evidence = $contextFusionEvidence
        validation_delta = [double]$contextFusionReceipt.validation.model_top1 -
            [double]$contextFusionReceipt.validation.base_top1
        test_delta = [double]$contextFusionReceipt.test.model_top1 -
            [double]$contextFusionReceipt.test.base_top1
    }
    release_content_policy = [ordered]@{
        sha256 = Get-CnimeM05FileSha256 $contentPolicyPath
        policy_sha256 = [string]$contentPolicy.policy_sha256
        status = [string]$contentPolicy.status
    }
    candidate_channel_permitted = $true
    live_product_activation_permitted = $false
    live_activation_requires = @(
        'atomic-install',
        'Notepad-Chrome-VSCode-P0-confirmation'
    )
}
$attestation | ConvertTo-Json -Depth 10 |
    Set-Content -LiteralPath $attestationPath -Encoding utf8
$attestationSha256 = Get-CnimeM05FileSha256 $attestationPath

$metadata = [ordered]@{
    release_eligible = $true
    usage = 'product-generation-candidate'
    frozen_confirmation = 'R14'
    restricted_training_output_policy = [string]$contentPolicy.policy_sha256
    restricted_source_text_gate = 'passed'
    composition_ranker_content_id = [string]$compositionPointer.content_id
    composition_ranker_sha256 = $compositionSha256
    unified_quality_gate_sha256 = Get-CnimeM05FileSha256 $qualityGateEvidence
    context_fusion_gate_sha256 = Get-CnimeM05FileSha256 $contextFusionEvidence
    promotion_attestation_sha256 = $attestationSha256
    promotion_state = 'quality-gated-candidate'
    product_activation = 'requires atomic deployment and P0 host gate'
}
$imported = & $python $dataCli import `
    --kind release `
    --asset-id product-generation `
    --version ([string]$installSet.payload_id) `
    --input-dir ([string]$installSet.root) `
    --storage-mode hardlink `
    --metadata-json ($metadata | ConvertTo-Json -Compress)
if ($LASTEXITCODE -ne 0) {
    throw 'Importing the product generation failed.'
}
$release = $imported | ConvertFrom-Json
$releaseManifest = Join-Path $dataRoot (
    "releases\product-generation\$($release.content_id)\manifest.json"
)
$candidate = & $python $dataCli promote `
    --channel product-candidate `
    --manifest $releaseManifest
if ($LASTEXITCODE -ne 0) {
    throw 'Promoting the product candidate channel failed.'
}
$candidate = $candidate | ConvertFrom-Json

$receiptDirectory = Join-Path $dataRoot 'evidence\product-pipeline-runs'
New-Item -ItemType Directory -Path $receiptDirectory -Force | Out-Null
$receiptPath = Join-Path $receiptDirectory (
    [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss') + '-' +
    [Guid]::NewGuid().ToString('N') + '.json'
)
$receipt = [ordered]@{
    schema = 'cnime-product-data-pipeline-receipt-v2'
    status = 'quality-gated-candidate-promoted'
    created_at_utc = [DateTime]::UtcNow.ToString('o')
    base_generation = (
        Get-CnimeM05ValidatedInstallSet $BaseInstallSetPath
    ).payload_id
    candidate_generation = [string]$installSet.payload_id
    release_content_id = [string]$release.content_id
    release_manifest = $releaseManifest
    candidate_channel = $candidate
    shadow = $shadowSummary
    candidate_tiers = $tierGate
    unified_quality_gate = [ordered]@{
        schema = [string]$qualityGate.schema
        status = [string]$qualityGate.status
        receipt = $qualityGateEvidence
        receipt_sha256 = Get-CnimeM05FileSha256 $qualityGateEvidence
        semantic_top1 = [double]$qualityGate.semantic_score.final_top1
        recall_at_5 = [double]$qualityGate.semantic_score.final_recall_at_5
        lexical_oov_rate = [double]$qualityGate.lexical_oov.oov_rate
        unresolved_oov_at_5 = [int]$qualityGate.unresolved_oov_at_5
        pseudoword_exposures = [int]$qualityGate.pseudoword_exposure.exposures
        p95_us = [int64]$qualityGate.stress_score.latency_us.p95
        p99_us = [int64]$qualityGate.stress_score.latency_us.p99
        peak_working_set_bytes = [int64]$qualityGate.host_resources.peak_working_set_bytes
    }
    context_fusion = [ordered]@{
        schema = [string]$contextFusionReceipt.schema
        status = [string]$contextFusionReceipt.status
        receipt = $contextFusionEvidence
        receipt_sha256 = Get-CnimeM05FileSha256 $contextFusionEvidence
        validation = $contextFusionReceipt.validation
        test = $contextFusionReceipt.test
    }
    composition_ranker = [ordered]@{
        content_id = [string]$compositionPointer.content_id
        sha256 = $compositionSha256
        bytes = (Get-Item -LiteralPath $compositionModel).Length
    }
    content_policy = [ordered]@{
        status = [string]$contentPolicy.status
        policy_sha256 = [string]$contentPolicy.policy_sha256
        attestation_sha256 = [string]$contentPolicy.attestation_sha256
        restricted_source_content_id = [string]$contentPolicy.restricted_source.content_id
        excerpt_matches = @($contentPolicy.excerpt_matches).Count
        entity_matches = @($contentPolicy.entity_matches).Count
        evidence = $contentPolicyPath
        source_text_written_to_evidence = $false
    }
    promotion_attestation = [ordered]@{
        path = $attestationPath
        sha256 = $attestationSha256
        status = [string]$attestation.status
        live_product_activation_permitted = $false
    }
    product_current_changed = $false
    next_gate = 'atomic install followed by Notepad Chrome VS Code P0 confirmation'
}
$receipt | ConvertTo-Json -Depth 12 |
    Set-Content -LiteralPath $receiptPath -Encoding utf8
Remove-Item -LiteralPath $shadowRunFull -Recurse -Force
$shadowCleanupPending = $false
$receipt | ConvertTo-Json -Depth 12
