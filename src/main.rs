//! Runs Selene on the machine's native backend: `selene-svn [folder]`.

#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

#[cfg(target_os = "linux")]
use nsh_platform_linux as platform;
#[cfg(target_os = "macos")]
use nsh_platform_macos as platform;
#[cfg(target_os = "windows")]
use nsh_platform_windows as platform;

fn main() -> impl std::process::Termination {
    env_logger::init();
    if let Some(folder) = std::env::args_os().nth(1) {
        selene_svn::recent::open_at_start(folder.into());
    }
    platform::run_app(
        platform::AppSource::Rust(platform::Root::of::<selene_svn::App>()),
        platform::AppOptions {
            title: "Selene".to_owned(),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            app_id: "app.selene.svn".to_owned(),
            size: (1200, 780),
            ..Default::default()
        },
    )
}
