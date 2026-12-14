#!/usr/bin/env python3
"""Build assets/lexicon/cnime-symbols.tsv from project-authored STEM/kaomoji tables
and in-repo Unicode Emoji 15.1 / CLDR 45 + mozillazg/pinyin-data assets.
"""

from __future__ import annotations

import re
import unicodedata
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
EMOJI_DIR = ROOT / "platforms" / "android" / "app" / "src" / "main" / "assets" / "emoji"
PINYIN_PATH = ROOT / "platforms" / "android" / "app" / "src" / "main" / "assets" / "pinyin" / "readings.txt"
OUT_PATH = ROOT / "assets" / "lexicon" / "cnime-symbols.tsv"

SLASH_CODE_RE = re.compile(r"^[A-Za-z0-9_-]+$")
PINYIN_CODE_RE = re.compile(r"^\*?[a-z]+$")

# Common prose words that must never trigger Channel A emoji companions automatically.
PROSE_STOPWORDS = {
    "zhongguo", "renmin", "women", "nimen", "tamen", "zhege", "nage", "shenme",
    "weishenme", "zenme", "keyi", "meiyou", "bushi", "shide", "haode",
    "xianzai", "shijian", "difang", "dongxi", "wenti", "fangfa", "gongzuo",
    "xuexi", "shenghuo", "shijie", "guojia", "chengshi", "diannao", "shouji",
    "kaishi", "jieshu", "xihuan", "zhidao", "renwei", "juede", "xiwang",
    "yinggai", "bixu", "keneng", "yijing", "haiyao", "yinwei", "suoyi",
    "ruguo", "suiran", "danshi", "erqie", "huozhe", "yibian", "yihou",
    "yiqian", "shihou", "zheyang", "nayang", "feichang", "tebie", "bijiao",
    "henhao", "henkuai", "gaoxing", "kuaile", "kaixin", "nanguo", "shangxin",
    "shengqi", "haipa", "danxin", "xiexie", "duibuqi", "meiguanxi", "zaijian",
    "nihao", "zaoshang", "wanshang", "jintian", "mingtian", "zuotian",
    "yueliang", "taiyang", "xingxing", "tiankong", "shui", "huo", "feng", "yu",
    "xue", "hua", "shu", "cao", "shan", "he", "hai", "dao", "lu", "che",
    "chuan", "feiji", "fangzi", "men", "chuang", "zhuozi", "yizi", "shu",
    "bi", "zhi", "qian", "yi", "er", "san", "si", "wu", "liu", "qi", "ba",
    "jiu", "shi", "bai", "qian", "wan", "diyi", "dier", "disan", "hongse",
    "huangse", "lanse", "lvse", "baise", "heise", "chengse", "zise", "huise",
    "nanren", "nvren", "haizi", "pengyou", "laoshi", "xuesheng", "yisheng",
    "jingcha", "gongren", "nongmin", "laoban", "tongshi", "jiaren", "baba",
    "mama", "gege", "jiejie", "didi", "meimei", "yeye", "nainai", "erzi",
    "nver", "xiansheng", "taitai", "xiaojie", "nvhai", "nanhai", "renlei",
    "dongwu", "zhiwu", "shuiguo", "shucai", "mifan", "miantiao", "jiaozi",
    "mianbao", "dangao", "niunai", "kafei", "chaye", "pijiu", "hongjiu",
    "yinyue", "dianying", "youxi", "yundong", "zuqiu", "lanqiu", "youyong",
    "paobu", "lvxing", "dushu", "xiezi", "huahua", "changge", "tiaowu",
    "shuijiao", "chifan", "heshui", "shangban", "xiaban", "fangjia", "guonian",
    "shengri", "jiehun", "qingzhu", "liwu", "dianhua", "youjian", "wangluo",
    "shuju", "daima", "chengxu", "xitong", "wenjian", "mima", "zhanghao",
    "yonghu", "fuwu", "pingtai", "yingyong", "gongju", "shezhi", "sousuo",
    "baocun", "shanchu", "xiugai", "tianjia", "chakan", "xiazai", "shangchuan",
    "fasong", "jieshou", "dakai", "guanbi", "qidong", "tingzhi", "chongqi",
    "jiancha", "ceshi", "fabu", "gengxin", "banben", "cuowu", "jinggao",
    "chenggong", "shibai", "wancheng", "quxiao", "queren", "fanhui", "jixu",
    "xinxi", "neirong", "biaoti", "miaoshu", "zhuangtai", "leixing", "mingcheng",
    "shuliang", "jiage", "shijian", "riqi", "didian", "yuanyin", "jieguo",
    "guocheng", "tiaojian", "guize", "biaozhun", "yaoqiu", "jihua", "mubiao",
    "fangxiang", "weizhi", "juli", "sudu", "daxiao", "changdu", "kuandu",
    "gaodu", "zhongliang", "wendu", "yali", "nengliang", "dianya",
    "dianliu", "dianzu", "gonglv", "pinlv", "bochang", "mianji", "tiji",
    "rongji", "midu", "nongdu", "zhiliang", "shuzhi", "bili", "baifenbi",
    "jishu", "oushu", "zhishu", "zhengshu", "fushu", "xiaoshu", "fenshu",
    "hanshu", "fangcheng", "juzhen", "xiangliang", "jihe", "shuxue", "wuli",
    "huaxue", "shengwu", "dili", "lishi", "zhengzhi", "jingji", "wenhua",
    "yishu", "kexue", "jishu", "gongcheng", "yixue", "falv", "jiaoyu",
    "shehui", "huanjing", "ziyuan", "nengyuan", "jiaotong", "tongxin",
    "anquan", "jiankang", "huanbao", "chuangxin", "fazhan", "gaige",
    "hezuo", "jingzheng", "yingxiang", "zuoyong", "jiazhi", "yiyi",
    "guanxi", "lianxi", "qubie", "tedian", "youshi", "quedian",
    "jiandan", "fuza", "rongyi", "kunnan", "zhongyao", "biyao",
    "zhuyao", "jiben", "yiban", "putong", "teshu", "zhengchang",
    "yichang", "zhengque", "cuowu", "zhenshi", "xujia", "mingxian",
    "qingchu", "mohu", "zhunque", "jingque", "wanzheng", "bufen",
    "quanbu", "suoyou", "meiyige", "renhe", "qita", "lingwai",
    "tongshi", "yizhi", "xiangtong", "butong", "xiangsi",
    "xiangfan", "duiyu", "guanyu", "genju", "anzhao", "tongguo",
    "liyong", "shiyong", "caiyong", "jinxing", "kaizhan", "shishi",
    "wancheng", "shixian", "tigao", "jiangdi", "zengjia",
    "jianshao", "kuoda", "suoxiao", "gaishan", "jiaqiang", "baohu",
    "kongzhi", "guanli", "tiaozheng", "youhua", "jiejue", "chuli",
    "fenxi", "yanjiu", "taolun", "kaolv", "jueding", "xuanze",
    "queding", "zhiding", "sheji", "kaifa", "goujian", "chuangjian",
    "shengcheng", "zhizuo", "shengchan", "zhizao", "tigong", "huoqu",
    "shouji", "zhengli", "fenlei", "paixu", "shaixuan", "pipei",
    "zhuanhuan", "jiexi", "bianma", "jiema", "yasuo", "jieya",
    "jiami", "jiemi", "yanzheng", "jiaoyan", "beifen", "huifu",
    "qianyi", "tongbu", "fenxiang", "tuijian", "pingjia", "fankui",
    "baogao", "zongjie", "jilu", "rizhi", "tongji", "jiankong",
    "yujing", "baojing", "paicha", "xiufu", "qingli", "shifang",
    "huishou", "xiaohui", "baoliu", "hulue", "jinzhi", "yunxu",
    "shouquan", "jujue", "jieshou", "chengren", "fouren", "zhichi",
    "fandui", "bangzhu", "zhidao", "peixun", "fuwu", "hezuo",
    "xiaoyi", "xiaolv", "xingneng", "wending", "kekao", "linghuo",
    "fangbian", "shiyong", "meiguan", "shushi", "jiankang", "kuaile",
    "xingfu", "meihao", "pingan", "shunli", "chenggong", "shengli",
    "guanjun", "diyi", "zuihao", "zuijia", "zuidi", "zuigao",
    "zuida", "zuixiao", "zuixin", "zuizhong", "zuichu", "zuihou",
    "xinxin", "kexue", "shiyan", "jiance", "celiang", "jisuan",
    "tuidao", "zhengming", "dingli", "gongshi", "dinglv", "yuanli",
    "lilun", "moxing", "suanfa", "jiegou", "shuxing", "tezheng",
    "zhibiao", "canshu", "bianliang", "changliang", "xishu", "zhishu",
    "duishu", "weifen", "daoshu", "jixian", "jishu", "gailv",
    "tongji", "fangcha", "junzhi", "zhongweishu", "zhengtai", "fenbu",
    "caiyang", "guji", "jianyan", "huigui", "fenlei", "julei",
    "jiangwei", "youhua", "diedai", "shoulian", "wucha", "jingdu",
    "zhaohui", "zhunque", "pingheng", "wending", "fuhe", "guize",
    "caozuo", "zhiling", "mingling", "jiaoben", "peizhi", "huanjing",
    "yilai", "mokuai", "zujian", "jiekou", "xieyi", "biaozhun",
    "geshi", "leibie", "duixiang", "shili", "fangfa", "shijian",
    "xiaoxi", "tongzhi", "qingqiu", "xiangying", "huidiao", "yibu",
    "bingfa", "bingxing", "suo", "duilie", "zhan", "dui", "shu",
    "tu", "biao", "lian", "wang", "dian", "xian", "mian", "ti",
    "jiao", "bian", "ding", "huan", "yuan", "fang", "qiu", "zhu",
    "zhui", "tai", "leng", "re", "gao", "di", "da", "xiao", "duo",
    "shao", "kuai", "man", "chang", "duan", "kuan", "zhai", "hou",
    "bao", "qing", "zhong", "qiang", "ruo", "xin", "jiu", "lao",
    "shao", "hao", "huai", "zhen", "jia", "dui", "cuo", "zheng",
    "fu", "ling", "yi", "liang", "ban", "quan", "kong", "man",
    "kai", "guan", "shang", "xia", "zuo", "you", "qian", "hou",
    "nei", "wai", "zhong", "jian", "pang", "bian", "tou", "wei",
    "shou", "mo", "chu", "zhong", "wan", "zao", "chi", "jin",
    "yuan", "shen", "qian", "ming", "an", "liang", "hei", "bai",
    "hong", "huang", "lan", "lv", "qing", "zi", "hui", "jin",
    "yin", "tong", "tie", "gang", "shi", "tu", "mu", "cao", "hua",
    "ye", "guo", "gen", "zhi", "miao", "zhong", "chong", "yu",
    "niao", "shou", "mao", "gou", "zhu", "niu", "yang", "ma",
    "ji", "ya", "e", "she", "long", "hu", "tu", "hou", "shu",
    "xiong", "lang", "hu", "bao", "shi", "xiang", "lu", "gui",
    "wa", "die", "feng", "yi", "wen", "ying", "zhizhu", "mayi",
    "hudie", "mifeng", "qingting", "xishuai", "tanglang", "piao",
    "xin", "yan", "er", "kou", "bi", "shou", "jiao", "tui",
    "gebo", "shouzhao", "zhijia", "toufa", "lian", "zui", "ya",
    "she", "yanjing", "erduo", "bizi", "meimao", "huzi", "bozi",
    "jianbang", "xiong", "duzi", "yao", "bei", "pi", "gu", "rou",
    "xue", "lei", "han", "qi", "sheng", "yin", "guang", "ying",
    "dian", "ci", "li", "neng", "re", "wen", "shi", "ya", "su",
    "zhong", "zhi", "liang", "shu", "du", "fen", "miao", "shi",
    "ri", "yue", "nian", "zhou", "ji", "dai", "shi", "jie", "dian",
    "qi", "ke", "miao", "hao", "wei", "na", "pi", "fei", "a",
    "qian", "zhao", "ji", "tai", "pai", "ai", "ze", "yao",
    "deng", "ji", "he", "cha", "ji", "shang", "mi", "fang",
    "gen", "dao", "ji", "wei", "pian", "quan", "pian", "huan",
    "biao", "lie", "hang", "ge", "kuang", "tiao", "duan", "ju",
    "ci", "zi", "fu", "hao", "biao", "dian", "yin", "kuo", "wen",
    "tan", "dun", "ju", "dou", "fen", "mao", "sheng", "po",
    "lian", "xie", "shu", "heng", "pie", "na", "dian", "zhe",
    "gou", "ti", "wan", "pan", "xuan", "zhuan", "yi", "dong",
    "ting", "zou", "pao", "tiao", "fei", "pa", "you", "hua",
    "gun", "zhuan", "yao", "bai", "zhen", "dou", "chan", "zhuang",
    "ji", "da", "qiao", "pai", "mo", "ca", "la", "tui", "ba",
    "cha", "na", "zhua", "wo", "chi", "bao", "ju", "tai", "kang",
    "bei", "tiao", "dan", "ti", "lin", "duan", "peng", "duan",
    "zhe", "qie", "ge", "jian", "si", "che", "zha", "ya", "ji",
    "niu", "ning", "juan", "zhe", "die", "juan", "pu", "zhan",
    "juan", "shu", "shou", "cang", "cang", "duo", "bi", "tao",
    "zhui", "gan", "zhao", "xun", "mi", "cha", "kan", "jian",
    "guan", "wang", "ting", "wen", "chang", "xiu", "mo", "chu",
    "gan", "jue", "xiang", "si", "yi", "nian", "wang", "ji",
    "xue", "xi", "du", "xie", "shuo", "jiang", "tan", "lun",
    "wen", "da", "jiao", "xue", "yan", "jiu", "kao", "shi",
    "suan", "ji", "ce", "liang", "hua", "hui", "xie", "yin",
    "pai", "she", "lu", "bo", "fang", "ting", "zan", "ting",
    "wan", "shua", "xi", "le", "xiao", "ku", "nu", "ai", "le",
    "chou", "you", "si", "pa", "jing", "xia", "yi", "huo",
    "wang", "pan", "ai", "hen", "xi", "huan", "tao", "yan",
    "xin", "shang", "zan", "mei", "kua", "pi", "ping", "ma",
    "chao", "feng", "hong", "pian", "shua", "diao", "xi",
    "xie", "dao", "qian", "ren", "cuo", "yuan", "liang",
    "gan", "xie", "zhu", "he", "bai", "tuo", "qing", "qiu",
    "ming", "ling", "yun", "xu", "tong", "yi", "ju", "jue",
    "fan", "dui", "zhi", "chi", "bang", "zhu", "jiu", "hu",
    "zhi", "liao", "chi", "he", "shui", "chuan", "dai", "zhu",
    "xing", "zou", "zuo", "wo", "tang", "zhan", "li", "dun",
    "gui", "pa", "xi", "shua", "sao", "ca", "xi", "shai",
    "liang", "tang", "yun", "feng", "bu", "zhi", "xiu", "jian",
    "gai", "zao", "chai", "hui", "po", "huai", "sun", "shao",
    "kao", "zhu", "jian", "chao", "zheng", "dun", "zhua",
    "pao", "chong", "qie", "ban", "ban", "hun", "he", "rong",
    "jie", "dong", "bing", "hua", "zheng", "fa", "ning", "jie",
    "sheng", "zhang", "kai", "hua", "jie", "guo", "ku", "wei",
    "si", "wang", "huo", "sheng", "cun", "bing", "tong", "shang",
    "si", "bing", "teng", "yang", "suan", "ma", "lei", "kun",
    "e", "ke", "bao", "zui", "xing", "meng", "huan", "zhen",
    "jia", "xiang", "si", "yi", "xin", "ling", "hun", "shen",
    "gui", "guai", "mo", "xian", "fo", "dao", "jiao", "li",
    "yi", "su", "feng", "xing", "yun", "ming", "fu", "huo",
    "ji", "xiong", "an", "wei", "xian", "nan", "yi", "rong",
    "kuai", "man", "zao", "wan", "jiu", "zan", "chang", "duan",
    "qian", "hou", "zuo", "you", "shang", "xia", "zhong", "wai",
    "nei", "bian", "jiao", "zhong", "xin", "yuan", "dian",
    "xian", "mian", "ti", "ji", "xing", "zhuang", "se", "cai",
    "guang", "ming", "an", "ying", "xiang", "sheng", "yin",
    "wei", "dao", "qi", "wen", "du", "liang", "jia", "zhi",
    "yi", "yi", "li", "bi", "shi", "qing", "li", "fa", "gui",
    "ze", "tiao", "jian", "yin", "guo", "guan", "xi", "lian",
    "jie", "he", "fen", "li", "zong", "ti", "bu", "fen",
    "ge", "ti", "qun", "ti", "lei", "bie", "zhong", "lei",
    "pin", "zhong", "xing", "hao", "gui", "ge", "can", "shu",
    "biao", "zhun", "deng", "ji", "shui", "ping", "cheng", "du",
    "fan", "wei", "jie", "xian", "ji", "xian", "zhuang", "tai",
    "qing", "kuang", "xing", "shi", "qu", "shi", "bian", "hua",
    "fa", "zhan", "jin", "bu", "tui", "bu", "cheng", "gong",
    "shi", "bai", "jing", "yan", "jiao", "xun", "wen", "ti",
    "kun", "nan", "mao", "dun", "chong", "tu", "wei", "ji",
    "ji", "hui", "tiao", "zhan", "feng", "xian", "shou", "yi",
    "sun", "shi", "dai", "jia", "cheng", "ben", "xiao", "yi",
    "xiao", "lv", "zhi", "liang", "shu", "liang", "shun", "xu",
    "ci", "xu", "jie", "gou", "ti", "xi", "wang", "luo",
    "ping", "tai", "ji", "chu", "he", "xin", "guan", "jian",
    "zhong", "dian", "nan", "dian", "re", "dian", "liang", "dian",
    "you", "dian", "que", "dian", "te", "dian", "ben", "zhi",
    "xian", "xiang", "gui", "lv", "yuan", "ze", "fang", "zhen",
    "zheng", "ce", "cuo", "shi", "ban", "fa", "fang", "an",
    "ji", "hua", "an", "pai", "bu", "shu", "shi", "shi",
    "zhi", "xing", "cao", "zuo", "kong", "zhi", "guan", "li",
    "jian", "du", "jian", "cha", "ping", "gu", "kao", "he",
    "shen", "he", "yan", "shou", "zong", "jie", "fan", "kui",
    "gai", "jin", "you", "hua", "wan", "shan", "chuang", "xin",
    "tu", "po", "bian", "ge", "zhuan", "xing", "sheng", "ji",
    # Specifically ambiguous 2-char pinyin words from Emoji short names
    "weixiao", "kaixin", "daxiao", "shanggan", "shiwang", "haixiu",
    "jingya", "nanshou", "kuku", "shui", "shuimian", "shuijiao",
    "sikao", "yihuo", "fennu", "kaolv", "wunai", "keai",
    "piaoliang", "meili", "aiqing", "xianzai", "dianzan", "qingzhu",
    "huanying", "gaobie", "zaijian", "xiexie", "baozha", "shandian",
    "taiyang", "yueliang", "xingxing", "caihong", "xuebao", "jiangyu",
    "yusan", "qiche", "feiji", "huoche", "lunchuan", "zixingche",
    "dianhua", "diannao", "shouji", "xiangji", "dianshi", "shoubiao",
    "naozhong", "yaoshi", "suo", "qianbao", "yinhang", "xinyong",
    "fapiao", "wenjian", "shuben", "biji", "riqi", "rili",
    "jiandao", "chui", "banshou", "chilun", "lianjie", "tuding",
    "baoguo", "xinfeng", "youxiang", "lajitong", "gouwu", "liwu",
    "jiangbei", "jinpai", "zuanshi", "huangguan", "maozi", "yanjing",
    "yifu", "kuzi", "xiezi", "wazi", "shoutao", "weijin",
    "beibao", "kafei", "naicha", "pijiu", "hongjiu", "dangao",
    "binggan", "qiaokeli", "bingqilin", "mianbao", "hanbao", "pisa",
    "shousi", "lamian", "jiaozi", "mifan", "pingguo", "xiangjiao",
    "putao", "xigua", "caomei", "yingtao", "taozi", "ningmeng",
    "juzi", "boluo", "mangguo", "fanqie", "qiezi", "tudou",
    "huluobo", "yumi", "lajiao", "mogu", "huasheng", "dami",
    "jidan", "niunai", "nai", "rou", "jitui", "peigen",
    "xiaomao", "xiaogou", "xiongmao", "laohu", "shizi", "daxiang",
    "houzi", "tuzi", "huli", "xiaozhu", "qingwa", "wugui",
    "pangxie", "longxia", "zhangyu", "jingyu", "haitun", "qie",
    "laoying", "maotouying", "hudie", "mifeng", "woniu", "konglong",
    "meigui", "xiangrikui", "yujinxiang", "yinghua", "fengye", "sanyecao",
    "xianrenzhang", "zhibei", "dengpao", "lazhu", "shoudiantong",
    "yinle", "jita", "gangqin", "xiaotiqin", "maikefeng", "erji",
    "zuqiu", "lanqiu", "bangqiu", "wangqiu", "paiqiu", "pingpang",
    "yumaoqiu", "youyong", "paobu", "huaxue", "qixing", "dengshan",
    "yiyuan", "xuexiao", "gongsi", "yinhang", "fandian", "jiudian",
    "jichang", "chezhan", "gongyuan", "bowuguan", "tushuguan",
    "daxue", "jiaoshi", "yisheng", "hushi", "chengxuyuan", "gongchengshi",
    "kexuejia", "laoshi", "xuesheng", "jingcha", "xiaofangyuan",
    "chuishi", "nongmin", "yihang", "huojian", "weixing", "diqiu",
    "huoshan", "haibin", "shamo", "senlin", "caoyuan", "pubu",
    "wenquan", "chengbao", "qiaoliang", "gaosu", "tielu", "ditie",
    "gongjiao", "chuzuche", "jingche", "jiuhuche", "xiaofangche",
    "dabian", "goutou", "baobao", "aixin", "hongxin", "huangxin",
    "lanxin", "lvxin", "zixin", "heixin", "baixin", "suixin",
    "qingshu", "yanhua", "qiqiu", "caidai", "shengdanshu",
    "nangua", "youling", "kulou", "waixingren", "jiqiren",
    "emo", "tianshi", "gongzhu", "wangzi", "chaoshen", "shayu",
    "kongque", "hema", "changjinglu", "ciwei", "kaola", "daishu",
    "luotuo", "banma", "daxingxing", "xiniu", "eyu", "haitun",
    "shanhu", "shuimu", "beike", "zhenzhu", "bingkuai", "yanwu",
    "huoyan", "shuidi", "langhua", "xuanfeng", "longjuanfeng",
    "taifeng", "shandian", "xuehua", "bingbao", "duoyun", "qingtian",
    "yutian", "yintian", "wumai", "yueliang", "taiyang", "ban",
    "banben", "banmian", "zhidao", "zhiyin", "zhizhu", "zhiwu",
    "gongju", "gongcheng", "shebei", "yiqi", "shiyan", "huaxue",
    "wuli", "shuxue", "daima", "ruanjian", "yingjian", "wangluo",
    "yun", "yunduan", "fuwuqi", "shujuku", "suanfa", "moxing",
}

