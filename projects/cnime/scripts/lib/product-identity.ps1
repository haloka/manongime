# Public naming contract. CNIME schema IDs and TSF GUIDs are compatibility identifiers.
$script:MaNongImeDisplayName = '当码农想要个输入法'
$script:MaNongImeInstallDirectory = 'MaNongIme'

function Resolve-MaNongImeSourceInstallRoot {
    return Join-Path $env:ProgramFiles $script:MaNongImeInstallDirectory
}
