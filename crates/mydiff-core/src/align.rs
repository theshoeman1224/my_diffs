//! Which left line sits next to which right line, including the user's pins.
//!
//! Without pins this is a line diff plus [`align_block`] for each changed block.
//! A pin ([`DiffOptions::align`]) says "these two lines belong together". The
//! diff got that line wrong, so its neighbours are usually wrong too. Moving
//! only the pinned line, or stopping at the first line that already matches
//! (often just a `}` or a blank line), would leave them to be fixed one by one.
//! So a pin repairs in three steps:
//!
//! 1. **Around it**, the whole enclosing block ([`block_around`]) is aligned by
//!    similarity, like one changed block. An exact-line diff is not enough here:
//!    it prefers identical boilerplate in a neighbouring block over the edited
//!    lines of this one.
//! 2. **Below the block**, everything is compared again, to the next pin or the
//!    end of the file.
//! 3. **Above the block**, pairs that still fit are kept, because they were not
//!    what the user complained about, and the rest is compared again.

use std::ops::Range;

use similar::{DiffOp, capture_diff_slices};

use crate::options::{Algorithm, DiffOptions};
use crate::text::{BlockItem, MAX_ALIGN_CELLS, Side, align_block};

use crate::{Error, Result};

/// Aligning by similarity is quadratic, so a long block is done in steps of this
/// many lines per side, working away from the pin.
const WINDOW: usize = MAX_ALIGN_CELLS.isqrt();
/// How much of a step to trust. Lines near its far edge may belong with lines
/// beyond it, so they are aligned again by the next step.
const TRUSTED: usize = WINDOW / 4 * 3;
/// Farthest from the pin that lines are aligned by similarity, which bounds the
/// time a pin can take. The line diff handles the rest.
const MAX_REACH: usize = 1000;

/// (left, right) indices of two lines shown side by side.
pub(crate) type Pair = (usize, usize);

/// Pins sorted by line. Fails if one uses line 0 or two contradict each other
/// (they share a line or cross).
pub(crate) fn sorted_pins(pins: &[Pair]) -> Result<Vec<Pair>> {
    let mut sorted = pins.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    if let Some((l, r)) = sorted.iter().find(|p| p.0 == 0 || p.1 == 0) {
        return Err(Error::Config(format!(
            "align {l}:{r}: line numbers start at 1"
        )));
    }
    if let Some(w) = sorted.windows(2).find(|w| conflicts(w[0], w[1])) {
        let ((a, b), (c, d)) = (w[0], w[1]);
        return Err(Error::Config(format!(
            "align {a}:{b} and {c}:{d} contradict each other: lines must stay in order on both sides"
        )));
    }
    Ok(sorted)
}

/// Whether two different pins cannot both hold: they share a line or cross.
pub fn conflicts(a: (usize, usize), b: (usize, usize)) -> bool {
    a != b && (a.0 == b.0 || a.1 == b.1 || (a.0 < b.0) != (a.1 < b.1))
}

/// Pair the compared lines of both sides. Indices are into [`Side::compared`]
/// and strictly increase on both sides.
pub(crate) fn align(l: &Side, r: &Side, opts: &DiffOptions) -> Result<Vec<Pair>> {
    let a = Aligner {
        l,
        r,
        lk: l.compared_keys(),
        rk: r.compared_keys(),
        opts,
    };
    let pins = a.pins()?;
    let end = (a.lk.len(), a.rk.len());
    let mut pairs = Vec::new();
    a.diff((0, 0), end, &mut pairs);
    for (k, &pin) in pins.iter().enumerate() {
        let floor = k.checked_sub(1).map_or((0, 0), |p| after(pins[p]));
        let ceil = pins.get(k + 1).copied().unwrap_or(end);
        a.realign(&mut pairs, pin, floor, ceil);
    }
    Ok(pairs)
}

fn after((i, j): Pair) -> Pair {
    (i + 1, j + 1)
}

struct Aligner<'s, 'a> {
    l: &'s Side<'a>,
    r: &'s Side<'a>,
    lk: Vec<&'s str>,
    rk: Vec<&'s str>,
    opts: &'s DiffOptions,
}

