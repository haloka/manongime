"""Expand assistant-authored Chinese/pinyin pairs into a reproducible 4,000-case checklist.

Pinyin comes from explicit, character-aligned templates and slot readings, never
from the IME under test. These are synthetic cases grouped into 160 template
families, not 4,000 independent naturally sampled sentences.
"""
from __future__ import annotations

import argparse
from collections import Counter
import hashlib
import itertools
import json
from pathlib import Path
import re
import string

ROOT = Path(__file__).resolve().parents[1]
SLOTS = {
    "person": """
我|wo
你|ni
我们|wo men
你们|ni men
大家|da jia
爸爸|ba ba
妈妈|ma ma
哥哥|ge ge
姐姐|jie jie
弟弟|di di
妹妹|mei mei
爷爷|ye ye
奶奶|nai nai
外公|wai gong
外婆|wai po
老师|lao shi
同学|tong xue
同事|tong shi
朋友|peng you
邻居|lin ju
老板|lao ban
经理|jing li
司机|si ji
师傅|shi fu
医生|yi sheng
护士|hu shi
同桌|tong zhuo
队友|dui you
同伴|tong ban
客人|ke ren
主人|zhu ren
孩子|hai zi
""",
    "time": """
明天|ming tian
后天|hou tian
下周|xia zhou
周末|zhou mo
周一|zhou yi
周二|zhou er
周三|zhou san
周四|zhou si
周五|zhou wu
周六|zhou liu
周日|zhou ri
下午|xia wu
晚上|wan shang
明早|ming zao
明晚|ming wan
下个月|xia ge yue
""",
    "place": """
学校|xue xiao
公司|gong si
车站|che zhan
机场|ji chang
公园|gong yuan
超市|chao shi
书店|shu dian
商场|shang chang
医院|yi yuan
图书馆|tu shu guan
博物馆|bo wu guan
电影院|dian ying yuan
体育馆|ti yu guan
办公室|ban gong shi
会议室|hui yi shi
实验室|shi yan shi
宿舍|su she
餐厅|can ting
食堂|shi tang
小区|xiao qu
广场|guang chang
地铁站|di tie zhan
停车场|ting che chang
公交站|gong jiao zhan
咖啡店|ka fei dian
快递站|kuai di zhan
服务台|fu wu tai
银行|yin hang
邮局|you ju
菜市场|cai shi chang
活动室|huo dong shi
游泳馆|you yong guan
""",
    "city": """
北京|bei jing
上海|shang hai
广州|guang zhou
深圳|shen zhen
天津|tian jin
重庆|chong qing
成都|cheng du
杭州|hang zhou
南京|nan jing
武汉|wu han
西安|xi an
苏州|su zhou
长沙|chang sha
宁波|ning bo
青岛|qing dao
济南|ji nan
厦门|xia men
福州|fu zhou
合肥|he fei
郑州|zheng zhou
昆明|kun ming
贵阳|gui yang
南宁|nan ning
海口|hai kou
兰州|lan zhou
银川|yin chuan
西宁|xi ning
太原|tai yuan
长春|chang chun
沈阳|shen yang
大连|da lian
哈尔滨|ha er bin
""",
    "food": """
米饭|mi fan
面条|mian tiao
包子|bao zi
馒头|man tou
饺子|jiao zi
汤圆|tang yuan
月饼|yue bing
苹果|ping guo
香蕉|xiang jiao
葡萄|pu tao
草莓|cao mei
西瓜|xi gua
桃子|tao zi
橙子|cheng zi
面包|mian bao
蛋糕|dan gao
饼干|bing gan
鸡蛋|ji dan
土豆|tu dou
红薯|hong shu
南瓜|nan gua
玉米|yu mi
白菜|bai cai
豆腐|dou fu
鱼肉|yu rou
鸡肉|ji rou
牛肉|niu rou
红枣|hong zao
花生|hua sheng
核桃|he tao
板栗|ban li
青菜|qing cai
""",
    "item": """
手机|shou ji
电脑|dian nao
耳机|er ji
键盘|jian pan
鼠标|shu biao
屏幕|ping mu
书包|shu bao
水杯|shui bei
台灯|tai deng
雨伞|yu san
鞋子|xie zi
外套|wai tao
衬衫|chen shan
毛巾|mao jin
牙刷|ya shua
杯子|bei zi
书架|shu jia
相机|xiang ji
手表|shou biao
背包|bei bao
皮带|pi dai
帽子|mao zi
围巾|wei jin
手套|shou tao
箱子|xiang zi
电池|dian chi
充电器|chong dian qi
遥控器|yao kong qi
打印机|da yin ji
路由器|lu you qi
洗衣机|xi yi ji
冰箱|bing xiang
""",
    "document": """
报表|bao biao
报告|bao gao
文件|wen jian
资料|zi liao
表格|biao ge
清单|qing dan
方案|fang an
计划|ji hua
合同|he tong
发票|fa piao
通知|tong zhi
草稿|cao gao
说明|shuo ming
目录|mu lu
账单|zhang dan
文章|wen zhang
""",
    "subject": """
中文|zhong wen
数学|shu xue
英语|ying yu
物理|wu li
化学|hua xue
生物|sheng wu
历史|li shi
地理|di li
音乐|yin yue
美术|mei shu
语文|yu wen
日语|ri yu
法语|fa yu
编程|bian cheng
写作|xie zuo
书法|shu fa
""",
}

