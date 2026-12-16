use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use ime_ipc_protocol::{
    DecodeCandidatePayload, DecodeResolutionKind, DecodeResponsePayload, DecodeStatus,
    MAX_DECODE_CANDIDATE_CHARS, MAX_DECODE_CANDIDATE_UTF8_BYTES, MAX_DECODE_CANDIDATES,
    MAX_DECODE_PINYIN_BYTES,
};
use ime_lexicon::stable_candidate_id;
use ime_lua::{LuaCandidate, LuaInputContext, LuaRuleEngine};

/// Optional host-side Lua rule extension loaded from `<config_dir>/rules.lua`.
pub struct HostLuaExtension {
    engine: Mutex<LuaRuleEngine>,
}

impl HostLuaExtension {
    pub fn load_if_present(dir: &Path) -> Option<Arc<Self>> {
        const MAX_LUA_FILE_BYTES: u64 = 64 * 1024;
        let path = dir.join("rules.lua");
        let meta = fs::metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > MAX_LUA_FILE_BYTES {
            return None;
        }
        let script = fs::read_to_string(&path).ok()?;
        let engine = LuaRuleEngine::new(&script, 50_000).ok()?;
        Some(Arc::new(Self {
            engine: Mutex::new(engine),
        }))
    }

    pub fn from_script(script: &str) -> Result<Arc<Self>, String> {
        let engine = LuaRuleEngine::new(script, 50_000).map_err(|e| e.to_string())?;
        Ok(Arc::new(Self {
            engine: Mutex::new(engine),
        }))
    }

    pub fn apply_to_decode_response(
        &self,
        raw_pinyin: &str,
        left_context: &str,
        resp: &mut DecodeResponsePayload,
    ) {
        if resp.status == DecodeStatus::GenerationUnavailable {
            return;
        }
        let Ok(guard) = self.engine.lock() else {
            return;
        };
        let input: Vec<LuaCandidate> = resp
            .candidates
            .iter()
            .map(|c| LuaCandidate {
                text: c.text.clone(),
                annotation: None,
                tag: None,
                pin: false,
            })
            .collect();
        let ctx = LuaInputContext::now(raw_pinyin, left_context);
        let Ok(out) = guard.apply_on_candidates(&ctx, input) else {
            return;
        };
        if out.is_empty() {
            return;
        }

        let upgrading_from_empty = resp.status == DecodeStatus::NoCandidates;
        let max_consumed = if upgrading_from_empty {
            u16::try_from(raw_pinyin.len().min(MAX_DECODE_PINYIN_BYTES))
                .unwrap_or(1)
                .max(1)
        } else {
            resp.consumed_input_bytes
                .clamp(1, MAX_DECODE_PINYIN_BYTES as u16)
        };

        let existing = resp.candidates.clone();
        let mut merged = Vec::with_capacity(out.len().min(MAX_DECODE_CANDIDATES));
        let mut seen_texts: HashSet<String> = HashSet::new();
        let mut seen_ids: HashSet<u64> = HashSet::new();

        for item in out {
            if merged.len() >= MAX_DECODE_CANDIDATES {
                break;
            }
            if item.text.is_empty()
                || item.text.chars().count() > MAX_DECODE_CANDIDATE_CHARS
                || item.text.len() > MAX_DECODE_CANDIDATE_UTF8_BYTES
                || !seen_texts.insert(item.text.clone())
            {
                continue;
            }
            if let Some(found) = existing.iter().find(|c| c.text == item.text) {
                let mut cand = found.clone();
                cand.consumed_input_bytes = cand.consumed_input_bytes.clamp(1, max_consumed);
                if cand.stable_id == 0 || !seen_ids.insert(cand.stable_id) {
                    let mut id = cand.stable_id.max(1);
                    while !seen_ids.insert(id) {
                        id = id.wrapping_add(1).max(1);
                    }
                    cand.stable_id = id;
                }
                merged.push(cand);
            } else {
                let mut id = stable_candidate_id(&item.text, raw_pinyin).max(1);
                while !seen_ids.insert(id) {
                    id = id.wrapping_add(1).max(1);
                }
                merged.push(DecodeCandidatePayload {
                    stable_id: id,
                    text: item.text,
                    score: 0.0,
                    base_rank: 0,
                    consumed_input_bytes: max_consumed,
                });
            }
        }
        if merged.is_empty() {
            return;
        }
        for (rank, cand) in merged.iter_mut().enumerate() {
            cand.base_rank = rank as u8;
        }

        let changed = merged.len() != existing.len()
            || merged
                .iter()
                .zip(&existing)
                .any(|(a, b)| a.stable_id != b.stable_id || a.text != b.text);
        if upgrading_from_empty {
            resp.status = DecodeStatus::Ready;
            resp.resolution = DecodeResolutionKind::Exact;
            resp.consumed_input_bytes = max_consumed;
            resp.rerank_preview = None;
        } else if changed {
            // Clear stale rerank_preview so primary_ranks indices stay valid under IPC encoding.
            resp.rerank_preview = None;
        }
        resp.candidates = merged;
    }
}
