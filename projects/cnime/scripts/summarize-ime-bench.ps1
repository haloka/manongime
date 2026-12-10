[CmdletBinding()]
param(
    # A folder of ImeBench results, one NAME.jsonl per input method.
    [Parameter(Mandatory = $true)][string]$Results,
    [Parameter(Mandatory = $true)][string]$Cases,
    # The result file of this project's input method; the others are compared with it case by case.
    [string]$Subject = 'cnime',
    [string]$OutputRoot
)

# Scores the black-box benchmark (docs/125). A probe counts when its target is, exactly, among the
# first five candidates of the first page: Top-1, Recall@5 and MRR@5, by case set, by domain and
# length for the natural set, and with and without the preceding text for cases that have it. Each
# other input method is compared with the subject on the same probes (a sign test on the cases
# only one of them gets first), and those cases are listed for diagnosis. Another input method's
# candidates serve evaluation and diagnosis only: never lexicon entries or training labels.
$ErrorActionPreference = 'Stop'
if (-not $OutputRoot) { $OutputRoot = Join-Path $Results 'report' }
$OutputRoot = [IO.Path]::GetFullPath($OutputRoot)
if (Test-Path -LiteralPath $OutputRoot) { throw 'Choose a new output directory.' }
$invariant = [Globalization.CultureInfo]::InvariantCulture
$utf8 = [Text.UTF8Encoding]::new($false)

$caseInfo = @{}
foreach ($line in [IO.File]::ReadAllLines((Resolve-Path -LiteralPath $Cases).Path, $utf8)) {
    $case = $line | ConvertFrom-Json
    $caseInfo[$case.case_id] = $case
}

$methods = [ordered]@{}
foreach ($file in Get-ChildItem -LiteralPath $Results -Filter '*.jsonl' -File | Sort-Object Name) {
    $lines = [IO.File]::ReadAllLines($file.FullName, $utf8)
    if ($lines.Count -eq 0) { continue }
    $header = $lines[0] | ConvertFrom-Json
    if ($header.kind -ne 'run') { continue }
    $probes = [ordered]@{}
    $residue = 0
    $retried = 0
    foreach ($line in $lines | Select-Object -Skip 1) {
        $item = $line | ConvertFrom-Json
        if ($item.kind -ne 'case') { continue }
        $page = @($item.page)
        $rank = 0
        for ($index = 0; $index -lt [Math]::Min(5, $page.Count); $index++) {
            if ($page[$index] -ceq $item.target) { $rank = $index + 1; break }
        }
        if (@($item.notes | Where-Object { $_ -like 'residue:*' }).Count -gt 0) { $residue++ }
        if (@($item.notes | Where-Object { $_ -eq 'retried-without-response' }).Count -gt 0) { $retried++ }
        $info = $caseInfo[$item.case_id]
        $probes["$($item.case_id)|$($item.context_used)"] = [pscustomobject]@{
            Id = $item.case_id; Set = $item.set; Group = $(if ($info) { $info.group } else { '' })
            Context = [bool]$item.context_used; ContextText = $(if ($info) { [string]$info.context } else { '' })
            Keys = $item.keys; Target = $item.target; Page = $page; Rank = $rank; NoList = ($item.count -eq -1)
        }
    }
    $methods[$file.BaseName] = [pscustomobject]@{ Name = $file.BaseName; Header = $header; Probes = $probes; Residue = $residue; Retried = $retried }
}
if ($methods.Count -eq 0) { throw "No ImeBench results in $Results." }

function Measure-Ranks($Probes) {
    $n = 0; $top1 = 0; $recall = 0; $reciprocal = 0.0; $noList = 0
    foreach ($probe in $Probes) {
        $n++
        if ($probe.Rank -eq 1) { $top1++ }
        if ($probe.Rank -ge 1) { $recall++; $reciprocal += 1.0 / $probe.Rank }
        if ($probe.NoList) { $noList++ }
    }
    if ($n -eq 0) { return $null }
    [ordered]@{
        n = $n; top1 = $top1; recall5 = $recall; no_list = $noList
        top1_rate = [Math]::Round($top1 / $n, 4); recall5_rate = [Math]::Round($recall / $n, 4); mrr5 = [Math]::Round($reciprocal / $n, 4)
    }
}

