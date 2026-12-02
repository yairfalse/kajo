#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("Use make run to start the native macOS app.");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
mod actions;
#[cfg(target_os = "linux")]
mod agents;
#[cfg(target_os = "linux")]
mod chrome;
#[cfg(target_os = "linux")]
mod events;
#[cfg(target_os = "linux")]
mod hints;
#[cfg(target_os = "linux")]
mod palette;
#[cfg(target_os = "linux")]
mod plugin_host;
#[cfg(target_os = "linux")]
mod plugin_setup;
#[cfg(target_os = "linux")]
mod plugin_ui;
#[cfg(target_os = "linux")]
mod return_pane;
#[cfg(target_os = "linux")]
mod terminal;
#[cfg(target_os = "linux")]
mod terminal_find;
#[cfg(target_os = "linux")]
mod terminal_settings;
#[cfg(target_os = "linux")]
mod ui;
#[cfg(target_os = "linux")]
mod workshop;
#[cfg(target_os = "linux")]
mod workshop_panel;
#[cfg(target_os = "linux")]
mod workspace_navigation;
#[cfg(target_os = "linux")]
mod workspace_state;

#[cfg(target_os = "linux")]
mod linux {
    use crate::workshop::{self, APP_ID};
    use gtk::{gio, glib, prelude::*};
    use kajo::{transport::Server, Locations};
    use std::{cell::Cell, rc::Rc};

    pub fn run() -> glib::ExitCode {
        let _ = kajo::transport::raise_open_file_limit();
        // An explicit data directory is an isolated profile, not the default window.
        let flags = if std::env::var_os("KAJO_DATA_DIR").is_some() {
            gio::ApplicationFlags::NON_UNIQUE
        } else {
            gio::ApplicationFlags::empty()
        };
        let app = gtk::Application::new(Some(APP_ID), flags);
        let failed = Rc::new(Cell::new(false));
        app.connect_activate({
            let failed = failed.clone();
            move |app| {
                if let Some(window) = app.active_window() {
                    window.present();
                    return;
                }
                // A new window must own the profile before starting its shell.
                // A remote default activation never reaches this branch.
                match Locations::resolve().and_then(|paths| {
                    let server = Server::bind(&paths.runtime)?;
                    let workspace = paths.workspace();
                    Ok((server, workspace, paths.data))
                }) {
                    Ok((server, workspace, data)) => workshop::open(app, server, workspace, data),
                    Err(error) => {
                        eprintln!("kajo: Workshop unavailable: {error}");
                        failed.set(true);
                        app.quit();
                    }
                }
            }
        });
        let status = app.run_with_args(&["kajo-desktop"]);
        if failed.get() {
            glib::ExitCode::FAILURE
        } else {
            status
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::{
        actions::apply_registry,
        hints::{intro_line, intro_wanted, KeyHints, INTRO_MARKER},
        palette::{self, Palette},
        plugin_host::repository_chooser,
    };
    use gtk::{gio, glib, prelude::*};
    use kajo::commands::{Chord, Platform, Registry};
    use kajo::plugin::{Bindings, Manifest, PluginCommand};
    use std::{
        cell::{Cell, RefCell},
        collections::BTreeSet,
        fs,
        os::unix::fs::DirBuilderExt,
        path::Path,
        process::Command,
        rc::Rc,
        time::{Duration, Instant},
    };

    #[test]
    fn every_command_runs_from_its_registry_keys_and_a_rebind_frees_the_old_one() {
        use kajo::plugin::{Context, OutputFormat};
        gtk::test_synced(|| {
            let app = gtk::Application::builder().build();
            let actions = gio::SimpleActionGroup::new();
            let ran = Rc::new(Cell::new(0));
            let entries = Rc::new(RefCell::new(vec![
                palette::Entry::new("New Shell", "", || {}),
                palette::Entry::new("Next Tab", "", || {}),
                palette::Entry::new("Show Review", "", {
                    let ran = ran.clone();
                    move || ran.set(ran.get() + 1)
                })
                .plugin("example.review", "show"),
            ]));
            let review = Manifest {
                version: 1,
                id: "example.review".into(),
                label: "Example".into(),
                executable: "/bin/cat".into(),
                arguments: vec![],
                output: OutputFormat::Json,
                commands: vec![PluginCommand {
                    id: "show".into(),
                    label: "Show Review".into(),
                    context: Context::None,
                    hidden: false,
                    confirm: false,
                }],
            };
            let available = ["builtin.new-shell", "builtin.next-tab"];
            let installed = RefCell::new(BTreeSet::new());
            let hints = KeyHints::default();
            let keys = |id: &str| -> Vec<Chord> {
                app.accels_for_action(&format!("win.{id}"))
                    .iter()
                    .map(|accel| Chord::parse(accel).unwrap())
                    .collect()
            };
            let chord = |text: &str| Chord::parse(text).unwrap();

            let mut registry = Registry::new(
                Platform::Linux,
                &available,
                std::slice::from_ref(&review),
                Bindings::new(),
            );
            apply_registry(&app, &actions, &registry, &entries, &installed, &hints);
            assert_eq!(keys("builtin.new-shell"), [chord("primary+shift+t")]);
            assert_eq!(keys("builtin.next-tab"), [chord("primary+shift+page_down")]);
            assert!(keys("example.review.show").is_empty());
            assert!(actions.has_action("example.review.show"));

            registry.set_bindings(
                [
                    ("builtin.new-shell".to_owned(), "primary+shift+y".to_owned()),
                    (
                        "example.review.show".to_owned(),
                        "primary+shift+t".to_owned(),
                    ),
                ]
                .into(),
            );
            apply_registry(&app, &actions, &registry, &entries, &installed, &hints);
            assert_eq!(keys("builtin.new-shell"), [chord("primary+shift+y")]);
            assert_eq!(
                keys("example.review.show"),
                [chord("primary+shift+t")],
                "a plugin command takes the key New Shell gave up"
            );
            actions.activate_action("example.review.show", None);
            assert_eq!(ran.get(), 1, "the plugin action runs its command");

            let without_plugin = Registry::new(
                Platform::Linux,
                &available,
                &[],
                registry.bindings().clone(),
            );
            apply_registry(
                &app,
                &actions,
                &without_plugin,
                &entries,
                &installed,
                &hints,
            );
            assert!(!actions.has_action("example.review.show"));
            assert!(keys("example.review.show").is_empty());
            assert_eq!(keys("builtin.new-shell"), [chord("primary+shift+y")]);
        });
    }

    fn repository(path: &Path) {
        fs::create_dir_all(path.join("src")).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &[
                "-c",
                "user.name=Kajo",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "start",
            ],
        ] {
            let status = Command::new("/usr/bin/git")
                .arg("-C")
                .arg(path)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success());
        }
    }

