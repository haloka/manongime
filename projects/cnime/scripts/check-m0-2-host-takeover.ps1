[CmdletBinding()]
param(
    [string]$OutputRoot
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $projectRoot 'artifacts\m0-2'
}

$runId = '{0}-component-host-takeover' -f (Get-Date -Format 'yyyyMMdd-HHmmss')
$artifactDir = Join-Path $OutputRoot $runId
New-Item -ItemType Directory -Path $artifactDir -Force | Out-Null
$testLog = Join-Path $artifactDir 'cargo-test.txt'

Push-Location $projectRoot
try {
    $testOutput = & cargo test -p ime-tip-windows 'candidate_ui::tests::host_' `
        -- --nocapture 2>&1
    $testExitCode = $LASTEXITCODE
    $testOutput | Set-Content -LiteralPath $testLog -Encoding utf8
}
finally {
    Pop-Location
}

$releaseDll = Join-Path $projectRoot 'target\release\ime_tip_windows.dll'
$releaseHash = if (Test-Path -LiteralPath $releaseDll -PathType Leaf) {
    (Get-FileHash -LiteralPath $releaseDll -Algorithm SHA256).Hash.ToUpperInvariant()
}
else {
    $null
}

$passed = $testExitCode -eq 0
$summary = [ordered]@{
    schema_version = 1
    run_id = $runId
    milestone = 'M0.2e'
    scope = 'TSF host takeover component gate'
    artifact_dir = $artifactDir
    status = if ($passed) { 'passed' } else { 'failed' }
    test_exit_code = $testExitCode
    assertions = [ordered]@{
        host_show_false_preserves_logical_uielement = $passed
        fallback_candidate_hwnd_count_stays_zero = $passed
        host_reads_and_updates_candidate_data = $passed
        end_uielement_is_at_most_once = $passed
        candidate_uielement_and_window_counts_return_zero = $passed
        begin_failure_leaks_no_candidate_objects = $passed
        update_failure_ends_once_and_releases_candidate_objects = $passed
    }
    deferred = @(
        'UI Automation provider',
        'Narrator validation',
        'theme and high-contrast acceptance'
    )
    release_dll = if ($releaseHash) { $releaseDll } else { $null }
    release_sha256 = $releaseHash
    evidence = 'cargo-test.txt'
}
$summary | ConvertTo-Json -Depth 6 |
    Set-Content -LiteralPath (Join-Path $artifactDir 'summary.json') -Encoding utf8

@"
# M0.2e TSF 宿主接管组件门禁

- 结果：$(if ($passed) { '通过' } else { '失败' })
- 宿主返回 `show = FALSE` 后保留逻辑 UIElement，且不创建备用候选 HWND。
- 宿主可以读取并接收候选更新；EndUIElement 至多一次。
- 结束后候选 UIElement 与候选 HWND 计数归零。
- UI Automation、Narrator、主题/高对比度专项已延期，不属于本门禁。

原始输出见 `cargo-test.txt`，结构化结论见 `summary.json`。
"@ | Set-Content -LiteralPath (Join-Path $artifactDir 'review.md') -Encoding utf8

if (-not $passed) {
    throw "M0.2 host takeover component gate failed; evidence: $artifactDir"
}

$summary | ConvertTo-Json -Depth 6
