//! Render account claims as bounded, quoted ASCII. Keep the label shorter
//! than a fingerprint, including on terminals that wrap in the middle of it.
pub(super) fn label(text: &str) -> String {
    render_untrusted(text, 24)
}

fn render_untrusted(text: &str, width: usize) -> String {
    if text.is_empty() {
        return "(none)".into();
    }
    let mut out = String::from("\"");
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        let token = match ch {
            ch if ch.is_ascii_alphanumeric() || matches!(ch, ' ' | '-' | '_' | '.') => {
                ch.to_string()
            }
            _ => format!("\\u{{{:04X}}}", ch as u32),
        };
        if out.len() + token.len() + 1 + usize::from(chars.peek().is_some()) > width {
            out.push('…');
            break;
        }
        out.push_str(&token);
    }
    out.push('"');
    out
}

pub(super) fn render_timestamp(text: &str) -> Option<String> {
    Some(
        chrono::DateTime::parse_from_rfc3339(text)
            .ok()?
            .with_timezone(&chrono::Utc)
            .format("%Y-%m-%d %H:%M:%S UTC")
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_ascii_is_quoted_and_unchanged() {
        assert_eq!(render_untrusted("Pixel 7", 24), "\"Pixel 7\"");
    }

    #[test]
    fn empty_input_is_marked_none() {
        assert_eq!(render_untrusted("", 24), "(none)");
    }

    #[test]
    fn double_quote_and_backslash_are_escaped() {
        let out = render_untrusted("\"\\", 24);
        assert!(out.contains("\\u{0022}"), "{out}");
        assert!(out.contains("\\u{005C}"), "{out}");
    }

    #[test]
    fn bidi_overrides_are_escaped() {
        // U+202E RIGHT-TO-LEFT OVERRIDE: the classic spoof character the review
        // called out. It must not reach the terminal verbatim.
        let out = render_untrusted("Laptop\u{202E}evil", 24);
        assert!(!out.contains('\u{202E}'), "{out}");
        assert!(out.contains("\\u{202E}"), "{out}");
    }

    #[test]
    fn zero_width_and_line_separators_are_escaped() {
        for ch in [
            '\u{200B}', // ZERO WIDTH SPACE
            '\u{200C}', // ZWNJ
            '\u{200D}', // ZWJ
            '\u{FEFF}', // BOM
            '\u{2028}', // LINE SEPARATOR
            '\u{2029}', // PARAGRAPH SEPARATOR
        ] {
            let out = render_untrusted(&format!("a{ch}b"), 24);
            assert!(!out.contains(ch), "{ch:?}: {out}");
            assert!(out.contains("\\u{"), "{ch:?}: {out}");
        }
    }

    #[test]
    fn combining_marks_are_escaped() {
        // U+0301 COMBINING ACUTE ACCENT. Alone it could stack on top of the
        // next rendered character — including the opening quote of a trusted
        // line. Escaping it means the next host line reads cleanly.
        let out = render_untrusted("e\u{0301}", 24);
        assert!(!out.contains('\u{0301}'), "{out}");
    }

    #[test]
    fn fingerprint_shaped_label_cannot_fit_in_narrow_width() {
        // A 43-character label that looks like a fingerprint is truncated at
        // the narrow budget: the host's own fingerprint line is what the
        // operator ends up comparing against.
        let label = "6iEj_5Q3Ks7kJnjzqzOi4uExAQOjpbjqXxbboEeiiJ4";
        let out = render_untrusted(label, 20);
        assert!(out.ends_with("…\""), "truncation marker missing: {out}");
        assert!(out.chars().count() <= 20, "{out}");
    }

    #[test]
    fn prompt_strings_cannot_pass_through_verbatim() {
        // A label starting with the exact prefix the host prints above the
        // real fingerprint. With the shared renderer the escape wrapping
        // means it cannot be confused for a trusted line.
        let label = "Fingerprint (full): 6iEj_5Q3Ks7kJnjzqzOi4uExAQOjpbjqXxbboEeiiJ4";
        let out = render_untrusted(label, 24);
        assert!(out.starts_with('"') && out.ends_with('"'), "{out}");
        assert!(out.contains("…"), "must truncate within budget: {out}");
    }

    #[test]
    fn narrow_width_still_renders_short_labels() {
        assert_eq!(render_untrusted("x", 20), "\"x\"");
    }

    #[test]
    fn rfc3339_timestamp_is_rendered_in_a_fixed_form() {
        assert_eq!(
            render_timestamp("2026-11-29T12:00:00Z"),
            Some("2026-11-29 12:00:00 UTC".into())
        );
        assert_eq!(
            render_timestamp("2026-11-29T13:00:00+01:00"),
            Some("2026-11-29 12:00:00 UTC".into())
        );
    }

    #[test]
    fn invalid_timestamp_is_omitted() {
        assert!(render_timestamp("invalid").is_none());
    }
}
