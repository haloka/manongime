use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use ime_ipc_protocol::{
    INPUT_CONFIG_FLAG_CHINESE_MODE, INPUT_CONFIG_FLAG_FULL_WIDTH_PUNCTUATION,
    INPUT_CONFIG_FLAG_SHIFT_TOGGLE, INPUT_CONFIG_SCHEMA_VERSION, InputConfigCommand,
    InputConfigField, InputConfigSnapshot,
};
use serde::{Deserialize, Serialize};
use windows::Win32::Storage::FileSystem::{REPLACEFILE_WRITE_THROUGH, ReplaceFileW};
use windows::core::PCWSTR;

const MAX_CONFIG_BYTES: usize = ime_preferences_windows::MAX_CONFIG_BYTES as usize;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PersistedInputConfig {
    schema_version: u16,
    revision: u64,
    chinese_mode: bool,
    full_width_punctuation: bool,
    shift_toggle: bool,
    #[serde(default)]
    traditional: bool,
    #[serde(default)]
    preferences: ime_preferences_windows::Preferences,
}

impl Default for PersistedInputConfig {
    fn default() -> Self {
        let snapshot = InputConfigSnapshot::default();
        Self::from_snapshot(snapshot)
    }
}

impl PersistedInputConfig {
    fn from_snapshot(snapshot: InputConfigSnapshot) -> Self {
        Self {
            schema_version: INPUT_CONFIG_SCHEMA_VERSION,
            revision: snapshot.revision,
            chinese_mode: snapshot.chinese_mode(),
            full_width_punctuation: snapshot.full_width_punctuation(),
            shift_toggle: snapshot.shift_toggle(),
            traditional: snapshot.traditional(),
            preferences: ime_preferences_windows::Preferences::default(),
        }
    }

    fn snapshot(&self) -> io::Result<InputConfigSnapshot> {
        if self.schema_version != INPUT_CONFIG_SCHEMA_VERSION || self.revision == 0 {
            return Err(invalid_data(
                "unsupported input configuration schema or revision",
            ));
        }
        let mut flags = 0;
        if self.chinese_mode {
            flags |= INPUT_CONFIG_FLAG_CHINESE_MODE;
        }
        if self.full_width_punctuation {
            flags |= INPUT_CONFIG_FLAG_FULL_WIDTH_PUNCTUATION;
        }
        if self.shift_toggle {
            flags |= INPUT_CONFIG_FLAG_SHIFT_TOGGLE;
        }
        if self.traditional {
            flags |= ime_ipc_protocol::INPUT_CONFIG_FLAG_TRADITIONAL;
        }
        let snapshot = InputConfigSnapshot {
            revision: self.revision,
            flags,
        };
        snapshot
            .validate()
            .map_err(|error| invalid_data(error.to_string()))?;
        Ok(snapshot)
    }
}

/// Host-owned, per-user input configuration. TIP processes receive snapshots over the control
/// pipe and never write this file directly.
pub struct InputConfigStore {
    path: PathBuf,
    config: PersistedInputConfig,
    recovered_corruption: bool,
    publish_runtime: bool,
    has_preferences: bool,
}

