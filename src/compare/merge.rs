//! Three-way merge: base + theirs + mine -> merged text and conflicts.
//!
//! - Diffs base->theirs and base->mine exactly (no ignore options: every change must survive the merge).
//! - Changed hunks of both sides are grouped into chunks by base range: overlapping ranges, or an insertion
//!   touching the other side's range, belong to the same chunk.
//! - Chunk changed on one side only, or on both sides with identical text: applied automatically.
//!   Otherwise a conflict: the merged text keeps the base lines there.

use super::diff::{self, Hunk, Kind, Options};
use std::ops::Range;

/// An unresolved region: line ranges in the merged text, base, theirs and mine
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub merged: Range<usize>,
    pub base: Range<usize>,
    pub theirs: Range<usize>,
    pub mine: Range<usize>,
}

#[derive(Debug, Default)]
pub struct Merged {
    pub text: String,
    pub conflicts: Vec<Conflict>,
    /// Chunks applied automatically
    pub auto: usize,
}

/// A changed hunk of one side: base range, side range, side (0 = theirs, 1 = mine)
struct Change {
    base: Range<usize>,
    other: Range<usize>,
    side: usize,
}

fn touches(a: &Range<usize>, b: &Range<usize>) -> bool {
    (a.start < b.end && b.start < a.end) || ((a.is_empty() || b.is_empty()) && a.start <= b.end && b.start <= a.end)
}

/// Map a base line boundary through a diff. `end` = the boundary closes a range: changes (and insertions)
/// ending there are included; otherwise changes (and insertions) starting there are included
fn map_point(hs: &[Hunk], p: usize, end: bool) -> usize {
    let hit = |h: &&Hunk| {
        let l = &h.left;
        if h.kind != Kind::Equal && l.is_empty() {
            l.start == p
        } else if end {
            l.start < p && p <= l.end
        } else {
            l.start <= p && p < l.end
        }
    };
    let found = if end { hs.iter().rev().find(hit) } else { hs.iter().find(hit) };
    match found {
        Some(h) if h.kind == Kind::Equal => h.right.start + (p - h.left.start),
        Some(h) if end => h.right.end,
        Some(h) => h.right.start,
        None if p == 0 => 0,
        None => hs.last().map_or(0, |h| h.right.end),
    }
}

/// Merge `theirs` and `mine`, both derived from `base`
pub fn merge3(base: &str, theirs: &str, mine: &str) -> Merged {
    let exact = Options::default();
    let (lb, lt, lm) = (diff::lines(base), diff::lines(theirs), diff::lines(mine));
    let dt = diff::diff_lines(&lb, &lt, &exact);
    let dm = diff::diff_lines(&lb, &lm, &exact);
    let mut changes: Vec<Change> = Vec::new();
    for (side, d) in [(0, &dt), (1, &dm)] {
        for h in d.changes() {
            changes.push(Change { base: h.left.clone(), other: h.right.clone(), side });
        }
    }
    changes.sort_by_key(|c| (c.base.start, c.base.end));

    let mut out = Merged::default();
    let mut out_lines = 0;
    let push = |out: &mut Merged, n: &mut usize, lines: &[&str]| {
        for l in lines {
            // A line without newline followed by more lines
            if !out.text.is_empty() && !out.text.ends_with('\n') {
                out.text.push('\n');
            }
            out.text.push_str(l);
            *n += 1;
        }
    };
    let mut pos = 0; // base line copied up to here
    let mut i = 0;
    while i < changes.len() {
        // Group touching changes into one chunk
        let mut range = changes[i].base.clone();
        let mut sides = [false; 2];
        let mut j = i;
        while j < changes.len() && (j == i || touches(&range, &changes[j].base)) {
            range = range.start.min(changes[j].base.start)..range.end.max(changes[j].base.end);
            sides[changes[j].side] = true;
            j += 1;
        }
        push(&mut out, &mut out_lines, &lb[pos..range.start]);
        let t = map_point(&dt.hunks, range.start, false)..map_point(&dt.hunks, range.end, true);
        let m = map_point(&dm.hunks, range.start, false)..map_point(&dm.hunks, range.end, true);
        let start = out_lines;
        let take: Option<&[&str]> = match sides {
            [true, false] => Some(&lt[t.clone()]),
            [false, true] => Some(&lm[m.clone()]),
            _ if lt[t.clone()] == lm[m.clone()] => Some(&lt[t.clone()]),
            _ => None,
        };
        match take {
            Some(lines) => {
                push(&mut out, &mut out_lines, lines);
                out.auto += 1;
            }
            None => {
                push(&mut out, &mut out_lines, &lb[range.clone()]);
                out.conflicts.push(Conflict { merged: start..out_lines, base: range.clone(), theirs: t, mine: m });
            }
        }
        pos = range.end;
        i = j;
    }
    push(&mut out, &mut out_lines, &lb[pos..]);
    out
}

