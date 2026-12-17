//! Session-only bypass dynamic companions (`C1`): local date/time/weekday, uppercase RMB, and
//! bounded idle inline arithmetic. Nothing here ever enters `system.lexicon`, neural models, or
//! persisted `UserData` learning.

#[cfg(feature = "full-engine")]
use std::time::{SystemTime, UNIX_EPOCH};

use ime_ipc_protocol::{
    DecodeCandidatePayload, DecodeCorrectionKind, DecodeResponsePayload, DecodeStatus,
    MAX_DECODE_CANDIDATES, MAX_DECODE_PINYIN_BYTES,
};

/// Reserved high 16-bit tag identifying dynamic companion candidates so `PersonalizationState`
/// never records or boosts them across turns.
pub const DYNAMIC_COMPANION_ID_PREFIX: u64 = 0xD41C_0000_0000_0000;
const DYNAMIC_COMPANION_ID_MASK: u64 = 0xFFFF_0000_0000_0000;

#[must_use]
pub const fn is_dynamic_companion_id(stable_id: u64) -> bool {
    (stable_id & DYNAMIC_COMPANION_ID_MASK) == DYNAMIC_COMPANION_ID_PREFIX
}

#[must_use]
pub fn stable_dynamic_companion_id(tag: &str, text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in tag
        .as_bytes()
        .iter()
        .copied()
        .chain([0xff])
        .chain(text.as_bytes().iter().copied())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    DYNAMIC_COMPANION_ID_PREFIX | (hash & 0x0000_FFFF_FFFF_FFFF).max(1)
}

#[cfg(feature = "full-engine")]
pub fn set_local_utc_offset_minutes(offset_minutes: i32) {
    ime_lua::set_local_utc_offset_minutes(offset_minutes);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalDateTimeSnapshot {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    /// `0 = 星期日`, `1 = 星期一`, ..., `6 = 星期六`.
    pub weekday_sunday_0: u8,
}

impl LocalDateTimeSnapshot {
    #[cfg(feature = "full-engine")]
    #[must_use]
    pub fn now() -> Self {
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        Self::from_unix_secs(now_secs, ime_lua::local_utc_offset_minutes())
    }

    #[must_use]
    pub fn from_unix_secs(unix_secs: u64, utc_offset_minutes: i32) -> Self {
        let clamped_offset = i64::from(utc_offset_minutes.clamp(-14 * 60, 14 * 60));
        let local_secs = (unix_secs as i64).saturating_add(clamped_offset * 60);
        let days = local_secs.div_euclid(86_400);
        let rem = local_secs.rem_euclid(86_400);
        let hour = (rem / 3_600) as u8;
        let minute = ((rem % 3_600) / 60) as u8;
        let second = (rem % 60) as u8;

        // Howard Hinnant's civil-from-days algorithm; 1970-01-01 was Thursday (4).
        let z = days + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = (z - era * 146_097) as u64;
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let y = (yoe as i64) + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
        let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u8;
        let year = (y + i64::from(month <= 2)) as i32;
        let weekday_sunday_0 = (days + 4).rem_euclid(7) as u8;

        Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
            weekday_sunday_0,
        }
    }

    #[must_use]
    pub fn date_iso(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    #[must_use]
    pub fn date_cn(&self) -> String {
        format!("{}年{}月{}日", self.year, self.month, self.day)
    }

    #[must_use]
    pub fn date_compact(&self) -> String {
        format!("{:04}{:02}{:02}", self.year, self.month, self.day)
    }

    #[must_use]
    pub fn time_hm(&self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }

    #[must_use]
    pub fn time_hms(&self) -> String {
        format!("{:02}:{:02}:{:02}", self.hour, self.minute, self.second)
    }

    #[must_use]
    pub fn datetime_iso(&self) -> String {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute
        )
    }

    #[must_use]
    pub fn weekday_cn(&self) -> &'static str {
        const WEEKDAYS: [&str; 7] = [
            "星期日",
            "星期一",
            "星期二",
            "星期三",
            "星期四",
            "星期五",
            "星期六",
        ];
        WEEKDAYS[usize::from(self.weekday_sunday_0 % 7)]
    }

    #[must_use]
    pub fn weekday_zhou(&self) -> &'static str {
        const WEEKDAYS: [&str; 7] = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"];
        WEEKDAYS[usize::from(self.weekday_sunday_0 % 7)]
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DynamicSlashEntry {
    pub stable_id: u64,
    pub text: String,
    pub subtitle: &'static str,
}

