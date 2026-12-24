//! Selene, a Subversion client.

pub mod recent;
pub mod svn;
mod ui;

use nsh_core::prelude::*;

pub use ui::App;

/// The set `nsh` reads the root component from (`nsh.json` `"root"`).
#[native_module("selene/native")]
fn native(registry: &mut Registry) {
    registry.register::<App>();
}