FRAMES = {
    "daily": """
{person}今天想早点回家|{person} jin tian xiang zao dian hui jia
{person}把窗户轻轻关上了|{person} ba chuang hu qing qing guan shang le
{person}正在整理客厅的东西|{person} zheng zai zheng li ke ting de dong xi
{person}出门之前忘了拿钥匙|{person} chu men zhi qian wang le na yao shi
{person}回来以后先休息一会|{person} hui lai yi hou xian xiu xi yi hui
{person}觉得今天的天气很好|{person} jue de jin tian de tian qi hen hao
{person}听见楼下有人在说话|{person} ting jian lou xia you ren zai shuo hua
{person}把桌上的杯子收好了|{person} ba zhuo shang de bei zi shou hao le
{person}准备{time}打扫房间|{person} zhun bei {time} da sao fang jian
{person}刚刚接到了朋友的电话|{person} gang gang jie dao le peng you de dian hua
{person}想把这个消息告诉家人|{person} xiang ba zhe ge xiao xi gao su jia ren
{person}说今天晚上一起吃饭|{person} shuo jin tian wan shang yi qi chi fan
{person}已经把衣服晾在阳台了|{person} yi jing ba yi fu liang zai yang tai le
{person}正在门口等快递送过来|{person} zheng zai men kou deng kuai di song guo lai
{person}把这件事情记在本子上|{person} ba zhe jian shi qing ji zai ben zi shang
{person}希望今晚能够早点睡觉|{person} xi wang jin wan neng gou zao dian shui jiao
{person}说这张照片拍得很清楚|{person} shuo zhe zhang zhao pian pai de hen qing chu
{person}决定{time}去看朋友|{person} jue ding {time} qu kan peng you
{person}在{place}等了很久|{person} zai {place} deng le hen jiu
{person}提醒大家出门记得带伞|{person} ti xing da jia chu men ji de dai san
""",
    "office": """
{person}正在修改这份{document}|{person} zheng zai xiu gai zhe fen {document}
{person}已经把{document}发给我了|{person} yi jing ba {document} fa gei wo le
{person}想先确认一下会议时间|{person} xiang xian que ren yi xia hui yi shi jian
{person}准备{time}讨论这个方案|{person} zhun bei {time} tao lun zhe ge fang an
{person}把需要的资料整理好了|{person} ba xu yao de zi liao zheng li hao le
{person}说这份{document}需要重写|{person} shuo zhe fen {document} xu yao chong xie
{person}正在核对表格里的数字|{person} zheng zai he dui biao ge li de shu zi
{person}决定先处理最着急的事情|{person} jue ding xian chu li zui zhao ji de shi qing
{person}已经导出一份新的报表|{person} yi jing dao chu yi fen xin de bao biao
{person}把修改后的{document}保存了|{person} ba xiu gai hou de {document} bao cun le
{person}希望大家把问题说清楚|{person} xi wang da jia ba wen ti shuo qing chu
{person}正在给同事解释操作步骤|{person} zheng zai gei tong shi jie shi cao zuo bu zhou
{person}说下午的会议可能会推迟|{person} shuo xia wu de hui yi ke neng hui tui chi
{person}准备把这项任务交给同事|{person} zhun bei ba zhe xiang ren wu jiao gei tong shi
{person}已经确认了项目的进度|{person} yi jing que ren le xiang mu de jin du
{person}把今天的工作安排好了|{person} ba jin tian de gong zuo an pai hao le
{person}正在检查{document}有没有遗漏|{person} zheng zai jian cha {document} you mei you yi lou
{person}想把这部分内容写得更清楚|{person} xiang ba zhe bu fen nei rong xie de geng qing chu
{person}提醒大家及时回复邮件|{person} ti xing da jia ji shi hui fu you jian
{person}准备{time}提交这份{document}|{person} zhun bei {time} ti jiao zhe fen {document}
""",
    "travel": """
{person}准备{time}去{city}|{person} zhun bei {time} qu {city}
{person}已经买好了去{city}的车票|{person} yi jing mai hao le qu {city} de che piao
{person}打算坐地铁去{place}|{person} da suan zuo di tie qu {place}
{person}说路上有点堵车|{person} shuo lu shang you dian du che
{person}正在车站等下一班车|{person} zheng zai che zhan deng xia yi ban che
{person}提醒大家不要忘记行李|{person} ti xing da jia bu yao wang ji xing li
{person}已经到达{city}了|{person} yi jing dao da {city} le
{person}准备在{city}住几天|{person} zhun bei zai {city} zhu ji tian
{person}想问一下去{place}的路|{person} xiang wen yi xia qu {place} de lu
{person}说前面那个路口需要左转|{person} shuo qian mian na ge lu kou xu yao zuo zhuan
{person}正在查看列车的到站时间|{person} zheng zai cha kan lie che de dao zhan shi jian
{person}把身份证放进了包里|{person} ba shen fen zheng fang jin le bao li
{person}决定先找个地方休息一下|{person} jue ding xian zhao ge di fang xiu xi yi xia
{person}准备从{city}坐飞机回来|{person} zhun bei cong {city} zuo fei ji hui lai
{person}说这条路走起来很方便|{person} shuo zhe tiao lu zou qi lai hen fang bian
{person}在出发之前确认了地址|{person} zai chu fa zhi qian que ren le di zhi
{person}想趁着周末去{place}看看|{person} xiang chen zhe zhou mo qu {place} kan kan
{person}发现公交车已经开走了|{person} fa xian gong jiao che yi jing kai zou le
{person}打算{time}早点出门|{person} da suan {time} zao dian chu men
{person}说到了以后会给我发消息|{person} shuo dao le yi hou hui gei wo fa xiao xi
""",
    "food": """
{person}今天特别想吃{food}|{person} jin tian te bie xiang chi {food}
{person}买了一些新鲜的{food}|{person} mai le yi xie xin xian de {food}
{person}觉得这里的{food}很好吃|{person} jue de zhe li de {food} hen hao chi
{person}准备把{food}带回家|{person} zhun bei ba {food} dai hui jia
{person}想留一些{food}给家人|{person} xiang liu yi xie {food} gei jia ren
{person}正在厨房里准备晚饭|{person} zheng zai chu fang li zhun bei wan fan
{person}说饭已经做好了|{person} shuo fan yi jing zuo hao le
{person}想让大家过来吃月饼|{person} xiang rang da jia guo lai chi yue bing
{person}已经把碗筷摆好了|{person} yi jing ba wan kuai bai hao le
{person}准备{time}和朋友一起吃饭|{person} zhun bei {time} he peng you yi qi chi fan
{person}说这道菜的味道刚刚好|{person} shuo zhe dao cai de wei dao gang gang hao
{person}想先喝一杯温水|{person} xiang xian he yi bei wen shui
{person}觉得今天的面条有点咸|{person} jue de jin tian de mian tiao you dian xian
{person}已经把水果洗干净了|{person} yi jing ba shui guo xi gan jing le
{person}准备在饭后收拾桌子|{person} zhun bei zai fan hou shou shi zhuo zi
{person}说剩下的{food}可以带走|{person} shuo sheng xia de {food} ke yi dai zou
{person}希望{food}不要放得太久|{person} xi wang {food} bu yao fang de tai jiu
{person}准备尝尝刚买的{food}|{person} zhun bei chang chang gang mai de {food}
{person}把{food}放在桌子上了|{person} ba {food} fang zai zhuo zi shang le
{person}想问问还有没有{food}|{person} xiang wen wen hai you mei you {food}
""",
    "shopping": """
{person}准备买新的{item}|{person} zhun bei mai xin de {item}
{person}想先看看{item}的价格|{person} xiang xian kan kan {item} de jia ge
{person}正在比较不同的{item}|{person} zheng zai bi jiao bu tong de {item}
{person}说这个牌子的{item}不错|{person} shuo zhe ge pai zi de {item} bu cuo
{person}已经收到了新买的{item}|{person} yi jing shou dao le xin mai de {item}
{person}发现{item}的颜色不太合适|{person} fa xian {item} de yan se bu tai he shi
{person}准备问一下能不能退货|{person} zhun bei wen yi xia neng bu neng tui huo
{person}把购物清单放进包里了|{person} ba gou wu qing dan fang jin bao li le
{person}想给家里添些新的{item}|{person} xiang gei jia li tian xie xin de {item}
{person}说这次买的{item}很实用|{person} shuo zhe ci mai de {item} hen shi yong
{person}准备{time}去商场看看|{person} zhun bei {time} qu shang chang kan kan
{person}正在确认订单里的地址|{person} zheng zai que ren ding dan li de di zhi
{person}已经把付款记录保存了|{person} yi jing ba fu kuan ji lu bao cun le
{person}发现这家店今天没有开门|{person} fa xian zhe jia dian jin tian mei you kai men
{person}想知道{item}什么时候到货|{person} xiang zhi dao {item} shen me shi hou dao huo
{person}说买东西之前要看清尺寸|{person} shuo mai dong xi zhi qian yao kan qing chi cun
{person}准备把旧的{item}收起来|{person} zhun bei ba jiu de {item} shou qi lai
{person}已经把发票留好了|{person} yi jing ba fa piao liu hao le
{person}想换一种颜色的{item}|{person} xiang huan yi zhong yan se de {item}
{person}觉得{item}用起来挺方便|{person} jue de {item} yong qi lai ting fang bian
""",
    "technology": """
{person}准备先备份数据库|{person} zhun bei xian bei fen shu ju ku
{person}已经重新启动电脑了|{person} yi jing chong xin qi dong dian nao le
{person}正在查看程序的运行日志|{person} zheng zai cha kan cheng xu de yun xing ri zhi
{person}想把这个错误记录下来|{person} xiang ba zhe ge cuo wu ji lu xia lai
{person}说网页上的数据还没更新|{person} shuo wang ye shang de shu ju hai mei geng xin
{person}准备先检查网络连接|{person} zhun bei xian jian cha wang luo lian jie
{person}已经把文件上传好了|{person} yi jing ba wen jian shang chuan hao le
{person}发现密码输错了一次|{person} fa xian mi ma shu cuo le yi ci
{person}正在修改页面上的文字|{person} zheng zai xiu gai ye mian shang de wen zi
{person}想让按钮显示得更清楚|{person} xiang rang an niu xian shi de geng qing chu
{person}准备关闭不用的窗口|{person} zhun bei guan bi bu yong de chuang kou
{person}说这个问题应该先查原因|{person} shuo zhe ge wen ti ying gai xian cha yuan yin
{person}已经把测试结果保存了|{person} yi jing ba ce shi jie guo bao cun le
{person}正在比较更新前后的变化|{person} zheng zai bi jiao geng xin qian hou de bian hua
{person}想把这段代码重新整理一下|{person} xiang ba zhe duan dai ma chong xin zheng li yi xia
{person}准备检查文件是否完整|{person} zhun bei jian cha wen jian shi fou wan zheng
{person}说先不要删除原来的记录|{person} shuo xian bu yao shan chu yuan lai de ji lu
{person}发现输入法少显示了候选词|{person} fa xian shu ru fa shao xian shi le hou xuan ci
{person}希望这个功能能够自动完成|{person} xi wang zhe ge gong neng neng gou zi dong wan cheng
{person}准备把修复后的版本再测一遍|{person} zhun bei ba xiu fu hou de ban ben zai ce yi bian
""",
    "study": """
{person}准备{time}复习{subject}|{person} zhun bei {time} fu xi {subject}
{person}觉得{subject}这门课很有意思|{person} jue de {subject} zhe men ke hen you yi si
{person}正在整理今天的课堂笔记|{person} zheng zai zheng li jin tian de ke tang bi ji
{person}想把没有听懂的地方再看一遍|{person} xiang ba mei you ting dong de di fang zai kan yi bian
{person}已经把这道题做出来了|{person} yi jing ba zhe dao ti zuo chu lai le
{person}准备向老师请教这个问题|{person} zhun bei xiang lao shi qing jiao zhe ge wen ti
{person}说这本书需要慢慢读|{person} shuo zhe ben shu xu yao man man du
{person}正在查找这个词的意思|{person} zheng zai cha zhao zhe ge ci de yi si
{person}想学会怎么把话说清楚|{person} xiang xue hui zen me ba hua shuo qing chu
{person}准备把重要的内容记下来|{person} zhun bei ba zhong yao de nei rong ji xia lai
{person}已经完成了今天的作业|{person} yi jing wan cheng le jin tian de zuo ye
{person}觉得这段文章写得很生动|{person} jue de zhe duan wen zhang xie de hen sheng dong
{person}正在练习{subject}的基础知识|{person} zheng zai lian xi {subject} de ji chu zhi shi
{person}想找几个具体的例子看看|{person} xiang zhao ji ge ju ti de li zi kan kan
{person}准备{time}去图书馆看书|{person} zhun bei {time} qu tu shu guan kan shu
{person}说这次考试需要认真准备|{person} shuo zhe ci kao shi xu yao ren zhen zhun bei
{person}已经把借来的书还回去了|{person} yi jing ba jie lai de shu huan hui qu le
{person}正在给同学讲解这道题|{person} zheng zai gei tong xue jiang jie zhe dao ti
{person}想把自己的想法写成文章|{person} xiang ba zi ji de xiang fa xie cheng wen zhang
{person}希望下次能把这部分学明白|{person} xi wang xia ci neng ba zhe bu fen xue ming bai
""",
    "polyphone": """
{person}昨天把书还给我了|{person} zuo tian ba shu huan gei wo le
{person}还有几本书没有看完|{person} hai you ji ben shu mei you kan wan
{person}准备重新整理这些资料|{person} zhun bei chong xin zheng li zhe xie zi liao
{person}觉得这件行李特别重|{person} jue de zhe jian xing li te bie zhong
{person}坐在银行门口等我|{person} zuo zai yin hang men kou deng wo
{person}每天都坚持步行上班|{person} mei tian dou jian chi bu xing shang ban
{person}觉得这段音乐很好听|{person} jue de zhe duan yin yue hen hao ting
{person}今天过得特别快乐|{person} jin tian guo de te bie kuai le
{person}把头发剪短了一点|{person} ba tou fa jian duan le yi dian
{person}发现门口多了一辆车|{person} fa xian men kou duo le yi liang che
{person}正在调整机器的速度|{person} zheng zai tiao zheng ji qi de su du
{person}说这件事需要保持低调|{person} shuo zhe jian shi xu yao bao chi di diao
{person}看着窗外的落叶发呆|{person} kan zhe chuang wai de luo ye fa dai
{person}等了很久还是没有睡着|{person} deng le hen jiu hai shi mei you shui zhao
{person}说这里的门一直开着|{person} shuo zhe li de men yi zhi kai zhe
{person}担心这次又会着急|{person} dan xin zhe ci you hui zhao ji
{person}把这份材料处理好了|{person} ba zhe fen cai liao chu li hao le
{person}说到处都能看到花|{person} shuo dao chu dou neng kan dao hua
{person}走到拐角就转弯了|{person} zou dao guai jiao jiu zhuan wan le
{person}数清了桌上的杯子|{person} shu qing le zhuo shang de bei zi
""",
}


