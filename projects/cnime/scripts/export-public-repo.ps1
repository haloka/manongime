[CmdletBinding()]
param(
    [string]$Destination = (Join-Path $PSScriptRoot '..\artifacts\public-export\manongime'),
    [string]$RemoteUrl = 'https://github.com/haloka/manongime.git',
    [switch]$InitGit,
    [switch]$Force
)

# Exports a clean, small, GPL-3.0 public repository snapshot from the current workspace:
# excludes large data binaries, raw icon archives, internal engineering journals, and test corpora
# so the public repository stays under ~10 MB and never needs history rewriting after SignPath onboarding.
$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion.Major -lt 7) { throw 'Run using PowerShell 7.' }
$repoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..\..')).Path
$destFull = [IO.Path]::GetFullPath($Destination)

if (Test-Path -LiteralPath $destFull) {
    if (-not $Force) {
        throw "Destination already exists (pass -Force to replace): $destFull"
    }
    Remove-Item -LiteralPath $destFull -Recurse -Force
}

$excludedExact = @(
    'CNIME_USER_REPORTED_UNIT_TEST_CHECKLIST.txt',
    'README.md',
    'projects/cnime/config/PUBLIC_README.md',
    'projects/cnime/assets/lexicon/cnime-world-names.bin',
    'projects/cnime/assets/lexicon/cnime-english-tokens.tsv',
    'projects/cnime/assets/lexicon/cnime-english-token-associations.tsv',
    'projects/cnime/assets/lexicon/cnime-ascii-adjacency.tsv',
    'projects/cnime/platforms/windows/crates/ime-tip-windows/resources/icons/source/dang-ime-icons-v1.zip',
    'projects/cnime/platforms/windows/crates/ime-tip-windows/resources/icons/source/panda-main-v2.png',
    'projects/cnime/design-qa.md'
)

$excludedPrefixes = @(
    '.claude/',
    '.agents/',
    '.codex/',
    '.cursor/',
    'docs/',
    'projects/cnime/docs/',
    'projects/cnime/experiments/',
    'projects/cnime/benchmarks/generated-sentences-4000-20260925/'
)

Push-Location $repoRoot
try {
    $tracked = @(git ls-files)
    if ($LASTEXITCODE -ne 0) { throw 'git ls-files failed.' }
    # Also include newly added untracked release files we created for the public repo.
    $extraFiles = @(
        'CODE_SIGNING_POLICY.md',
        'PRIVACY.md',
        'THIRD_PARTY_NOTICES.md',
        '.github/workflows/ci.yml',
        '.github/workflows/release.yml',
        '.signpath/artifact-configuration-binaries.xml',
        '.signpath/artifact-configuration-installer.xml',
        'projects/cnime/config/build-assets.lock.json',
        'projects/cnime/platforms/windows/installer/MachineUninstall.cs',
        'projects/cnime/platforms/windows/installer/Uninstaller.cs',
        'projects/cnime/scripts/pack-release-data-bundle.ps1',
        'projects/cnime/scripts/fetch-build-assets.ps1',
        'projects/cnime/scripts/assemble-release-install-set.ps1',
        'projects/cnime/scripts/export-public-repo.ps1'
    ) | Where-Object { Test-Path -LiteralPath (Join-Path $repoRoot ($_.Replace('/', '\'))) -PathType Leaf }

    $allCandidates = @($tracked + $extraFiles | Sort-Object -Unique)
}
finally {
    Pop-Location
}

New-Item -ItemType Directory -Path $destFull -Force | Out-Null
$copiedCount = 0
$totalBytes = [int64]0

foreach ($rel in $allCandidates) {
    $norm = $rel.Replace('\', '/')
    if ($norm -in $excludedExact) { continue }
    $skip = $false
    foreach ($prefix in $excludedPrefixes) {
        if ($norm.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) { $skip = $true; break }
    }
    if ($skip) { continue }

    $src = Join-Path $repoRoot $norm.Replace('/', '\')
    if (-not (Test-Path -LiteralPath $src -PathType Leaf)) { continue }
    $dst = Join-Path $destFull $norm.Replace('/', '\')
    New-Item -ItemType Directory -Path (Split-Path -Parent $dst) -Force | Out-Null
    Copy-Item -LiteralPath $src -Destination $dst -Force
    $copiedCount++
    $totalBytes += (Get-Item -LiteralPath $dst).Length
}

# Place the clean bilingual public README at the exported repository root.
$publicReadme = Join-Path $repoRoot 'projects\cnime\config\PUBLIC_README.md'
Copy-Item -LiteralPath $publicReadme -Destination (Join-Path $destFull 'README.md') -Force
$copiedCount++
$totalBytes += (Get-Item -LiteralPath $publicReadme).Length

# Append ignore rules for runtime lexicon tables generated/downloaded locally.
$gitignorePath = Join-Path $destFull '.gitignore'
$extraIgnore = @'

# Runtime lexicon tables (fetched via scripts/fetch-build-assets.ps1)
/projects/cnime/assets/lexicon/cnime-world-names.bin
/projects/cnime/assets/lexicon/cnime-english-tokens.tsv
/projects/cnime/assets/lexicon/cnime-english-token-associations.tsv
/projects/cnime/assets/lexicon/cnime-ascii-adjacency.tsv
'@
Add-Content -LiteralPath $gitignorePath -Value $extraIgnore -Encoding utf8

if ($InitGit) {
    Push-Location $destFull
    try {
        git init -b main | Out-Null
        git remote add origin $RemoteUrl | Out-Null
        git add -A
        git commit -m 'Initial public release snapshot (GPL-3.0)' | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'git commit in exported repo failed.' }
    }
    finally {
        Pop-Location
    }
}

[ordered]@{
    passed = $true
    destination = $destFull
    file_count = $copiedCount
    total_mb = [Math]::Round($totalBytes / 1MB, 2)
    git_initialized = [bool]$InitGit
    remote_url = $RemoteUrl
} | ConvertTo-Json -Depth 4
