//! Synthetic two-pane native-presentation fixture; not a terminal emulator.
use super::{Client, Duration, Host, Server, thread};
use std::{
    ffi::{CString, c_char, c_int, c_void},
    ptr,
};
type Obj = *mut c_void;
#[link(name = "gtk-4")]
unsafe extern "C" {
    fn gtk_init();
    fn gtk_window_new() -> Obj;
    fn gtk_window_set_title(w: Obj, s: *const c_char);
    fn gtk_window_set_default_size(w: Obj, x: c_int, y: c_int);
    fn gtk_window_set_child(w: Obj, child: Obj);
    fn gtk_window_present(w: Obj);
    fn gtk_box_new(orientation: c_int, spacing: c_int) -> Obj;
    fn gtk_box_append(w: Obj, child: Obj);
    fn gtk_label_new(s: *const c_char) -> Obj;
    fn gtk_label_set_xalign(w: Obj, x: f32);
    fn gtk_label_set_text(w: Obj, s: *const c_char);
    fn gtk_label_set_selectable(w: Obj, selectable: c_int);
    fn gtk_widget_set_margin_start(w: Obj, n: c_int);
    fn gtk_widget_set_margin_top(w: Obj, n: c_int);
    fn gtk_paned_new(orientation: c_int) -> Obj;
    fn gtk_paned_set_start_child(p: Obj, c: Obj);
    fn gtk_paned_set_end_child(p: Obj, c: Obj);
    fn gtk_paned_set_position(p: Obj, x: c_int);
    fn gtk_widget_get_width(w: Obj) -> c_int;
    fn gtk_widget_get_height(w: Obj) -> c_int;
    fn gtk_widget_paintable_new(w: Obj) -> Obj;
    fn gtk_snapshot_new() -> Obj;
    fn gdk_paintable_snapshot(p: Obj, s: Obj, w: f64, h: f64);
    fn gtk_snapshot_free_to_node(s: Obj) -> Obj;
    fn gtk_native_get_renderer(w: Obj) -> Obj;
    fn gsk_renderer_render_texture(r: Obj, n: Obj, viewport: Obj) -> Obj;
    fn gdk_texture_save_to_png(t: Obj, path: *const c_char) -> c_int;
}
#[link(name = "glib-2.0")]
unsafe extern "C" {
    fn g_main_context_iteration(ctx: Obj, block: c_int) -> c_int;
}
fn pump() {
    for _ in 0..40 {
        unsafe { while g_main_context_iteration(ptr::null_mut(), 0) != 0 {} }
        thread::sleep(Duration::from_millis(4));
    }
}
fn label(s: &str) -> Obj {
    unsafe {
        let l = gtk_label_new(CString::new(s).unwrap().as_ptr());
        gtk_label_set_xalign(l, 0.);
        l
    }
}
fn panel(id: &str) -> (Obj, Obj) {
    unsafe {
        let b = gtk_box_new(1, 12);
        gtk_widget_set_margin_start(b, 16);
        gtk_widget_set_margin_top(b, 14);
        gtk_box_append(b, label(&format!("Pane {id}")));
        let l = label("");
        gtk_label_set_selectable(l, 1);
        gtk_box_append(b, l);
        (b, l)
    }
}
fn update(c: &mut Client, pane: &str, msg: &str, l: Obj) {
    assert!(msg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b' ')); // fixed synthetic text
    c.ok(&format!("send-keys -t {pane} -l '{msg}'"));
    c.until(pane, msg);
    let view = c.ok(&format!("capture-pane -p -t {pane}"));
    assert!(view.contains(msg));
    unsafe {
        gtk_label_set_text(l, CString::new(view.trim()).unwrap().as_ptr());
    }
}
pub fn run(png: &str) {
    let s = Server::new(Host { ssh: None });
    s.launch(&["/bin/cat"]);
    let mut c = s.attach(&[]);
    let right = c.ok("split-window -h -d -P -F '#{pane_id}' /bin/cat");
    assert_eq!(c.ok("list-panes -F '#{pane_id}'").lines().count(), 2);
    unsafe {
        gtk_init();
        let win = gtk_window_new();
        gtk_window_set_title(win, c"Kajo research: tmux control mode".as_ptr());
        gtk_window_set_default_size(win, 680, 190);
        let root = gtk_box_new(1, 10);
        gtk_window_set_child(win, root);
        let title = label("Execution research   /   native GTK presentation");
        gtk_widget_set_margin_start(title, 16);
        gtk_widget_set_margin_top(title, 16);
        gtk_box_append(root, title);
        let split = gtk_paned_new(0);
        let (a, la) = panel("%0");
        let (b, lb) = panel(&right);
        gtk_paned_set_start_child(split, a);
        gtk_paned_set_end_child(split, b);
        gtk_paned_set_position(split, 328);
        gtk_box_append(root, split);
        gtk_window_present(win);
        pump();
        update(&mut c, "%0", "synthetic input reached first PTY", la);
        update(&mut c, &right, "independent pane output arrived", lb);
        pump();
        let w = gtk_widget_get_width(win);
        let h = gtk_widget_get_height(win);
        let picture = gtk_widget_paintable_new(win);
        let snap = gtk_snapshot_new();
        gdk_paintable_snapshot(picture, snap, w as f64, h as f64);
        let n = gtk_snapshot_free_to_node(snap);
        assert!(!n.is_null());
        let tex = gsk_renderer_render_texture(gtk_native_get_renderer(win), n, ptr::null_mut());
        assert!(!tex.is_null());
        assert_ne!(
            gdk_texture_save_to_png(tex, CString::new(png).unwrap().as_ptr()),
            0
        );
        println!(
            "GTK4 native widget snapshot {w}x{h}; live marker observed separately on both pane IDs, no terminal rendering fidelity claim"
        );
    }
}