impl Aligner<'_, '_> {
    /// The pins as compared-line indices. A pin on a line that is currently
    /// ignored has nothing to align and is skipped.
    fn pins(&self) -> Result<Vec<Pair>> {
        let mut out = Vec::new();
        for (l, r) in sorted_pins(&self.opts.align)? {
            for (line, name, side) in [(l, "left", self.l), (r, "right", self.r)] {
                let len = side.raw.len();
                if line > len {
                    return Err(Error::Config(format!(
                        "align {l}:{r}: the {name} input has only {len} line{}",
                        if len == 1 { "" } else { "s" }
                    )));
                }
            }
            if let (Ok(i), Ok(j)) = (
                self.l.compared.binary_search(&(l - 1)),
                self.r.compared.binary_search(&(r - 1)),
            ) {
                out.push((i, j));
            }
        }
        Ok(out)
    }

    /// Line diff of `from..to` on both sides; similar lines between the equal
    /// ones are paired by [`align_block`].
    fn diff(&self, from: Pair, to: Pair, out: &mut Vec<Pair>) {
        let alg = match self.opts.algorithm {
            Algorithm::Myers => similar::Algorithm::Myers,
            Algorithm::Patience => similar::Algorithm::Patience,
        };
        // End of the last equal run: a changed block spans from here to the next one.
        let mut done = from;
        for op in capture_diff_slices(alg, &self.lk[from.0..to.0], &self.rk[from.1..to.1]) {
            if let DiffOp::Equal {
                old_index,
                new_index,
                len,
            } = op
            {
                let (i, j) = (from.0 + old_index, from.1 + new_index);
                self.similar(done, (i, j), out);
                out.extend((0..len).map(|k| (i + k, j + k)));
                done = (i + len, j + len);
            }
        }
        self.similar(done, to, out);
    }

    /// Pair the similar lines of `from..to` with [`align_block`].
    fn similar(&self, from: Pair, to: Pair, out: &mut Vec<Pair>) {
        let (old, new) = (&self.lk[from.0..to.0], &self.rk[from.1..to.1]);
        out.extend(
            align_block(old, new, self.opts.modify_threshold)
                .into_iter()
                .filter_map(|item| match item {
                    BlockItem::Modified(i, j) => Some((from.0 + i, from.1 + j)),
                    BlockItem::Removed(_) | BlockItem::Added(_) => None,
                }),
        );
    }

    /// Repair `pairs` around `pin` (see the module docs), leaving everything
    /// before `floor` alone and keeping the pin's block below `ceil`.
    fn realign(&self, pairs: &mut Vec<Pair>, pin: Pair, floor: Pair, ceil: Pair) {
        let block = self.block(pin, floor, ceil);
        let start = block.first().copied().unwrap_or(pin);
        // Pairs are ordered, so the ones that still fit are a prefix.
        pairs.truncate(pairs.partition_point(|p| p.0 < start.0 && p.1 < start.1));
        let kept = pairs.last().copied().map_or((0, 0), after);
        self.diff(kept, start, pairs);
        pairs.extend(&block);
        let done = pairs.last().copied().map_or((0, 0), after);
        self.diff(done, (self.lk.len(), self.rk.len()), pairs);
    }

    /// The pin and the lines of its block that go with it.
    fn block(&self, pin: Pair, floor: Pair, ceil: Pair) -> Vec<Pair> {
        let l = self.l.block(pin.0, floor.0..ceil.0);
        let r = self.r.block(pin.1, floor.1..ceil.1);
        let mut out = self.block_above(pin, (l.start, r.start));
        out.push(pin);
        self.block_below(after(pin), (l.end, r.end), &mut out);
        out
    }

    /// Align `from..end` by similarity, top to bottom.
    fn block_below(&self, mut from: Pair, end: Pair, out: &mut Vec<Pair>) {
        let end = (end.0.min(from.0 + MAX_REACH), end.1.min(from.1 + MAX_REACH));
        loop {
            let to = (end.0.min(from.0 + WINDOW), end.1.min(from.1 + WINDOW));
            let mut step = Vec::new();
            self.similar(from, to, &mut step);
            if to != end {
                step.retain(|p| p.0 < from.0 + TRUSTED && p.1 < from.1 + TRUSTED);
            }
            let Some(&last) = step.last() else {
                return;
            };
            out.extend(step);
            // Little matched: the sides have drifted apart, leave it to the line diff.
            if to == end || (last.0 - from.0).max(last.1 - from.1) < TRUSTED / 2 {
                return;
            }
            from = after(last);
        }
    }

