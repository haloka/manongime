[CmdletBinding()]
param(
    [string]$EngineCurrent = 'C:\Program Files\MaNongIme\engine-current.json',
    [string]$HostPath = (Join-Path $PSScriptRoot '..\target\release\ime-host-windows.exe'),
    [string]$ProbePath = (Join-Path $PSScriptRoot '..\target\release\cnime-decode-ipc-probe.exe'),
    [int]$StartupWaitMilliseconds = 10000,
    [switch]$IncludeSourceFrequencyCases,
    # These historical expectations describe the ranked product list. In comparison
    # mode that list is intentionally shown only in the middle column.
    [ValidateSet('Primary', 'Reranked')]
    [string]$CandidateView = 'Reranked',
    [string[]]$CaseFilter = @(),
    [string[]]$ExcludeCaseFilter = @(),
    [string]$SyntaxFramePath
)

$ErrorActionPreference = 'Stop'
foreach ($required in @($EngineCurrent, $HostPath, $ProbePath)) {
    if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
        throw "Missing candidate-tier gate input: $required"
    }
}
if ($StartupWaitMilliseconds -lt 0 -or $StartupWaitMilliseconds -gt 30000) {
    throw 'StartupWaitMilliseconds must be between 0 and 30000.'
}
$candidatePageSize = 5

$scope = 'candidate-tier-' + [Guid]::NewGuid().ToString('N')
$userDataStore = Join-Path ([IO.Path]::GetTempPath()) "$scope-user-data.dpapi"
$startInfo = [Diagnostics.ProcessStartInfo]::new()
$startInfo.FileName = (Resolve-Path -LiteralPath $HostPath).Path
$startInfo.UseShellExecute = $false
$startInfo.CreateNoWindow = $true
$startInfo.RedirectStandardOutput = $true
$startInfo.RedirectStandardError = $true
foreach ($argument in @(
    '--persistent', 'true',
    '--test-endpoint-scope', $scope,
    '--engine-current', (Resolve-Path -LiteralPath $EngineCurrent).Path,
    '--user-data-store', $userDataStore,
    '--accept-timeout-ms', '20000',
    '--io-timeout-ms', '1000'
)) {
    [void]$startInfo.ArgumentList.Add($argument)
}
if (-not [string]::IsNullOrWhiteSpace($SyntaxFramePath)) {
    [void]$startInfo.ArgumentList.Add('--syntax-frame-experiment')
    [void]$startInfo.ArgumentList.Add((Resolve-Path -LiteralPath $SyntaxFramePath).Path)
}

