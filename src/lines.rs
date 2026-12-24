//! Which old lines stand beside which new ones, so that reverting a line that was picked
//! in the diff brings back the one that shows next to it.
//!
//! `DiffView` keeps this to itself. [`pairs`], [`align`], [`similarity`] and what they use
//! are adapted from `src/diff/model.rs` of `nsh-base` 0.10.1, Apache License 2.0. If the two
//! ever differ, a line brings back another line of the same block, and Undo still works.

use std::{cmp::Ordering, ops::Range};

use unicode_segmentation::UnicodeSegmentation;

use crate::svn::Swap;

/// Blocks with more lines than this on a side pair their lines in order.
const PAIR_CAP: usize = 64;
/// Lines less alike than this are not paired by similarity.
const SIMILAR: f32 = 0.4;

/// The swaps that take back the lines `picked` of one side: of the `old` one, or of the
/// new one. `hunks` are all the blocks of the diff, in order.
pub fn picked(
    hunks: &[Swap],
    (old, new): (&str, &str),
    is_old: bool,
    picked: Range<usize>,
) -> Vec<Swap> {
    let mut found: Vec<Swap> = Vec::new();
    for hunk in hunks {
        let side = if is_old { &hunk.old } else { &hunk.new };
        if side.start >= picked.end || side.end <= picked.start {
            continue;
        }
        let (mut old_at, mut new_at) = (hunk.old.start, hunk.new.start);
        for (one, other) in pairs(hunk, old, new) {
            let swap = Swap {
                old: old_at..old_at + usize::from(one),
                new: new_at..new_at + usize::from(other),
            };
            (old_at, new_at) = (swap.old.end, swap.new.end);
            let side = if is_old { &swap.old } else { &swap.new };
            if side.is_empty() || !picked.contains(&side.start) {
                continue;
            }
            match found.last_mut() {
                Some(last) if last.old.end == swap.old.start && last.new.end == swap.new.start => {
                    last.old.end = swap.old.end;
                    last.new.end = swap.new.end;
                }
                _ => found.push(swap),
            }
        }
    }
    found
}

/// The rows of `hunk` in a split view: whether each has an old line, and a new one.
fn pairs(hunk: &Swap, old: &str, new: &str) -> Vec<(bool, bool)> {
    let (n, m) = (hunk.old.len(), hunk.new.len());
    let anchors = if n == 0 || m == 0 || n.max(m) > PAIR_CAP || (n == 1 && m == 1) {
        Vec::new()
    } else {
        align(&lines(old, &hunk.old), &lines(new, &hunk.new))
    };
    let mut out = Vec::with_capacity(n.max(m));
    let (mut i, mut j) = (0, 0);
    let ends = anchors.iter().map(|&(x, y)| (x, y, true));
    for (x, y, anchor) in ends.chain([(n, m, false)]) {
        let (left, right) = (x - i, y - j);
        let both = left.min(right);
        out.extend(std::iter::repeat_n((true, true), both));
        out.extend(std::iter::repeat_n((true, false), left - both));
        out.extend(std::iter::repeat_n((false, true), right - both));
        if anchor {
            out.push((true, true));
        }
        (i, j) = (x + 1, y + 1);
    }
    out
}

fn lines<'a>(text: &'a str, range: &Range<usize>) -> Vec<&'a str> {
    text.split('\n')
        .skip(range.start)
        .take(range.len())
        .collect()
}

/// The pairs of lines that are alike enough, in order on both sides, with the most total
/// similarity.
fn align(a: &[&str], b: &[&str]) -> Vec<(usize, usize)> {
    let (n, m) = (a.len(), b.len());
    let ta: Vec<Vec<&str>> = a.iter().map(|line| content_tokens(line)).collect();
    let tb: Vec<Vec<&str>> = b.iter().map(|line| content_tokens(line)).collect();
    let width = m + 1;
    let mut score = vec![0.0_f32; (n + 1) * width];
    // 0: paired, 1: skip the old line, 2: skip the new line.
    let mut step = vec![0_u8; (n + 1) * width];
    for i in 1..=n {
        for j in 1..=m {
            let mut best = f32::NEG_INFINITY;
            let mut choice = 1;
            let alike = similarity(a[i - 1], b[j - 1], &ta[i - 1], &tb[j - 1]);
            if alike >= SIMILAR {
                best = score[(i - 1) * width + j - 1] + alike;
                choice = 0;
            }
            if score[(i - 1) * width + j] > best {
                best = score[(i - 1) * width + j];
                choice = 1;
            }
            if score[i * width + j - 1] > best {
                best = score[i * width + j - 1];
                choice = 2;
            }
            score[i * width + j] = best;
            step[i * width + j] = choice;
        }
    }
    let mut pairs = Vec::new();
    let (mut i, mut j) = (n, m);
    while i > 0 && j > 0 {
        match step[i * width + j] {
            0 => {
                pairs.push((i - 1, j - 1));
                i -= 1;
                j -= 1;
            }
            1 => i -= 1,
            _ => j -= 1,
        }
    }
    pairs.reverse();
    pairs
}