    /// Align `start..to` by similarity, bottom to top.
    fn block_above(&self, mut to: Pair, start: Pair) -> Vec<Pair> {
        let start = (
            start.0.max(to.0.saturating_sub(MAX_REACH)),
            start.1.max(to.1.saturating_sub(MAX_REACH)),
        );
        let mut out = Vec::new();
        loop {
            let from = (
                start.0.max(to.0.saturating_sub(WINDOW)),
                start.1.max(to.1.saturating_sub(WINDOW)),
            );
            let mut step = Vec::new();
            self.similar(from, to, &mut step);
            if from != start {
                step.retain(|p| p.0 + TRUSTED >= to.0 && p.1 + TRUSTED >= to.1);
            }
            let Some(&first) = step.first() else {
                break;
            };
            out.extend(step.into_iter().rev());
            if from == start || (to.0 - first.0).max(to.1 - first.1) < TRUSTED / 2 {
                break;
            }
            to = first;
        }
        out.reverse();
        out
    }
}

impl Side<'_> {
    /// [`block_around`] compared line `pin`, as compared indices within `limit`.
    fn block(&self, pin: usize, limit: Range<usize>) -> Range<usize> {
        let raw = block_around(&self.raw, self.compared[pin]);
        let index = |line| self.compared.partition_point(|&c| c < line);
        index(raw.start).max(limit.start)..index(raw.end).min(limit.end)
    }
}

/// The lines that belong with line `pin` (a function, a config stanza, a
/// paragraph), read from the layout alone so it works for any language:
///
/// * Indented text: the line that opens the block (`pin` itself if the next
///   line is deeper, else the nearest shallower line above), every deeper line
///   below it, closing brackets, and comments or attributes directly above.
/// * Flat text: the paragraph, up to a blank line on each side.
/// * Flat text without blank lines has no blocks: only `pin`.
pub(crate) fn block_around(lines: &[&str], pin: usize) -> Range<usize> {
    let blank = |i: usize| lines[i].trim().is_empty();
    if blank(pin) {
        return pin..pin + 1;
    }
    let depth = |i: usize| indent(lines[i]);
    let starts = |i: usize, with: &[char]| lines[i].trim_start().starts_with(with);
    let closes = |i: usize| starts(i, &['}', ')', ']']);

    let below = |i: usize| (i + 1..lines.len()).find(|&n| !blank(n));
    // C style: the opening brace has its own line under the header.
    let brace = |i: usize| below(i).filter(|&n| depth(n) == depth(i) && starts(n, &['{']));

    let opens =
        !closes(pin) && (brace(pin).is_some() || below(pin).is_some_and(|n| depth(n) > depth(pin)));
    let head = if opens {
        Some(pin)
    } else {
        (0..pin).rev().filter(|&i| !blank(i)).find(|&i| {
            // A closing bracket belongs to the line it is level with.
            depth(i) < depth(pin) || (closes(pin) && !closes(i) && depth(i) == depth(pin))
        })
    };
    let Some(mut head) = head else {
        let start = (0..pin).rev().find(|&i| blank(i)).map_or(0, |i| i + 1);
        let end = (pin..lines.len())
            .find(|&i| blank(i))
            .unwrap_or(lines.len());
        let whole_text = !(0..start).chain(end..lines.len()).any(|i| !blank(i));
        return if whole_text { pin..pin + 1 } else { start..end };
    };
    if head > 0 && starts(head, &['{']) && !blank(head - 1) && brace(head - 1) == Some(head) {
        head -= 1;
    }
    let start = (0..head)
        .rev()
        .take_while(|&i| !blank(i) && depth(i) == depth(head) && starts(i, &['#', '/', '@']))
        .last()
        .unwrap_or(head);
    let body = brace(head).unwrap_or(head) + 1;
    let end = (body..lines.len())
        .filter(|&i| !blank(i))
        .take_while(|&i| depth(i) > depth(head) || (depth(i) == depth(head) && closes(i)))
        .last()
        .map_or(body, |i| i + 1);
    start..end
}

