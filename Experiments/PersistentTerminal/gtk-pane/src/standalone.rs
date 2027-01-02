//! Standalone window around one pane. No VTE parser or generated VT stream.
use gtk::{glib, prelude::*};
use kajo_gtk_pane::{Event, Pane, Source};
use std::io::{Error, Result};

fn attachment(args: &[std::ffi::OsString]) -> Result<Option<String>> {
    match args {
        [] => Ok(None),
        [flag, handle] if flag == "--attach" && !handle.is_empty() => handle
            .to_str()
            .map(|s| Some(s.to_owned()))
            .ok_or_else(|| Error::other("invalid attachment handle")),
        _ => Err(Error::other(
            "usage: kajo-gtk-pane [--attach HOST:RESOURCE:INCARNATION]",
        )),
    }
}

#[test]
fn a_malformed_attachment_never_launches_a_local_shell() {
    assert_eq!(attachment(&[]).unwrap(), None);
    for args in [
        vec!["--attach"],
        vec!["--attach", ""],
        vec!["typo", "id"],
        vec!["--attach", "id", "extra"],
    ] {
        let args: Vec<_> = args.into_iter().map(Into::into).collect();
        assert!(attachment(&args).is_err());
    }
    assert_eq!(
        attachment(&["--attach".into(), "id".into()])
            .unwrap()
            .as_deref(),
        Some("id")
    );
}

fn main() -> glib::ExitCode {
    match run() {
        Ok(()) => glib::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            glib::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let handle = attachment(&std::env::args_os().skip(1).collect::<Vec<_>>())?;
    let hosted = handle.is_some();
    gtk::init().map_err(Error::other)?;
    let window = gtk::Window::new();
    window.set_title(Some(if hosted {
        "Kajo · Connecting"
    } else {
        "Kajo · Direct"
    }));
    let loop_ = glib::MainLoop::new(None, false);
    let done = loop_.clone();
    let view = window.downgrade();
    let pane = Pane::open(
        handle.map_or_else(Source::shell, Source::Attached),
        kajo_gtk_pane::Look::default(),
        move |event| {
            let title = match event {
                Event::Started(_)
                | Event::Shell(_)
                | Event::Title(_)
                | Event::Bell
                | Event::Exited(_)
                | Event::Word(_)
                | Event::Open(_) => return,
                Event::Finished => return done.quit(),
                Event::Detach => {
                    if let Some(window) = view.upgrade() {
                        window.close();
                    }
                    return;
                }
                Event::Hosted => "Kajo · Hosted",
                Event::ReadOnly | Event::Again | Event::Refused(_) => "Kajo · Hosted — Read-only",
                Event::Unsure => "Kajo · Hosted — Read-only, last input may be partial",
                Event::Ended => "Kajo · Hosted — Ended",
            };
            if let Some(window) = view.upgrade() {
                window.set_title(Some(title));
            }
        },
    )?;
    let (w, h) = pane.cell();
    window.set_default_size(80 * w, 24 * h);
    window.set_child(Some(pane.widget()));
    let done = loop_.clone();
    window.connect_close_request(move |_| {
        done.quit();
        glib::Propagation::Proceed
    });
    window.present();
    pane.grab_focus();
    #[cfg(feature = "wayland-preview")]
    if !hosted {
        pane.start_preview();
    }
    loop_.run();
    window.set_child(None::<&gtk::Widget>);
    pane.close()
}
