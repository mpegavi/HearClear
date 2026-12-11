//! Lyric line presentation: drop the periods that only close a line.
//!
//! Stored cue text and timing are never touched. Upstream treats this as a
//! display rule, so the same text can be read back later without the strip
//! having been baked in.

/// Trailing characters a period may sit in front of: whitespace and closers.
const CLOSERS: [char; 19] = [
    ' ', '\t', '.', '。', '．', '"', '\'', '”', '’', '」', '』', '）', ')', ']', '】', '》', '〉',
    '}', '»',
];

/// Whether this character only ends a sentence.
fn period(character: char) -> bool {
    matches!(character, '.' | '。' | '．')
}

/// Drop periods that only close a lyric line, then trim the line's right edge.
///
/// Only the trailing run of closers is considered, so `Mr. Jones` and `1.50`
/// keep their period, and `Why?` or `别走！` are untouched because the run holds
/// no period at all. Text that becomes empty when the periods go becomes empty,
/// so punctuation-only lines disappear instead of leaving blanks.
pub fn display_line(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut end = chars.len();
    while end > 0 && CLOSERS.contains(&chars[end - 1]) {
        end -= 1;
    }
    let kept: String = if chars[end..].iter().any(|character| period(*character)) {
        let mut kept: String = chars[..end].iter().collect();
        kept.extend(chars[end..].iter().filter(|character| !period(**character)));
        kept
    } else {
        text.to_string()
    };
    // Every line loses its right edge, with or without a period, so a trailing
    // gap cannot become a blank row.
    kept.trim_end().to_string()
}

/// Apply the rule to every line of a lyric cue.
pub fn display_text(text: &str) -> String {
    text.lines()
        .map(display_line)
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::{display_line, display_text};

    #[test]
    fn sentence_final_periods_go() {
        assert_eq!(display_line("回家。"), "回家");
        assert_eq!(display_line("Go home."), "Go home");
        assert_eq!(display_line("句末．"), "句末");
        // A run of periods collapses, it does not leave one behind.
        assert_eq!(display_line("Go..."), "Go");
        assert_eq!(display_line("结束。。"), "结束");
    }

    #[test]
    fn a_period_before_a_closer_still_goes() {
        assert_eq!(display_line("他说“回家。”"), "他说“回家”");
        assert_eq!(
            display_line("She said \"go home.\""),
            "She said \"go home\""
        );
        assert_eq!(display_line("(Go home.)"), "(Go home)");
    }

    #[test]
    fn internal_punctuation_and_other_end_marks_stay() {
        for text in [
            "Why?",
            "别走！",
            "Wait…",
            "Mr. Jones",
            "1.50",
            "他说：走吧，朋友",
            "It's fine",
        ] {
            assert_eq!(display_line(text), text);
        }
    }

    #[test]
    fn a_trailing_gap_goes_even_without_a_period() {
        assert_eq!(display_line("Go home   "), "Go home");
        assert_eq!(display_line("  回家"), "  回家");
    }

    #[test]
    fn a_punctuation_only_line_becomes_empty() {
        // Upstream returns an empty string here; a stray space would leave a
        // blank row in the scrolling view.
        assert_eq!(display_line("。 . "), "");
        assert_eq!(display_line("。"), "");
    }

    #[test]
    fn each_line_is_cleaned_and_joined_in_order() {
        assert_eq!(
            display_text("第一行。\nSecond line.  "),
            "第一行\nSecond line"
        );
        assert_eq!(display_text("A.\n\nB."), "A\n\nB");
    }
}
