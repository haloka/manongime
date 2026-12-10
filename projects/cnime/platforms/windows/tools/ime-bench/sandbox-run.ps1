[CmdletBinding()]
param(
    [string]$Kit = 'C:\bench\kit',
    [string]$Results = 'C:\bench\results'
)

# Runs inside Windows Sandbox for the black-box benchmark (docs/125); the logon command that
# scripts\run-ime-bench-sandbox.ps1 writes starts it. The sandbox has no network, so every input
# method runs offline. It adds Microsoft Pinyin to the language list, installs the competitor and
# this project's input method from the read-only kit, chooses for each input method how its
# candidate list can be read, runs ImeBench over every case, and leaves the results and done.json
# in the mapped results folder for the host.
$ErrorActionPreference = 'Stop'
Start-Transcript -LiteralPath (Join-Path $Results 'sandbox-transcript.txt') | Out-Null
$kitSettings = Get-Content -LiteralPath (Join-Path $Kit 'kit.json') -Raw -Encoding utf8 | ConvertFrom-Json
$bench = Join-Path $Kit 'ImeBench.exe'
$started = Get-Date
$record = [ordered]@{
    started_utc = $started.ToUniversalTime().ToString('o')
    os_build = [Environment]::OSVersion.Version.ToString()
    user = [Security.Principal.WindowsIdentity]::GetCurrent().Name
    language_list = $null
    installs = [ordered]@{}
    input_methods = @()
}

function Set-Status([string]$Phase) {
    $status = [ordered]@{ phase = $Phase; at_utc = [DateTime]::UtcNow.ToString('o') }
    $status | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $Results 'status.json') -Encoding utf8
    Write-Host "[$((Get-Date).ToString('HH:mm:ss'))] $Phase"
}

function Format-Arguments([string[]]$Arguments) {
    ($Arguments | ForEach-Object { if ($_ -match '\s') { '"' + $_ + '"' } else { $_ } }) -join ' '
}

# Start-Process returns before a GUI program exits; the handle is read first so ExitCode survives.
function Invoke-Program([string]$Path, [string[]]$Arguments, [int]$TimeoutMinutes) {
    $process = Start-Process -FilePath $Path -ArgumentList (Format-Arguments $Arguments) -PassThru
    $null = $process.Handle
    if (-not $process.WaitForExit($TimeoutMinutes * 60000)) {
        $process.Kill()
        return 'timeout'
    }
    $process.ExitCode
}

function Find-Profile([string]$Name) {
    $tips = 'HKLM:\SOFTWARE\Microsoft\CTF\TIP'
    foreach ($clsid in Get-ChildItem -LiteralPath $tips -ErrorAction SilentlyContinue) {
        $language = Join-Path $clsid.PSPath 'LanguageProfile\0x00000804'
        if (-not (Test-Path -LiteralPath $language)) { continue }
        foreach ($item in Get-ChildItem -LiteralPath $language) {
            $description = [string](Get-ItemProperty -LiteralPath $item.PSPath -Name Description -ErrorAction SilentlyContinue).Description
            if ($description -like "*$Name*" -or $clsid.PSChildName -eq $Name) { return $description }
        }
    }
    $null
}

function Wait-Profile([string]$Name, [int]$Minutes) {
    $deadline = (Get-Date).AddMinutes($Minutes)
    while ((Get-Date) -lt $deadline) {
        $found = Find-Profile $Name
        if ($found) { return $found }
        Start-Sleep -Seconds 5
    }
    $null
}

# The share of the probe cases whose target is on the first page.
function Measure-Hits([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return 0 }
    $hits = 0
    foreach ($line in Get-Content -LiteralPath $Path -Encoding utf8) {
        $item = $line | ConvertFrom-Json
        if ($item.kind -eq 'case' -and @($item.page | Select-Object -First 5) -ccontains $item.target) { $hits++ }
    }
    $hits
}