/// How alike two lines are, from 0 to 1: by what they start and end with, or by the words
/// they share.
fn similarity(a: &str, b: &str, ta: &[&str], tb: &[&str]) -> f32 {
    let (a, b) = (a.trim().as_bytes(), b.trim().as_bytes());
    if a == b {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let same = |(x, y): &(&u8, &u8)| x == y;
    let prefix = a.iter().zip(b).take_while(same).count();
    let rest = a.len().min(b.len()) - prefix;
    let ends = a.iter().rev().zip(b.iter().rev());
    let suffix = ends.take(rest).take_while(same).count();
    let affix = (prefix + suffix) as f32 / a.len().max(b.len()) as f32;
    if ta.is_empty() || tb.is_empty() {
        return affix;
    }
    let (mut left, mut right) = (ta, tb);
    let mut common = 0usize;
    while let ([x, xs @ ..], [y, ys @ ..]) = (left, right) {
        match x.cmp(y) {
            Ordering::Less => left = xs,
            Ordering::Greater => right = ys,
            Ordering::Equal => {
                common += 1;
                left = xs;
                right = ys;
            }
        }
    }
    affix.max((2 * common) as f32 / (ta.len() + tb.len()) as f32)
}

/// A line's words and signs in sorted order, including repeats.
fn content_tokens(line: &str) -> Vec<&str> {
    let mut tokens: Vec<&str> = Vec::new();
    let mut start = 0;
    let mut last = Class::Other;
    for (at, grapheme) in line.grapheme_indices(true) {
        let class = class_of(grapheme);
        if class != last || class == Class::Other {
            tokens.push(&line[start..at]);
            start = at;
        }
        last = class;
    }
    tokens.push(&line[start..]);
    tokens.retain(|token| !token.trim().is_empty());
    tokens.sort_unstable();
    tokens
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Word,
    Space,
    Other,
}

fn class_of(grapheme: &str) -> Class {
    let c = grapheme.chars().next().unwrap_or(' ');
    if c.is_whitespace() {
        Class::Space
    } else if (c.is_alphanumeric() || c == '_') && !is_wide_script(c) {
        Class::Word
    } else {
        Class::Other
    }
}

/// Scripts written without spaces between words: each character is a word.
fn is_wide_script(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30FF       // Hiragana, Katakana
        | 0x3400..=0x4DBF     // CJK Extension A
        | 0x4E00..=0x9FFF     // CJK Unified Ideographs
        | 0xAC00..=0xD7AF     // Hangul syllables
        | 0xF900..=0xFAFF     // CJK Compatibility Ideographs
        | 0x20000..=0x3FFFF) // CJK Extensions B and later
}

#[cfg(test)]
mod tests {
    use super::*;

    fn swap(old: Range<usize>, new: Range<usize>) -> Swap {
        Swap { old, new }
    }

    #[test]
    fn a_line_brings_back_the_one_beside_it() {
        // As in `pairs_find_the_line_most_alike` of `nsh-base`.
        let old = "x\nfn compute(values: &[u32]) -> u32 {\ny\n";
        let new = "x\nuse std::fmt;\n\nfn compute(values: &[u64]) -> u64 {\ny\n";
        let hunks = [swap(1..2, 1..4)];
        let of = |is_old, lines| picked(&hunks, (old, new), is_old, lines);
        assert_eq!(of(false, 3..4), [swap(1..2, 3..4)]);
        assert_eq!(of(true, 1..2), [swap(1..2, 3..4)]);
        // Lines that were added only go away.
        assert_eq!(of(false, 1..3), [swap(1..1, 1..3)]);
        assert_eq!(of(false, 0..5), [swap(1..2, 1..4)]);
        // Nothing changed there.
        assert_eq!(of(false, 0..1), []);
        assert_eq!(of(true, 2..3), []);
    }

    #[test]
    fn deleted_lines_return_to_their_place() {
        let (old, new) = ("a\none\ntwo\nthree\nb\n", "a\nb\n");
        let hunks = [swap(1..4, 1..1)];
        let of = |lines| picked(&hunks, (old, new), true, lines);
        assert_eq!(of(2..3), [swap(2..3, 1..1)]);
        assert_eq!(of(1..4), [swap(1..4, 1..1)]);
    }

    #[test]
    fn a_selection_can_cover_several_blocks() {
        let (old, new) = ("a\nb\nc\nd\n", "A\nb\nC\nD\n");
        let hunks = [swap(0..1, 0..1), swap(2..4, 2..4)];
        let found = picked(&hunks, (old, new), false, 0..3);
        assert_eq!(found, [swap(0..1, 0..1), swap(2..3, 2..3)]);
    }

    #[test]
    fn long_blocks_pair_in_order() {
        let text = |word: &str| format!("{word}\n").repeat(100);
        let found = picked(
            &[swap(0..100, 0..100)],
            (&text("one"), &text("two")),
            false,
            70..72,
        );
        assert_eq!(found, [swap(70..72, 70..72)]);
    }

    #[test]
    fn words_and_signs_are_told_apart() {
        assert_eq!(
            content_tokens(" b_1 =a+a;"),
            ["+", ";", "=", "a", "a", "b_1"]
        );
        assert_eq!(content_tokens("日本"), ["日", "本"]);
        assert!(content_tokens("  ").is_empty());
    }
}
