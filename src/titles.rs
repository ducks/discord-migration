//! Titles the grouping model writes for conversations. A title is a convenience: an
//! unusable one is dropped and the deterministic "<channel> - <time>" title stays.
use anyhow::{ensure, Result};

/// Discourse's default min_topic_title_length.
pub const MIN_CHARS: usize = 15;
pub const MAX_CHARS: usize = 100;

/// The normalized title, or why it is unusable.
pub fn clean(raw: &str) -> Result<String> {
    ensure!(
        !raw.chars().any(|c| c.is_control() && !c.is_whitespace()),
        "control characters in title"
    );
    let title = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| {
            matches!(c, '"' | '\'' | '`' | '.' | ':' | ';' | ',' | '*' | '#') || c.is_whitespace()
        })
        .to_owned();
    let chars = title.chars().count();
    ensure!(
        (MIN_CHARS..=MAX_CHARS).contains(&chars),
        "title length {chars} outside {MIN_CHARS}..={MAX_CHARS}"
    );
    ensure!(
        title.chars().filter(|c| c.is_alphanumeric()).count() >= 3,
        "title has too little text"
    );
    Ok(title)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn titles_are_normalized_and_bounded() {
        assert_eq!(
            clean("  \"Redis cache   eviction during deploy.\" ").unwrap(),
            "Redis cache eviction during deploy"
        );
        assert!(clean("").is_err());
        assert!(clean("Too short").is_err());
        assert!(clean(&"word ".repeat(40)).is_err());
        assert!(clean("..............................").is_err());
        assert!(clean("Bad\u{0007}bell title for topic").is_err());
    }
}