# Curated STEM, Greek, Math, Logic, Arrow, Unit, Sup/Sub, Number, Emoji, Kaomoji entries:
# (symbol, category, slash_codes, pinyin_codes, priority, label)
CURATED_ENTRIES: list[tuple[str, str, list[str], list[str], int, str]] = [
    # --- Greek Lowercase ---
    ("α", "greek", ["alpha", "al"], ["*aerfa"], 980, "希腊字母 alpha"),
    ("β", "greek", ["beta", "be"], ["*beita"], 975, "希腊字母 beta"),
    ("γ", "greek", ["gamma", "ga"], ["*gama"], 970, "希腊字母 gamma"),
    ("δ", "greek", ["delta", "de"], ["*deerta", "*daierta"], 968, "希腊字母 delta"),
    ("ε", "greek", ["epsilon", "eps"], ["*yibusilong", "*yipuxilong"], 965, "希腊字母 epsilon"),
    ("ϵ", "greek", ["varepsilon", "veps"], [], 820, "变体 epsilon"),
    ("ζ", "greek", ["zeta"], ["*zeita"], 910, "希腊字母 zeta"),
    ("η", "greek", ["eta"], ["*yita"], 940, "希腊字母 eta"),
    ("θ", "greek", ["theta", "th"], ["*xita"], 966, "希腊字母 theta"),
    ("ϑ", "greek", ["vartheta", "vth"], [], 810, "变体 theta"),
    ("ι", "greek", ["iota"], [], 880, "希腊字母 iota"),
    ("κ", "greek", ["kappa"], ["*kapa"], 905, "希腊字母 kappa"),
    ("λ", "greek", ["lambda", "lam"], ["*lamuda"], 972, "希腊字母 lambda"),
    ("μ", "greek", ["mu", "miu"], ["*miu"], 964, "希腊字母 mu"),
    ("ν", "greek", ["nu"], ["niu"], 915, "希腊字母 nu"),
    ("ξ", "greek", ["xi"], ["*kesai"], 920, "希腊字母 xi"),
    ("ο", "greek", ["omicron"], [], 850, "希腊字母 omicron"),
    ("π", "greek", ["pi"], ["pai", "*yuanzhoulv"], 985, "圆周率 pi"),
    ("ϖ", "greek", ["varpi"], [], 790, "变体 pi"),
    ("ρ", "greek", ["rho"], ["rou"], 945, "希腊字母 rho"),
    ("ϱ", "greek", ["varrho"], [], 785, "变体 rho"),
    ("σ", "greek", ["sigma", "sig"], ["*xigema"], 967, "希腊字母 sigma"),
    ("ς", "greek", ["varsigma"], [], 780, "词尾 sigma"),
    ("τ", "greek", ["tau"], ["tao"], 950, "希腊字母 tau"),
    ("υ", "greek", ["upsilon"], [], 860, "希腊字母 upsilon"),
    ("φ", "greek", ["phi"], ["*fai"], 962, "希腊字母 phi"),
    ("ϕ", "greek", ["varphi", "vphi"], [], 900, "变体 phi"),
    ("χ", "greek", ["chi"], ["kai"], 918, "希腊字母 chi"),
    ("ψ", "greek", ["psi"], ["*pusai"], 935, "希腊字母 psi"),
    ("ω", "greek", ["omega", "om"], ["*oumiga"], 969, "希腊字母 omega"),

    # --- Greek Uppercase ---
    ("Α", "greek", ["Alpha"], [], 760, "大写 Alpha"),
    ("Β", "greek", ["Beta"], [], 755, "大写 Beta"),
    ("Γ", "greek", ["Gamma"], [], 895, "大写 Gamma"),
    ("Δ", "greek", ["Delta"], ["*dadelta"], 948, "增量 / 拉普拉斯 Delta"),
    ("Ε", "greek", ["Epsilon"], [], 745, "大写 Epsilon"),
    ("Ζ", "greek", ["Zeta"], [], 740, "大写 Zeta"),
    ("Η", "greek", ["Eta"], [], 735, "大写 Eta"),
    ("Θ", "greek", ["Theta"], [], 890, "大写 Theta"),
    ("Ι", "greek", ["Iota"], [], 730, "大写 Iota"),
    ("Κ", "greek", ["Kappa"], [], 725, "大写 Kappa"),
    ("Λ", "greek", ["Lambda"], [], 885, "大写 Lambda"),
    ("Μ", "greek", ["Mu"], [], 720, "大写 Mu"),
    ("Ν", "greek", ["Nu"], [], 715, "大写 Nu"),
    ("Ξ", "greek", ["Xi"], [], 840, "大写 Xi"),
    ("Ο", "greek", ["Omicron"], [], 710, "大写 Omicron"),
    ("Π", "greek", ["Pi"], [], 875, "大写 Pi"),
    ("Ρ", "greek", ["Rho"], [], 705, "大写 Rho"),
    ("Σ", "greek", ["Sigma"], [], 912, "大写 Sigma"),
    ("Τ", "greek", ["Tau"], [], 700, "大写 Tau"),
    ("Υ", "greek", ["Upsilon"], [], 695, "大写 Upsilon"),
    ("Φ", "greek", ["Phi"], [], 888, "大写 Phi"),
    ("Χ", "greek", ["Chi"], [], 690, "大写 Chi"),
    ("Ψ", "greek", ["Psi"], [], 865, "大写 Psi"),
    ("Ω", "greek", ["Omega"], ["*oumiga"], 930, "欧姆 / 大写 Omega"),

    # --- Math Operators, Relations, Calculus & Geometry ---
    ("±", "math", ["pm", "plusminus"], ["zhengfu", "*zhengfuhao"], 970, "正负号"),
    ("∓", "math", ["mp", "minusplus"], ["fuzheng"], 870, "负正号"),
    ("×", "math", ["times", "mul"], ["chenghao", "*chacheng"], 980, "乘号"),
    ("÷", "math", ["div"], ["chuhao"], 975, "除号"),
    ("·", "math", ["cdot", "dot"], ["diancheng"], 950, "点乘"),
    ("∘", "math", ["circ", "compose"], ["fuhe"], 880, "函数复合"),
    ("∗", "math", ["ast", "conv"], ["juanji"], 860, "卷积 / 星号算子"),
    ("⊕", "math", ["oplus", "xor_op"], ["zhijiehe", "yihuo"], 925, "直和 / 异或"),
    ("⊗", "math", ["otimes"], ["zhangliangji", "zhiji"], 920, "张量积"),
    ("⊙", "math", ["odot"], ["hadama"], 890, "Hadamard 积"),
    ("⊖", "math", ["ominus"], [], 810, "圆减"),
    ("⊘", "math", ["oslash"], [], 800, "圆除"),
    ("√", "math", ["sqrt"], ["genhao", "*kaigenhao"], 985, "平方根"),
    ("∛", "math", ["cbrt"], ["lifanggen"], 895, "立方根"),
    ("∜", "math", ["qdrt", "fourthroot"], ["sicifanggen"], 840, "四次方根"),
    ("∞", "math", ["infty", "inf"], ["wuqiong", "*wuqiongda"], 990, "无穷大"),
    ("∝", "math", ["propto", "prop"], ["zhengbiyu"], 915, "正比于"),
    ("∑", "math", ["sum"], ["qiuhe", "*qiuhefuhao"], 982, "求和"),
    ("∏", "math", ["prod"], ["liancheng", "*lianchengfuhao"], 955, "连乘"),
    ("∐", "math", ["coprod"], [], 820, "余积"),
    ("∫", "math", ["int"], ["jifen", "*jifenhao"], 984, "积分"),
    ("∬", "math", ["iint"], ["erchongjifen"], 910, "二重积分"),
    ("∭", "math", ["iiint"], ["sanchongjifen"], 885, "三重积分"),
    ("∮", "math", ["oint"], ["huanlujifen", "*quxianjifen"], 930, "环路积分"),
    ("∯", "math", ["oiint"], ["biqumianjifen"], 835, "闭曲面积分"),
    ("∰", "math", ["oiiint"], [], 815, "闭体积分"),
    ("∂", "math", ["partial", "pd"], ["piandao", "*piandaoshu"], 978, "偏导数"),
    ("∇", "math", ["nabla", "grad"], ["tidu", "*sanlazi"], 968, "梯度 / Nabla"),
    ("∆", "math", ["increment", "laplace"], [], 855, "增量算子"),
    ("≠", "math", ["neq", "ne"], ["budengyu"], 988, "不等于"),
    ("≈", "math", ["approx"], ["yuedengyu"], 986, "约等于"),
    ("≅", "math", ["cong"], ["quandeng"], 912, "全等 / 同构"),
    ("≡", "math", ["equiv"], ["hengdengyu", "tongyu"], 940, "恒等于 / 同余"),
    ("≢", "math", ["nequiv"], ["buhengdeng"], 830, "不恒等于"),
    ("∼", "math", ["sim"], ["xiangsi", "fucong"], 895, "相似 / 服从分布"),
    ("≃", "math", ["simeq"], ["jianjindengyu"], 865, "渐近等于"),
    ("≪", "math", ["ll"], ["yuanxiaoyu"], 905, "远小于"),
    ("≫", "math", ["gg"], ["yuandayu"], 904, "远大于"),
    ("≤", "math", ["leq", "le"], ["xiaoyudengyu"], 987, "小于等于"),
    ("≥", "math", ["geq", "ge"], ["dayudengyu"], 986, "大于等于"),
    ("≪", "math", ["ll"], [], 905, "远小于"),
    ("≲", "math", ["lesssim"], [], 825, "小于或相似"),
    ("≳", "math", ["gtrsim"], [], 824, "大于或相似"),
    ("≜", "math", ["triangleq", "defeq"], ["dingyiwei"], 916, "定义为"),
    ("≔", "math", ["coloneqq", "assign"], ["dingyiwei"], 914, "冒号定义为"),
    ("≕", "math", ["eqqcolon"], [], 820, "等于冒号"),
    ("≐", "math", ["doteq"], [], 835, "趋近于"),
    ("⟨", "math", ["langle", "bra"], ["jiankuohao"], 908, "左尖括号 / Dirac Bra"),
    ("⟩", "math", ["rangle", "ket"], ["youjiankuohao"], 907, "右尖括号 / Dirac Ket"),
    ("⌈", "math", ["lceil"], ["xiangshangquzheng"], 875, "上取整左"),
    ("⌉", "math", ["rceil"], [], 874, "上取整右"),
    ("⌊", "math", ["lfloor"], ["xiangxiaquzheng"], 873, "下取整左"),
    ("⌋", "math", ["rfloor"], [], 872, "下取整右"),
    ("‖", "math", ["norm", "parallel", "Vert"], ["fanshu", "pingxing"], 922, "范数 / 平行"),
    ("⊥", "math", ["perp", "bot"], ["chuizhi", "zhengjiao"], 938, "垂直 / 正交"),
    ("∠", "math", ["angle"], ["jiaodu", "*jiaofuhao"], 928, "角"),
    ("∟", "math", ["rightangle"], ["zhijiao"], 845, "直角"),
    ("△", "math", ["triangle"], ["sanjiaoxing"], 902, "三角形"),
    ("▱", "math", ["parallelogram"], ["pingxingsibianxing"], 810, "平行四边形"),
    ("⊙", "math", ["circleddot"], [], 850, "圆心点"),
    ("′", "math", ["prime"], ["yijiedao"], 926, "一阶导数撇"),
    ("″", "math", ["dprime"], ["erjiedao"], 882, "二阶导数双撇"),
    ("‴", "math", ["tprime"], [], 820, "三阶导数三撇"),
    ("†", "math", ["dagger"], ["gongzhuanzhi"], 890, "共轭转置 / 剑号"),
    ("‡", "math", ["ddagger"], [], 815, "双剑号"),
    ("…", "math", ["ldots", "hellip"], [], 860, "低省略号"),
    ("⋯", "math", ["cdots"], [], 865, "中省略号"),
    ("⋮", "math", ["vdots"], [], 840, "竖省略号"),
    ("⋱", "math", ["ddots"], [], 838, "斜省略号"),
    ("½", "math", ["half"], ["erfenyi"], 890, "二分之一"),
    ("⅓", "math", ["third"], ["sanfenyi"], 860, "三分之一"),
    ("⅔", "math", ["twothirds"], ["sanfener"], 855, "三分之二"),
    ("¼", "math", ["quarter"], ["sifenyi"], 885, "四分之一"),
    ("¾", "math", ["threequarters"], ["sifensan"], 880, "四分之三"),
    ("⅛", "math", ["eighth"], ["bafenyi"], 830, "八分之一"),

    # --- Logic, Sets & Number Systems ---
    ("∀", "logic", ["forall"], ["renyi", "*quanliangci"], 975, "全称量词任意"),
    ("∃", "logic", ["exists"], ["cunzai", "*cunzailiangci"], 974, "存在量词"),
    ("∄", "logic", ["nexists"], ["bucunzai"], 905, "不存在"),
    ("¬", "logic", ["neg", "lnot"], ["luojifei"], 925, "逻辑非"),
    ("∧", "logic", ["land", "wedge"], ["luojiyu", "hequ"], 945, "逻辑与 / 合取"),
    ("∨", "logic", ["lor", "vee"], ["luojihuo", "xiqu"], 944, "逻辑或 / 析取"),
    ("⊻", "logic", ["veebar", "xor"], ["yihuo"], 870, "异或"),
    ("⊤", "logic", ["top"], [], 865, "永真"),
    ("⊢", "logic", ["vdash", "proves"], ["tuidao"], 900, "可证明"),
    ("⊨", "logic", ["models", "vDash"], ["yanhan"], 895, "语义蕴含"),
    ("⊬", "logic", ["nvdash"], [], 810, "不可证明"),
    ("∵", "logic", ["because"], ["yinwei"], 978, "因为"),
    ("∴", "logic", ["therefore"], ["suoyi"], 979, "所以"),
    ("∎", "logic", ["qed", "blacksquare"], ["zhengbi"], 935, "证毕 QED"),
    ("∈", "logic", ["in"], ["shuyu"], 982, "属于"),
    ("∉", "logic", ["notin"], ["bushuyu"], 965, "不属于"),
    ("∋", "logic", ["ni", "owns"], ["baohan"], 875, "包含元素"),
    ("⊂", "logic", ["subset"], ["zhenziji"], 950, "真子集"),
    ("⊃", "logic", ["supset"], [], 910, "真超集"),
    ("⊆", "logic", ["subseteq"], ["ziji"], 960, "子集"),
    ("⊇", "logic", ["supseteq"], ["chaoji"], 905, "超集"),
    ("⊊", "logic", ["subsetneq"], [], 840, "真子集"),
    ("⊈", "logic", ["nsubseteq"], ["feiziji"], 855, "非子集"),
    ("∪", "logic", ["cup", "union"], ["bingji"], 972, "并集"),
    ("∩", "logic", ["cap", "intersect"], ["jiaoji"], 971, "交集"),
    ("⊔", "logic", ["sqcup"], [], 830, "不交并"),
    ("⊓", "logic", ["sqcap"], [], 829, "方交"),
    ("∖", "logic", ["setminus"], ["chaji"], 920, "集合差"),
    ("∅", "logic", ["empty", "emptyset", "varnothing"], ["kongji"], 968, "空集"),
    ("ℵ", "logic", ["aleph"], ["alefu"], 890, "阿列夫数"),
    ("ℝ", "logic", ["R", "RR", "real"], ["shishuji"], 980, "实数集"),
    ("ℤ", "logic", ["Z", "ZZ", "intset"], ["zhengshuji"], 975, "整数集"),
    ("ℚ", "logic", ["Q", "QQ", "rational"], ["youlishuji"], 960, "有理数集"),
    ("ℕ", "logic", ["N", "NN", "natural"], ["ziranshuji"], 970, "自然数集"),
    ("ℂ", "logic", ["C", "CC", "complex"], ["fushuji"], 965, "复数集"),
    ("ℍ", "logic", ["H", "HH", "quat"], ["siyuanshu"], 895, "四元数 / Hilbert"),
    ("ℙ", "logic", ["P", "PP", "prob"], ["gailv"], 940, "概率 / 素数集"),
    ("𝔼", "logic", ["E", "EE", "expect"], ["qiwang"], 950, "数学期望"),
    ("𝔽", "logic", ["F", "FF", "field"], ["youxianyu"], 915, "有限域"),
    ("ℓ", "logic", ["ell"], [], 895, "花体 l"),
    ("ℒ", "logic", ["calL", "laplacian"], [], 885, "花体 L / 拉氏变换"),
    ("ℋ", "logic", ["calH", "hamiltonian"], [], 880, "哈密顿量"),
    ("𝒪", "logic", ["calO", "bigo"], [], 890, "大 O 复杂度"),
    ("ℜ", "logic", ["Re"], ["shibu"], 870, "实部"),
    ("ℑ", "logic", ["Im"], ["xubu"], 869, "虚部"),
    ("℘", "logic", ["wp"], ["miji"], 850, "幂集 / Weierstrass p"),

    # --- Arrows & Chemistry ---
    ("→", "arrow", ["to", "rightarrow", "rarr"], ["youjiantou"], 985, "右箭头 / 映射"),
    ("←", "arrow", ["gets", "leftarrow", "larr"], ["zuojiantou"], 965, "左箭头"),
    ("↑", "arrow", ["uparrow", "up"], ["shangjiantou"], 955, "上箭头"),
    ("↓", "arrow", ["downarrow", "down"], ["xiajiantou"], 954, "下箭头"),
    ("↔", "arrow", ["leftrightarrow", "lrarr"], ["shuangxiangjiantou"], 950, "双向箭头"),
    ("↕", "arrow", ["updownarrow", "udarr"], [], 880, "上下箭头"),
    ("↦", "arrow", ["mapsto"], ["yingshedao"], 935, "元素映射"),
    ("⟶", "arrow", ["longrightarrow"], [], 890, "长右箭头"),
    ("⟵", "arrow", ["longleftarrow"], [], 870, "长左箭头"),
    ("⇒", "arrow", ["implies", "Rightarrow", "Rarr"], ["tuichu", "yunhan"], 980, "推出 / 蕴含"),
    ("⇐", "arrow", ["impliedby", "Leftarrow", "Larr"], [], 915, "逆推出"),
    ("⇔", "arrow", ["iff", "Leftrightarrow", "LRarr"], ["dengjiayu", "chongyao"], 975, "当且仅当 / 充要"),
    ("⇑", "arrow", ["Uparrow"], [], 845, "双上箭头"),
    ("⇓", "arrow", ["Downarrow"], [], 844, "双下箭头"),
    ("↗", "arrow", ["nearrow"], ["youshangjiantou"], 910, "右上箭头"),
    ("↘", "arrow", ["searrow"], ["youxiajiantou"], 909, "右下箭头"),
    ("↙", "arrow", ["swarrow"], ["zuoxiajiantou"], 895, "左下箭头"),
    ("↖", "arrow", ["nwarrow"], ["zuoshangjiantou"], 894, "左上箭头"),
    ("↪", "arrow", ["hookrightarrow", "embed"], ["qianru"], 885, "单射嵌入"),
    ("↠", "arrow", ["twoheadrightarrow", "surj"], ["manshe"], 865, "满射"),
    ("⇌", "arrow", ["eq", "harpoons", "leftrightharpoons", "rev"], ["kenifanying"], 940, "化学可逆反应"),
    ("⇄", "arrow", ["rightleftharpoons"], [], 850, "双向平衡"),
    ("↺", "arrow", ["circlearrowleft", "ccw"], [], 860, "逆时针"),
    ("↻", "arrow", ["circlearrowright", "cw"], [], 861, "顺时针"),

    # --- Physics, Chemistry & Engineering Units ---
    ("°", "unit", ["deg", "degree"], ["dushu"], 980, "角度 / 度"),
    ("℃", "unit", ["celsius", "degC"], ["sheshidu"], 985, "摄氏度"),
    ("℉", "unit", ["fahrenheit", "degF"], ["huashidu"], 920, "华氏度"),
    ("Ω", "unit", ["ohm"], ["oumu"], 935, "电阻欧姆"),
    ("ℏ", "unit", ["hbar"], ["yuehuapulangke"], 945, "约化普朗克常数"),
    ("Å", "unit", ["angstrom", "AA"], ["aishi", "aichang"], 930, "埃（长度单位）"),
    ("μ", "unit", ["micro"], ["weimi"], 900, "微（10^-6）"),
    ("‰", "unit", ["permille", "pmil"], ["qianfenhao"], 960, "千分号"),
    ("‱", "unit", ["permyriad", "bp"], ["wanfenhao"], 925, "万分号 / 基点"),
    ("′", "unit", ["arcmin"], ["jiaofen"], 840, "角分"),
    ("″", "unit", ["arcsec"], ["jiaomiao"], 839, "角秒"),
    ("№", "unit", ["numero"], ["bianhao"], 820, "编号"),
    ("℮", "unit", ["estimated"], [], 780, "估计符号"),
    ("µm", "unit", ["um", "micrometer"], ["weimi"], 895, "微米"),
    ("nm", "unit", ["nm_unit", "nanometer"], ["nami"], 890, "纳米"),
    ("kΩ", "unit", ["kohm"], ["qianou"], 875, "千欧"),
    ("MΩ", "unit", ["mohm"], ["zhaoou"], 874, "兆欧"),
    ("μA", "unit", ["ua", "microamp"], ["weian"], 870, "微安"),
    ("mA", "unit", ["ma", "milliamp"], ["haoan"], 871, "毫安"),
    ("eV", "unit", ["ev", "electronvolt"], ["dianzifu"], 885, "电子伏特"),
    ("kHz", "unit", ["khz"], ["qianhezi"], 865, "千赫兹"),
    ("MHz", "unit", ["mhz"], ["zhaohezi"], 866, "兆赫兹"),
    ("GHz", "unit", ["ghz"], ["jihezi"], 867, "吉赫兹"),
    ("dB", "unit", ["db", "decibel"], ["fenbei"], 880, "分贝"),
    ("mol", "unit", ["mol_unit"], ["moer"], 875, "摩尔"),

    # --- Superscripts & Subscripts (Primary codes start with x/sup or n/sub) ---
    ("⁰", "sup_sub", ["x0", "sup0"], [], 920, "上标 0"),
    ("¹", "sup_sub", ["x1", "sup1"], [], 925, "上标 1"),
    ("²", "sup_sub", ["x2", "sup2", "sq"], ["pingfang"], 985, "上标 2 / 平方"),
    ("³", "sup_sub", ["x3", "sup3", "cb"], ["lifang"], 980, "上标 3 / 立方"),
    ("⁴", "sup_sub", ["x4", "sup4"], [], 918, "上标 4"),
    ("⁵", "sup_sub", ["x5", "sup5"], [], 916, "上标 5"),
    ("⁶", "sup_sub", ["x6", "sup6"], [], 914, "上标 6"),
    ("⁷", "sup_sub", ["x7", "sup7"], [], 912, "上标 7"),
    ("⁸", "sup_sub", ["x8", "sup8"], [], 910, "上标 8"),
    ("⁹", "sup_sub", ["x9", "sup9"], [], 908, "上标 9"),
    ("⁺", "sup_sub", ["supp", "supplus"], [], 930, "上标正号"),
    ("⁻", "sup_sub", ["supm", "supminus"], [], 935, "上标负号"),
    ("⁼", "sup_sub", ["supeq"], [], 850, "上标等号"),
    ("⁽", "sup_sub", ["suplp"], [], 845, "上标左括号"),
    ("⁾", "sup_sub", ["suprp"], [], 844, "上标右括号"),
    ("ⁿ", "sup_sub", ["supn", "xn"], [], 940, "上标 n"),
    ("ⁱ", "sup_sub", ["supi", "xi_sup"], [], 915, "上标 i"),
    ("ᵀ", "sup_sub", ["supT", "transpose"], ["zhuanzhi"], 945, "矩阵转置 T"),

    ("₀", "sup_sub", ["n0", "sub0"], [], 930, "下标 0"),
    ("₁", "sup_sub", ["n1", "sub1"], [], 935, "下标 1"),
    ("₂", "sup_sub", ["n2", "sub2"], [], 960, "下标 2（如 H₂O / CO₂）"),
    ("₃", "sup_sub", ["n3", "sub3"], [], 940, "下标 3"),
    ("₄", "sup_sub", ["n4", "sub4"], [], 932, "下标 4"),
    ("₅", "sup_sub", ["n5", "sub5"], [], 920, "下标 5"),
    ("₆", "sup_sub", ["n6", "sub6"], [], 918, "下标 6"),
    ("₇", "sup_sub", ["n7", "sub7"], [], 916, "下标 7"),
    ("₈", "sup_sub", ["n8", "sub8"], [], 914, "下标 8"),
    ("₉", "sup_sub", ["n9", "sub9"], [], 912, "下标 9"),
    ("₊", "sup_sub", ["subp", "subplus"], [], 895, "下标加号"),
    ("₋", "sup_sub", ["subm", "subminus"], [], 896, "下标减号"),
    ("₌", "sup_sub", ["subeq"], [], 840, "下标等号"),
    ("₍", "sup_sub", ["sublp"], [], 835, "下标左括号"),
    ("₎", "sup_sub", ["subrp"], [], 834, "下标右括号"),
    ("ᵢ", "sup_sub", ["subi", "ni"], [], 928, "下标 i"),
    ("ⱼ", "sup_sub", ["subj", "nj"], [], 924, "下标 j"),
    ("ₖ", "sup_sub", ["subk", "nk"], [], 922, "下标 k"),
    ("ₙ", "sup_sub", ["subn", "nn"], [], 926, "下标 n"),
    ("ₘ", "sup_sub", ["subm_ch", "nm_sub"], [], 905, "下标 m"),
    ("ₓ", "sup_sub", ["subx", "nx"], [], 920, "下标 x"),

    # --- Circled & Roman Numerals ---
    ("①", "number", ["xh1"], [], 950, "序号 1"),
    ("②", "number", ["xh2"], [], 949, "序号 2"),
    ("③", "number", ["xh3"], [], 948, "序号 3"),
    ("④", "number", ["xh4"], [], 947, "序号 4"),
    ("⑤", "number", ["xh5"], [], 946, "序号 5"),
    ("⑥", "number", ["xh6"], [], 945, "序号 6"),
    ("⑦", "number", ["xh7"], [], 944, "序号 7"),
    ("⑧", "number", ["xh8"], [], 943, "序号 8"),
    ("⑨", "number", ["xh9"], [], 942, "序号 9"),
    ("⑩", "number", ["xh10"], [], 941, "序号 10"),
    ("⑪", "number", ["xh11"], [], 910, "序号 11"),
    ("⑫", "number", ["xh12"], [], 909, "序号 12"),
    ("⑬", "number", ["xh13"], [], 908, "序号 13"),
    ("⑭", "number", ["xh14"], [], 907, "序号 14"),
    ("⑮", "number", ["xh15"], [], 906, "序号 15"),
    ("⑯", "number", ["xh16"], [], 905, "序号 16"),
    ("⑰", "number", ["xh17"], [], 904, "序号 17"),
    ("⑱", "number", ["xh18"], [], 903, "序号 18"),
    ("⑲", "number", ["xh19"], [], 902, "序号 19"),
    ("⑳", "number", ["xh20"], [], 901, "序号 20"),
    ("Ⅰ", "number", ["rn1"], [], 920, "罗马数字 I"),
    ("Ⅱ", "number", ["rn2"], [], 919, "罗马数字 II"),
    ("Ⅲ", "number", ["rn3"], [], 918, "罗马数字 III"),
    ("Ⅳ", "number", ["rn4"], [], 917, "罗马数字 IV"),
    ("Ⅴ", "number", ["rn5"], [], 916, "罗马数字 V"),
    ("Ⅵ", "number", ["rn6"], [], 915, "罗马数字 VI"),
    ("Ⅶ", "number", ["rn7"], [], 914, "罗马数字 VII"),
    ("Ⅷ", "number", ["rn8"], [], 913, "罗马数字 VIII"),
    ("Ⅸ", "number", ["rn9"], [], 912, "罗马数字 IX"),
    ("Ⅹ", "number", ["rn10"], [], 911, "罗马数字 X"),
    ("Ⅺ", "number", ["rn11"], [], 890, "罗马数字 XI"),
    ("Ⅻ", "number", ["rn12"], [], 889, "罗马数字 XII"),
    ("ⅰ", "number", ["rns1"], [], 880, "小写罗马 i"),
    ("ⅱ", "number", ["rns2"], [], 879, "小写罗马 ii"),
    ("ⅲ", "number", ["rns3"], [], 878, "小写罗马 iii"),
    ("ⅳ", "number", ["rns4"], [], 877, "小写罗马 iv"),
    ("ⅴ", "number", ["rns5"], [], 876, "小写罗马 v"),
    ("ⅵ", "number", ["rns6"], [], 875, "小写罗马 vi"),
    ("ⅶ", "number", ["rns7"], [], 874, "小写罗马 vii"),
    ("ⅷ", "number", ["rns8"], [], 873, "小写罗马 viii"),
    ("ⅸ", "number", ["rns9"], [], 872, "小写罗马 ix"),
    ("ⅹ", "number", ["rns10"], [], 871, "小写罗马 x"),

    # --- High-frequency Curated Emoji (Shortcodes + Spoken Chinese Pinyin) ---
    ("😂", "emoji", ["joy", "lol", "xiaoku"], ["*xiaoku"], 995, "笑哭"),
    ("🤣", "emoji", ["rofl", "xiaofeng"], ["*xiaoku", "*xiaofeng", "*manlindi"], 990, "笑翻"),
    ("😭", "emoji", ["sob", "cry", "daku"], ["*daku", "*wuwu"], 986, "大哭"),
    ("🥹", "emoji", ["pleading_tears", "gandong"], ["*gandong", "*leimu"], 980, "含泪感动"),
    ("😊", "emoji", ["blush", "smile"], ["*weixiao", "*hanxiao"], 975, "微笑"),
    ("😄", "emoji", ["grin", "happy"], ["*haha", "*kaixin"], 972, "大笑"),
    ("😅", "emoji", ["sweat_smile", "ganga"], ["*ganga", "*hanxiao", "*liuhan"], 985, "汗颜尴尬"),
    ("🙃", "emoji", ["upside_down", "hehe"], ["*hehe", "*daolian"], 968, "呵呵倒脸"),
    ("🫠", "emoji", ["melting", "ronghua"], ["*ronghua", "*maozha"], 965, "融化了"),
    ("😉", "emoji", ["wink", "zhayan"], ["*zhayan"], 960, "眨眼"),
    ("😍", "emoji", ["heart_eyes", "huachi"], ["*huachi"], 958, "花痴"),
    ("🥰", "emoji", ["smiling_hearts", "bixin"], ["*aixin", "*bixin"], 956, "充满爱心"),
    ("😎", "emoji", ["sunglasses", "cool", "mojing"], ["*mojing", "*shuaiku"], 955, "墨镜酷"),
    ("🤔", "emoji", ["thinking", "hmm"], ["sikao", "*tuosai"], 988, "思考"),
    ("🫡", "emoji", ["salute", "jingli"], ["*jingli"], 976, "敬礼"),
    ("🤫", "emoji", ["shush", "xu"], ["*jinsheng", "*bishi"], 940, "嘘"),
    ("🤭", "emoji", ["hand_over_mouth", "touxiao"], ["*touxiao", "*wuzui"], 950, "偷笑"),
    ("🫣", "emoji", ["peeking", "toukan"], ["*toukan"], 938, "偷看"),
    ("🙄", "emoji", ["eyeroll", "baiyan"], ["*baiyan", "*fanbaiyan"], 978, "翻白眼"),
    ("😬", "emoji", ["grimace", "ziya"], ["*ziya"], 942, "龇牙"),
    ("😮‍💨", "emoji", ["exhale", "tanqi"], ["*tanqi"], 936, "叹气"),
    ("😴", "emoji", ["sleeping", "zzz"], ["*shuijiao", "*kunsile"], 935, "睡着了"),
    ("🤯", "emoji", ["exploding_head", "mindblown", "zhalie"], ["*zhalie", "*naodong"], 970, "头脑风暴 / 炸裂"),
    ("🥳", "emoji", ["partying", "paidui"], ["*paidui"], 952, "派对庆祝"),
    ("😵‍💫", "emoji", ["dizzy_face", "yun"], ["*touyun", "*yunle"], 932, "头晕眼花"),
    ("🥺", "emoji", ["pleading", "kelian"], ["*kelian", "*weiqu"], 966, "可怜巴巴"),
    ("😱", "emoji", ["scream", "jingkong"], ["*jingkong", "*xiadao"], 934, "尖叫"),
    ("😤", "emoji", ["triumph", "heng"], ["*shengqi", "*hengheng"], 930, "傲娇吐气"),
    ("😡", "emoji", ["rage", "angry"], ["*fennu", "*huoda"], 928, "愤怒"),
    ("🤬", "emoji", ["cursing", "zanghua"], ["*mairen"], 922, "暴躁"),
    ("🤡", "emoji", ["clown", "xiaochou"], ["*xiaochou"], 964, "小丑"),
    ("💀", "emoji", ["skull", "kulou"], ["*kulou", "*xiaosi"], 962, "骷髅 / 笑死"),
    ("👻", "emoji", ["ghost", "youling"], ["*youling"], 920, "幽灵"),
    ("👽", "emoji", ["alien", "waixingren"], ["*waixingren"], 918, "外星人"),
    ("🤖", "emoji", ["robot", "jiqiren"], ["*jiqiren"], 950, "机器人"),
    ("💩", "emoji", ["poop", "shi"], ["*dabian"], 925, "便便"),
    ("🤦", "emoji", ["facepalm", "wulian"], ["*wulian"], 974, "捂脸"),
    ("🤷", "emoji", ["shrug", "tanshou"], ["*tanshou"], 973, "摊手"),
    ("👍", "emoji", ["lgtm", "thumbsup", "plus1", "zan"], ["*dianzan", "*niubi"], 996, "点赞 LGTM"),
    ("👎", "emoji", ["thumbsdown", "minus1", "cai"], ["*diancai"], 940, "点踩"),
    ("👏", "emoji", ["clap", "guzhang"], ["*guzhang"], 968, "鼓掌"),
    ("🙏", "emoji", ["pray", "thanks", "baituo"], ["*baituo", "*baoquan", "*xiexie"], 982, "拜托 / 感谢"),
    ("🤝", "emoji", ["handshake", "woshou"], ["*woshou"], 954, "握手"),
    ("💪", "emoji", ["muscle", "jiayou"], ["*jiayou", "*jirou"], 960, "加油"),
    ("🫶", "emoji", ["heart_hands", "bixin"], ["*bixin"], 958, "双手比心"),
    ("👌", "emoji", ["ok_hand", "ok"], ["*ok"], 966, "OK 手势"),
    ("✌️", "emoji", ["victory", "ye"], ["*jiandao", "*yes"], 952, "胜利耶"),
    ("👀", "emoji", ["eyes", "weiguan"], ["*weiguan", "*dingzhu"], 984, "围观 / 盯着"),
    ("🧠", "emoji", ["brain", "danao"], ["*danao"], 935, "大脑"),
    ("❤️", "emoji", ["heart", "love"], ["*aixin", "*bixin"], 992, "红心"),
    ("💔", "emoji", ["broken_heart", "xinsui"], ["*xinsui"], 948, "心碎"),
    ("✨", "emoji", ["sparkles", "shan"], ["*shanshan", "*liangjingjing"], 987, "闪亮"),
    ("🔥", "emoji", ["fire", "hot"], ["*huobao", "*huole"], 991, "火 / 热门"),
    ("💥", "emoji", ["boom", "baozha"], ["*baozha"], 945, "爆炸"),
    ("⚡", "emoji", ["zap", "shandian"], ["*shandian"], 950, "闪电"),
    ("⭐", "emoji", ["star", "xingxing"], ["*xingxing"], 946, "星星"),
    ("🌟", "emoji", ["star2", "glow"], ["*shanyao"], 938, "闪耀星星"),
    ("🎉", "emoji", ["tada", "party", "sahua"], ["*sahua", "*qingzhu"], 994, "撒花庆祝"),
    ("🎊", "emoji", ["confetti_ball"], ["*caidai"], 930, "礼花"),
    ("🏆", "emoji", ["trophy", "jiangbei"], ["*jiangbei"], 944, "奖杯"),
    ("🚀", "emoji", ["rocket", "shipit"], ["huojian", "*fashe"], 993, "火箭 / 发布"),
    ("🛸", "emoji", ["ufo", "feidie"], ["*feidie"], 926, "飞碟"),
    ("💡", "emoji", ["bulb", "idea", "linggan"], ["*linggan", "*dengpao"], 976, "灵感"),
    ("🐛", "emoji", ["bug", "chongzi"], ["*bug"], 981, "Bug"),
    ("🔧", "emoji", ["wrench", "fix"], ["*banshou"], 962, "扳手 / 修复"),
    ("🔨", "emoji", ["hammer", "chuizi"], ["*chuizi"], 940, "锤子"),
    ("⚙️", "emoji", ["gear", "settings"], ["*chilun"], 956, "齿轮设置"),
    ("🧪", "emoji", ["test_tube", "shiyan"], ["*shiyan", "*shiguan"], 958, "实验试管"),
    ("🔬", "emoji", ["microscope", "xianweijing"], ["*xianweijing"], 942, "显微镜"),
    ("🔭", "emoji", ["telescope", "wangyuanjing"], ["*wangyuanjing"], 924, "望远镜"),
    ("🧬", "emoji", ["dna", "jiyin"], ["*dna", "*jiyin"], 945, "DNA"),
    ("💻", "emoji", ["laptop", "pc"], ["*diannao", "*bijiben"], 964, "笔记本电脑"),
    ("🖥️", "emoji", ["desktop"], ["*taishiji"], 928, "台式电脑"),
    ("⌨️", "emoji", ["keyboard", "jianpan"], ["*jianpan"], 948, "键盘"),
    ("📱", "emoji", ["iphone", "mobile"], ["*shouji"], 952, "手机"),
    ("📦", "emoji", ["package", "box"], ["*baoguo", "*dabao"], 965, "包裹 / 打包"),
    ("📝", "emoji", ["memo", "note"], ["*beiwang", "*biji"], 968, "备忘录"),
    ("📌", "emoji", ["pushpin", "pin"], ["*zhiding", "*tuding"], 960, "图钉置顶"),
    ("🔒", "emoji", ["lock", "suoding"], ["*jiami", "*suoding"], 962, "锁定"),
    ("🔑", "emoji", ["key", "miyao"], ["*yaoshi", "*miyao"], 958, "钥匙 / 密钥"),
    ("🔍", "emoji", ["mag", "search"], ["*fangdajing"], 954, "放大镜搜索"),
    ("🔗", "emoji", ["link", "lianjie"], ["*lianjie"], 950, "链接"),
    ("📊", "emoji", ["bar_chart", "chart"], ["*tubiao"], 946, "柱状图"),
    ("📈", "emoji", ["chart_up", "stonks"], ["*shangzhang"], 956, "上涨趋势"),
    ("📉", "emoji", ["chart_down"], ["*xiadie"], 944, "下跌趋势"),
    ("📅", "emoji", ["calendar", "date"], ["*rili"], 938, "日历"),
    ("⏱️", "emoji", ["stopwatch", "timer"], ["*miaobiao"], 934, "秒表"),
    ("⏳", "emoji", ["hourglass", "loading"], ["*shalou"], 936, "沙漏"),
    ("✅", "emoji", ["check", "white_check_mark", "done"], ["*duigou", "*yigou"], 997, "已完成对勾"),
    ("❌", "emoji", ["cross", "crossmark", "chahao"], ["*chahao", "*dacha"], 989, "叉号"),
    ("⚠️", "emoji", ["warning", "warn"], ["*jinggao"], 986, "警告"),
    ("🚫", "emoji", ["no_entry", "ban"], ["*jinzhi"], 945, "禁止"),
    ("❓", "emoji", ["question", "wenhao"], ["*wenhao"], 938, "问号"),
    ("❗", "emoji", ["exclamation", "gantanhao"], ["*gantanhao"], 936, "感叹号"),
    ("💯", "emoji", ["100", "manfen"], ["*manfen", "*baifenbai"], 974, "一百分"),
    ("☕", "emoji", ["coffee", "kafei"], ["*kafei"], 970, "咖啡"),
    ("🧋", "emoji", ["boba", "naicha"], ["*naicha"], 968, "奶茶"),
    ("🍺", "emoji", ["beer", "pijiu"], ["*pijiu"], 950, "啤酒"),
    ("🍉", "emoji", ["watermelon", "chigua"], ["*chigua", "*xigua"], 972, "吃瓜"),
    ("🐟", "emoji", ["fish", "moyu"], ["*moyu"], 976, "摸鱼"),
    ("🐶", "emoji", ["dog", "goutou"], ["*goutou", "*wangwang"], 982, "狗头"),
    ("🐱", "emoji", ["cat", "maomi"], ["*maomi", "*miaowu"], 966, "猫咪"),
    ("🦀", "emoji", ["crab", "rustacean"], ["*pangxie"], 964, "螃蟹"),
    ("🐉", "emoji", ["dragon", "long"], ["*jielong"], 932, "龙"),
    ("🐸", "emoji", ["frog", "qingwa"], ["*qingwa"], 928, "青蛙"),
    ("🐧", "emoji", ["penguin", "qie"], ["*qie"], 926, "企鹅"),
    ("🌈", "emoji", ["rainbow", "caihong"], ["*caihong"], 954, "彩虹"),
    ("☀️", "emoji", ["sunny", "sun"], ["*qingtian"], 944, "晴天太阳"),
    ("🌙", "emoji", ["moon", "yueliang"], ["*yueliang"], 940, "月亮"),
    ("❄️", "emoji", ["snowflake", "snow"], ["*xuehua"], 936, "雪花"),
    ("🍀", "emoji", ["four_leaf_clover", "lucky"], ["*siyecao", "*xingyun"], 946, "四叶草"),
    ("🌹", "emoji", ["rose", "meigui"], ["*meigui"], 948, "玫瑰"),
    ("💤", "emoji", ["zzz", "kunjuan"], ["*dakun"], 930, "ZZZ 犯困"),
    ("💢", "emoji", ["anger", "qingjin"], ["*qingjin"], 924, "怒气"),
    ("💬", "emoji", ["speech_balloon", "comment"], ["*qipao"], 934, "对话气泡"),
    ("🎵", "emoji", ["musical_note", "yinfu"], ["*yinfu"], 936, "音符"),
    ("🎯", "emoji", ["dart", "target"], ["*baxin", "*mubiao"], 962, "靶心目标"),
    ("🚩", "emoji", ["triangular_flag", "flag"], ["*liqi", "*hongqi"], 958, "立 Flag"),
    ("🛡️", "emoji", ["shield", "dunpai"], ["*dunpai"], 942, "盾牌"),
    ("⚔️", "emoji", ["crossed_swords"], ["*shuangjian"], 920, "双剑"),
    ("⚡", "emoji", ["lightning"], [], 950, "闪电"),
    ("🔴", "emoji", ["red_circle"], ["*hongdian"], 922, "红圆点"),
    ("🟢", "emoji", ["green_circle"], ["*lvdian"], 924, "绿圆点"),
    ("🟡", "emoji", ["yellow_circle"], ["*huangdian"], 921, "黄圆点"),
    ("🔵", "emoji", ["blue_circle"], ["*landian"], 920, "蓝圆点"),

    # --- Kaomoji (All single-line, <= 32 chars, OpenCC S2t invariant) ---
    (r"¯\_(ツ)_/¯", "kaomoji", ["shrug_kaomoji", "tanshou_k"], ["*tanshou", "*wunai"], 995, "摊手"),
    ("(╯°□°)╯︵ ┻━┻", "kaomoji", ["tableflip", "fanzhuo"], ["*fanzhuo"], 994, "翻桌"),
    ("┬─┬ノ( º _ ºノ)", "kaomoji", ["unflip", "fangzhuo"], ["*fangzhuo"], 980, "扶起桌子"),
    ("(≧∇≦)ﾉ", "kaomoji", ["happy_wave", "kaixin_k"], ["*kaixin", "*haha"], 988, "开心挥手"),
    ("ヾ(✿ﾟ▽ﾟ)ノ", "kaomoji", ["cheer", "sahua_k"], ["*sahua", "*gaoxing"], 986, "撒花欢呼"),
    ("(๑•̀ㅂ•́)و✧", "kaomoji", ["fighting", "jiayou_k"], ["*jiayou", "*chongya"], 990, "握拳加油"),
    ("(*^▽^*)", "kaomoji", ["smile_k"], ["*weixiao"], 984, "笑眯眯"),
    ("(｡♥‿♥｡)", "kaomoji", ["heart_k"], ["*huachi", "*aixin"], 970, "冒心心"),
    ("(づ｡◕‿‿◕｡)づ", "kaomoji", ["hug_k", "baobao_k"], ["*baobao", "*tietie"], 978, "张手抱抱"),
    ("(´;ω;｀)", "kaomoji", ["cry_k", "weiqu_k"], ["*weiqu"], 976, "委屈落泪"),
    ("(ಥ_ಥ)", "kaomoji", ["tears_k", "leimu_k"], ["*leimu", "*gandong"], 982, "泪目"),
    ("(つд⊂)", "kaomoji", ["cover_eyes"], ["*wuyan", "*haixiu"], 962, "捂眼"),
    ("(╥﹏╥)", "kaomoji", ["sob_k", "daku_k"], ["*daku"], 974, "大哭"),
    ("(´・ω・｀)", "kaomoji", ["shobon", "shiluo"], ["*shiluo", "*wugu"], 972, "无辜失落"),
    ("Σ(っ °Д °;)っ", "kaomoji", ["shock_k", "zhenjing_k"], ["*zhenjing", "*xiadao"], 975, "震惊"),
    ("(⊙_⊙)", "kaomoji", ["stare_k", "dengyan"], ["*dengyan"], 968, "瞪眼呆住"),
    ("(¬_¬)", "kaomoji", ["sideeye", "bishi_k"], ["*bishi", "*hehe"], 970, "斜眼鄙视"),
    ("(・_・;)", "kaomoji", ["sweat_k", "ganga_k"], ["*ganga", "*liuhan"], 966, "流汗"),
    ("╮(╯▽╰)╭", "kaomoji", ["shrug2"], ["*tanshou", "*meibanfa"], 964, "无奈耸肩"),
    ("m(_ _)m", "kaomoji", ["bow", "baituo_k"], ["*baituo", "*jugong"], 969, "鞠躬拜托"),
    ("_(:з」∠)_", "kaomoji", ["lying", "tangping"], ["*tangping", "*xianzhe"], 989, "躺平咸鱼"),
    ("(・ω・)", "kaomoji", ["catface_k"], ["*maomao", "*maimeng"], 965, "猫嘴卖萌"),
    ("(=^･ω･^=)", "kaomoji", ["neko"], ["*maomi"], 971, "小猫"),
    ("(￣▽￣)／", "kaomoji", ["cheers_k"], ["*ganbei"], 960, "举手致意"),
    ("(￣^￣)ゞ", "kaomoji", ["salute_k"], ["*jingli"], 967, "敬礼"),
    ("(*ﾟ∀ﾟ*)", "kaomoji", ["excited_k"], ["*qidai"], 958, "期待兴奋"),
    ("(｡ì _ í｡)", "kaomoji", ["serious_k"], ["*yansu"], 954, "认真脸"),
    ("(ง •̀_•́)ง", "kaomoji", ["fight_k"], ["*jiayou"], 979, "斗志满满"),
    ("(っ´ω`c)", "kaomoji", ["snuggle"], ["*cengceng"], 952, "蹭蹭"),
    ("ヽ(￣д￣;)ノ", "kaomoji", ["panic_k"], ["*huangzhang"], 950, "慌张"),
    ("(o_O)", "kaomoji", ["wat_k"], ["*yiwen"], 948, "疑惑"),
    ("(=_=)", "kaomoji", ["sleepy_k"], ["*kunle"], 946, "困倦"),
    ("(*/ω＼*)", "kaomoji", ["shy_k"], ["*haixiu", "*lianhong"], 973, "害羞捂脸"),
    ("(◍•ᴗ•◍)", "kaomoji", ["cute_k"], ["*keai"], 963, "乖巧微笑"),
    ("(๑´ڡ`๑)", "kaomoji", ["yum_k"], ["*haochi", "*zuichan"], 959, "嘴馋"),
    ("ヽ(○´∀`)ﾉ♪", "kaomoji", ["sing_k"], ["*kaixin"], 955, "哼歌开心"),
    ("(；´д｀)", "kaomoji", ["sigh_k"], ["*tanqi"], 951, "叹气累了"),
    ("((유∀유|||))", "kaomoji", ["awkward_k"], ["*heixian"], 942, "黑线"),
    ("(￣ー￣)", "kaomoji", ["smirk_k"], ["*huaixiao"], 949, "神秘微笑"),
    ("(*˘︶˘*).｡.:*♡", "kaomoji", ["love_k"], ["*bixin"], 956, "甜蜜比心"),
    ("(つ✧ω✧)つ", "kaomoji", ["hug2_k"], ["*baobao"], 953, "飞扑"),
    ("┐(￣ヘ￣)┌", "kaomoji", ["meh_k"], ["*suibian"], 947, "随便"),
    ("(｀・ω・´)", "kaomoji", ["determined_k"], ["*tingxiong"], 961, "神气"),
    ("o(*￣▽￣*)ブ", "kaomoji", ["cheer2_k"], ["*dianzan"], 957, "赞叹"),
    ("(￣o￣) . z Z", "kaomoji", ["nap_k"], ["*shuijiao"], 944, "打盹"),
    ("٩(ˊᗜˋ*)و", "kaomoji", ["yay_k"], ["*taibangle"], 960, "太棒了"),
    ("(●'◡'●)", "kaomoji", ["happy_blob"], ["*weixiao"], 962, "软萌微笑"),
    ("(^_−)☆", "kaomoji", ["wink_star"], ["*zhayan"], 958, "眨眼比耶"),
    ("( ´ ▽ ` )ﾉ", "kaomoji", ["hi_k"], ["*zaoan", "*nihao"], 955, "打招呼"),
    ("(๑˃̵ᴗ˂̵)و", "kaomoji", ["yes_k"], ["*chenggong"], 952, "成功欢呼"),
]


