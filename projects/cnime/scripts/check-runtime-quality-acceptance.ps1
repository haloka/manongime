$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'lib\runtime-quality-acceptance.ps1')
$fixture = @{
    schema='cnime-runtime-release-quality-v1'; status='failed'; candidate_view='primary'
    host_sha256=('A' * 64); engine_manifest_sha256=('B' * 64)
    suites=@(@{suite='reported-primary'; exit_code=1; detail=@{
        host_sha256=('A' * 64); engine_manifest_sha256=('B' * 64); cases_sha256=('C' * 64)
        measurement_complete=$true; latency_status='passed'; input_mode='incremental'; trace_enabled=$false
        case_count=2; cases=@(
            @{case_id='known'; target='expected'; passed=$false; rank=2; top1='alternative'; engine_elapsed_us=1000; deadline_exceeded=$false; incremental_deadline_steps=0; incremental_deadlines=@()},
            @{case_id='protected'; target='correct'; passed=$true; rank=1; top1='correct'; engine_elapsed_us=1000; deadline_exceeded=$false; incremental_deadline_steps=0; incremental_deadlines=@()}
        )
    }})
} | ConvertTo-Json -Depth 10
$accepted = $fixture | ConvertFrom-Json
Assert-CnimeAcceptedQualityFailures ($fixture | ConvertFrom-Json) $accepted
$tests = @(
    @{name='different-host'; mutate={param($r) $r.host_sha256='changed'}},
    @{name='different-engine'; mutate={param($r) $r.engine_manifest_sha256='changed'}},
    @{name='different-inputs'; mutate={param($r) $r.suites[0].detail.cases_sha256='changed'}},
    @{name='missing-measurement'; mutate={param($r) $r.suites[0].detail.measurement_complete=$false}},
    @{name='late-suite'; mutate={param($r) $r.suites[0].detail.latency_status='failed'}},
    @{name='late-key'; mutate={param($r) $r.suites[0].detail.cases[0].incremental_deadline_steps=1}},
    @{name='new-failure'; mutate={param($r) $r.suites[0].detail.cases[1].passed=$false}},
    @{name='worse-known-rank'; mutate={param($r) $r.suites[0].detail.cases[0].rank=3}},
    @{name='changed-known-top1'; mutate={param($r) $r.suites[0].detail.cases[0].top1='changed'}},
    @{name='duplicate-case'; mutate={param($r) $r.suites[0].detail.cases[1]=$r.suites[0].detail.cases[0]}},
    @{name='trace-timing'; mutate={param($r) $r.suites[0].detail.trace_enabled=$true}}
)
foreach ($test in $tests) {
    $current = $fixture | ConvertFrom-Json
    & $test.mutate $current
    $rejected = $false
    try { Assert-CnimeAcceptedQualityFailures $current $accepted } catch { $rejected=$true }
    if (-not $rejected) { throw "Quality acceptance incorrectly allowed $($test.name)" }
}
# A measured transport deadline is still a failure when engine work was under budget.
# The optional, explicitly bound exception must recognize either recorded 45 ms limit.
$transport = $fixture | ConvertFrom-Json
$transport.suites[0].detail.latency_status='failed'
$transport.suites[0].detail.cases[0].incremental_deadline_steps=1
$transport.suites[0].detail.cases[0].incremental_deadlines = @(
    [pscustomobject]@{raw_pinyin='tes';input_bytes=3;engine_elapsed_us=44000;roundtrip_us=46000}
)
$exception = [pscustomobject]@{
    schema='cnime-known-measurement-exception-v1';host_sha256=('A'*64);engine_manifest_sha256=('B'*64)
    generation_id=('D'*64);authorization='synthetic test only'
    cases=@([pscustomobject]@{suite='reported-primary';case_id='known';kind='deadline';final_request=$false;
        prefixes=@([pscustomobject]@{raw_pinyin='tes';input_bytes=3})})
}
Assert-CnimeAcceptedQualityFailures $transport $transport $exception
foreach ($scenario in @('new-prefix','no-measured-deadline')) {
    $current = $transport | ConvertTo-Json -Depth 10 | ConvertFrom-Json
    if ($scenario -eq 'new-prefix') { $current.suites[0].detail.cases[0].incremental_deadlines[0].raw_pinyin='other' }
    else { $current.suites[0].detail.cases[0].incremental_deadlines[0].roundtrip_us=44000 }
    $rejected=$false
    try { Assert-CnimeAcceptedQualityFailures $current $transport $exception } catch { $rejected=$true }
    if (-not $rejected) { throw "Invalid transport exception accepted: $scenario" }
}
$advisory = $fixture | ConvertFrom-Json
$advisory.suites[0].detail.latency_status='failed'
$advisory.suites[0].detail.cases[1].engine_elapsed_us=60000
$advisory.suites[0].detail.cases[1].deadline_exceeded=$true
Assert-CnimeAcceptedQualityFailures $advisory $accepted -LatencyPolicy ReportOnly
if ($advisory.suites[0].detail.latency_status -ne 'failed' -or $advisory.suites[0].detail.cases[1].engine_elapsed_us -ne 60000) {
    throw 'Report-only policy modified the recorded failure.'
}
foreach ($scenario in @('new-content-failure','missing-measurement','different-host','trace')) {
    $current = $advisory | ConvertTo-Json -Depth 10 | ConvertFrom-Json
    switch ($scenario) {
        'new-content-failure' {$current.suites[0].detail.cases[1].passed=$false}
        'missing-measurement' {$current.suites[0].detail.cases[1].engine_elapsed_us=$null}
        'different-host' {$current.host_sha256='changed'}
        'trace' {$current.suites[0].detail.trace_enabled=$true}
    }
    $rejected=$false
    try { Assert-CnimeAcceptedQualityFailures $current $accepted -LatencyPolicy ReportOnly } catch { $rejected=$true }
    if (-not $rejected) {throw "Report-only policy ignored $scenario"}
}
@{status='passed'; checks=9+$tests.Count; unchanged_known_failure_accepted=$true; new_failure_or_latency_rejected=$true; transport_exception_checks=3; report_only_policy_checks=5} | ConvertTo-Json
