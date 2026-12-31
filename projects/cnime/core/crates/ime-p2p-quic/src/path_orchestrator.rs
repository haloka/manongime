#![forbid(unsafe_code)]

//! Thin IME adapter delegating multi-path connection orchestration, `SAFE-001` strict disconnect
//! lifecycle gating, and Active-Active `0 ms` failover to `sdr-orchestrator` (`190 §5.1`, `§7 SDR-ADAPT-04`).

use std::collections::VecDeque;
use std::sync::Arc;

pub use sdr_orchestrator::{
    AA_CONSECUTIVE_SECONDARY_WINS_REQUIRED, AA_FAILSAFE_TIMEOUT_MS, AA_LONG_HAUL_MAX_RTT_MS,
    AA_LONG_HAUL_MAX_SPREAD_MS, AA_MAX_TRANSIT_AGE_MS, AA_PRIMARY_SILENCE_PROMOTE_MS,
    ActiveActiveDedupEngine, ActiveActiveOutcome, ActiveActivePacket, ActiveActiveSummary,
    CNUR_BIND_RETRANSMIT_OFFSETS_MS, ClipboardTombstoneGuard, ConnId, DIRECT_REPROBE_INITIAL_MS,
    DIRECT_REPROBE_MAX_MS, DRAIN_MAX_MS, HYSTERESIS_CONSECUTIVE_WINS, HYSTERESIS_LEAD_MS,
    HostLifecyclePolicy, HostPeerEpochAllocator, IDLE_BACKGROUND_CLOSE_MS, LifecycleMode,
    MAX_CONCURRENT_CANDIDATE_PROBES, MIN_RELAY_RENEW_INTERVAL_MS, MonoMs,
    PASSPORT_PRE_REFRESH_LEAD_MS, PROMOTE_ACK_TIMEOUT_MS, PathRedundancyMode,
    QUIC_HANDSHAKE_COLD_TIMEOUT_MS, QUIC_HANDSHAKE_RESUMED_TIMEOUT_MS,
    RENEW_FALLBACK_AT_REMAINING_MS, RENEW_LEAD_MS, RENEW_RETRY_AT_REMAINING_MS,
    RelayRenewTerminalError, SWITCH_COOLDOWN_MS, SensitiveFieldBehavior,
    StrictDisconnectLifecyclePolicy, TrafficClass, UDP_BLOCK_CACHE_TTL_MS,
    UDP_RELAY_BLOCK_FALLBACK_MS, classify_channel_traffic,
};

/// Transport path tier ordered by Valve GNS penalty weight (thin alias around `sdr_orchestrator::PathKind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PathKind {
    Lan,
    Overlay,
    Ipv6,
    Stun,
    UdpRelay,
    WssRelay,
}

impl PathKind {
    #[must_use]
    pub const fn to_sdr(self) -> sdr_orchestrator::PathKind {
        match self {
            Self::Lan => sdr_orchestrator::PathKind::Lan,
            Self::Overlay => sdr_orchestrator::PathKind::Overlay,
            Self::Ipv6 => sdr_orchestrator::PathKind::Ipv6,
            Self::Stun => sdr_orchestrator::PathKind::Stun,
            Self::UdpRelay => sdr_orchestrator::PathKind::UdpRelay,
            Self::WssRelay => sdr_orchestrator::PathKind::WssRelay,
        }
    }

    #[must_use]
    pub const fn from_sdr(kind: sdr_orchestrator::PathKind) -> Self {
        match kind {
            sdr_orchestrator::PathKind::Lan => Self::Lan,
            sdr_orchestrator::PathKind::Overlay => Self::Overlay,
            sdr_orchestrator::PathKind::Ipv6 => Self::Ipv6,
            sdr_orchestrator::PathKind::Stun => Self::Stun,
            sdr_orchestrator::PathKind::UdpRelay => Self::UdpRelay,
            sdr_orchestrator::PathKind::WssRelay => Self::WssRelay,
        }
    }

    #[must_use]
    pub const fn penalty_ms(self) -> u32 {
        self.to_sdr().penalty_ms()
    }

    #[must_use]
    pub const fn is_direct(self) -> bool {
        self.to_sdr().is_direct()
    }

