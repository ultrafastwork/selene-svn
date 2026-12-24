//! The result of a conflict while the user decides: the text, and where in it each
//! conflict is.

use std::{
    collections::{HashMap, VecDeque},
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
};

use crate::svn::{Choice, Part, Resolution, has_markers};

/// How many texts are remembered for undo and redo.
const REMEMBERED: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Nothing was decided. The original lines are in the text.
    Open,
    Chosen(Choice),
    ByHand,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Region {
    pub range: Range<usize>,
    pub state: State,
}

/// A replacement in the text as it was, in lines and UTF-16 columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub start: (u32, u32),
    pub end: (u32, u32),
    pub text: String,
}

/// What still has to happen before the result can be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Left {
    Nothing,
    Conflicts(usize),
    /// Lines that start or end a conflict are in the text.
    Markers,
}

#[derive(Debug)]
pub struct Merge {
    parts: Vec<Part>,
    text: String,
    regions: Vec<Region>,
    /// The regions of texts from before, by length and hash. The editor undoes the
    /// text, and this what was decided.
    remembered: VecDeque<((usize, u64), Vec<Region>)>,
}

impl Merge {
    pub fn new(parts: Vec<Part>) -> Merge {
        let mut text = String::new();
        let mut regions = Vec::new();
        for part in &parts {
            match part {
                Part::Same(same) => text.push_str(same),
                Part::Conflict { .. } => {
                    let start = text.len();
                    text.push_str(&filled(part, State::Open));
                    regions.push(Region {
                        range: start..text.len(),
                        state: State::Open,
                    });
                }
            }
        }
        Merge {
            parts,
            text,
            regions,
            remembered: VecDeque::new(),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn regions(&self) -> &[Region] {
        &self.regions
    }

    /// Whether anything was decided or typed.
    pub fn touched(&self) -> bool {
        self.regions.iter().any(|r| r.state != State::Open) || self.text != self.rendered()
    }

    pub fn left(&self) -> Left {
        let open = self.regions.iter().filter(|r| r.state == State::Open);
        match open.count() {
            // A choice is taken as it is, even with such lines in one of the texts.
            0 if (self.regions.is_empty() || self.choices().is_none())
                && has_markers(&self.text) =>
            {
                Left::Markers
            }
            0 => Left::Nothing,
            count => Left::Conflicts(count),
        }
    }

    /// What to write. The choices alone if nothing was typed: they keep every byte.
    pub fn resolution(&self) -> Resolution {
        match self.choices() {
            Some(choices) => Resolution::Choices(choices),
            None => Resolution::Text(self.text.clone()),
        }
    }

    fn choices(&self) -> Option<Vec<Choice>> {
        let choices = self.regions.iter().map(|region| match region.state {
            State::Chosen(choice) => Some(choice),
            _ => None,
        });
        let choices = choices.collect::<Option<Vec<_>>>()?;
        (self.text == self.rendered()).then_some(choices)
    }

    /// The text if nothing was typed outside the conflicts.
    fn rendered(&self) -> String {
        let mut text = String::with_capacity(self.text.len());
        let mut regions = self.regions.iter();
        for part in &self.parts {
            match part {
                Part::Same(same) => text.push_str(same),
                Part::Conflict { .. } => {
                    let region = regions.next().expect("a region for each conflict");
                    match region.state {
                        State::ByHand => text.push_str(&self.text[region.range.clone()]),
                        state => text.push_str(&filled(part, state)),
                    }
                }
            }
        }
        text
    }

    /// Puts `choice` in the places of the conflicts `which`, and returns the same
    /// edits for the editor.
    pub fn choose(&mut self, which: Range<usize>, choice: Choice) -> Vec<Edit> {
        self.remember();
        let conflicts = self
            .parts
            .iter()
            .filter(|part| matches!(part, Part::Conflict { .. }));
        let mut text = String::with_capacity(self.text.len());
        let mut edits = Vec::new();
        let mut done = 0;
        let mut place = Place::default();
        for (at, (region, part)) in self.regions.iter_mut().zip(conflicts).enumerate() {
            text.push_str(&self.text[done..region.range.start]);
            let old = region.range.clone();
            done = old.end;
            let start = text.len();
            if which.contains(&at) {
                region.state = State::Chosen(choice);
                let new = filled(part, region.state);
                if new != self.text[old.clone()] {
                    edits.push(Edit {
                        start: place.go_to(&self.text, old.start),
                        end: place.go_to(&self.text, old.end),
                        text: new.clone(),
                    });
                }
                text.push_str(&new);
            } else {
                text.push_str(&self.text[old]);
            }
            region.range = start..text.len();
        }
        text.push_str(&self.text[done..]);
        self.text = text;
        self.remember();
        edits
    }

    /// The editor's text is now `new`. Returns whether that is news.
    pub fn typed(&mut self, new: &str) -> bool {
        if new == self.text {
            return false;
        }
        if let Some(regions) = self.recall(new) {
            self.regions = regions;
            self.text = new.to_owned();
            return true;
        }
        let mut regions = self.regions.clone();
        // From the end, so the ranges before it still count.
        for (old, len) in changes(&self.text, new, &self.regions).into_iter().rev() {
            for region in &mut regions {
                follow(region, &old, len);
            }
        }
        let decided = |regions: &[Region]| -> Vec<State> {
            regions.iter().map(|region| region.state).collect()
        };
        let news = decided(&regions) != decided(&self.regions);
        if news {
            self.remember();
        }
        self.regions = regions;
        self.text = new.to_owned();
        if news {
            self.remember();
        }
        true
    }

    /// The lines of each region, from the first to the one after the last.
    pub fn lines(&self) -> Vec<Range<u32>> {
        let mut place = Place::default();
        let lines = self.regions.iter().map(|region| {
            let start = place.go_to(&self.text, region.range.start).0;
            let (line, column) = place.go_to(&self.text, region.range.end);
            start..if column > 0 { line + 1 } else { line }
        });
        lines.collect()
    }

    fn remember(&mut self) {
        let key = key(&self.text);
        self.remembered.retain(|(known, _)| *known != key);
        if self.remembered.len() == REMEMBERED {
            self.remembered.pop_front();
        }
        self.remembered.push_back((key, self.regions.clone()));
    }

    fn recall(&self, text: &str) -> Option<Vec<Region>> {
        // Most texts are of a length that was never there, and need no hash.
        if !self
            .remembered
            .iter()
            .any(|((len, _), _)| *len == text.len())
        {
            return None;
        }
        let key = key(text);
        let found = self.remembered.iter().find(|(known, _)| *known == key)?;
        Some(found.1.clone())
    }
}

/// The whole text of one side.
pub fn side(parts: &[Part], choice: Choice) -> String {
    let texts = parts.iter().map(|part| match part {
        Part::Same(same) => same.clone(),
        part => filled(part, State::Chosen(choice)),
    });
    texts.collect()
}

fn key(text: &str) -> (usize, u64) {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    (text.len(), hasher.finish())
}

fn filled(part: &Part, state: State) -> String {
    let Part::Conflict { mine, base, theirs } = part else {
        return String::new();
    };
    let join = |first: &str, second: &str| {
        let end = !first.is_empty() && !second.is_empty() && !first.ends_with('\n');
        format!("{first}{}{second}", if end { "\n" } else { "" })
    };
    match state {
        // Without lines there would be nothing to see.
        State::Open if base.is_empty() => "\n".to_owned(),
        State::Open | State::ByHand => base.clone(),
        State::Chosen(Choice::Mine) => mine.clone(),
        State::Chosen(Choice::Theirs) => theirs.clone(),
        State::Chosen(Choice::Both) => join(mine, theirs),
        State::Chosen(Choice::BothSwapped) => join(theirs, mine),
    }
}

/// A walk through a text that counts lines.
#[derive(Default)]
struct Place {
    at: usize,
    line: u32,
    line_start: usize,
}

impl Place {
    /// The line and UTF-16 column of `offset`, which is not before the last one.
    fn go_to(&mut self, text: &str, offset: usize) -> (u32, u32) {
        for (found, _) in text[self.at..offset].match_indices('\n') {
            self.line += 1;
            self.line_start = self.at + found + 1;
        }
        self.at = offset;
        let column = text[self.line_start..offset].encode_utf16().count();
        (self.line, column as u32)
    }
}

/// Moves `region` along with the replacement of `old` by `len` bytes.
fn follow(region: &mut Region, old: &Range<usize>, len: usize) {
    let Range { start, end } = region.range;
    let moved = |at: usize| at - old.len() + len;
    if old.start >= end {
        // After it, also right at its end.
    } else if old.end <= start && old.start < start {
        region.range = moved(start)..moved(end);
    } else {
        region.state = State::ByHand;
        region.range = match (old.start >= start, old.end <= end) {
            (true, true) => start..moved(end),
            (true, false) => start..old.start,
            (false, true) => old.start + len..moved(end),
            (false, false) => old.start + len..old.start + len,
        };
    }
}

/// What changed from `old` to `new`: ranges of `old`, and the lengths of what is there
/// now.
///
/// One edit can change many places, with more than one cursor or by replacing all. A
/// range from the first to the last of them would take the conflicts in between for
/// changed, so then the lines that are in both only once keep the places apart.
fn changes(old: &str, new: &str, regions: &[Region]) -> Vec<(Range<usize>, usize)> {
    let (old_range, new_range) = trimmed(old, new);
    let over = |r: &&Region| r.range.start < old_range.end && r.range.end > old_range.start;
    let first = regions.iter().find(over);
    let inside =
        first.is_none_or(|r| r.range.start <= old_range.start && r.range.end >= old_range.end);
    if inside {
        return vec![(old_range, new_range.len())];
    }
    // Whole lines.
    let start = old[..old_range.start].rfind('\n').map_or(0, |at| at + 1);
    let after = old[old_range.end..].find('\n').map(|at| at + 1);
    let after = after.unwrap_or(old.len() - old_range.end);
    let (old_end, new_end) = (old_range.end + after, new_range.end + after);
    let (before, now) = (&old[start..old_end], &new[start..new_end]);

    let places = |text: &str| {
        let mut at = 0;
        let lines = text.split_inclusive('\n').map(|line| {
            at += line.len();
            (at - line.len(), at)
        });
        lines.collect::<Vec<_>>()
    };
    let (before_lines, now_lines) = (places(before), places(now));
    let mut once: HashMap<&str, Option<usize>> = HashMap::new();
    for (start, end) in &now_lines {
        once.entry(&now[*start..*end])
            .and_modify(|found| *found = None)
            .or_insert(Some(*start));
    }
    let mut count: HashMap<&str, usize> = HashMap::new();
    for (start, end) in &before_lines {
        *count.entry(&before[*start..*end]).or_default() += 1;
    }
    let mut found = Vec::new();
    let (mut old_done, mut new_done) = (0, 0);
    let mut between = |old_part: Range<usize>, new_part: Range<usize>| {
        let (a, b) = trimmed(&before[old_part.clone()], &now[new_part]);
        if !a.is_empty() || !b.is_empty() {
            let at = start + old_part.start;
            found.push((at + a.start..at + a.end, b.len()));
        }
    };
    for (line_start, line_end) in before_lines {
        let line = &before[line_start..line_end];
        let same = once.get(line).copied().flatten();
        let Some(there) = same.filter(|there| *there >= new_done && count[line] == 1) else {
            continue;
        };
        between(old_done..line_start, new_done..there);
        (old_done, new_done) = (line_end, there + line.len());
    }
    between(old_done..before.len(), new_done..now.len());
    found
}

/// The ranges that are left without what `old` and `new` start and end with.
fn trimmed(old: &str, new: &str) -> (Range<usize>, Range<usize>) {
    let same = |a: &mut dyn Iterator<Item = (u8, u8)>| a.take_while(|(a, b)| a == b).count();
    let mut start = same(&mut old.bytes().zip(new.bytes()));
    while !old.is_char_boundary(start) {
        start -= 1;
    }
    let (old_rest, new_rest) = (&old[start..], &new[start..]);
    let mut end = same(&mut old_rest.bytes().rev().zip(new_rest.bytes().rev()));
    while !old.is_char_boundary(old.len() - end) {
        end -= 1;
    }
    (start..old.len() - end, start..new.len() - end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn same(text: &str) -> Part {
        Part::Same(text.into())
    }

    fn conflict(mine: &str, base: &str, theirs: &str) -> Part {
        Part::Conflict {
            mine: mine.into(),
            base: base.into(),
            theirs: theirs.into(),
        }
    }

    /// Two conflicts, with `a`, `b` and `c` around them.
    fn merge() -> Merge {
        Merge::new(vec![
            same("a\n"),
            conflict("m1\n", "o1\n", "t1\n"),
            same("b\n"),
            conflict("m2\n", "", "t2\n"),
            same("c\n"),
        ])
    }

    fn states(merge: &Merge) -> Vec<State> {
        merge.regions.iter().map(|r| r.state).collect()
    }

    fn texts(merge: &Merge) -> Vec<&str> {
        let texts = merge.regions.iter().map(|r| &merge.text[r.range.clone()]);
        texts.collect()
    }

    /// `edits` as an editor makes them.
    fn apply(text: &str, edits: &[Edit]) -> String {
        let offset = |(line, column): (u32, u32)| {
            let lines = text.split_inclusive('\n').take(line as usize);
            let start: usize = lines.map(str::len).sum();
            let units: Vec<u16> = text[start..].encode_utf16().take(column as usize).collect();
            start + String::from_utf16(&units).unwrap().len()
        };
        let mut out = text.to_owned();
        for edit in edits.iter().rev() {
            out.replace_range(offset(edit.start)..offset(edit.end), &edit.text);
        }
        out
    }

    #[test]
    fn choices_fill_the_text_and_the_editor_alike() {
        let mut merge = merge();
        assert_eq!(merge.text(), "a\no1\nb\n\nc\n");
        assert_eq!(merge.left(), Left::Conflicts(2));
        assert!(!merge.touched());
        assert_eq!(merge.lines(), [1..2, 3..4]);

        let before = merge.text().to_owned();
        let edits = merge.choose(0..2, Choice::Both);
        assert_eq!(merge.text(), "a\nm1\nt1\nb\nm2\nt2\nc\n");
        assert_eq!(apply(&before, &edits), merge.text());
        assert_eq!(merge.lines(), [1..3, 4..6]);
        assert_eq!(merge.left(), Left::Nothing);

        let before = merge.text().to_owned();
        let edits = merge.choose(1..2, Choice::BothSwapped);
        assert_eq!(merge.text(), "a\nm1\nt1\nb\nt2\nm2\nc\n");
        assert_eq!(apply(&before, &edits), merge.text());
        assert!(matches!(
            merge.resolution(),
            Resolution::Choices(c) if c == [Choice::Both, Choice::BothSwapped]
        ));
    }

    #[test]
    fn a_side_without_a_last_line_end_gets_one_in_between() {
        let mut merge = Merge::new(vec![conflict("m", "o", "t")]);
        merge.choose(0..1, Choice::Both);
        assert_eq!(merge.text(), "m\nt");
    }

    #[test]
    fn typing_moves_the_conflicts_and_changes_the_one_it_is_in() {
        let mut merge = merge();
        assert!(merge.typed("new\na\no1\nb\n\nc\n"));
        assert_eq!(texts(&merge), ["o1\n", "\n"]);
        assert_eq!(states(&merge), [State::Open; 2]);
        assert!(merge.touched());

        assert!(merge.typed("new\na\noh1\nb\n\nc\n"));
        assert_eq!(texts(&merge), ["oh1\n", "\n"]);
        assert_eq!(states(&merge), [State::ByHand, State::Open]);
        assert!(!merge.typed("new\na\noh1\nb\n\nc\n"));

        merge.choose(1..2, Choice::Theirs);
        assert_eq!(merge.text(), "new\na\noh1\nb\nt2\nc\n");
        assert_eq!(merge.left(), Left::Nothing);
        assert!(matches!(merge.resolution(), Resolution::Text(t) if t == merge.text()));
    }

    #[test]
    fn undo_opens_a_conflict_again() {
        let mut merge = merge();
        let first = merge.text().to_owned();
        merge.choose(0..1, Choice::Mine);
        let second = merge.text().to_owned();
        assert!(merge.typed(&first));
        assert_eq!(states(&merge), [State::Open; 2]);
        assert!(merge.typed(&second));
        assert_eq!(states(&merge), [State::Chosen(Choice::Mine), State::Open]);
        assert!(merge.typed("a\nm!1\nb\n\nc\n"));
        assert_eq!(states(&merge), [State::ByHand, State::Open]);
        assert!(merge.typed(&second));
        assert_eq!(states(&merge), [State::Chosen(Choice::Mine), State::Open]);
    }

    #[test]
    fn conflicts_between_two_cursors_stay_open() {
        let mut merge = merge();
        // The first and the last line, at once.
        assert!(merge.typed("a!\no1\nb\n\nc!\n"));
        assert_eq!(states(&merge), [State::Open; 2]);
        assert_eq!(texts(&merge), ["o1\n", "\n"]);
        assert_eq!(merge.left(), Left::Conflicts(2));
    }

    #[test]
    fn a_text_that_is_replaced_is_the_users() {
        let mut merge = merge();
        assert!(merge.typed("all new\n"));
        assert_eq!(states(&merge), [State::ByHand; 2]);
        assert_eq!(merge.left(), Left::Nothing);
        // The ranges are still in the text.
        merge.choose(0..2, Choice::Mine);
        assert_eq!(merge.text().matches('m').count(), 2);
    }

    #[test]
    fn every_edit_leaves_ranges_that_can_be_used() {
        // Every removal, and every removal with an insertion, of a text with letters
        // of more than one byte.
        let parts = || {
            vec![
                same("é\n"),
                conflict("日\n", "é\n", "本\n"),
                conflict("", "é\n", "x\n"),
                same("é"),
            ]
        };
        let text = Merge::new(parts()).text().to_owned();
        let places: Vec<_> = (0..=text.len())
            .filter(|at| text.is_char_boundary(*at))
            .collect();
        for from in &places {
            for to in places.iter().filter(|to| *to >= from) {
                for insert in ["", "è", "é\n", "\n\n"] {
                    let new = format!("{}{insert}{}", &text[..*from], &text[*to..]);
                    let mut merge = Merge::new(parts());
                    merge.typed(&new);
                    let [a, b] = merge.regions() else { panic!() };
                    assert!(a.range.end <= b.range.start, "{new:?}");
                    let before = merge.text().to_owned();
                    let edits = merge.choose(0..2, Choice::Theirs);
                    assert_eq!(apply(&before, &edits), merge.text(), "{new:?}");
                }
            }
        }
    }

    #[test]
    fn markers_left_in_the_text_stop_it() {
        let marked = "<<<<<<< .mine\nx\n";
        let mut merge = Merge::new(vec![same(marked)]);
        assert_eq!(merge.left(), Left::Markers);
        assert!(merge.typed("x\n"));
        assert_eq!(merge.left(), Left::Nothing);
        // One that was in the file before is the user's own.
        let mut merge = Merge::new(vec![same(marked), conflict("m\n", "o\n", "t\n")]);
        merge.choose(0..1, Choice::Mine);
        assert_eq!(merge.left(), Left::Nothing);
    }
}