#[must_use]
pub fn query_dynamic_slash_entries(
    raw: &str,
    clock: LocalDateTimeSnapshot,
) -> Vec<DynamicSlashEntry> {
    let lower = raw.to_ascii_lowercase();
    match lower.as_str() {
        "/date" => vec![
            entry("dyn:date", clock.date_iso(), "今天日期"),
            entry("dyn:date", clock.date_cn(), "中文日期"),
            entry("dyn:date", clock.date_compact(), "紧凑日期"),
        ],
        "/time" => vec![
            entry("dyn:time", clock.time_hm(), "当前时间"),
            entry("dyn:time", clock.time_hms(), "含秒时间"),
            entry("dyn:time", clock.datetime_iso(), "日期时间"),
        ],
        "/week" => vec![
            entry("dyn:week", clock.weekday_cn().to_owned(), "今天星期"),
            entry("dyn:week", clock.weekday_zhou().to_owned(), "星期简称"),
        ],
        _ if ime_types::is_rmb_slash_query(raw) => {
            let Some((upper, arabic)) = format_rmb_from_slash(raw) else {
                return Vec::new();
            };
            vec![
                entry("dyn:rmb", upper.clone(), "人民币大写"),
                entry("dyn:rmb-prefix", format!("人民币{upper}"), "票据写法"),
                entry("dyn:rmb-num", arabic, "金额格式"),
            ]
        }
        _ => Vec::new(),
    }
}

fn entry(tag: &str, text: String, subtitle: &'static str) -> DynamicSlashEntry {
    DynamicSlashEntry {
        stable_id: stable_dynamic_companion_id(tag, &text),
        text,
        subtitle,
    }
}

/// Formats `/rmb<digits>[.<frac>]` into financial uppercase Chinese and grouped Arabic currency.
#[must_use]
pub fn format_rmb_from_slash(raw: &str) -> Option<(String, String)> {
    if !ime_types::is_rmb_slash_query(raw) {
        return None;
    }
    let rest = &raw[4..];
    let (int_str, frac_str) = match rest.split_once('.') {
        Some((i, f)) => (i, f),
        None => (rest, ""),
    };
    let yuan: u64 = int_str.parse().ok()?;
    if yuan >= 1_000_000_000_000 {
        return None;
    }
    let mut frac_bytes = frac_str.as_bytes();
    if frac_bytes.len() > 2 {
        frac_bytes = &frac_bytes[..2];
    }
    let jiao = frac_bytes
        .first()
        .map_or(0_u8, |b| b.saturating_sub(b'0'));
    let fen = frac_bytes
        .get(1)
        .map_or(0_u8, |b| b.saturating_sub(b'0'));
    if jiao > 9 || fen > 9 {
        return None;
    }

    let upper = format_rmb_uppercase(yuan, jiao, fen);
    let arabic = format!("¥{}.{jiao}{fen}", format_grouped_u64(yuan));
    Some((upper, arabic))
}

