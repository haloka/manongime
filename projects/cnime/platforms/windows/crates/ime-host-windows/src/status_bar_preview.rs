//! Standalone native preview; no engine, installed configuration, or user applications.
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
mod typing_speed;
#[allow(dead_code)]
mod status_bar {
    include!("status_bar.rs");
    include!("status_bar_snapshot.rs");
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    dpi_util::enable_per_monitor_v2();
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next(), args.next()) {
        (None, None, None) => status_bar::run_preview(),
        (Some(flag), Some(directory), None) if flag == "--export" => {
            status_bar::export_native_previews(std::path::Path::new(&directory))
        }
        _ => Err("Usage: cnime-status-bar-preview [--export OUTPUT_DIRECTORY]".into()),
    }
}