$cases = @(
    @{
        id = 'reported-repeated-key-complete-alternatives'
        input = 'wodaochuyyifen'
        expected = '我导出一份'
        expected_ranked_candidate = '我导出一份'
        expected_rank_max = 3
        correction = 'missing-letter' # Legacy IPC spelling also carries ExtraLetter; core tests check the exact edit kind.
        partial = '我到'
        partial_bytes = 5
        maximum_full_candidates = 3
        later_candidates_must_be_partial = $true
        maximum_incremental_deadline_steps = 0
        forbidden = @()
    },
    @{
        id = 'reported-repeated-key-middle-prefix-consumption'
        input = 'woddaochuyifen'
        expected = '我导出一份'
        expected_ranked_candidate = '我导出一份'
        expected_rank_max = 3
        correction = 'missing-letter'
        partial = '我到'
        partial_bytes = 6
        maximum_full_candidates = 3
        later_candidates_must_be_partial = $true
        maximum_incremental_deadline_steps = 0
        forbidden = @()
    },
    @{
        id = 'reported-repeated-key-head-prefix-consumption'
        input = 'wwodaochuyifen'
        expected = '我导出一份'
        expected_ranked_candidate = '我导出一份'
        expected_rank_max = 3
        correction = 'missing-letter'
        partial = '我'
        partial_bytes = 3
        maximum_full_candidates = 3
        later_candidates_must_be_partial = $true
        maximum_incremental_deadline_steps = 0
        forbidden = @()
    },
    @{
        id = 'reported-buyizhangka-leading-homophone-paging'
        input = 'buyizhangka'
        expected = '补'
        correction = 'none'
        partial = '补'
        partial_bytes = 2
        expected_later_candidates = @('补', '捕', '卜')
        maximum_full_candidates = 3
        later_candidates_must_be_partial = $true
        maximum_candidates = 64
        forbidden = @()
    },
    @{
        id = 'reported-qingli-intact-middle-word'
        input = 'qinglimeiyongdewenjian'
        top = '清理没用的文件'
        correction = 'none'
        forbidden = @('清理美用的文件', '清理每用的文件')
    },
    @{
        id = 'reported-exact-analysis-before-completion'
        input = 'laifenxi'
        top = '来分析'
        correction = 'none'
        left_context = '想要从日本J联赛的比赛回放'
        forbidden = @('来分享')
        maximum_incremental_deadline_steps = 0
    },
    @{
        id = 'reported-exact-analysis-without-context'
        input = 'laifenxi'
        top = '来分析'
        correction = 'none'
        forbidden = @('来分享')
    },
    @{
        id = 'reported-share-complete-pinyin-guard'
        input = 'laifenxiang'
        top = '来分享'
        correction = 'none'
        forbidden = @()
    },
    @{
        id = 'reported-weighted-edit-hoxuancide'
        input = 'hoxuancide'
        top = '候选词的'
        correction = 'missing-letter'
        left_context = '可以，加上吧，另外'
        forbidden = @()
    },
    @{
        id = 'reported-later-page-tibuping'
        input = 'tibuping'
        top = '提不平'
        correction = 'none'
        left_context = '检查这场比赛怎么才能'
        expected_ranked_candidate = '踢不平'
        expected_rank_max = 3
        maximum_full_candidates = 3
        later_candidates_must_be_partial = $true
        maximum_candidates = 64
        forbidden = @('替补凭', '体部平', '清改造', '青改造')
    },
    @{
        id = 'reported-repeated-progressive-context'
        input = 'shuzheshuzhe'
        top = '输着输着'
        correction = 'none'
        left_context = '输入法总是出现各种莫名其妙的问题，要不就是'
        maximum_incremental_deadline_steps = 0
        forbidden = @('书这书着')
    },
    @{
        id = 'reported-long-active-tail-stable-final'
        input = 'tuiyanguocheng'
        top = '推演过程'
        correction = 'none'
        left_context = '这13场，逐一分析，然后给出复式投注，再解释'
        forbidden = @('推延过程')
    },
    @{
        id = 'host-restart-raw-fallback-regression'
        input = 'meiyoutishi'
        expected = '没有提示'
        top = '没有提示'
        correction = 'none'
        forbidden = @('每有提示', '没有提是')
    },
    @{
        id = 'mixed-english-ai-between-chinese-islands'
        input = 'jinruaishidai'
        top = '进入AI时代'
        correction = 'none'
        forbidden = @('进入AI时带', '进如AI时代')
    },
    @{
        id = 'mixed-english-api-between-chinese-islands'
        input = 'shiyongapijiekou'
        top = '使用API接口'
        correction = 'none'
        forbidden = @('使用API借口')
    },
    @{
        id = 'mixed-english-one-syllable-left-guard'
        input = 'woaishenghuo'
        top = '我爱生活'
        correction = 'none'
        first_page_forbidden = @('我AI生活')
        forbidden = @()
    },
    @{
        id = 'mixed-english-general-recall'
        input = 'shiyongmodelxunlian'
        expected = '使用model训练'
        expected_ranked_candidate = '使用model训练'
        expected_rank_max = 4
        correction = 'none'
        incremental = 'false'
        forbidden = @()
    },
    @{
        id = 'mixed-english-context-repeat-promotion'
        input = 'shiyongmodelxunlian'
        top = '使用model训练'
        correction = 'none'
        incremental = 'false'
        left_context = 'previous model output'
        forbidden = @()
    },
    @{
        input = 'jiexialai'
        top = '接下来'
        correction = 'none'
        partial = '接'
        partial_bytes = 3
        forbidden = @('饥饿洗啊来', '级恶习啊来', '饥饿西啊来')
    },
    @{
        input = 'zhehouxuan'
        top = '这候选'
        correction = 'none'
        partial = '这'
        partial_bytes = 3
        forbidden = @('这后续按', '这后续安', '这后许按')
    },
    @{
        input = 'nizhexie'
        top = '你这些'
        correction = 'none'
        partial = '你'
        partial_bytes = 2
        forbidden = @('逼着学', '你这洗饿', '你这洗呢')
    },
    @{
        input = 'xunlianma'
        top = '训练吗'
        correction = 'none'
        partial = '寻'
        partial_bytes = 3
        forbidden = @()
    },
    @{
        input = 'yiwenjuma'
        top = '疑问句吗'
        correction = 'none'
        partial = '一'
        partial_bytes = 2
        forbidden = @()
    },
    @{
        input = 'yuxiaxie'
        top = '鱼虾蟹'
        correction = 'none'
        partial = '鱼'
        partial_bytes = 2
        forbidden = @('预习啊洗饿', '预习啊些')
    },
    @{
        input = 'qinggaizao'
        top = '请改造'
        correction = 'none'
        partial = '请'
        partial_bytes = 4
        forbidden = @('请盖章', '清改造', '青改造', '情改造', '庆改造', '晴改造', '倾改造')
        maximum_non_single_candidates = 2
    },
    @{
        input = 'qingxishuo'
        top = '请细说'
        correction = 'none'
        partial = '请'
        partial_bytes = 4
        forbidden = @('清洗说', '请洗说', '请西说', '请喜说')
        maximum_non_single_candidates = 2
    },
    @{
        input = 'qingxishuoming'
        top = '清晰说明'
        correction = 'none'
        partial = '清晰'
        partial_bytes = 6
        forbidden = @('请细说明', '清洗说明')
        maximum_non_single_candidates = 3
    },
    @{
        input = 'taijiuyuan'
        top = '太久远'
        correction = 'none'
        partial = '太'
        partial_bytes = 3
        forbidden = @()
    },
    @{
        input = 'duibixia'
        top = '对比下'
        correction = 'none'
        left_context = '我要'
        partial = '对比'
        partial_bytes = 5
        forbidden = @('对比洗啊', '对比西啊')
    },
    @{
        input = 'daping'
        top = '打平'
        correction = 'none'
        left_context = '继续分析，这场比赛'
        partial = '打'
        partial_bytes = 2
        forbidden = @()
    },
    @{
        input = 'bisaidapingshang'
        top = '比赛大屏上'
        correction = 'none'
        partial = '比赛'
        partial_bytes = 5
        forbidden = @('比赛大平上', '比塞大评上')
    },
    @{
        input = 'fencimoxing'
        top = '分词模型'
        correction = 'none'
        left_context = '我们自带的分词模型足够好吗？继续分析输入法自带的'
        partial = '分词'
        partial_bytes = 5
        forbidden = @('分次模洗', '分次模息')
    },
    @{
        id = 'repeated-letter-before-exact-prefix'
        input = 'jiuushizheyang'
        top = '就是这样'
        correction = 'missing-letter'
        forbidden = @('比赛AI大屏上')
    },
    @{
        id = 'fresh-full-generation-after-news-prefix'
        input = 'youfaxianlexinwenti'
        top = '有发现了新问题'
        correction = 'none'
        forbidden = @('有发现了新闻')
    },
    @{
        id = 'contextual-head-boundary-long-sentence'
        input = 'youfaxianlexinwenti'
        top = '又发现了新问题'
        correction = 'none'
        left_context = '于是'
        forbidden = @('有发现了新闻')
    },
    @{
        id = 'contextual-head-boundary-after-punctuation'
        input = 'youfaxianlexinwenti'
        top = '又发现了新问题'
        correction = 'none'
        left_context = '于是，'
        forbidden = @('有发现了新闻')
    },
    @{
        id = 'youshixuyao-core-baseline'
        input = 'youshixuyao'
        top = '有时需要'
        correction = 'none'
        left_context = ''
        forbidden = @()
    },
    @{
        id = 'youshixuyao-ascii-interference'
        input = 'youshixuyao'
        top = '有时需要'
        correction = 'none'
        left_context = '总是无法用默认的top1，'
        forbidden = @()
    },
    @{
        id = 'youshixuyao-semantic-context'
        input = 'youshixuyao'
        top = '优势需要'
        correction = 'none'
        left_context = '这种方案的'
        forbidden = @()
    },
    @{
        input = 'younajizhiduiwu'
        top = '有哪几支队伍'
        correction = 'none'
        left_context = ''
        forbidden = @()
    },
    @{
        input = 'youqiyou'
        top = '尤其有'
        correction = 'none'
        partial = '尤其'
        partial_bytes = 5
        forbidden = @()
    },
    @{
        input = 'zhegeyeshi'
        top = '这个也是'
        correction = 'none'
        left_context = '前面的候选有问题，'
        partial = '这个也'
        partial_bytes = 7
        forbidden = @()
    },
    @{
        input = 'qinggaiza'
        top = '请改造'
        correction = 'missing-letter'
        partial = '请'
        partial_bytes = 4
        forbidden = @('请盖章')
        maximum_non_single_candidates = 2
    },
    @{
        input = 'azhejiuushi'
        top = '啊这就是'
        correction = 'missing-letter'
        left_context = ''
        forbidden = @()
    },
    @{
        input = 'nihso'
        top = '你好'
        correction = 'keyboard-neighbor'
        partial = '你'
        partial_bytes = 2
        forbidden = @()
    },
    @{
        input = 'niha'
        top = '你好'
        correction = 'missing-letter'
        partial = '你好'
        partial_bytes = 4
        forbidden = @('你哈')
    },
    @{
        input = 'niho'
        top = '霓虹'
        correction = 'none'
        partial = '霓虹'
        partial_bytes = 4
        forbidden = @()
    },
    @{
        input = 'mianfeizhengsh'
        top = '免费证书'
        correction = 'none'
        partial = '免'
        partial_bytes = 4
        forbidden = @()
    },
    @{
        input = 'mianfeizhengshu'
        top = '免费证书'
        correction = 'none'
        partial = '免'
        partial_bytes = 4
        forbidden = @()
        maximum_non_single_candidates = 2
    },
    @{
        input = 'ci'
        top = '词'
        correction = 'none'
        partial = '词'
        partial_bytes = 2
        left_context = '很多都不是'
        forbidden = @()
    },
    @{
        input = 'shengli'
        top = '胜利'
        correction = 'none'
        partial = '胜'
        partial_bytes = 5
        forbidden = @()
        first_page_forbidden = @('生力', '生梨')
        expected_later_candidates = @('生力', '生梨')
    },
    @{
        input = 'shenhu'
        top = '神户'
        correction = 'none'
        partial = '神'
        partial_bytes = 4
        forbidden = @('审计', '审议')
    },
    @{
        input = 'pingsha'
        top = '凭啥'
        correction = 'none'
        forbidden = @()
    },
    @{
        input = 'zhezhibiao'
        top = '这指标'
        correction = 'none'
        forbidden = @()
    },
    @{
        input = 'fenzhishi'
        top = '分支是'
        correction = 'none'
        forbidden = @()
    },
    @{
        input = 'fangxiangde'
        top = '方向的'
        correction = 'none'
        forbidden = @()
    },
    @{
        input = 'xiandui'
        top = '现对'
        expected = '闲对'
        expected_ranked_candidate = '闲对'
        expected_rank_max = 24
        correction = 'none'
        forbidden = @()
    },
    @{
        input = 'quanxuanba'
        top = '全选吧'
        correction = 'none'
        forbidden = @('铨选吧', '铨选', '全选把', '全选八', '全选爸', '全选巴', '全选罢')
    },
    @{
        input = 'quanxuanbachulai'
        top = '全选拔出来'
        correction = 'none'
        partial = '全选'
        partial_bytes = 8
        forbidden = @('铨选拔出来', '全选吧出来')
    },
    @{
        id = 'complete-boundary-before-split-particle'
        input = 'jixuchigua'
        top = '继续吃瓜'
        expected_ranked_candidate = '继续持股啊'
        expected_rank_max = 3
        correction = 'none'
        forbidden = @('急须持股啊', '急需持股啊', '继续吃谷啊')
    },
    @{
        input = 'youxianshubiao'
        top = '有线鼠标'
        correction = 'none'
        forbidden = @()
    },
    @{
        input = 'duoshaopiao'
        top = '多少票'
        correction = 'none'
        forbidden = @()
    },
    @{
        input = 'duoshaopi'
        top = '多少票'
        correction = 'none'
        forbidden = @('多少皮', '多少劈')
    },
    @{
        input = 'duoshaozhu'
        expected = '多少注'
        correction = 'none'
        expected_ranked_candidate = '多少注'
        expected_rank_max = 6
        forbidden = @('多少桌')
    },
    @{
        input = 'danxuande'
        top = '单选的'
        correction = 'none'
        left_context = '你的58注怎么都是'
        partial = '单'
        partial_bytes = 3
        forbidden = @()
    },
    @{
        input = 'qianyexian'
        top = '千叶县'
        correction = 'none'
        forbidden = @('前也先')
    },
    @{
        input = 'zhiqianyouxuanxiang'
        top = '之前有选项'
        correction = 'none'
        forbidden = @()
    },
    @{
        input = 'huaxiang'
        top = '画像'
        correction = 'none'
        left_context = '全局领域'
        forbidden = @()
    },
    @{
        input = 'xuanyi'
        top = '选一'
        correction = 'none'
        left_context = '这个选项'
        forbidden = @()
    },
    @{
        input = 'fanhua'
        top = '繁华'
        correction = 'none'
        expected_ranked_candidate = '泛化'
        expected_rank_max = 6
        forbidden = @()
    },
    @{
        input = 'shouping'
        top = '收评'
        correction = 'none'
        expected_ranked_candidate = '首屏'
        expected_rank_max = 3
        forbidden = @()
    },
    @{
        input = 'najiuxuanyi'
        top = '那就选一'
        correction = 'none'
        forbidden = @('那就是悬疑')
    },
    @{
        input = 'najiuxuan'
        top = '那就选'
        correction = 'none'
        forbidden = @('那就轩')
    },
    @{
        input = 'queshi'
        top = '确实'
        correction = 'none'
        expected_ranked_candidate = '缺失'
        expected_rank_max = 3
        forbidden = @()
    },
    @{
        input = 'queshile'
        top = '确实了'
        correction = 'none'
        partial = '确'
        partial_bytes = 3
        expected_ranked_candidate = '缺失了'
        expected_rank_max = 2
        forbidden = @()
    },
    @{
        input = 'wuxuchongqijiqi'
        top = '无需重启机器'
        correction = 'none'
        partial = '无'
        partial_bytes = 2
        forbidden = @(
            '无须重启极其',
            '无须重启机器',
            '无须充气极其',
            '无须充气机器',
            '无需重启极其'
        )
        maximum_non_single_candidates = 3
    },
    @{
        input = 'zhebiandeliubai'
        top = '这边的留白'
        correction = 'none'
        partial = '这'
        partial_bytes = 3
        forbidden = @('这彼岸的留白', '这彼岸的六百')
    },
    @{
        input = 'zhehouxuanci'
        top = '这候选词'
        expected = '这后续按此'
        correction = 'none'
        partial = '这'
        partial_bytes = 3
        forbidden = @('这后续按次')
        maximum_non_single_candidates = 3
    },
    @{
        input = 'zhehouxuancijinxing'
        top = '这候选词进行'
        expected = '这后续按此进行'
        correction = 'none'
        partial = '这'
        partial_bytes = 3
        forbidden = @('这后续按次进行', '这后续安词进行')
        maximum_non_single_candidates = 3
    },
    @{
        input = 'xiayigeci'
        top = '下一个词'
        correction = 'none'
        partial = '下'
        partial_bytes = 3
        forbidden = @('洗阿姨歌词', '下一个此', '下一个次')
    },
    @{
        input = 'butongdemao'
        top = '不同的毛'
        correction = 'none'
        partial = '不同的'
        partial_bytes = 8
        expected_ranked_candidate = '不同的猫'
        expected_rank_max = 2
        forbidden = @('不同的吗哦', '不同的马哦', '不同的吗噢')
    },
    @{
        input = 'butongdemaoxian'
        top = '不同的冒险'
        correction = 'none'
        partial = '不同的'
        partial_bytes = 8
        forbidden = @('不同的毛现', '不同的猫现', '不同的貌现')
    },
    @{
        input = 'zhezhongjieshi'
        top = '这种解释'
        correction = 'none'
        partial = '这种'
        partial_bytes = 8
        forbidden = @('这中介是')
    },
    @{
        input = 'shuyushaoshurende'
        top = '属于少数人的'
        correction = 'none'
        partial = '属于'
        partial_bytes = 5
        forbidden = @('术语少数人')
    },
    @{
        input = 'fujiangonghui'
        expected = '福建工会'
        correction = 'none'
        partial = '福建'
        partial_bytes = 6
        expected_ranked_candidate = '福建工会'
        expected_rank_max = 4
        forbidden = @('附件功会')
    },
    @{
        input = 'xiazhouribenrenbufangjia'
        top = '下周日本人不放假'
        correction = 'none'
        partial = '下周'
        partial_bytes = 7
        forbidden = @('下咒日本人不放假', '下周日本人不房价')
    },
    @{
        input = 'buzuzhuangle'
        top = '不组装了'
        correction = 'none'
        partial = '不'
        partial_bytes = 2
        forbidden = @('不足装了')
    },
    @{
        input = 'buzucile'
        top = '不组词了'
        correction = 'none'
        partial = '不'
        partial_bytes = 2
        forbidden = @('不足辞了')
    },
    # Standard abbreviations without a context keep the abbreviation lexicon's order (FR-010A). The
    # probe's default left context is 欢迎使用, after which the character model ranks the entries
    # (rule S', docs/132), so these cases clear it.
    @{
        input = 'zg'
        top = '中国'
        correction = 'none'
        partial = '中国'
        partial_bytes = 2
        left_context = ''
        forbidden = @()
    },
    @{
        input = 'jsj'
        top = '计算机'
        correction = 'none'
        partial = '计算机'
        partial_bytes = 3
        left_context = ''
        forbidden = @()
    },
    # After a Han context the entries follow the character model: 大家 after 谢谢, where the
    # abbreviation lexicon alone puts 等级 first.
    @{
        id = 'abbreviation-after-context'
        input = 'dj'
        top = '大家'
        correction = 'none'
        partial = '大家'
        partial_bytes = 2
        left_context = '谢谢'
        forbidden = @()
    },
    @{
        input = 'xzrbfj'
        expected = '*'
        correction = 'none'
        forbidden = @()
        maximum_candidates = 8
        translated = $true
        incremental = 'false'
    }
)

