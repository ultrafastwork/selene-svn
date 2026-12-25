//! Ultra SVN, a Subversion client.

mod lines;
mod merge;
pub mod recent;
pub mod svn;
mod ui;
mod when;

use std::path::PathBuf;

use nsh_core::{element::Root, prelude::*};

pub use ui::{App, AppProps};

/// Names Ultra SVN to Windows, and its settings folder: `%APPDATA%\app.ultra.svn`.
pub const APP_ID: &str = "app.ultra.svn";

/// The app to run. Without the id, NSH keeps the settings in a folder that every
/// app without one shares.
///
/// `settings` is the folder where Subversion's settings and sign-ins are, if it is not
/// the user's own.
pub fn root(settings: Option<PathBuf>) -> Root {
    let settings = settings.map(|folder| SharedString::from(folder.display().to_string()));
    Root::new::<App>(move || AppProps {
        settings: Prop::new(settings.clone()),
    })
    .app_id(APP_ID)
}

/// The set `nsh` reads the root component from (`nsh.json` `"root"`).
#[native_module("ultra-svn/native")]
fn native(registry: &mut Registry) {
    registry.register::<App>();
}
