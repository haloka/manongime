use std::process;

use camino::Utf8PathBuf;

fn main() {
    let mut args = std::env::args().skip(1);
    let mut source: Option<String> = None;
    let mut out_dir: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--library" => {
                source = args.next();
            }
            "--out-dir" | "-o" => {
                out_dir = args.next();
            }
            "--language" | "-l" => {
                let _ = args.next();
            }
            "generate" => {}
            other if !other.starts_with('-') && source.is_none() => {
                source = Some(other.to_owned());
            }
            other => {
                eprintln!("unexpected argument: {other}");
                process::exit(2);
            }
        }
    }

    let Some(source) = source else {
        eprintln!("usage: uniffi-bindgen --library <lib_path> --out-dir <out_dir>");
        process::exit(2);
    };
    let Some(out_dir) = out_dir else {
        eprintln!("--out-dir is required");
        process::exit(2);
    };

    let res = uniffi::generate(uniffi::GenerateOptions {
        languages: vec![uniffi::TargetLanguage::Kotlin],
        out_dir: Utf8PathBuf::from(out_dir),
        source: Utf8PathBuf::from(source),
        config_override: None,
        crate_filter: None,
        metadata_no_deps: false,
        format: false,
        features: Vec::new(),
        all_features: false,
        no_default_features: false,
        target: None,
    });
    if let Err(err) = res {
        eprintln!("uniffi-bindgen failed: {err:#}");
        process::exit(1);
    }
}
