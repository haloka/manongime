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
