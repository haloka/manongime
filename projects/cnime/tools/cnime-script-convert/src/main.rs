//! Convert UTF-8 text to Simplified Chinese line by line for training and evaluation data.
//!
//! Uses the same OpenCC T2s configuration the TIP applies to editor context before it reaches
//! the simplified language models (`ime-tip-windows/src/output_script.rs::model_context`).
//! Line structure is preserved: output line N is the conversion of input line N.
//!
//! Usage: cnime-script-convert INPUT|- OUTPUT|-
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Write};

use ferrous_opencc::{OpenCC, config::BuiltinConfig};

fn main() -> io::Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args.len() != 2 {
        eprintln!("usage: cnime-script-convert INPUT|- OUTPUT|-");
        std::process::exit(2);
    }
    let converter = OpenCC::from_config(BuiltinConfig::T2s).map_err(|error| io::Error::other(error.to_string()))?;
    let input: Box<dyn BufRead> = if args[0] == "-" {
        Box::new(io::stdin().lock())
    } else {
        Box::new(BufReader::new(File::open(&args[0])?))
    };
    let output: Box<dyn Write> = if args[1] == "-" {
        Box::new(io::stdout().lock())
    } else {
        // Never overwrite an existing data file.
        Box::new(File::create_new(&args[1])?)
    };
    let mut output = BufWriter::new(output);
    let (mut lines, mut changed) = (0_u64, 0_u64);
    for line in input.lines() {
        let line = line?;
        let converted = converter.convert(&line);
        changed += u64::from(converted != line);
        lines += 1;
        writeln!(output, "{converted}")?;
    }
    output.flush()?;
    eprintln!("lines={lines} changed={changed}");
    Ok(())
}
