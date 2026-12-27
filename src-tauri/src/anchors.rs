//! Where a source location from a comment is now.
//!
//! A comment's source lines refer to the file as it was compiled when the user
//! commented. The agent may have edited the file since (often while working
//! on an earlier comment). [`remap`] compares that snapshot with the current
//! content and says where the lines are now – and only claims a position it
//! can vouch for: repeated lines (`]`, blank lines, identical table rows) make
//! a match ambiguous, and then the result is [`Status::Uncertain`].

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use similar::{Algorithm, DiffOp, capture_diff_slices_deadline};

/// Time budget for one diff; a slower diff gives [`Status::Uncertain`].
const DIFF_BUDGET: Duration = Duration::from_millis(50);

/// How the commented lines relate to the current file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    /// Same lines at the same place.
    Exact,
    /// Same lines, now at a different place.
    Moved,
    /// The lines were changed; the range is the block that replaced them.
    Edited,
    /// The lines are gone; the range is where they were.
    Deleted,
    /// Cannot tell reliably; the range is the one at comment time.
    Uncertain,
}

/// Current position of commented lines (1-based, inclusive).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Now {
    pub status: Status,
    pub line_start: u32,
    pub line_end: u32,
}

impl Now {
    fn new(status: Status, start: usize, end: usize) -> Self {
        let line = |i: usize| u32::try_from(i + 1).unwrap_or(u32::MAX);
        Self {
            status,
            line_start: line(start),
            line_end: line(end.max(start)),
        }
    }

    /// Nothing reliable: the position at comment time.
    pub fn uncertain(line_start: u32, line_end: u32) -> Self {
        Self {
            status: Status::Uncertain,
            line_start,
            line_end,
        }
    }
}

/// Text as Typst reads it: without a UTF-8 BOM, with `\n` line ends.
pub fn normalize(text: &str) -> String {
    text.strip_prefix('\u{feff}')
        .unwrap_or(text)
        .replace("\r\n", "\n")
}

/// Where lines `line_start..=line_end` (1-based) of `old` are in `new`.
pub fn remap(old: &str, new: &str, line_start: u32, line_end: u32) -> Now {
    let uncertain = Now::uncertain(line_start, line_end);
    let (old, new) = (normalize(old), normalize(new));
    if old == new {
        return Now {
            status: Status::Exact,
            line_start,
            line_end,
        };
    }
    let o: Vec<&str> = old.lines().collect();
    let n: Vec<&str> = new.lines().collect();
    let a = (line_start.max(1) - 1) as usize;
    let b = (line_end.max(line_start).max(1) - 1) as usize;
    if b >= o.len() {
        return uncertain;
    }

    let deadline = Instant::now() + DIFF_BUDGET;
    let ops = capture_diff_slices_deadline(Algorithm::Patience, &o, &n, Some(deadline));
    if Instant::now() > deadline {
        return uncertain; // the diff gave up early and may be coarse
    }

    // old line → new line for unchanged lines
    let mut map = vec![None; o.len()];
    for op in &ops {
        if let DiffOp::Equal {
            old_index,
            new_index,
            len,
        } = *op
        {
            for i in 0..len {
                map[old_index + i] = Some(new_index + i);
            }
        }
    }

    let kept: Option<Vec<usize>> = (a..=b).map(|i| map[i]).collect();
    if let Some(kept) = kept {
        let na = kept[0];
        let contiguous = kept.windows(2).all(|w| w[1] == w[0] + 1);
        if contiguous && trustworthy(&o, &n, a, b, na) {
            let status = if na == a { Status::Exact } else { Status::Moved };
            return Now::new(status, na, na + (b - a));
        }
        return uncertain;
    }

    // some lines changed: report the block that replaced them
    let (mut lo, mut hi) = (usize::MAX, 0);
    let mut gap_at = None;
    for op in &ops {
        let (old_r, new_r) = (op.old_range(), op.new_range());
        let touches = if old_r.is_empty() {
            old_r.start > a && old_r.start <= b // inserted inside the block
        } else {
            old_r.start <= b && old_r.end > a
        };
        if !touches {
            continue;
        }
        match *op {
            DiffOp::Equal {
                old_index,
                new_index,
                len,
            } => {
                let from = a.max(old_index);
                let to = b.min(old_index + len - 1);
                if from <= to {
                    lo = lo.min(new_index + from - old_index);
                    hi = hi.max(new_index + to - old_index);
                }
            }
            DiffOp::Delete { new_index, .. } => {
                gap_at.get_or_insert(new_index);
            }
            DiffOp::Insert { .. } | DiffOp::Replace { .. } => {
                if !new_r.is_empty() {
                    lo = lo.min(new_r.start);
                    hi = hi.max(new_r.end - 1);
                }
            }
        }
    }
    if lo <= hi {
        return Now::new(Status::Edited, lo, hi);
    }
    let at = gap_at.unwrap_or(0).min(n.len().saturating_sub(1));
    Now::new(Status::Deleted, at, at)
}

