[CmdletBinding()]
param(
    [string]$OutputRoot
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$cargo = (Get-Command cargo -ErrorAction Stop).Source
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $projectRoot 'artifacts\quality'
}
$output = Join-Path ([IO.Path]::GetFullPath($OutputRoot)) (
    (Get-Date -Format 'yyyyMMdd-HHmmss') + '-q0-generation-boundary'
)
New-Item -ItemType Directory -Path $output -Force | Out-Null
$testLog = Join-Path $output 'cargo-test.log'
Push-Location $projectRoot
try {
    $testOutput = @(& $cargo test --offline -p ime-model-api 'generation_' 2>&1)
    $exitCode = $LASTEXITCODE
}
finally {
    Pop-Location
}
$testOutput | Set-Content -LiteralPath $testLog -Encoding utf8
if ($exitCode -ne 0) {
    throw 'Q0 端侧生成边界测试失败。'
}

$result = [ordered]@{
    schema = 'cnime-q0-generation-boundary-v1'
    status = 'engineering-passed'
    experiment_authorization = 'blocked-foundations-not-ready'
    product_enabled = $false
    model_downloaded = $false
    model_deployed = $false
    boundaries = @(
        'keystroke-path-invocation-forbidden',
        'explicit-user-command-only',
        'joint-ranker-user-data-foundations-required',
        'optional-pack-hash-and-license-required',
        'working-set-and-cold-start-hard-gates',
        'bounded-input-output-and-deadline',
        'proposal-cannot-commit-without-second-user-confirmation',
        'generation-response-is-not-a-rank-response'
    )
    current_blockers = @(
        'formal ranker is not promoted on real multi-domain data',
        'Windows protected user-data integration is not complete'
    )
    test_log = $testLog
    evidence_directory = $output
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
}
$result | ConvertTo-Json -Depth 8 |
    Set-Content -LiteralPath (Join-Path $output 'result.json') -Encoding utf8
$result | ConvertTo-Json -Depth 8
