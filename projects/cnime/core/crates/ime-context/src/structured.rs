//! Bilateral structured boundary & intra-clause anchor extraction for CNIME ranking (docs/170).
//!
//! Purely in-memory and deterministic: translates the immediate left and right caret context
//! into bounded structural slot keys (with hard anti-trigger exclusions for list markers and
//! dotted/underscored code identifiers) without hardcoding specific target candidate words.

const LEFT_WINDOW_CHARS: usize = 32;
const RIGHT_WINDOW_CHARS: usize = 16;
const CLAUSE_WINDOW_CHARS: usize = 24;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SlotSide {
    Left,
    Right,
    Clause,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AntiTriggerGuard {
    #[default]
    None,
    ListMarker,
    IpOrVersionOrIdent,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StructuredSlot {
    pub key: String,
    pub side: SlotSide,
    pub weight: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StructuredContextSlots {
    pub guard: AntiTriggerGuard,
    pub has_non_han_boundary: bool,
    pub active_slots: Vec<StructuredSlot>,
}

impl StructuredContextSlots {
    pub fn scale_weights(&mut self, factor: f32) {
        let f = factor.clamp(0.0, 2.0);
        for slot in &mut self.active_slots {
            slot.weight *= f;
        }
    }

    fn push(&mut self, key: impl Into<String>, side: SlotSide, weight: f32) {
        let key = key.into();
        if let Some(existing) = self
            .active_slots
            .iter_mut()
            .find(|s| s.key == key && s.side == side)
        {
            if weight > existing.weight {
                existing.weight = weight;
            }
            return;
        }
        self.active_slots.push(StructuredSlot { key, side, weight });
    }
}

pub struct StructuredBoundaryExtractor;

impl StructuredBoundaryExtractor {
    #[must_use]
    pub fn extract(left_context: &str, right_context: &str) -> StructuredContextSlots {
        let left = tail_chars(left_context, LEFT_WINDOW_CHARS);
        let right = head_chars(right_context, RIGHT_WINDOW_CHARS);

        if is_list_marker(&left) {
            return StructuredContextSlots {
                guard: AntiTriggerGuard::ListMarker,
                has_non_han_boundary: false,
                active_slots: Vec::new(),
            };
        }

        if has_dotted_or_underscored_token_tail(&left) {
            return StructuredContextSlots {
                guard: AntiTriggerGuard::IpOrVersionOrIdent,
                has_non_han_boundary: false,
                active_slots: Vec::new(),
            };
        }

        let mut out = StructuredContextSlots::default();
        let left_num_info = extract_left_boundary(&left, &mut out);
        if out.guard != AntiTriggerGuard::None {
            out.active_slots.clear();
            out.has_non_han_boundary = false;
            return out;
        }

        extract_right_boundary(&left, &right, left_num_info, &mut out);
        extract_paired_concepts(&left, &mut out);
        out
    }
}

#[derive(Clone, Copy, Debug)]
struct LeftNumericTail {
    value: Option<u64>,
    has_minus: bool,
    is_decimal: bool,
    has_date_prefix: bool,
}

fn is_list_marker(left: &str) -> bool {
    let line = left.rsplit(['\n', '\r']).next().unwrap_or(left);
    let trimmed_start = line.trim_start_matches([' ', '\t', '\u{3000}']);
    if trimmed_start.is_empty() {
        return false;
    }
    let body = trimmed_start
        .strip_prefix('(')
        .or_else(|| trimmed_start.strip_prefix('（'))
        .or_else(|| trimmed_start.strip_prefix('['))
        .or_else(|| trimmed_start.strip_prefix('【'))
        .unwrap_or(trimmed_start);
    let digit_count = body.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digit_count == 0 || digit_count > 3 {
        return false;
    }
    let rest = &body[digit_count..];
    let Some(first) = rest.chars().next() else {
        return false;
    };
    if !matches!(first, '.' | '、' | ')' | '）' | ']' | '】') {
        return false;
    }
    let after_punct = &rest[first.len_utf8()..];
    after_punct
        .chars()
        .all(|c| c == ' ' || c == '\t' || c == '\u{3000}')
}

fn has_dotted_or_underscored_token_tail(left: &str) -> bool {
    let trimmed = left.trim_end_matches(' ');
    let Some(last) = trimmed.chars().next_back() else {
        return false;
    };
    if !last.is_ascii_alphanumeric() {
        return false;
    }
    let token_start = trimmed
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .last()
        .map(|(idx, _)| idx)
        .unwrap_or(trimmed.len());
    let token = &trimmed[token_start..];
    let dot_count = token.bytes().filter(|&b| b == b'.').count();
    if dot_count >= 2 {
        return true;
    }
    if token.contains('_') && token.bytes().any(|b| b.is_ascii_digit()) {
        return true;
    }
    false
}

fn extract_left_boundary(left: &str, out: &mut StructuredContextSlots) -> Option<LeftNumericTail> {
    if left.ends_with(|c: char| c.is_ascii_digit()) {
        // Parse backward over digits and at most one decimal dot.
        let bytes = left.as_bytes();
        let mut idx = bytes.len();
        let mut dot_pos: Option<usize> = None;
        while idx > 0 {
            let b = bytes[idx - 1];
            if b.is_ascii_digit() {
                idx -= 1;
            } else if b == b'.' && dot_pos.is_none() && idx >= 2 && bytes[idx - 2].is_ascii_digit()
            {
                dot_pos = Some(idx - 1);
                idx -= 1;
            } else {
                break;
            }
        }
        let num_str = &left[idx..];
        let mut prefix = &left[..idx];
        let mut has_minus = false;
        if let Some(before_minus) = prefix.strip_suffix('-') {
            let prev_is_alnum = before_minus
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
            if !prev_is_alnum {
                has_minus = true;
                prefix = before_minus;
            }
        }

        // Check whether preceded immediately by ASCII letters / '_' (e.g. v2, V2.0, P0, Q3, sha256).
        if !has_minus
            && prefix
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        {
            let tok_start = prefix
                .char_indices()
                .rev()
                .take_while(|(_, c)| c.is_ascii_alphanumeric() || *c == '_')
                .last()
                .map(|(i, _)| i)
                .unwrap_or(prefix.len());
            let full_tok = &left[tok_start..];
            let alpha_part = &left[tok_start..idx];
            if !alpha_part.contains('_') && alpha_part.len() == 1 {
                let lead = alpha_part.as_bytes()[0];
                if matches!(lead, b'v' | b'V') && is_simple_version_num(num_str) {
                    out.has_non_han_boundary = true;
                    out.push("alnum:version_tag", SlotSide::Left, 1.0);
                    return None;
                }
                if !num_str.contains('.')
                    && matches!(lead, b'P' | b'p' | b'T' | b't')
                    && matches!(num_str.parse::<u64>(), Ok(0..=4))
                {
                    out.has_non_han_boundary = true;
                    out.push("alnum:tier_code", SlotSide::Left, 1.0);
                    return None;
                }
                if !num_str.contains('.')
                    && matches!(lead, b'Q' | b'q')
                    && matches!(num_str.parse::<u64>(), Ok(1..=4))
                {
                    out.has_non_han_boundary = true;
                    out.push("alnum:quarter_code", SlotSide::Left, 1.0);
                    return None;
                }
            }
            let _ = full_tok;
            out.guard = AntiTriggerGuard::IpOrVersionOrIdent;
            return None;
        }

        out.has_non_han_boundary = true;
        if let Some(dot) = dot_pos {
            out.push("slot:decimal_float", SlotSide::Left, 1.0);
            let int_part = num_str[..dot - idx].parse::<u64>().ok();
            let has_disc_cue =
                prefix.ends_with('打') || prefix.ends_with('享') || prefix.ends_with("全场");
            if !has_minus && (has_disc_cue || int_part.is_some_and(|v| (1..=9).contains(&v))) {
                out.push(
                    "slot:discount_num",
                    SlotSide::Left,
                    if has_disc_cue { 1.0 } else { 0.75 },
                );
            }
            if has_minus
                || prefix.ends_with("体温")
                || prefix.ends_with("气温")
                || prefix.ends_with("零下")
            {
                out.push("slot:fps_angle", SlotSide::Left, 0.7);
            }
            return Some(LeftNumericTail {
                value: None,
                has_minus,
                is_decimal: true,
                has_date_prefix: false,
            });
        }

        let val = num_str.parse::<u64>().ok();
        let has_month_date_prefix = is_month_date_prefix(prefix);
        let has_date_prefix = has_month_date_prefix
            || (prefix.ends_with(['-', '/'])
                && prefix[..prefix.len() - 1]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_ascii_digit()));

        if prefix.ends_with('第') && !has_minus {
            out.push("slot:ordinal_di", SlotSide::Left, 1.0);
            return Some(LeftNumericTail {
                value: val,
                has_minus,
                is_decimal: false,
                has_date_prefix: false,
            });
        }

        if !has_minus
            && val.is_some_and(|v| (1..=31).contains(&v))
            && has_month_date_prefix
        {
            out.push("slot:day_after_month", SlotSide::Left, 1.0);
            out.push("slot:general_int", SlotSide::Left, 0.45);
            return Some(LeftNumericTail {
                value: val,
                has_minus,
                is_decimal: false,
                has_date_prefix: true,
            });
        }

        if !has_minus
            && val.is_some_and(|v| (0..=59).contains(&v))
            && (prefix.ends_with('点') || prefix.ends_with([':', '：']))
        {
            out.push("slot:minute_after_hour", SlotSide::Left, 1.0);
            out.push("slot:general_int", SlotSide::Left, 0.45);
            return Some(LeftNumericTail {
                value: val,
                has_minus,
                is_decimal: false,
                has_date_prefix: false,
            });
        }

        if !has_minus
            && prefix
                .chars()
                .next_back()
                .is_some_and(|c| matches!(c, '¥' | '￥' | '$' | '€' | '£'))
        {
            out.push("slot:currency_num", SlotSide::Left, 1.0);
            out.push("slot:general_int", SlotSide::Left, 0.65);
            return Some(LeftNumericTail {
                value: val,
                has_minus,
                is_decimal: false,
                has_date_prefix: false,
            });
        }

        out.push("slot:general_int", SlotSide::Left, 1.0);
        if let Some(v) = val {
            if !has_minus && (1..=12).contains(&v) {
                out.push("slot:month_1_12", SlotSide::Left, 0.85);
            } else if !has_minus && (13..=31).contains(&v) {
                out.push("slot:day_13_31", SlotSide::Left, 0.9);
            }
            if !has_minus && (1900..=2099).contains(&v) {
                out.push("slot:year_4", SlotSide::Left, 1.0);
            }
            if !has_minus
                && matches!(v, 2 | 4 | 8 | 10 | 16 | 32 | 64 | 128 | 256 | 512 | 1024)
            {
                out.push("slot:radix_bit", SlotSide::Left, 0.95);
            }
            if has_minus
                || matches!(
                    v,
                    24 | 30 | 60 | 90 | 120 | 144 | 165 | 180 | 240 | 360
                )
            {
                out.push("slot:fps_angle", SlotSide::Left, 0.95);
            }
            if !has_minus {
                let has_disc_cue =
                    prefix.ends_with('打') || prefix.ends_with('享') || prefix.ends_with("全场");
                if has_disc_cue
                    || (1..=9).contains(&v)
                    || matches!(v, 55 | 65 | 68 | 70 | 75 | 78 | 80 | 85 | 88 | 90 | 95 | 98 | 99)
                {
                    out.push(
                        "slot:discount_num",
                        SlotSide::Left,
                        if has_disc_cue { 1.0 } else { 0.7 },
                    );
                }
                if prefix.ends_with("成色")
                    && matches!(v, 80 | 85 | 90 | 95 | 98 | 99)
                {
                    out.push("slot:chengse_new", SlotSide::Left, 1.0);
                }
                if !(1900..=2099).contains(&v)
                    && (101..=9939).contains(&v)
                    && (1..=39).contains(&(v % 100))
                {
                    out.push("slot:room_num", SlotSide::Left, 0.95);
                }
            }
        }
        extract_clause_measure_head(prefix, out);
        return Some(LeftNumericTail {
            value: val,
            has_minus,
            is_decimal: false,
            has_date_prefix,
        });
    }

    // Rule B: Alnum unit / Committed ASCII token (up to 1 trailing space).
    let had_space = left.ends_with(' ');
    let trimmed = if had_space {
        &left[..left.len() - 1]
    } else {
        left
    };
    if trimmed
        .chars()
        .next_back()
        .is_some_and(|c| c.is_ascii_alphanumeric())
    {
        let start = trimmed
            .char_indices()
            .rev()
            .take_while(|(_, c)| c.is_ascii_alphanumeric())
            .last()
            .map(|(i, _)| i)
            .unwrap_or(trimmed.len());
        let before = &trimmed[..start];
        if !before
            .chars()
            .next_back()
            .is_some_and(|c| matches!(c, '.' | '_'))
        {
            let tok = &trimmed[start..];
            if tok.len() >= 3
                && tok[tok.len() - 2..].eq_ignore_ascii_case("ms")
                && tok[..tok.len() - 2].bytes().all(|b| b.is_ascii_digit())
            {
                out.has_non_han_boundary = true;
                out.push("alnum:unit_ms", SlotSide::Left, 1.0);
                return None;
            }
            if tok.len() == 2
                && matches!(tok.as_bytes()[0], b'2' | b'4' | b'8')
                && matches!(tok.as_bytes()[1], b'k' | b'K')
            {
                out.has_non_han_boundary = true;
                out.push("alnum:unit_res", SlotSide::Left, 1.0);
                return None;
            }
            if had_space
                && matches!(
                    tok,
                    "400" | "401" | "403" | "404" | "500" | "502" | "503" | "504"
                )
            {
                out.has_non_han_boundary = true;
                out.push("alnum:http_status", SlotSide::Left, 1.0);
                return None;
            }
            if !had_space && tok.len() == 1 && matches!(tok, "A" | "B" | "C" | "G" | "S") {
                out.has_non_han_boundary = true;
                out.push(
                    format!("alnum:upper_{}", tok.to_ascii_lowercase()),
                    SlotSide::Left,
                    1.0,
                );
                return None;
            }
            if (2..=16).contains(&tok.len()) && tok.bytes().all(|b| b.is_ascii_alphabetic()) {
                out.has_non_han_boundary = true;
                out.push(
                    format!("ascii:{}", tok.to_ascii_lowercase()),
                    SlotSide::Left,
                    1.0,
                );
                return None;
            }
        }
    }

    // Rule C: @ mention, weekday prefix, and standalone quantifier 半.
    if left.ends_with('@')
        && !left[..left.len() - 1]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric())
    {
        out.has_non_han_boundary = true;
        out.push("punct:at_mention", SlotSide::Left, 1.0);
        return None;
    }

    if left.ends_with("星期") || left.ends_with('周') {
        out.push("slot:weekday_prefix", SlotSide::Left, 1.0);
        return None;
    }

    if left.ends_with('半')
        && !left[..left.len() - '半'.len_utf8()]
            .chars()
            .next_back()
            .is_some_and(|c| matches!(c, '一' | '大' | '小' | '过'))
    {
        out.push("slot:han_half", SlotSide::Left, 1.0);
    }

    None
}

fn is_month_date_prefix(prefix: &str) -> bool {
    if prefix.ends_with('月') {
        return true;
    }
    let Some(&sep) = prefix.as_bytes().last() else {
        return false;
    };
    if !matches!(sep, b'-' | b'/') {
        return false;
    }
    let before_sep = &prefix[..prefix.len() - 1];
    let month_digits = before_sep
        .bytes()
        .rev()
        .take_while(u8::is_ascii_digit)
        .count();
    if !(1..=2).contains(&month_digits) {
        return false;
    }
    let month_start = before_sep.len() - month_digits;
    let Ok(month_val) = before_sep[month_start..].parse::<u64>() else {
        return false;
    };
    if !(1..=12).contains(&month_val) {
        return false;
    }
    let before_month = &before_sep[..month_start];
    if let Some(before_year_sep) = before_month.strip_suffix(sep as char) {
        let year_digits = before_year_sep
            .bytes()
            .rev()
            .take_while(u8::is_ascii_digit)
            .count();
        if year_digits != 4 {
            return false;
        }
        let year_start = before_year_sep.len() - 4;
        let Ok(year_val) = before_year_sep[year_start..].parse::<u64>() else {
            return false;
        };
        if !(1900..=2099).contains(&year_val) {
            return false;
        }
        return !before_year_sep[..year_start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '/'));
    }
    !before_month
        .chars()
        .next_back()
        .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '/'))
}

