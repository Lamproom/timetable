//! Startup, the same as every drawer's (`bar_anchor::boot`): `--version`,
//! the application, one drawer at a time, SIGTERM, the daemon
//! subscription (`bar_anchor::link`) and a watch that reloads the drawer
//! when Timetable's config changes. The look is bar-anchor's
//! (`look::install` in the drawer).

use crate::drawer::{Drawer, Msg};
use bar_anchor::{boot, link};
use gtk::glib;
use gtk::prelude::*;
use timetable_core::protocol::{Event, Request, SubKind};

pub fn main() -> glib::ExitCode {
    if boot::version_flag("timetable-board", env!("CARGO_PKG_VERSION")) {
        return glib::ExitCode::SUCCESS;
    }
    // Non-unique: the daemon decides when a drawer starts, and a second one
    // (a dev build) must not hand itself to the first over D-Bus.
    let app = boot::application("io.github.nathanielinman.Timetable");
    boot::on_activate_once(&app, |app| {
        if !bar_anchor::drawer::layer_shell_available() {
            eprintln!("timetable-board: this compositor does not support wlr-layer-shell");
        }
        let (tx, rx) = async_channel::unbounded::<Msg>();
        let drawer = Drawer::new(app, tx.clone());
        // One drawer open at a time across the apps: another app's drawer
        // opening closes this one; ignored while closed so the main loop stays asleep.
        let drawers = boot::join_drawers_when("timetable", drawer.open_flag(), &tx, || {
            Msg::OtherDrawerOpened
        });
        drawer.enable_idle_exit(app, std::time::Duration::from_secs(600), || {
            // A copied link is this process's to hand over: it stays while
            // nothing else was copied.
            !gtk::gdk::Display::default().is_some_and(|d| d.clipboard().is_local())
        });
        {
            let (drawer, app) = (drawer.clone(), app.clone());
            boot::on_terminate(move || drawer.quit(&app));
        }
        // A dot-files link is followed, and an editor's save by rename seen.
        let watches = {
            let tx = tx.clone();
            boot::watch_files([timetable_core::paths::config_file()], move || {
                let _ = tx.send_blocking(Msg::Reload);
            })
        };
        let sock = timetable_core::paths::socket_path();
        let hello = serde_json::to_string(&Request::Subscribe {
            kind: SubKind::Board,
        })
        .unwrap_or_default();
        link::follow(
            "timetable-board",
            move || link::connect_unix(&sock, &hello),
            |line| serde_json::from_str::<Event>(line).ok(),
            move |l| tx.send_blocking(Msg::Link(l)).is_ok(),
        );
        boot::run_loop(rx, (drawers, watches), move |msg| drawer.handle(msg));
    });
    app.run_with_args::<&str>(&[])
}
