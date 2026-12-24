//! Selene's colors, each with a light and a dark value.

use nsh_base::DiffViewClasses;
use nsh_core::prelude::*;

use crate::svn::ChangeKind;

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
    classes
}