if ($IncludeSourceFrequencyCases) {
    $cases += @(
        @{
            id = 'reported-source-frequency-help-empty'
            input = 'nibangwo'
            top = '你帮我'
            correction = 'none'
            forbidden = @()
        },
        @{
            id = 'reported-source-frequency-help-screenshot'
            input = 'nibangwo'
            top = '你帮我'
            correction = 'none'
            left_context = '输入时联想过度，还有很多不能根据上下文进行联想的怎么办？'
            forbidden = @()
        },
        @{
            id = 'reported-source-frequency-help-context'
            input = 'nibangwo'
            top = '你帮我'
            correction = 'none'
            left_context = '这个问题我不会解决，请'
            forbidden = @()
        },
        @{
            id = 'reported-source-frequency-binding-reachable'
            input = 'nibangwo'
            expected = '你绑我'
            expected_ranked_candidate = '你绑我'
            expected_rank_max = 3
            correction = 'none'
            left_context = '绳子就在这里，请'
            forbidden = @()
        },
        @{
            id = 'reported-source-frequency-help-continuation'
            input = 'nibangwokanxia'
            top = '你帮我看下'
            correction = 'none'
            left_context = '这个问题我不会解决，请'
            forbidden = @()
        }
    )
}
if (@($CaseFilter).Count -gt 0) {
    $cases = @($cases | Where-Object {
        [string]$_.input -in $CaseFilter -or
            ($_.ContainsKey('id') -and [string]$_.id -in $CaseFilter)
    })
    if (@($cases).Count -ne @($CaseFilter).Count) {
        throw 'Candidate-tier case filter contains an unknown or duplicate input.'
    }
}
if (@($ExcludeCaseFilter).Count -gt 0) {
    $beforeExclusion = @($cases).Count
    $cases = @($cases | Where-Object {
        [string]$_.input -notin $ExcludeCaseFilter -and
            (-not $_.ContainsKey('id') -or [string]$_.id -notin $ExcludeCaseFilter)
    })
    if ($beforeExclusion - @($cases).Count -ne @($ExcludeCaseFilter).Count) {
        throw 'Candidate-tier exclusion filter contains an unknown or duplicate input.'
    }
}