fn is_simple_version_num(s: &str) -> bool {
    let mut parts = s.split('.');
    let Some(major) = parts.next() else {
        return false;
    };
    if major.is_empty() || !major.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    match parts.next() {
        None => true,
        Some(minor) => {
            !minor.is_empty()
                && minor.bytes().all(|b| b.is_ascii_digit())
                && parts.next().is_none()
        }
    }
}

fn extract_clause_measure_head(prefix: &str, out: &mut StructuredContextSlots) {
    let clause = recent_clause_slice(prefix, 18);
    if contains_any(clause, &["树", "树苗", "柳", "松", "竹", "草", "白菜"]) {
        out.push("clause_measure:plant", SlotSide::Clause, 1.0);
    }
    if contains_any(clause, &["夜空", "星", "珠子", "珍珠", "牙齿", "子弹", "钻石"]) {
        out.push("clause_measure:granule", SlotSide::Clause, 1.0);
    }
    if contains_any(clause, &["画", "图画", "字画", "挂了"]) {
        out.push("clause_measure:artwork", SlotSide::Clause, 1.0);
    }
    if contains_any(clause, &["眼镜", "手套", "耳环", "对联", "扑克", "担架"]) {
        out.push("clause_measure:pairset", SlotSide::Clause, 1.0);
    }
    if contains_any(clause, &["机房", "服务器", "电脑", "机器", "主机", "设备", "空调"]) {
        out.push("clause_measure:machine", SlotSide::Clause, 1.0);
    }
    if contains_any(clause, &["汽车", "轿车", "卡车", "大巴", "公交", "单车"]) {
        out.push("clause_measure:vehicle", SlotSide::Clause, 1.0);
    }
}

