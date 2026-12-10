use std::cell::{Cell, RefCell};

use ime_ipc_protocol::{InputConfigCommand, InputConfigField, InputConfigSnapshot};
use ime_types::InputMode;

use crate::ipc_worker::InputConfigClient;

const PENDING_PUNCTUATION: u8 = 1 << 0;
const PENDING_SHIFT: u8 = 1 << 1;
const PENDING_TRADITIONAL: u8 = 1 << 2;

/// Per-TIP runtime mode plus a snapshot of host-authoritative policy settings. Current Chinese vs
/// direct mode is session-local, like Weasel with `global_ascii: false`; punctuation and Shift
/// policy remain shared and are mutated asynchronously through the host control pipe.
pub(crate) struct InputSettings {
    mode: Cell<InputMode>,
    full_width_punctuation: Cell<bool>,
    shift_toggle: Cell<bool>,
    traditional: Cell<bool>,
    revision: Cell<u64>,
    pending_fields: Cell<u8>,
    client: RefCell<Option<InputConfigClient>>,
}

/// Executables that host a terminal (docs/157). A terminal has no password input scope, so
/// `ssh`, `sudo` and `mysql -p` ask for a password in an ordinary-looking field; these start in
/// English, and Shift switches to Chinese as anywhere else. VS Code and the JetBrains IDEs run
/// their terminals inside the editor process and are not on the list.
const TERMINAL_HOSTS: &[&str] = &[
    "windowsterminal.exe",
    "openconsole.exe",
    "conhost.exe",
    "mintty.exe",
    "putty.exe",
    "kitty.exe",
    "mobaxterm.exe",
    "xshell.exe",
    "securecrt.exe",
    "termius.exe",
    "windterm.exe",
    "tabby.exe",
    "hyper.exe",
    "wezterm-gui.exe",
    "alacritty.exe",
    "conemu.exe",
    "conemu64.exe",
];

fn is_terminal_host(application: &str) -> bool {
    TERMINAL_HOSTS
        .iter()
        .any(|terminal| terminal.eq_ignore_ascii_case(application))
}

/// The mode a new session starts in. A mode remembered for the application wins; otherwise a
/// terminal starts in English and anything else in the configured default mode.
fn initial_mode(
    config: &ime_preferences_windows::Configuration,
    preferences_active: bool,
    application: &str,
) -> InputMode {
    let remembered = (preferences_active && config.preferences.general.remember_app_mode)
        .then(|| config.preferences.app_modes.get(application).copied())
        .flatten();
    let chinese = match remembered {
        Some(chinese) => chinese,
        None if is_terminal_host(application) => false,
        None => !preferences_active || config.chinese_mode,
    };
    if chinese {
        InputMode::Chinese
    } else {
        InputMode::Direct
    }
}

impl Default for InputSettings {
    fn default() -> Self {
        let initial_mode = initial_mode(
            &ime_preferences_windows::current(),
            ime_preferences_windows::active(),
            ime_preferences_windows::application_name(),
        );
        Self {
            mode: Cell::new(initial_mode),
            full_width_punctuation: Cell::new(true),
            shift_toggle: Cell::new(true),
            traditional: Cell::new(false),
            revision: Cell::new(0),
            pending_fields: Cell::new(0),
            client: RefCell::new(None),
        }
    }
}

impl InputSettings {
    pub(crate) fn refresh_preferences(&self) -> bool {
        if !ime_preferences_windows::active() {
            return false;
        }
        let config = ime_preferences_windows::current();
        let mut flags = 0;
        if config.chinese_mode {
            flags |= ime_ipc_protocol::INPUT_CONFIG_FLAG_CHINESE_MODE;
        }
        if config.full_width_punctuation {
            flags |= ime_ipc_protocol::INPUT_CONFIG_FLAG_FULL_WIDTH_PUNCTUATION;
        }
        if config.shift_toggle {
            flags |= ime_ipc_protocol::INPUT_CONFIG_FLAG_SHIFT_TOGGLE;
        }
        if config.traditional {
            flags |= ime_ipc_protocol::INPUT_CONFIG_FLAG_TRADITIONAL;
        }
        self.apply_host_snapshot(
            InputConfigSnapshot {
                revision: config.revision,
                flags,
            },
            None,
        )
    }

    pub(crate) fn shift_enabled_for(&self, identity: ime_types::KeyIdentity) -> bool {
        if !self.shift_toggle() {
            return false;
        }
        ime_preferences_windows::current()
            .preferences
            .general
            .shift_allowed(identity.virtual_key, identity.scan_code)
    }
    pub(crate) fn attach_client(&self, client: InputConfigClient) {
        *self.client.borrow_mut() = Some(client);
    }

    pub(crate) fn detach_client(&self) {
        self.client.borrow_mut().take();
        self.pending_fields.set(0);
    }

