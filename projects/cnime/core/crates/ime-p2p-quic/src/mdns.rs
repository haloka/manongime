#![forbid(unsafe_code)]

use aws_lc_rs::constant_time::verify_slices_are_equal;
use aws_lc_rs::hmac::{HMAC_SHA384, Key, sign};

use crate::crypto::{MDNS_SECRET_BYTES, TrustedPeer, encode_hex};
use crate::protocol::CNIME_NET_PROTOCOL_VERSION;

pub const MDNS_SERVICE_TYPE: &str = "_manongime._udp.local.";
pub const MDNS_ROTATION_SECS: u64 = 900;
pub const MDNS_TXT_VERSION_VALUE: &str = "3";
pub const MDNS_TXT_PV_VALUE: &str = "2";
const MDNS_DOMAIN_LABEL_V3: &[u8] = b"cnime-mdns-v3";

/// Validates that an incoming mDNS TXT record carries exact `v=3` and `pv=2`.
/// Mismatched records are silently ignored without persisting any state.
#[must_use]
pub fn is_compatible_mdns_txt(v: Option<&str>, pv: Option<&str>) -> bool {
    v.map(str::trim) == Some(MDNS_TXT_VERSION_VALUE) && pv.map(str::trim) == Some(MDNS_TXT_PV_VALUE)
}

/// Computes a 16-hex-char (64-bit) rotating anonymous tag derived from a private 32-byte
/// `mdns_secret` shared only with paired peers and bound to `CNIME_NET_PROTOCOL_VERSION` (2):
/// `Truncate8(HMAC-SHA-384(secret, "cnime-mdns-v3" || u16_be(2) || u64_be(unix_secs / 900)))`.
#[must_use]
pub fn compute_mdns_tag16_from_secret(
    secret: &[u8; MDNS_SECRET_BYTES],
    unix_secs: u64,
) -> String {
    compute_mdns_tag16_secret_for_slot(secret, unix_secs / MDNS_ROTATION_SECS)
}

#[must_use]
fn compute_mdns_tag16_secret_for_slot(secret: &[u8; MDNS_SECRET_BYTES], slot: u64) -> String {
    let key = Key::new(HMAC_SHA384, secret);
    let mut msg = Vec::with_capacity(MDNS_DOMAIN_LABEL_V3.len() + 2 + 8);
    msg.extend_from_slice(MDNS_DOMAIN_LABEL_V3);
    msg.extend_from_slice(&CNIME_NET_PROTOCOL_VERSION.to_be_bytes());
    msg.extend_from_slice(&slot.to_be_bytes());
    let tag = sign(&key, &msg);
    encode_hex(&tag.as_ref()[..8])
}

/// Checks a received `tag16` against all v2 `trusted_peers` across `[slot - 1, slot, slot + 1]`
/// using constant-time equality strictly over `peer.mdns_secret` (zero `cnime-mdns-v2` legacy fallback).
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
        if peer.protocol_version != CNIME_NET_PROTOCOL_VERSION {
            continue;
        }
        let Some(secret) = peer.mdns_secret.as_ref() else {
            continue;
        };
        if slots.iter().any(|&slot| {
            let candidate = compute_mdns_tag16_secret_for_slot(secret, slot);
            verify_slices_are_equal(candidate.as_bytes(), norm_bytes).is_ok()
        }) {
            return Some(peer);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{MlDsa87Identity, PlatformKind};

    #[test]
    fn mdns_v3_tag_binds_protocol_version_and_drops_legacy_fallback() {
        let id = MlDsa87Identity::generate().unwrap();
        let secret = [0x33_u8; MDNS_SECRET_BYTES];
        let now = 1_798_516_800_u64;
        let tag = compute_mdns_tag16_from_secret(&secret, now);
        assert_eq!(tag.len(), 16);

        let v2_peer = TrustedPeer {
            device_id: [0x11; 16],
            device_name: "PC".to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            pubkey_sha384: id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: id.public_key_bytes().to_vec(),
            mdns_secret: Some(secret),
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        };
        let mut peer_no_secret = v2_peer.clone();
        peer_no_secret.mdns_secret = None;

        assert!(match_mdns_tag16(&tag, &[peer_no_secret], now).is_none());
        assert_eq!(
            match_mdns_tag16(&tag, std::slice::from_ref(&v2_peer), now),
            Some(&v2_peer)
        );
        assert_eq!(
            match_mdns_tag16(&tag, std::slice::from_ref(&v2_peer), now + MDNS_ROTATION_SECS),
            Some(&v2_peer)
        );
        assert!(match_mdns_tag16(&tag, &[v2_peer], now + MDNS_ROTATION_SECS * 2).is_none());

        assert!(is_compatible_mdns_txt(Some("3"), Some("2")));
        assert!(!is_compatible_mdns_txt(Some("3"), None));
        assert!(!is_compatible_mdns_txt(Some("3"), Some("99")));
        assert!(!is_compatible_mdns_txt(Some("2"), Some("2")));
    }
}
