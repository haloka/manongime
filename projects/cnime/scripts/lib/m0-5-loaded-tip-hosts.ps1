function Resolve-CnimeM05ComparablePath([string]$Path) {
    if ([string]::IsNullOrWhiteSpace($Path)) {
        return $null
    }
    return [IO.Path]::GetFullPath($Path).TrimEnd('\')
}

function Compare-CnimeM05LoadedTipHosts(
    [string]$ExpectedDll,
    [object[]]$LoadedHosts
) {
    $expected = Resolve-CnimeM05ComparablePath $ExpectedDll
    $current = [System.Collections.Generic.List[object]]::new()
    $stale = [System.Collections.Generic.List[object]]::new()

    foreach ($hostEntry in @($LoadedHosts)) {
        $loadedDll = Resolve-CnimeM05ComparablePath ([string]$hostEntry.loaded_dll)
        $entry = [pscustomobject][ordered]@{
            process_name = [string]$hostEntry.process_name
            process_id = [int]$hostEntry.process_id
            loaded_dll = $loadedDll
        }
        if (-not [string]::IsNullOrWhiteSpace($expected) -and
            [string]::Equals(
                $loadedDll,
                $expected,
                [StringComparison]::OrdinalIgnoreCase
            )) {
            $current.Add($entry)
        }
        else {
            $stale.Add($entry)
        }
    }

    return [pscustomobject][ordered]@{
        expected_dll = $expected
        scanned_host_count = @($LoadedHosts).Count
        current_hosts = @($current)
        stale_hosts = @($stale)
        restart_required = $stale.Count -gt 0
    }
}

function Get-CnimeM05LoadedTipHostScan([string]$ExpectedDll) {
    $loadedHosts = [System.Collections.Generic.List[object]]::new()
    $scanErrors = [System.Collections.Generic.List[object]]::new()
    $sessionId = [Diagnostics.Process]::GetCurrentProcess().SessionId
    $sessionProcesses = @(
        Get-Process | Where-Object { $_.SessionId -eq $sessionId }
    )

    foreach ($process in $sessionProcesses) {
        try {
            foreach ($module in @($process.Modules)) {
                if ([string]$module.ModuleName -inotmatch '^(?:ime_tip_windows|MaNongImeTip)\.dll$') {
                    continue
                }
                $loadedHosts.Add([pscustomobject][ordered]@{
                    process_name = [string]$process.ProcessName
                    process_id = [int]$process.Id
                    loaded_dll = [string]$module.FileName
                })
            }
        }
        catch {
            $scanErrors.Add([pscustomobject][ordered]@{
                process_name = [string]$process.ProcessName
                process_id = [int]$process.Id
                error = [string]$_.Exception.Message
            })
        }
    }

    $comparison = Compare-CnimeM05LoadedTipHosts `
        -ExpectedDll $ExpectedDll `
        -LoadedHosts @($loadedHosts)
    return [pscustomobject][ordered]@{
        expected_dll = [string]$comparison.expected_dll
        session_id = $sessionId
        scanned_process_count = $sessionProcesses.Count
        loaded_host_count = [int]$comparison.scanned_host_count
        current_hosts = @($comparison.current_hosts)
        stale_hosts = @($comparison.stale_hosts)
        restart_required = [bool]$comparison.restart_required
        scan_error_count = $scanErrors.Count
        scan_errors = @($scanErrors)
    }
}
