//! One-character entries as words (docs/145), re-exported from `ime_lexicon::standalone_table`
//! so shared desktop hosts and `ime-engine` consume the single canonical static measurement table
//! without crate dependency cycles.

pub use ime_lexicon::standalone_table::{
    DEFAULT_STANDALONE_TERMS, MeasuredStandaloneChar, STANDALONE_REACH, StandaloneTerms,
    characters, context_has_han_tail, han, lookup_measured_standalone,
    standalone_non_particle_bonus,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reexported_standalone_characters_api_preserves_contract() {
        assert_eq!(STANDALONE_REACH, 12);
        assert_eq!(DEFAULT_STANDALONE_TERMS.minimum_change, 1.0);
        let raised = characters(&DEFAULT_STANDALONE_TERMS);
        assert!(raised.contains_key(&'酶'));
        assert!(!raised.contains_key(&'资') && !raised.contains_key(&'子'));
        assert!(han('酶'));
        assert!(!han('a'));
        assert!(context_has_han_tail("中文"));
        assert!(!context_has_han_tail("中文，"));
        assert_eq!(standalone_non_particle_bonus('吧', 12.0), 0.0);
        assert!(standalone_non_particle_bonus('给', 14.0) > 0.0);
    }
}
