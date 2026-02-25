use regex::Regex;
use std::sync::LazyLock;

/// Each pattern matches a full line (after trimming) that should be removed
/// from the converted markdown output. Add new patterns here as needed.
static STRIP_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    let patterns = [
        // links with "Skip to main content" text (case insensitive)
        r"(?i)^\[skip to main content\].*$",
        // standalone "On this page" lines (case insensitive)
        r"(?i)^on this page$",
    ];

    patterns
        .iter()
        .map(|p| Regex::new(p).expect("invalid strip pattern"))
        .collect()
});

/// Remove lines matching any configured strip pattern and collapse
/// resulting excess blank lines.

pub fn clean_markdown(input: &str) -> String {
    let input = input.trim();
    let filtered: Vec<&str> = input
        .lines()
        .filter(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return true;
            }
            !STRIP_PATTERNS.iter().any(|re| re.is_match(trimmed))
        })
        .collect();

    // collapse runs of 3+ blank lines down to 2 (one visual blank line)
    let mut result = String::with_capacity(input.len());
    let mut consecutive_blanks = 0u32;

    for line in &filtered {
        if line.trim().is_empty() {
            consecutive_blanks += 1;
            if consecutive_blanks <= 2 {
                result.push_str(line);
                result.push('\n');
            }
        } else {
            consecutive_blanks = 0;
            result.push_str(line);
            result.push('\n');
        }
    }

    // trim trailing whitespace
    result.truncate(result.trim_end().len());
    result.push('\n');
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_skip_to_main_content_link() {
        let input = "[Skip to main content](#__docusaurus_skipToContent_fallback)\n\n# Hello\n";
        let result = clean_markdown(input);
        assert!(!result.contains("Skip to main content"));
        assert!(result.contains("# Hello"));
    }

    #[test]
    fn strips_on_this_page() {
        let input = "# Title\n\nOn this page\n\nSome content\n";
        let result = clean_markdown(input);
        assert!(!result.contains("On this page"));
        assert!(result.contains("Some content"));
    }

    #[test]
    fn case_insensitive() {
        let input = "[SKIP TO MAIN CONTENT](#foo)\n\non THIS page\n\nContent\n";
        let result = clean_markdown(input);
        assert!(!result.contains("SKIP TO MAIN CONTENT"));
        assert!(!result.contains("THIS page"));
        assert!(result.contains("Content"));
    }

    #[test]
    fn collapses_excess_blank_lines() {
        let input = "A\n\n\n\n\nB\n";
        let result = clean_markdown(input);
        assert_eq!(result, "A\n\n\nB\n");
    }

    #[test]
    fn preserves_normal_content() {
        let input = "# Title\n\nSome paragraph\n\nAnother paragraph\n";
        let result = clean_markdown(input);
        assert_eq!(result, input);
    }
}
