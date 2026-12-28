//! The area a terminal is drawn in, which a screen reader finds as a terminal with text.
use gtk::{accessible::Property, glib, prelude::*, subclass::prelude::*};
use kajo_client_core::{
    reader::{Cell, Change, Page, Unit},
    view::PaintedRow,
};
use std::{cell::RefCell, ops::Range, sync::Arc};

glib::wrapper! {
    pub struct Screen(ObjectSubclass<imp::Screen>)
        @extends gtk::DrawingArea, gtk::Widget,
        @implements gtk::Accessible, gtk::AccessibleText, gtk::Buildable, gtk::ConstraintTarget;
}

/// What is in view: the rows, the cursor if it is there, and the selection.
#[derive(Default)]
pub struct Shown {
    pub rows: Vec<Arc<PaintedRow>>,
    pub cursor: Option<Cell>,
    pub selection: Option<(Cell, Cell)>,
}

impl Shown {
    /// Rows that did not change are the same ones.
    fn is(&self, other: &Self) -> bool {
        (self.cursor, self.selection) == (other.cursor, other.selection)
            && self.rows.len() == other.rows.len()
            && self
                .rows
                .iter()
                .zip(&other.rows)
                .all(|(a, b)| Arc::ptr_eq(a, b))
    }
}

fn count(at: usize) -> u32 {
    at.try_into().unwrap_or(u32::MAX)
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Screen {
        pub shown: RefCell<Shown>,
        pub page: RefCell<Page>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Screen {
        const NAME: &'static str = "KajoScreen";
        type Type = super::Screen;
        type ParentType = gtk::DrawingArea;
        type Interfaces = (gtk::AccessibleText,);

        fn class_init(class: &mut Self::Class) {
            class.set_accessible_role(gtk::AccessibleRole::Terminal);
        }
    }

    impl ObjectImpl for Screen {}
    impl WidgetImpl for Screen {}
    impl DrawingAreaImpl for Screen {}

    // Each method is here: the binding looks for a missing one in the parent class, which
    // has none.
    impl AccessibleTextImpl for Screen {
        fn attributes(
            &self,
            _: u32,
        ) -> Vec<(gtk::AccessibleTextRange, glib::GString, glib::GString)> {
            vec![]
        }

        fn default_attributes(&self) -> Vec<(glib::GString, glib::GString)> {
            vec![]
        }

        fn caret_position(&self) -> u32 {
            count(self.page.borrow().caret)
        }

        fn contents(&self, start: u32, end: u32) -> Option<glib::Bytes> {
            let text = self.page.borrow().text(start as usize..end as usize);
            Some(glib::Bytes::from_owned(text))
        }

        fn contents_at(
            &self,
            offset: u32,
            granularity: gtk::AccessibleTextGranularity,
        ) -> Option<(u32, u32, glib::Bytes)> {
            let unit = match granularity {
                gtk::AccessibleTextGranularity::Character => Unit::Character,
                gtk::AccessibleTextGranularity::Word => Unit::Word,
                _ => Unit::Line,
            };
            let page = self.page.borrow();
            let Range { start, end } = page.around(offset as usize, unit);
            let text = glib::Bytes::from_owned(page.text(start..end));
            Some((count(start), count(end), text))
        }

        fn selection(&self) -> Vec<gtk::AccessibleTextRange> {
            let selection = self.page.borrow().selection.clone();
            selection
                .map(|range| gtk::AccessibleTextRange::new(range.start, range.len()))
                .into_iter()
                .collect()
        }
    }
}

impl Screen {
    pub fn new(name: &str) -> Self {
        let screen: Self = glib::Object::builder()
            .property("focusable", true)
            .property("vexpand", true)
            .build();
        screen.update_property(&[Property::Label(name), Property::MultiLine(true)]);
        screen
    }

    /// Tell a screen reader what changed since the last time. It asks for the text while it
    /// is told, so nothing stays borrowed then.
    pub fn show(&self, shown: Shown) {
        let imp = self.imp();
        if imp.shown.borrow().is(&shown) {
            return;
        }
        let next = Page::new(&shown.rows, shown.cursor, shown.selection);
        imp.shown.replace(shown);
        let changes = imp.page.borrow().changes(&next);
        for Change { at, gone, new } in changes {
            let tell = |change, characters| {
                self.update_contents(change, count(at), count(at + characters));
            };
            if gone > 0 {
                tell(gtk::AccessibleTextContentChange::Remove, gone);
            }
            imp.page.borrow_mut().splice(at, gone, &new);
            if !new.is_empty() {
                tell(gtk::AccessibleTextContentChange::Insert, new.len());
            }
        }
        let (caret, selection) = (next.caret, next.selection.clone());
        let last = imp.page.replace(next);
        if last.caret != caret {
            self.update_caret_position();
        }
        if last.selection != selection {
            self.update_selection_bound();
        }
    }
}

/// Reads a running terminal over the accessibility bus, as a screen reader does.
#[cfg(test)]
#[test]
#[ignore = "needs dbus-run-session, xvfb-run and at-spi2-core"]
fn gtk_screen_reader() {
    use std::{os::unix::fs::DirBuilderExt, process::Command};
    // Never talk to the developer's screen reader. Its bus has a socket in the runtime
    // folder, so this has one of its own.
    if std::env::var_os("KAJO_READER_CHILD").is_none() {
        let folder = std::env::temp_dir().join(format!("kajo-reader-{}", std::process::id()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&folder)
            .unwrap();
        let status = Command::new("dbus-run-session")
            .args(["--", "xvfb-run", "-a"])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "screen::gtk_screen_reader",
                "--nocapture",
            ])
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .env_remove("AT_SPI_BUS_ADDRESS")
            .env_remove("GTK_A11Y")
            .env("GDK_BACKEND", "x11")
            .env("XDG_RUNTIME_DIR", &folder)
            .env("KAJO_READER_CHILD", "1")
            .status();
        std::fs::remove_dir_all(&folder).unwrap();
        let status = status.unwrap();
        assert!(status.success());
        return;
    }
    gtk::init().unwrap();
    glib::MainContext::default().block_on(read_a_terminal());
}

