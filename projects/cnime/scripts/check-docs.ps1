[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$requiredFiles = @(
    'README.md',
    'benchmarks/m0-5-runtime.lock.tsv',
    'scripts/build-m0-5-install-set.ps1',
    'scripts/check-m0-5-install-set.ps1',
    'scripts/check-m0-6-incremental.ps1',
    'scripts/check-m0-7-tolerance.ps1',
    'scripts/run-cnime-data-pipeline.ps1',
    'scripts/check-release-content-policy.py',
    'scripts/build-restricted-entity-hashes.py',
    'config/restricted-training-output-policy.json',
    'config/release-content-attestation.json',
    'config/lexicon/restricted-novel-entity-hashes.tsv',
    'scripts/run-m0-5-notepad-smoke.ps1'
)

$errors = [System.Collections.Generic.List[string]]::new()

foreach ($relativePath in $requiredFiles) {
    $fullPath = Join-Path $projectRoot $relativePath
    if (-not (Test-Path -LiteralPath $fullPath -PathType Leaf)) {
        $errors.Add("缺少必需文件: $relativePath")
    }
}

$markdownFiles = Get-ChildItem -LiteralPath $projectRoot -Recurse -File -Filter '*.md' |
    Where-Object { $_.FullName -notmatch '[\\/](?:\.git|\.cache|\.venv[^\\/]*|artifacts|target)[\\/]' }

foreach ($file in $markdownFiles) {
    $relativePath = [System.IO.Path]::GetRelativePath($projectRoot, $file.FullName).Replace('\', '/')
    $content = Get-Content -LiteralPath $file.FullName -Raw

    if ($relativePath.StartsWith('docs/') -and
        -not $relativePath.StartsWith('docs/adr/') -and
        $content -notmatch '状态：已复核') {
        $errors.Add("文档缺少复核状态: $relativePath")
    }

    if ($content -match '(?i)\b(RKV|RESP3|Redis|Garnet)\b') {
        $errors.Add("发现旧工程术语: $relativePath")
    }

    if ($content -match '(?i)\bTBD\b') {
        $errors.Add("发现未受控 TBD: $relativePath")
    }

    $matches = [regex]::Matches($content, '\[[^\]]+\]\(([^)]+)\)')
    foreach ($match in $matches) {
        $target = $match.Groups[1].Value.Trim()
        if ($target -match '^(https?://|mailto:|#)') {
            continue
        }

        $pathOnly = ($target -split '#', 2)[0]
        if ([string]::IsNullOrWhiteSpace($pathOnly)) {
            continue
        }

        $decodedPath = [System.Uri]::UnescapeDataString($pathOnly)
        $resolvedTarget = [System.IO.Path]::GetFullPath((Join-Path $file.DirectoryName $decodedPath))
        if (-not $resolvedTarget.StartsWith($projectRoot, [System.StringComparison]::OrdinalIgnoreCase)) {
            $errors.Add("内部链接越出项目: $relativePath -> $target")
            continue
        }

        if (-not (Test-Path -LiteralPath $resolvedTarget)) {
            $errors.Add("内部链接不存在: $relativePath -> $target")
        }
    }
}

$adrPath = Join-Path $projectRoot 'docs/adr'
if (Test-Path -LiteralPath $adrPath -PathType Container) {
    $adrFiles = Get-ChildItem -LiteralPath $adrPath -File -Filter '*.md'
    foreach ($adrFile in $adrFiles) {
        $content = Get-Content -LiteralPath $adrFile.FullName -Raw
        if ($content -notmatch '状态：Accepted') {
            $errors.Add("ADR 未标记 Accepted: $($adrFile.Name)")
        }
    }
}

$openDecisionPath = Join-Path $projectRoot 'docs/12-open-decisions.md'
if (Test-Path -LiteralPath $openDecisionPath) {
    $openDecisionContent = Get-Content -LiteralPath $openDecisionPath -Raw
    foreach ($id in @('OD-001', 'OD-002', 'OD-003', 'OD-004', 'OD-005', 'OD-006')) {
        if ($openDecisionContent -notmatch [regex]::Escape($id)) {
            $errors.Add("开放决策缺少: $id")
        }
    }
}

$allMarkdown = ($markdownFiles | ForEach-Object { Get-Content -LiteralPath $_.FullName -Raw }) -join "`n"
$requirementIds = [regex]::Matches($allMarkdown, '(?<![A-Z])(?:FR|UX|SAFE|TH|OD|PERF)-\d{3}') |
    ForEach-Object { $_.Value } |
    Sort-Object -Unique

foreach ($requirementId in $requirementIds) {
    $definitionPattern = '(?m)^#{2,6}\s+' + [regex]::Escape($requirementId) + '(?:\s|：)'
    $definitionCount = [regex]::Matches($allMarkdown, $definitionPattern).Count
    if ($definitionCount -eq 0) {
        $errors.Add("需求标识没有定义标题: $requirementId")
    }
    elseif ($definitionCount -gt 1) {
        $errors.Add("需求标识被重复定义: $requirementId")
    }
}

if ($errors.Count -gt 0) {
    Write-Host "文档检查失败，共 $($errors.Count) 项:" -ForegroundColor Red
    foreach ($errorMessage in $errors) {
        Write-Host "- $errorMessage" -ForegroundColor Red
    }
    exit 1
}

Write-Host "文档检查通过: $($requiredFiles.Count) 个必需文件，$($markdownFiles.Count) 个 Markdown 文件，$($requirementIds.Count) 个需求/威胁/决策标识。" -ForegroundColor Green