    #[must_use]
    pub const fn is_relay(self) -> bool {
        self.to_sdr().is_relay()
    }

    /// Maps `PathKind` to cloud `/api/v1/ime/link-state` canonical channel labels (`BP-OBS-02`):
    /// both `:3478` CNUR v2 and `:3479` CNUR v3 map to `"UDP_RELAY"`.
    #[must_use]
    pub const fn channel_label(self) -> &'static str {
        match self {
            Self::Lan => "LAN",
            Self::Overlay => "OVERLAY",
            Self::Ipv6 => "IPv6",
            Self::Stun => "STUN",
            Self::UdpRelay => "UDP_RELAY",
            Self::WssRelay => "RELAY",
        }
    }
}

/// Metadata for a newly established mTLS-verified QUIC connection handed into the orchestrator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PathCandidate {
    pub conn_id: ConnId,
    pub kind: PathKind,
    pub initial_rtt_ms: u32,
}

/// Deterministic inputs accepted by [`ImePathOrchestrator::handle_input`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathInput {
    LifecycleChanged(LifecycleMode),
    NetworkChanged,
    CandidateConnected(PathCandidate),
    RttSample {
        conn_id: ConnId,
        rtt_ms: u32,
    },
    ConnectionClosed {
        conn_id: ConnId,
    },
    PromoteAck {
        conn_id: ConnId,
        promote_generation: u64,
        accepted: bool,
    },
    DirectProbeFailed,
    UdpRelayDialStarted,
    UdpRelayBlocked,
    DrainCompleted {
        conn_id: ConnId,
    },
    SyncInFlightChanged {
        in_flight: bool,
    },
    PrimarySilentBlackholeDetected,
    PeerRevoked {
        peer_fp_sha384: [u8; 48],
    },
    Tick,
}

/// Explicit I/O commands emitted by [`ImePathOrchestrator`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathOutput {
    CloseConnection {
        conn_id: ConnId,
        reason: &'static [u8],
    },
    StartDirectProbe {
        max_concurrent: usize,
    },
    StartRelayDial {
        prefer_udp: bool,
    },
    SendPathPromote {
        conn_id: ConnId,
        instance_nonce: [u8; 16],
        promote_generation: u64,
    },
    ActivatePrimary {
        conn_id: ConnId,
        kind: PathKind,
        promote_generation: u64,
    },
    ActivateSecondary {
        conn_id: ConnId,
        kind: PathKind,
    },
    BeginDrain {
        conn_id: ConnId,
        deadline_ms: MonoMs,
    },
    DestroyAllRelaySlots,
    PurgeVolatileBuffers,
    PurgePeerSessionTickets {
        peer_fp_sha384: [u8; 48],
    },
    StopAllProbes,
    StartSecondaryRelayRenewal,
}

/// Thin IME adapter around `sdr_orchestrator::PathOrchestrator` configured strictly with
/// `StrictDisconnectLifecyclePolicy` (`190 §5.1`, `§7 SDR-ADAPT-04`).
///
/// Key `SDR-ADAPT-04` guarantees:
/// 1. `SuspendedSensitive` unconditionally preempts regardless of `in_flight_background_guards`,
///    emitting `StopAllProbes`, `CloseConnection(b"idle")`, `DestroyAllRelaySlots`, and
///    `PurgeVolatileBuffers`;
/// 2. `IdleBackground` 15 s expiry closes all connections AND explicitly appends
///    `DestroyAllRelaySlots` once active connections drop to 0 so zero UDP keepalive timers remain;
/// 3. Ref-counted `acquire_background_guard()` / `release_background_guard()` prevents concurrent
///    background CRDT tasks from prematurely zeroing the guard count (`CL-P2-02`).
#[derive(Debug)]
pub struct ImePathOrchestrator {
    inner: sdr_orchestrator::PathOrchestrator,
    instance_nonce: [u8; 16],
    lifecycle: LifecycleMode,
    in_flight_background_guards: u32,
    primary_meta: Option<(ConnId, PathKind)>,
    secondary_meta: Option<(ConnId, PathKind)>,
    draining_ids: Vec<ConnId>,
    udp_relay_started_at_ms: Option<MonoMs>,
    udp_relay_blocked: bool,
    pending_outputs: VecDeque<PathOutput>,
}