/// Whether unchanged lines `a..=b` of `o`, matched to `n` at `na`, really are
/// the same lines: either the lines with one line of context on each side, or
/// the lines alone, occur exactly once in both versions – at the matched place.
fn trustworthy(o: &[&str], n: &[&str], a: usize, b: usize, na: usize) -> bool {
    let unique_at = |block: &[&str], old_at: usize, new_at: usize| {
        if block.iter().all(|l| l.trim().is_empty()) {
            return false;
        }
        let in_old = occurrences(o, block);
        let in_new = occurrences(n, block);
        in_old == [old_at] && in_new == [new_at]
    };
    let ca = a.saturating_sub(1);
    let cb = (b + 1).min(o.len() - 1);
    let with_context = na >= a - ca && unique_at(&o[ca..=cb], ca, na - (a - ca));
    with_context || unique_at(&o[a..=b], a, na)
}

/// Start indices of `block` in `lines` (at most two are collected).
fn occurrences(lines: &[&str], block: &[&str]) -> Vec<usize> {
    let mut found = Vec::new();
    if block.is_empty() || block.len() > lines.len() {
        return found;
    }
    for (i, window) in lines.windows(block.len()).enumerate() {
        if window == block {
            found.push(i);
            if found.len() > 1 {
                break;
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    fn at(now: Now) -> (Status, u32, u32) {
        (now.status, now.line_start, now.line_end)
    }

    const OLD: &str =
        "= Title\n\nThe floor tiles are laid diagonally.\nGrout is grey.\n\n== Walls\nWhite tiles.\n";

    #[test]
    fn unchanged_file_is_exact() {
        assert_eq!(at(remap(OLD, OLD, 3, 4)), (Status::Exact, 3, 4));
    }

    #[test]
    fn edits_elsewhere_keep_or_move_the_lines() {
        let after = OLD.replace("White tiles.", "White tiles, matt.");
        assert_eq!(at(remap(OLD, &after, 3, 4)), (Status::Exact, 3, 4));
        let before = format!("#set page(a4)\n#set text(11pt)\n{OLD}");
        assert_eq!(at(remap(OLD, &before, 3, 4)), (Status::Moved, 5, 6));
    }

    #[test]
    fn changed_and_removed_lines() {
        let edited = OLD.replace("Grout is grey.", "Grout is white and thin.");
        assert_eq!(at(remap(OLD, &edited, 4, 4)), (Status::Edited, 4, 4));
        // partly changed block: the whole replacing block is reported
        assert_eq!(at(remap(OLD, &edited, 3, 4)), (Status::Edited, 3, 4));
        let deleted = OLD.replace("Grout is grey.\n", "");
        assert_eq!(at(remap(OLD, &deleted, 4, 4)), (Status::Deleted, 4, 4));
    }

    #[test]
    fn repeated_lines_are_never_claimed_as_moved() {
        let old = "#table(\n  [a], [b],\n)\n#table(\n  [a], [b],\n)\n";
        let new = format!("#figure[]\n{old}");
        let now = remap(old, &new, 5, 5);
        assert_eq!(now.status, Status::Uncertain, "{now:?}");
        // blank lines among blank lines prove nothing either
        let old = "A\n\n\n\nB\n";
        let new = "X\nA\n\n\n\nB\n";
        assert_eq!(remap(old, new, 3, 3).status, Status::Uncertain);
        // … but a blank line next to a unique one is found
        assert_eq!(at(remap(old, new, 2, 2)), (Status::Moved, 3, 3));
    }

    #[test]
    fn bom_and_line_endings_do_not_count_as_changes() {
        let crlf = format!("\u{feff}{}", OLD.replace('\n', "\r\n"));
        assert_eq!(at(remap(OLD, &crlf, 3, 4)), (Status::Exact, 3, 4));
        let moved = format!("\u{feff}// note\r\n{}", OLD.replace('\n', "\r\n"));
        assert_eq!(at(remap(OLD, &moved, 3, 4)), (Status::Moved, 4, 5));
    }

    #[test]
    fn out_of_range_lines_are_uncertain() {
        assert_eq!(remap(OLD, "x", 50, 51).status, Status::Uncertain);
    }

    /// Tiny deterministic PRNG for the property test.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize {
            usize::try_from(self.next() % n as u64).unwrap()
        }
    }

    /// Random edits around a known line: a claimed position (exact / moved)
    /// must be the true one; anything else may only be a weaker status.
    #[test]
    fn claimed_positions_are_always_right() {
        // few distinct lines, so repeats are common
        const POOL: [&str; 6] = [
            "]",
            "",
            "  [a], [b],",
            "#pagebreak()",
            "Some text.",
            "Other text.",
        ];
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let mut claimed = 0;
        for round in 0..3000 {
            let len = 3 + rng.below(30);
            let mut lines: Vec<String> = (0..len)
                .map(|i| {
                    if rng.below(3) == 0 {
                        format!("Line {round}-{i}.")
                    } else {
                        POOL[rng.below(POOL.len())].to_owned()
                    }
                })
                .collect();
            let anchor = rng.below(len);
            let old = lines.join("\n");
            let anchor_text = lines[anchor].clone();
            // track the anchor through random inserts and deletes
            let mut pos = Some(anchor);
            for _ in 0..=rng.below(6) {
                if rng.below(2) == 0 || lines.len() < 2 {
                    let i = rng.below(lines.len() + 1);
                    lines.insert(i, POOL[rng.below(POOL.len())].to_owned());
                    if let Some(p) = pos.as_mut()
                        && i <= *p
                    {
                        *p += 1;
                    }
                } else {
                    let i = rng.below(lines.len());
                    lines.remove(i);
                    pos = match pos {
                        Some(p) if p == i => None,
                        Some(p) if i < p => Some(p - 1),
                        p => p,
                    };
                }
            }
            let new = lines.join("\n");
            let line = u32::try_from(anchor + 1).unwrap();
            let now = remap(&old, &new, line, line);
            if matches!(now.status, Status::Exact | Status::Moved) {
                claimed += 1;
                let got = now.line_start as usize - 1;
                match pos {
                    // an identical line inserted right next to it cannot be told
                    // apart: any line of that run of identical lines is right
                    Some(p) => assert!(
                        (got.min(p)..=got.max(p)).all(|i| lines[i] == anchor_text),
                        "round {round}: {old:?} → {new:?}, {now:?}, true line {}",
                        p + 1
                    ),
                    // deleted: pointing at an identical line is all one could ask
                    None => assert_eq!(lines[got], anchor_text, "round {round}: {now:?}"),
                }
            }
        }
        assert!(claimed > 300, "the test should exercise claims, got {claimed}");
    }

    #[test]
    fn large_files_stay_within_budget() {
        let old = (0..10_000).fold(String::new(), |mut s, i| {
            let _ = writeln!(s, "Line number {i} of the file.");
            s
        });
        let new = old.replace("Line number 5000 of", "Line number 5000 (edited) of");
        let new = format!("// header\n{new}");
        // best of five: other tests run in parallel; a run over the diff budget
        // may only answer "uncertain", never a wrong line
        let mut best = Duration::MAX;
        for _ in 0..5 {
            let start = Instant::now();
            let now = remap(&old, &new, 8000, 8001);
            best = best.min(start.elapsed());
            assert!(
                at(now) == (Status::Moved, 8001, 8002) || now.status == Status::Uncertain,
                "{now:?}"
            );
        }
        // the Windows runners are slower
        let budget = Duration::from_millis(if cfg!(windows) { 80 } else { 40 });
        assert!(best < budget, "took {best:?}");
    }
}
