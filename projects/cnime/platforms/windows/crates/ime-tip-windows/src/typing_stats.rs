//! Typing-speed units for the toolbar readout (docs/120). Only the count leaves this module.

/// One unit per Han character or other non-space symbol, one per run of ASCII letters or digits
/// (an English word or a number), none for whitespace.
pub(crate) fn output_units(text: &str) -> u32 {
    let mut units = 0_u32;
    let mut in_ascii_word = false;
    for character in text.chars() {
        if character.is_ascii_alphanumeric() {
            if !in_ascii_word {
                units = units.saturating_add(1);
            }
            in_ascii_word = true;
        } else {
            in_ascii_word = false;
            if !character.is_whitespace() {
                units = units.saturating_add(1);
            }
        }
    }
    units
}

#[cfg(test)]
mod tests {
    use super::output_units;

    #[test]
    fn han_and_punctuation_count_singly_and_ascii_runs_count_as_one_word() {
        assert_eq!(output_units("明天开会。"), 5);
        assert_eq!(output_units("用 GPT4 写"), 3);
        assert_eq!(output_units("hello world"), 2);
        assert_eq!(output_units("3.14"), 3);
        assert_eq!(output_units("，"), 1);
        assert_eq!(output_units("ｗｗ"), 2);
        assert_eq!(output_units(" \u{3000}\t"), 0);
        assert_eq!(output_units(""), 0);
    }
}