/// Width of a line's leading whitespace, with 4-column tab stops as displayed.
fn indent(line: &str) -> usize {
    let mut col = 0;
    for c in line.chars() {
        match c {
            '\t' => col += 4 - col % 4,
            c if c.is_whitespace() => col += 1,
            _ => break,
        }
    }
    col
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::normalize::LineNormalizer;

    const RUST: &str = "\
use std::io;

/// Adds.
#[inline]
fn add(a: i32) {
    if a > 0 {
        log();
    } else {
        warn();
    }

    done();
}
fn sub() {
    done();
}
";
    const YAML: &str = "\
services:
  - name: a
    port: 1
  - name: b
    port: 2
";
    const C: &str = "\
int f(void);
// Runs.
int run(int n)
{
    step();

    return n;
}
int last;
";
    const INI: &str = "[a]\nx = 1\ny = 2\n\n[b]\nx = 3\n";

    /// Line numbers are 1-based, both ends included.
    #[rstest]
    #[case::header_takes_body_and_docs(RUST, 5, 3, 13)]
    #[case::statement_takes_its_function(RUST, 12, 3, 13)]
    #[case::closing_brace_takes_its_function(RUST, 13, 3, 13)]
    #[case::inner_block_stays_inner(RUST, 6, 6, 10)]
    #[case::inner_statement(RUST, 9, 8, 10)]
    #[case::next_function_without_blank_line(RUST, 14, 14, 16)]
    #[case::top_level_line_is_its_paragraph(RUST, 1, 1, 1)]
    #[case::blank_line_is_alone(RUST, 2, 2, 2)]
    #[case::yaml_item(YAML, 2, 2, 3)]
    #[case::yaml_item_field(YAML, 5, 4, 5)]
    #[case::brace_on_its_own_line(C, 3, 2, 8)]
    #[case::pin_on_that_brace(C, 4, 2, 8)]
    #[case::statement_under_that_brace(C, 7, 2, 8)]
    #[case::closing_that_brace(C, 8, 2, 8)]
    #[case::flat_paragraph(INI, 2, 1, 3)]
    #[case::last_flat_paragraph(INI, 6, 5, 6)]
    #[case::flat_text_without_blank_lines("a\nb\nc\n", 2, 2, 2)]
    #[case::tabs_and_spaces("f:\n\tx\n    y\ng:\n", 2, 1, 3)]
    fn blocks(#[case] text: &str, #[case] pin: usize, #[case] first: usize, #[case] last: usize) {
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(block_around(&lines, pin - 1), first - 1..last);
    }

    #[rstest]
    #[case::ordered((1, 1), (2, 5), false)]
    #[case::same_pin((3, 4), (3, 4), false)]
    #[case::same_left((3, 4), (3, 5), true)]
    #[case::same_right((3, 4), (2, 4), true)]
    #[case::crossing((3, 4), (4, 2), true)]
    fn pins_conflict(#[case] a: Pair, #[case] b: Pair, #[case] expected: bool) {
        assert_eq!(conflicts(a, b), expected);
        assert_eq!(conflicts(b, a), expected);
    }

    #[rstest]
    #[case::zero(&[(0, 1)], "align 0:1: line numbers start at 1")]
    #[case::crossing(&[(5, 2), (1, 4)], "align 1:4 and 5:2 contradict each other")]
    fn impossible_pins_are_rejected(#[case] pins: &[Pair], #[case] message: &str) {
        let err = sorted_pins(pins).unwrap_err().to_string();
        assert!(err.contains(message), "{err}");
    }

    #[test]
    fn pins_may_come_in_any_order_and_repeat() {
        assert_eq!(
            sorted_pins(&[(5, 6), (1, 2), (5, 6)]).unwrap(),
            [(1, 2), (5, 6)]
        );
    }

    /// Where Beyond Compare's "Align With" leaves the lines, as its authors
    /// describe it: the two lines are forced together, then the lines that follow
    /// are realigned until one lands where it was before. This is a model of
    /// that description, to show the fixtures below are cases it cannot repair.
    fn rolling_repair(l: &Side, r: &Side, pin: Pair) -> Vec<Pair> {
        let opts = DiffOptions::default();
        let a = Aligner {
            l,
            r,
            lk: l.compared_keys(),
            rk: r.compared_keys(),
            opts: &opts,
        };
        let end = (a.lk.len(), a.rk.len());
        let mut before = Vec::new();
        a.diff((0, 0), end, &mut before);
        let mut below = Vec::new();
        a.diff(after(pin), end, &mut below);

        let mut out: Vec<Pair> = before
            .iter()
            .copied()
            .filter(|p| p.0 < pin.0 && p.1 < pin.1)
            .chain([pin])
            .collect();
        let stop = below.iter().position(|p| before.contains(p));
        out.extend(&below[..stop.unwrap_or(below.len())]);
        if let Some(stop) = stop {
            out.extend(before.iter().filter(|p| **p >= below[stop]));
        }
        out
    }

    /// A long function was edited, and a new one below has its exact old body.
    /// Every other line changed and every tenth is new, so each side drifts.
    #[rstest]
    #[case::from_the_top(1)]
    #[case::from_the_middle(200)]
    #[case::from_the_end(401)]
    fn one_pin_repairs_a_block_longer_than_a_window(#[case] pinned: usize) {
        let line = |i: usize| format!("    let v{i} = step(input, {});", i * 37 % 101);
        let mut left = vec!["fn old_name(input: &str) {".to_owned()];
        let mut right = vec!["fn different(ctx: Context, req: Request) {".to_owned()];
        let mut expected = vec![(0, 0)];
        for i in 0..400 {
            if i % 10 == 9 {
                right.push(format!("    trace(ctx.id(), {i});"));
            }
            expected.push((left.len(), right.len()));
            left.push(line(i));
            right.push(if i % 2 == 0 {
                line(i).replace("input", "ctx")
            } else {
                line(i)
            });
        }
        expected.push((left.len(), right.len()));
        left.push("}".to_owned());
        right.push("}".to_owned());
        right.push("fn new_helper(input: &str) {".to_owned());
        right.extend_from_slice(&left[1..]);

        let (left, right) = (left.join("\n"), right.join("\n"));
        let mut opts = DiffOptions::default();
        let norm = LineNormalizer::new(&opts).unwrap();
        let (l, r) = (Side::new(&left, &norm), Side::new(&right, &norm));
        assert_ne!(align(&l, &r, &opts).unwrap(), expected);
        let (a, b) = expected[pinned - 1];
        opts.align = vec![(a + 1, b + 1)];
        let mut pairs = align(&l, &r, &opts).unwrap();
        // The headers have too little in common to pair unless they are pinned.
        if pinned != 1 {
            pairs.insert(0, (0, 0));
        }
        assert_eq!(pairs, expected);
    }

    /// `wrong`: how many lines are misaligned without the pin, and how many
    /// still are after a rolling repair. `block` pairs line `block.0 + k` with
    /// `block.1 + k`.
    #[rstest]
    #[case::inserted_stanza(
        include_str!("../tests/fixtures/text/align_pin_inserted_stanza/left.txt"),
        include_str!("../tests/fixtures/text/align_pin_inserted_stanza/right.txt"),
        (9, 9), (1, 1, 15), (12, 10)
    )]
    #[case::old_body_in_new_function(
        include_str!("../tests/fixtures/text/align_pin_old_body_in_new_function/left.txt"),
        include_str!("../tests/fixtures/text/align_pin_old_body_in_new_function/right.txt"),
        (3, 3), (3, 3, 9), (9, 7)
    )]
    #[case::next_line_already_matches(
        include_str!("../tests/fixtures/text/align_pin_next_line_already_matches/left.txt"),
        include_str!("../tests/fixtures/text/align_pin_next_line_already_matches/right.txt"),
        (1, 1), (1, 1, 5), (4, 3)
    )]
    fn one_pin_repairs_what_a_rolling_repair_leaves_behind(
        #[case] left: &str,
        #[case] right: &str,
        #[case] pin: Pair,
        #[case] block: (usize, usize, usize),
        #[case] wrong: (usize, usize),
    ) {
        let mut opts = DiffOptions::default();
        let norm = LineNormalizer::new(&opts).unwrap();
        let (l, r) = (Side::new(left, &norm), Side::new(right, &norm));
        let still_wrong = |pairs: &[Pair]| {
            (0..block.2)
                .filter(|k| !pairs.contains(&(block.0 - 1 + k, block.1 - 1 + k)))
                .count()
        };
        let unpinned = still_wrong(&align(&l, &r, &opts).unwrap());
        let rolling = still_wrong(&rolling_repair(&l, &r, (pin.0 - 1, pin.1 - 1)));
        assert_eq!((unpinned, rolling), wrong);
        opts.align = vec![pin];
        assert_eq!(still_wrong(&align(&l, &r, &opts).unwrap()), 0);
    }
}
