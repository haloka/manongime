//! Platform-agnostic P2P host runtime: post-quantum QUIC server (`ML-DSA-87 + ML-KEM-1024`),
//! Hub Passport/signal-WS/L0-LAN runtime, E2E clipboard sync state, pairing QR renderer, and trait-injected OS probes.
#![forbid(unsafe_code)]

pub mod bridge;
pub mod clipboard;
pub mod credentials;
pub mod port_mapping;
pub mod probe;
pub mod qr;

pub use bridge::*;
pub use clipboard::*;
pub use credentials::*;
pub use port_mapping::*;
pub use probe::*;
pub use qr::*;

#[cfg(test)]
mod tests {
    use super::*;
    use ime_p2p_quic::{ClipboardSyncItemV1, PlatformKind};

    #[test]
    fn clipboard_sync_state_suppresses_remote_echo_and_clears_when_disabled() {
        let state = ClipboardSyncState::new(true);
        let item = ClipboardSyncItemV1::new(
            "msg-1".to_owned(),
            "dev-1".to_owned(),
            "MacBook".to_owned(),
            1234,
            "hello macos".to_owned(),
        )
        .unwrap();
        let sha = item.sha384_hex.clone();
        assert!(state.record_local_item(item));
        assert!(state.is_recent_duplicate(&sha));
        assert!(state.latest_within_ttl("other").is_some());
        assert!(state.latest_within_ttl(&sha).is_none());

        state.record_remote_written(sha.clone(), 42);
        assert!(state.is_remote_echo(42, None));
        assert!(state.is_remote_echo(0, Some(&sha)));

        state.set_enabled(false);
        assert!(state.latest_within_ttl("other").is_none());
    }

    #[test]
    fn clipboard_sync_state_sensitive_mode_tombstones_crlf_and_preserves_pre_password_item() {
        let state = ClipboardSyncState::new(true);
        let normal = ClipboardSyncItemV1::new(
            "msg-normal".to_owned(),
            "dev-1".to_owned(),
            "MacBook".to_owned(),
            1000,
            "normal-before-pw".to_owned(),
        )
        .unwrap();
        assert!(state.record_local_item(normal));

        state.set_sensitive_field_active(true);
        // Pull during sensitive mode returns None WITHOUT tombstoning the pre-password item.
        assert!(state.latest_within_ttl("other").is_none());

        let secret_crlf = ClipboardSyncItemV1::new(
            "msg-pw-crlf".to_owned(),
            "dev-1".to_owned(),
            "MacBook".to_owned(),
            1001,
            "s3cr3t\r\nline2".to_owned(),
        )
        .unwrap();
        assert!(!state.record_local_item(secret_crlf));

        // Exit sensitive mode: pre-password item is still pullable, while LF variant of tombstoned
        // secret remains permanently blocked!
        state.set_sensitive_field_active(false);
        assert_eq!(
            state.latest_within_ttl("other").map(|i| i.text.clone()),
            Some("normal-before-pw".to_owned())
        );

        let secret_lf = ClipboardSyncItemV1::new(
            "msg-pw-lf".to_owned(),
            "dev-1".to_owned(),
            "MacBook".to_owned(),
            1002,
            "s3cr3t\nline2".to_owned(),
        )
        .unwrap();
        assert!(!state.record_local_item(secret_lf));

        // Unconditional post-exit tombstone works even when sensitive_active is false.
        state.tombstone_sensitive_bytes(b"post-exit\r\nsecret");
        let delayed_lf = ClipboardSyncItemV1::new(
            "msg-delayed".to_owned(),
            "dev-1".to_owned(),
            "MacBook".to_owned(),
            1003,
            "post-exit\nsecret".to_owned(),
        )
        .unwrap();
        assert!(!state.record_local_item(delayed_lf));
    }

    #[test]
    fn pairing_qr_renders_valid_rgba_square() {
        let qr = render_pairing_qr_rgba("cnime://pair?v=2&id=test", 4, 2).unwrap();
        assert_eq!(qr.width, qr.height);
        assert!(qr.width > 16);
        assert_eq!(qr.rgba.len(), (qr.width * qr.height * 4) as usize);
        // Quiet-zone corner pixel must remain opaque white.
        assert_eq!(&qr.rgba[0..4], &[255, 255, 255, 255]);
    }

    #[test]
    fn default_system_probe_and_memory_credentials_work() {
        let probe = DefaultSystemProbe {
            platform: PlatformKind::MacOS,
            on_ac_power: false,
            utc_offset_minutes: 480,
        };
        assert_eq!(probe.platform_kind(), PlatformKind::MacOS);
        assert!(!probe.is_on_ac_power());
        assert_eq!(probe.local_utc_offset_minutes(), 480);

        let store = InMemoryCredentialsStore::default();
        let p = std::path::Path::new("mem-creds");
        let created = store.load_or_init(p).unwrap();
        let reloaded = store.load(p).unwrap().unwrap();
        assert_eq!(created.device_id, reloaded.device_id);
        assert_eq!(created.mldsa87_seed, reloaded.mldsa87_seed);
    }

    #[test]
    fn cloned_switch_shares_clipboard_sync_flag() {
        let dir = std::env::temp_dir().join(format!("cnime-p2p-switch-{}", std::process::id()));
        let switch = P2pSwitch::new(
            dir.clone(),
            "127.0.0.1:0".parse().unwrap(),
            P2pPlatformEnv::headless(PlatformKind::MacOS),
        );
        let cloned = switch.clone_control_handle();
        switch.apply_collaboration_config(false, true, false);
        assert!(cloned.clipboard_sync_enabled());
        cloned.apply_collaboration_config(false, false, false);
        assert!(!switch.clipboard_sync_enabled());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn callback_clipboard_adapter_records_remote_only_after_success() {
        use std::io;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let state = ClipboardSyncState::new(true);
        let should_fail = Arc::new(AtomicBool::new(true));
        let flag = Arc::clone(&should_fail);
        let adapter = CallbackClipboardAdapter::new(Arc::new(move |_| {
            if flag.load(Ordering::Acquire) {
                Err(io::Error::other("pasteboard busy"))
            } else {
                Ok(())
            }
        }));
        assert!(adapter.write_remote_text(&state, "hello", "abc").is_err());
        assert!(!state.is_remote_echo(0, Some("abc")));

        should_fail.store(false, Ordering::Release);
        assert!(adapter.write_remote_text(&state, "hello", "abc").is_ok());
        assert!(state.is_remote_echo(0, Some("abc")));
    }
}
