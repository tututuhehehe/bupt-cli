//! Small, dependency-free text helpers shared by the read-only homework views.
//!
//! They mirror the Python helpers closely enough for field parity without
//! pulling HTML or regex crates into this migration slice.

use crate::cli::CliError;

/// Strip tags, unescape common entities, and trim, like Python `html_to_text`.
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

/// Redact both error fields with the shared homework secret list.
pub(super) fn redact_error(mut error: CliError, secrets: &[&str]) -> CliError {
    error.message = redact(error.message, secrets);
    error.hint = redact(error.hint, secrets);
    error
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
