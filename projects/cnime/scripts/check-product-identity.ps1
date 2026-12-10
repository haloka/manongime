[CmdletBinding()]
param([string]$ArtifactsRoot)
$ErrorActionPreference = 'Stop'
$project = Split-Path $PSScriptRoot -Parent
. (Join-Path $PSScriptRoot 'lib\product-identity.ps1')
. (Join-Path $PSScriptRoot 'lib\m0-5-user-model-host.ps1')
if (-not $ArtifactsRoot) { $ArtifactsRoot = Join-Path $project ('artifacts\product-identity\' + (Get-Date -Format 'yyyyMMdd-HHmmss')) }
if (Test-Path -LiteralPath $ArtifactsRoot) { throw 'Use a new test output directory.' }
New-Item -ItemType Directory -Path $ArtifactsRoot -Force | Out-Null

$resolvedInstallRoot = Resolve-MaNongImeSourceInstallRoot
$expectedInstallRoot = Join-Path $env:ProgramFiles 'MaNongIme'
if ($resolvedInstallRoot -ne $expectedInstallRoot) { throw "Unexpected install root: $resolvedInstallRoot" }

$resolvedUserData = Get-CnimeM05UserDataDirectory $resolvedInstallRoot
$expectedUserData = Join-Path $env:LOCALAPPDATA 'MaNongIme'
if ($resolvedUserData -ne $expectedUserData) { throw "Unexpected user data directory: $resolvedUserData" }

$syntaxFiles = @(Get-ChildItem -LiteralPath $PSScriptRoot -Recurse -File -Filter '*.ps1')
foreach ($file in $syntaxFiles) {
    $parseErrors=$null; $tokens=$null
    [System.Management.Automation.Language.Parser]::ParseFile($file.FullName,[ref]$tokens,[ref]$parseErrors) | Out-Null
    if ($parseErrors) { throw "PowerShell syntax error in $($file.FullName): $parseErrors" }
}
$website = Get-Content -LiteralPath (Join-Path $project '..\cnime-website\site\index.html') -Raw
if ($website -notmatch '<title>当码农想要个输入法' -or $website -notmatch 'name="application-name" content="当码农想要个输入法"') { throw 'Website identity mismatch.' }
$identity = Get-Content -LiteralPath (Join-Path $project 'platforms\windows\crates\ime-tip-windows\src\identity.rs') -Raw
if ($identity -notmatch 'ENGINEERING_DISPLAY_NAME: &str = "当码农想要个输入法"') { throw 'TSF display identity mismatch.' }
$result = [ordered]@{passed=$true; display_name=$script:MaNongImeDisplayName; path_name=$script:MaNongImeInstallDirectory; install_root=$resolvedInstallRoot; user_data_root=$resolvedUserData; powershell_files_parsed=$syntaxFiles.Count; website_identity=$true; tsf_display_name=$true}
$result | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $ArtifactsRoot 'result.json') -Encoding utf8
$result | ConvertTo-Json