impl InputConfigStore {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let parent = path
            .parent()
            .ok_or_else(|| invalid_input("input config path has no parent"))?;
        fs::create_dir_all(parent)?;
        let (mut config, recovered_corruption) = load_with_recovery(&path)?;
        if recovered_corruption {
            crate::diag_log::log_warn(
                "config",
                "config_recovered_corruption",
                &format!("path={}", path.display()),
            );
        }
        let raw_doc = if !recovered_corruption {
            fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        } else {
            None
        };
        let mut has_preferences = raw_doc
            .as_ref()
            .is_some_and(|doc| doc.get("preferences").is_some());
        let needs_legacy_font_persist = raw_doc
            .as_ref()
            .and_then(|doc| doc.get("preferences"))
            .and_then(|prefs| prefs.get("appearance"))
            .is_some_and(|app| {
                let generation = app
                    .get("font_generation")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0);
                generation == 0
                    && app.get("font").and_then(|value| value.as_str())
                        == Some(ime_preferences_windows::LEGACY_DEFAULT_FONT_FAMILY)
            });
        let saved_path = path.with_extension("saved-preferences.json");
        if !has_preferences && saved_path.exists() {
            // A rollback retains advanced settings separately so an old strict
            // parser can use its basic document. Merge the latest basic choices
            // back on upgrade without losing phrases or app preferences.
            let saved = load(&saved_path)?;
            config.preferences = saved.preferences;
            config.revision = config.revision.max(saved.revision).saturating_add(1);
            persist(&path, &config)?;
            has_preferences = true;
            fs::remove_file(saved_path)?;
        } else if needs_legacy_font_persist {
            config.revision = config.revision.saturating_add(1).max(1);
            persist(&path, &config)?;
        }
        if !has_preferences
            && ime_preferences_windows::profile_path().as_deref() == Some(path.as_path())
        {
            use windows::Win32::System::Registry::{
                HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW,
            };
            let mut theme = 0_u32;
            let mut bytes = 4_u32;
            let _ = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    windows::core::w!("Software\\MaNongIme\\Appearance"),
                    windows::core::w!("StatusBarTheme"),
                    RRF_RT_REG_DWORD,
                    None,
                    Some((&raw mut theme).cast()),
                    Some(&raw mut bytes),
                )
            };
            config.preferences.appearance.theme = if theme <= 2 { theme as u8 } else { 0 };
        }
        Ok(Self {
            path,
            config,
            recovered_corruption,
            publish_runtime: false,
            has_preferences,
        })
    }

    pub fn snapshot(&self) -> io::Result<InputConfigSnapshot> {
        self.config.snapshot()
    }

    pub fn enable_runtime(&mut self) {
        self.publish_runtime = true;
        ime_preferences_windows::publish(self.document());
    }
    pub fn has_preferences(&self) -> bool {
        self.has_preferences
    }

    pub fn document(&self) -> ime_preferences_windows::Configuration {
        ime_preferences_windows::Configuration {
            schema_version: self.config.schema_version,
            revision: self.config.revision,
            chinese_mode: self.config.chinese_mode,
            full_width_punctuation: self.config.full_width_punctuation,
            shift_toggle: self.config.shift_toggle,
            traditional: self.config.traditional,
            preferences: self.config.preferences.clone(),
        }
    }

    pub fn replace_document(
        &mut self,
        mut document: ime_preferences_windows::Configuration,
    ) -> io::Result<()> {
        document.validate()?;
        document.revision = self.config.revision.saturating_add(1).max(1);
        let config = PersistedInputConfig {
            schema_version: document.schema_version,
            revision: document.revision,
            chinese_mode: document.chinese_mode,
            full_width_punctuation: document.full_width_punctuation,
            shift_toggle: document.shift_toggle,
            traditional: document.traditional,
            preferences: document.preferences,
        };
        persist(&self.path, &config)?;
        self.config = config;
        self.has_preferences = true;
        if self.publish_runtime {
            ime_preferences_windows::publish(self.document());
        }
        Ok(())
    }

    pub fn remember_application_mode(
        &mut self,
        app: String,
        chinese: bool,
    ) -> io::Result<InputConfigSnapshot> {
        if self.config.preferences.general.remember_app_mode
            && self.config.preferences.app_modes.get(&app) != Some(&chinese)
        {
            let mut document = self.document();
            if document.preferences.app_modes.len() >= 256
                && !document.preferences.app_modes.contains_key(&app)
            {
                document.preferences.app_modes.pop_first();
            }
            document.preferences.app_modes.insert(app, chinese);
            self.replace_document(document)?;
        }
        self.snapshot()
    }

    pub const fn recovered_corruption(&self) -> bool {
        self.recovered_corruption
    }

    pub fn apply(&mut self, command: InputConfigCommand) -> io::Result<InputConfigSnapshot> {
        let mut candidate = self.config.clone();
        let target = match command.field {
            InputConfigField::Mode => &mut candidate.chinese_mode,
            InputConfigField::FullWidthPunctuation => &mut candidate.full_width_punctuation,
            InputConfigField::ShiftToggle => &mut candidate.shift_toggle,
            InputConfigField::Traditional => &mut candidate.traditional,
        };
        if *target != command.enabled {
            *target = command.enabled;
            candidate.revision = candidate.revision.saturating_add(1).max(1);
            persist(&self.path, &candidate)?;
            self.config = candidate;
            if self.publish_runtime {
                ime_preferences_windows::publish(self.document());
            }
        }
        self.snapshot()
    }
}

