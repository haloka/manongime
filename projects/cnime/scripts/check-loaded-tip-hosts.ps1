[CmdletBinding()]
param(
    [string]$InstallRoot = (Join-Path $env:ProgramFiles 'MaNongIme'),
    [switch]$Json
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'lib\m0-5-loaded-tip-hosts.ps1')

$statePath = Join-Path ([IO.Path]::GetFullPath($InstallRoot)) 'install-state.json'
if (-not (Test-Path -LiteralPath $statePath -PathType Leaf)) {
    throw "CNIME install state does not exist: $statePath"
}
$state = Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
$expectedDll = [string]$state.current_dll
if ([string]::IsNullOrWhiteSpace($expectedDll)) {
    throw "CNIME install state has no current_dll: $statePath"
}

$scan = Get-CnimeM05LoadedTipHostScan $expectedDll
if ($Json) {
    $scan | ConvertTo-Json -Depth 8
    return
}

Write-Host "当前注册 DLL：$($scan.expected_dll)"
if ($scan.loaded_host_count -eq 0) {
    Write-Host '当前会话未发现加载 CNIME TIP 的应用。'
}
foreach ($hostEntry in @($scan.current_hosts)) {
    Write-Host (
        "已加载当前版本：{0} (PID {1})" -f
        $hostEntry.process_name,
        $hostEntry.process_id
    )
}
foreach ($hostEntry in @($scan.stale_hosts)) {
    Write-Warning (
        "{0} (PID {1}) 仍加载旧版 CNIME，需要保存内容并完整退出后重新打开。旧 DLL：{2}" -f
        $hostEntry.process_name,
        $hostEntry.process_id,
        $hostEntry.loaded_dll
    )
}
if ($scan.scan_error_count -gt 0) {
    Write-Host "有 $($scan.scan_error_count) 个受保护进程无法读取模块；这不会终止应用或改变系统状态。"
}