# Two-sided exact sign test on the cases only one of two input methods gets first.
function Get-SignTest([int]$Only, [int]$Other) {
    $n = $Only + $Other
    if ($n -eq 0) { return 1.0 }
    $logFactorial = New-Object double[] ($n + 1)
    for ($index = 1; $index -le $n; $index++) { $logFactorial[$index] = $logFactorial[$index - 1] + [Math]::Log($index) }
    $tail = 0.0
    for ($index = 0; $index -le [Math]::Min($Only, $Other); $index++) {
        $tail += [Math]::Exp($logFactorial[$n] - $logFactorial[$index] - $logFactorial[$n - $index] - $n * [Math]::Log(2))
    }
    [Math]::Round([Math]::Min(1.0, 2 * $tail), 6)
}

function Format-Rate($Value) { [string]::Format($invariant, '{0:0.0}%', 100 * $Value) }
# The probe count of a row; it differs between input methods only when a run stopped early.
function Format-Count($Metrics) { (@($Metrics | Where-Object { $_ } | ForEach-Object { $_.n } | Select-Object -Unique) -join '/') }
function Format-Page($Probe) { (@($Probe.Page | Select-Object -First 5) -join ' / ') }

$sets = @($methods.Values | ForEach-Object { $_.Probes.Values } | ForEach-Object { $_.Set } | Sort-Object -Unique)
$summary = [ordered]@{
    schema = 'cnime-ime-bench-summary-v1'
    created_utc = [DateTime]::UtcNow.ToString('o')
    results = (Resolve-Path -LiteralPath $Results).Path
    cases_sha256 = (Get-FileHash -LiteralPath $Cases -Algorithm SHA256).Hash
    subject = $Subject
    methods = [ordered]@{}
    pairs = [ordered]@{}
}
foreach ($method in $methods.Values) {
    $all = @($method.Probes.Values)
    $entry = [ordered]@{
        profile = $method.Header.profile; clsid = $method.Header.clsid; uiless = $method.Header.uiless
        started_utc = $method.Header.started_utc; machine = $method.Header.machine; residue_probes = $method.Residue; retried_probes = $method.Retried
        plain = [ordered]@{}; context_subset = [ordered]@{}; natural_groups = [ordered]@{}
    }
    foreach ($set in $sets) {
        $plain = @($all | Where-Object { $_.Set -eq $set -and -not $_.Context })
        if ($plain.Count -gt 0) { $entry.plain[$set] = Measure-Ranks $plain }
        $withContext = @($all | Where-Object { $_.Set -eq $set -and $_.Context })
        if ($withContext.Count -gt 0) {
            $ids = @{}
            foreach ($probe in $withContext) { $ids[$probe.Id] = $true }
            $entry.context_subset[$set] = [ordered]@{
                without = Measure-Ranks @($plain | Where-Object { $ids.ContainsKey($_.Id) })
                with = Measure-Ranks $withContext
            }
        }
    }
    foreach ($group in @($all | Where-Object { $_.Set -eq 'natural' -and -not $_.Context } | Group-Object Group | Sort-Object Name)) {
        $entry.natural_groups[$group.Name] = Measure-Ranks $group.Group
    }
    $summary.methods[$method.Name] = $entry
}

