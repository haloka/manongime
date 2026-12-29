use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::{Duration, Instant};

use ime_ipc_protocol::{ContextSnapshotPayload, ContextSnapshotSource, MAX_CONTEXT_SNAPSHOT_CHARS};

const IMMEDIATE_CONTEXT_CHARS: usize = 128;
const MAX_CONTEXT_SESSIONS: usize = 32;
const MAX_TOPIC_BUCKETS: usize = 32;
const MAX_TOPIC_FEATURES_PER_UPDATE: usize = 256;
const TOPIC_DECAY_PER_APPEND: f32 = 0.98;
const TOPIC_DECAY_ON_EMPTY_SEND: f32 = 0.85;

/// Humans pause to read replies, inspect logs, or think between messages: keep full semantic
/// carry-over for 3 minutes, then decay smoothly to 0.35 up to 10 minutes before expiring.
pub const RECENT_DIALOGUE_FULL_HOLD: Duration = Duration::from_secs(180);
pub const RECENT_DIALOGUE_MAX_TTL: Duration = Duration::from_secs(600);
const RECENT_DIALOGUE_MIN_DECAY_WEIGHT: f32 = 0.35;
const MAX_RECENT_CLAUSE_CHARS: usize = 32;
const MAX_SERVED_CANDIDATE_RING: usize = 256;

#[derive(Debug, Default)]
pub struct RecentDialogueMemory {
    last_clause: String,
    updated_at: Option<Instant>,
    served_candidates: VecDeque<(u64, String)>,
}

impl RecentDialogueMemory {
    pub fn observe_served_candidates(&mut self, candidates: &[(u64, String)]) {
        for (stable_id, text) in candidates.iter().take(16) {
            if !is_dialogue_carry_worthy(text) {
                continue;
            }
            if let Some(pos) = self
                .served_candidates
                .iter()
                .position(|(id, _)| *id == *stable_id)
            {
                self.served_candidates.remove(pos);
            }
            if self.served_candidates.len() >= MAX_SERVED_CANDIDATE_RING {
                self.served_candidates.pop_front();
            }
            self.served_candidates.push_back((*stable_id, text.clone()));
        }
    }

    pub fn record_document_snapshot(
        &mut self,
        source: ContextSnapshotSource,
        text: &str,
        now: Instant,
    ) {
        if source != ContextSnapshotSource::DocumentSnapshot {
            return;
        }
        let trimmed = text.trim_end();
        if trimmed.is_empty() || !is_dialogue_carry_worthy(trimmed) {
            return;
        }
        self.last_clause = tail_chars(trimmed, MAX_RECENT_CLAUSE_CHARS);
        self.updated_at = Some(now);
    }

    pub fn record_committed_candidate(&mut self, stable_id: u64, now: Instant) {
        let Some(text) = self
            .served_candidates
            .iter()
            .rev()
            .find(|(id, _)| *id == stable_id)
            .map(|(_, text)| text.as_str())
        else {
            return;
        };
        if !is_dialogue_carry_worthy(text) {
            return;
        }
        let expired = self
            .updated_at
            .is_none_or(|prev| now.saturating_duration_since(prev) > RECENT_DIALOGUE_MAX_TTL);
        if expired || self.last_clause.is_empty() {
            self.last_clause = tail_chars(text, MAX_RECENT_CLAUSE_CHARS);
        } else if !self.last_clause.ends_with(text) {
            let mut combined = String::with_capacity(self.last_clause.len() + text.len());
            combined.push_str(&self.last_clause);
            combined.push_str(text);
            self.last_clause = tail_chars(&combined, MAX_RECENT_CLAUSE_CHARS);
        }
        self.updated_at = Some(now);
    }

