//! Ultra SVN's colors, each with a light and a dark value.

use nsh_base::{DiffViewClasses, editor::EditorClasses};
use nsh_core::prelude::*;

use crate::{
    merge::State,
    svn::{ChangeKind, Choice},
};

pub fn background() -> AdaptiveColor {
    AdaptiveColor::rgb(0xffffff, 0x10131c)
}

/// The title bar and the list of changes.
pub fn panel() -> AdaptiveColor {
    AdaptiveColor::rgb(0xf5f6fb, 0x161a26)
}

pub fn border() -> AdaptiveColor {
    AdaptiveColor::rgb(0xe2e5ef, 0x262c3d)
}

/// What lies over the window while it asks something.
pub fn shade() -> AdaptiveColor {
    AdaptiveColor::rgb(0x1b2033, 0x05070c).opacity(0.5)
}

/// The outline of an empty checkbox, which has to be seen on its own.
pub fn control() -> AdaptiveColor {
    AdaptiveColor::rgb(0x858da3, 0x6c7590)
}

pub fn foreground() -> AdaptiveColor {
    AdaptiveColor::rgb(0x1b2033, 0xe7e9f3)
}

pub fn muted() -> AdaptiveColor {
    AdaptiveColor::rgb(0x5f6880, 0x939bb3)
}

pub fn hover() -> AdaptiveColor {
    AdaptiveColor::rgb(0xe9ebf5, 0x1e2333)
}

pub fn selected() -> AdaptiveColor {
    AdaptiveColor::rgb(0xdfe3fb, 0x2a3152)
}

pub fn accent() -> AdaptiveColor {
    AdaptiveColor::rgb(0x4a57d1, 0xa9b4ff)
}

pub fn on_accent() -> AdaptiveColor {
    AdaptiveColor::rgb(0xffffff, 0x141833)
}

pub fn added() -> AdaptiveColor {
    AdaptiveColor::rgb(0x1a7f43, 0x5fd391)
}

pub fn deleted() -> AdaptiveColor {
    AdaptiveColor::rgb(0xc2303f, 0xff8791)
}

/// My side of a conflict.
pub fn mine() -> AdaptiveColor {
    accent()
}

/// Their side of a conflict.
pub fn theirs() -> AdaptiveColor {
    AdaptiveColor::rgb(0x0f766e, 0x5cd6c8)
}

pub fn change(kind: ChangeKind) -> AdaptiveColor {
    match kind {
        ChangeKind::Added => added(),
        ChangeKind::Deleted | ChangeKind::Missing | ChangeKind::Conflicted => deleted(),
        ChangeKind::Modified | ChangeKind::Replaced => AdaptiveColor::rgb(0x9a5b00, 0xf0b562),
        ChangeKind::Properties => accent(),
        ChangeKind::Unversioned
        | ChangeKind::BesideConflict
        | ChangeKind::Obstructed
        | ChangeKind::Incomplete => muted(),
    }
}

/// The parts of a diff that would be the default theme's gray, in the colors of
/// [`panel`], [`hover`] and [`muted`].
pub fn diff() -> DiffViewClasses {
    let mut classes = DiffViewClasses::default();
    classes.gutter = Some("bg-[#f5f6fb] dark:bg-[#161a26]".into());
    classes.filler = Some("bg-[#f5f6fb] dark:bg-[#161a26]".into());
    classes.separator = Some("bg-[#e9ebf5] dark:bg-[#1e2333]".into());
    classes.line_number = Some("text-[#5f6880] dark:text-[#939bb3]".into());
    // The button for the selected lines is placed from the left of their numbers.
    classes.add_annotation = Some("justify-start".into());
    classes
}

/// [`diff`] with the old side in the color of [`mine`] and the new one in that of
/// [`theirs`]: neither of them is a deletion.
pub fn conflict() -> DiffViewClasses {
    let mut classes = diff();
    classes.line_deleted = Some("bg-[#4a57d1]/10 dark:bg-[#a9b4ff]/10".into());
    classes.word_deleted = Some("bg-[#4a57d1]/20 dark:bg-[#a9b4ff]/25".into());
    classes.indicator_deleted = Some("bg-[#4a57d1] dark:bg-[#a9b4ff]".into());
    classes.line_number_deleted =
        Some("bg-[#4a57d1]/10 dark:bg-[#a9b4ff]/10 text-[#4a57d1] dark:text-[#a9b4ff]".into());
    classes.line_added = Some("bg-[#0f766e]/10 dark:bg-[#5cd6c8]/10".into());
    classes.word_added = Some("bg-[#0f766e]/20 dark:bg-[#5cd6c8]/25".into());
    classes.indicator_added = Some("bg-[#0f766e] dark:bg-[#5cd6c8]".into());
    classes.line_number_added =
        Some("bg-[#0f766e]/10 dark:bg-[#5cd6c8]/10 text-[#0f766e] dark:text-[#5cd6c8]".into());
    classes.annotation = Some("bg-[#f5f6fb] dark:bg-[#161a26]".into());
    classes
}

pub fn editor() -> EditorClasses {
    let mut classes = EditorClasses::default();
    classes.gutter = Some("bg-[#f5f6fb] dark:bg-[#161a26]".into());
    classes.line_number = Some("text-[#5f6880] dark:text-[#939bb3]".into());
    classes
}

/// The classes of a conflict's lines in the result, and of its mark at the edge.
pub fn region(state: State) -> (&'static str, &'static str) {
    match state {
        State::Open => (
            "bg-[#c2303f]/15 dark:bg-[#ff8791]/15",
            "bg-[#c2303f] dark:bg-[#ff8791]",
        ),
        State::Chosen(Choice::Mine) => (
            "bg-[#4a57d1]/10 dark:bg-[#a9b4ff]/10",
            "bg-[#4a57d1] dark:bg-[#a9b4ff]",
        ),
        State::Chosen(Choice::Theirs) => (
            "bg-[#0f766e]/10 dark:bg-[#5cd6c8]/10",
            "bg-[#0f766e] dark:bg-[#5cd6c8]",
        ),
        State::Chosen(_) | State::ByHand => (
            "bg-[#5f6880]/10 dark:bg-[#939bb3]/15",
            "bg-[#5f6880] dark:bg-[#939bb3]",
        ),
    }
}
