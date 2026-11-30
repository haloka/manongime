[CmdletBinding()]
param(
    # This project's offline installer (scripts\build-windows-installer.ps1).
    [Parameter(Mandatory = $true)][string]$Setup,
    # The competitor's offline installer; it is installed only inside the sandbox.
    [Parameter(Mandatory = $true)][string]$Competitor,
    [string]$CompetitorProfile = '搜狗',
    [string]$Cases,
    [string]$OutputRoot = (Join-Path $PSScriptRoot ('..\artifacts\ime-bench\run-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))),
    [int]$MemoryMB = 8192,
    [int]$RunTimeoutMinutes = 150,
    [int]$WaitHours = 8,
    [switch]$KeepOpen,
    [switch]$NoWait
)

# The black-box benchmark against other input methods (docs/125). Everything that installs or
# types runs in a disposable Windows Sandbox without network: this machine's input methods,
# keyboard focus and language list are not touched, and the competitor runs offline. The kit
# holds ImeBench, both installers and the cases; the sandbox writes the results back, and the
# summary is scored here. The competitor's candidates serve evaluation and diagnosis only and
# never become lexicon entries or training labels.
$ErrorActionPreference = 'Stop'
$project = Split-Path $PSScriptRoot -Parent
$sandbox = Join-Path $env:WINDIR 'System32\WindowsSandbox.exe'
if (-not (Test-Path -LiteralPath $sandbox)) {
    throw 'Windows Sandbox is not enabled. As an administrator run: Enable-WindowsOptionalFeature -Online -FeatureName Containers-DisposableClientVM -All, then restart.'
}
if (-not $Cases) {
    $latest = Get-ChildItem -LiteralPath (Join-Path $project 'artifacts\ime-bench') -Directory -Filter 'cases-*' | Sort-Object Name | Select-Object -Last 1
    if (-not $latest) { throw 'No cases; run scripts\build-ime-bench-cases.ps1 first.' }
    $Cases = Join-Path $latest.FullName 'cases.jsonl'
}
$Setup = (Resolve-Path -LiteralPath $Setup).Path
$Competitor = (Resolve-Path -LiteralPath $Competitor).Path
$Cases = (Resolve-Path -LiteralPath $Cases).Path
$OutputRoot = [IO.Path]::GetFullPath($OutputRoot)
if (Test-Path -LiteralPath $OutputRoot) { throw 'Choose a new output directory.' }
$kit = Join-Path $OutputRoot 'kit'
$results = Join-Path $OutputRoot 'results'
New-Item -ItemType Directory -Path $kit, $results | Out-Null

$tools = Join-Path $project 'platforms\windows\tools\ime-bench'
$compiler = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
& $compiler /nologo /codepage:65001 /platform:x64 /optimize+ /warnaserror+ /target:exe `
    /reference:System.Web.Extensions.dll /reference:System.Windows.Forms.dll /reference:System.Drawing.dll `
    "/out:$(Join-Path $kit 'ImeBench.exe')" (Join-Path $tools 'ImeBench.cs')
if ($LASTEXITCODE -ne 0) { throw 'ImeBench did not compile.' }
Copy-Item -LiteralPath (Join-Path $tools 'sandbox-run.ps1') -Destination $kit
Copy-Item -LiteralPath $Setup -Destination (Join-Path $kit 'Setup.exe')
Copy-Item -LiteralPath $Competitor -Destination (Join-Path $kit 'competitor-setup.exe')
Copy-Item -LiteralPath $Cases -Destination (Join-Path $kit 'cases.jsonl')

# Words every input method gets right; they only decide how its candidate list is read.
$probe = @(
    @{ case_id = 'probe-nihao'; set = 'probe'; context = ''; target = '你好'; keys = 'nihao' },
    @{ case_id = 'probe-xiexie'; set = 'probe'; context = ''; target = '谢谢'; keys = 'xiexie' },
    @{ case_id = 'probe-women'; set = 'probe'; context = ''; target = '我们'; keys = 'women' },
    @{ case_id = 'probe-jintian'; set = 'probe'; context = ''; target = '今天'; keys = 'jintian' },
    @{ case_id = 'probe-zhongguo'; set = 'probe'; context = ''; target = '中国'; keys = 'zhongguo' }
)
[IO.File]::WriteAllLines((Join-Path $kit 'probe-cases.jsonl'), [string[]]@($probe | ForEach-Object { $_ | ConvertTo-Json -Compress }), [Text.UTF8Encoding]::new($false))
$kitSettings = [ordered]@{
    cases = 'cases.jsonl'
    probe_cases = 'probe-cases.jsonl'
    run_timeout_minutes = $RunTimeoutMinutes
    keep_open = [bool]$KeepOpen
    input_methods = @(
        [ordered]@{ name = 'competitor'; role = 'competitor'; profile = $CompetitorProfile; installer = 'competitor-setup.exe' },
        [ordered]@{ name = 'cnime'; role = 'subject'; profile = '{98CC7BDB-F291-488C-A132-845D403D5DF9}'; installer = 'Setup.exe' },
        [ordered]@{ name = 'mspy'; role = 'reference'; profile = '{81D4E9C9-1D3B-41BC-9E6C-4B40BF79E35E}' }
    )
}
$kitSettings | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $kit 'kit.json') -Encoding utf8

$run = [ordered]@{
    schema = 'cnime-ime-bench-run-v1'
    created_utc = [DateTime]::UtcNow.ToString('o')
    setup = [ordered]@{ path = $Setup; sha256 = (Get-FileHash -LiteralPath $Setup -Algorithm SHA256).Hash }
    competitor = [ordered]@{ path = $Competitor; sha256 = (Get-FileHash -LiteralPath $Competitor -Algorithm SHA256).Hash; profile = $CompetitorProfile }
    cases = [ordered]@{ path = $Cases; sha256 = (Get-FileHash -LiteralPath $Cases -Algorithm SHA256).Hash }
    memory_mb = $MemoryMB
}
$run | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $OutputRoot 'run.json') -Encoding utf8