#[cfg(test)]
async fn read_a_terminal() {
    use crate::{Input, Pane, Source};
    use gtk::gio;
    use std::{process::Command, rc::Rc, time::Duration};

    const TEXT: &str = "org.a11y.atspi.Text";
    let call = async |bus: &gio::DBusConnection,
                      (name, path): (&str, &str),
                      (interface, method): (&str, &str),
                      arguments: Option<glib::Variant>| {
        let flags = gio::DBusCallFlags::NONE;
        bus.call_future(
            Some(name),
            path,
            interface,
            method,
            arguments.as_ref(),
            None,
            flags,
            3000,
        )
        .await
    };
    let session = gio::bus_get_future(gio::BusType::Session).await.unwrap();
    let launcher = ("org.a11y.Bus", "/org/a11y/bus");
    let address = call(&session, launcher, ("org.a11y.Bus", "GetAddress"), None).await;
    let (address,) = address.unwrap().get::<(String,)>().unwrap();
    let flags = gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
        | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION;
    let bus = gio::DBusConnection::for_address_future(&address, flags, None)
        .await
        .unwrap();

    // Forty columns and ten rows, less if the font is large.
    let mut cmd = Command::new("/bin/sh");
    let script = "printf '\\033[8msecret\\033[0m.\\r\\none two\\r\\n$ '; read a; \
                  seq 1 200; printf READY; read a; printf 'more\\r\\nlast'; read a";
    cmd.args(["-c", script]);
    let pane = Pane::open(Source::Shell(cmd), crate::Look::default(), |_| ()).unwrap();
    let window = gtk::Window::builder()
        .default_width(400)
        .default_height(200)
        .child(pane.widget())
        .build();
    window.present();

    // Down from the desktop's list of programs, which has only this one.
    let sleep = || glib::timeout_future(Duration::from_millis(20));
    let find = async || -> Option<(String, String)> {
        let root = ("org.a11y.atspi.Registry", "/org/a11y/atspi/accessible/root");
        let mut left = vec![(root.0.to_owned(), root.1.to_owned())];
        while let Some((name, path)) = left.pop() {
            let at = (&*name, &*path);
            let accessible = "org.a11y.atspi.Accessible";
            let role = call(&bus, at, (accessible, "GetRoleName"), None)
                .await
                .ok()?;
            if role.get::<(String,)>()?.0 == "terminal" {
                return Some((name, path));
            }
            let children = call(&bus, at, (accessible, "GetChildren"), None)
                .await
                .ok()?;
            let children = children.child_value(0);
            left.extend(children.iter().filter_map(|child| {
                Some((
                    child.child_value(0).str()?.into(),
                    child.child_value(1).str()?.into(),
                ))
            }));
        }
        None
    };
    let mut found = None;
    for _ in 0..400 {
        found = find().await;
        if found.is_some() {
            break;
        }
        sleep().await;
    }
    let (name, path) = found.expect("no terminal for a screen reader");
    let at = (&*name, &*path);
    let ask = async |method: &str, arguments: Option<glib::Variant>| {
        call(&bus, at, (TEXT, method), arguments).await.unwrap()
    };
    let property = async |interface: &str, name: &str| {
        let get = ("org.freedesktop.DBus.Properties", "Get");
        let value = call(&bus, at, get, Some((interface, name).to_variant()))
            .await
            .unwrap();
        value.child_value(0).as_variant().unwrap()
    };
    let text = async || {
        let text = ask("GetText", Some((0, -1).to_variant())).await;
        text.get::<(String,)>().unwrap().0
    };
    let caret = async || property(TEXT, "CaretOffset").await.get::<i32>().unwrap();
    let around = async |offset: i32, unit: u32| {
        let text = ask("GetStringAtOffset", Some((offset, unit).to_variant())).await;
        text.get::<(String, i32, i32)>().unwrap()
    };

    // What it hears from now on.
    let heard = Rc::new(RefCell::new(Vec::<String>::new()));
    let hears = heard.clone();
    let events = Some("org.a11y.atspi.Event.Object");
    let flags = gio::DBusSignalFlags::NONE;
    let _listening = bus.signal_subscribe(
        Some(&name),
        events,
        None,
        Some(&path),
        None,
        flags,
        move |_, _, _, _, signal, body| {
            let word = |at: usize| body.child_value(at).str().unwrap_or_default().to_owned();
            hears.borrow_mut().push(match signal {
                "TextChanged" => {
                    let text = body.child_value(3).as_variant().unwrap();
                    format!("{} {}", word(0), text.str().unwrap())
                }
                "TextCaretMoved" => format!("caret {}", body.child_value(1).get::<i32>().unwrap()),
                _ => signal.into(),
            });
        },
    );
    let hear = async |last: &str| {
        for _ in 0..200 {
            if heard.borrow().iter().any(|event| event == last) {
                break;
            }
            sleep().await;
        }
        let events = heard.take();
        assert!(
            events.iter().any(|event| event == last),
            "no {last:?} in {events:?}"
        );
        events
    };

    for _ in 0..200 {
        if text().await.ends_with("$ ") {
            break;
        }
        sleep().await;
    }
    // What a program hides on the screen stays hidden.
    assert_eq!(text().await, "      .\none two\n$ ");
    assert_eq!(
        property("org.a11y.atspi.Accessible", "Name").await.str(),
        Some("Terminal")
    );
    assert_eq!(
        property(TEXT, "CharacterCount").await.get::<i32>(),
        Some(18)
    );
    assert_eq!(caret().await, 18);
    assert_eq!(around(8, 1).await, ("one ".into(), 8, 12));
    assert_eq!(around(13, 3).await, ("one two\n".into(), 8, 16));
    assert_eq!(around(18, 3).await, ("$ ".into(), 16, 18));
    assert_eq!(around(18, 0).await, (String::new(), 18, 18));

    // Each letter as it is echoed.
    sleep().await;
    heard.take();
    pane.tx.offer(Input::Text(b"l".into()));
    assert_eq!(hear("caret 19").await, ["insert l", "caret 19"]);
    pane.tx.offer(Input::Text(b" ".into()));
    assert_eq!(hear("caret 20").await, ["insert  ", "caret 20"]);

    // A selection, and none.
    pane.visible.borrow_mut().selection = Some(((1, 4), (1, 6)));
    pane.area.queue_draw();
    hear("TextSelectionChanged").await;
    assert_eq!(
        ask("GetNSelections", None).await.get::<(i32,)>(),
        Some((1,))
    );
    let range = ask("GetSelection", Some((0,).to_variant())).await;
    assert_eq!(range.get::<(i32, i32)>(), Some((12, 15)));
    pane.visible.borrow_mut().selection = None;
    pane.area.queue_draw();
    hear("TextSelectionChanged").await;
    assert_eq!(
        ask("GetNSelections", None).await.get::<(i32,)>(),
        Some((0,))
    );

    // New lines move all the others up, and are the only ones told, in one part or more.
    let ends = async |end: &str| {
        for _ in 0..200 {
            if text().await.ends_with(end) {
                break;
            }
            sleep().await;
        }
        sleep().await;
        text().await
    };
    pane.tx.offer(Input::Text(b"\n".into()));
    let before = ends("199\n200\nREADY").await;
    heard.take();
    pane.tx.offer(Input::Text(b"\n".into()));
    let now = ends("\nmore\nlast").await;
    let told = |kind: &str| -> String {
        let heard = heard.borrow();
        heard
            .iter()
            .filter_map(|event| event.strip_prefix(kind))
            .collect()
    };
    assert_eq!(told("insert "), "\nmore\nlast");
    let gone = told("delete ");
    assert_eq!(gone.lines().count(), 2, "{gone}");
    assert_eq!(before + "\nmore\nlast", gone + &now);
    assert_eq!(caret().await as usize, now.chars().count());
}
