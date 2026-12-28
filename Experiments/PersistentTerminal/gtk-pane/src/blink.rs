//! The cursor blinks as the desktop's settings say, once it has been still for a moment,
//! and stops after a while. Then nothing wakes the pane.
use crate::Viewport;
use gtk::{glib, prelude::*};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};

pub(crate) struct Blink {
    area: glib::WeakRef<gtk::DrawingArea>,
    view: Rc<RefCell<Viewport>>,
    /// Since when nothing happened. Alone decides whether the cursor shows.
    still: Cell<Instant>,
    /// There is a timer. Never more than one, however much output there is.
    pub(crate) waiting: Cell<bool>,
    ended: Cell<bool>,
    /// The desktop's setting outlives the pane.
    setting: RefCell<Option<(gtk::Settings, glib::SignalHandlerId)>>,
    #[cfg(test)]
    pub(crate) runs: Cell<usize>,
}

impl Blink {
    pub(crate) fn new(area: &gtk::DrawingArea, view: &Rc<RefCell<Viewport>>) -> Rc<Self> {
        let blink = Rc::new(Self {
            area: area.downgrade(),
            view: view.clone(),
            still: Cell::new(Instant::now()),
            waiting: Cell::default(),
            ended: Cell::default(),
            setting: RefCell::default(),
            #[cfg(test)]
            runs: Cell::default(),
        });
        let (settings, weak) = (area.settings(), Rc::downgrade(&blink));
        let id = settings.connect_gtk_cursor_blink_notify(move |_| {
            if let Some(blink) = weak.upgrade() {
                blink.wake();
            }
        });
        blink.setting.replace(Some((settings, id)));
        blink
    }

    /// Something happened to the cursor or around it. It is whole again.
    pub(crate) fn wake(self: &Rc<Self>) {
        self.still.set(Instant::now());
        self.show(true);
        if !self.waiting.get() {
            self.turn();
        }
    }

    /// A key brings it back too, also where the program shows nothing for it.
    pub(crate) fn hear_keys(self: &Rc<Self>, area: &gtk::DrawingArea) {
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let blink = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, _, _, _| {
            if let Some(blink) = blink.upgrade() {
                blink.wake();
            }
            glib::Propagation::Proceed
        });
        area.add_controller(keys);
    }

    /// The program ended.
    pub(crate) fn end(&self) {
        self.ended.set(true);
        self.show(true);
    }

    fn show(&self, on: bool) {
        let was_off = std::mem::replace(&mut self.view.borrow_mut().off, !on);
        if was_off == on
            && let Some(area) = self.area.upgrade()
        {
            area.queue_draw();
        }
    }

    /// Show or hide the cursor, and come back when that changes.
    fn turn(self: &Rc<Self>) {
        #[cfg(test)]
        self.runs.set(self.runs.get() + 1);
        self.waiting.set(false);
        let Some(area) = self.area.upgrade() else {
            return;
        };
        let settings = area.settings();
        let half = (settings.gtk_cursor_blink_time() / 2).max(50) as u128;
        let rest = settings.gtk_cursor_blink_timeout().max(1) as u128 * 1000;
        let elapsed = self.still.get().elapsed();
        let still = elapsed.as_millis();
        let wanted = {
            let view = self.view.borrow();
            view.frame.blinks && view.frame.meta[5] == 1 && !view.hollow
        };
        if self.ended.get() || !settings.is_gtk_cursor_blink() || !wanted || still >= rest {
            return self.show(true);
        }
        let turns = still / half;
        self.show(turns.is_multiple_of(2));
        // GLib drops parts of a millisecond. Too early, it would only have to wait again.
        let next = ((turns + 1) * half).min(rest) as u64 + 1;
        let next = Duration::from_millis(next).saturating_sub(elapsed);
        self.waiting.set(true);
        let blink = Rc::downgrade(self);
        glib::timeout_add_local_once(next, move || {
            if let Some(blink) = blink.upgrade() {
                blink.turn();
            }
        });
    }
}

impl Drop for Blink {
    fn drop(&mut self) {
        if let Some((settings, id)) = self.setting.take() {
            settings.disconnect(id);
        }
    }
}
