//! Selene, a Subversion client.

mod lines;
mod merge;
pub mod recent;
pub mod svn;
mod ui;
mod when;

use nsh_core::{element::Root, prelude::*};

pub use ui::App;

/// Names Selene to Windows, and its settings folder: `%APPDATA%\app.selene.svn`.
pub const APP_ID: &str = "app.selene.svn";

/// The app to run. Without the id, NSH keeps the settings in a folder that every
/// app without one shares.
pub fn root() -> Root {
    Root::of::<App>().app_id(APP_ID)
}

/// The set `nsh` reads the root component from (`nsh.json` `"root"`).
#[native_module("selene/native")]
fn native(registry: &mut Registry) {
    registry.register::<App>();
}