fn format_grouped_u64(value: u64) -> String {
    let raw = value.to_string();
    let len = raw.len();
    let mut out = String::with_capacity(len + len / 3);
    for (idx, ch) in raw.chars().enumerate() {
        if idx > 0 && (len - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[must_use]
pub fn format_rmb_uppercase(yuan: u64, jiao: u8, fen: u8) -> String {
    const DIGITS: [char; 10] = ['零', '壹', '贰', '叁', '肆', '伍', '陆', '柒', '捌', '玖'];
    const SMALL_UNITS: [&str; 4] = ["", "拾", "佰", "仟"];
    const SECTION_UNITS: [&str; 3] = ["", "万", "亿"];
    const MAX_RMB_YUAN: u64 = 999_999_999_999;

    let yuan = yuan.min(MAX_RMB_YUAN);
    let jiao = jiao.min(9);
    let fen = fen.min(9);

    if yuan == 0 && jiao == 0 && fen == 0 {
        return "零元整".to_owned();
    }

    let mut out = String::new();
    if yuan > 0 {
        let sections = [
            ((yuan / 100_000_000) % 10_000) as usize,
            ((yuan / 10_000) % 10_000) as usize,
            (yuan % 10_000) as usize,
        ];
        let section_names = [SECTION_UNITS[2], SECTION_UNITS[1], SECTION_UNITS[0]];
        let mut emitted_higher = false;
        let mut pending_zero = false;

        for (sec, sec_unit) in sections.into_iter().zip(section_names) {
            if sec == 0 {
                if emitted_higher {
                    pending_zero = true;
                }
                continue;
            }
            if pending_zero || (emitted_higher && sec < 1000) {
                out.push(DIGITS[0]);
            }
            pending_zero = false;
            emitted_higher = true;

            let digits = [
                (sec / 1_000) % 10,
                (sec / 100) % 10,
                (sec / 10) % 10,
                sec % 10,
            ];
            let mut inner_zero = false;
            let mut emitted_in_sec = false;
            for (pos, d) in digits.into_iter().enumerate() {
                if d == 0 {
                    if emitted_in_sec {
                        inner_zero = true;
                    }
                    continue;
                }
                if inner_zero {
                    out.push(DIGITS[0]);
                    inner_zero = false;
                }
                out.push(DIGITS[d]);
                out.push_str(SMALL_UNITS[3 - pos]);
                emitted_in_sec = true;
            }
            out.push_str(sec_unit);
        }
        out.push('元');
    }

    match (jiao, fen) {
        (0, 0) => out.push('整'),
        (j, 0) => {
            out.push(DIGITS[usize::from(j)]);
            out.push('角');
        }
        (0, f) => {
            if yuan > 0 {
                out.push(DIGITS[0]);
            }
            out.push(DIGITS[usize::from(f)]);
            out.push('分');
        }
        (j, f) => {
            out.push(DIGITS[usize::from(j)]);
            out.push('角');
            out.push(DIGITS[usize::from(f)]);
            out.push('分');
        }
    }
    out
}

fn is_han_char(c: char) -> bool {
    ('\u{3400}'..='\u{4dbf}').contains(&c) || ('\u{4e00}'..='\u{9fff}').contains(&c)
}

/// Channel A dynamic date/time/weekday companion injector.
///
/// Full pinyin (`riqi`, `shijian`, `xingqi`) enters at `index >= 3` (`min(len)` when fixture
/// lexicons are smaller, never index `0`). Two-letter macros (`rq`, `sj`, `xq`) enter at
/// `index >= 1` and strictly lock a Han Top-1 candidate at `index = 0`.
pub fn inject_dynamic_pinyin_companions_at(
    raw_pinyin: &str,
    limit: usize,
    response: &mut DecodeResponsePayload,
    clock: LocalDateTimeSnapshot,
) -> Vec<(u64, String)> {
    if response.status != DecodeStatus::Ready
        || response.correction != DecodeCorrectionKind::None
        || response.candidates.is_empty()
        || raw_pinyin.is_empty()
        || raw_pinyin.len() > MAX_DECODE_PINYIN_BYTES
        || raw_pinyin.starts_with('/')
        || ime_types::is_single_consonant_initial_query(raw_pinyin)
    {
        return Vec::new();
    }
    let Ok(raw_consumed) = u16::try_from(raw_pinyin.len()) else {
        return Vec::new();
    };
    let normalized: String = raw_pinyin
        .chars()
        .filter(|&c| c != '\'')
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if normalized.is_empty() {
        return Vec::new();
    }

    let is_abbrev = matches!(normalized.as_str(), "rq" | "sj" | "xq");
    if is_abbrev {
        let top0 = &response.candidates[0];
        if !top0.text.chars().any(is_han_char)
            || usize::from(top0.consumed_input_bytes) != raw_pinyin.len()
        {
            return Vec::new();
        }
    }

    let items: Vec<DynamicSlashEntry> = match normalized.as_str() {
        "riqi" | "rq" => vec![
            entry("dyn:date", clock.date_iso(), "今天日期"),
            entry("dyn:date", clock.date_cn(), "中文日期"),
        ],
        "shijian" | "sj" => vec![
            entry("dyn:time", clock.time_hm(), "当前时间"),
            entry("dyn:time", clock.time_hms(), "含秒时间"),
        ],
        "xingqi" | "xq" => vec![
            entry("dyn:week", clock.weekday_cn().to_owned(), "今天星期"),
            entry("dyn:week", clock.weekday_zhou().to_owned(), "星期简称"),
        ],
        _ => return Vec::new(),
    };

    let cap = limit.clamp(1, MAX_DECODE_CANDIDATES);
    let min_slot = if is_abbrev { 1 } else { 3 };
    let target_start = response.candidates.len().clamp(1, min_slot);
    if target_start >= cap {
        return Vec::new();
    }

    let mut inserted = 0_usize;
    let mut subtitles = Vec::new();
    for item in items {
        if response
            .candidates
            .iter()
            .any(|c| c.text == item.text || c.stable_id == item.stable_id)
        {
            continue;
        }
        let insert_idx = target_start
            .saturating_add(inserted)
            .min(response.candidates.len());
        if insert_idx >= cap {
            break;
        }
        response.candidates.insert(
            insert_idx,
            DecodeCandidatePayload {
                stable_id: item.stable_id,
                text: item.text,
                score: -9.5 - (inserted as f32) * 0.01,
                base_rank: insert_idx as u8,
                consumed_input_bytes: raw_consumed,
            },
        );
        subtitles.push((item.stable_id, item.subtitle.to_owned()));
        inserted += 1;
    }

    if inserted == 0 {
        return Vec::new();
    }

    response.consumed_input_bytes = response.consumed_input_bytes.max(raw_consumed);
    response.candidates.truncate(cap);
    for (idx, cand) in response.candidates.iter_mut().enumerate() {
        cand.base_rank = idx as u8;
    }
    if let Some(preview) = response.rerank_preview.as_mut() {
        for (idx, preview_cand) in preview.candidates.iter().enumerate() {
            let new_rank = response
                .candidates
                .iter()
                .position(|c| c.stable_id == preview_cand.stable_id)
                .map_or(0, |pos| (pos + 1) as u8);
            if let Some(slot) = preview.primary_ranks.get_mut(idx) {
                *slot = new_rank;
            }
        }
    }
    subtitles
}

/// Evaluates a bounded trailing binary arithmetic expression from `left_context` right before an
/// idle `=` keystroke (e.g. `"128*64"` -> `Some("8192")`).
#[must_use]
pub fn evaluate_idle_inline_arithmetic(left_context: &str) -> Option<String> {
    let window = tail_chars(left_context, 32);
    let trimmed = window.trim_end_matches(' ');
    if trimmed.is_empty() {
        return None;
    }

    let bytes = trimmed.as_bytes();
    let (rhs_str, op_end) = scan_trailing_number(trimmed)?;
    if op_end == 0 {
        return None;
    }
    let before_rhs = &trimmed[..op_end];
    let before_rhs_trimmed = before_rhs.trim_end_matches(' ');
    let op_byte = *before_rhs_trimmed.as_bytes().last()?;
    if !matches!(op_byte, b'+' | b'-' | b'*' | b'/' | b'^') {
        return None;
    }
    let before_op = &before_rhs_trimmed[..before_rhs_trimmed.len() - 1];
    let before_op_trimmed = before_op.trim_end_matches(' ');
    let (lhs_str, lhs_start) = scan_trailing_number(before_op_trimmed)?;

    // Reject code/comparison/chained expressions like `a1+2`, `1+2+3`, `1.2.3+4`, `<=2+1`.
    if lhs_start > 0 {
        let prev_char = before_op_trimmed[..lhs_start].chars().next_back()?;
        if prev_char.is_ascii_alphanumeric()
            || matches!(
                prev_char,
                '_' | '.' | '!' | '<' | '>' | '=' | '+' | '-' | '*' | '/' | '^'
            )
        {
            return None;
        }
    }
    let _ = bytes;

    let (lhs_int, lhs_scale) = parse_scaled_decimal(lhs_str)?;
    let (rhs_int, rhs_scale) = parse_scaled_decimal(rhs_str)?;

    match op_byte {
        b'+' | b'-' => {
            let common = lhs_scale.max(rhs_scale);
            let a = lhs_int.checked_mul(10_i128.checked_pow(common - lhs_scale)?)?;
            let b = rhs_int.checked_mul(10_i128.checked_pow(common - rhs_scale)?)?;
            let res = if op_byte == b'+' {
                a.checked_add(b)?
            } else {
                a.checked_sub(b)?
            };
            format_scaled_i128(res, common)
        }
        b'*' => {
            let res = lhs_int.checked_mul(rhs_int)?;
            let scale = lhs_scale.checked_add(rhs_scale)?;
            if scale > 12 {
                return None;
            }
            format_scaled_i128(res, scale)
        }
        b'^' => {
            if rhs_scale > 0 {
                let factor = 10_i128.checked_pow(rhs_scale)?;
                if rhs_int % factor != 0 {
                    return None;
                }
            }
            let exp_i128 = if rhs_scale > 0 {
                rhs_int / 10_i128.checked_pow(rhs_scale)?
            } else {
                rhs_int
            };
            if !(0..=16).contains(&exp_i128) {
                return None;
            }
            let exp = exp_i128 as u32;
            let total_scale = lhs_scale.checked_mul(exp)?;
            if total_scale <= 12
                && let Some(pow_int) = lhs_int.checked_pow(exp)
            {
                return format_scaled_i128(pow_int, total_scale);
            }
            let base = (lhs_int as f64) / 10_f64.powi(lhs_scale as i32);
            let val = base.powi(exp as i32);
            format_clean_f64(val)
        }
        b'/' => {
            if rhs_int == 0 {
                return None;
            }
            let num = lhs_int.checked_mul(10_i128.checked_pow(rhs_scale)?)?;
            let den = rhs_int.checked_mul(10_i128.checked_pow(lhs_scale)?)?;
            if den == 0 {
                return None;
            }
            let million = 1_000_000_i128;
            if let Some(scaled_num) = num.checked_mul(million)
                && scaled_num % den == 0
            {
                return format_scaled_i128(scaled_num / den, 6);
            }
            let val = (num as f64) / (den as f64);
            format_clean_f64(val)
        }
        _ => None,
    }
}

fn tail_chars(s: &str, max_chars: usize) -> &str {
    let total = s.chars().count();
    if total <= max_chars {
        return s;
    }
    let start = s
        .char_indices()
        .nth(total - max_chars)
        .map_or(0, |(idx, _)| idx);
    &s[start..]
}

fn scan_trailing_number(s: &str) -> Option<(&str, usize)> {
    let bytes = s.as_bytes();
    let mut idx = bytes.len();
    let mut saw_dot = false;
    let mut total_digits = 0_usize;
    let mut frac_digits = 0_usize;
    let mut int_digits = 0_usize;

    while idx > 0 {
        let b = bytes[idx - 1];
        if b.is_ascii_digit() {
            total_digits += 1;
            if saw_dot {
                int_digits += 1;
            } else {
                frac_digits += 1;
            }
            idx -= 1;
        } else if b == b'.' && !saw_dot && idx < bytes.len() {
            saw_dot = true;
            idx -= 1;
        } else {
            break;
        }
    }
    if total_digits == 0 {
        return None;
    }
    let slice = &s[idx..];
    if slice.starts_with('.') || slice.ends_with('.') {
        return None;
    }
    let (actual_int, actual_frac) = if saw_dot {
        (int_digits, frac_digits)
    } else {
        (frac_digits, 0)
    };
    if actual_int == 0 || actual_int > 12 || actual_frac > 6 {
        return None;
    }
    Some((slice, idx))
}

fn parse_scaled_decimal(s: &str) -> Option<(i128, u32)> {
    match s.split_once('.') {
        Some((int_part, frac_part)) => {
            let combined = format!("{int_part}{frac_part}");
            let value = combined.parse::<i128>().ok()?;
            let scale = u32::try_from(frac_part.len()).ok()?;
            Some((value, scale))
        }
        None => Some((s.parse::<i128>().ok()?, 0)),
    }
}

const MAX_ARITHMETIC_RESULT_ABS: u128 = 1_000_000_000_000_000;
const MAX_ARITHMETIC_RESULT_CHARS: usize = 16;

fn format_scaled_i128(value: i128, scale: u32) -> Option<String> {
    if value == 0 {
        return Some("0".to_owned());
    }
    let sign = if value < 0 { "-" } else { "" };
    let abs = value.unsigned_abs();
    let scale_factor = 10_u128.checked_pow(scale)?;
    let max_scaled = MAX_ARITHMETIC_RESULT_ABS.checked_mul(scale_factor)?;
    if abs > max_scaled {
        return None;
    }
    let formatted = if scale == 0 {
        format!("{sign}{abs}")
    } else {
        let digits = abs.to_string();
        let scale_usize = scale as usize;
        let mut raw = if digits.len() <= scale_usize {
            format!("0.{}{}", "0".repeat(scale_usize - digits.len()), digits)
        } else {
            let split = digits.len() - scale_usize;
            format!("{}.{}", &digits[..split], &digits[split..])
        };
        while raw.contains('.') && raw.ends_with('0') {
            raw.pop();
        }
        if raw.ends_with('.') {
            raw.pop();
        }
        if raw == "0" {
            "0".to_owned()
        } else {
            format!("{sign}{raw}")
        }
    };
    if formatted.len() > MAX_ARITHMETIC_RESULT_CHARS {
        return None;
    }
    Some(formatted)
}

fn format_clean_f64(val: f64) -> Option<String> {
    if !val.is_finite() || val.abs() > 1e15 {
        return None;
    }
    let mut formatted = format!("{val:.6}");
    while formatted.contains('.') && formatted.ends_with('0') {
        formatted.pop();
    }
    if formatted.ends_with('.') {
        formatted.pop();
    }
    if formatted == "-0" {
        formatted = "0".to_owned();
    }
    if formatted.len() > MAX_ARITHMETIC_RESULT_CHARS {
        return None;
    }
    Some(formatted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_ipc_protocol::DecodeResolutionKind;

    fn fixed_clock() -> LocalDateTimeSnapshot {
        // 2026-12-17 09:05:30 +08:00 (Thursday = 4)
        // UTC: 2026-12-17 01:05:30 -> compute deterministically via from_unix_secs
        let snap = LocalDateTimeSnapshot::from_unix_secs(1_797_469_530, 480);
        assert_eq!(snap.year, 2026);
        assert_eq!(snap.month, 12);
        assert_eq!(snap.day, 17);
        assert_eq!(snap.hour, 9);
        assert_eq!(snap.minute, 5);
        assert_eq!(snap.second, 30);
        assert_eq!(snap.weekday_sunday_0, 4);
        snap
    }

    #[test]
    fn clock_and_channel_b_dynamic_entries_format_deterministically() {
        let clock = fixed_clock();
        assert_eq!(clock.date_iso(), "2026-12-17");
        assert_eq!(clock.date_cn(), "2026年12月17日");
        assert_eq!(clock.date_compact(), "20261217");
        assert_eq!(clock.time_hm(), "09:05");
        assert_eq!(clock.time_hms(), "09:05:30");
        assert_eq!(clock.weekday_cn(), "星期四");
        assert_eq!(clock.weekday_zhou(), "周四");

        let d = query_dynamic_slash_entries("/date", clock);
        assert_eq!(d[0].text, "2026-12-17");
        assert!(is_dynamic_companion_id(d[0].stable_id));
        assert_eq!(d[1].text, "2026年12月17日");
        assert_eq!(d[2].text, "20261217");

        let t = query_dynamic_slash_entries("/time", clock);
        assert_eq!(t[0].text, "09:05");
        assert_eq!(t[1].text, "09:05:30");

        let w = query_dynamic_slash_entries("/week", clock);
        assert_eq!(w[0].text, "星期四");
        assert_eq!(w[1].text, "周四");
    }

    #[test]
    fn rmb_financial_uppercase_covers_zero_section_and_decimal_rules() {
        let clock = fixed_clock();
        assert_eq!(format_rmb_uppercase(0, 0, 0), "零元整");
        assert_eq!(format_rmb_uppercase(1234, 5, 6), "壹仟贰佰叁拾肆元伍角陆分");
        assert_eq!(format_rmb_uppercase(100, 0, 0), "壹佰元整");
        assert_eq!(format_rmb_uppercase(100, 0, 5), "壹佰元零伍分");
        assert_eq!(format_rmb_uppercase(10_050, 0, 0), "壹万零伍拾元整");
        assert_eq!(format_rmb_uppercase(100_000_050, 0, 0), "壹亿零伍拾元整");
        assert_eq!(format_rmb_uppercase(10, 5, 0), "壹拾元伍角");

        let rmb = query_dynamic_slash_entries("/rmb1234.56", clock);
        assert_eq!(rmb[0].text, "壹仟贰佰叁拾肆元伍角陆分");
        assert_eq!(rmb[1].text, "人民币壹仟贰佰叁拾肆元伍角陆分");
        assert_eq!(rmb[2].text, "¥1,234.56");
    }

    #[test]
    fn channel_a_dynamic_companions_respect_slot_discipline_and_han_top1_lock() {
        let clock = fixed_clock();
        let make_resp = |terms: &[(&str, u16)]| DecodeResponsePayload {
            rerank_preview: None,
            context_rank_ticket: 0,
            status: DecodeStatus::Ready,
            resolution: DecodeResolutionKind::Exact,
            correction: DecodeCorrectionKind::None,
            correction_start: 0,
            correction_end: 0,
            corrected_syllable: String::new(),
            context_epoch: 1,
            elapsed_us: 100,
            engine_generation_id: [1; 32],
            lexicon_schema: 1,
            decoder_schema: 1,
            consumed_input_bytes: terms.first().map_or(0, |t| t.1),
            candidates: terms
                .iter()
                .enumerate()
                .map(|(idx, (text, bytes))| DecodeCandidatePayload {
                    stable_id: (idx as u64) + 100,
                    text: (*text).to_owned(),
                    score: 10.0 - idx as f32,
                    base_rank: idx as u8,
                    consumed_input_bytes: *bytes,
                })
                .collect(),
            candidate_subtitles: Vec::new(),
        };

        // Full pinyin `riqi` injects at index >= 3 when >= 3 Han candidates exist.
        let mut r_full = make_resp(&[("日期", 4), ("日旗", 4), ("日漆", 4), ("日企", 4)]);
        inject_dynamic_pinyin_companions_at("riqi", 8, &mut r_full, clock);
        assert_eq!(r_full.candidates[0].text, "日期");
        assert_eq!(r_full.candidates[1].text, "日旗");
        assert_eq!(r_full.candidates[2].text, "日漆");
        assert_eq!(r_full.candidates[3].text, "2026-12-17");
        assert_eq!(r_full.candidates[4].text, "2026年12月17日");

        // 2-letter `rq` injects at index >= 1 and strictly preserves Han Top-1.
        let mut r_abbr = make_resp(&[("日期", 2), ("热切", 2)]);
        inject_dynamic_pinyin_companions_at("rq", 8, &mut r_abbr, clock);
        assert_eq!(r_abbr.candidates[0].text, "日期");
        assert_eq!(r_abbr.candidates[1].text, "2026-12-17");
        assert_eq!(r_abbr.candidates[2].text, "2026年12月17日");

        // Non-Han Top-1 for `rq` must not receive 2-letter abbreviation date injection.
        let mut r_non_han = make_resp(&[("rq", 2)]);
        inject_dynamic_pinyin_companions_at("rq", 8, &mut r_non_han, clock);
        assert_eq!(r_non_han.candidates.len(), 1);
    }

    #[test]
    fn idle_inline_arithmetic_evaluates_safely_and_guards_code_expressions() {
        assert_eq!(
            evaluate_idle_inline_arithmetic("128*64").as_deref(),
            Some("8192")
        );
        assert_eq!(
            evaluate_idle_inline_arithmetic("一共128*64").as_deref(),
            Some("8192")
        );
        assert_eq!(
            evaluate_idle_inline_arithmetic("0.1+0.2").as_deref(),
            Some("0.3")
        );
        assert_eq!(
            evaluate_idle_inline_arithmetic("12.5*4").as_deref(),
            Some("50")
        );
        assert_eq!(
            evaluate_idle_inline_arithmetic("2^10").as_deref(),
            Some("1024")
        );
        assert_eq!(
            evaluate_idle_inline_arithmetic("10/4").as_deref(),
            Some("2.5")
        );

        // Division by zero, huge exponents, comparisons, identifiers, chained ops must be suppressed.
        assert_eq!(evaluate_idle_inline_arithmetic("10/0"), None);
        assert_eq!(evaluate_idle_inline_arithmetic("2^99"), None);
        assert_eq!(evaluate_idle_inline_arithmetic("a1+2"), None);
        assert_eq!(evaluate_idle_inline_arithmetic("1.2.3+4"), None);
        assert_eq!(evaluate_idle_inline_arithmetic("1+2+3"), None);
        assert_eq!(evaluate_idle_inline_arithmetic("x!=1+2"), None);
        assert_eq!(
            evaluate_idle_inline_arithmetic("价格:1+2").as_deref(),
            Some("3")
        );
        assert_eq!(evaluate_idle_inline_arithmetic("x!=2"), None);
        assert_eq!(evaluate_idle_inline_arithmetic("x<=1"), None);

        // Magnitude & character-length bounds on i128 multiply/power align with 1e15 / 16 chars.
        assert_eq!(
            evaluate_idle_inline_arithmetic("1000000000*1000000000"),
            None
        );
        assert_eq!(evaluate_idle_inline_arithmetic("10^16"), None);
        assert_eq!(
            evaluate_idle_inline_arithmetic("10^15").as_deref(),
            Some("1000000000000000")
        );
    }

    #[test]
    fn format_rmb_uppercase_clamps_out_of_range_inputs_without_panicking() {
        assert_eq!(format_rmb_uppercase(0, 12, 99), "玖角玖分");
        assert_eq!(
            format_rmb_uppercase(1_000_000_000_000, 0, 0),
            "玖仟玖佰玖拾玖亿玖仟玖佰玖拾玖万玖仟玖佰玖拾玖元整"
        );
        assert_eq!(format_rmb_from_slash("/rmb1000000000000"), None);
    }
}