/// Map a line range of an old text to a new text (`d` = diff old -> new), for keeping track of conflicts while editing
pub fn map_range(d: &diff::Diff, r: &Range<usize>) -> Range<usize> {
    let hs = &d.hunks;
    if r.is_empty() {
        // An insertion exactly here belongs to the (empty) range
        if let Some(h) = hs.iter().find(|h| h.kind != Kind::Equal && h.left.is_empty() && h.left.start == r.start) {
            return h.right.clone();
        }
        let p = map_point(hs, r.start, false);
        return p..p;
    }
    // Start: skip an insertion just before the range
    let start = hs
        .iter()
        .find(|h| r.start < h.left.end)
        .map_or_else(|| hs.last().map_or(0, |h| h.right.end), |h| {
            if h.kind == Kind::Equal { h.right.start + (r.start - h.left.start) } else { h.right.start }
        });
    // End: the hunk holding the last line of the range
    let end = hs
        .iter()
        .find(|h| h.left.start < r.end && r.end <= h.left.end)
        .map_or(start, |h| if h.kind == Kind::Equal { h.right.start + (r.end - h.left.start) } else { h.right.end });
    start..end.max(start)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_side_changes_are_applied() {
        let base = "a\nb\nc\nd\n";
        let theirs = "a\nB\nc\nd\n";
        let mine = "a\nb\nc\nD\ne\n";
        let m = merge3(base, theirs, mine);
        assert_eq!(m.text, "a\nB\nc\nD\ne\n");
        assert!(m.conflicts.is_empty());
        assert_eq!(m.auto, 2);
    }

    #[test]
    fn same_change_on_both_sides() {
        let m = merge3("a\nb\nc\n", "a\nX\nc\n", "a\nX\nc\n");
        assert_eq!(m.text, "a\nX\nc\n");
        assert!(m.conflicts.is_empty());
    }

    #[test]
    fn different_changes_conflict() {
        let m = merge3("a\nb\nc\n", "a\nT\nc\n", "a\nM1\nM2\nc\n");
        assert_eq!(m.text, "a\nb\nc\n");
        assert_eq!(m.conflicts, vec![Conflict { merged: 1..2, base: 1..2, theirs: 1..2, mine: 1..3 }]);
        assert_eq!(m.auto, 0);
    }

    #[test]
    fn insertions_at_the_same_place_conflict() {
        let m = merge3("a\nb\n", "a\nT\nb\n", "a\nM\nb\n");
        assert_eq!(m.text, "a\nb\n");
        assert_eq!(m.conflicts, vec![Conflict { merged: 1..1, base: 1..1, theirs: 1..2, mine: 1..2 }]);
    }

    #[test]
    fn insertion_next_to_other_change_conflicts() {
        // theirs inserts after "a", mine changes "a": the insertion belongs to the chunk
        let m = merge3("a\nb\n", "a\nT\nb\n", "A\nb\n");
        assert_eq!(m.conflicts, vec![Conflict { merged: 0..1, base: 0..1, theirs: 0..2, mine: 0..1 }]);
        // Changes on adjacent lines do not conflict
        let m = merge3("a\nb\nc\n", "A\nb\nc\n", "a\nB\nc\n");
        assert_eq!(m.text, "A\nB\nc\n");
        assert!(m.conflicts.is_empty());
    }

    #[test]
    fn conflict_after_auto_change_has_shifted_lines() {
        // theirs inserts two lines at the top; both change "c"
        let m = merge3("a\nb\nc\n", "x\ny\na\nb\nT\n", "a\nb\nM\n");
        assert_eq!(m.text, "x\ny\na\nb\nc\n");
        assert_eq!(m.conflicts.len(), 1);
        let c = &m.conflicts[0];
        assert_eq!((c.merged.clone(), c.base.clone(), c.theirs.clone(), c.mine.clone()), (4..5, 2..3, 4..5, 2..3));
    }

    #[test]
    fn missing_final_newline() {
        let m = merge3("a\nb", "a\nB", "x\na\nb");
        assert_eq!(m.text, "x\na\nB");
        assert!(m.conflicts.is_empty());
    }

    #[test]
    fn empty_base() {
        let m = merge3("", "t\n", "m\n");
        assert_eq!(m.conflicts.len(), 1);
        assert_eq!(m.text, "");
    }

    #[test]
    fn ranges_follow_edits() {
        let opts = Options::default();
        // Lines inserted above move the range
        let d = diff::diff("a\nb\nc\n", "x\na\nb\nc\n", &opts);
        assert_eq!(map_range(&d, &(1..2)), 2..3);
        // The range replaced: the new lines
        let d = diff::diff("a\nb\nc\n", "a\nT1\nT2\nc\n", &opts);
        assert_eq!(map_range(&d, &(1..2)), 1..3);
        // Empty range filled
        let d = diff::diff("a\nc\n", "a\nT\nc\n", &opts);
        assert_eq!(map_range(&d, &(1..1)), 1..2);
        // Insertion right before a non-empty range stays outside
        assert_eq!(map_range(&d, &(1..2)), 2..3);
        // Range deleted
        let d = diff::diff("a\nb\nc\n", "a\nc\n", &opts);
        assert_eq!(map_range(&d, &(1..2)), 1..1);
    }
}