$hostProcess = [Diagnostics.Process]::Start($startInfo)
$hostOutputTask = $hostProcess.StandardOutput.ReadToEndAsync()
$hostErrorTask = $hostProcess.StandardError.ReadToEndAsync()
$results = [Collections.Generic.List[object]]::new()
$pseudowordCaseCount = 0
$pseudowordOpportunities = 0
$pseudowordExposures = 0
try {
    Start-Sleep -Milliseconds $StartupWaitMilliseconds
    if ($hostProcess.HasExited) {
        throw "Candidate-tier host exited before the gate: $($hostProcess.ExitCode)"
    }

    foreach ($case in $cases) {
        if (@($case.forbidden).Count -gt 0) {
            $pseudowordCaseCount++
            $pseudowordOpportunities += @($case.forbidden).Count
        }
        $expectedCandidate = if ($case.ContainsKey('expected')) {
            [string]$case.expected
        }
        else {
            [string]$case.top
        }
        $probeArguments = @(
            '--candidate-view', $CandidateView.ToLowerInvariant(),
            '--test-endpoint-scope', $scope,
            '--pinyin', [string]$case.input,
            '--expected-candidate', $expectedCandidate,
            '--expected-correction', [string]$case.correction,
            '--incremental', $(if ($case.ContainsKey('incremental')) {
                [string]$case.incremental
            } else {
                'true'
            }),
            '--connect-timeout-ms', '2000',
            '--io-timeout-ms', '1000',
            '--result-timeout-ms', '3000'
        )
        if ($case.ContainsKey('top')) {
            $probeArguments += @('--expected-top-candidate', [string]$case.top)
        }
        if ($case.ContainsKey('left_context')) {
            $probeArguments += @('--left-context', [string]$case.left_context)
        }
        $probeOutput = @(
            & $ProbePath @probeArguments 2>&1
        )
        if ($LASTEXITCODE -ne 0) {
            throw "Candidate-tier probe failed for $($case.input): $($probeOutput -join ' ')"
        }
        $jsonLine = @(
            $probeOutput |
                Where-Object { [string]$_ -like '{*' } |
                Select-Object -First 1
        )
        if (@($jsonLine).Count -ne 1) {
            throw "Candidate-tier probe returned no JSON for $($case.input)."
        }
        $result = [string]$jsonLine[0] | ConvertFrom-Json
        $partial = if ($case.ContainsKey('partial')) {
            @(
                $result.candidates |
                    Where-Object {
                        [string]$_.text -eq [string]$case.partial -and
                        [int]$_.consumed_input_bytes -eq [int]$case.partial_bytes
                    }
            )
        } else {
            @()
        }
        $forbidden = @(
            $result.candidates |
                Where-Object { [string]$_.text -in @($case.forbidden) }
        )
        $firstPageForbidden = if ($case.ContainsKey('first_page_forbidden')) {
            @(
                $result.candidates |
                    Select-Object -First $candidatePageSize |
                    Where-Object { [string]$_.text -in @($case.first_page_forbidden) }
            )
        } else {
            @()
        }
        $missingLater = if ($case.ContainsKey('expected_later_candidates')) {
            @(
                $case.expected_later_candidates |
                    Where-Object { [string]$_ -notin @($result.candidates.text | Select-Object -Skip $candidatePageSize) }
            )
        } else {
            @()
        }
        $expectedRanked = if ($case.ContainsKey('expected_ranked_candidate')) {
            @($result.candidates | Where-Object {
                [string]$_.text -eq [string]$case.expected_ranked_candidate
            })
        } else {
            @()
        }
        $pseudowordExposures += @($forbidden).Count
        if ($case.ContainsKey('partial') -and @($partial).Count -ne 1) {
            throw "Candidate-tier probe did not preserve $($case.partial):$($case.partial_bytes) for $($case.input)."
        }
        if ($case.ContainsKey('translated') -and [bool]$case.translated -and
            ([int]$result.candidate_count -eq 0 -or
                [string]$result.top_candidate -eq [string]$case.input)) {
            throw "Candidate-tier probe did not translate abbreviation $($case.input)."
        }
        if (@($forbidden).Count -ne 0) {
            $observed = @($result.candidates | ForEach-Object { [string]$_.text }) -join ', '
            throw "Candidate-tier probe exposed a forbidden word-salad candidate for $($case.input): $observed"
        }
        if (@($firstPageForbidden).Count -ne 0) {
            $observed = @($result.candidates | ForEach-Object { [string]$_.text }) -join ', '
            throw "Candidate-tier probe exposed a deferred whole on the first page for $($case.input): $observed"
        }
        if (@($missingLater).Count -ne 0) {
            $observed = @($result.candidates | ForEach-Object { [string]$_.text }) -join ', '
            throw "Candidate-tier probe lost later-page candidates for $($case.input): missing=$($missingLater -join ', ') observed=$observed"
        }
        if ($case.ContainsKey('expected_ranked_candidate')) {
            $rank = if (@($expectedRanked).Count -eq 1) {
                [Array]::IndexOf(@($result.candidates.text), [string]$case.expected_ranked_candidate) + 1
            } else {
                0
            }
            if ($rank -lt 1 -or $rank -gt [int]$case.expected_rank_max) {
                $observed = @($result.candidates | ForEach-Object { [string]$_.text }) -join ', '
                throw "Candidate-tier probe did not place $($case.expected_ranked_candidate) within Top-$($case.expected_rank_max) for $($case.input): $observed"
            }
        }
        if ($case.ContainsKey('maximum_candidates') -and
            [int]$result.candidate_count -gt [int]$case.maximum_candidates) {
            throw "Candidate-tier probe returned too many candidates for $($case.input): $($result.candidate_count)"
        }
        # Preserve the old phrase/prefix budget while allowing later leading homophones.
        # A supplementary-plane Han character is one selectable character despite two UTF-16 units.
        $nonSingleCandidates = @($result.candidates | Where-Object {
            $text = [string]$_.text
            $text.Length -gt 1 -and -not ($text.Length -eq 2 -and [char]::IsSurrogatePair($text, 0))
        })
        if ($case.ContainsKey('maximum_non_single_candidates') -and
            @($nonSingleCandidates).Count -gt [int]$case.maximum_non_single_candidates) {
            throw "Candidate-tier probe returned too many phrase/prefix candidates for $($case.input): $(@($nonSingleCandidates).Count)"
        }
        $fullCandidates = @(
            $result.candidates |
                Where-Object {
                    [int]$_.consumed_input_bytes -eq [int]$result.consumed_input_bytes
                }
        )
        if ($case.ContainsKey('maximum_full_candidates') -and
            @($fullCandidates).Count -gt [int]$case.maximum_full_candidates) {
            throw "Candidate-tier probe returned too many complete compositions for $($case.input): $(@($fullCandidates).Count)"
        }
        if ($case.ContainsKey('later_candidates_must_be_partial') -and
            [bool]$case.later_candidates_must_be_partial) {
            $homepageCompositionLimit = if ($case.ContainsKey('maximum_full_candidates')) {
                [int]$case.maximum_full_candidates
            }
            else {
                3
            }
            $laterFull = @(
                $result.candidates |
                    Select-Object -Skip $homepageCompositionLimit |
                    Where-Object {
                        [int]$_.consumed_input_bytes -eq [int]$result.consumed_input_bytes
                    }
            )
            if (@($laterFull).Count -ne 0) {
                throw "Candidate-tier probe leaked complete compositions into selection pages for $($case.input): $(@($laterFull.text) -join ', ')"
            }
        }
        if ($case.ContainsKey('maximum_incremental_deadline_steps') -and
            [int]$result.incremental_deadline_steps -gt
                [int]$case.maximum_incremental_deadline_steps) {
            throw "Candidate-tier probe exceeded the incremental deadline budget for $($case.input): $($result.incremental_deadline_steps)"
        }
        $results.Add([pscustomobject][ordered]@{
            candidate_view = $CandidateView.ToLowerInvariant()
            primary_top_candidate = [string]$result.primary_top_candidate
            case_id = if ($case.ContainsKey('id')) { [string]$case.id } else { [string]$case.input }
            input = [string]$result.input
            expected_candidate = $expectedCandidate
            top_candidate = [string]$result.top_candidate
            partial_candidate = if ($case.ContainsKey('partial')) { [string]$case.partial } else { '' }
            partial_consumed_input_bytes = if ($case.ContainsKey('partial_bytes')) { [int]$case.partial_bytes } else { 0 }
            candidate_count = [int]$result.candidate_count
            expected_ranked_candidate = if ($case.ContainsKey('expected_ranked_candidate')) {
                [string]$case.expected_ranked_candidate
            } else {
                ''
            }
            left_context = if ($case.ContainsKey('left_context')) {
                [string]$case.left_context
            } else {
                ''
            }
            incremental_deadline_steps = [int]$result.incremental_deadline_steps
            engine_elapsed_us = [int64]$result.engine_elapsed_us
            roundtrip_us = [int64]$result.roundtrip_us
        })
    }
}
finally {
    & $HostPath `
        --shutdown-existing true `
        --test-endpoint-scope $scope `
        --accept-timeout-ms 3000 `
        --io-timeout-ms 1000 | Out-Null
    if (-not $hostProcess.WaitForExit(5000)) {
        $hostProcess.Kill()
        $hostProcess.WaitForExit()
    }
    [void]$hostOutputTask.GetAwaiter().GetResult()
    [void]$hostErrorTask.GetAwaiter().GetResult()
    if (Test-Path -LiteralPath $userDataStore -PathType Leaf) {
        Remove-Item -LiteralPath $userDataStore -Force
    }
}

[ordered]@{
    schema = 'cnime-product-candidate-tier-gate-v1'
    candidate_view = $CandidateView.ToLowerInvariant()
    status = 'passed'
    protocol_minor = 5
    case_count = $results.Count
    maximum_engine_elapsed_us = [int64](
        @($results.engine_elapsed_us | Measure-Object -Maximum)[0].Maximum
    )
    pseudoword_measurement_scope = 'explicit-forbidden-candidates-only'
    pseudoword_case_count = $pseudowordCaseCount
    pseudoword_opportunities = $pseudowordOpportunities
    pseudoword_exposures = $pseudowordExposures
    pseudoword_exposure_rate = if ($pseudowordOpportunities -eq 0) {
        0.0
    } else {
        [double]$pseudowordExposures / [double]$pseudowordOpportunities
    }
    cases = @($results)
} | ConvertTo-Json -Depth 6
