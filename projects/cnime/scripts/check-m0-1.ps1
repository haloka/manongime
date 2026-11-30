[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$dllPath = Join-Path $projectRoot 'target\release\ime_tip_windows.dll'
$toolPath = Join-Path $projectRoot 'target\release\cnime-tipctl.exe'

Push-Location $projectRoot
try {
    cargo fmt --all -- --check
    if ($LASTEXITCODE -ne 0) { throw 'cargo fmt check failed' }

    cargo clippy --workspace --all-targets --offline -- -D warnings
    if ($LASTEXITCODE -ne 0) { throw 'cargo clippy failed' }

    cargo test --workspace --offline
    if ($LASTEXITCODE -ne 0) { throw 'cargo test failed' }

    cargo build --release -p ime-tip-windows -p cnime-tipctl -p cnime-lexicon --offline
    if ($LASTEXITCODE -ne 0) { throw 'release build failed' }

    & $toolPath self-check --dll $dllPath
    if ($LASTEXITCODE -ne 0) { throw 'TIP self-check failed' }

    . (Join-Path $projectRoot 'scripts\lib\m0-1-user-language.ps1')
    $expectedTipId = '0804:{98CC7BDB-F291-488C-A132-845D403D5DF9}{B960E341-D89C-4189-BA51-DF9BA1B7912F}'
    if ((Get-CnimeM01TipId) -cne $expectedTipId) {
        throw 'PowerShell switcher TIP identity differs from the Rust TSF identity'
    }

    pwsh -NoProfile -ExecutionPolicy Bypass -File (Join-Path $projectRoot 'scripts\test-m0-1-diagnostics.ps1') -Dll $dllPath
    if ($LASTEXITCODE -ne 0) { throw 'TIP diagnostic shared-memory probe failed' }

    $forbidden = @(
        'ExitProcess',
        'TerminateProcess',
        'RaiseFailFastException',
        'process::exit',
        'abort\('
    ) -join '|'
    & rg -n $forbidden `
        platforms/windows/crates/ime-tip-windows `
        core/crates/ime-core `
        core/crates/ime-types
    if ($LASTEXITCODE -eq 0) { throw 'TIP/core contains a forbidden host-termination call' }
    if ($LASTEXITCODE -ne 1) { throw 'forbidden-call scan failed' }

    $dumpbin = Get-ChildItem 'C:\Program Files\Microsoft Visual Studio' -Recurse -Filter dumpbin.exe -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -match '\\Hostx64\\x64\\dumpbin\.exe$' } |
        Sort-Object FullName -Descending |
        Select-Object -First 1
    if ($null -eq $dumpbin) { throw 'x64 dumpbin.exe not found' }

    $headers = & $dumpbin.FullName /headers $dllPath
    $headersText = $headers -join "`n"
    if ($LASTEXITCODE -ne 0 -or $headersText -notmatch '8664 machine \(x64\)') {
        throw 'dumpbin did not confirm an x64 DLL'
    }
    $exports = & $dumpbin.FullName /exports $dllPath
    $exportsText = $exports -join "`n"
    if ($LASTEXITCODE -ne 0 -or
        $exportsText -notmatch '\bDllGetClassObject\b' -or
        $exportsText -notmatch '\bDllCanUnloadNow\b') {
        throw 'required COM exports are missing'
    }

    pwsh -NoProfile -File (Join-Path $projectRoot 'scripts\check-docs.ps1')
    if ($LASTEXITCODE -ne 0) { throw 'documentation check failed' }

    foreach ($deploymentScript in @(
        'scripts\deploy-m0-1.ps1',
        'scripts\lib\m0-1-user-language.ps1',
        'scripts\install-m0-1.ps1',
        'scripts\update-m0-1.ps1',
        'scripts\uninstall-m0-1.ps1',
        'scripts\check-m0-1-registration-cycle.ps1',
        'scripts\run-m0-1-p0-smoke.ps1',
        'scripts\run-m0-1-focus-soak.ps1',
        'scripts\run-m0-1-composition-soak.ps1',
        'scripts\get-display-environment.ps1',
        'scripts\run-m0-2-mouse-round.ps1',
        'scripts\run-m0-2-display-round.ps1',
        'scripts\check-m0-3-boundaries.ps1',
        'scripts\run-m0-3-shell-smoke.ps1',
        'scripts\build-m0-4-lexicon.ps1',
        'scripts\check-m0-4-lexicon.ps1',
        'scripts\run-m0-4-search-smoke.ps1',
        'scripts\review-m0-4-notepad-smoke.ps1',
        'scripts\get-file-lock-owners.ps1',
        'scripts\check-m0-4-loaded-uninstall-repair.ps1',
        'scripts\test-m0-1-diagnostics.ps1'
    )) {
        $tokens = $null
        $parseErrors = $null
        [void][System.Management.Automation.Language.Parser]::ParseFile(
            (Join-Path $projectRoot $deploymentScript),
            [ref]$tokens,
            [ref]$parseErrors
        )
        if ($parseErrors.Count -gt 0) {
            throw "PowerShell parse failed: $deploymentScript"
        }
    }

    $hash = Get-FileHash -LiteralPath $dllPath -Algorithm SHA256
    Write-Host "M0.1 build-only gate passed: x64, exports, tests, Clippy, docs, no host-termination calls."
    Write-Host "DLL SHA-256: $($hash.Hash)"
    Write-Host 'Platform registration, signing and P0 host acceptance remain separate manual gates.'
}
finally {
    Pop-Location
}
