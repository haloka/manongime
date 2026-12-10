#![forbid(unsafe_code)]

use aws_lc_rs::constant_time::verify_slices_are_equal;
use aws_lc_rs::hmac::{HMAC_SHA384, Key, sign};

use crate::crypto::{MDNS_SECRET_BYTES, MLDSA87_PUBKEY_BYTES, TrustedPeer, encode_hex};

pub const MDNS_SERVICE_TYPE: &str = "_manongime._udp.local.";
pub const MDNS_ROTATION_SECS: u64 = 900;
const MDNS_DOMAIN_LABEL_LEGACY: &[u8] = b"cnime-mdns-v2";
const MDNS_DOMAIN_LABEL_SECRET: &[u8] = b"cnime-mdns-v3";

/// Legacy rotating tag derived from `pc_pubkey[..32]` for backward compatibility with peers
/// paired prior to `mdns_secret` exchange.
#[must_use]
pub fn compute_mdns_tag16(pc_pubkey: &[u8; MLDSA87_PUBKEY_BYTES], unix_secs: u64) -> String {
    compute_mdns_tag16_legacy_for_slot(pc_pubkey, unix_secs / MDNS_ROTATION_SECS)
}

/// Computes a 16-hex-char (64-bit) rotating anonymous tag derived from a private 32-byte
/// `mdns_secret` shared only with paired peers (never exposed in TLS certificates).
#[must_use]
pub fn compute_mdns_tag16_from_secret(
    secret: &[u8; MDNS_SECRET_BYTES],
    unix_secs: u64,
) -> String {
    compute_mdns_tag16_secret_for_slot(secret, unix_secs / MDNS_ROTATION_SECS)
}

#[must_use]
fn compute_mdns_tag16_legacy_for_slot(
    pc_pubkey: &[u8; MLDSA87_PUBKEY_BYTES],
    slot: u64,
) -> String {
    let key = Key::new(HMAC_SHA384, &pc_pubkey[..32]);
    let mut msg = Vec::with_capacity(MDNS_DOMAIN_LABEL_LEGACY.len() + 8);
    msg.extend_from_slice(MDNS_DOMAIN_LABEL_LEGACY);
    msg.extend_from_slice(&slot.to_be_bytes());
    let tag = sign(&key, &msg);
    encode_hex(&tag.as_ref()[..8])
}

#[must_use]
fn compute_mdns_tag16_secret_for_slot(secret: &[u8; MDNS_SECRET_BYTES], slot: u64) -> String {
    let key = Key::new(HMAC_SHA384, secret);
    let mut msg = Vec::with_capacity(MDNS_DOMAIN_LABEL_SECRET.len() + 8);
    msg.extend_from_slice(MDNS_DOMAIN_LABEL_SECRET);
    msg.extend_from_slice(&slot.to_be_bytes());
    let tag = sign(&key, &msg);
    encode_hex(&tag.as_ref()[..8])
}

/// Checks a received `tag16` against all `trusted_peers` across `[slot - 1, slot, slot + 1]`
/// using constant-time equality. Prefers `peer.mdns_secret` when present and falls back to the
/// legacy pubkey tag only for legacy peers without `mdns_secret`.
#[must_use]
pub fn match_mdns_tag16<'a>(
    tag16: &str,
    trusted_peers: &'a [TrustedPeer],
    unix_secs: u64,
) -> Option<&'a TrustedPeer> {
    if tag16.len() != 16 || !tag16.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let normalized = tag16.to_ascii_lowercase();
    let norm_bytes = normalized.as_bytes();
    let now_slot = unix_secs / MDNS_ROTATION_SECS;
    let slots = [
        now_slot.saturating_sub(1),
        now_slot,
        now_slot.saturating_add(1),
    ];

    for peer in trusted_peers {
        if let Some(secret) = peer.mdns_secret.as_ref() {
            if slots.iter().any(|&slot| {
                let candidate = compute_mdns_tag16_secret_for_slot(secret, slot);
                verify_slices_are_equal(candidate.as_bytes(), norm_bytes).is_ok()
            }) {
                return Some(peer);
            }
            continue;
        }
        let Ok(pk) = <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(peer.mldsa87_pubkey.as_slice())
        else {
            continue;
        };
        if slots.iter().any(|&slot| {
            let candidate = compute_mdns_tag16_legacy_for_slot(&pk, slot);
            verify_slices_are_equal(candidate.as_bytes(), norm_bytes).is_ok()
        }) {
            return Some(peer);
        }
    }
    None
}