    pub(crate) fn request_refresh(&self) {
        if let Some(client) = self.client.borrow().as_ref() {
            let _ = client.try_refresh();
        }
    }

    pub(crate) fn apply_host_snapshot(
        &self,
        snapshot: InputConfigSnapshot,
        command: Option<InputConfigCommand>,
    ) -> bool {
        if snapshot.revision < self.revision.get() && command.is_none() {
            return false;
        }
        let mut pending = self.pending_fields.get();
        if let Some(command) = command
            && self.local_value(command.field) == command.enabled
        {
            pending &= !pending_bit(command.field);
            self.pending_fields.set(pending);
        }
        let mut changed = false;
        if pending & PENDING_PUNCTUATION == 0 {
            let enabled = snapshot.full_width_punctuation();
            changed |= self.full_width_punctuation.replace(enabled) != enabled;
        }
        if pending & PENDING_SHIFT == 0 {
            let enabled = snapshot.shift_toggle();
            changed |= self.shift_toggle.replace(enabled) != enabled;
        }
        if pending & PENDING_TRADITIONAL == 0 {
            let enabled = snapshot.traditional();
            changed |= self.traditional.replace(enabled) != enabled;
        }
        self.revision
            .set(self.revision.get().max(snapshot.revision));
        changed
    }

    pub(crate) fn mode(&self) -> InputMode {
        self.mode.get()
    }

    pub(crate) fn set_mode(&self, mode: InputMode) {
        let changed = self.mode.replace(mode) != mode;
        if changed
            && ime_preferences_windows::active()
            && ime_preferences_windows::current()
                .preferences
                .general
                .remember_app_mode
        {
            if let Some(client) = self.client.borrow().as_ref() {
                let _ = client.try_update(InputConfigField::Mode, mode == InputMode::Chinese);
            }
        }
    }

    pub(crate) fn toggle_mode(&self) -> InputMode {
        let mode = match self.mode() {
            InputMode::Chinese => InputMode::Direct,
            InputMode::Direct => InputMode::Chinese,
        };
        self.set_mode(mode);
        mode
    }

    pub(crate) fn full_width_punctuation(&self) -> bool {
        self.full_width_punctuation.get()
    }

    pub(crate) fn toggle_full_width_punctuation(&self) -> bool {
        let enabled = !self.full_width_punctuation();
        self.full_width_punctuation.set(enabled);
        self.send_update(
            InputConfigField::FullWidthPunctuation,
            enabled,
            PENDING_PUNCTUATION,
        );
        enabled
    }

    pub(crate) fn shift_toggle(&self) -> bool {
        self.shift_toggle.get()
    }

    pub(crate) fn toggle_shift_toggle(&self) -> bool {
        let enabled = !self.shift_toggle();
        self.shift_toggle.set(enabled);
        self.send_update(InputConfigField::ShiftToggle, enabled, PENDING_SHIFT);
        enabled
    }

    fn send_update(&self, field: InputConfigField, enabled: bool, pending_bit: u8) {
        if self
            .client
            .borrow()
            .as_ref()
            .is_some_and(|client| client.try_update(field, enabled).is_ok())
        {
            self.pending_fields
                .set(self.pending_fields.get() | pending_bit);
        }
    }

    pub(crate) fn traditional(&self) -> bool {
        self.traditional.get()
    }

    pub(crate) fn toggle_traditional(&self) -> bool {
        let enabled = !self.traditional();
        self.traditional.set(enabled);
        self.send_update(InputConfigField::Traditional, enabled, PENDING_TRADITIONAL);
        enabled
    }

    fn local_value(&self, field: InputConfigField) -> bool {
        match field {
            InputConfigField::Mode => self.mode() == InputMode::Chinese,
            InputConfigField::FullWidthPunctuation => self.full_width_punctuation(),
            InputConfigField::ShiftToggle => self.shift_toggle(),
            InputConfigField::Traditional => self.traditional(),
        }
    }
}