New-Item -ItemType Directory -Path (Join-Path $OutputRoot 'pairs') -Force | Out-Null
$subjectMethod = $methods[$Subject]
if ($subjectMethod) {
    foreach ($other in @($methods.Values | Where-Object { $_.Name -ne $Subject })) {
        $pair = [ordered]@{}
        $rows = [Collections.Generic.List[string]]::new()
        $rows.Add((@('winner', 'case_id', 'set', 'group', 'context', 'keys', 'target', "$Subject`_rank", "$Subject`_page", "$($other.Name)_rank", "$($other.Name)_page", 'context_tail') -join "`t"))
        foreach ($condition in $false, $true) {
            foreach ($set in $sets) {
                $both = 0; $onlySubject = 0; $onlyOther = 0; $neither = 0; $onPage = 0
                foreach ($key in $subjectMethod.Probes.Keys) {
                    $mine = $subjectMethod.Probes[$key]
                    if ($mine.Set -ne $set -or $mine.Context -ne $condition -or -not $other.Probes.Contains($key)) { continue }
                    $theirs = $other.Probes[$key]
                    $winner = $null
                    if ($mine.Rank -eq 1 -and $theirs.Rank -eq 1) { $both++ }
                    elseif ($mine.Rank -eq 1) { $onlySubject++; $winner = $Subject }
                    elseif ($theirs.Rank -eq 1) { $onlyOther++; $winner = $other.Name; if ($mine.Rank -gt 1) { $onPage++ } }
                    else { $neither++ }
                    if ($winner) {
                        $tail = $mine.ContextText
                        if ($condition -and $tail.Length -gt 24) { $tail = $tail.Substring($tail.Length - 24) }
                        if (-not $condition) { $tail = '' }
                        $rows.Add((@($winner, $mine.Id, $set, $mine.Group, $condition, $mine.Keys, $mine.Target, $mine.Rank, (Format-Page $mine), $theirs.Rank, (Format-Page $theirs), $tail) -join "`t"))
                    }
                }
                if ($both + $onlySubject + $onlyOther + $neither -eq 0) { continue }
                $pair["$set|$(if ($condition) { 'context' } else { 'plain' })"] = [ordered]@{
                    both = $both; only_subject = $onlySubject; only_other = $onlyOther; neither = $neither
                    other_wins_with_subject_rank_2_to_5 = $onPage; sign_test_p = Get-SignTest $onlySubject $onlyOther
                }
            }
        }
        [IO.File]::WriteAllLines((Join-Path $OutputRoot "pairs\$Subject-vs-$($other.Name).tsv"), [string[]]$rows, $utf8)
        $summary.pairs[$other.Name] = $pair
    }
}
$summary | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath (Join-Path $OutputRoot 'summary.json') -Encoding utf8

