# Build-time PE import checks for offline packages (docs/124). They use dumpbin from the Visual
# Studio installation that also provides the app-local VC++ runtime.

function Get-CnimeDumpbinPath {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (Test-Path -LiteralPath $vswhere -PathType Leaf) {
        $found = @(& $vswhere -latest -products * -find 'VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe')
        if ($found.Count -gt 0 -and (Test-Path -LiteralPath $found[-1] -PathType Leaf)) { return $found[-1] }
    }
    $fallback = @(Get-ChildItem 'C:\Program Files\Microsoft Visual Studio\*\*\VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe' -ErrorAction SilentlyContinue |
        Sort-Object FullName)
    if ($fallback.Count -eq 0) { throw 'dumpbin.exe was not found; install the Visual Studio C++ build tools.' }
    return $fallback[-1].FullName
}

# Imported and delay-loaded DLL names, as recorded in the image.
function Get-CnimePeDependents([string]$Path) {
    if ($null -eq $script:CnimeDumpbin) { $script:CnimeDumpbin = Get-CnimeDumpbinPath }
    $lines = @(& $script:CnimeDumpbin /nologo /dependents $Path)
    if ($LASTEXITCODE -ne 0) { throw "dumpbin could not read $Path" }
    $names = [System.Collections.Generic.List[string]]::new()
    $inList = $false
    foreach ($line in $lines) {
        if ($line -match 'has the following (delay load )?dependencies:') { $inList = $true; continue }
        if ($inList -and $line -match '^\s+(\S+\.dll)\s*$') { $names.Add($Matches[1]); continue }
        if ($inList -and $line -match '^\s*Summary') { $inList = $false }
    }
    return @($names | Sort-Object -Unique)
}

# Visual C++ runtime libraries, current and older, which Windows itself does not provide.
function Test-CnimeVcRuntimeName([string]$Name) {
    return $Name -match '^(vcruntime|msvcp|msvcr|concrt|vccorlib|vcomp|ucrtbased)\d'
}

# Every import must be an API set, a Windows DLL, or a file in the importing binary's directory.
# The TIP is loaded into other applications, so it must not need a VC++ runtime at all.
function Test-CnimePeDependencyClosure([string]$Root) {
    $system32 = [Environment]::GetFolderPath('System')
    $unresolved = [System.Collections.Generic.List[object]]::new()
    $binaries = @(Get-ChildItem -LiteralPath $Root -Recurse -File | Where-Object { $_.Extension -in @('.exe', '.dll') })
    foreach ($binary in $binaries) {
        $relative = [IO.Path]::GetRelativePath($Root, $binary.FullName).Replace('\', '/')
        $isTip = $binary.Name -in @('ime_tip_windows.dll', 'MaNongImeTip.dll')
        foreach ($dll in Get-CnimePeDependents $binary.FullName) {
            $reason = if ($dll -match '^(api|ext)-ms-win-') { $null }
                elseif ((Test-CnimeVcRuntimeName $dll) -and $isTip) { 'the TIP must link the CRT statically' }
                elseif (Test-Path -LiteralPath (Join-Path $binary.DirectoryName $dll) -PathType Leaf) { $null }
                elseif (Test-CnimeVcRuntimeName $dll) { 'no app-local copy next to the importer' }
                elseif (Test-Path -LiteralPath (Join-Path $system32 $dll) -PathType Leaf) { $null }
                else { 'not a Windows DLL and not packaged' }
            if ($null -ne $reason) {
                $unresolved.Add([pscustomobject][ordered]@{ binary = $relative; dll = $dll; reason = $reason })
            }
        }
    }
    return [pscustomobject][ordered]@{
        passed = $unresolved.Count -eq 0
        binaries_checked = $binaries.Count
        unresolved = @($unresolved)
    }
}
