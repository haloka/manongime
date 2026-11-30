[CmdletBinding()]
param(
    [string]$CasesPath,
    [string]$ExclusionsPath,
    [string]$OutputRoot
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
if ([string]::IsNullOrWhiteSpace($CasesPath)) {
    $CasesPath = Join-Path $projectRoot 'benchmarks\data\keystroke-quality-v1.tsv'
}
if ([string]::IsNullOrWhiteSpace($ExclusionsPath)) {
    $ExclusionsPath = Join-Path $projectRoot 'benchmarks\data\keystroke-quality-exclusions-v1.json'
}
$casesPathFull = (Resolve-Path -LiteralPath $CasesPath).Path
$exclusionsPathFull = (Resolve-Path -LiteralPath $ExclusionsPath).Path
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $projectRoot 'artifacts\quality'
}
$output = Join-Path ([IO.Path]::GetFullPath($OutputRoot)) (
    (Get-Date -Format 'yyyyMMdd-HHmmss') + '-q0-competitor-blackbox'
)
New-Item -ItemType Directory -Path $output -Force | Out-Null

$exclusionPolicy = Get-Content -LiteralPath $exclusionsPathFull -Raw | ConvertFrom-Json
if ([string]$exclusionPolicy.schema -ne 'cnime-keystroke-quality-exclusions-v1') {
    throw '竞品黑盒排除策略不兼容。'
}
$excludedCaseIds = @($exclusionPolicy.cases | ForEach-Object { [string]$_.case_id })
$cases = @(
    Import-Csv -LiteralPath $casesPathFull -Delimiter "`t" |
        Where-Object case_id -notin $excludedCaseIds
)
if ($cases.Count -lt 50 -or
    @($cases | Where-Object split -ne 'test').Count -ne 0) {
    throw '竞品黑盒任务必须来自至少 50 条冻结 test case。'
}
$products = @(
    [ordered]@{ id = 'cnime-joint-v1'; label = 'CNIME joint-v1' },
    [ordered]@{ id = 'microsoft-pinyin'; label = 'Microsoft Pinyin' },
    [ordered]@{ id = 'sogou-pinyin'; label = 'Sogou Pinyin' },
    [ordered]@{ id = 'rime-reference'; label = 'Rime reference schema' }
)
$crossHostIds = @(
    'KQ-EXACT-daily-001',
    'KQ-EXACT-office-001',
    'KQ-EXACT-tech-002',
    'KQ-EXACT-brand-002',
    'KQ-TYPO-003',
    'KQ-TYPO-006',
    'KQ-TYPO-014',
    'KQ-CORR-001',
    'KQ-CORR-004',
    'KQ-JOINT-006'
)
$tasks = [System.Collections.Generic.List[object]]::new()
foreach ($product in $products) {
    foreach ($case in $cases) {
        $tasks.Add([pscustomobject][ordered]@{
            product_id = $product.id
            product_label = $product.label
            host_surface = 'notepad-editor'
            host_native_suggestions = 'none'
            case_id = $case.case_id
            domain = $case.domain
            input_mode = $case.input_mode
            actions = $case.actions
            target_text = $case.target_text
            baseline_actions = $case.baseline_actions
            source_class = $case.source_class
        })
    }
    foreach ($case in @($cases | Where-Object case_id -in $crossHostIds)) {
        foreach ($hostSpec in @(
            @{ surface = 'chrome-address-bar'; suggestions = 'enabled-record-overlap' },
            @{ surface = 'vscode-editor'; suggestions = 'default-record-overlap' }
        )) {
            $tasks.Add([pscustomobject][ordered]@{
                product_id = $product.id
                product_label = $product.label
                host_surface = $hostSpec.surface
                host_native_suggestions = $hostSpec.suggestions
                case_id = $case.case_id
                domain = $case.domain
                input_mode = $case.input_mode
                actions = $case.actions
                target_text = $case.target_text
                baseline_actions = $case.baseline_actions
                source_class = $case.source_class
            })
        }
    }
}
$taskPath = Join-Path $output 'tasks.tsv'
$tasks | Export-Csv -LiteralPath $taskPath -Delimiter "`t" -NoTypeInformation -Encoding utf8

$results = foreach ($task in $tasks) {
    [pscustomobject][ordered]@{
        product_id = $task.product_id
        product_version = ''
        windows_build = ''
        host_surface = $task.host_surface
        host_version = ''
        case_id = $task.case_id
        run_round = ''
        network_mode = ''
        learning_state = ''
        cloud_state = ''
        final_rank = ''
        first_reachable_step = ''
        actual_actions = ''
        top1_changes = ''
        popup_overlap = ''
        status = 'deferred'
        operator_note = ''
    }
}
$resultTemplate = Join-Path $output 'results-template.tsv'
$results | Export-Csv -LiteralPath $resultTemplate -Delimiter "`t" -NoTypeInformation -Encoding utf8

$instructions = @'
# Q0 竞品黑盒同协议执行卡

当前文件只是任务卡，`status=deferred` 不代表通过或失败。

1. 在独立测试账户冻结 Windows build、宿主和四个输入法的精确版本。
2. 每个产品分别记录联网/云候选/学习状态；不得混用已有个人历史。
3. Notepad 完成全部冻结 case；Chrome 地址栏和 VS Code 只跑指定交叉宿主子集。
4. 每个变体至少五轮交错，不连续跑完一个产品后再跑另一个。
5. 记录最终名次、首次可选步骤、实际动作数、Top-1 变化和宿主原生下拉重叠。
6. Chrome 原生地址栏下拉必须保持默认并记录 `popup_overlap`，不得为某个输入法单独关闭。
7. 不逆向、注入或读取竞品私有进程；只观察用户可见黑盒行为。
8. 缺产品版本、系统 build、网络/云/学习状态或五轮数据时，不生成“谁更好”的结论。
'@
$instructions | Set-Content -LiteralPath (Join-Path $output 'README.md') -Encoding utf8

$result = [ordered]@{
    schema = 'cnime-q0-competitor-blackbox-plan-v1'
    status = 'deferred-no-human-run'
    result_claimed = $false
    products = @($products)
    frozen_cases = $cases.Count
    notepad_tasks = @($tasks | Where-Object host_surface -eq 'notepad-editor').Count
    cross_host_tasks = @($tasks | Where-Object host_surface -ne 'notepad-editor').Count
    required_rounds = 5
    task_file = $taskPath
    result_template = $resultTemplate
    evidence_directory = $output
    timestamp_utc = [DateTime]::UtcNow.ToString('o')
}
$result | ConvertTo-Json -Depth 8 |
    Set-Content -LiteralPath (Join-Path $output 'status.json') -Encoding utf8
$result | ConvertTo-Json -Depth 8
