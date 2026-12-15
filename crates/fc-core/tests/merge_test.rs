use fc_core::merge::{self, MergeKind, CHOICE_LEFT, CHOICE_MARKERS, CHOICE_RIGHT};

/// Build a MergeResult from three &str bodies, split the way the tool splits.
fn run(base: &str, left: &str, right: &str) -> fc_core::MergeResult {
    let base_lines: Vec<&str> = base.lines().collect();
    let left_lines: Vec<&str> = left.lines().collect();
    let right_lines: Vec<&str> = right.lines().collect();
    merge::merge_slices(&base_lines, &left_lines, &right_lines)
}

fn merged(base: &str, left: &str, right: &str) -> String {
    merge::render(&run(base, left, right), &[])
}

#[test]
fn untouched_file_stays_untouched() {
    let result = run("a\nb\nc", "a\nb\nc", "a\nb\nc");
    assert!(result.clean());
    assert_eq!(result.blocks.len(), 1);
    assert_eq!(merged("a\nb\nc", "a\nb\nc", "a\nb\nc"), "a\nb\nc\n");
}

#[test]
fn one_sided_changes_apply_themselves() {
    // Left edits line 1, right edits line 3: no overlap, both land.
    let text = merged("one\ntwo\nthree", "ONE\ntwo\nthree", "one\ntwo\nTHREE");
    assert_eq!(text, "ONE\ntwo\nTHREE\n");
    let result = run("one\ntwo\nthree", "ONE\ntwo\nthree", "one\ntwo\nTHREE");
    assert!(result.clean());
    assert_eq!(result.left_changes, 1);
    assert_eq!(result.right_changes, 1);
}

#[test]
fn left_insertion_lands_in_the_right_place() {
    let text = merged("a\nb", "a\nnew\nb", "a\nb");
    assert_eq!(text, "a\nnew\nb\n");
}

#[test]
fn right_deletion_only_removes_its_own_line() {
    let text = merged("a\nb\nc", "a\nb\nc", "a\nc");
    assert_eq!(text, "a\nc\n");
}

#[test]
fn same_edit_on_both_sides_is_not_a_conflict() {
    let result = run("a\nb\nc", "a\nB!\nc", "a\nB!\nc");
    assert!(result.clean());
    assert_eq!(result.conflicts, 0);
    assert_eq!(merged("a\nb\nc", "a\nB!\nc", "a\nB!\nc"), "a\nB!\nc\n");
}

#[test]
fn overlapping_edits_become_a_conflict() {
    let result = run("a\nx\nc", "a\nLEFT\nc", "a\nRIGHT\nc");
    assert!(!result.clean());
    assert_eq!(result.conflicts, 1);
    let text = merged("a\nx\nc", "a\nLEFT\nc", "a\nRIGHT\nc");
    assert_eq!(
        text,
        "a\n<<<<<<< LEFT\nLEFT\n||||||| BASE\nx\n=======\nRIGHT\n>>>>>>> RIGHT\nc\n"
    );
}

#[test]
fn a_conflict_can_be_resolved_either_way() {
    let result = run("a\nx\nc", "a\nLEFT\nc", "a\nRIGHT\nc");
    assert_eq!(merge::render(&result, &[CHOICE_LEFT]), "a\nLEFT\nc\n");
    assert_eq!(merge::render(&result, &[CHOICE_RIGHT]), "a\nRIGHT\nc\n");
    assert!(merge::render(&result, &[CHOICE_MARKERS]).contains("<<<<<<< LEFT"));
}

#[test]
fn insertions_at_the_same_point_conflict_too() {
    // Both sides add a line after "a"; there is no base line to compare, so a
    // human has to pick.
    let result = run("a\nb", "a\nL\nb", "a\nR\nb");
    assert_eq!(result.conflicts, 1);
    assert!(result.blocks.iter().any(|b| b.kind == MergeKind::Conflict));
}

#[test]
fn adjacent_edits_apply_separately() {
    // Left rewrites line 1, right rewrites line 2: the ranges only touch, so
    // both land without asking anybody.
    let result = run("one\ntwo", "ONE\ntwo", "one\nTWO");
    assert!(result.clean());
    assert_eq!(merged("one\ntwo", "ONE\ntwo", "one\nTWO"), "ONE\nTWO\n");
}

#[test]
fn conflict_count_matches_the_blocks() {
    let result = run("a\nx\nc\ny\ne", "a\nL1\nc\nL2\ne", "a\nR1\nc\nR2\ne");
    assert_eq!(result.conflicts, 2);
    let conflicts: Vec<_> = result
        .blocks
        .iter()
        .filter(|b| b.kind == MergeKind::Conflict)
        .collect();
    assert_eq!(conflicts.len(), 2);
    assert_eq!(conflicts[0].conflict, Some(0));
    assert_eq!(conflicts[1].conflict, Some(1));
}

#[test]
fn empty_base_takes_both_insertions_as_conflict() {
    let result = run("", "left\n", "right\n");
    assert_eq!(result.conflicts, 1);
}

#[test]
fn deletions_of_the_same_line_do_not_conflict() {
    let result = run("a\nb\nc", "a\nc", "a\nc");
    assert!(result.clean());
    assert_eq!(merged("a\nb\nc", "a\nc", "a\nc"), "a\nc\n");
}
