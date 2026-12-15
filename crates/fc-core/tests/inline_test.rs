use fc_core::inline_segments;

fn joined(segments: &[fc_core::Segment]) -> String {
    segments.iter().map(|s| s.text.as_str()).collect()
}

#[test]
fn identical_lines_stay_plain() {
    let (l, r) = inline_segments("let x = 1;", "let x = 1;");
    assert_eq!(l.len(), 1);
    assert!(!l[0].changed);
    assert_eq!(joined(&l), "let x = 1;");
    assert_eq!(joined(&r), "let x = 1;");
}

#[test]
fn empty_lines_produce_no_segments() {
    let (l, r) = inline_segments("", "");
    assert!(l.is_empty() && r.is_empty());
}

#[test]
fn digit_change_is_isolated() {
    let (l, r) = inline_segments("value = 1;", "value = 2;");
    let changed_left: Vec<&str> = l
        .iter()
        .filter(|s| s.changed)
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(changed_left, vec!["1"]);
    assert_eq!(joined(&l), "value = 1;");
    assert_eq!(joined(&r), "value = 2;");
    // Exactly one segment on each side may carry the flag.
    assert_eq!(l.iter().filter(|s| s.changed).count(), 1);
    assert_eq!(r.iter().filter(|s| s.changed).count(), 1);
}

#[test]
fn identifier_change_widens_to_the_whole_word() {
    let (l, r) = inline_segments("user_id", "user_idx");
    // Inserting "x" leaves the old identifier untouched, and the new one is
    // painted as a single token rather than just the trailing letter.
    assert_eq!(joined(&l), "user_id");
    assert!(!l.iter().any(|s| s.changed));
    let changed: Vec<&str> = r
        .iter()
        .filter(|s| s.changed)
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(changed, vec!["user_idx"]);
}

#[test]
fn deletion_leaves_right_side_unmarked() {
    let (l, r) = inline_segments("abcdef", "abdef");
    assert_eq!(joined(&l), "abcdef");
    // Widening pulls the whole token in, not just the dropped "c".
    let changed: Vec<&str> = l
        .iter()
        .filter(|s| s.changed)
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(changed, vec!["abcdef"]);
    assert_eq!(joined(&r), "abdef");
    assert!(!r.iter().any(|s| s.changed));
}

#[test]
fn insertion_leaves_left_side_unmarked() {
    let (l, r) = inline_segments("abdef", "abcdef");
    assert!(!l.iter().any(|s| s.changed));
    let changed: Vec<&str> = r
        .iter()
        .filter(|s| s.changed)
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(changed, vec!["abcdef"]);
}

#[test]
fn cjk_hunk_marks_only_the_new_char() {
    // Han characters must not be treated as ASCII word runs, otherwise one
    // changed character would smear across the whole sentence.
    let (l, r) = inline_segments("今天下雨", "今天下雨了");
    assert_eq!(joined(&l), "今天下雨");
    assert!(!l.iter().any(|s| s.changed));
    let changed: Vec<&str> = r
        .iter()
        .filter(|s| s.changed)
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(changed, vec!["了"]);
}

#[test]
fn segments_always_round_trip() {
    let cases = [
        ("", "abc"),
        ("abc", ""),
        ("  a b", "a  b "),
        ("emoji 😀 here", "emoji 😃 here"),
        ("\tindent", "\t indent"),
    ];
    for (a, b) in cases {
        let (l, r) = inline_segments(a, b);
        assert_eq!(joined(&l), a, "left round-trip failed for {a:?}");
        assert_eq!(joined(&r), b, "right round-trip failed for {b:?}");
    }
}

#[test]
fn oversize_lines_are_marked_whole() {
    let a = "x".repeat(5000);
    let b = "y".repeat(5000);
    let (l, r) = inline_segments(&a, &b);
    assert_eq!(l.len(), 1);
    assert!(l[0].changed);
    assert_eq!(l[0].text.len(), 5000);
    assert_eq!(r[0].text.len(), 5000);
}
