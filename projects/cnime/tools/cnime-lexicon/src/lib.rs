mod source;

pub use ime_lexicon::{
    Candidate, CorrectionKind, DEFAULT_BEAM_WIDTH, DecodeResult, FORMAT_VERSION,
    IncrementalDecoder, LayeredSourceEntry, Lexicon, LexiconLayerRole, SourceEntry,
    TargetDiagnosisRequest, TargetDiagnostics, TolerancePolicy, encode, encode_layered,
    stable_candidate_id, write, write_layered,
};
pub use source::{
    CompileReport, compile_source, compile_source_with_overlay, compile_source_with_overlays,
};

use std::io;
use std::path::Path;

pub fn load(path: &Path) -> io::Result<Lexicon> {
    Lexicon::open(path)
}