try {
    # Microsoft Pinyin first, so that the installers below add their own entries to this list.
    Set-Status 'language-list'
    try {
        $tip = '0804:{81D4E9C9-1D3B-41BC-9E6C-4B40BF79E35E}{FA550B04-5AD7-411F-A5AC-CA038EC515D7}'
        $list = Get-WinUserLanguageList
        if (-not ($list | Where-Object LanguageTag -eq 'zh-Hans-CN')) { $list.Add('zh-Hans-CN') }
        $chinese = $list | Where-Object LanguageTag -eq 'zh-Hans-CN' | Select-Object -First 1
        if ($chinese.InputMethodTips -notcontains $tip) { $chinese.InputMethodTips.Add($tip) }
        Set-WinUserLanguageList -LanguageList $list -Force
        $record.language_list = @((Get-WinUserLanguageList) | ForEach-Object { "$($_.LanguageTag): $($_.InputMethodTips -join ', ')" })
    }
    catch { $record.language_list = "failed: $($_.Exception.Message)" }

    # The competitor's NSIS installer is asked to run silently; if it shows its window anyway, a
    # person can finish it in the sandbox while this waits for its text service to appear.
    Set-Status 'install-competitor'
    $competitor = $kitSettings.input_methods | Where-Object role -eq 'competitor' | Select-Object -First 1
    $exit = Invoke-Program (Join-Path $Kit $competitor.installer) @('/S') 30
    $registered = Wait-Profile $competitor.profile 20
    $version = Get-ItemProperty -Path 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*', 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*' -ErrorAction SilentlyContinue |
        Where-Object { $_.DisplayName -like "*$($competitor.profile)*" } | Select-Object -First 1
    $record.installs[$competitor.name] = [ordered]@{ exit_code = $exit; registered = $registered; display_name = $version.DisplayName; version = $version.DisplayVersion }
    Start-Sleep -Seconds 20

    Set-Status 'install-cnime'
    $ours = $kitSettings.input_methods | Where-Object role -eq 'subject' | Select-Object -First 1
    $setupLog = Join-Path $Results 'setup-install'
    $exit = Invoke-Program (Join-Path $Kit $ours.installer) @('--install', $setupLog) 30
    $setupResult = $null
    if (Test-Path -LiteralPath (Join-Path $setupLog 'result.json')) {
        $setupResult = Get-Content -LiteralPath (Join-Path $setupLog 'result.json') -Raw -Encoding utf8 | ConvertFrom-Json
    }
    $record.installs[$ours.name] = [ordered]@{
        exit_code = $exit; registered = (Wait-Profile $ours.profile 2); version = $setupResult.version; payload_id = $setupResult.payload_id; error = $setupResult.error
    }
    Start-Sleep -Seconds 20

    foreach ($method in $kitSettings.input_methods) {
        $entry = [ordered]@{ name = $method.name; profile = $method.profile; registered = (Find-Profile $method.profile); probe = [ordered]@{}; mode = $null; exit_code = $null; minutes = $null; error = $null }
        $record.input_methods += $entry
        if (-not $entry.registered) { $entry.error = 'not registered'; continue }

        # Some input methods keep the candidate-list element current only when they are asked
        # not to draw their own window; the visible mode is kept whenever it reads as well.
        Set-Status "probe-$($method.name)"
        $probeRoot = Join-Path $Results 'probe'
        New-Item -ItemType Directory -Force -Path $probeRoot | Out-Null
        foreach ($mode in 'visible', 'uiless') {
            $out = Join-Path $probeRoot "$($method.name)-$mode.jsonl"
            $arguments = @('--profile', $method.profile, '--cases', (Join-Path $Kit $kitSettings.probe_cases), '--out', $out)
            if ($mode -eq 'uiless') { $arguments += '--uiless' }
            $null = Invoke-Program $bench $arguments 5
            $entry.probe[$mode] = Measure-Hits $out
            if ($mode -eq 'visible' -and $entry.probe.visible -ge 4) { break }
        }
        $entry.mode = if ($entry.probe.Contains('uiless') -and $entry.probe.uiless -gt $entry.probe.visible) { 'uiless' } else { 'visible' }
        if ($entry.probe[$entry.mode] -eq 0) { $entry.mode = $null; $entry.error = 'no candidate page in either mode'; continue }

        Set-Status "run-$($method.name)"
        $arguments = @('--profile', $method.profile, '--cases', (Join-Path $Kit $kitSettings.cases), '--out', (Join-Path $Results "$($method.name).jsonl"), '--with-context')
        if ($entry.mode -eq 'uiless') { $arguments += '--uiless' }
        $runStarted = Get-Date
        $entry.exit_code = Invoke-Program $bench $arguments $kitSettings.run_timeout_minutes
        $entry.minutes = [Math]::Round(((Get-Date) - $runStarted).TotalMinutes, 1)
        $errorFile = Join-Path $Results "$($method.name).jsonl.error.txt"
        if (Test-Path -LiteralPath $errorFile) { $entry.error = (Get-Content -LiteralPath $errorFile -Raw -Encoding utf8) }
    }
    $record.finished_utc = [DateTime]::UtcNow.ToString('o')
    $record | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath (Join-Path $Results 'done.json') -Encoding utf8
    Set-Status 'done'
}
catch {
    $record.failed = "$_`n$($_.ScriptStackTrace)"
    $record | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath (Join-Path $Results 'failed.json') -Encoding utf8
    Set-Status 'failed'
}
finally {
    Stop-Transcript | Out-Null
    if (-not $kitSettings.keep_open) { shutdown.exe /s /t 10 }
}
