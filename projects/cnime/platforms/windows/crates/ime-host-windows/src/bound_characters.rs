//! Characters that almost never stand alone as a word (docs/143).
//!
//! The lexicon weighs a one-character entry by how often the character occurs at all, inside
//! words included, so a composed path may end with 资 as if it were a word (候选|资, the start of
//! 候选资格). In segmented text 资 is a token of its own in 1.3% of its occurrences, 也 in 96.5%,
//! 叫 in 84%, 没 in 50%. The characters below occur at least 500 times in the segmented
//! chat and formal text of the simulated-commit study (u/pk-20261109 `domain_counts.tsv.xz`,
//! jieba tokens) and stand alone in fewer than 10% of their occurrences: 755 of the
//! 8,839 characters counted, most frequent first. Regenerate with
//! `u/neural-big-20261111/scripts/bound_chars.py table` and `write_bound_characters_rs.py`.

const BOUND: &str = "\
     哈国天子生学发成分家行定们自作现度法方化面电同动机理主合体应部明性经公物间样工实\
     关进什力量然业数种位次民十特结安文重制期系觉知政意通代谢情产直气平海形感员入利果\
     喜乐计场己怎建提程设立常欢接影管教世反门保候品件流身运解些活统质战色口务友几空院\
     试构示级规交目认料记格模界据校研布标导展资准收始油司服节持师术联传具复演温究视题\
     义测府广列备调造技社香士增论效参证确速验权办响显音思注首观议整根存决专容必游眼告\
     置赛素阳续支朋曲积京商湾领材失境命望步采许害息致际限象况降历推纪密言委价例域施育\
     护职精营呵艺划射功终识农击引居客织嘿消析围案优医控移适济吸孩责般粒举附预征创检防\
     争午助协律评简幸括继念衣止承企嘻绝监异录似洲独势婚陆众落述航突稳诉紧印担察毕溶批\
     径皇严遇宣习肯督昨估颗户序典激污险执择慕讨劳审坚销沉警财扩损浓筑束舍策免央频革探\
     遗努闻释予尺厉裂逐羡临益训概弃符申购渐竟虑误阻刻旋否络辑盟股暴拥售植漂乎拟餐迎鲜\
     授判顾疗缩答触描阴违亡阵础默献玻呼融恭惜途综摄凝貌庭挥燃婆衡寸漫塑轨址秘操璃危陷\
     汽恐幕娘促迹循享障罚疑避映竞睛妇徒访殖税讯隙螺刑趣侵腐迫蚀涉措伙媒耗励援械梯忆龄\
     递壤毫眠荐稀扰匀趋姨倾绩肚暂夺驱贡怜册偿殊辐辈厦恢爵刊捕繁鉴肤贸垃疫圾俗圳逝愉炼\
     衍详谋忽糕萄纤灾幻纠彼欺暑患颁腊览誉诞诱旦抑疾碍杭奋绪袖宵遵慰烷苹矩浙悔篮妒啡谐\
     疆跃询娱阅宙履乳嫉滋辩擦矿怖畜棉羞筹乏株荧悉纷厘瞬谅疲胁逻舶燥狱悠揭诊尴厨侦叛陕\
     荡隧寂骤胀厕禽涯践踪缴饺拾淀掘歉萃搅郊寞榴媳泄膨悄擅惑勉歧驳账丈侣溃讼姻噪饲恼蜗\
     橡拘乾咨脾漠憾潇巾焚晰粹蔽惧氛愤俯骄掩唤谊矫谣玫凰斥耦瑰擎膀厢慨惩俘辱募讽蔬孢茫\
     愧汰牲鄙缔蹈耻肪唧贷寓汕厥嘲琐纺阐簧倡馈拯稣奠椭奢姥葩酵酬牺菩浏匆匙溯柠祷馏翌谎\
     摧哺骚睫犀锚弛翡蕉猥啮檬腺沦腓伺恍葫缆顷菠衷嗓蝴妨昧馒柬瑚蠕噩烛莞惚僚";

/// Whether `character` almost never stands alone as a word.
pub(crate) fn is_bound(character: char) -> bool {
    BOUND.contains(character)
}

/// Whether a composed text ends with a one-character piece that cannot stand alone:
/// `terms` are the dictionary pieces of the text, in order.
pub(crate) fn ends_stranded(terms: &[String]) -> bool {
    terms.len() >= 2
        && terms.last().is_some_and(|last| {
            let mut characters = last.chars();
            matches!((characters.next(), characters.next()), (Some(only), None) if is_bound(only))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_stranded_when_its_last_piece_is_one_bound_character() {
        let terms = |pieces: &[&str]| pieces.iter().map(|piece| (*piece).to_owned()).collect::<Vec<_>>();
        // 候选资 is the start of 候选资格; 资, 化 and 生 are not words of their own.
        assert!(ends_stranded(&terms(&["候选", "资"])));
        assert!(ends_stranded(&terms(&["缠绕", "化"])));
        assert!(ends_stranded(&terms(&["是", "微", "生"])));
        // Function characters and free verbs end a composed text; so does a word.
        for pieces in [
            &["电影", "也"][..],
            &["检测", "和"],
            &["犀利", "叫"],
            &["在家", "睡"],
            &["催化", "酶"],
            &["没", "生成"],
            &["候选字"],
            &["资"],
        ] {
            assert!(!ends_stranded(&terms(pieces)), "{pieces:?}");
        }
        assert_eq!(BOUND.chars().count(), 755);
    }
}
