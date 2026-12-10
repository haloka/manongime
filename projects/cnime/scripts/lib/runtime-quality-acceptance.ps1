# A disclosed, explicitly accepted content limitation is distinct from a passing gate.
# Bind that exception to an already measured Host, engine, input set, and failed result.
function Assert-CnimeAcceptedQualityFailures([object]$Current, [object]$Accepted, [object]$MeasurementException = $null,
    [ValidateSet('Strict','ReportOnly')][string]$LatencyPolicy = 'Strict') {
    if ($null -ne $MeasurementException -or $LatencyPolicy -eq 'ReportOnly') {
        . (Join-Path $PSScriptRoot 'runtime-measurement-exception.ps1')
        if ($null -ne $MeasurementException) { Assert-CnimeMeasurementExceptionBinding $MeasurementException $Accepted }
    }
    if ($Current.schema -ne 'cnime-runtime-release-quality-v1' -or
        $Accepted.schema -ne $Current.schema -or $Accepted.status -ne 'failed' -or
        $Current.candidate_view -ne 'primary' -or $Accepted.candidate_view -ne 'primary' -or
        $Current.host_sha256 -ne $Accepted.host_sha256 -or
        $Current.engine_manifest_sha256 -ne $Accepted.engine_manifest_sha256 -or
        @($Current.suites).Count -ne @($Accepted.suites).Count) {
        throw 'Known-failure acceptance does not match the measured Host/engine/suites.'
    }
    foreach ($suite in $Current.suites) {
        $prior = @($Accepted.suites | Where-Object { $_.suite -eq $suite.suite })
        if ($prior.Count -ne 1) { throw "Missing accepted quality suite: $($suite.suite)" }
        $actual = $suite.detail
        $baseline = $prior[0].detail
        foreach ($report in @($actual, $baseline)) {
            if ($null -eq $report -or $report.measurement_complete -ne $true -or
                ($report.latency_status -ne 'passed' -and $null -eq $MeasurementException -and $LatencyPolicy -ne 'ReportOnly') -or
                $report.latency_status -notin @('passed','failed') -or $report.input_mode -ne 'incremental' -or
                $report.trace_enabled -ne $false -or
                $report.host_sha256 -ne $Current.host_sha256 -or
                $report.engine_manifest_sha256 -ne $Current.engine_manifest_sha256 -or
                @($report.cases).Count -ne $report.case_count -or
                @($report.cases.case_id | Sort-Object -Unique).Count -ne $report.case_count -or
                ($null -eq $MeasurementException -and $LatencyPolicy -ne 'ReportOnly' -and @($report.cases | Where-Object {
                    $null -eq $_.engine_elapsed_us -or $_.deadline_exceeded -ne $false -or
                    $_.incremental_deadline_steps -ne 0
                }).Count -ne 0)) {
                throw "Incomplete, unbound, or late quality measurements: $($suite.suite)"
            }
        }
        if ($actual.cases_sha256 -ne $baseline.cases_sha256 -or $actual.case_count -ne $baseline.case_count -or
            $suite.exit_code -notin @(0, 1)) { throw "Changed quality inputs: $($suite.suite)" }
        foreach ($case in $actual.cases) {
            $previous = @($baseline.cases | Where-Object { $_.case_id -eq $case.case_id })
            if ($previous.Count -ne 1 -or $previous[0].target -ne $case.target) {
                throw "Changed quality case: $($case.case_id)"
            }
            if ($null -ne $MeasurementException -or $LatencyPolicy -eq 'ReportOnly') {
                Assert-CnimeMeasurementCase $suite $case $MeasurementException -LatencyPolicy $LatencyPolicy
                Assert-CnimeMeasurementCase $prior[0] $previous[0] $MeasurementException -LatencyPolicy $LatencyPolicy
                foreach ($field in @('forbidden_complete','missing_partial','missing_complete')) {
                    foreach ($item in @($case.$field)) {
                        $value = ConvertTo-Json -InputObject $item -Compress -Depth 6
                        if ($value -notin @($previous[0].$field | ForEach-Object { ConvertTo-Json -InputObject $_ -Compress -Depth 6 })) {
                            throw "New candidate contract failure: $($case.case_id) / $field"
                        }
                    }
                }
                foreach ($field in @('complete_count_ok','resolution_ok')) {
                    if ($case.$field -eq $false -and $previous[0].$field -ne $false) { throw "New candidate contract failure: $($case.case_id) / $field" }
                }
            }
            if (-not $case.passed -and ($previous[0].passed -or
                $case.rank -ne $previous[0].rank -or $case.top1 -ne $previous[0].top1)) {
                throw "New or changed content failure: $($case.case_id)"
            }
        }
    }
}
