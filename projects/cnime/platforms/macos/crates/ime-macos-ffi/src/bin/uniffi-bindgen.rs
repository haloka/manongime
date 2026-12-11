use std::env;
use std::process;

use camino::Utf8PathBuf;

fn main() {
    let args: Vec<String> = env::args().collect();
    let mut library: Option<Utf8PathBuf> = None;
    let mut out_dir: Option<Utf8PathBuf> = None;
    let mut config_override: Option<Utf8PathBuf> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--library" => {
                i += 1;
                library = args.get(i).map(Utf8PathBuf::from);
            }
            "--out-dir" => {
                i += 1;
                out_dir = args.get(i).map(Utf8PathBuf::from);
            }
            "--config" => {
                i += 1;
                config_override = args.get(i).map(Utf8PathBuf::from);
            }
            "--help" | "-h" => {
                eprintln!(
                    "Usage: uniffi-bindgen --library <path> --out-dir <dir> [--config <uniffi.toml>]"
                );
                return;
            }
            other => {
                eprintln!("Unknown argument: {other}");
                process::exit(2);
            }
        }
        i += 1;
    }

    let Some(library) = library else {
        eprintln!("Missing --library <path>");
        process::exit(2);
    };
    let Some(out_dir) = out_dir else {
        eprintln!("Missing --out-dir <dir>");
        process::exit(2);
    };
    if let Err(err) = std::fs::create_dir_all(&out_dir) {
        eprintln!("Failed to create out_dir {out_dir}: {err}");
        process::exit(1);
    }

    if let Err(err) = uniffi::generate(uniffi::GenerateOptions {
        languages: vec![uniffi::TargetLanguage::Swift],
        source: library,
        out_dir,
        config_override,
        format: false,
        crate_filter: None,
        metadata_no_deps: false,
        features: Vec::new(),
        all_features: false,
        no_default_features: false,
        target: None,
    }) {
        eprintln!("uniffi Swift bindgen failed: {err:#}");
        process::exit(1);
    }
}