    #[test]
    fn the_keyboard_hint_shows_once_yields_to_status_and_got_it_is_remembered() {
        gtk::test_synced(|| {
            let data = std::env::temp_dir().join(format!("kajo-intro-{}", std::process::id()));
            fs::DirBuilder::new().mode(0o700).create(&data).unwrap();
            assert!(!intro_wanted(None, false), "no data directory, no hint");
            assert!(
                !intro_wanted(Some(&data), true),
                "isolated profiles skip it"
            );
            assert!(intro_wanted(Some(&data), false));

            let status = gtk::Label::new(None);
            let focused = Rc::new(Cell::new(false));
            let hints = KeyHints::default();
            let line = intro_line(&data, true, &status, &hints, {
                let focused = focused.clone();
                move || focused.set(true)
            });
            let shown = |line: &gtk::Box| {
                let mut texts = Vec::new();
                let mut button = None;
                let mut child = line.first_child();
                while let Some(widget) = child {
                    if let Some(found) = widget.downcast_ref::<gtk::Button>() {
                        button = Some(found.clone());
                    } else if let Some(label) = widget.downcast_ref::<gtk::Label>() {
                        texts.push(label.text().to_string());
                    } else if widget.is_visible() {
                        let mut part = widget.first_child();
                        let mut pair = Vec::new();
                        while let Some(label) = part.and_downcast::<gtk::Label>() {
                            pair.push(label.text().to_string());
                            part = label.next_sibling();
                        }
                        texts.push(pair.join(" "));
                    }
                    child = widget.next_sibling();
                }
                (texts.join(" · "), button)
            };
            let ids = [
                "builtin.new-shell",
                "builtin.split-terminal",
                "builtin.find-in-terminal",
            ];
            let mut registry = Registry::new(Platform::Linux, &ids, &[], Bindings::new());
            hints.show(&registry);
            let (texts, button) = shown(&line);
            assert_eq!(
                texts,
                "Ctrl+Shift+K commands · Ctrl+Shift+T new tab · Ctrl+Shift+D split · \
                 Ctrl+Shift+F find · settings in the palette"
            );
            registry.set_bindings(
                [
                    ("builtin.new-shell".to_owned(), "primary+shift+y".to_owned()),
                    ("builtin.find-in-terminal".to_owned(), String::new()),
                ]
                .into(),
            );
            hints.show(&registry);
            assert_eq!(
                shown(&line).0,
                "Ctrl+Shift+K commands · Ctrl+Shift+Y new tab · Ctrl+Shift+D split · \
                 settings in the palette",
                "hints follow a rebound key and hide a cleared one"
            );
            assert!(line.is_visible());
            status.set_text("Working…");
            assert!(!line.is_visible(), "a status message takes the line");
            status.set_text("");
            assert!(line.is_visible());

            button.expect("a Got it button").emit_clicked();
            assert!(!line.is_visible() && focused.get());
            let marker = fs::metadata(data.join(INTRO_MARKER)).unwrap();
            assert!(
                marker.is_file() && marker.len() == 0,
                "an empty marker file"
            );
            assert!(!intro_wanted(Some(&data), false), "dismissal persists");
            status.set_text("Later");
            status.set_text("");
            assert!(!line.is_visible(), "gone for good");
            fs::remove_dir_all(&data).unwrap();
        });
    }

