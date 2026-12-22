#![forbid(unsafe_code)]

use std::fmt::{self, Display, Formatter};
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use aws_lc_rs::rand as aws_rand;
use mlua::chunk::ChunkMode;
use mlua::{Error as MluaError, Function, HookTriggers, Lua, LuaOptions, StdLib, Table, VmState};

const INSTRUCTION_STEP: u32 = 1_000;
const DEFAULT_MAX_INSTRUCTIONS: usize = 50_000;
const MAX_LUA_OUTPUT_CANDIDATES: usize = 128;
const MAX_LUA_STRING_SUBJECT_BYTES: usize = 1_024;
const MAX_LUA_PATTERN_BYTES: usize = 128;
const MAX_LUA_PATTERN_QUANTIFIERS: usize = 2;
pub const DEFAULT_MAX_MEMORY_BYTES: usize = 2 * 1024 * 1024;
static LOCAL_UTC_OFFSET_MINUTES: AtomicI32 = AtomicI32::new(0);

pub fn set_local_utc_offset_minutes(offset_minutes: i32) {
    LOCAL_UTC_OFFSET_MINUTES.store(offset_minutes.clamp(-14 * 60, 14 * 60), Ordering::Relaxed);
}

#[must_use]
pub fn local_utc_offset_minutes() -> i32 {
    LOCAL_UTC_OFFSET_MINUTES.load(Ordering::Relaxed)
}

pub const DEFAULT_LUA_RULES: &str = r#"
function on_candidates(ctx, list)
    local raw = ctx.raw_pinyin or ""
    if raw == "rq" or raw == "date" then
        table.insert(list, 1, {
            text = ctx.date_iso,
            annotation = "Lua日期",
            tag = "lua",
            pin = true,
        })
    elseif raw == "sj" or raw == "time" then
        table.insert(list, 1, {
            text = ctx.time_hms,
            annotation = "Lua时间",
            tag = "lua",
            pin = true,
        })
    elseif raw == "ts" then
        table.insert(list, 1, {
            text = tostring(ctx.unix_ts),
            annotation = "Unix时间戳",
            tag = "lua",
            pin = true,
        })
    elseif raw == "uuid" then
        table.insert(list, 1, {
            text = ctx.uuid_v4,
            annotation = "UUID",
            tag = "lua",
            pin = true,
        })
    end
    return list
end
"#;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LuaCandidate {
    pub text: String,
    pub annotation: Option<String>,
    pub tag: Option<String>,
    pub pin: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LuaInputContext {
    pub raw_pinyin: String,
    pub context: String,
    pub unix_ts: u64,
    pub date_iso: String,
    pub time_hms: String,
    pub uuid_v4: String,
}

impl LuaInputContext {
    pub fn now(raw_pinyin: impl Into<String>, context: impl Into<String>) -> Self {
        Self::with_local_offset(raw_pinyin, context, local_utc_offset_minutes())
    }

    pub fn with_local_offset(
        raw_pinyin: impl Into<String>,
        context: impl Into<String>,
        utc_offset_minutes: i32,
    ) -> Self {
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let (date_iso, time_hms) = format_datetime_with_offset(now_secs, utc_offset_minutes);
        Self {
            raw_pinyin: raw_pinyin.into(),
            context: context.into(),
            unix_ts: now_secs,
            date_iso,
            time_hms,
            uuid_v4: generate_uuid_v4(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LuaEngineError {
    Init(String),
    Script(String),
    QuotaExceeded { limit: usize },
    MemoryExceeded { limit_bytes: usize },
}

impl Display for LuaEngineError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Init(msg) => write!(f, "lua init failed: {msg}"),
            Self::Script(msg) => write!(f, "lua execution failed: {msg}"),
            Self::QuotaExceeded { limit } => {
                write!(f, "lua instruction quota exceeded ({limit})")
            }
            Self::MemoryExceeded { limit_bytes } => {
                write!(f, "lua memory limit exceeded ({limit_bytes} bytes)")
            }
        }
    }
}

impl std::error::Error for LuaEngineError {}

pub struct LuaRuleEngine {
    lua: Lua,
    counter: Arc<AtomicUsize>,
    max_instructions: usize,
}

impl LuaRuleEngine {
    pub fn with_default_rules() -> Result<Self, LuaEngineError> {
        Self::new(DEFAULT_LUA_RULES, DEFAULT_MAX_INSTRUCTIONS)
    }