$wsb = Join-Path $OutputRoot 'bench.wsb'
$escape = [Security.SecurityElement]
@"
<Configuration>
  <Networking>Disable</Networking>
  <MemoryInMB>$MemoryMB</MemoryInMB>
  <ClipboardRedirection>Disable</ClipboardRedirection>
  <PrinterRedirection>Disable</PrinterRedirection>
  <AudioInput>Disable</AudioInput>
  <VideoInput>Disable</VideoInput>
  <MappedFolders>
    <MappedFolder>
      <HostFolder>$($escape::Escape($kit))</HostFolder>
      <SandboxFolder>C:\bench\kit</SandboxFolder>
      <ReadOnly>true</ReadOnly>
    </MappedFolder>
    <MappedFolder>
      <HostFolder>$($escape::Escape($results))</HostFolder>
      <SandboxFolder>C:\bench\results</SandboxFolder>
      <ReadOnly>false</ReadOnly>
    </MappedFolder>
  </MappedFolders>
  <LogonCommand>
    <Command>powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\bench\kit\sandbox-run.ps1</Command>
  </LogonCommand>
</Configuration>
"@ | Set-Content -LiteralPath $wsb -Encoding utf8

Start-Process -FilePath $sandbox -ArgumentList ('"' + $wsb + '"')
Write-Host "Windows Sandbox started with $wsb. Leave its window open (it may stay in the background but not minimized) until it closes itself."
if ($NoWait) { return }

$deadline = (Get-Date).AddHours($WaitHours)
$phase = $null
while ((Get-Date) -lt $deadline) {
    if (Test-Path -LiteralPath (Join-Path $results 'done.json')) { break }
    if (Test-Path -LiteralPath (Join-Path $results 'failed.json')) { throw "The sandbox run failed; see $results\failed.json and sandbox-transcript.txt." }
    $status = Join-Path $results 'status.json'
    if (Test-Path -LiteralPath $status) {
        $now = (Get-Content -LiteralPath $status -Raw -Encoding utf8 | ConvertFrom-Json).phase
        if ($now -ne $phase) { $phase = $now; Write-Host "[$((Get-Date).ToString('HH:mm:ss'))] $phase" }
    }
    Start-Sleep -Seconds 30
}
if (-not (Test-Path -LiteralPath (Join-Path $results 'done.json'))) { throw "The sandbox did not finish within $WaitHours hours." }
# The installers are copies; the hashes in run.json identify them.
Remove-Item -LiteralPath (Join-Path $kit 'Setup.exe'), (Join-Path $kit 'competitor-setup.exe')
& (Join-Path $PSScriptRoot 'summarize-ime-bench.ps1') -Results $results -Cases $Cases -OutputRoot (Join-Path $OutputRoot 'report')