def strip_tones(pinyin_syllable: str) -> str:
    nfkd = unicodedata.normalize("NFKD", pinyin_syllable.lower())
    out = []
    for ch in nfkd:
        if unicodedata.combining(ch):
            continue
        if ch == "ü" or ch == "v":
            out.append("v")
        elif "a" <= ch <= "z":
            out.append(ch)
    return "".join(out)


def load_char_pinyin() -> dict[str, str]:
    mapping: dict[str, str] = {}
    with PINYIN_PATH.open("r", encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if not line or "\t" not in line:
                continue
            ch, readings = line.split("\t", 1)
            first = readings.split(",", 1)[0].strip()
            clean = strip_tones(first)
            if clean and ch not in mapping:
                mapping[ch] = clean
    return mapping


def load_cldr_names() -> dict[str, str]:
    names: dict[str, str] = {}
    with (EMOJI_DIR / "names.txt").open("r", encoding="utf-8") as f:
        for line in f:
            line = line.rstrip("\n")
            if not line or "\t" not in line:
                continue
            sym, name = line.split("\t", 1)
            if sym not in names:
                names[sym] = name.strip()
    return names


POLYPHONIC_WORD_OVERRIDES: dict[str, str] = {
    "银行": "yinhang",
    "咖喱饭": "galifan",
    "音乐": "yinyue",
    "快乐": "kuaile",
    "可乐": "kele",
}


def is_cjk_char(ch: str) -> bool:
    cp = ord(ch)
    return (0x4E00 <= cp <= 0x9FFF) or (0x3400 <= cp <= 0x4DBF)


def is_clean_emoji(sym: str, section: str) -> bool:
    if section == "@旗帜":
        return False
    # Skip ASCII, keycaps, skin-tone modifiers, and simple punctuation.
    if sym.isascii() or "\u20e3" in sym:
        return False
    for ch in sym:
        cp = ord(ch)
        if 0x1F3FB <= cp <= 0x1F3FF:
            return False
        if 0x1F1E6 <= cp <= 0x1F1FF:
            return False
    # Must contain at least one emoji-range scalar.
    return any(
        ord(ch) >= 0x2600
        for ch in sym
    )


def main() -> int:
    char_pinyin = load_char_pinyin()
    cldr_names = load_cldr_names()

    merged: dict[str, dict] = {}
    order: list[str] = []

    def add_entry(
        symbol: str,
        category: str,
        slash_codes: list[str],
        pinyin_codes: list[str],
        priority: int,
        label: str,
    ) -> None:
        if not symbol or any(ord(c) < 0x20 for c in symbol) or "\t" in symbol:
            raise ValueError(f"Invalid symbol: {symbol!r}")
        for sc in slash_codes:
            if not SLASH_CODE_RE.match(sc) or (len(sc) == 1 and sc.islower()):
                raise ValueError(f"Invalid slash code {sc!r} for {symbol!r}")
        for pc in pinyin_codes:
            if not PINYIN_CODE_RE.match(pc):
                raise ValueError(f"Invalid pinyin code {pc!r} for {symbol!r}")

        if symbol not in merged:
            merged[symbol] = {
                "symbol": symbol,
                "category": category,
                "slash_codes": [],
                "pinyin_codes": [],
                "priority": priority,
                "label": label.replace("\t", " ").strip(),
            }
            order.append(symbol)
        row = merged[symbol]
        for sc in slash_codes:
            if sc not in row["slash_codes"]:
                row["slash_codes"].append(sc)
        for pc in pinyin_codes:
            if pc not in row["pinyin_codes"]:
                row["pinyin_codes"].append(pc)
        if priority > row["priority"]:
            row["priority"] = priority

    for sym, cat, scs, pcs, prio, lbl in CURATED_ENTRIES:
        add_entry(sym, cat, scs, pcs, prio, lbl)

    # Enrich with CLDR emojis (non-flag, non-skin-tone) up to ~480 total emojis.
    emoji_count = sum(1 for sym in order if merged[sym]["category"] == "emoji")
    seen_slash_py: set[str] = {
        sc.lower()
        for sym in order
        for sc in merged[sym]["slash_codes"]
    }
    section = ""
    with (EMOJI_DIR / "emoji.txt").open("r", encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            if line.startswith("@"):
                section = line
                continue
            if line in merged or not is_clean_emoji(line, section):
                continue
            name = cldr_names.get(line, "")
            if not name:
                continue
            cjk_only = "".join(ch for ch in name if is_cjk_char(ch))
            if not (2 <= len(cjk_only) <= 4):
                continue
            if cjk_only in POLYPHONIC_WORD_OVERRIDES:
                py = POLYPHONIC_WORD_OVERRIDES[cjk_only]
            else:
                syllables = [char_pinyin.get(ch, "") for ch in cjk_only]
                if not all(syllables):
                    continue
                py = "".join(syllables)
            if not (3 <= len(py) <= 24) or py in seen_slash_py or py in PROSE_STOPWORDS:
                continue
            seen_slash_py.add(py)
            # Only expose unambiguously descriptive 3-4 char names as non-dedicated Channel A pinyin.
            pcs = [py] if (len(cjk_only) >= 3 and py not in PROSE_STOPWORDS) else []
            add_entry(line, "emoji", [py], pcs, 700, name)
            emoji_count += 1
            if emoji_count >= 450:
                break

    OUT_PATH.parent.mkdir(parents=True, exist_ok=True)
    lines = [
        "# cnime-symbols-v1",
        "# License: GPL-3.0-only (project-authored STEM/kaomoji) + Unicode License v3 / MIT (CLDR 45 & pinyin-data emoji labels).",
        "# Generated deterministically by scripts/build-symbols-lexicon.py; do not hand-edit.",
        "# symbol<TAB>category<TAB>slash_codes<TAB>pinyin_codes<TAB>priority<TAB>label",
    ]
    for sym in order:
        row = merged[sym]
        lines.append(
            "\t".join(
                [
                    row["symbol"],
                    row["category"],
                    ",".join(row["slash_codes"]),
                    ",".join(row["pinyin_codes"]),
                    str(row["priority"]),
                    row["label"],
                ]
            )
        )
    OUT_PATH.write_text("\n".join(lines) + "\n", encoding="utf-8", newline="\n")
    print(f"Wrote {len(order)} entries to {OUT_PATH}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