fn extract_right_boundary(
    left: &str,
    right: &str,
    left_num: Option<LeftNumericTail>,
    out: &mut StructuredContextSlots,
) {
    let r_trimmed = right.trim_start_matches(' ');
    if !r_trimmed.starts_with(|c: char| c.is_ascii_digit()) {
        return;
    }
    out.has_non_han_boundary = true;
    let r_digits = r_trimmed
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    let r_val = r_trimmed[..r_digits].parse::<u64>().ok();
    let mut after_num = &r_trimmed[r_digits..];
    if after_num.starts_with('.')
        && after_num[1..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
    {
        let frac = 1 + after_num[1..]
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        after_num = &after_num[frac..];
    }
    let unit_head = after_num.trim_start_matches(' ').chars().next();

    // Sandwich 1: `\d+年(1..=12)` | `(1..=31)[日号]`
    if let Some(ln) = left_num
        && !ln.has_minus
        && !ln.is_decimal
        && ln.value.is_some_and(|v| (1..=12).contains(&v))
        && has_year_month_left(left)
        && r_val.is_some_and(|v| (1..=31).contains(&v))
        && unit_head.is_some_and(|c| matches!(c, '日' | '号'))
    {
        out.push("sandwich:year_month_day", SlotSide::Right, 1.2);
        return;
    }

    // Sandwich 2: `(0..=23)` | `(00..=59)` without calendar/unit suffix
    if let Some(ln) = left_num
        && !ln.has_minus
        && !ln.is_decimal
        && !ln.has_date_prefix
        && ln.value.is_some_and(|v| v <= 23)
        && r_digits == 2
        && r_val.is_some_and(|v| v <= 59)
        && !unit_head.is_some_and(|c| {
            matches!(
                c,
                '天' | '年' | '月' | '日' | '周' | '人' | '个' | '次' | '米' | '%' | '万' | '倍' | '层' | '页' | '岁'
            )
        })
    {
        out.push("sandwich:hour_minute", SlotSide::Right, 1.1);
        return;
    }

    // Sandwich 3: `\d+` | `\d+[天年月日周人个次米%万倍层页岁]`
    if let Some(ln) = left_num
        && !ln.is_decimal
        && unit_head.is_some_and(|c| {
            matches!(
                c,
                '天' | '年' | '月' | '日' | '周' | '人' | '个' | '次' | '米' | '%' | '万' | '倍' | '层' | '页' | '岁'
            )
        })
    {
        out.push("sandwich:num_range", SlotSide::Right, 1.1);
        return;
    }

    out.push("right:num_general", SlotSide::Right, 1.0);
    if let Some(u) = unit_head {
        if matches!(
            u,
            '章' | '节' | '名' | '步' | '轮' | '届' | '季' | '集' | '期' | '位' | '排' | '层' | '代'
        ) {
            out.push("right:num_ordinal_unit", SlotSide::Right, 1.0);
        } else if matches!(u, '页' | '项' | '条' | '种' | '个' | '人' | '件' | '次') {
            out.push("right:num_page_count", SlotSide::Right, 0.9);
        } else if matches!(u, '度' | '℃') {
            out.push("right:num_temp", SlotSide::Right, 1.0);
        }
    }
}

fn has_year_month_left(left: &str) -> bool {
    let digit_tail = left
        .bytes()
        .rev()
        .take_while(|b| b.is_ascii_digit())
        .count();
    let before = &left[..left.len() - digit_tail];
    let trimmed = before.trim_end_matches(' ');
    trimmed.ends_with('年')
        && trimmed[..trimmed.len() - '年'.len_utf8()]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_digit())
}