/// Backward-compatible alias preserving `ime_p2p_quic::PathOrchestrator` across existing callers.
pub type PathOrchestrator = ImePathOrchestrator;

impl ImePathOrchestrator {
    /// Creates an orchestrator bound to `instance_nonce` with `StrictDisconnectLifecyclePolicy`.
    #[must_use]
    pub fn new(instance_nonce: [u8; 16]) -> Self {
        Self::new_for_peer([0_u8; 48], instance_nonce)
    }

    #[must_use]
    pub fn new_for_peer(peer_fp_sha384: [u8; 48], instance_nonce: [u8; 16]) -> Self {
        let inner = sdr_orchestrator::PathOrchestrator::new(
            peer_fp_sha384,
            instance_nonce,
            Arc::new(StrictDisconnectLifecyclePolicy),
        );
        Self {
            inner,
            instance_nonce,
            lifecycle: LifecycleMode::Active,
            in_flight_background_guards: 0,
            primary_meta: None,
            secondary_meta: None,
            draining_ids: Vec::new(),
            udp_relay_started_at_ms: None,
            udp_relay_blocked: false,
            pending_outputs: VecDeque::new(),
        }
    }

    #[must_use]
    pub const fn instance_nonce(&self) -> [u8; 16] {
        self.instance_nonce
    }

    #[must_use]
    pub const fn lifecycle(&self) -> LifecycleMode {
        self.lifecycle
    }

    #[must_use]
    pub const fn in_flight_background_guards(&self) -> u32 {
        self.in_flight_background_guards
    }

    pub fn set_redundancy_mode(&mut self, mode: PathRedundancyMode) {
        self.inner.set_redundancy_mode(mode);
    }

    #[must_use]
    pub fn active_primary(&self) -> Option<(ConnId, PathKind, u32)> {
        let pid = self.inner.promoted_conn_id()?;
        let kind = self
            .primary_meta
            .filter(|(id, _)| *id == pid)
            .map_or(PathKind::Lan, |(_, k)| k);
        Some((pid, kind, 0))
    }

    #[must_use]
    pub fn active_secondary(&self) -> Option<(ConnId, PathKind)> {
        let sid = self.inner.secondary_active_conn_id()?;
        let kind = self
            .secondary_meta
            .filter(|(id, _)| *id == sid)
            .map_or(PathKind::UdpRelay, |(_, k)| k);
        Some((sid, kind))
    }

    #[must_use]
    pub fn low_latency_conn_ids(&self) -> Vec<ConnId> {
        self.inner.low_latency_tx_conns()
    }

    #[must_use]
    pub fn draining_count(&self) -> usize {
        self.draining_ids.len()
    }

    #[must_use]
    pub fn next_deadline_ms(&self) -> Option<MonoMs> {
        if self.lifecycle == LifecycleMode::Active
            && let Some(started) = self.udp_relay_started_at_ms
        {
            return Some(started.saturating_add(UDP_RELAY_BLOCK_FALLBACK_MS));
        }
        None
    }

    /// Ref-counted background guard acquisition (`+1`).
    pub fn acquire_background_guard(&mut self, now_ms: MonoMs) -> u32 {
        self.in_flight_background_guards = self.in_flight_background_guards.saturating_add(1);
        self.inner.handle_input(
            now_ms,
            sdr_orchestrator::PathInput::BackgroundGuardsChanged {
                in_flight_background_guards: self.in_flight_background_guards,
            },
        );
        self.drain_sdr_outputs();
        self.in_flight_background_guards
    }

    /// Ref-counted background guard release (`-1`, saturating at 0).
    pub fn release_background_guard(&mut self, now_ms: MonoMs) -> u32 {
        self.in_flight_background_guards = self.in_flight_background_guards.saturating_sub(1);
        self.inner.handle_input(
            now_ms,
            sdr_orchestrator::PathInput::BackgroundGuardsChanged {
                in_flight_background_guards: self.in_flight_background_guards,
            },
        );
        if self.in_flight_background_guards == 0 && self.lifecycle == LifecycleMode::IdleBackground {
            self.inner
                .handle_input(now_ms, sdr_orchestrator::PathInput::Tick);
        }
        self.drain_sdr_outputs();
        self.in_flight_background_guards
    }

