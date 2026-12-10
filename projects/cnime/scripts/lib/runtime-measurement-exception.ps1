# Explicit deployment consent does not turn a failed measurement into a pass.
# Scope the exception to a frozen report, artifact identity, case and raw prefix.
function Assert-CnimeMeasurementExceptionBinding([object]$Exception, [object]$Accepted) {
    if ($Exception.schema -ne 'cnime-known-measurement-exception-v1' -or
        $Exception.host_sha256 -ne $Accepted.host_sha256 -or
        $Exception.engine_manifest_sha256 -ne $Accepted.engine_manifest_sha256 -or
        [string]::IsNullOrWhiteSpace($Exception.authorization) -or
        @($Exception.cases).Count -eq 0) { throw 'Invalid or unbound measurement exception.' }
    $keys = @($Exception.cases | ForEach-Object { $_.suite + '/' + $_.case_id })
    if (@($keys | Sort-Object -Unique).Count -ne $keys.Count) { throw 'Duplicate exception case.' }
    foreach ($entry in $Exception.cases) {
        $suites = @($Accepted.suites | Where-Object suite -eq $entry.suite)
        $cases = @($suites.detail.cases | Where-Object case_id -eq $entry.case_id)
        if ($suites.Count -ne 1 -or $cases.Count -ne 1 -or
            $entry.kind -notin @('deadline','unsupported_input')) { throw 'Unknown measurement exception case.' }
        $case = $cases[0]
        if ($entry.kind -eq 'unsupported_input') {
            if ($null -ne $case.engine_elapsed_us) { throw 'Exception input was measured in the accepted report.' }
        } else {
            if ($entry.final_request -ne [bool]$case.deadline_exceeded -or
                @($entry.prefixes).Count -ne $case.incremental_deadline_steps -or
                (-not $entry.final_request -and @($entry.prefixes).Count -eq 0)) {
                throw 'Exception differs from accepted deadline failures.'
            }
            foreach ($step in $entry.prefixes) {
                if (@($case.incremental_deadlines | Where-Object {
                    $_.raw_pinyin -ceq $step.raw_pinyin -and $_.input_bytes -eq $step.input_bytes
                }).Count -ne 1) { throw 'Exception names an unobserved late prefix.' }
            }
        }
    }
}

function Assert-CnimeMeasurementCase([object]$Suite, [object]$Case, [object]$Exception,
    [ValidateSet('Strict','ReportOnly')][string]$LatencyPolicy = 'Strict') {
    $allowed = @($Exception.cases | Where-Object { $_.suite -eq $Suite.suite -and $_.case_id -eq $Case.case_id })
    if ($null -eq $Case.engine_elapsed_us) {
        if ($allowed.Count -ne 1 -or $allowed[0].kind -ne 'unsupported_input' -or
            $Case.passed -ne $false -or $null -ne $Case.rank -or $Case.top1 -ne '' -or
            $null -ne $Case.deadline_exceeded -or $Case.incremental_deadline_steps -ne 0) {
            throw "New or invalid unmeasured case: $($Case.case_id)"
        }
        $path = Join-Path (Split-Path -Parent $Suite.report) 'predictions.jsonl'
        $rows = @(Get-Content -LiteralPath $path | ForEach-Object { $_ | ConvertFrom-Json } |
            Where-Object case_id -eq $Case.case_id)
        if ($rows.Count -ne 1 -or $rows[0].status -ne 'unsupported_input' -or
            $rows[0].generation -ne $Exception.generation_id -or @($rows[0].primary).Count -ne 0) {
            throw "Missing original unsupported-input evidence: $($Case.case_id)"
        }
        return
    }
    if ($Case.engine_elapsed_us -lt 0 -or $Case.deadline_exceeded -notin @($true,$false) -or
        $Case.incremental_deadline_steps -ne @($Case.incremental_deadlines).Count) {
        throw "Incomplete measurement: $($Case.case_id)"
    }
    if ($LatencyPolicy -eq 'ReportOnly') {
        # User-authorized advisory timing still requires an actual, coherent result.
        # Missing input measurements continue to require their explicit evidence above.
        foreach ($step in @($Case.incremental_deadlines)) {
            if ([string]::IsNullOrWhiteSpace($step.raw_pinyin) -or
                ($step.engine_elapsed_us -le 45000 -and $step.roundtrip_us -le 45000)) {
                throw "Invalid recorded deadline: $($Case.case_id)"
            }
        }
        return
    }
    if ($Case.deadline_exceeded -eq $true -or $Case.engine_elapsed_us -gt 45000) {
        if ($allowed.Count -ne 1 -or $allowed[0].kind -ne 'deadline' -or $allowed[0].final_request -ne $true) {
            throw "New final-request deadline failure: $($Case.case_id)"
        }
    }
    foreach ($step in @($Case.incremental_deadlines)) {
        if ($allowed.Count -ne 1 -or $allowed[0].kind -ne 'deadline' -or
            [string]::IsNullOrWhiteSpace($step.raw_pinyin) -or
            ($step.engine_elapsed_us -le 45000 -and $step.roundtrip_us -le 45000) -or
            @($allowed[0].prefixes | Where-Object {
                $_.raw_pinyin -ceq $step.raw_pinyin -and $_.input_bytes -eq $step.input_bytes
            }).Count -ne 1) { throw "New late input prefix: $($Case.case_id)" }
    }
}