$names = @($methods.Keys)
$report = [Collections.Generic.List[string]]::new()
$report.Add('# 输入法黑盒对比（docs/125）')
$report.Add('')
$report.Add('内部评测，只用于评测与诊断：其他输入法的候选不得写入词库，也不得当作训练标签；官网不点名竞品。')
$report.Add('')
$report.Add('判定：目标词句须原样出现在第一页前 5 个候选里；Top-1 为首选即目标。每条只输入拼音、读第一页、按 Esc 取消，不上屏、不选词。')
$report.Add('')
$report.Add('| 结果文件 | 输入法 | 读取方式 | 开始时间 (UTC) | 无响应重打 | 没读到候选 | Esc 后残留 |')
$report.Add('|---|---|---|---|---:|---:|---:|')
foreach ($name in $names) {
    $entry = $summary.methods[$name]
    $noList = ($methods[$name].Probes.Values | Where-Object { $_.NoList }).Count
    $report.Add("| $name | $($entry.profile) | $(if ($entry.uiless) { 'UILess' } else { '可见窗口' }) | $($entry.started_utc) | $($entry.retried_probes) | $noList | $($entry.residue_probes) |")
}
$report.Add('')
$report.Add('## 无上下文')
$report.Add('')
$report.Add('| 集合 | 条数 | ' + (($names | ForEach-Object { "$_ Top-1 | $_ R@5 | $_ MRR@5" }) -join ' | ') + ' |')
$report.Add('|---|---:|' + (($names | ForEach-Object { '---:|---:|---:' }) -join '|') + '|')
foreach ($set in $sets) {
    $cells = foreach ($name in $names) {
        $metrics = $summary.methods[$name].plain[$set]
        if ($metrics) { "$(Format-Rate $metrics.top1_rate) | $(Format-Rate $metrics.recall5_rate) | $([string]::Format($invariant, '{0:0.000}', $metrics.mrr5))" } else { '- | - | -' }
    }
    $n = Format-Count ($names | ForEach-Object { $summary.methods[$_].plain[$set] })
    $report.Add("| $set | $n | $($cells -join ' | ') |")
}
$report.Add('')
$report.Add('## 有前文的用例：不带前文 → 带前文（Top-1）')
$report.Add('')
$report.Add('| 集合 | 条数 | ' + (($names | ForEach-Object { $_ }) -join ' | ') + ' |')
$report.Add('|---|---:|' + (($names | ForEach-Object { '---' }) -join '|') + '|')
foreach ($set in $sets) {
    $first = $names | ForEach-Object { $summary.methods[$_].context_subset[$set] } | Where-Object { $_ } | Select-Object -First 1
    if (-not $first) { continue }
    $cells = foreach ($name in $names) {
        $subset = $summary.methods[$name].context_subset[$set]
        if ($subset) { "$(Format-Rate $subset.without.top1_rate) → $(Format-Rate $subset.with.top1_rate)" } else { '-' }
    }
    $report.Add("| $set | $(Format-Count ($names | ForEach-Object { $summary.methods[$_].context_subset[$set] } | Where-Object { $_ } | ForEach-Object { $_.with })) | $($cells -join ' | ') |")
}
$report.Add('')
$report.Add('## 自然句按领域与长度（无上下文，Top-1）')
$report.Add('')
$report.Add('| 分组 | 条数 | ' + ($names -join ' | ') + ' |')
$report.Add('|---|---:|' + (($names | ForEach-Object { '---:' }) -join '|') + '|')
$groupNames = @($names | ForEach-Object { $summary.methods[$_].natural_groups.Keys } | Sort-Object -Unique)
foreach ($group in $groupNames) {
    $cells = foreach ($name in $names) {
        $metrics = $summary.methods[$name].natural_groups[$group]
        if ($metrics) { Format-Rate $metrics.top1_rate } else { '-' }
    }
    $n = Format-Count ($names | ForEach-Object { $summary.methods[$_].natural_groups[$group] })
    $report.Add("| $group | $n | $($cells -join ' | ') |")
}
if ($subjectMethod) {
    $report.Add('')
    $report.Add("## 逐条配对：$Subject 与其他输入法（Top-1）")
    $report.Add('')
    $report.Add('“仅对方对”中括号内为我们把目标排在第 2–5 位的条数（排序问题），其余为第一页没有目标（候选生成问题）。明细见 pairs 目录。')
    $report.Add('')
    $report.Add('| 对方 | 集合 | 条件 | 都对 | 仅我们对 | 仅对方对 | 都错 | 符号检验 p |')
    $report.Add('|---|---|---|---:|---:|---:|---:|---:|')
    foreach ($otherName in $summary.pairs.Keys) {
        foreach ($slice in $summary.pairs[$otherName].Keys) {
            $counts = $summary.pairs[$otherName][$slice]
            $parts = $slice -split '\|'
            $report.Add("| $otherName | $($parts[0]) | $(if ($parts[1] -eq 'context') { '带前文' } else { '无前文' }) | $($counts.both) | $($counts.only_subject) | $($counts.only_other) ($($counts.other_wins_with_subject_rank_2_to_5)) | $($counts.neither) | $([string]::Format($invariant, '{0:0.####}', $counts.sign_test_p)) |")
        }
    }
}
[IO.File]::WriteAllLines((Join-Path $OutputRoot 'report.md'), [string[]]$report, $utf8)
Write-Host "Report: $(Join-Path $OutputRoot 'report.md')"