fn extract_paired_concepts(left: &str, out: &mut StructuredContextSlots) {
    const TRIGGERS: &[&str] = &[
        "甲方",
        "乙方",
        "公钥",
        "私钥",
        "入参",
        "出参",
        "形参",
        "实参",
        "黑名单",
        "白名单",
        "前端",
        "后端",
        "客户端",
        "服务端",
        "序列化",
        "乐观锁",
        "同比",
        "环比",
        "上行",
        "下行",
    ];
    let clause = recent_clause_slice(left, CLAUSE_WINDOW_CHARS);
    for &trig in TRIGGERS {
        if clause.contains(trig) {
            out.push(format!("clause_pair:{trig}"), SlotSide::Clause, 1.0);
        }
    }
}

fn recent_clause_slice(text: &str, max_chars: usize) -> &str {
    let clause = text
        .rsplit(['。', '！', '？', '；', '!', '?', ';', '\n', '\r'])
        .next()
        .unwrap_or(text);
    tail_slice(clause, max_chars)
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

fn tail_chars(value: &str, maximum: usize) -> String {
    tail_slice(value, maximum).to_owned()
}

fn tail_slice(value: &str, maximum: usize) -> &str {
    let total = value.chars().count();
    if total <= maximum {
        return value;
    }
    let start_byte = value
        .char_indices()
        .nth(total - maximum)
        .map_or(value.len(), |(idx, _)| idx);
    &value[start_byte..]
}

fn head_chars(value: &str, maximum: usize) -> String {
    value.chars().take(maximum).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has_slot(slots: &StructuredContextSlots, key: &str, side: SlotSide) -> bool {
        slots
            .active_slots
            .iter()
            .any(|s| s.key == key && s.side == side)
    }

    #[test]
    fn list_marker_and_identifiers_trip_anti_trigger_guard() {
        for ctx in ["\n1. ", "1、", "\n2. ", "  (3) "] {
            let slots = StructuredBoundaryExtractor::extract(ctx, "");
            assert_eq!(slots.guard, AntiTriggerGuard::ListMarker, "{ctx:?}");
            assert!(!slots.has_non_han_boundary);
            assert!(slots.active_slots.is_empty());
        }
        for ctx in ["192.168.1.1 ", "v1.2.3 ", "foo_1 ", "sha256"] {
            let slots = StructuredBoundaryExtractor::extract(ctx, "");
            assert_eq!(
                slots.guard,
                AntiTriggerGuard::IpOrVersionOrIdent,
                "{ctx:?}"
            );
            assert!(!slots.has_non_han_boundary);
            assert!(slots.active_slots.is_empty());
        }
    }

    #[test]
    fn numeric_ranges_and_ordinal_prefixes_map_to_distinct_slots() {
        let month = StructuredBoundaryExtractor::extract("12", "");
        assert!(month.has_non_han_boundary);
        assert!(has_slot(&month, "slot:month_1_12", SlotSide::Left));
        assert!(!has_slot(&month, "slot:day_13_31", SlotSide::Left));

        let day25 = StructuredBoundaryExtractor::extract("25", "");
        assert!(has_slot(&day25, "slot:day_13_31", SlotSide::Left));
        assert!(!has_slot(&day25, "slot:month_1_12", SlotSide::Left));

        let ord = StructuredBoundaryExtractor::extract("第1", "");
        assert!(has_slot(&ord, "slot:ordinal_di", SlotSide::Left));
        assert!(!has_slot(&ord, "slot:general_int", SlotSide::Left));

        let radix = StructuredBoundaryExtractor::extract("16", "");
        assert!(has_slot(&radix, "slot:radix_bit", SlotSide::Left));

        let room = StructuredBoundaryExtractor::extract("302", "");
        assert!(has_slot(&room, "slot:room_num", SlotSide::Left));
    }

    #[test]
    fn alnum_and_right_sandwich_slots_extract_cleanly() {
        let api = StructuredBoundaryExtractor::extract("API ", "");
        assert!(api.has_non_han_boundary);
        assert!(has_slot(&api, "ascii:api", SlotSide::Left));

        let q3 = StructuredBoundaryExtractor::extract("Q3", "");
        assert!(has_slot(&q3, "alnum:quarter_code", SlotSide::Left));

        let b_upper = StructuredBoundaryExtractor::extract("B", "");
        assert!(has_slot(&b_upper, "alnum:upper_b", SlotSide::Left));

        let right = StructuredBoundaryExtractor::extract("", "100人");
        assert!(right.has_non_han_boundary);
        assert!(has_slot(&right, "right:num_general", SlotSide::Right));
        assert!(has_slot(&right, "right:num_page_count", SlotSide::Right));

        let sandwich = StructuredBoundaryExtractor::extract("2026年12", "17日");
        assert!(has_slot(&sandwich, "sandwich:year_month_day", SlotSide::Right));
        assert!(!has_slot(&sandwich, "right:num_general", SlotSide::Right));
    }

    #[test]
    fn hyphen_and_slash_date_prefixes_distinguish_day_from_year_month() {
        for day_ctx in ["12-05", "12/17", "2026-12-05", "2026/12/17", "今天12-05"] {
            let slots = StructuredBoundaryExtractor::extract(day_ctx, "");
            assert!(
                has_slot(&slots, "slot:day_after_month", SlotSide::Left),
                "expected slot:day_after_month for {day_ctx:?}, got {:?}",
                slots.active_slots
            );
            assert!(
                !has_slot(&slots, "slot:month_1_12", SlotSide::Left),
                "must not misclassify day as month for {day_ctx:?}"
            );
        }

        // `2026-12` ends with month `12` after a 4-digit year, NOT a day after a month.
        let ym = StructuredBoundaryExtractor::extract("2026-12", "");
        assert!(
            !has_slot(&ym, "slot:day_after_month", SlotSide::Left),
            "2026-12 must not trigger slot:day_after_month"
        );
        assert!(
            has_slot(&ym, "slot:month_1_12", SlotSide::Left),
            "2026-12 should keep slot:month_1_12"
        );
        // And `2026-12` | `17` must not trigger `sandwich:hour_minute`.
        let ym_right = StructuredBoundaryExtractor::extract("2026-12", "17");
        assert!(!has_slot(&ym_right, "sandwich:hour_minute", SlotSide::Right));

        // Invalid month `15-05` must not trigger `slot:day_after_month`.
        let invalid_month = StructuredBoundaryExtractor::extract("15-05", "");
        assert!(!has_slot(&invalid_month, "slot:day_after_month", SlotSide::Left));
    }
}
