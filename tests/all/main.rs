//! Every test in one program: each program would hold its own copy of NSH, which
//! costs disk space, memory and time to link.
//!
//! One file of them: `cargo test --test all log_ui::`.

mod common;

mod app;
mod auth;
mod auth_ui;
mod backend;
mod cleanup;
mod commit;
mod conflict;
mod ignore;
mod locks;
mod log;
mod log_ui;
mod recycle;
mod resolve;
mod revert;
mod revert_ui;
mod tools_ui;
mod trust;
mod update;