    pub fn new(script: &str, max_instructions: usize) -> Result<Self, LuaEngineError> {
        let libs = StdLib::TABLE | StdLib::STRING | StdLib::UTF8 | StdLib::MATH;
        let lua = Lua::new_with(libs, LuaOptions::default())
            .map_err(|e| LuaEngineError::Init(e.to_string()))?;
        lua.set_memory_limit(DEFAULT_MAX_MEMORY_BYTES)
            .map_err(|e| LuaEngineError::Init(e.to_string()))?;
        let counter = Arc::new(AtomicUsize::new(0));
        let limit = max_instructions.max(INSTRUCTION_STEP as usize);
        let hook_counter = Arc::clone(&counter);
        lua.set_global_hook(
            HookTriggers::new().every_nth_instruction(INSTRUCTION_STEP),
            move |_lua, _debug| {
                let used = hook_counter.fetch_add(INSTRUCTION_STEP as usize, Ordering::Relaxed)
                    + INSTRUCTION_STEP as usize;
                if used > limit {
                    return Err(MluaError::RuntimeError(format!(
                        "instruction quota exceeded: {limit}"
                    )));
                }
                Ok(VmState::Continue)
            },
        )
        .map_err(|e| LuaEngineError::Init(e.to_string()))?;

        harden_lua_sandbox(&lua).map_err(|e| LuaEngineError::Init(e.to_string()))?;

        let mut engine = Self {
            lua,
            counter,
            max_instructions: limit,
        };
        engine.reload_script(script)?;
        Ok(engine)
    }

    pub fn reload_script(&mut self, script: &str) -> Result<(), LuaEngineError> {
        // Compile syntax first without modifying the live `on_candidates` hook if syntax fails.
        let chunk = self
            .lua
            .load(script)
            .set_name("cnime_rules.lua")
            .set_mode(ChunkMode::Text)
            .into_function()
            .map_err(|e| self.map_error(e))?;
        let globals = self.lua.globals();
        let prev_hook: mlua::Value = globals
            .get("on_candidates")
            .map_err(|e| self.map_error(e))?;
        self.counter.store(0, Ordering::Relaxed);
        globals
            .set("on_candidates", mlua::Value::Nil)
            .map_err(|e| self.map_error(e))?;
        if let Err(err) = chunk.call::<()>(()) {
            let _ = globals.set("on_candidates", prev_hook);
            self.counter.store(0, Ordering::Relaxed);
            return Err(self.map_error(err));
        }
        Ok(())
    }

    pub fn apply_on_candidates(
        &self,
        ctx: &LuaInputContext,
        candidates: Vec<LuaCandidate>,
    ) -> Result<Vec<LuaCandidate>, LuaEngineError> {
        self.counter.store(0, Ordering::Relaxed);
        let globals = self.lua.globals();
        let Ok(hook) = globals.get::<Function>("on_candidates") else {
            return Ok(candidates);
        };

        let ctx_tbl = self
            .lua
            .create_table()
            .map_err(|e| self.map_error(e))?;
        ctx_tbl
            .set("raw_pinyin", ctx.raw_pinyin.as_str())
            .map_err(|e| self.map_error(e))?;
        ctx_tbl
            .set("context", ctx.context.as_str())
            .map_err(|e| self.map_error(e))?;
        ctx_tbl
            .set("unix_ts", ctx.unix_ts)
            .map_err(|e| self.map_error(e))?;
        ctx_tbl
            .set("date_iso", ctx.date_iso.as_str())
            .map_err(|e| self.map_error(e))?;
        ctx_tbl
            .set("time_hms", ctx.time_hms.as_str())
            .map_err(|e| self.map_error(e))?;
        ctx_tbl
            .set("uuid_v4", ctx.uuid_v4.as_str())
            .map_err(|e| self.map_error(e))?;

        let list_tbl = self
            .lua
            .create_table_with_capacity(candidates.len(), 0)
            .map_err(|e| self.map_error(e))?;
        for (idx, item) in candidates.iter().enumerate() {
            let row = self.lua.create_table().map_err(|e| self.map_error(e))?;
            row.set("text", item.text.as_str())
                .map_err(|e| self.map_error(e))?;
            if let Some(ann) = &item.annotation {
                row.set("annotation", ann.as_str())
                    .map_err(|e| self.map_error(e))?;
            }
            if let Some(tag) = &item.tag {
                row.set("tag", tag.as_str()).map_err(|e| self.map_error(e))?;
            }
            row.set("pin", item.pin).map_err(|e| self.map_error(e))?;
            list_tbl.set(idx + 1, row).map_err(|e| self.map_error(e))?;
        }

        let result_tbl: Table = hook
            .call((ctx_tbl, list_tbl))
            .map_err(|e| self.map_error(e))?;
        let cap = result_tbl.raw_len().min(MAX_LUA_OUTPUT_CANDIDATES);
        let mut out = Vec::with_capacity(cap);
        for entry in result_tbl
            .sequence_values::<Table>()
            .take(MAX_LUA_OUTPUT_CANDIDATES)
        {
            let row = entry.map_err(|e| self.map_error(e))?;
            let text: String = row.get("text").map_err(|e| self.map_error(e))?;
            if text.is_empty() {
                continue;
            }
            let annotation: Option<String> = row.get("annotation").ok();
            let tag: Option<String> = row.get("tag").ok();
            let pin: bool = row.get("pin").unwrap_or(false);
            out.push(LuaCandidate {
                text,
                annotation,
                tag,
                pin,
            });
        }
        Ok(out)
    }

