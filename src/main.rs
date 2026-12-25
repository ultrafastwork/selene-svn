//! Runs Ultra SVN on the machine's native backend: `ultra-svn [folder]`.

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
        ultra_svn::recent::open_at_start(folder.into());
    }
    // For trying things out without the user's own settings and sign-ins.
    let settings = std::env::var_os("ULTRA_SVN_CONFIG_DIR").map(Into::into);
    platform::run_app(
        platform::AppSource::Rust(ultra_svn::root(settings)),
        platform::AppOptions {
            title: "Ultra SVN".to_owned(),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            app_id: ultra_svn::APP_ID.to_owned(),
            size: (1200, 780),
            ..Default::default()
        },
    )
}