    /// Registers an externally promoted primary connection (e.g. cold-start winner) so
    /// `active_primary()`, `IdleBackground` 15 s cutoff, and `SuspendedSensitive` preemption track it.
    pub fn sync_promoted_primary(
        &mut self,
        now_ms: MonoMs,
        cand: PathCandidate,
        promote_generation: u64,
        _drain_previous: bool,
    ) {
        if self.lifecycle != LifecycleMode::Active {
            self.pending_outputs.push_back(PathOutput::CloseConnection {
                conn_id: cand.conn_id,
                reason: b"idle",
            });
            return;
        }
        let had_prev = self.inner.promoted_conn_id();
        if let Some(prev_id) = had_prev
            && prev_id != cand.conn_id
        {
            self.inner.handle_input(
                now_ms,
                sdr_orchestrator::PathInput::ConnectionClosed { conn_id: prev_id },
            );
            // Discard recovery probes from closing the superseded primary before installing new one.
            while self.inner.poll_output().is_some() {}
        }
        self.inner.handle_input(
            now_ms,
            sdr_orchestrator::PathInput::CandidateConnected(sdr_orchestrator::PathCandidate {
                conn_id: cand.conn_id,
                kind: cand.kind.to_sdr(),
                initial_rtt_ms: cand.initial_rtt_ms,
                leg_id: 0,
                is_renewal_replacement: false,
            }),
        );
        let mut emitted_gen = promote_generation.max(1);
        while let Some(out) = self.inner.poll_output() {
            if let sdr_orchestrator::PathOutput::SendPathPromote {
                conn_id,
                promote_generation: g,
                ..
            } = out
                && conn_id == cand.conn_id
            {
                emitted_gen = g;
            }
        }
        self.inner.handle_input(
            now_ms,
            sdr_orchestrator::PathInput::PromoteAck {
                conn_id: cand.conn_id,
                promote_generation: emitted_gen,
                accepted: true,
            },
        );
        self.primary_meta = Some((cand.conn_id, cand.kind));
        while let Some(out) = self.inner.poll_output() {
            if let sdr_orchestrator::PathOutput::CloseConnection { conn_id, reason } = out {
                self.pending_outputs
                    .push_back(PathOutput::CloseConnection { conn_id, reason });
            }
        }
        if cand.kind.is_direct() || cand.kind == PathKind::UdpRelay {
            self.udp_relay_started_at_ms = None;
        }
    }

    /// Registers a live secondary hot-standby leg (e.g. `:3479` CNUR v3 relay alongside direct)
    /// under `ActiveActiveDuplicate` mode.
    pub fn register_secondary_leg(
        &mut self,
        now_ms: MonoMs,
        conn_id: ConnId,
        kind: PathKind,
        initial_rtt_ms: u32,
        hard_expire_in_ms: MonoMs,
    ) {
        self.inner.handle_input(
            now_ms,
            sdr_orchestrator::PathInput::SecondaryRelayReplacementConnected {
                conn_id,
                kind: kind.to_sdr(),
                initial_rtt_ms,
                hard_expire_in_ms,
            },
        );
        if self.inner.secondary_active_conn_id() == Some(conn_id) {
            self.secondary_meta = Some((conn_id, kind));
        }
        self.drain_sdr_outputs();
    }

    pub fn poll_output(&mut self) -> Option<PathOutput> {
        self.drain_sdr_outputs();
        self.pending_outputs.pop_front()
    }

    pub fn drain_outputs(&mut self) -> Vec<PathOutput> {
        self.drain_sdr_outputs();
        self.pending_outputs.drain(..).collect()
    }