const fn pending_bit(field: InputConfigField) -> u8 {
    match field {
        // Mode updates record application memory; snapshots never replace live session mode.
        InputConfigField::Mode => 0,
        InputConfigField::FullWidthPunctuation => PENDING_PUNCTUATION,
        InputConfigField::ShiftToggle => PENDING_SHIFT,
        InputConfigField::Traditional => PENDING_TRADITIONAL,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_ipc_protocol::{INPUT_CONFIG_FLAG_CHINESE_MODE, INPUT_CONFIG_FLAG_SHIFT_TOGGLE};

    #[test]
    fn newer_host_snapshot_updates_policy_without_overwriting_session_mode() {
        let settings = InputSettings::default();
        settings.set_mode(InputMode::Direct);
        assert!(settings.apply_host_snapshot(
            InputConfigSnapshot {
                revision: 4,
                flags: INPUT_CONFIG_FLAG_CHINESE_MODE | INPUT_CONFIG_FLAG_SHIFT_TOGGLE,
            },
            None,
        ));
        assert_eq!(settings.mode(), InputMode::Direct);
        assert!(!settings.full_width_punctuation());
        assert!(settings.shift_toggle());
        assert_eq!(settings.revision.get(), 4);
    }

    #[test]
    fn traditional_snapshot_syncs_across_sessions_and_respects_pending_local_choice() {
        let settings = InputSettings::default();
        let other = InputSettings::default();
        assert!(!settings.traditional());
        assert!(settings.toggle_traditional());
        settings.pending_fields.set(PENDING_TRADITIONAL);
        settings.apply_host_snapshot(InputConfigSnapshot::default(), None);
        assert!(settings.traditional());
        let snapshot = InputConfigSnapshot {
            revision: 2,
            flags: InputConfigSnapshot::default().flags
                | ime_ipc_protocol::INPUT_CONFIG_FLAG_TRADITIONAL,
        };
        settings.apply_host_snapshot(
            snapshot,
            Some(InputConfigCommand {
                field: InputConfigField::Traditional,
                enabled: true,
            }),
        );
        assert_eq!(settings.pending_fields.get(), 0);
        assert!(other.apply_host_snapshot(snapshot, None));
        assert!(other.traditional());
        assert!(!other.toggle_traditional());
        assert!(settings.traditional());
    }

    #[test]
    fn terminals_start_in_english_unless_a_mode_was_remembered_for_them() {
        use ime_preferences_windows::Configuration;
        let config = Configuration::default();
        for terminal in [
            "windowsterminal.exe",
            "WindowsTerminal.exe",
            "openconsole.exe",
            "conhost.exe",
            "mintty.exe",
            "putty.exe",
            "wezterm-gui.exe",
        ] {
            assert_eq!(
                initial_mode(&config, true, terminal),
                InputMode::Direct,
                "{terminal}"
            );
        }
        assert_eq!(
            initial_mode(&config, false, "mintty.exe"),
            InputMode::Direct,
            "before the settings are read"
        );
        for application in ["notepad.exe", "code.exe", "idea64.exe", "cmd.exe"] {
            assert_eq!(
                initial_mode(&config, true, application),
                InputMode::Chinese,
                "{application}"
            );
        }

        // A mode remembered for the terminal wins; the others still start in English.
        let mut remembering = config.clone();
        remembering.preferences.general.remember_app_mode = true;
        remembering
            .preferences
            .app_modes
            .insert("windowsterminal.exe".to_owned(), true);
        assert_eq!(
            initial_mode(&remembering, true, "windowsterminal.exe"),
            InputMode::Chinese
        );
        assert_eq!(
            initial_mode(&remembering, true, "conhost.exe"),
            InputMode::Direct
        );

        // The configured default mode still applies everywhere else.
        let english = Configuration {
            chinese_mode: false,
            ..config
        };
        assert_eq!(
            initial_mode(&english, true, "notepad.exe"),
            InputMode::Direct
        );
        assert_eq!(
            initial_mode(&english, false, "notepad.exe"),
            InputMode::Chinese,
            "before the settings are read, as before"
        );
    }

    #[test]
    fn direct_mode_is_local_to_one_tip_session() {
        let first = InputSettings::default();
        let second = InputSettings::default();

        assert_eq!(first.toggle_mode(), InputMode::Direct);
        assert_eq!(first.mode(), InputMode::Direct);
        assert_eq!(second.mode(), InputMode::Chinese);
        assert_eq!(first.pending_fields.get(), 0);
    }

    #[test]
    fn older_mutation_response_does_not_overwrite_a_newer_optimistic_toggle() {
        let settings = InputSettings::default();
        settings.full_width_punctuation.set(false);
        settings.pending_fields.set(PENDING_PUNCTUATION);
        assert!(!settings.apply_host_snapshot(
            InputConfigSnapshot::default(),
            Some(InputConfigCommand {
                field: InputConfigField::FullWidthPunctuation,
                enabled: true,
            }),
        ));
        assert!(!settings.full_width_punctuation());
        assert_eq!(settings.pending_fields.get(), PENDING_PUNCTUATION);

        assert!(!settings.apply_host_snapshot(
            InputConfigSnapshot {
                revision: 2,
                flags: INPUT_CONFIG_FLAG_CHINESE_MODE | INPUT_CONFIG_FLAG_SHIFT_TOGGLE,
            },
            Some(InputConfigCommand {
                field: InputConfigField::FullWidthPunctuation,
                enabled: false,
            }),
        ));
        assert_eq!(settings.pending_fields.get(), 0);
    }
}
