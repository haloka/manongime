[CmdletBinding()]
param(
    # An output folder of build-windows-installer.ps1.
    [Parameter(Mandatory = $true)]
    [string]$BuildRoot,
    [string]$OutputRoot = (
        Join-Path $PSScriptRoot ('..\artifacts\installer-check\' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
    )
)

# Acceptance checks for the PowerShell-free installer (docs/124), without installing:
#  - Setup.exe --verify into a path with Chinese characters and spaces, and the refusal of an
#    existing output folder;
#  - the per-user steps compiled with the build's own constants, run in isolation: a hard-linked
#    install root, a test task name and endpoint scope, a scratch data folder and shortcut;
#  - what those steps wrote, compared with the PowerShell implementation they replace;
#  - installed state, logon tasks, Run values and the running host unchanged afterwards.
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'lib\m0-5-user-model-host.ps1')

$BuildRoot = [IO.Path]::GetFullPath($BuildRoot)
$build = Get-Content -LiteralPath (Join-Path $BuildRoot 'build-result.json') -Raw | ConvertFrom-Json
$set = Get-CnimeM05ValidatedInstallSet $build.install_set
if ($set.payload_id -ne $build.payload_id) { throw 'The install set is not the one the installer was built from.' }
$OutputRoot = [IO.Path]::GetFullPath($OutputRoot)
if (Test-Path -LiteralPath $OutputRoot) { throw 'Choose a new output directory.' }
New-Item -ItemType Directory -Path $OutputRoot | Out-Null

function Get-Sha256Text([string]$Text) {
    return [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData([Text.Encoding]::UTF8.GetBytes($Text)))
}

# Everything the checks must leave as it was.
function Get-UntouchedState {
    $lines = [System.Collections.Generic.List[string]]::new()
    foreach ($root in @((Join-Path $env:ProgramFiles 'MaNongIme'))) {
        foreach ($name in @('install-state.json', 'engine-current.json')) {
            $path = Join-Path $root $name
            if (Test-Path -LiteralPath $path) { $lines.Add("$path|$((Get-FileHash -LiteralPath $path).Hash)") }
        }
    }
    foreach ($name in @('MaNongImeModelHost')) {
        if (Get-ScheduledTask -TaskName $name -TaskPath '\' -ErrorAction SilentlyContinue) {
            $lines.Add("task $name|$(Get-Sha256Text (Export-ScheduledTask -TaskName $name -TaskPath '\'))")
        }
        $run = (Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -ErrorAction SilentlyContinue).$name
        if ($run) { $lines.Add("run $name|$(Get-Sha256Text $run)") }
    }
    $profile = Get-Item 'HKCU:\Control Panel\International\User Profile\zh-Hans-CN' -ErrorAction SilentlyContinue
    if ($profile) { $lines.Add('language|' + (@($profile.GetValueNames() | Sort-Object) -join ',')) }
    foreach ($process in @(Get-Process -Name 'MaNongImeHost', 'ime-host-windows' -ErrorAction SilentlyContinue | Sort-Object Id)) {
        $lines.Add("host $($process.Id)|$($process.Path)")
    }
    $lines.Add('shortcut|' + (Test-Path -LiteralPath (Join-Path ([Environment]::GetFolderPath('Programs')) '当码农想要个输入法\设置.lnk')))
    return $lines -join "`n"
}
$before = Get-UntouchedState
$checks = [ordered]@{}

# Read-only verification, as a user would run it from a folder with spaces and Chinese characters.
$verifyRoot = Join-Path $OutputRoot '验收 with spaces\verify'
New-Item -ItemType Directory -Path (Split-Path -Parent $verifyRoot) | Out-Null
$watch = [Diagnostics.Stopwatch]::StartNew()
$verify = Start-Process -FilePath $build.installer -ArgumentList @('--verify', ('"' + $verifyRoot + '"')) -Wait -PassThru
$checks.verify_exit_code = $verify.ExitCode
$checks.verify_seconds = [Math]::Round($watch.Elapsed.TotalSeconds, 1)
$verifyResult = Get-Content -LiteralPath (Join-Path $verifyRoot 'result.json') -Raw | ConvertFrom-Json
if ($verify.ExitCode -ne 0) { throw "Setup.exe --verify failed: $($verifyResult.error) See $verifyRoot\setup.log" }
$checks.verify_timing_ms = [ordered]@{
    package_sha256 = $verifyResult.package_sha256_ms; extract = $verifyResult.extract_ms; install_set_verify = $verifyResult.install_set_verify_ms
}
$checks.verify_runtime_probe = $verifyResult.runtime_probe
$plan = Get-Content -LiteralPath (Join-Path $verifyRoot 'plan.json') -Raw | ConvertFrom-Json
$checks.plan = [ordered]@{ status = $plan.status; action = $plan.action; refusal = $plan.refusal; task_command = $plan.task_command }
$extracted = Join-Path $verifyRoot 'content\install-set'
$checks.extracted_set_valid_for_powershell = (Get-CnimeM05ValidatedInstallSet $extracted).payload_id -eq $set.payload_id
$again = Start-Process -FilePath $build.installer -ArgumentList @('--verify', ('"' + $verifyRoot + '"')) -Wait -PassThru
$checks.existing_output_rejected = $again.ExitCode -ne 0