    pub fn handle_input(&mut self, now_ms: MonoMs, input: PathInput) {
        match input {
            PathInput::LifecycleChanged(mode) => {
                self.lifecycle = mode;
                if mode != LifecycleMode::Active {
                    self.udp_relay_started_at_ms = None;
                }
                self.inner
                    .handle_input(now_ms, sdr_orchestrator::PathInput::LifecycleChanged(mode));
                self.drain_sdr_outputs();
            }
            PathInput::NetworkChanged => {
                self.udp_relay_started_at_ms = None;
                self.udp_relay_blocked = false;
                self.inner
                    .handle_input(now_ms, sdr_orchestrator::PathInput::NetworkChanged);
                self.drain_sdr_outputs();
            }
            PathInput::CandidateConnected(cand) => {
                if cand.kind.is_direct() || cand.kind == PathKind::UdpRelay {
                    self.udp_relay_started_at_ms = None;
                }
                self.inner.handle_input(
                    now_ms,
                    sdr_orchestrator::PathInput::CandidateConnected(
                        sdr_orchestrator::PathCandidate {
                            conn_id: cand.conn_id,
                            kind: cand.kind.to_sdr(),
                            initial_rtt_ms: cand.initial_rtt_ms,
                            leg_id: 0,
                            is_renewal_replacement: false,
                        },
                    ),
                );
                self.drain_sdr_outputs();
            }
            PathInput::RttSample { conn_id, rtt_ms } => {
                self.inner
                    .handle_input(now_ms, sdr_orchestrator::PathInput::RttSample { conn_id, rtt_ms });
                self.drain_sdr_outputs();
            }
            PathInput::ConnectionClosed { conn_id } => {
                self.inner.handle_input(
                    now_ms,
                    sdr_orchestrator::PathInput::ConnectionClosed { conn_id },
                );
                self.drain_sdr_outputs();
            }
            PathInput::PromoteAck {
                conn_id,
                promote_generation,
                accepted,
            } => {
                self.inner.handle_input(
                    now_ms,
                    sdr_orchestrator::PathInput::PromoteAck {
                        conn_id,
                        promote_generation,
                        accepted,
                    },
                );
                self.drain_sdr_outputs();
            }
            PathInput::DirectProbeFailed => {
                self.inner
                    .handle_input(now_ms, sdr_orchestrator::PathInput::DirectProbeFailed);
                self.drain_sdr_outputs();
            }
            PathInput::UdpRelayDialStarted => {
                if self.lifecycle == LifecycleMode::Active {
                    self.udp_relay_started_at_ms = Some(now_ms);
                }
            }
            PathInput::UdpRelayBlocked => {
                self.udp_relay_started_at_ms = None;
                self.udp_relay_blocked = true;
                if self.lifecycle == LifecycleMode::Active && self.inner.promoted_conn_id().is_none()
                {
                    self.pending_outputs
                        .push_back(PathOutput::StartRelayDial { prefer_udp: false });
                }
            }
            PathInput::DrainCompleted { conn_id } => {
                self.draining_ids.retain(|id| *id != conn_id);
                self.inner.handle_input(
                    now_ms,
                    sdr_orchestrator::PathInput::DrainCompleted { conn_id },
                );
                self.drain_sdr_outputs();
            }
            PathInput::SyncInFlightChanged { in_flight } => {
                if in_flight {
                    self.acquire_background_guard(now_ms);
                } else {
                    self.release_background_guard(now_ms);
                }
            }
            PathInput::PrimarySilentBlackholeDetected => {
                self.inner.handle_input(
                    now_ms,
                    sdr_orchestrator::PathInput::PrimarySilentBlackholeDetected,
                );
                self.drain_sdr_outputs();
            }
            PathInput::PeerRevoked { peer_fp_sha384 } => {
                self.udp_relay_started_at_ms = None;
                self.inner.handle_input(
                    now_ms,
                    sdr_orchestrator::PathInput::PeerRevoked { peer_fp_sha384 },
                );
                self.drain_sdr_outputs();
            }
            PathInput::Tick => {
                self.inner
                    .handle_input(now_ms, sdr_orchestrator::PathInput::Tick);
                self.drain_sdr_outputs();
                if self.lifecycle == LifecycleMode::Active
                    && let Some(started) = self.udp_relay_started_at_ms
                    && now_ms >= started.saturating_add(UDP_RELAY_BLOCK_FALLBACK_MS)
                {
                    self.udp_relay_started_at_ms = None;
                    self.udp_relay_blocked = true;
                    if self.inner.promoted_conn_id().is_none() {
                        self.pending_outputs
                            .push_back(PathOutput::StartRelayDial { prefer_udp: false });
                    }
                }
            }
        }
    }

