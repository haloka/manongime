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
    (Get-Date -Format 'yyyyMMdd-HHmmss') + '-q0-user-data'
)
New-Item -ItemType Directory -Path $output -Force | Out-Null
$testLog = Join-Path $output 'cargo-test.log'
$testOutput = @(
    Push-Location $projectRoot
    try {
        & $cargo test --offline -p ime-user-data 2>&1
        if ($LASTEXITCODE -ne 0) {
            throw 'Q0 local user-data core tests failed.'
        }
        & $cargo test --offline -p ime-host-windows user_data_store 2>&1
        if ($LASTEXITCODE -ne 0) {
            throw 'Q0 Windows user-data product backend tests failed.'
        }
    }
    finally {
        Pop-Location
    }
)
$exitCode = $LASTEXITCODE
$testOutput | Set-Content -LiteralPath $testLog -Encoding utf8
if ($exitCode -ne 0) {
    throw 'Q0 本地用户数据核心测试失败。'
}

$result = [ordered]@{
    schema = 'cnime-q0-user-data-v1'
    status = 'engineering-passed'
    product_backend = 'engineering-passed'
    product_integration = 'explicit-path-ready'
    product_quality_claim = $false
    passed_contracts = @(
        'explicit-term-immediate-retrieval',
        'source-scoped-import-replace-and-revoke',
        'stable-id-saturated-learning',
        'private-and-disabled-learning-suppression',
        'delete-downrank-and-clear',
        'bounded-versioned-crc-snapshot',
        'corruption-rejection',
        'windows-current-user-dpapi-envelope',
        'model-host-exclusive-single-writer',
        'copy-on-write-atomic-replacement',
        'backup-restore-and-corrupt-quarantine',
        'failed-transaction-keeps-last-good-snapshot'
    )
    intentionally_not_enabled = @(
        'default real-user profile path',
        'selection-learning IPC events',
        'settings UI and explicit import preview'
    )
    test_log = $testLog
    evidence_directory = $output
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
}
$result | ConvertTo-Json -Depth 8 |
    Set-Content -LiteralPath (Join-Path $output 'result.json') -Encoding utf8
$result | ConvertTo-Json -Depth 8