def parse_pairs(text):
    return [line.strip().split("|", 1) for line in text.strip().splitlines() if line.strip()]


def aligned(text, reading):
    syllables = reading.split()
    return bool(re.fullmatch(r"[\u3400-\u4dbf\u4e00-\u9fff]+", text)) and len(text) == len(syllables) and all(re.fullmatch("[a-z]+", value) for value in syllables)


def generate(excluded=()):
    slots = {key: parse_pairs(value) for key, value in SLOTS.items()}
    for key, values in slots.items():
        for text, reading in values:
            if not aligned(text, reading):
                raise ValueError(f"unaligned authored slot: {key} {text}")
    seen, rows, diagnostics = set(excluded), [], Counter()
    for domain, text in FRAMES.items():
        frames = parse_pairs(text)
        if len(frames) != 20:
            raise ValueError(f"domain needs 20 authored frames: {domain}")
        for frame_index, (sentence, reading) in enumerate(frames, 1):
            family = f"generated-{domain}-{frame_index:02d}"
            names = sorted({name for _, name, _, _ in string.Formatter().parse(sentence) if name})
            if set(names) != {name for _, name, _, _ in string.Formatter().parse(reading) if name}:
                raise ValueError("sentence and pronunciation templates differ")
            pool = []
            for values in itertools.product(*(slots[name] for name in names)):
                assignments = dict(zip(names, (value[0] for value in values)))
                if assignments.get("person") in ("我", "我们") and any(word in sentence for word in ("给我", "等我")):
                    continue
                target = sentence.format(**dict(zip(names, (value[0] for value in values))))
                pronunciation = reading.format(**dict(zip(names, (value[1] for value in values))))
                if not aligned(target, pronunciation):
                    raise ValueError(f"unaligned authored frame: {family} {target} | {pronunciation}")
                raw = "".join(pronunciation.split())
                if len(raw) > 64:
                    diagnostics["over_64_bytes_before_decoding"] += 1
                    continue
                priority = hashlib.sha256(("cnime-authored-sentences-v1|" + family + "|" + target).encode()).hexdigest()
                pool.append((priority, target, pronunciation, raw))
            picked = 0
            for priority, target, pronunciation, raw in sorted(pool):
                if target in seen:
                    continue
                seen.add(target)
                picked += 1
                identity = f"generated-{len(rows)+1:04d}"
                rows.append({"case_id": identity, "template_family": family, "domain": domain,
                             "split": "test", "context": "", "sentence": target + "。", "target": target,
                             "pinyin": pronunciation, "author_pinyin": pronunciation.split(), "raw_pinyin": raw,
                             "maximum_rank": 3, "source_kind": "assistant-authored-template-expansion",
                             "source_class": "synthetic", "generate_variants": False,
                             "label_status": "assistant-authored-before-decoding",
                             "sentence_sha256": hashlib.sha256(target.encode()).hexdigest(),
                             "pronunciation_text": target, "pronunciation_target_offset": 0})
                if picked == 25:
                    break
            if picked != 25:
                raise ValueError(f"not enough distinct valid sentences: {family} ({picked})")
    if len(rows) != 4000:
        raise ValueError("expected exactly 4,000 authored cases")
    return rows, diagnostics


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--exclude", type=Path, action="append", default=[])
    args = parser.parse_args()
    exclusions = set()
    for path in args.exclude:
        for line in path.read_text(encoding="utf-8-sig").splitlines():
            if line.strip():
                exclusions.add(json.loads(line)["target"])
    rows, diagnostics = generate(exclusions)
    args.out.mkdir(parents=True, exist_ok=False)
    jsonl = args.out / "sentences.jsonl"
    with jsonl.open("x", encoding="utf-8") as stream:
        for row in rows:
            stream.write(json.dumps(row, ensure_ascii=False) + "\n")
    with (args.out / "checklist.txt").open("x", encoding="utf-8") as stream:
        stream.write("CNIME 4000条助手生成句子与拼音检查清单\n160种句式，每种25条。拼音由句式和词槽显式编写；标点不进入拼音组合。\n原始任务清单不回填修改，实际通过/失败与延迟写入独立运行报告。\n\n")
        for row in rows:
            stream.write(f"[ ] {row['case_id']} | {row['sentence']} | {row['pinyin']} | {row['raw_pinyin']}\n")
    sha = lambda path: hashlib.sha256(path.read_bytes()).hexdigest()
    manifest = {"schema": "cnime-assistant-sentence-checklist-v1", "count": len(rows),
                "unique_sentences": len({row["target"] for row in rows}), "template_families": 160,
                "domain_counts": dict(Counter(row["domain"] for row in rows)), "sentences_sha256": sha(jsonl),
                "checklist_sha256": sha(args.out / "checklist.txt"), "generator_sha256": sha(Path(__file__)),
                "expected_policy": "exact target in actual primary top 3 with full original-byte consumption; latency separate",
                "pinyin_source": "explicit assistant-authored aligned templates and lexeme pronunciations; cross-check required before replay",
                "semantic_scope": "synthetic complete sentences; shared template families; not independent natural-user accuracy",
                "diagnostics": dict(diagnostics), "exclusions": [{"path": str(path), "sha256": sha(path)} for path in args.exclude]}
    (args.out / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(manifest, ensure_ascii=False), flush=True)


if __name__ == "__main__":
    main()
