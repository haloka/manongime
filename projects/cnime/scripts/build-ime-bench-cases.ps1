[CmdletBinding()]
param(
    [string]$OutputRoot = (Join-Path $PSScriptRoot ('..\artifacts\ime-bench\cases-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))),
    [int]$GeneratedCount = 1000
)

# Cases for the black-box input-method benchmark (docs/125). Every case is typed as its raw pinyin
# and the target must appear, exactly, on the first candidate page:
#  - natural: the reviewed held-out test sentences of the ranking lab (five domains, short and
#    long), typed with and without their preceding text;
#  - context-word: held-out words after genuine preceding text;
#  - generated: the first generated daily sentences;
#  - keystroke: the plain-letter cases of the keystroke-quality protocol (docs/33).
$ErrorActionPreference = 'Stop'
$project = Split-Path $PSScriptRoot -Parent
$sources = [ordered]@{
    natural = Join-Path $project 'artifacts\ranking-lab\20260925T081441Z-d4755ccc\reviewed\test.jsonl'
    context_word = Join-Path $project 'artifacts\personal-context-20260928\context-word-frozen-v1\test.jsonl'
    generated = Join-Path $project 'benchmarks\generated-sentences-4000-20260925\sentences.jsonl'
    keystroke = Join-Path $project 'benchmarks\data\keystroke-quality-v1.tsv'
}
$OutputRoot = [IO.Path]::GetFullPath($OutputRoot)
if (Test-Path -LiteralPath $OutputRoot) { throw 'Choose a new output directory.' }
New-Item -ItemType Directory -Path $OutputRoot | Out-Null

$cases = [System.Collections.Generic.List[object]]::new()
function Add-Case([string]$Id, [string]$Set, [string]$Group, [string]$Context, [string]$Target, [string]$Keys) {
    if ($Keys -cnotmatch "^[a-z']+$") { throw "Case $Id has keys the benchmark cannot type: $Keys" }
    $cases.Add([ordered]@{ case_id = $Id; set = $Set; group = $Group; context = $Context; target = $Target; keys = $Keys })
}

foreach ($line in Get-Content -LiteralPath $sources.natural -Encoding utf8) {
    $case = $line | ConvertFrom-Json
    Add-Case $case.case_id 'natural' "$($case.domain)/$($case.length_group)" ([string]$case.context) $case.target $case.raw_pinyin
}
foreach ($line in Get-Content -LiteralPath $sources.context_word -Encoding utf8) {
    $case = $line | ConvertFrom-Json
    Add-Case $case.case_id 'context-word' '' ([string]$case.context) $case.target $case.raw_pinyin
}
foreach ($line in @(Get-Content -LiteralPath $sources.generated -Encoding utf8 -TotalCount $GeneratedCount)) {
    $case = $line | ConvertFrom-Json
    Add-Case $case.case_id 'generated' $case.domain ([string]$case.context) $case.target $case.raw_pinyin
}
$skipped = 0
foreach ($case in Import-Csv -LiteralPath $sources.keystroke -Delimiter "`t" -Encoding utf8) {
    $keys = $case.actions -replace '\|', ''
    if ($keys -cnotmatch "^[a-z']+$") { $skipped++; continue }
    Add-Case $case.case_id 'keystroke' $case.input_mode '' $case.target_text $keys
}

$path = Join-Path $OutputRoot 'cases.jsonl'
[IO.File]::WriteAllLines($path, [string[]]@($cases | ForEach-Object { $_ | ConvertTo-Json -Compress }), [Text.UTF8Encoding]::new($false))
$manifest = [ordered]@{
    schema = 'cnime-ime-bench-cases-v1'
    created_utc = [DateTime]::UtcNow.ToString('o')
    cases = $cases.Count
    with_context = @($cases | Where-Object { $_.context }).Count
    by_set = [ordered]@{}
    keystroke_cases_skipped = $skipped
    cases_sha256 = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash
    sources = [ordered]@{}
}
foreach ($group in $cases | Group-Object { $_.set }) { $manifest.by_set[$group.Name] = $group.Count }
foreach ($name in $sources.Keys) {
    $manifest.sources[$name] = [ordered]@{ path = $sources[$name]; sha256 = (Get-FileHash -LiteralPath $sources[$name] -Algorithm SHA256).Hash }
}
$manifest | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $OutputRoot 'cases-manifest.json') -Encoding utf8
$manifest | ConvertTo-Json -Depth 5