fn load_with_recovery(path: &Path) -> io::Result<(PersistedInputConfig, bool)> {
    if !path.exists() {
        return Ok((PersistedInputConfig::default(), false));
    }
    match load(path) {
        Ok(config) => Ok((config, false)),
        Err(_) => {
            let quarantine = quarantine_path(path);
            fs::rename(path, quarantine)?;
            Ok((PersistedInputConfig::default(), true))
        }
    }
}

fn load(path: &Path) -> io::Result<PersistedInputConfig> {
    let bytes = fs::read(path)?;
    if bytes.is_empty() || bytes.len() > MAX_CONFIG_BYTES {
        return Err(invalid_data("input configuration exceeds size limits"));
    }
    let config: PersistedInputConfig =
        serde_json::from_slice(&bytes).map_err(|error| invalid_data(error.to_string()))?;
    config.snapshot()?;
    let document: ime_preferences_windows::Configuration =
        serde_json::from_slice(&bytes).map_err(|error| invalid_data(error.to_string()))?;
    document.validate()?;
    Ok(config)
}

fn persist(path: &Path, config: &PersistedInputConfig) -> io::Result<()> {
    let mut bytes =
        serde_json::to_vec_pretty(config).map_err(|error| invalid_data(error.to_string()))?;
    bytes.push(b'\n');
    if bytes.len() > MAX_CONFIG_BYTES {
        return Err(invalid_data("input configuration exceeds size limits"));
    }
    let temporary = temporary_path(path);
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);

    if path.exists() {
        let old = fs::read(path)?;
        if serde_json::from_slice::<serde_json::Value>(&old)
            .ok()
            .is_some_and(|value| value.get("preferences").is_none())
        {
            let backup = path.with_extension("before-preferences.json");
            match OpenOptions::new().write(true).create_new(true).open(backup) {
                Ok(mut file) => {
                    file.write_all(&old)?;
                    file.sync_all()?;
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    let _ = fs::remove_file(&temporary);
                    return Err(error);
                }
            }
        }
        let current_wide = wide_path(path);
        let temporary_wide = wide_path(&temporary);
        // SAFETY: both NUL-terminated path buffers remain live for the call. No backup is required
        // for this tiny versioned file because corrupt primaries are quarantined on the next open.
        let replaced = unsafe {
            ReplaceFileW(
                PCWSTR(current_wide.as_ptr()),
                PCWSTR(temporary_wide.as_ptr()),
                PCWSTR::null(),
                REPLACEFILE_WRITE_THROUGH,
                None,
                None,
            )
        };
        if let Err(error) = replaced {
            let _ = fs::remove_file(&temporary);
            return Err(io::Error::other(error.to_string()));
        }
    } else if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(())
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn quarantine_path(path: &Path) -> PathBuf {
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    path.with_extension(format!("corrupt-{}-{sequence}", std::process::id()))
}

fn temporary_path(path: &Path) -> PathBuf {
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    path.with_extension(format!("new-{}-{sequence}.tmp", std::process::id()))
}

