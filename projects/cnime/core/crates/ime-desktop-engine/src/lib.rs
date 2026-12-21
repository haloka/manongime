//! Shared desktop input engine: commit record, 300ms Shift tap tracker, and (under `full-engine`)
//! desktop candidate pipeline, decode/rerank orchestration, and in-process session state.
#![forbid(unsafe_code)]

pub mod commit_record;
pub mod dynamic_companions;
pub mod shift_tap;

#[cfg(feature = "full-engine")]
pub mod abbreviation_order;
#[cfg(feature = "full-engine")]
pub mod ascii_adjacency;
#[cfg(feature = "full-engine")]
pub mod candidate_path;
#[cfg(feature = "full-engine")]
pub mod classics;
#[cfg(feature = "full-engine")]
pub mod completion_policy;
#[cfg(feature = "full-engine")]
pub mod context_session;
#[cfg(feature = "full-engine")]
pub mod daily_use;
#[cfg(feature = "full-engine")]
pub mod lua_ext;
#[cfg(feature = "full-engine")]
pub mod mixed_abbreviation;
#[cfg(feature = "full-engine")]
pub mod mixed_english;
#[cfg(feature = "full-engine")]
pub mod pipeline;
#[cfg(feature = "full-engine")]
pub mod primary_personalization;
#[cfg(feature = "full-engine")]
pub mod product_candidates;
#[cfg(feature = "full-engine")]
pub mod repeated_key;
#[cfg(feature = "full-engine")]
pub mod session;
#[cfg(feature = "full-engine")]
pub mod spoken_collocations;
#[cfg(feature = "full-engine")]
pub mod standalone_characters;
#[cfg(feature = "full-engine")]
pub mod symbols;
#[cfg(feature = "full-engine")]
pub mod telemetry;
#[cfg(feature = "full-engine")]
pub mod typo_repair;
#[cfg(feature = "full-engine")]
pub mod world_names;

// Re-exports matching the historical host crate root so submodules using `use super::*;`
// resolve shared types and constants identically.
#[cfg(feature = "full-engine")]
pub(crate) use std::collections::{BTreeMap, HashSet};
#[cfg(feature = "full-engine")]
pub(crate) use std::io;
#[cfg(feature = "full-engine")]
pub(crate) use ime_ipc_protocol::DecodeCandidatePayload;
#[cfg(feature = "full-engine")]
pub(crate) use ime_lexicon::{
    Candidate, CandidateResolution, CandidateResolutionKind, IncrementalDecoder, Lexicon,
    LexiconLayerRole, TolerancePolicy,
};
#[cfg(feature = "full-engine")]
pub(crate) use ime_types::{CANDIDATE_PAGE_SIZE, MAX_CANDIDATES as MAX_UI_CANDIDATES};
#[cfg(feature = "full-engine")]
pub(crate) use ime_user_data::UserData;

#[cfg(feature = "full-engine")]
pub use daily_use::*;
#[cfg(feature = "full-engine")]
pub use ime_lexicon::stable_candidate_id;
#[cfg(feature = "full-engine")]
pub use lua_ext::*;
#[cfg(feature = "full-engine")]
pub use pipeline::*;
#[cfg(feature = "full-engine")]
pub use product_candidates::*;
#[cfg(feature = "full-engine")]
pub use session::*;
#[cfg(feature = "full-engine")]
pub use telemetry::*;