    pub fn active_carry(&self, now: Instant) -> Option<(String, f32)> {
        let updated_at = self.updated_at?;
        if self.last_clause.is_empty() {
            return None;
        }
        let elapsed = now.saturating_duration_since(updated_at);
        if elapsed > RECENT_DIALOGUE_MAX_TTL {
            return None;
        }
        let weight = if elapsed <= RECENT_DIALOGUE_FULL_HOLD {
            1.0
        } else {
            let decay_span =
                (RECENT_DIALOGUE_MAX_TTL - RECENT_DIALOGUE_FULL_HOLD).as_secs_f32().max(1.0);
            let progress = ((elapsed - RECENT_DIALOGUE_FULL_HOLD).as_secs_f32() / decay_span)
                .clamp(0.0, 1.0);
            let raw = 1.0 - progress * (1.0 - RECENT_DIALOGUE_MIN_DECAY_WEIGHT);
            ((raw * 20.0).round() / 20.0).clamp(RECENT_DIALOGUE_MIN_DECAY_WEIGHT, 1.0)
        };
        Some((self.last_clause.clone(), weight))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContextUpdateDisposition {
    Created,
    Appended { chars: usize },
    Refreshed,
    Reset,
    RetainedUnavailable,
    RetainedSensitive,
    UnavailableWithoutCache,
    IgnoredStale,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextSessionView {
    pub context_epoch: u64,
    pub content_epoch: u64,
    pub revision: u64,
    pub source: ContextSnapshotSource,
    pub recent_text: String,
    pub immediate_suffix: String,
    pub topic_sketch: Vec<(u64, f32)>,
    pub reset_count: u32,
}

#[derive(Debug)]
struct ContextSession {
    context_epoch: u64,
    content_epoch: u64,
    revision: u64,
    source: ContextSnapshotSource,
    recent_text: String,
    immediate_suffix: String,
    topic_sketch: BTreeMap<u64, f32>,
    reset_count: u32,
    last_access_tick: u64,
}

#[derive(Debug, Default)]
pub struct ContextSessionStore {
    sessions: BTreeMap<u64, ContextSession>,
    access_tick: u64,
}

impl ContextSessionStore {
    pub fn update(
        &mut self,
        context_id: u64,
        snapshot: &ContextSnapshotPayload,
    ) -> Result<ContextUpdateDisposition, &'static str> {
        if context_id == 0 {
            return Err("context snapshot requires a context id");
        }
        self.access_tick = self.access_tick.saturating_add(1);
        let access_tick = self.access_tick;

        if let Some(session) = self.sessions.get_mut(&context_id) {
            if snapshot.context_epoch < session.context_epoch
                || (snapshot.context_epoch == session.context_epoch
                    && snapshot.revision <= session.revision)
            {
                return Ok(ContextUpdateDisposition::IgnoredStale);
            }

            let crossed_epoch = snapshot.context_epoch > session.context_epoch;
            session.last_access_tick = access_tick;
            session.context_epoch = snapshot.context_epoch;
            session.revision = snapshot.revision;
            session.source = snapshot.source;

            // A transient TSF read failure is not evidence that the user's recent input stopped
            // being relevant. Keep the bounded text/topic cache and let later snapshots, decay,
            // and LRU eviction replace it naturally. `content_epoch` remains the epoch in which
            // the text was actually observed, so strong immediate-context rankers cannot treat an
            // older window's suffix as the current sentence after a focus/context transition.
            if snapshot.source == ContextSnapshotSource::Unavailable {
                if crossed_epoch {
                    decay_topic_sketch(&mut session.topic_sketch);
                    prune_topic_sketch(&mut session.topic_sketch);
                }
                return Ok(ContextUpdateDisposition::RetainedUnavailable);
            }

            // Sensitive fields may not consume or extend normal-field context, but entering one
            // is not a user request to erase ordinary input inertia. Retain the bounded cache
            // behind a base-only marker; decode hard-disables every enhancement while this marker
            // is current, and later ordinary snapshots resume natural replacement/decay.
            if snapshot.source == ContextSnapshotSource::SensitiveBaseOnly {
                return Ok(ContextUpdateDisposition::RetainedSensitive);
            }

            session.content_epoch = snapshot.context_epoch;

            if session.recent_text == snapshot.text {
                return Ok(ContextUpdateDisposition::Refreshed);
            }

            let old_chars = session.recent_text.chars().collect::<Vec<_>>();
            let new_chars = snapshot.text.chars().collect::<Vec<_>>();
            let overlap = suffix_prefix_overlap(&old_chars, &new_chars);
            let minimum_overlap = old_chars.len().min(8);
            let is_append =
                !old_chars.is_empty() && overlap >= minimum_overlap && overlap < new_chars.len();
            let disposition = if is_append {
                let appended = new_chars[overlap..].iter().collect::<String>();
                decay_topic_sketch(&mut session.topic_sketch);
                add_topic_features(&mut session.topic_sketch, &appended);
                ContextUpdateDisposition::Appended {
                    chars: new_chars.len().saturating_sub(overlap),
                }
            } else if new_chars.is_empty() && !old_chars.is_empty() {
                for weight in session.topic_sketch.values_mut() {
                    *weight *= TOPIC_DECAY_ON_EMPTY_SEND;
                }
                session.reset_count = session.reset_count.saturating_add(1);
                ContextUpdateDisposition::Reset
            } else {
                session.topic_sketch.clear();
                add_topic_features(&mut session.topic_sketch, &snapshot.text);
                session.reset_count = session.reset_count.saturating_add(1);
                ContextUpdateDisposition::Reset
            };
            session.recent_text = tail_chars(&snapshot.text, MAX_CONTEXT_SNAPSHOT_CHARS);
            session.immediate_suffix = tail_chars(&snapshot.text, IMMEDIATE_CONTEXT_CHARS);
            prune_topic_sketch(&mut session.topic_sketch);
            return Ok(disposition);
        }

        if snapshot.source == ContextSnapshotSource::Unavailable {
            return Ok(ContextUpdateDisposition::UnavailableWithoutCache);
        }

        if self.sessions.len() >= MAX_CONTEXT_SESSIONS {
            let evicted = self
                .sessions
                .iter()
                .min_by_key(|(_, session)| session.last_access_tick)
                .map(|(context_id, _)| *context_id);
            if let Some(evicted) = evicted {
                self.sessions.remove(&evicted);
            }
        }
        let mut topic_sketch = BTreeMap::new();
        let (recent_text, immediate_suffix) =
            if snapshot.source == ContextSnapshotSource::SensitiveBaseOnly {
                (String::new(), String::new())
            } else {
                add_topic_features(&mut topic_sketch, &snapshot.text);
                prune_topic_sketch(&mut topic_sketch);
                (
                    tail_chars(&snapshot.text, MAX_CONTEXT_SNAPSHOT_CHARS),
                    tail_chars(&snapshot.text, IMMEDIATE_CONTEXT_CHARS),
                )
            };
        self.sessions.insert(
            context_id,
            ContextSession {
                context_epoch: snapshot.context_epoch,
                content_epoch: snapshot.context_epoch,
                revision: snapshot.revision,
                source: snapshot.source,
                recent_text,
                immediate_suffix,
                topic_sketch,
                reset_count: 0,
                last_access_tick: access_tick,
            },
        );
        Ok(ContextUpdateDisposition::Created)
    }

    pub fn view(&self, context_id: u64) -> Option<ContextSessionView> {
        self.sessions.get(&context_id).map(|session| {
            let mut topic_sketch = session
                .topic_sketch
                .iter()
                .map(|(feature, weight)| (*feature, *weight))
                .collect::<Vec<_>>();
            topic_sketch.sort_by(|left, right| {
                right
                    .1
                    .partial_cmp(&left.1)
                    .unwrap_or(Ordering::Equal)
                    .then_with(|| left.0.cmp(&right.0))
            });
            ContextSessionView {
                context_epoch: session.context_epoch,
                content_epoch: session.content_epoch,
                revision: session.revision,
                source: session.source,
                recent_text: session.recent_text.clone(),
                immediate_suffix: session.immediate_suffix.clone(),
                topic_sketch,
                reset_count: session.reset_count,
            }
        })
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.sessions.len()
    }
}

fn suffix_prefix_overlap(old: &[char], new: &[char]) -> usize {
    let maximum = old.len().min(new.len());
    (0..=maximum)
        .rev()
        .find(|overlap| old[old.len() - *overlap..] == new[..*overlap])
        .unwrap_or(0)
}

fn tail_chars(text: &str, limit: usize) -> String {
    let chars = text.chars().collect::<Vec<_>>();
    chars[chars.len().saturating_sub(limit)..].iter().collect()
}

fn decay_topic_sketch(sketch: &mut BTreeMap<u64, f32>) {
    for weight in sketch.values_mut() {
        *weight *= TOPIC_DECAY_PER_APPEND;
    }
}

fn add_topic_features(sketch: &mut BTreeMap<u64, f32>, text: &str) {
    let mut emitted = 0_usize;
    let mut ascii_token = String::new();
    let mut cjk_run = Vec::new();

    let flush_ascii = |token: &mut String, sketch: &mut BTreeMap<u64, f32>, emitted: &mut usize| {
        if token.chars().count() >= 2 && *emitted < MAX_TOPIC_FEATURES_PER_UPDATE {
            add_hashed_feature(sketch, token.as_bytes());
            *emitted += 1;
        }
        token.clear();
    };
    let flush_cjk = |run: &mut Vec<char>, sketch: &mut BTreeMap<u64, f32>, emitted: &mut usize| {
        for width in [2_usize, 3] {
            if run.len() < width {
                continue;
            }
            for start in 0..=run.len() - width {
                if *emitted >= MAX_TOPIC_FEATURES_PER_UPDATE {
                    break;
                }
                let feature = run[start..start + width].iter().collect::<String>();
                add_hashed_feature(sketch, feature.as_bytes());
                *emitted += 1;
            }
        }
        run.clear();
    };

    for character in text.chars() {
        if character.is_ascii_alphanumeric() {
            flush_cjk(&mut cjk_run, sketch, &mut emitted);
            ascii_token.push(character.to_ascii_lowercase());
        } else if is_cjk(character) {
            flush_ascii(&mut ascii_token, sketch, &mut emitted);
            cjk_run.push(character);
        } else {
            flush_ascii(&mut ascii_token, sketch, &mut emitted);
            flush_cjk(&mut cjk_run, sketch, &mut emitted);
        }
        if emitted >= MAX_TOPIC_FEATURES_PER_UPDATE {
            break;
        }
    }
    flush_ascii(&mut ascii_token, sketch, &mut emitted);
    flush_cjk(&mut cjk_run, sketch, &mut emitted);
}

fn is_cjk(character: char) -> bool {
    matches!(character as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF)
}

fn is_dialogue_carry_worthy(text: &str) -> bool {
    if text.chars().any(is_cjk) {
        return true;
    }
    let trimmed = text.trim();
    if trimmed.len() < 3 || trimmed.len() > 24 || trimmed.chars().any(char::is_whitespace) {
        return false;
    }
    if matches!(
        trimmed,
        "400" | "401" | "403" | "404" | "500" | "502" | "503" | "504"
    ) {
        return true;
    }
    let mut bytes = trimmed.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
}

fn add_hashed_feature(sketch: &mut BTreeMap<u64, f32>, bytes: &[u8]) {
    let mut hash = 0xCBF2_9CE4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    *sketch.entry(hash).or_default() += 1.0;
}

fn prune_topic_sketch(sketch: &mut BTreeMap<u64, f32>) {
    if sketch.len() <= MAX_TOPIC_BUCKETS {
        return;
    }
    let mut ranked = sketch
        .iter()
        .map(|(feature, weight)| (*feature, *weight))
        .collect::<Vec<_>>();
    ranked.sort_by(|left, right| {
        right
            .1
            .partial_cmp(&left.1)
            .unwrap_or(Ordering::Equal)
            .then_with(|| left.0.cmp(&right.0))
    });
    let keep = ranked
        .into_iter()
        .take(MAX_TOPIC_BUCKETS)
        .map(|(feature, _)| feature)
        .collect::<BTreeSet<_>>();
    sketch.retain(|feature, _| keep.contains(feature));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(revision: u64, text: &str) -> ContextSnapshotPayload {
        ContextSnapshotPayload {
            context_epoch: 1,
            revision,
            source: ContextSnapshotSource::DocumentSnapshot,
            text: text.to_owned(),
        }
    }

    #[test]
    fn append_retains_topic_state_without_a_reset() {
        let mut store = ContextSessionStore::default();
        assert_eq!(
            store.update(9, &snapshot(1, "输入法需要理解文章上下文")),
            Ok(ContextUpdateDisposition::Created)
        );
        let before = store.view(9).expect("session exists");
        assert_eq!(
            store.update(9, &snapshot(2, "输入法需要理解文章上下文并优化候选排序")),
            Ok(ContextUpdateDisposition::Appended { chars: 7 })
        );
        let after = store.view(9).expect("session exists");
        assert_eq!(after.reset_count, 0);
        assert!(!before.topic_sketch.is_empty());
        assert!(!after.topic_sketch.is_empty());
    }

    #[test]
    fn caret_jump_resets_topic_but_same_text_only_refreshes() {
        let mut store = ContextSessionStore::default();
        store
            .update(7, &snapshot(1, "第一段讨论输入法候选排序"))
            .expect("create");
        assert_eq!(
            store.update(7, &snapshot(2, "完全不同的旧段落")),
            Ok(ContextUpdateDisposition::Reset)
        );
        assert_eq!(
            store.update(7, &snapshot(3, "完全不同的旧段落")),
            Ok(ContextUpdateDisposition::Refreshed)
        );
        assert_eq!(store.view(7).expect("session").reset_count, 1);
    }

    #[test]
    fn unavailable_retains_cached_input_until_natural_eviction() {
        let mut store = ContextSessionStore::default();
        for context_id in 1..=MAX_CONTEXT_SESSIONS as u64 + 1 {
            store
                .update(context_id, &snapshot(1, "文章上下文"))
                .expect("update");
        }
        assert_eq!(store.len(), MAX_CONTEXT_SESSIONS);
        let unavailable = ContextSnapshotPayload {
            context_epoch: 2,
            revision: 2,
            source: ContextSnapshotSource::Unavailable,
            text: String::new(),
        };
        assert_eq!(
            store.update(MAX_CONTEXT_SESSIONS as u64 + 1, &unavailable),
            Ok(ContextUpdateDisposition::RetainedUnavailable)
        );
        let retained = store
            .view(MAX_CONTEXT_SESSIONS as u64 + 1)
            .expect("cached input remains available as weak inertia");
        assert_eq!(retained.context_epoch, 2);
        assert_eq!(retained.content_epoch, 1);
        assert_eq!(retained.recent_text, "文章上下文");
        assert_eq!(retained.immediate_suffix, "文章上下文");
        assert_eq!(retained.source, ContextSnapshotSource::Unavailable);
        assert_eq!(store.len(), MAX_CONTEXT_SESSIONS);
    }

    #[test]
    fn unavailable_without_cached_input_does_not_create_an_empty_session() {
        let mut store = ContextSessionStore::default();
        let unavailable = ContextSnapshotPayload {
            context_epoch: 1,
            revision: 1,
            source: ContextSnapshotSource::Unavailable,
            text: String::new(),
        };
        assert_eq!(
            store.update(9, &unavailable),
            Ok(ContextUpdateDisposition::UnavailableWithoutCache)
        );
        assert!(store.view(9).is_none());
    }

    #[test]
    fn same_epoch_and_stale_unavailable_updates_never_erase_cached_input() {
        let mut store = ContextSessionStore::default();
        store.update(4, &snapshot(5, "这个选项")).expect("create");
        let unavailable = ContextSnapshotPayload {
            context_epoch: 1,
            revision: 6,
            source: ContextSnapshotSource::Unavailable,
            text: String::new(),
        };
        assert_eq!(
            store.update(4, &unavailable),
            Ok(ContextUpdateDisposition::RetainedUnavailable)
        );
        let retained = store.view(4).expect("cached input");
        assert_eq!(retained.content_epoch, 1);
        assert_eq!(retained.recent_text, "这个选项");

        let stale = ContextSnapshotPayload {
            revision: 4,
            ..unavailable
        };
        assert_eq!(
            store.update(4, &stale),
            Ok(ContextUpdateDisposition::IgnoredStale)
        );
        assert_eq!(store.view(4).expect("cached input").recent_text, "这个选项");
    }

    #[test]
    fn sensitive_base_only_hides_but_does_not_erase_normal_input_inertia() {
        let mut store = ContextSessionStore::default();
        store
            .update(5, &snapshot(1, "正常字段输入历史"))
            .expect("create");
        let sensitive = ContextSnapshotPayload {
            context_epoch: 2,
            revision: 2,
            source: ContextSnapshotSource::SensitiveBaseOnly,
            text: String::new(),
        };
        assert_eq!(
            store.update(5, &sensitive),
            Ok(ContextUpdateDisposition::RetainedSensitive)
        );

        let view = store
            .view(5)
            .expect("sensitive marker remains available to decode");
        assert_eq!(view.source, ContextSnapshotSource::SensitiveBaseOnly);
        assert_eq!(view.context_epoch, 2);
        assert_eq!(view.content_epoch, 1);
        assert_eq!(view.recent_text, "正常字段输入历史");
        assert_eq!(view.immediate_suffix, "正常字段输入历史");
        assert!(!view.topic_sketch.is_empty());
    }

    #[test]
    fn stale_revision_does_not_replace_newer_context() {
        let mut store = ContextSessionStore::default();
        store.update(3, &snapshot(5, "新内容")).expect("create");
        assert_eq!(
            store.update(3, &snapshot(4, "旧内容")),
            Ok(ContextUpdateDisposition::IgnoredStale)
        );
        assert_eq!(store.view(3).expect("session").recent_text, "新内容");
    }

    #[test]
    fn empty_snapshot_retains_topic_sketch_with_gentle_decay() {
        let mut store = ContextSessionStore::default();
        store
            .update(11, &snapshot(1, "刚改了下超时配置"))
            .expect("create");
        let before = store.view(11).expect("session").topic_sketch;
        assert!(!before.is_empty());
        assert_eq!(
            store.update(11, &snapshot(2, "")),
            Ok(ContextUpdateDisposition::Reset)
        );
        let after = store.view(11).expect("session");
        assert!(after.immediate_suffix.is_empty());
        assert_eq!(after.topic_sketch.len(), before.len());
    }

    #[test]
    fn recent_dialogue_memory_holds_across_empty_send_and_decays_gradually() {
        let mut mem = RecentDialogueMemory::default();
        let t0 = Instant::now();
        mem.record_document_snapshot(ContextSnapshotSource::DocumentSnapshot, "刚改了下超时配置", t0);
        // Clearing input after pressing Enter or switching away must not erase dialogue memory.
        mem.record_document_snapshot(ContextSnapshotSource::DocumentSnapshot, "", t0 + Duration::from_secs(5));
        mem.record_document_snapshot(ContextSnapshotSource::SensitiveBaseOnly, "密码123", t0 + Duration::from_secs(6));

        let (clause, w_hold) = mem.active_carry(t0 + Duration::from_secs(120)).expect("within 3m full hold");
        assert_eq!(clause, "刚改了下超时配置");
        assert!((w_hold - 1.0).abs() < 1e-5);

        let (_, w_mid) = mem.active_carry(t0 + Duration::from_secs(390)).expect("within 10m decay");
        assert!(w_mid > 0.35 && w_mid < 1.0);

        assert!(mem.active_carry(t0 + Duration::from_secs(601)).is_none());

        mem.observe_served_candidates(&[(42, "我们再试试".to_owned())]);
        mem.record_committed_candidate(42, t0 + Duration::from_secs(650));
        let (clause2, w2) = mem.active_carry(t0 + Duration::from_secs(660)).expect("commit refreshed");
        assert_eq!(clause2, "我们再试试");
        assert!((w2 - 1.0).abs() < 1e-5);
    }

    #[test]
    fn recent_dialogue_memory_carries_technical_tokens_and_http_errors_only() {
        let mut mem = RecentDialogueMemory::default();
        let t0 = Instant::now();
        mem.record_document_snapshot(ContextSnapshotSource::DocumentSnapshot, "502", t0);
        assert_eq!(mem.active_carry(t0).expect("502 carried").0, "502");

        mem.record_document_snapshot(ContextSnapshotSource::DocumentSnapshot, "Redis", t0);
        assert_eq!(mem.active_carry(t0).expect("Redis carried").0, "Redis");

        // Ordinary numbers like "12" must NOT overwrite technical carry across Enter.
        mem.record_document_snapshot(ContextSnapshotSource::DocumentSnapshot, "12", t0);
        assert_eq!(mem.active_carry(t0).expect("12 ignored").0, "Redis");
    }

    #[test]
    fn recent_dialogue_memory_quantizes_decay_weight_to_prevent_subsecond_jitter() {
        let mut mem = RecentDialogueMemory::default();
        let t0 = Instant::now();
        mem.record_document_snapshot(ContextSnapshotSource::DocumentSnapshot, "方案进度已更新", t0);
        let (_, w1) = mem
            .active_carry(t0 + Duration::from_secs(300))
            .expect("decay active");
        let (_, w2) = mem
            .active_carry(t0 + Duration::from_secs(300) + Duration::from_millis(250))
            .expect("decay active 250ms later");
        assert_eq!(w1, w2, "decay weight must stay stable across sub-second probes");
        let scaled = w1 * 20.0;
        assert!(
            (scaled - scaled.round()).abs() < 1e-5,
            "decay weight {w1} must be quantized to 0.05 increments"
        );
    }
}
