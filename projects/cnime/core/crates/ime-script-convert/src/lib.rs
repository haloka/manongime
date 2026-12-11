//! Presentation-only OpenCC conversion. Core candidates and learning always retain simplified text.
#![forbid(unsafe_code)]

use std::sync::LazyLock;

use ferrous_opencc::{OpenCC, config::BuiltinConfig};
use ime_types::DocumentActionKind;

static TO_TRADITIONAL: LazyLock<OpenCC> = LazyLock::new(|| {
    OpenCC::from_config(BuiltinConfig::S2t).expect("compiled-in OpenCC s2t dictionaries")
});
static TO_SIMPLIFIED: LazyLock<OpenCC> = LazyLock::new(|| {
    OpenCC::from_config(BuiltinConfig::T2s).expect("compiled-in OpenCC t2s dictionaries")
});

pub fn display(text: &str, traditional: bool) -> String {
    if traditional && !text.is_ascii() {
        TO_TRADITIONAL.convert(text)
    } else {
        text.to_owned()
    }
}

/// S2t changes glyphs, not word count. Include the already selected prefix during phrase
/// matching (e.g. 头 + 发), even when the UI only paints the remaining candidate suffix.
pub fn candidate_text(
    prefix: &str,
    text: &str,
    show_prefix: bool,
    traditional: bool,
) -> String {
    let converted = display(&format!("{prefix}{text}"), traditional);
    if show_prefix {
        converted
    } else {
        converted.chars().skip(prefix.chars().count()).collect()
    }
}

/// Normalize document context only for the simplified-language model, never the document itself.
pub fn model_context(text: &str) -> String {
    // The preceding document may still be traditional after switching back to simplified.
    if !text.is_ascii() {
        TO_SIMPLIFIED.convert(text)
    } else {
        text.to_owned()
    }
}

pub fn document_action(kind: &DocumentActionKind, traditional: bool) -> DocumentActionKind {
    match kind {
        DocumentActionKind::Start { preedit } => DocumentActionKind::Start {
            preedit: display(preedit, traditional),
        },
        DocumentActionKind::Update { preedit } => DocumentActionKind::Update {
            preedit: display(preedit, traditional),
        },
        DocumentActionKind::Commit { text } => DocumentActionKind::Commit {
            text: display(text, traditional),
        },
        DocumentActionKind::Insert { text } => DocumentActionKind::Insert {
            text: display(text, traditional),
        },
        DocumentActionKind::Cancel => DocumentActionKind::Cancel,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrase_conversion_disambiguates_characters_and_keeps_ascii() {
        assert_eq!(
            display("头发发展，后台！进入AI时代 123🙂", true),
            "頭髮發展，後臺！進入AI時代 123🙂"
        );
        assert_eq!(
            display("头发发展，后台！进入AI时代 123🙂", false),
            "头发发展，后台！进入AI时代 123🙂"
        );
        assert_eq!(
            display("wodaochuyyifen AI +123", true),
            "wodaochuyyifen AI +123"
        );
        assert_eq!(candidate_text("头", "发", false, true), "髮");
        assert_eq!(candidate_text("头", "发", true, true), "頭髮");
    }

    #[test]
    fn preedit_commit_insert_and_context_use_consistent_script() {
        let original = DocumentActionKind::Update {
            preedit: "输入AIshidai".into(),
        };
        assert_eq!(
            document_action(&original, true),
            DocumentActionKind::Update {
                preedit: "輸入AIshidai".into()
            }
        );
        for kind in [
            DocumentActionKind::Commit {
                text: "头发发展".into(),
            },
            DocumentActionKind::Insert {
                text: "头发发展".into(),
            },
        ] {
            let converted = document_action(&kind, true);
            let text = match converted {
                DocumentActionKind::Commit { text } | DocumentActionKind::Insert { text } => text,
                _ => unreachable!(),
            };
            assert_eq!(text, "頭髮發展");
            assert_eq!(model_context(&text), "头发发展");
            assert_eq!(document_action(&kind, false), kind);
        }
        assert_eq!(
            document_action(&DocumentActionKind::Cancel, true),
            DocumentActionKind::Cancel
        );
    }
}
