[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$requiredFiles = @(
    'README.md',
    'docs/README.md',
    'docs/00-product-scope.md',
    'docs/01-functional-spec.md',
    'docs/02-input-state-machine.md',
    'docs/03-architecture.md',
    'docs/04-windows-tsf-design.md',
    'docs/05-model-and-dictionary.md',
    'docs/06-data-and-personalization.md',
    'docs/07-privacy-and-threat-model.md',
    'docs/08-performance-budget.md',
    'docs/09-test-and-compatibility.md',
    'docs/10-packaging-update.md',
    'docs/11-roadmap-and-dod.md',
    'docs/12-open-decisions.md',
    'docs/13-evaluation-toolchain.md',
    'docs/14-corpus-governance-and-audit.md',
    'docs/15-local-ngram-baseline.md',
    'docs/16-p0-p1-tooling.md',
    'docs/17-m0-1-tsf-lifeline.md',
    'docs/18-m0-2-candidate-ui.md',
    'docs/19-iteration-smoke-gate.md',
    'docs/20-m0-3-local-ipc.md',
    'docs/21-m0-4-system-lexicon.md',
    'docs/22-m0-5-rerank-runtime.md',
    'docs/23-data-update-and-long-context.md',
    'docs/24-decoder-and-novel-lexicon-selection.md',
    'docs/25-g2pw-novel-lexicon-mkn-results.md',
    'docs/26-m0-6-incremental-decoder.md',
    'docs/27-m0-7-tolerant-input.md',
    'docs/28-m0-7-1-hot-swap-engine.md',
    'docs/29-candidate-skin-framework.md',
    'docs/30-quality-first-self-research.md',
    'docs/31-nextword-teacher-distillation.md',
    'docs/32-nextword-phrase-retrieval.md',
    'docs/33-rime-wanxiang-horizontal.md',
    'docs/34-huggingface-jobs-training.md',
    'docs/35-data-model-lifecycle.md',
    'docs/reviews/document-review.md',
    'docs/adr/ADR-001-windows11-x64-tsf.md',
    'docs/adr/ADR-002-platform-core-boundary.md',
    'docs/adr/ADR-003-deterministic-fast-path.md',
    'docs/adr/ADR-004-lexicon-required.md',
    'docs/adr/ADR-005-optional-experimental-pack.md',
    'docs/adr/ADR-006-rime-ice-evaluation-source.md',
    'docs/adr/ADR-007-candidate-ui-hosting.md',
    'docs/adr/ADR-008-m0-1-diagnostic-shared-memory.md',
    'docs/adr/ADR-009-product-name-lingpin.md',
    'docs/adr/ADR-010-bounded-hybrid-decoder.md',
    'docs/adr/ADR-011-stable-tip-bridge-and-hot-swappable-engine.md',
    'docs/adr/ADR-012-quality-evidence-and-joint-decoder.md',
    'docs/adr/ADR-013-rime-lmdg-wanxiang-external-evaluation.md',
    'benchmarks/m0-5-runtime.lock.tsv',
    'benchmarks/m0-5-model.lock.tsv',
    'scripts/build-m0-5-model-package.ps1',
    'scripts/build-m0-5-install-set.ps1',
    'scripts/check-m0-5-model-package.ps1',
    'scripts/check-m0-5-install-set.ps1',
    'scripts/check-m0-5-host-rank.ps1',
    'scripts/check-m0-5-host-shutdown.ps1',
    'scripts/check-m0-5-persistent-host.ps1',
    'scripts/check-m0-5-persistent-idle.ps1',
    'scripts/check-m0-6-incremental.ps1',
    'scripts/check-m0-7-tolerance.ps1',
    'scripts/run-q0-quality-baseline.ps1',
    'scripts/run-q0-ranker-baseline.ps1',
    'scripts/run-q0-user-data-check.ps1',
    'scripts/prepare-q0-competitor-blackbox.ps1',
    'scripts/run-q0-generation-boundary.ps1',
    'scripts/run-cnime-data-pipeline.ps1',
    'scripts/run-cnime-product-data-pipeline.ps1',
    'scripts/update-cnime-latest.ps1',
    'scripts/build-nextword-product-generation.ps1',
    'scripts/check-nextword-product-generation.ps1',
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

$adrFiles = Get-ChildItem -LiteralPath (Join-Path $projectRoot 'docs/adr') -File -Filter '*.md'
foreach ($adrFile in $adrFiles) {
    $content = Get-Content -LiteralPath $adrFile.FullName -Raw
    if ($content -notmatch '状态：Accepted') {
        $errors.Add("ADR 未标记 Accepted: $($adrFile.Name)")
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
