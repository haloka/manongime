#[allow(dead_code)]
mod diag_log;
#[allow(dead_code)]
mod dpi_util;
#[allow(dead_code)]
mod input_config_store;
#[allow(dead_code)]
mod speed_readout;
#[allow(dead_code)]
mod system_fonts;
#[allow(dead_code)]
mod settings_window {
    include!("settings_window.rs");
    include!("settings_window_snapshot.rs");
    include!("settings_window_audit.rs");
}
use std::sync::{Arc, Mutex};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    dpi_util::enable_per_monitor_v2();
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let root = arguments
        .first()
        .map(std::path::PathBuf::from)
        .ok_or("Provide an isolated preview configuration directory")?;
    std::fs::create_dir_all(&root)?;
    if ime_preferences_windows::profile_path()
        .and_then(|path| path.parent().map(|p| p.to_owned()))
        .and_then(|path| path.canonicalize().ok())
        .as_ref()
        == Some(&root.canonicalize()?)
    {
        return Err("Use an isolated preview directory, not the installed profile".into());
    }
    let root = root.canonicalize()?;
    let mut store = input_config_store::InputConfigStore::open(root.join("input-config.json"))?;
    if store.document().revision == 1 {
        let mut doc = store.document();
        doc.preferences.appearance.theme = 2;
        store.replace_document(doc)?;
    }
    let service = Arc::new(settings_window::SettingsService {
        config: Arc::new(Mutex::new(store)),
        actions: None,
        generation: "设置界面预览".into(),
        directory: root,
        on_change: None,
    });
    if arguments.get(1).is_some_and(|flag| flag == "--export") {
        settings_window::export_pages(
            service,
            &std::path::PathBuf::from(arguments.get(2).ok_or("Provide snapshot directory")?),
        )
    } else if arguments.get(1).is_some_and(|flag| flag == "--audit") {
        settings_window::audit_window(
            service,
            &std::path::PathBuf::from(arguments.get(2).ok_or("Provide audit directory")?),
        )
    } else {
        settings_window::run_preview(service)
    }
}
