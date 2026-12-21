use super::*;
use crate::test_support::{TempDir, test_password};

#[test]
fn sanitize_blocks_traversal_and_separators() {
    assert_eq!(sanitize_component(".."), "_");
    assert_eq!(sanitize_component("."), "_");
    assert_eq!(sanitize_component("a/b\\c"), "a_b_c");
    assert_eq!(sanitize_component("  name  "), "name");
    assert_eq!(sanitize_component("bad:name?"), "bad_name_");
}

#[test]
fn normalizes_extensions_and_tags() {
    assert_eq!(
        normalize_extensions(&[
            ".MKV, mp4".to_string(),
            "mkv".to_string(),
            " srt ".to_string()
        ]),
        vec!["mkv", "mp4", "srt"]
    );
    assert_eq!(normalize_tags("sonarr, auto,sonarr, "), "sonarr, auto");
    assert_eq!(normalize_tags(""), "");
}

#[cfg(unix)]
mod load_save;
mod patch;
mod paths;
