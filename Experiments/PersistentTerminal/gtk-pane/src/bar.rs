//! A scroll bar over the right edge of the text. It shows for a moment after the view
//! moved, and as long as the pointer is on it.
use crate::{Glide, Input, ROW, Viewer, Viewport};
use gtk::{gdk, glib, prelude::*};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};

const REST: Duration = Duration::from_secs(1);
/// How close to the right edge the pointer brings it up, in pixels.
const EDGE: f64 = 12.;

pub(crate) struct Bar {
    pub(crate) widget: gtk::Scrollbar,
    pub(crate) at: gtk::Adjustment,
    view: Rc<RefCell<Viewport>>,
    /// The pointer is on it, or holds it. Held, it is where the pointer has it.
    over: Cell<bool>,
    held: Cell<bool>,
    /// The pointer is at the edge. GTK does not say that a bar came up under it.
    near: Cell<bool>,
    /// The pane sets it, so the view need not follow.
    setting: Cell<bool>,
    needed: Cell<Instant>,
    waiting: Cell<bool>,
}

impl Bar {
    pub(crate) fn new(
        area: &gtk::DrawingArea,
        view: &Rc<RefCell<Viewport>>,
        tx: &Rc<Viewer>,
    ) -> Rc<Self> {
        let at = gtk::Adjustment::default();
        let widget = gtk::Scrollbar::new(gtk::Orientation::Vertical, Some(&at));
        widget.set_halign(gtk::Align::End);
        widget.set_visible(false);
        // As thin as the bar of a scrolled window, until the pointer is on it.
        widget.add_css_class("overlay-indicator");
        let bar = Rc::new(Self {
            widget,
            at,
            view: view.clone(),
            over: Cell::default(),
            held: Cell::default(),
            near: Cell::default(),
            setting: Cell::default(),
            needed: Cell::new(Instant::now()),
            waiting: Cell::default(),
        });

        let (weak, sender) = (Rc::downgrade(&bar), tx.clone());
        bar.at.connect_value_changed(move |at| {
            if let Some(bar) = weak.upgrade().filter(|bar| !bar.setting.get()) {
                // Output may have come since the bar was set.
                let most = bar.view.borrow().frame.place.1 as f64;
                let down = at.value() / (at.upper() - at.page_size()).max(1.);
                sender.glide.set(Glide::default());
                sender.offer(Input::Place(((1. - down) * most * f64::from(ROW)) as i64));
                bar.rest();
            }
        });

        let buttons = gtk::EventControllerLegacy::new();
        buttons.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&bar);
        buttons.connect_event(move |_, event| {
            use gdk::EventType::{ButtonPress, ButtonRelease, TouchBegin, TouchCancel, TouchEnd};
            let held = match event.event_type() {
                ButtonPress | TouchBegin => true,
                ButtonRelease | TouchEnd | TouchCancel => false,
                _ => return glib::Propagation::Proceed,
            };
            if let Some(bar) = weak.upgrade() {
                bar.held.set(held);
                bar.rest();
                // Once GTK is done with the event, see if it may stay.
                glib::idle_add_local_once(move || bar.follow(false));
            }
            glib::Propagation::Proceed
        });
        bar.widget.add_controller(buttons);

        let on_it = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(&bar);
        on_it.connect_enter(move |_, _, _| {
            if let Some(bar) = weak.upgrade() {
                bar.over.set(true);
                bar.widget.add_css_class("hovering");
            }
        });
        let weak = Rc::downgrade(&bar);
        on_it.connect_leave(move |_| {
            if let Some(bar) = weak.upgrade() {
                bar.over.set(false);
                bar.widget.remove_css_class("hovering");
                bar.rest();
            }
        });
        bar.widget.add_controller(on_it);

        let near = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(&bar);
        near.connect_motion(move |motion, x, _| {
            use gdk::ModifierType as Mods;
            let pressed = Mods::BUTTON1_MASK | Mods::BUTTON2_MASK | Mods::BUTTON3_MASK;
            let (Some(bar), Some(area)) = (weak.upgrade(), motion.widget()) else {
                return;
            };
            let near = x >= f64::from(area.width()) - EDGE
                && !motion.current_event_state().intersects(pressed)
                && !bar.theirs();
            if bar.near.replace(near) != near {
                if near { bar.show() } else { bar.rest() }
            }
        });
        let weak = Rc::downgrade(&bar);
        near.connect_leave(move |_| {
            if let Some(bar) = weak.upgrade().filter(|bar| bar.near.replace(false)) {
                bar.rest();
            }
        });
        area.add_controller(near);
        bar
    }

    #[cfg(test)]
    pub(crate) fn holds(&self) -> bool {
        self.held.get()
    }

    /// Whether it could have gone by itself by now.
    #[cfg(test)]
    pub(crate) fn rested(&self) -> bool {
        self.needed.get().elapsed() >= REST
    }

    /// Where a program has the mouse, the edge of its screen is the program's too.
    fn theirs(&self) -> bool {
        let frame = &self.view.borrow().frame;
        frame.meta[9] > 0 && !frame.scrolled
    }

    /// Put it where the view is. False if it has no place there. The pointer can keep hold
    /// of it on the way to the end and back.
    fn set(&self) -> bool {
        if self.theirs() && !self.held.get() {
            return false;
        }
        let (top, most, rows) = {
            let frame = &self.view.borrow().frame;
            let (up, most) = frame.place;
            // A full-screen program has no earlier output.
            if most == 0 || frame.meta[4] == 1 {
                return false;
            }
            let part = f64::from(frame.part) / f64::from(ROW);
            let top = (most - up.min(most)) as f64 + part;
            (top, most as f64, f64::from(frame.meta[1]))
        };
        if !self.held.get() {
            self.setting.set(true);
            let page = (rows - 1.).max(1.);
            self.at.configure(top, 0., most + rows, 1., page, rows);
            self.setting.set(false);
        }
        true
    }

    fn show(self: &Rc<Self>) {
        if self.set() {
            self.widget.set_visible(true);
            self.rest();
        } else {
            self.hide();
        }
    }

    /// GTK does not say that the pointer left or let go of a bar that is hidden under it.
    fn hide(&self) {
        self.widget.set_visible(false);
        self.widget.remove_css_class("hovering");
        for pointer in [&self.over, &self.held, &self.near] {
            pointer.set(false);
        }
    }

    /// There is a new frame. Output that a view at its end follows has not moved the view.
    pub(crate) fn follow(self: &Rc<Self>, moved: bool) {
        if moved {
            self.show();
        } else if self.widget.is_visible() && !self.set() {
            self.hide();
        }
    }

    /// Hide it a second after the last call.
    pub(crate) fn rest(self: &Rc<Self>) {
        self.needed.set(Instant::now());
        if !self.waiting.replace(true) {
            self.wait(REST);
        }
    }

    fn wait(self: &Rc<Self>, time: Duration) {
        let bar = Rc::downgrade(self);
        glib::timeout_add_local_once(time, move || {
            let Some(bar) = bar.upgrade() else {
                return;
            };
            let left = REST.saturating_sub(bar.needed.get().elapsed());
            if !left.is_zero() {
                return bar.wait(left);
            }
            bar.waiting.set(false);
            // Letting go of it and leaving it ask again.
            if bar.held.get() || bar.over.get() || bar.near.get() {
                return;
            }
            // Without overlay scrolling it stays until the view is back at the end.
            let overlay = bar.widget.settings().is_gtk_overlay_scrolling();
            if overlay || bar.view.borrow().frame.place.0 == 0 {
                bar.hide();
            }
        });
    }
}