    fn drain_sdr_outputs(&mut self) {
        let mut saw_idle_close = false;
        let mut saw_destroy_slots = false;
        while let Some(out) = self.inner.poll_output() {
            match out {
                sdr_orchestrator::PathOutput::CloseConnection { conn_id, reason } => {
                    if reason == b"idle" {
                        saw_idle_close = true;
                    }
                    if self.primary_meta.is_some_and(|(id, _)| id == conn_id) {
                        self.primary_meta = None;
                    }
                    if self.secondary_meta.is_some_and(|(id, _)| id == conn_id) {
                        self.secondary_meta = None;
                    }
                    self.draining_ids.retain(|id| *id != conn_id);
                    self.pending_outputs
                        .push_back(PathOutput::CloseConnection { conn_id, reason });
                }
                sdr_orchestrator::PathOutput::StartDirectProbe { max_concurrent } => {
                    self.pending_outputs
                        .push_back(PathOutput::StartDirectProbe { max_concurrent });
                }
                sdr_orchestrator::PathOutput::StartRelayDial { prefer_udp, .. } => {
                    let effective_udp = prefer_udp && !self.udp_relay_blocked;
                    self.pending_outputs.push_back(PathOutput::StartRelayDial {
                        prefer_udp: effective_udp,
                    });
                }
                sdr_orchestrator::PathOutput::SendPathPromote {
                    conn_id,
                    instance_nonce,
                    promote_generation,
                } => {
                    self.pending_outputs.push_back(PathOutput::SendPathPromote {
                        conn_id,
                        instance_nonce,
                        promote_generation,
                    });
                }
                sdr_orchestrator::PathOutput::ActivatePrimary {
                    conn_id,
                    kind,
                    promote_generation,
                } => {
                    let mapped = PathKind::from_sdr(kind);
                    self.primary_meta = Some((conn_id, mapped));
                    self.pending_outputs.push_back(PathOutput::ActivatePrimary {
                        conn_id,
                        kind: mapped,
                        promote_generation,
                    });
                }
                sdr_orchestrator::PathOutput::ActivateSecondary { conn_id, kind } => {
                    let mapped = PathKind::from_sdr(kind);
                    self.secondary_meta = Some((conn_id, mapped));
                    self.pending_outputs
                        .push_back(PathOutput::ActivateSecondary {
                            conn_id,
                            kind: mapped,
                        });
                }
                sdr_orchestrator::PathOutput::BeginDrain {
                    conn_id,
                    deadline_ms,
                } => {
                    if !self.draining_ids.contains(&conn_id) {
                        self.draining_ids.push(conn_id);
                    }
                    self.pending_outputs.push_back(PathOutput::BeginDrain {
                        conn_id,
                        deadline_ms,
                    });
                }
                sdr_orchestrator::PathOutput::DestroyAllRelaySlots => {
                    saw_destroy_slots = true;
                    self.pending_outputs
                        .push_back(PathOutput::DestroyAllRelaySlots);
                }
                sdr_orchestrator::PathOutput::PurgeVolatileBuffers => {
                    self.pending_outputs
                        .push_back(PathOutput::PurgeVolatileBuffers);
                }
                sdr_orchestrator::PathOutput::PurgePeerSessionTickets { peer_fp_sha384 } => {
                    self.pending_outputs
                        .push_back(PathOutput::PurgePeerSessionTickets { peer_fp_sha384 });
                }
                sdr_orchestrator::PathOutput::StopAllProbes => {
                    self.pending_outputs.push_back(PathOutput::StopAllProbes);
                }
                sdr_orchestrator::PathOutput::StartSecondaryRelayRenewal => {
                    self.pending_outputs
                        .push_back(PathOutput::StartSecondaryRelayRenewal);
                }
                sdr_orchestrator::PathOutput::StartRelayRenewal
                | sdr_orchestrator::PathOutput::RelayQuotaOrAuthTerminal { .. }
                | sdr_orchestrator::PathOutput::RefreshPassport { .. }
                | sdr_orchestrator::PathOutput::SetSideChannelSuppression { .. }
                | sdr_orchestrator::PathOutput::ForceReleaseAllHidOnRevoke => {}
            }
        }
        // `190 §5.1(2)` & `§7 SDR-ADAPT-04`: when `IdleBackground` 15 s expiry closes the last
        // active connection with `b"idle"`, explicitly emit `DestroyAllRelaySlots` so CNUR v2/v3
        // keepalive timers and SdrRelayMux slots are torn down completely.
        if self.lifecycle == LifecycleMode::IdleBackground
            && saw_idle_close
            && !saw_destroy_slots
            && self.inner.promoted_conn_id().is_none()
            && self.inner.secondary_active_conn_id().is_none()
        {
            self.udp_relay_started_at_ms = None;
            self.pending_outputs
                .push_back(PathOutput::DestroyAllRelaySlots);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_disconnect_preempts_background_guards_and_idle_background_destroys_relay_slots() {
        let mut orch = ImePathOrchestrator::new([0xAA; 16]);
        orch.sync_promoted_primary(
            1_000,
            PathCandidate {
                conn_id: 1,
                kind: PathKind::UdpRelay,
                initial_rtt_ms: 40,
            },
            1,
            false,
        );
        assert_eq!(orch.active_primary().map(|(id, k, _)| (id, k)), Some((1, PathKind::UdpRelay)));

        // Two concurrent CRDT background guards: releasing only one MUST keep idle close blocked.
        assert_eq!(orch.acquire_background_guard(2_000), 1);
        assert_eq!(orch.acquire_background_guard(2_100), 2);
        orch.handle_input(3_000, PathInput::LifecycleChanged(LifecycleMode::IdleBackground));
        let _ = orch.drain_outputs();
        orch.handle_input(20_000, PathInput::Tick);
        assert!(
            orch.drain_outputs()
                .iter()
                .all(|o| !matches!(o, PathOutput::CloseConnection { conn_id: 1, .. })),
            "must not idle-close while 2 background guards remain"
        );
        assert_eq!(orch.release_background_guard(20_100), 1);
        orch.handle_input(40_000, PathInput::Tick);
        assert!(
            orch.drain_outputs()
                .iter()
                .all(|o| !matches!(o, PathOutput::CloseConnection { conn_id: 1, .. })),
            "must not idle-close while 1 background guard remains"
        );

        // Releasing final guard -> idle close MUST emit BOTH CloseConnection(b"idle") AND DestroyAllRelaySlots!
        assert_eq!(orch.release_background_guard(40_100), 0);
        let outs = orch.drain_outputs();
        assert!(outs.contains(&PathOutput::CloseConnection {
            conn_id: 1,
            reason: b"idle",
        }));
        assert!(
            outs.contains(&PathOutput::DestroyAllRelaySlots),
            "SDR-ADAPT-04: IdleBackground 15s close must emit DestroyAllRelaySlots"
        );

        // Now test SuspendedSensitive preemption even with in_flight_background_guards > 0!
        orch.handle_input(50_000, PathInput::LifecycleChanged(LifecycleMode::Active));
        let _ = orch.drain_outputs();
        orch.sync_promoted_primary(
            50_100,
            PathCandidate {
                conn_id: 2,
                kind: PathKind::Lan,
                initial_rtt_ms: 5,
            },
            2,
            false,
        );
        assert_eq!(orch.acquire_background_guard(50_200), 1);
        orch.handle_input(
            50_300,
            PathInput::LifecycleChanged(LifecycleMode::SuspendedSensitive),
        );
        let sens_outs = orch.drain_outputs();
        assert!(sens_outs.contains(&PathOutput::StopAllProbes));
        assert!(sens_outs.contains(&PathOutput::CloseConnection {
            conn_id: 2,
            reason: b"idle",
        }));
        assert!(sens_outs.contains(&PathOutput::DestroyAllRelaySlots));
        assert!(sens_outs.contains(&PathOutput::PurgeVolatileBuffers));
        assert!(orch.active_primary().is_none());
    }
}
