[CmdletBinding()]
param(
    [string]$HostPath = (Join-Path $PSScriptRoot '..\target\release\ime-host-windows.exe'),
    [string]$EngineCurrent = 'C:\Program Files\MaNongIme\engine-current.json',
    [string]$OutputRoot,
    [string]$AcceptedKnownFailureReport,
    [string]$KnownMeasurementExceptionPath,
    [ValidateSet('Strict','ReportOnly')][string]$LatencyPolicy = 'Strict',
    # Default follows the product default (docs/106): the enhanced model when the engine ships it.
    [ValidateSet('Default','Base','Enhanced')][string]$ModelMode = 'Default'
)
$ErrorActionPreference = 'Stop'
$measurementException = $null
if (-not [string]::IsNullOrWhiteSpace($KnownMeasurementExceptionPath)) {
    if ([string]::IsNullOrWhiteSpace($AcceptedKnownFailureReport)) { throw 'An exception requires its original accepted report.' }
    $measurementException = Get-Content -LiteralPath $KnownMeasurementExceptionPath -Raw | ConvertFrom-Json
    if ($measurementException.accepted_report_sha256 -ne (Get-FileHash -LiteralPath $AcceptedKnownFailureReport).Hash) {
        throw 'Measurement exception is bound to a different accepted report.'
    }
}
$project = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $project ('artifacts\runtime-release-quality\' + [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss') + '-' + [Guid]::NewGuid().ToString('N').Substring(0,8))
}
$OutputRoot = [IO.Path]::GetFullPath($OutputRoot)
if (Test-Path -LiteralPath $OutputRoot) { throw "Quality output already exists: $OutputRoot" }
New-Item -ItemType Directory -Path $OutputRoot | Out-Null
$pythonPath = (Get-Command python -ErrorAction Stop).Source
$hostHash = (Get-FileHash -LiteralPath $HostPath -Algorithm SHA256).Hash
$engineHash = (Get-FileHash -LiteralPath $EngineCurrent -Algorithm SHA256).Hash
$results = @()
$qualitySuites = @(
    @{ name='primary-plausibility'; file='benchmarks\reported-primary-plausibility-20260930.jsonl' },
    @{ name='primary-plausibility-controls'; file='benchmarks\primary-plausibility-controls-20260930.jsonl' },
    @{ name='retain-latest'; file='benchmarks\reported-retain-latest-20260930.jsonl' },
    @{ name='retain-latest-controls'; file='benchmarks\retain-latest-controls-20260930.jsonl' },
    @{ name='primary-path-guards'; file='benchmarks\primary-path-guards-20260930.jsonl' },
    @{ name='old-data'; file='benchmarks\reported-old-data-20260930.jsonl' },
    @{ name='old-data-controls'; file='benchmarks\old-data-controls-20260930.jsonl' },
    @{ name='bill-airport'; file='benchmarks\reported-bill-airport-20260930.jsonl' },
    @{ name='reported-candidates-20261006'; file='benchmarks\reported-candidates-20261006.jsonl' },
    @{ name='reported-candidates-controls-20261006'; file='benchmarks\reported-candidates-controls-20261006.jsonl' },
    @{ name='arrival-and-boundary'; file='benchmarks\reported-arrival-ranking-20260929.jsonl' },
    @{ name='reported-primary'; file='benchmarks\reported-candidate-system-20260914.jsonl' },
    @{ name='known-long'; file='benchmarks\reported-long-compositions-20260914.jsonl' },
    @{ name='mixed-pinyin-boundaries'; file='benchmarks\reported-mixed-english-displacement-20260928.jsonl' },
    @{ name='leading-homophones'; file='benchmarks\reported-leading-homophones-20260928.jsonl' },
    @{ name='head-syntax'; file='benchmarks\reported-head-syntax-20260928.jsonl' },
    @{ name='exact-source'; file='benchmarks\reported-exact-word-ranking-20260928.jsonl' },
    @{ name='exact-source-controls'; file='benchmarks\exact-source-ranking-controls-20260928.jsonl' },
    @{ name='exact-reference-guards'; file='benchmarks\exact-source-reference-guards-20260928.jsonl' }
)
$qualityEngine = Get-Content -LiteralPath $EngineCurrent -Raw | ConvertFrom-Json
$hasNeural = 'model-runtime/primary-neural.onnx' -in @($qualityEngine.files.PSObject.Properties.Name)
$resolvedMode = if ($ModelMode -ne 'Default') { $ModelMode } elseif ($hasNeural) { 'Enhanced' } else { 'Base' }
if ($resolvedMode -eq 'Enhanced' -and -not $hasNeural) { throw 'The enhanced model mode needs an engine that ships the neural model.' }
if ('model-runtime/quantity-syntax.json' -in @($qualityEngine.files.PSObject.Properties.Name)) {
    $qualitySuites += @{ name='quantity-syntax'; file='benchmarks\reported-quantity-syntax-20260915.jsonl' }
    $syntaxPath = Join-Path (Split-Path ([IO.Path]::GetFullPath($EngineCurrent)) -Parent) ([string]$qualityEngine.files.'model-runtime/quantity-syntax.json'.path)
    # A packed asset (docs/127) is unpacked by the host under test, the one reader of that format.
    $syntaxHead = [byte[]]::new(8)
    $syntaxStream = [IO.File]::OpenRead($syntaxPath)
    try { $null = $syntaxStream.Read($syntaxHead, 0, 8) } finally { $syntaxStream.Dispose() }
    if ([Text.Encoding]::ASCII.GetString($syntaxHead) -eq 'CNIMELZ1') {
        $unpackedSyntax = Join-Path $OutputRoot 'quantity-syntax.unpacked.json'
        & $HostPath --unpack-asset $syntaxPath $unpackedSyntax
        if ($LASTEXITCODE -ne 0) { throw 'The host could not unpack the quantity syntax asset.' }
        $syntaxPackage = Get-Content -LiteralPath $unpackedSyntax -Raw | ConvertFrom-Json
        Remove-Item -LiteralPath $unpackedSyntax
    } else {
        $syntaxPackage = Get-Content -LiteralPath $syntaxPath -Raw | ConvertFrom-Json
    }
    if ($syntaxPackage.primary_context.schema -eq 'cnime-primary-context-v2') {
        $qualitySuites += @{ name='primary-context'; file='benchmarks\primary-context-personalization-20260928.jsonl' }
    }
    if ($syntaxPackage.boundary_admission.schema -eq 'cnime-boundary-admission-v1') {
        $qualitySuites += @{ name='attributive-admission'; file='benchmarks\reported-attributive-admission-20260928.jsonl' }
    }
    if ($syntaxPackage.predicate_admission.schema -eq 'cnime-predicate-admission-v1') {
        # Preserve the original ranking-only fixtures for old generations. The user's
        # later default-list policy supersedes their keep-every-alternative expectations.
        ($qualitySuites | Where-Object name -eq 'exact-source').file = 'benchmarks\reported-exact-word-admission-20260928.jsonl'
        ($qualitySuites | Where-Object name -eq 'exact-source-controls').file = 'benchmarks\exact-source-admission-controls-v2-20260928.jsonl'
        $qualitySuites += @{ name='predicate-admission'; file='benchmarks\reported-predicate-admission-20260928.jsonl' }
        $qualitySuites += @{ name='productive-phrase-guards'; file='benchmarks\exact-source-productive-guards-20260928.jsonl' }
    }
    if ($syntaxPackage.display_admission.schema -eq 'cnime-candidate-admission-v1') {
        $qualitySuites += @(
            @{ name='candidate-admission'; file='benchmarks\reported-candidate-admission-20260916.jsonl' },
            @{ name='candidate-admission-controls'; file='benchmarks\candidate-admission-controls-20260916.jsonl' }
        )
    }
    if ($syntaxPackage.word_associations.schema -eq 'cnime-word-association-v1') {
        $qualitySuites += @(
            @{ name='completion-refactor'; file='benchmarks\reported-completion-refactor-20260916.jsonl' },
            @{ name='completion-controls'; file='benchmarks\completion-refactor-controls-20260916.jsonl' }
        )
    }
}
if ('model-runtime/primary-language.bin' -in @($qualityEngine.files.PSObject.Properties.Name)) {
    $qualitySuites += @{ name='primary-language'; file='benchmarks\primary-language-guards-20261001.jsonl' }
    # Pronoun agreement (docs/110) lives in the primary language model's version-3 section.
    $qualitySuites += @(
        @{ name='reported-candidates-20261008'; file='benchmarks\reported-candidates-20261008.jsonl' },
        @{ name='reported-candidates-controls-20261008'; file='benchmarks\reported-candidates-controls-20261008.jsonl' }
    )
}
foreach ($suite in $qualitySuites) {
    $cases = Join-Path $project $suite.file
    $out = Join-Path $OutputRoot $suite.name
    $info = [Diagnostics.ProcessStartInfo]::new()
    $info.FileName = $pythonPath
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $info.StandardOutputEncoding = [Text.Encoding]::UTF8
    $info.StandardErrorEncoding = [Text.Encoding]::UTF8
    $info.WorkingDirectory = $project
    foreach ($flag in @('CNIME_TRACE_DECODE','CNIME_TRACE_BOUNDARIES','CNIME_TRACE_RECALL_LEDGER',
        'CNIME_TRACE_COMPOSITION','CNIME_TRACE_CORE_TIMING','CNIME_TRACE_STRUCTURED_DATASET',
        'CNIME_TEST_SENTENCE_TRANSITIONS_OFF','CNIME_TEST_ENHANCED_MODEL')) { [void]$info.Environment.Remove($flag) }
    if ($resolvedMode -eq 'Enhanced') { $info.Environment['CNIME_TEST_ENHANCED_MODEL'] = '1' }
    foreach ($arg in @((Join-Path $PSScriptRoot 'check-ordinary-compositions.py'), '--cases', $cases,
        '--out', $out, '--host', ([IO.Path]::GetFullPath($HostPath)), '--engine', ([IO.Path]::GetFullPath($EngineCurrent)), '--incremental')) {
        [void]$info.ArgumentList.Add($arg)
    }
    $process = [Diagnostics.Process]::Start($info)
    $stdout = $process.StandardOutput.ReadToEndAsync()
    $stderr = $process.StandardError.ReadToEndAsync()
    if (-not $process.WaitForExit(210000)) { $process.Kill($true); $process.WaitForExit() }
    $stdout.GetAwaiter().GetResult() | Set-Content (Join-Path $OutputRoot ($suite.name + '.stdout.txt'))
    $stderr.GetAwaiter().GetResult() | Set-Content (Join-Path $OutputRoot ($suite.name + '.stderr.txt'))
    $reportPath = Join-Path $out 'result.json'
    $report = if (Test-Path -LiteralPath $reportPath) { Get-Content $reportPath -Raw | ConvertFrom-Json } else { $null }
    $bound = $null -ne $report -and
        $report.measurement_complete -eq $true -and $report.input_mode -eq 'incremental' -and
        $report.trace_enabled -eq $false -and
        $report.host_sha256 -eq $hostHash -and $report.engine_manifest_sha256 -eq $engineHash -and
        $report.cases_sha256 -eq (Get-FileHash -LiteralPath $cases -Algorithm SHA256).Hash
    $passed = $bound -and $process.ExitCode -eq 0 -and $report.status -eq 'passed' -and
        $report.candidate_status -eq 'passed' -and $report.latency_status -eq 'passed'
    $fullyMeasured = $bound -and @($report.cases | Where-Object {
        $null -eq $_.engine_elapsed_us -or $_.engine_elapsed_us -lt 0 -or
        $_.deadline_exceeded -notin @($true,$false) -or
        $_.incremental_deadline_steps -ne @($_.incremental_deadlines).Count
    }).Count -eq 0
    $installationPassed = $fullyMeasured -and $process.ExitCode -in @(0,1) -and
        $report.candidate_status -eq 'passed' -and
        ($report.latency_status -eq 'passed' -or ($LatencyPolicy -eq 'ReportOnly' -and $report.latency_status -eq 'failed'))
    $results += [pscustomobject]@{ suite=$suite.name; passed=$passed; installation_passed=$installationPassed; exit_code=$process.ExitCode; report=$reportPath; detail=$report }
}
$learning = $null
$learningError = $null
if ($syntaxPackage.primary_context.schema -eq 'cnime-primary-context-v2') {
    $previousEnhanced = $env:CNIME_TEST_ENHANCED_MODEL
    if ($resolvedMode -eq 'Enhanced') { $env:CNIME_TEST_ENHANCED_MODEL = '1' } else { Remove-Item Env:CNIME_TEST_ENHANCED_MODEL -ErrorAction SilentlyContinue }
    try {
        $learning = & (Join-Path $PSScriptRoot 'check-product-personalization.ps1') -SkipBuild `
            -HostPath $HostPath -EngineCurrentPath $EngineCurrent -LatencyPolicy $LatencyPolicy `
            -EvidencePath (Join-Path $OutputRoot 'personalization.json') | ConvertFrom-Json
        if ($learning.status -ne 'passed') { throw 'Personalization functional gate failed.' }
    } catch { $learningError = $_.Exception.Message }
    finally { if ($null -eq $previousEnhanced) { Remove-Item Env:CNIME_TEST_ENHANCED_MODEL -ErrorAction SilentlyContinue } else { $env:CNIME_TEST_ENHANCED_MODEL = $previousEnhanced } }
}
$result = [pscustomobject]@{ schema='cnime-runtime-release-quality-v1'; status=$(if (@($results | Where-Object { -not $_.passed }).Count -eq 0 -and $null -eq $learningError) { 'passed' } else { 'failed' });
    scope='mandatory reported primary and known-long regression; does not replace broad independent acceptance';
    candidate_view='primary'; host_sha256=$hostHash; engine_manifest_sha256=$engineHash; system_mutated=$false; suites=$results;
    latency_policy=$LatencyPolicy; model_mode=$resolvedMode; personalization_gate=$learning; personalization_error=$learningError;
    installation_gate_status=$(if (@($results | Where-Object { -not $_.installation_passed }).Count -eq 0 -and $null -eq $learningError) { 'passed' } else { 'failed' }) }
