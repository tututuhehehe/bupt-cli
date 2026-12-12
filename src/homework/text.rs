//! Small, dependency-free text helpers shared by the read-only homework views.
//!
//! They mirror the Python helpers closely enough for field parity without
//! pulling HTML or regex crates into this migration slice.

/// Strip tags, unescape common entities, and trim, like Python `html_to_text`.
///
/// Delegates to the shared scanner so a bare `<` (as in `1 < 2 && 3 > 0`)
/// stays text and a `>` quoted inside an attribute does not end the tag.
/// Stripping still runs before decoding, so an encoded tag such as
/// `&lt;p&gt;` becomes literal text rather than markup.
pub(super) fn html_to_text(value: &str) -> String {
    crate::html::decode_entities(&crate::html::strip_tags(value))
        .trim()
        .to_owned()
}

/// Collapse whitespace runs and strip, like Python `" ".join(value.split())`.
pub(super) fn normalize_text(value: &str) -> String {
    crate::html::collapse_whitespace(value)
}

/// One-line text for best-effort diagnostics.
pub(super) fn one_line(value: &str) -> String {
    normalize_text(value)
}

/// Replace every known secret before callers truncate the result.
pub(super) fn redact(mut value: String, secrets: &[&str]) -> String {
    for secret in secrets.iter().filter(|secret| !secret.is_empty()) {
        value = value.replace(secret, "[REDACTED]");
    }
    value
}

pub(super) fn truncate_chars(value: &str, limit: usize) -> String {
    value.chars().take(limit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_to_text_strips_tags_and_unescapes_entities() {
        assert_eq!(
            normalize_text(&html_to_text("<p>a &amp; b</p><br>c&nbsp;d")),
            "a & b c d"
        );
        assert_eq!(html_to_text("<p>你好&#x4E16;界</p>"), "你好世界");
        assert_eq!(html_to_text("a < b"), "a < b");
    }

    #[test]
    fn html_to_text_preserves_math_comparisons_and_quoted_greater_than() {
        assert_eq!(html_to_text("1 < 2 && 3 > 0"), "1 < 2 && 3 > 0");
        assert_eq!(html_to_text(r#"<p title="1 > 0">1 < 2</p>"#), "1 < 2");
        assert_ne!(
            html_to_text("1 < 2 && 3 > 0"),
            html_to_text("1 < 2 && 3 > 1")
        );
    }

    #[test]
    fn html_to_text_decodes_all_supported_entities_after_stripping_tags() {
        assert_eq!(html_to_text("A&mdash;B"), "A—B");
        assert_eq!(html_to_text("&copy;&reg;&hellip;&ndash;"), "©®…–");
        assert_eq!(html_to_text("&unknown;"), "&unknown;");
        // Decoding runs after stripping, so an encoded tag stays text.
        assert_eq!(html_to_text("&lt;p&gt;x"), "<p>x");
        assert_eq!(html_to_text("<p>你好 &amp; 世界</p>"), "你好 & 世界");
    }

    #[test]
    fn normalization_collapses_whitespace_without_trimming_raw_html() {
        assert_eq!(normalize_text(" a \n\t b  c "), "a b c");
        assert_eq!(html_to_text("<p>a    b</p>"), "a    b");
    }

    #[test]
    fn redaction_happens_before_the_caller_truncates() {
        let text = redact(
            "failure synthetic-access-token tail".into(),
            &["synthetic-access-token"],
        );
        assert_eq!(text, "failure [REDACTED] tail");
        assert_eq!(truncate_chars("你好世界", 2), "你好");
    }
}
