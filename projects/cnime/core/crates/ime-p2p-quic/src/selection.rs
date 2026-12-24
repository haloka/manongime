#![forbid(unsafe_code)]

use std::collections::HashSet;

pub const FAST_TIER_THRESHOLD_MS: u32 = 35;
pub const COLLAB_TIER_THRESHOLD_MS: u32 = 120;
pub const BATTERY_PENALTY_MS: u32 = 15;
pub const NO_NEURAL_PENALTY_MS: u32 = 40;
pub const FAST_LAN_SHORTCIRCUIT_MS: u32 = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComputePeerProbe {
    pub device_id: [u8; 16],
    pub quic_rtt_ms: u32,
    pub infer_benchmark_ms: u32,
    pub on_ac_power: bool,
    pub has_neural: bool,
}

impl ComputePeerProbe {
    #[must_use]
    pub const fn effective_ms(&self) -> u32 {
        self.quic_rtt_ms
            .saturating_add(self.infer_benchmark_ms)
            .saturating_add(if self.on_ac_power { 0 } else { BATTERY_PENALTY_MS })
            .saturating_add(if self.has_neural { 0 } else { NO_NEURAL_PENALTY_MS })
    }
}

#[must_use]
pub fn select_best_compute_peer(peers: &[ComputePeerProbe]) -> Option<[u8; 16]> {
    peers
        .iter()
        .filter(|p| p.effective_ms() <= COLLAB_TIER_THRESHOLD_MS)
        .min_by_key(|p| (p.effective_ms(), p.quic_rtt_ms))
        .map(|p| p.device_id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FusionTier {
    FastReplace,
    CollabLockedFirst,
    FallbackLocalOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FusionOutcome {
    pub tier: FusionTier,
    pub candidates: Vec<String>,
}

/// Fuses local stage-1 candidates with remote PC candidates using three latency-tiered rules:
/// - `<= 35 ms`: replace the full candidate list directly.
/// - `35..=120 ms`: lock local #1 to prevent spacebar miscommits; insert remote #1 at index 1 if different.
/// - `> 120 ms` or stale `(context_epoch, generation)`: discard remote results.
#[must_use]
pub fn fuse_remote_candidates(
    local: &[String],
    remote: &[String],
    elapsed_ms: u32,
    current_epoch: u64,
    current_generation: u64,
    resp_epoch: u64,
    resp_generation: u64,
) -> FusionOutcome {
    if resp_epoch != current_epoch
        || resp_generation != current_generation
        || remote.is_empty()
        || elapsed_ms > COLLAB_TIER_THRESHOLD_MS
    {
        return FusionOutcome {
            tier: FusionTier::FallbackLocalOnly,
            candidates: local.to_vec(),
        };
    }

    if elapsed_ms <= FAST_TIER_THRESHOLD_MS {
        return FusionOutcome {
            tier: FusionTier::FastReplace,
            candidates: remote.to_vec(),
        };
    }

    if local.is_empty() {
        return FusionOutcome {
            tier: FusionTier::CollabLockedFirst,
            candidates: remote.to_vec(),
        };
    }

    let mut out = Vec::with_capacity(local.len().max(remote.len()));
    let mut seen = HashSet::new();
    let local_first = &local[0];
    out.push(local_first.clone());
    seen.insert(local_first.as_str());

    for cand in remote {
        if seen.insert(cand.as_str()) {
            out.push(cand.clone());
        }
    }
    for cand in &local[1..] {
        if seen.insert(cand.as_str()) {
            out.push(cand.clone());
        }
    }

    FusionOutcome {
        tier: FusionTier::CollabLockedFirst,
        candidates: out,
    }
}

/// Stable variant of [`fuse_remote_candidates`] that prevents 35 ms threshold flipping and
/// candidate-tail shuffling. When `allow_top1_replace` is `false`, `local[0]` is always locked;
/// if `remote[0] != local[0]`, `remote[0]` is gently inserted at index 1 while preserving the
/// relative order of `local[1..]`.
#[must_use]
pub fn fuse_remote_candidates_stable(
    local: &[String],
    remote: &[String],
    elapsed_ms: u32,
    current_epoch: u64,
    current_generation: u64,
    resp_epoch: u64,
    resp_generation: u64,
    allow_top1_replace: bool,
) -> FusionOutcome {
    if resp_epoch != current_epoch
        || resp_generation != current_generation
        || remote.is_empty()
        || elapsed_ms > COLLAB_TIER_THRESHOLD_MS
    {
        return FusionOutcome {
            tier: FusionTier::FallbackLocalOnly,
            candidates: local.to_vec(),
        };
    }

    if allow_top1_replace && elapsed_ms <= FAST_TIER_THRESHOLD_MS {
        return FusionOutcome {
            tier: FusionTier::FastReplace,
            candidates: remote.to_vec(),
        };
    }

    if local.is_empty() {
        return FusionOutcome {
            tier: FusionTier::CollabLockedFirst,
            candidates: remote.to_vec(),
        };
    }

    let mut out = Vec::with_capacity(local.len() + 1);
    let mut seen = HashSet::with_capacity(local.len() + 1);
    let local_first = &local[0];
    out.push(local_first.clone());
    seen.insert(local_first.as_str());

    if let Some(remote_first) = remote.first() {
        if seen.insert(remote_first.as_str()) {
            out.push(remote_first.clone());
        }
    }
    for cand in &local[1..] {
        if seen.insert(cand.as_str()) {
            out.push(cand.clone());
        }
    }
    for cand in remote.iter().skip(1) {
        if seen.insert(cand.as_str()) {
            out.push(cand.clone());
        }
    }

    FusionOutcome {
        tier: FusionTier::CollabLockedFirst,
        candidates: out,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_fusion_locks_top1_and_preserves_tail_order() {
        let local = vec![
            "本地一".to_owned(),
            "本地二".to_owned(),
            "本地三".to_owned(),
            "本地四".to_owned(),
        ];
        let remote = vec![
            "远端首选".to_owned(),
            "本地四".to_owned(),
            "本地二".to_owned(),
            "本地三".to_owned(),
        ];

        for elapsed in [10_u32, 35, 36, 90, 120] {
            let outcome = fuse_remote_candidates_stable(&local, &remote, elapsed, 7, 9, 7, 9, false);
            assert_eq!(outcome.tier, FusionTier::CollabLockedFirst);
            assert_eq!(
                outcome.candidates,
                vec!["本地一", "远端首选", "本地二", "本地三", "本地四"],
                "elapsed={elapsed}ms"
            );
        }

        // Same Top-1 from remote keeps exact local order without shuffling tail.
        let same_top = vec![
            "本地一".to_owned(),
            "本地四".to_owned(),
            "本地三".to_owned(),
            "本地二".to_owned(),
        ];
        let outcome_same = fuse_remote_candidates_stable(&local, &same_top, 20, 7, 9, 7, 9, false);
        assert_eq!(outcome_same.tier, FusionTier::CollabLockedFirst);
        assert_eq!(outcome_same.candidates, local);

        // Exceeding 120 ms or stale epoch/generation falls back to local.
        let slow = fuse_remote_candidates_stable(&local, &remote, 121, 7, 9, 7, 9, false);
        assert_eq!(slow.tier, FusionTier::FallbackLocalOnly);
        assert_eq!(slow.candidates, local);

        let stale_epoch = fuse_remote_candidates_stable(&local, &remote, 15, 8, 9, 7, 9, false);
        assert_eq!(stale_epoch.tier, FusionTier::FallbackLocalOnly);
        assert_eq!(stale_epoch.candidates, local);

        let stale_gen = fuse_remote_candidates_stable(&local, &remote, 15, 7, 10, 7, 9, false);
        assert_eq!(stale_gen.tier, FusionTier::FallbackLocalOnly);
        assert_eq!(stale_gen.candidates, local);

        // When explicitly allowed and <= 35 ms, FastReplace still works.
        let fast = fuse_remote_candidates_stable(&local, &remote, 20, 7, 9, 7, 9, true);
        assert_eq!(fast.tier, FusionTier::FastReplace);
        assert_eq!(fast.candidates, remote);
    }
}