fn invalid_input(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn invalid_data(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "cnime-input-config-{name}-{}-{}.json",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn settings_window_preferences_persist_and_invalid_edits_do_not_replace_them() {
        let path = test_path("window-prefs");
        let old=br#"{"schema_version":1,"revision":8,"chinese_mode":true,"full_width_punctuation":false,"shift_toggle":true,"traditional":true}"#;
        fs::write(&path, old).unwrap();
        let mut store = InputConfigStore::open(&path).unwrap();
        let mut doc = store.document();
        doc.preferences.appearance.page_size = 9;
        doc.preferences.appearance.theme = 2;
        doc.preferences.general.remember_app_mode = true;
        doc.preferences
            .phrases
            .push(ime_preferences_windows::Phrase {
                code: "cs".into(),
                text: "测试短语".into(),
            });
        store.replace_document(doc).unwrap();
        store
            .remember_application_mode("code.exe".into(), false)
            .unwrap();
        store
            .remember_application_mode("browser.exe".into(), true)
            .unwrap();
        let reopened = InputConfigStore::open(&path).unwrap().document();
        assert!(reopened.traditional);
        assert!(!reopened.full_width_punctuation);
        assert_eq!(reopened.preferences.appearance.page_size, 9);
        assert!(!reopened.mode_for_application("code.exe"));
        assert!(reopened.mode_for_application("browser.exe"));
        assert_eq!(
            fs::read(path.with_extension("before-preferences.json")).unwrap(),
            old
        );
        let before = fs::read(&path).unwrap();
        let mut bad = reopened;
        bad.preferences.appearance.page_size = 10;
        assert!(store.replace_document(bad).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::remove_file(path.with_extension("before-preferences.json")).unwrap();
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn upgrade_recovers_advanced_preferences_after_an_old_host_rollback() {
        let path = test_path("rollback-upgrade");
        let mut original = ime_preferences_windows::Configuration::default();
        original.revision = 42;
        original.preferences.appearance.page_size = 9;
        original
            .preferences
            .phrases
            .push(ime_preferences_windows::Phrase {
                code: "test".into(),
                text: "回退保留的短语".into(),
            });
        let sidecar = path.with_extension("saved-preferences.json");
        fs::write(&sidecar, serde_json::to_vec(&original).unwrap()).unwrap();
        fs::write(&path, br#"{"schema_version":1,"revision":44,"chinese_mode":false,"full_width_punctuation":false,"shift_toggle":false,"traditional":true}"#).unwrap();
        let store = InputConfigStore::open(&path).unwrap();
        assert!(!store.recovered_corruption());
        let restored = store.document();
        assert_eq!(restored.revision, 45);
        assert!(!restored.chinese_mode);
        assert!(!restored.shift_toggle);
        assert!(restored.traditional);
        assert_eq!(restored.preferences, original.preferences);
        assert!(!sidecar.exists());
        assert_eq!(InputConfigStore::open(&path).unwrap().document(), restored);
        fs::remove_file(path.with_extension("before-preferences.json")).unwrap();
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn updates_are_durable_absolute_and_revisioned() {
        let path = test_path("durable");
        let mut store = InputConfigStore::open(&path).unwrap();
        assert_eq!(store.snapshot().unwrap().revision, 1);
        let unchanged = store
            .apply(InputConfigCommand {
                field: InputConfigField::Mode,
                enabled: true,
            })
            .unwrap();
        assert_eq!(unchanged.revision, 1);
        let changed = store
            .apply(InputConfigCommand {
                field: InputConfigField::FullWidthPunctuation,
                enabled: false,
            })
            .unwrap();
        assert_eq!(changed.revision, 2);
        drop(store);

        let reopened = InputConfigStore::open(&path).unwrap();
        let snapshot = reopened.snapshot().unwrap();
        assert_eq!(snapshot.revision, 2);
        assert!(!snapshot.full_width_punctuation());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn traditional_preference_migrates_old_config_and_survives_restart() {
        let path = test_path("traditional");
        fs::write(&path, br#"{"schema_version":1,"revision":8,"chinese_mode":false,"full_width_punctuation":false,"shift_toggle":false}"#).unwrap();
        let mut store = InputConfigStore::open(&path).unwrap();
        assert!(!store.recovered_corruption());
        assert!(!store.snapshot().unwrap().traditional());
        let enabled = store
            .apply(InputConfigCommand {
                field: InputConfigField::Traditional,
                enabled: true,
            })
            .unwrap();
        assert_eq!(enabled.revision, 9);
        drop(store);
        let mut store = InputConfigStore::open(&path).unwrap();
        assert_eq!(store.snapshot().unwrap(), enabled);
        assert!(enabled.traditional());
        assert!(!enabled.shift_toggle());
        assert!(!enabled.full_width_punctuation());
        assert!(!enabled.chinese_mode());
        let disabled = store
            .apply(InputConfigCommand {
                field: InputConfigField::Traditional,
                enabled: false,
            })
            .unwrap();
        assert!(!disabled.traditional());
        assert_eq!(disabled.revision, 10);
        assert!(
            !InputConfigStore::open(&path)
                .unwrap()
                .snapshot()
                .unwrap()
                .traditional()
        );
        // The old config has no preferences, so opening it left a migration backup beside it.
        fs::remove_file(path.with_extension("before-preferences.json")).unwrap();
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn corrupt_primary_is_quarantined_and_defaults_are_safe() {
        let path = test_path("corrupt");
        fs::write(&path, b"not-json").unwrap();
        let store = InputConfigStore::open(&path).unwrap();
        assert!(store.recovered_corruption());
        assert_eq!(store.snapshot().unwrap(), InputConfigSnapshot::default());
        assert!(!path.exists());
        let parent = path.parent().unwrap();
        let prefix = path.file_stem().unwrap().to_string_lossy();
        for entry in fs::read_dir(parent).unwrap().flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(prefix.as_ref())
                && entry.file_name().to_string_lossy().contains("corrupt-")
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    #[test]
    fn installer_seeded_and_merged_appearance_json_loads_without_quarantine() {
        let path = test_path("installer-seeded");
        let seeded = serde_json::json!({
            "schema_version": 1,
            "revision": 2,
            "chinese_mode": true,
            "full_width_punctuation": true,
            "shift_toggle": true,
            "traditional": false,
            "preferences": {
                "appearance": {
                    "theme": 0,
                    "orientation": 1,
                    "ui_scale": 85,
                    "header_height": 30,
                    "preedit_size": 14,
                    "candidate_size": 14,
                    "row_height": 28,
                    "page_size": 5
                }
            }
        });
        fs::write(&path, serde_json::to_vec_pretty(&seeded).unwrap()).unwrap();
        let store = InputConfigStore::open(&path).unwrap();
        assert!(!store.recovered_corruption());
        let doc = store.document();
        assert_eq!(doc.revision, 2);
        assert_eq!(doc.preferences.appearance.orientation, 1);
        assert_eq!(doc.preferences.appearance.ui_scale, 85);
        assert_eq!(doc.preferences.appearance.header_height, 30);
        assert_eq!(doc.preferences.appearance.preedit_size, 14);
        assert_eq!(doc.preferences.appearance.candidate_size, 14);
        assert_eq!(doc.preferences.appearance.row_height, 28);
        assert_eq!(doc.preferences.appearance.page_size, 5);
        assert_eq!(doc.preferences.toolbar, ime_preferences_windows::Toolbar::default());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn legacy_default_font_migrates_once_on_open_and_respects_later_manual_choice() {
        let path = test_path("legacy-font-migration");
        let legacy = serde_json::json!({
            "schema_version": 1,
            "revision": 6,
            "chinese_mode": true,
            "full_width_punctuation": true,
            "shift_toggle": true,
            "traditional": false,
            "preferences": {
                "appearance": {
                    "font": ime_preferences_windows::LEGACY_DEFAULT_FONT_FAMILY
                }
            }
        });
        fs::write(&path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();

        let mut store = InputConfigStore::open(&path).unwrap();
        let migrated = store.document();
        assert_eq!(migrated.revision, 7);
        assert_eq!(
            migrated.preferences.appearance.font,
            ime_preferences_windows::DEFAULT_FONT_FAMILY
        );
        assert_eq!(
            migrated.preferences.appearance.font_generation,
            ime_preferences_windows::CURRENT_FONT_GENERATION
        );

        let persisted: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            persisted["preferences"]["appearance"]["font"],
            ime_preferences_windows::DEFAULT_FONT_FAMILY
        );
        assert_eq!(
            persisted["preferences"]["appearance"]["font_generation"],
            ime_preferences_windows::CURRENT_FONT_GENERATION
        );

        let mut manual = migrated;
        manual.preferences.appearance.font =
            ime_preferences_windows::LEGACY_DEFAULT_FONT_FAMILY.to_owned();
        store.replace_document(manual).unwrap();
        drop(store);

        let reopened = InputConfigStore::open(&path).unwrap().document();
        assert_eq!(reopened.revision, 8);
        assert_eq!(
            reopened.preferences.appearance.font,
            ime_preferences_windows::LEGACY_DEFAULT_FONT_FAMILY
        );
        assert_eq!(
            reopened.preferences.appearance.font_generation,
            ime_preferences_windows::CURRENT_FONT_GENERATION
        );
        fs::remove_file(path).unwrap();
    }
}