    pub fn eval_sandbox_check(&self, expr: &str) -> Result<bool, LuaEngineError> {
        self.counter.store(0, Ordering::Relaxed);
        self.lua
            .load(expr)
            .set_mode(ChunkMode::Text)
            .eval::<bool>()
            .map_err(|e| self.map_error(e))
    }

    fn map_error(&self, err: MluaError) -> LuaEngineError {
        if matches!(err, MluaError::MemoryError(_)) {
            return LuaEngineError::MemoryExceeded {
                limit_bytes: DEFAULT_MAX_MEMORY_BYTES,
            };
        }
        let msg = err.to_string();
        if msg.contains("instruction quota exceeded") {
            LuaEngineError::QuotaExceeded {
                limit: self.max_instructions,
            }
        } else if msg.contains("not enough memory") || msg.contains("memory allocation") {
            LuaEngineError::MemoryExceeded {
                limit_bytes: DEFAULT_MAX_MEMORY_BYTES,
            }
        } else {
            LuaEngineError::Script(msg)
        }
    }
}

/// Returns `true` if `script` contains Unicode BiDi formatting controls or illegal control
/// characters (anything `char::is_control()` other than `\n`, `\r`, `\t`).
#[must_use]
pub fn contains_disallowed_script_chars(script: &str) -> bool {
    script.chars().any(|ch| {
        (ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
            || matches!(
                ch,
                '\u{061C}'
                    | '\u{200E}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
            )
    })
}

/// Validates an untrusted Lua proposal script: rejects empty text, Unicode BiDi/illegal control
/// characters, binary bytecode chunks, and syntax errors without executing top-level code.
pub fn validate_proposal_script(script: &str) -> Result<(), LuaEngineError> {
    if contains_disallowed_script_chars(script) {
        return Err(LuaEngineError::Script(
            "Lua script contains disallowed BiDi or control characters".to_owned(),
        ));
    }
    validate_syntax(script)
}

/// Validates Lua 5.4 syntax in an isolated sandboxed VM WITHOUT executing any top-level code.
/// Safe to run on untrusted remote Lua proposals before human review.
pub fn validate_syntax(script: &str) -> Result<(), LuaEngineError> {
    if script.trim().is_empty() {
        return Err(LuaEngineError::Script("Lua script must not be empty".to_owned()));
    }
    let lua = Lua::new_with(StdLib::NONE, LuaOptions::default())
        .map_err(|e| LuaEngineError::Init(e.to_string()))?;
    lua.set_memory_limit(DEFAULT_MAX_MEMORY_BYTES)
        .map_err(|e| LuaEngineError::Init(e.to_string()))?;
    let _ = lua
        .load(script)
        .set_name("cnime_rules.lua")
        .set_mode(ChunkMode::Text)
        .into_function()
        .map_err(|e| LuaEngineError::Script(e.to_string()))?;
    Ok(())
}

fn validate_lua_pattern(pattern: &str) -> Result<(), MluaError> {
    if pattern.len() > MAX_LUA_PATTERN_BYTES {
        return Err(MluaError::RuntimeError(format!(
            "lua pattern exceeds {MAX_LUA_PATTERN_BYTES} bytes"
        )));
    }
    let bytes = pattern.as_bytes();
    let mut i = 0;
    let mut in_class = false;
    let mut quantifiers = 0_usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            // Skip escaped character (or %bxy balanced pair).
            i += if i + 1 < bytes.len() && bytes[i + 1] == b'b' {
                4
            } else {
                2
            };
            continue;
        }
        if in_class {
            if b == b']' {
                in_class = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'[' => {
                in_class = true;
                // Leading ']' or '^]' inside a class is literal.
                if i + 1 < bytes.len() && bytes[i + 1] == b'^' {
                    i += 2;
                    if i < bytes.len() && bytes[i] == b']' {
                        i += 1;
                    }
                    continue;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b']' {
                    i += 2;
                    continue;
                }
            }
            b'*' | b'+' | b'-' => {
                quantifiers += 1;
                if quantifiers > MAX_LUA_PATTERN_QUANTIFIERS {
                    return Err(MluaError::RuntimeError(format!(
                        "lua pattern exceeds {MAX_LUA_PATTERN_QUANTIFIERS} quantifiers"
                    )));
                }
            }
            _ => {}
        }
        i += 1;
    }
    Ok(())
}

fn wrap_string_pattern_fn(
    lua: &Lua,
    string_tbl: &Table,
    name: &str,
    allow_plain_fourth_arg: bool,
) -> Result<(), MluaError> {
    let orig: Function = string_tbl.get(name)?;
    let wrapped = lua.create_function(move |_, args: mlua::MultiValue| {
        let mut iter = args.iter();
        let subject_len = match iter.next() {
            Some(mlua::Value::String(s)) => s.as_bytes().len(),
            _ => 0,
        };
        let pattern_val = iter.next();
        let _init = iter.next();
        let plain = allow_plain_fourth_arg
            && matches!(iter.next(), Some(mlua::Value::Boolean(true)));
        if plain {
            if subject_len > 4 * 1024 {
                return Err(MluaError::RuntimeError(
                    "lua string subject exceeds 4096 bytes".to_owned(),
                ));
            }
        } else {
            if subject_len > MAX_LUA_STRING_SUBJECT_BYTES {
                return Err(MluaError::RuntimeError(format!(
                    "lua pattern subject exceeds {MAX_LUA_STRING_SUBJECT_BYTES} bytes"
                )));
            }
            if let Some(mlua::Value::String(pat)) = pattern_val {
                let pat_str = pat.to_str().map_err(|_| {
                    MluaError::RuntimeError("lua pattern must be valid UTF-8".to_owned())
                })?;
                validate_lua_pattern(&pat_str)?;
            }
        }
        orig.call::<mlua::MultiValue>(args)
    })?;
    string_tbl.set(name, wrapped)
}

fn harden_lua_sandbox(lua: &Lua) -> Result<(), MluaError> {
    let globals = lua.globals();
    for name in ["pcall", "xpcall", "load", "loadstring", "dofile", "loadfile"] {
        globals.set(name, mlua::Value::Nil)?;
    }
    if let Ok(string_tbl) = globals.get::<Table>("string") {
        wrap_string_pattern_fn(lua, &string_tbl, "find", true)?;
        wrap_string_pattern_fn(lua, &string_tbl, "match", false)?;
        wrap_string_pattern_fn(lua, &string_tbl, "gsub", false)?;
        wrap_string_pattern_fn(lua, &string_tbl, "gmatch", false)?;
    }
    Ok(())
}

fn format_datetime_with_offset(unix_secs: u64, utc_offset_minutes: i32) -> (String, String) {
    let clamped_offset = i64::from(utc_offset_minutes.clamp(-14 * 60, 14 * 60));
    let local_secs = (unix_secs as i64).saturating_add(clamped_offset * 60);
    let days = local_secs.div_euclid(86_400);
    let rem = local_secs.rem_euclid(86_400);
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;

    // Howard Hinnant's civil-from-days algorithm in adjusted local offset.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);

    (
        format!("{year:04}-{m:02}-{d:02}"),
        format!("{hour:02}:{min:02}:{sec:02}"),
    )
}

#[must_use]
pub fn generate_uuid_v4() -> String {
    let mut b = [0_u8; 16];
    aws_rand::fill(&mut b).expect("aws-lc-rs RNG fill must succeed");
    b[6] = (b[6] & 0x0F) | 0x40;
    b[8] = (b[8] & 0x3F) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13],
        b[14], b[15]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_ctx(raw: &str) -> LuaInputContext {
        LuaInputContext {
            raw_pinyin: raw.to_owned(),
            context: String::new(),
            unix_ts: 1_796_256_000,
            date_iso: "2026-12-03".to_owned(),
            time_hms: "08:00:00".to_owned(),
            uuid_v4: "12345678-1234-4123-8123-1234567890ab".to_owned(),
        }
    }

    #[test]
    fn default_rules_inject_shortcuts_for_rq_ts_and_uuid() {
        let engine = LuaRuleEngine::with_default_rules().expect("init default lua");
        let base = vec![LuaCandidate {
            text: "日期".to_owned(),
            annotation: None,
            tag: None,
            pin: false,
        }];

        let out_rq = engine
            .apply_on_candidates(&sample_ctx("rq"), base.clone())
            .expect("apply rq");
        assert_eq!(out_rq[0].text, "2026-12-03");
        assert!(out_rq[0].pin);
        assert_eq!(out_rq[1].text, "日期");

        let out_ts = engine
            .apply_on_candidates(&sample_ctx("ts"), base.clone())
            .expect("apply ts");
        assert_eq!(out_ts[0].text, "1796256000");

        let out_uuid = engine
            .apply_on_candidates(&sample_ctx("uuid"), base)
            .expect("apply uuid");
        assert_eq!(out_uuid[0].text, "12345678-1234-4123-8123-1234567890ab");
    }

    #[test]
    fn reload_script_reorders_candidates_and_hot_swaps() {
        let mut engine = LuaRuleEngine::with_default_rules().expect("init");
        let custom = r#"
            function on_candidates(ctx, list)
                for i, c in ipairs(list) do
                    if c.text == "rust" then
                        table.remove(list, i)
                        table.insert(list, 1, c)
                        break
                    end
                end
                return list
            end
        "#;
        engine.reload_script(custom).expect("reload");
        let out = engine
            .apply_on_candidates(
                &sample_ctx("rust"),
                vec![
                    LuaCandidate {
                        text: "入仕".to_owned(),
                        annotation: None,
                        tag: None,
                        pin: false,
                    },
                    LuaCandidate {
                        text: "rust".to_owned(),
                        annotation: None,
                        tag: None,
                        pin: false,
                    },
                ],
            )
            .expect("apply");
        assert_eq!(out[0].text, "rust");
        assert_eq!(out[1].text, "入仕");
    }

    #[test]
    fn sandbox_blocks_os_io_and_package_and_enforces_instruction_quota() {
        let engine = LuaRuleEngine::new(DEFAULT_LUA_RULES, 10_000).expect("init");
        let isolated = engine
            .eval_sandbox_check("os == nil and io == nil and debug == nil and package == nil")
            .expect("sandbox check");
        assert!(isolated);

        let err = engine
            .apply_on_candidates(
                &sample_ctx("rq"),
                vec![LuaCandidate {
                    text: "a".to_owned(),
                    annotation: None,
                    tag: None,
                    pin: false,
                }],
            )
            .expect("default hook works");
        assert!(!err.is_empty());

        let mut loop_engine = LuaRuleEngine::new(
            "function on_candidates(ctx, list) while true do end end",
            5_000,
        )
        .expect("load loop script");
        let res = loop_engine.apply_on_candidates(&sample_ctx("test"), vec![]);
        assert!(matches!(res, Err(LuaEngineError::QuotaExceeded { .. })));

        // Verify engine recovers cleanly on subsequent reload.
        loop_engine
            .reload_script(DEFAULT_LUA_RULES)
            .expect("recover after quota error");
    }

    #[test]
    fn memory_limit_blocks_allocation_bomb_and_recovers() {
        let mut engine = LuaRuleEngine::new(
            "function on_candidates(ctx, list) local s = string.rep('x', 8 * 1024 * 1024) return list end",
            50_000,
        )
        .expect("load alloc script");
        let res = engine.apply_on_candidates(&sample_ctx("test"), vec![]);
        assert!(matches!(res, Err(LuaEngineError::MemoryExceeded { .. })));

        engine
            .reload_script(DEFAULT_LUA_RULES)
            .expect("recover after memory limit");
        let out = engine
            .apply_on_candidates(&sample_ctx("rq"), vec![])
            .expect("works after recovery");
        assert_eq!(out[0].text, "2026-12-03");
    }

    #[test]
    fn local_timezone_offset_and_csprng_uuid_v4_work() {
        // 2026-12-02T23:30:00Z = 1_796_254_200 -> in UTC+9 (+540m) it is 2026-12-03 08:30:00
        let (utc_date, utc_time) = format_datetime_with_offset(1_796_254_200, 0);
        assert_eq!(utc_date, "2026-12-02");
        assert_eq!(utc_time, "23:30:00");

        let (jst_date, jst_time) = format_datetime_with_offset(1_796_254_200, 540);
        assert_eq!(jst_date, "2026-12-03");
        assert_eq!(jst_time, "08:30:00");

        let u1 = generate_uuid_v4();
        let u2 = generate_uuid_v4();
        assert_ne!(u1, u2);
        assert_eq!(u1.len(), 36);
        assert_eq!(u1.as_bytes()[14] as char, '4');
        assert!(matches!(u1.as_bytes()[19] as char, '8' | '9' | 'a' | 'b'));
    }

    #[test]
    fn sparse_table_and_pattern_backtracking_and_pcall_are_blocked() {
        let sparse_script = r#"
            function on_candidates(ctx, list)
                local t = {}
                for i = 0, 30 do
                    t[2^i] = { text = "a" }
                end
                return t
            end
        "#;
        let engine = LuaRuleEngine::new(sparse_script, 10_000).expect("load sparse script");
        let out = engine
            .apply_on_candidates(&sample_ctx("test"), vec![])
            .expect("sparse table does not OOM");
        assert_eq!(out.len(), 2);

        let huge_sparse = r#"
            function on_candidates(ctx, list)
                local t = {}
                for i = 0, 59 do
                    t[2^i] = { text = "a" }
                end
                return t
            end
        "#;
        let engine_huge = LuaRuleEngine::new(huge_sparse, 10_000).expect("load huge sparse");
        let out_huge = engine_huge
            .apply_on_candidates(&sample_ctx("test"), vec![])
            .expect("huge sparse table does not panic with capacity overflow");
        assert_eq!(out_huge.len(), 2);

        let backtrack_script = r#"
            function on_candidates(ctx, list)
                local _ = ("a"):rep(40):match(("a*"):rep(12) .. "b")
                return list
            end
        "#;
        let engine_bt = LuaRuleEngine::new(backtrack_script, 10_000).expect("load bt");
        assert!(matches!(
            engine_bt.apply_on_candidates(&sample_ctx("test"), vec![]),
            Err(LuaEngineError::Script(_))
        ));

        let pcall_hidden = engine
            .eval_sandbox_check("pcall == nil and xpcall == nil and load == nil")
            .expect("check globals");
        assert!(pcall_hidden);
    }

    #[test]
    fn text_mode_blocks_lua_bytecode_and_proposal_validator_blocks_bidi_and_controls() {
        // Lua 5.4 binary chunk header `\x1bLua` must be rejected by ChunkMode::Text.
        let bytecode = "\x1bLuaT\0\x19\r\n\x1a\n";
        assert!(LuaRuleEngine::new(bytecode, 5_000).is_err());
        assert!(validate_syntax(bytecode).is_err());
        assert!(validate_proposal_script(bytecode).is_err());
        // Real dumped bytecode chunk passed to `ChunkMode::Text` must also be rejected.
        let lua = Lua::new_with(StdLib::NONE, LuaOptions::default()).unwrap();
        let dumped = lua
            .load("return true")
            .set_mode(ChunkMode::Text)
            .into_function()
            .unwrap()
            .dump(false);
        assert!(lua.load(&dumped).set_mode(ChunkMode::Text).into_function().is_err());

        // Disallowed BiDi and control chars must be rejected; normal tabs/newlines allowed.
        assert!(validate_proposal_script("function f()\n\treturn 1\r\nend").is_ok());
        assert!(validate_proposal_script("function f() return '\u{202E}evil' end").is_err());
        assert!(validate_proposal_script("function f() return '\u{2066}x' end").is_err());
        assert!(validate_proposal_script("function f() return '\u{200F}x' end").is_err());
        assert!(validate_proposal_script("function f() return '\u{061C}x' end").is_err());
        assert!(validate_proposal_script("function f() return '\x07' end").is_err());
        assert!(validate_proposal_script("function f() return '\0' end").is_err());
    }
}