# Preserve the actual failure even if exception validation rejects installation.
$result | ConvertTo-Json -Depth 10 | Set-Content (Join-Path $OutputRoot 'result.json')
if ($null -ne $learningError) { throw "Personalization functionality failed: $learningError. Evidence: $OutputRoot" }
if (-not [string]::IsNullOrWhiteSpace($AcceptedKnownFailureReport)) {
    . (Join-Path $PSScriptRoot 'lib\runtime-quality-acceptance.ps1')
    $accepted = Get-Content -LiteralPath $AcceptedKnownFailureReport -Raw | ConvertFrom-Json
    Assert-CnimeAcceptedQualityFailures $result $accepted $measurementException -LatencyPolicy $LatencyPolicy
    $result | Add-Member NoteProperty installation_authorized_with_known_failures $true
    $result | Add-Member NoteProperty accepted_known_failure_report ([IO.Path]::GetFullPath($AcceptedKnownFailureReport))
    $result | Add-Member NoteProperty accepted_known_failure_report_sha256 (Get-FileHash -LiteralPath $AcceptedKnownFailureReport -Algorithm SHA256).Hash
    if ($null -ne $measurementException) {
        $result | Add-Member NoteProperty known_measurement_exception_path ([IO.Path]::GetFullPath($KnownMeasurementExceptionPath))
        $result | Add-Member NoteProperty known_measurement_exception_sha256 (Get-FileHash -LiteralPath $KnownMeasurementExceptionPath).Hash
    }
}
$result | ConvertTo-Json -Depth 10 | Set-Content (Join-Path $OutputRoot 'result.json')
$result | ConvertTo-Json -Depth 10
if ($result.installation_gate_status -ne 'passed' -and $result.installation_authorized_with_known_failures -ne $true) {
    throw "Runtime quality gate failed before installation. Evidence: $OutputRoot"
}