# The per-user steps with the build's constants.
$root = Join-Path $OutputRoot 'install-root'
$version = Join-Path $root "versions\$($set.payload_id)"
# Hard links keep the isolated copy cheap; the checks hash every file and never write to one.
foreach ($relative in @($set.files | ForEach-Object path) + 'install-set-manifest.json') {
    $target = Join-Path $version $relative.Replace('/', '\')
    New-Item -ItemType Directory -Path (Split-Path -Parent $target) -Force | Out-Null
    New-Item -ItemType HardLink -Path $target -Target (Join-Path $set.root $relative.Replace('/', '\')) | Out-Null
}
$sources = Join-Path $PSScriptRoot '..\platforms\windows\installer'
$checker = Join-Path $OutputRoot 'InstallerChecks.exe'
$compiler = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
$references = @('System.Web.Extensions.dll', 'System.Core.dll', 'Microsoft.CSharp.dll', 'System.Xml.dll', 'System.Windows.Forms.dll', 'System.Drawing.dll') |
    ForEach-Object { "/reference:$_" }
& $compiler /nologo /codepage:65001 /platform:x64 /optimize+ /warnaserror+ @references /target:exe /main:InstallerChecks "/out:$checker" `
    (Join-Path $BuildRoot 'build\Setup.generated.cs') `
    @(@('InstallerChecks.cs', 'InstallerUi.cs', 'Machine.cs', 'MachineUninstall.cs', 'User.cs', 'Payload.cs', 'Xz.cs', 'Native.cs') | ForEach-Object { Join-Path $sources $_ })
if ($LASTEXITCODE -ne 0) { throw 'InstallerChecks compilation failed.' }
$checksRoot = Join-Path $OutputRoot 'checks'
& $checker $root $checksRoot $extracted | Out-Null
$checks.isolated_exit_code = $LASTEXITCODE
$isolated = Get-Content -LiteralPath (Join-Path $checksRoot 'result.json') -Raw | ConvertFrom-Json
$checks.isolated = $isolated.checks

# The same engine-current.json and host command line as the PowerShell implementation.
try {
    $validated = Get-CnimeM071ValidatedEngineCurrent $root
    $checks.engine_current_valid_for_powershell = $validated.generation_id -eq $set.payload_id
    $written = Get-Content -LiteralPath $validated.manifest_path -Raw | ConvertFrom-Json
    $expected = New-CnimeM071EngineCurrentManifest $root $version $null | ConvertTo-Json -Depth 12 | ConvertFrom-Json
    foreach ($manifest in @($written, $expected)) { $manifest.PSObject.Properties.Remove('activated_utc') }
    $checks.engine_current_matches_powershell =
        ($written | ConvertTo-Json -Depth 12 -Compress) -eq ($expected | ConvertTo-Json -Depth 12 -Compress)
    $launch = Get-CnimeM05ModelHostLaunch $version
    $checks.launch_arguments_match_powershell =
        (@($launch.arguments) -join "`n") -eq (@($isolated.checks.launch_arguments) -join "`n")
}
catch {
    $checks.powershell_comparison_error = $_.Exception.Message
}
Remove-Item -LiteralPath $root -Recurse -Force
Remove-Item -LiteralPath (Join-Path $verifyRoot 'content') -Recurse -Force
$checks.untouched = (Get-UntouchedState) -eq $before

$passed = $checks.verify_exit_code -eq 0 -and $plan.status -eq 'prepared' -and $checks.extracted_set_valid_for_powershell -and
    $checks.existing_output_rejected -and $checks.isolated_exit_code -eq 0 -and $isolated.passed -and
    $checks.engine_current_valid_for_powershell -and $checks.engine_current_matches_powershell -and
    $checks.launch_arguments_match_powershell -and $checks.untouched
$result = [ordered]@{
    schema = 'cnime-windows-installer-check-v2'
    passed = [bool]$passed
    installer = $build.installer
    installer_sha256 = Get-CnimeM05FileSha256 $build.installer
    payload_id = $build.payload_id
    checks = $checks
    actual_install_uninstall = 'not-run'
    evidence = $OutputRoot
}
$json = $result | ConvertTo-Json -Depth 10
$json | Set-Content -LiteralPath (Join-Path $OutputRoot 'result.json') -Encoding utf8
$json | Set-Content -LiteralPath (Join-Path $BuildRoot 'verification-result.json') -Encoding utf8
$json
if (-not $passed) { exit 1 }
