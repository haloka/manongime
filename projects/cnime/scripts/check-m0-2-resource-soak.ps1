[CmdletBinding()]
param(
    [string]$OutputRoot
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $projectRoot 'artifacts\m0-2'
}

$runId = '{0}-component-resource-100' -f (Get-Date -Format 'yyyyMMdd-HHmmss')
$artifactDir = Join-Path $OutputRoot $runId
New-Item -ItemType Directory -Path $artifactDir -Force | Out-Null
$testLog = Join-Path $artifactDir 'cargo-test.txt'

Push-Location $projectRoot
try {
    $testOutput = & cargo test -p ime-tip-windows 'lifecycle_100' -- --nocapture 2>&1
    $testExitCode = $LASTEXITCODE
    $testOutput | Set-Content -LiteralPath $testLog -Encoding utf8
}
finally {
    Pop-Location
}

$passed = $testExitCode -eq 0
$summary = [ordered]@{
    schema_version = 1
    run_id = $runId
    milestone = 'M0.2f'
    scope = '100-cycle candidate lifecycle resource gate'
    artifact_dir = $artifactDir
    status = if ($passed) { 'passed' } else { 'failed' }
    cycles = 100
    test_exit_code = $testExitCode
    assertions = [ordered]@{
        logical_uielement_begin_update_end_100 = $passed
        hidden_candidate_hwnd_create_destroy_100 = $passed
        candidate_uielement_counter_returns_zero_each_cycle = $passed
        candidate_window_counter_returns_zero_each_cycle = $passed
        pointer_capture_counter_returns_zero_each_cycle = $passed
        process_gdi_object_count_has_no_positive_drift = $passed
        process_user_object_count_has_no_positive_drift = $passed
    }
    limitation = 'M0.2 short soak; longer-duration stability remains a pre-release gate.'
    evidence = 'cargo-test.txt'
}
$summary | ConvertTo-Json -Depth 6 |
    Set-Content -LiteralPath (Join-Path $artifactDir 'summary.json') -Encoding utf8

@"
# M0.2f 候选生命周期 100 次资源门禁

- 结果：$(if ($passed) { '通过' } else { '失败' })
- 逻辑 UIElement Begin/Update/End：100 次。
- 隐藏候选 HWND 创建/销毁：100 次。
- 每轮候选 UIElement、候选 HWND、pointer capture 计数归零。
- 测试进程 GDI/USER 对象数在 100 次后不高于起始值（并行测试释放导致下降是安全的）。
- 这是 M0.2 技术验证短压力；更长时稳定性留到发布前。

原始输出见 `cargo-test.txt`，结构化结论见 `summary.json`。
"@ | Set-Content -LiteralPath (Join-Path $artifactDir 'review.md') -Encoding utf8

if (-not $passed) {
    throw "M0.2 resource soak failed; evidence: $artifactDir"
}

$summary | ConvertTo-Json -Depth 6