    #[test]
    fn the_repository_chooser_lists_a_live_repo_then_a_recent_one_and_opens_the_choice() {
        gtk::test_synced(|| {
            let root = std::env::temp_dir().join(format!("kajo-chooser-{}", std::process::id()));
            fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
            let root = root.canonicalize().unwrap();
            let (live, recent, data) = (
                root.join("live-repo"),
                root.join("recent-repo"),
                root.join("data"),
            );
            repository(&live);
            repository(&recent);
            fs::DirBuilder::new().mode(0o700).create(&data).unwrap();
            kajo::navigation::remember(&data, recent.to_str().unwrap()).unwrap();

            let window = gtk::Window::new();
            let overlay = gtk::Overlay::new();
            overlay.set_child(Some(&gtk::Label::new(None)));
            window.set_child(Some(&overlay));
            window.present();
            let palette = Palette::install(&overlay, || {});
            let opened = Rc::new(RefCell::new(Vec::new()));
            // A shell in a subdirectory still names its repository.
            let shell = live.join("src").to_str().unwrap().to_owned();
            repository_chooser(
                &palette,
                &window,
                &data,
                vec![shell],
                &gtk::Label::new(None),
                Rc::new({
                    let opened = opened.clone();
                    move |root| opened.borrow_mut().push(root)
                }),
            );
            assert!(
                palette.is_open(),
                "the chooser opens before the list is ready"
            );
            let context = glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_secs(10);
            while palette.shown().len() < 3 {
                assert!(
                    Instant::now() < deadline,
                    "repositories were not listed: {:?}",
                    palette.shown()
                );
                while context.iteration(false) {}
                std::thread::sleep(Duration::from_millis(5));
            }
            let shown = palette.shown();
            let titles: Vec<_> = shown.iter().map(|(title, _)| title.as_str()).collect();
            assert_eq!(titles, ["live-repo", "recent-repo", "Choose Folder…"]);
            assert_eq!(
                shown[0].1,
                format!("main · {} · Open in a shell", live.display())
            );
            assert_eq!(shown[1].1, format!("main · {} · Recent", recent.display()));
            palette.activate_row(1);
            assert_eq!(*opened.borrow(), [recent.to_str().unwrap()]);
            assert!(!palette.is_open());
            window.close();
            fs::remove_dir_all(&root).unwrap();
        });
    }
}

#[cfg(target_os = "linux")]
fn main() -> gtk::glib::ExitCode {
    linux::run()
}
