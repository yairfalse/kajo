//! Run only in a private Xvfb via the documented command. No host input or clipboard.
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    process::Command,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
type Obj = *mut c_void;
#[link(name = "gtk-4")]
unsafe extern "C" {
    fn gtk_init();
    fn gtk_window_new() -> Obj;
    fn gtk_window_set_title(w: Obj, t: *const c_char);
    fn gtk_window_set_child(w: Obj, c: Obj);
    fn gtk_window_present(w: Obj);
    fn gtk_window_destroy(w: Obj);
    fn gtk_picture_new_for_filename(s: *const c_char) -> Obj;
    fn gtk_picture_get_paintable(w: Obj) -> Obj;
    fn gdk_paintable_get_intrinsic_width(p: Obj) -> c_int;
    fn gdk_paintable_get_intrinsic_height(p: Obj) -> c_int;
    fn gtk_widget_set_focusable(w: Obj, f: c_int);
    fn gtk_widget_grab_focus(w: Obj) -> c_int;
    fn gtk_widget_get_mapped(w: Obj) -> c_int;
    fn gtk_widget_add_controller(w: Obj, c: Obj);
    fn gtk_event_controller_key_new() -> Obj;
    fn gtk_im_context_simple_new() -> Obj;
    fn gtk_im_context_set_client_widget(i: Obj, w: Obj);
    fn gtk_event_controller_key_set_im_context(c: Obj, i: Obj);
    fn gtk_im_context_focus_in(i: Obj);
    fn gtk_picture_set_alternative_text(w: Obj, s: *const c_char);
    fn gtk_accessible_update_property(w: Obj, first: c_int, ...);
    fn gtk_test_accessible_check_property(w: Obj, p: c_int, ...) -> *mut c_char;
}
#[link(name = "glib-2.0")]
unsafe extern "C" {
    fn g_main_context_iteration(c: Obj, block: c_int) -> c_int;
}
#[link(name = "gobject-2.0")]
unsafe extern "C" {
    fn g_signal_connect_data(
        o: Obj,
        s: *const c_char,
        h: *const c_void,
        data: Obj,
        destroy: Option<extern "C" fn(Obj, Obj)>,
        flags: c_int,
    ) -> usize;
    fn g_object_unref(o: Obj);
}
static PREEDIT: AtomicUsize = AtomicUsize::new(0);
static COMMITS: Mutex<Vec<String>> = Mutex::new(Vec::new());
extern "C" fn preedit(_: Obj, _: Obj) {
    PREEDIT.fetch_add(1, Ordering::Relaxed);
}
extern "C" fn commit(_: Obj, s: *const c_char, _: Obj) {
    let t = unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned();
    COMMITS.lock().unwrap().push(t);
}
fn main() {
    assert_eq!(
        std::env::var("KAJO_PRIVATE_XVFB").as_deref(),
        Ok("1"),
        "run only under a fresh xvfb-run"
    );
    let file = CString::new(std::env::args().nth(1).expect("probe image.png")).unwrap();
    let null = std::ptr::null_mut();
    unsafe {
        gtk_init();
        let w = gtk_window_new();
        let p = gtk_picture_new_for_filename(file.as_ptr());
        let image = gtk_picture_get_paintable(p);
        assert!(!image.is_null(), "GTK could not load image");
        let (width, height) = (
            gdk_paintable_get_intrinsic_width(image),
            gdk_paintable_get_intrinsic_height(image),
        );
        assert!(width > 0 && height > 0);
        let label = c"Attached terminal, test image";
        gtk_picture_set_alternative_text(p, label.as_ptr());
        // An image description alone did not set the LABEL in GTK 4.14's test context.
        gtk_accessible_update_property(p, 4, label.as_ptr(), -1i32);
        gtk_widget_set_focusable(p, 1);
        let ctl = gtk_event_controller_key_new();
        let im = gtk_im_context_simple_new();
        gtk_im_context_set_client_widget(im, p);
        g_signal_connect_data(
            im,
            c"commit".as_ptr(),
            commit as *const c_void,
            null,
            None,
            0,
        );
        g_signal_connect_data(
            im,
            c"preedit-changed".as_ptr(),
            preedit as *const c_void,
            null,
            None,
            0,
        );
        gtk_event_controller_key_set_im_context(ctl, im);
        gtk_widget_add_controller(p, ctl);
        gtk_window_set_child(w, p);
        gtk_window_set_title(w, c"Kajo synthetic B presenter".as_ptr());
        gtk_window_present(w);
        assert_ne!(gtk_widget_grab_focus(p), 0);
        gtk_im_context_focus_in(im);
        // GTK's local test accessibility context, not an external screen reader.
        let err = gtk_test_accessible_check_property(p, 4, label.as_ptr());
        assert!(err.is_null(), "GTK accessible label mismatch");
        let mut tx = Command::new("xdotool")
            .args([
                "search",
                "--sync",
                "--onlyvisible",
                "--name",
                "^Kajo synthetic B presenter$",
                "windowfocus",
                "--sync",
                "key",
                "--clearmodifiers",
                "ctrl+shift+u",
                "e",
                "9",
                "Return",
            ])
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && COMMITS.lock().unwrap().is_empty() {
            g_main_context_iteration(null, 0);
            thread::sleep(Duration::from_millis(1));
        }
        if tx.try_wait().unwrap().is_none() {
            if COMMITS.lock().unwrap().is_empty() {
                tx.kill().unwrap();
            }
        }
        assert!(tx.wait().unwrap().success());
        let count = PREEDIT.load(Ordering::Relaxed);
        let commits = COMMITS.lock().unwrap();
        assert_eq!(&*commits, &["é"]);
        assert!(count > 0);
        assert_ne!(gtk_widget_get_mapped(p), 0);
        println!(
            "GTK4 picture mapped, original {width}x{height}; accessible label matched GTK test context; XTEST Ctrl+Shift+u e 9 Return: {count} preedit changes, one commit U+00E9; attached PTY writes=0 (none wired)"
        );
        gtk_window_destroy(w);
        g_object_unref(im);
    }
}
