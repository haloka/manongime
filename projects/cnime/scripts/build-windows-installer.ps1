[CmdletBinding()]
param(
    # A branded install set with the launcher and the app-local VC++ runtime
    # (build-app-local-runtime-install-set.ps1).
    [Parameter(Mandatory = $true)]
    [string]$InstallSetPath,
    [string]$OutputRoot,
    [string]$LexiconToolPath,
    # Optional pre-signed standalone uninstaller (from Uninstaller.cs) for two-stage signing pipelines.
    [string]$PrebuiltUninstallerPath,
    # Directory containing locked font OFL license files (auto-fetched via fetch-windows-font.ps1 when omitted).
    [string]$FontRoot,
    # Optional release version/tag (e.g. v2.0.0-alpha); defaults to yyyy.MM.dd-<payload12> for local builds.
    [string]$Version,
    # Compresses the payload at its strongest LZMA2 settings; Setup.exe carries its own decoder.
    [string]$SevenZipPath = (Join-Path $env:ProgramFiles '7-Zip\7z.exe'),
    # Runs Setup.exe --verify on the result; the extracted copy is removed after a pass.
    [switch]$Verify
)

# Builds the offline Windows installer (docs/124). Setup.exe is compiled with the .NET Framework
# compiler that ships with Windows; installing, uninstalling and the logon task need neither
# PowerShell nor a VC++ redistributable. Building still uses PowerShell 7.
$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion.Major -lt 7) { throw 'Build using PowerShell 7.' }
$project = Split-Path $PSScriptRoot -Parent
. (Join-Path $PSScriptRoot 'lib\product-identity.ps1')
. (Join-Path $PSScriptRoot 'lib\m0-7-engine-current.ps1')
. (Join-Path $PSScriptRoot 'lib\pe-dependents.ps1')
if (-not $OutputRoot) { $OutputRoot = Join-Path $project ('artifacts\windows-installer\' + (Get-Date -Format 'yyyyMMdd-HHmmss')) }
if (-not $LexiconToolPath) { $LexiconToolPath = Join-Path $project 'target\static-crt\release\cnime-lexicon.exe' }
$OutputRoot = [IO.Path]::GetFullPath($OutputRoot)
if (Test-Path -LiteralPath $OutputRoot) { throw 'Choose a new output directory; installer builds are immutable.' }

$package = Get-CnimeM05ValidatedInstallSet $InstallSetPath
if ([IO.Path]::GetFileName($package.model_host) -ne 'MaNongImeHost.exe' -or $null -eq $package.launcher -or -not $package.app_local_runtime) {
    throw 'The install set needs MaNongImeHost.exe, the launcher and the app-local VC++ runtime; build it with build-app-local-runtime-install-set.ps1.'
}
# Nothing in the package may need a VC++ redistributable, and the TIP may not need a runtime at all.
$closure = Test-CnimePeDependencyClosure $package.root
if (-not $closure.passed) {
    throw "Unresolved DLL imports: $(@($closure.unresolved | ForEach-Object { "$($_.binary) -> $($_.dll)" }) -join '; ')"
}
if (-not (Test-Path -LiteralPath $LexiconToolPath -PathType Leaf)) { throw "Missing the dictionary inspector used by --verify: $LexiconToolPath" }
if (-not (Test-Path -LiteralPath $SevenZipPath -PathType Leaf)) { throw "Missing 7-Zip, which compresses the payload: $SevenZipPath" }
$sevenZipVersion = (Get-Item -LiteralPath $SevenZipPath).VersionInfo.ProductVersion
$lexiconRuntime = @(Get-CnimePeDependents $LexiconToolPath | Where-Object { Test-CnimeVcRuntimeName $_ })
if ($lexiconRuntime.Count -ne 0) { throw "cnime-lexicon.exe must link the CRT statically but imports $($lexiconRuntime -join ', ')." }

$fontLockPath = Join-Path $project 'config\windows-font.lock.json'
if (-not (Test-Path -LiteralPath $fontLockPath -PathType Leaf)) { throw "Missing Windows font lock: $fontLockPath" }
$fontLock = Get-Content -LiteralPath $fontLockPath -Raw | ConvertFrom-Json
if ([string]$fontLock.schema -ne 'manongime-windows-font-lock-v2') { throw "Unsupported Windows font lock schema: $($fontLock.schema)" }
if ([string]::IsNullOrWhiteSpace($FontRoot)) {
    $fetchedFont = & (Join-Path $PSScriptRoot 'fetch-windows-font.ps1') -LockPath $fontLockPath | ConvertFrom-Json
    if (-not $fetchedFont.passed) { throw 'fetch-windows-font.ps1 failed.' }
    $FontRoot = [string]$fetchedFont.font_root
}
$FontRoot = [IO.Path]::GetFullPath($FontRoot)
$machineUninstallSource = Get-Content -LiteralPath (Join-Path $project 'platforms\windows\installer\MachineUninstall.cs') -Raw
$fontLicenseEntries = [System.Collections.Generic.List[object]]::new()
$downloadableFontSummaries = [System.Collections.Generic.List[object]]::new()
foreach ($fontEntry in @($fontLock.fonts)) {
    $fontSha256 = ([string]$fontEntry.font_file.sha256).ToUpperInvariant()
    $licenseName = [string]$fontEntry.license_file.name
    $licensePayloadPath = [string]$fontEntry.license_file.payload_path
    $licenseBytes = [int64]$fontEntry.license_file.bytes
    $licenseSha256 = ([string]$fontEntry.license_file.sha256).ToUpperInvariant()
    $licenseFilePath = Join-Path $FontRoot $licenseName
    if (-not (Test-Path -LiteralPath $licenseFilePath -PathType Leaf)) { throw "Missing bundled Windows font license: $licenseFilePath" }
    if ((Get-Item -LiteralPath $licenseFilePath).Length -ne $licenseBytes) { throw "Windows font license size mismatch: $licenseName" }
    if ((Get-CnimeM05FileSha256 $licenseFilePath) -ne $licenseSha256) { throw "Windows font license SHA-256 mismatch: $licenseName" }
    if ($machineUninstallSource -notmatch [regex]::Escape($fontSha256) -or $machineUninstallSource -notmatch [regex]::Escape($licenseSha256)) {
        throw "MachineUninstall.cs font constants are out of sync with windows-font.lock.json for $($fontEntry.id)."
    }
    $fontLicenseEntries.Add(@{ payload = $licensePayloadPath; path = $licenseFilePath })
    $downloadableFontSummaries.Add([ordered]@{
        id = [string]$fontEntry.id
        family_name = [string]$fontEntry.family_name
        file = [string]$fontEntry.font_file.name
        sha256 = $fontSha256
        license_payload = $licensePayloadPath
        license_sha256 = $licenseSha256
    })
}

$engineFiles = @(Get-CnimeM071EngineFiles $package)
foreach ($relative in $engineFiles) {
    if ($relative -notmatch '^[A-Za-z0-9._/-]+$') { throw "Engine file path cannot be compiled into the installer: $relative" }
}
if (-not [string]::IsNullOrWhiteSpace($Version)) {
    $version = $Version.Trim()
    if ($version.Length -gt 64 -or
        $version -notmatch '^[A-Za-z0-9][A-Za-z0-9._-]*$' -or
        $version.Contains('..') -or
        $version.Contains('__') -or
        $version.EndsWith('.') -or
        $version -match '^(?i)(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(\.|$)') {
        throw "Invalid installer version '$version': expected an ASCII filename-safe tag such as v2.0.0-alpha."
    }
}
else {
    $version = (Get-Date -Format 'yyyy.MM.dd') + '-' + $package.payload_id.Substring(0, 12)
}
$constants = [ordered]@{
    '__VERSION__' = $version
    '__PAYLOAD_ID__' = [string]$package.payload_id
    '__INSTALL_SET_MANIFEST_SHA256__' = Get-CnimeM05FileSha256 $package.manifest_path
    '__BRIDGE_PROTOCOL_MINOR__' = [string][int]$package.model_ipc_minor_max
    '__NEXTWORD_SCHEMA__' = '0'
    '__ENGINE_FILES__' = (@($engineFiles | ForEach-Object { '"' + $_ + '"' }) -join ', ')
}

$build = Join-Path $OutputRoot 'build'
New-Item -ItemType Directory -Path $build -Force | Out-Null
$sources = Join-Path $project 'platforms\windows\installer'
$compiler = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
$references = @('System.Web.Extensions.dll', 'System.Core.dll', 'Microsoft.CSharp.dll', 'System.Xml.dll', 'System.Windows.Forms.dll', 'System.Drawing.dll') |
    ForEach-Object { "/reference:$_" }
$common = @('/nologo', '/codepage:65001', '/platform:x64', '/optimize+', '/warnaserror+') + $references
$shared = @('Payload.cs', 'Xz.cs', 'Native.cs') | ForEach-Object { Join-Path $sources $_ }

$packer = Join-Path $build 'Packer.exe'
& $compiler @common /target:exe /main:Packer "/out:$packer" (Join-Path $sources 'Packer.cs') @shared
if ($LASTEXITCODE -ne 0) { throw 'Packer compilation failed.' }

# The payload: the validated install set, the dictionary inspector for --verify, and a description.
$entries = [System.Collections.Generic.List[string]]::new()
foreach ($file in @($package.files) + [pscustomobject]@{ path = 'install-set-manifest.json' }) {
    $entries.Add('install-set/' + $file.path + "`t" + (Join-Path $package.root $file.path.Replace('/', '\')))
}
$entries.Add("tools/cnime-lexicon.exe`t$LexiconToolPath")
foreach ($licEntry in $fontLicenseEntries) {
    $entries.Add("$($licEntry.payload)`t$($licEntry.path)")
}
$snapshot = Join-Path $build 'snapshot.json'
[ordered]@{
    schema = 'cnime-windows-installer-v2'; version = $version
    created_utc = [DateTime]::UtcNow.ToString('o')
    install_set_payload_id = [string]$package.payload_id
    license = 'GPL-3.0-only'; personal_data_included = $false; system_modified_by_build = $false
    runtime = 'app-local VC++ runtime and launcher; no PowerShell, no vc_redist'
    lexicon_tool_sha256 = Get-CnimeM05FileSha256 $LexiconToolPath
    downloadable_fonts = $downloadableFontSummaries
} | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $snapshot -Encoding utf8
$entries.Add("snapshot.json`t$snapshot")
$list = Join-Path $build 'payload-list.tsv'
[IO.File]::WriteAllLines($list, $entries, [Text.UTF8Encoding]::new($false))
$payload = Join-Path $build 'payload.bin'
$packing = @(& $packer pack $payload $list $SevenZipPath 2>&1)
$packerExit = $LASTEXITCODE
$packing | Set-Content -LiteralPath (Join-Path $build 'packer.log') -Encoding utf8
$packing | Where-Object { "$_" -notlike 'packing *' }
if ($packerExit -ne 0) { throw 'Payload packing failed; see build\packer.log.' }
$constants['__PACKAGE_SHA256__'] = Get-CnimeM05FileSha256 $payload

$source = Get-Content -LiteralPath (Join-Path $sources 'Setup.cs') -Raw
foreach ($token in $constants.Keys) { $source = $source.Replace($token, $constants[$token]) }
$left = [regex]::Matches($source, '__[A-Z0-9_]+__')
if ($left.Count -ne 0) { throw "Unreplaced installer constant: $($left[0].Value)" }
$generated = Join-Path $build 'Setup.generated.cs'
[IO.File]::WriteAllText($generated, $source, [Text.UTF8Encoding]::new($false))
$manifest = Join-Path $build 'setup.manifest'
@'
<?xml version="1.0" encoding="utf-8"?>
<assembly manifestVersion="1.0" xmlns="urn:schemas-microsoft-com:asm.v1">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges><requestedExecutionLevel level="asInvoker" uiAccess="false" /></requestedPrivileges></security></trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1"><application><supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}" /></application></compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>
'@ | Set-Content -LiteralPath $manifest -Encoding utf8
$setupSources = @($generated) + (@('InstallerUi.cs', 'Machine.cs', 'MachineUninstall.cs', 'User.cs') | ForEach-Object { Join-Path $sources $_ }) + $shared
# The product icon the TIP, Host and settings already embed; the uninstall entry shows it too.
$icon = Join-Path $project 'platforms\windows\crates\ime-tip-windows\resources\icons\app.ico'
# The cached uninstaller is built from payload-free Uninstaller.cs (or supplied pre-signed by CI).
$uninstaller = Join-Path $build 'uninstaller.exe'
if (-not [string]::IsNullOrWhiteSpace($PrebuiltUninstallerPath)) {
    if (-not (Test-Path -LiteralPath $PrebuiltUninstallerPath -PathType Leaf)) {
        throw "Missing prebuilt uninstaller: $PrebuiltUninstallerPath"
    }
    Copy-Item -LiteralPath $PrebuiltUninstallerPath -Destination $uninstaller -Force
}
else {
    $uninstallerSources = @('Uninstaller.cs', 'InstallerUi.cs', 'MachineUninstall.cs', 'User.cs', 'Native.cs') | ForEach-Object { Join-Path $sources $_ }
    & $compiler @common /target:winexe /main:Uninstaller "/out:$uninstaller" "/win32manifest:$manifest" "/win32icon:$icon" @uninstallerSources
    if ($LASTEXITCODE -ne 0) { throw 'Uninstaller compilation failed.' }
}
$exe = Join-Path $OutputRoot ('MaNongIme-' + $version + '-Windows-x64-Setup.exe')
& $compiler @common /target:winexe /main:Setup "/out:$exe" "/win32manifest:$manifest" "/win32icon:$icon" "/resource:$payload,payload.bin" "/resource:$uninstaller,uninstaller.exe" @setupSources
if ($LASTEXITCODE -ne 0) { throw 'Installer compilation failed.' }
$payloadBytes = (Get-Item -LiteralPath $payload).Length
Remove-Item -LiteralPath $payload

$verification = 'not-run'
if ($Verify) {
    $verifyRoot = Join-Path $OutputRoot 'verify'
    $process = Start-Process -FilePath $exe -ArgumentList @('--verify', ('"' + $verifyRoot + '"')) -PassThru -Wait
    $verification = if ($process.ExitCode -eq 0) { 'passed' } else { "failed (exit $($process.ExitCode); see $verifyRoot\setup.log)" }
    if ($process.ExitCode -eq 0) { Remove-Item -LiteralPath (Join-Path $verifyRoot 'content') -Recurse -Force }
}
$result = [ordered]@{
    installer = $exe; bytes = (Get-Item -LiteralPath $exe).Length; sha256 = Get-CnimeM05FileSha256 $exe
    version = $version; payload_id = [string]$package.payload_id; install_set = [string]$package.root
    payload_bytes = $payloadBytes; payload_sha256 = $constants['__PACKAGE_SHA256__']
    compression = "xz, LZMA2 d=256m fb=273, per file the smaller of the default and lc=0 lp=2 pb=2 (7-Zip $sevenZipVersion); decoded by Setup.exe"
    install_set_bytes = [int64](@($package.files) | Measure-Object -Property bytes -Sum).Sum
    engine_files = $engineFiles.Count
    downloadable_fonts = $downloadableFontSummaries
    powershell_required = $false; vc_redist_required = $false
    license = 'GPL-3.0-only'; signed = $false; distribution = 'release'; verification = $verification
}
$result | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath (Join-Path $OutputRoot 'build-result.json') -Encoding utf8
$result | ConvertTo-Json -Depth 6
if ($verification -ne 'not-run' -and $verification -ne 'passed') { exit 1 }
