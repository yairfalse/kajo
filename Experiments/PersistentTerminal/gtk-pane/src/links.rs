//! The web address under the pointer while Ctrl is held, or a word that the pane's owner knows:
//! its text is underlined, a corner of the pane tells where it leads, and a click opens that.
use crate::{Event, Hit, Input, Lead, Size, Viewer, Viewport};
use gtk::{gdk, glib, pango, prelude::*};
use kajo_host::Link;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

pub(crate) struct Links {
    pub(crate) hint: gtk::Box,
    /// The part of the address that says whose site it is, and what comes after it.
    pub(crate) told: [gtk::Label; 2],
    area: gtk::DrawingArea,
    view: Rc<RefCell<Viewport>>,
    tx: Rc<Viewer>,
    size: Size,
    tell: Rc<dyn Fn(Event)>,
    /// The view and the cell of the last question, and its number.
    asked: Cell<Option<(u32, Hit)>>,
    count: Cell<u32>,
    /// The word last asked about while the key is down, and the owner's answer once it is there.
    word: RefCell<Option<(kajo_host::Link, Option<Option<String>>)>>,
    /// The pointer is on the pane.
    inside: Cell<bool>,
    /// The button went down on this address.
    pub(crate) opening: RefCell<Option<String>>,
    /// The address it last went down on, and when.
    pressed: RefCell<Option<(String, u32)>>,
}

impl Links {
    pub(crate) fn new(
        area: &gtk::DrawingArea,
        view: &Rc<RefCell<Viewport>>,
        tx: &Rc<Viewer>,
        size: &Size,
        tell: Rc<dyn Fn(Event)>,
    ) -> Rc<Self> {
        let hint = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        hint.set_valign(gtk::Align::End);
        // The end of a site's name says whose it is, so of a long one only the beginning is
        // left out, and of the rest only the end.
        let told = [pango::EllipsizeMode::Start, pango::EllipsizeMode::End].map(|cut| {
            let part = gtk::Label::new(None);
            part.set_ellipsize(cut);
            hint.append(&part);
            part
        });
        hint.set_can_target(false);
        hint.set_visible(false);
        let links = Rc::new(Self {
            hint,
            told,
            area: area.clone(),
            view: view.clone(),
            tx: tx.clone(),
            size: size.clone(),
            tell,
            asked: Cell::default(),
            count: Cell::default(),
            word: RefCell::default(),
            inside: Cell::default(),
            opening: RefCell::default(),
            pressed: RefCell::default(),
        });
        // The state of a key's event is the one before it, so the key itself says.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let control = |key| matches!(key, gdk::Key::Control_L | gdk::Key::Control_R);
        let weak = Rc::downgrade(&links);
        keys.connect_key_pressed(move |_, key, _, _| {
            if let Some(links) = weak.upgrade().filter(|_| control(key)) {
                links.look(links.inside.get());
            }
            glib::Propagation::Proceed
        });
        let weak = Rc::downgrade(&links);
        keys.connect_key_released(move |_, key, _, _| {
            if let Some(links) = weak.upgrade().filter(|_| control(key)) {
                links.look(false);
            }
        });
        area.add_controller(keys);
        let (focus, motion) = (
            gtk::EventControllerFocus::new(),
            gtk::EventControllerMotion::new(),
        );
        let weak = Rc::downgrade(&links);
        focus.connect_leave(move |_| {
            if let Some(links) = weak.upgrade() {
                links.look(false);
            }
        });
        let weak = Rc::downgrade(&links);
        motion.connect_leave(move |_| {
            if let Some(links) = weak.upgrade() {
                links.inside.set(false);
                links.look(false);
            }
        });
        area.add_controller(focus);
        area.add_controller(motion);
        links
    }

    /// Ask what the text under the pointer leads to, or let go of what it did.
    fn look(&self, held: bool) {
        let at = self.tx.over.get();
        let hit = self.view.borrow().covered(at, self.size.get());
        let Some(hit) = hit.filter(|_| held) else {
            self.asked.set(None);
            if !held {
                self.word.take();
            }
            return self.show(None);
        };
        let number = self.view.borrow().frame.view;
        if self.asked.get() == Some((number, hit)) {
            return;
        }
        let same = (self.view.borrow().link.as_ref()).is_some_and(|link| covers(link, hit));
        if !same {
            self.show(None);
        }
        self.ask(number, hit);
    }

    fn ask(&self, view: u32, hit: Hit) {
        self.asked.set(Some((view, hit)));
        self.count.set(self.count.get().wrapping_add(1));
        self.tx.offer(Input::Link(self.count.get(), view, hit));
    }

    /// Another frame is there, and other text may be under a pointer that is held still.
    /// This can be the middle of a draw, too late to show or hide a widget.
    pub(crate) fn follow(self: &Rc<Self>) {
        let Some((view, before)) = self.asked.get() else {
            return;
        };
        // By less than a row, the view can also move without another number.
        let now = self.view.borrow().frame.view;
        let hit = (self.view.borrow()).covered(self.tx.over.get(), self.size.get());
        if now != view || hit != Some(before) {
            self.view.borrow_mut().link = None;
            let links = self.clone();
            glib::idle_add_local_once(move || {
                if links.view.borrow().link.is_none() {
                    links.tidy(None);
                }
            });
        }
        match hit {
            Some(hit) => self.ask(now, hit),
            None => self.asked.set(None),
        }
    }

    /// The engine's answer. One to an earlier question, or for a view that is gone, says
    /// nothing any more.
    pub(crate) fn hear(&self, (number, lead): (u32, Lead)) {
        let current = (self.asked.get())
            .is_some_and(|(view, _)| view == self.view.borrow().frame.view)
            && number == self.count.get();
        if !current {
            return;
        }
        let word = match lead {
            Lead::Nothing => {
                self.word.take();
                return self.show(None);
            }
            Lead::Web(link) => {
                self.word.take();
                return self.show(Some(link));
            }
            Lead::Word(word) => word,
        };
        // Output under a pointer that is held still asks again and again. The owner is asked
        // once for a word, as it may have to look for a file.
        let known = (self.word.take()).filter(|(last, _)| last.target == word.target);
        let text = known.is_none().then(|| word.target.clone());
        let answer = known.and_then(|(_, answer)| answer);
        self.word.replace(Some((word, answer)));
        self.show_word();
        if let Some(text) = text {
            (self.tell)(Event::Word(text));
        }
    }

    /// What the owner says about a word. It can come late, when another one is asked about.
    pub(crate) fn answer(&self, text: &str, told: Option<String>) -> bool {
        match &mut *self.word.borrow_mut() {
            Some((word, answer)) if word.target == text => *answer = Some(told),
            _ => return false,
        }
        if self.asked.get().is_some() {
            self.show_word();
        }
        true
    }

    fn show_word(&self) {
        let link = self.word.borrow().as_ref().and_then(|(word, answer)| {
            let target = answer.clone()??;
            let (site, at) = (target.len(), word.at);
            Some(Link { target, site, at })
        });
        self.show(link);
    }

    pub(crate) fn show(&self, link: Option<Link>) {
        if self.view.borrow().link == link {
            return;
        }
        self.tidy(link.as_ref());
        self.view.borrow_mut().link = link;
        self.area.queue_draw();
    }

    fn tidy(&self, link: Option<&Link>) {
        self.area
            .set_cursor_from_name(link.is_some().then_some("pointer"));
        self.hint.set_visible(link.is_some());
        let Some(link) = link else {
            return;
        };
        // The mark keeps letters that run from right to left from turning the rest around.
        let (site, path) = link.target.split_at(link.site);
        self.told[0].set_text(&format!(" {site}"));
        self.told[1].set_text(&format!("\u{200e}{path} "));
        let colors = pango::AttrList::new();
        let [text, ground] = {
            let look = &self.view.borrow().look;
            [look.ground, look.text].map(|rgb| rgb.map(|c| u16::from(c) * 257))
        };
        colors.insert(pango::AttrColor::new_foreground(text[0], text[1], text[2]));
        colors.insert(pango::AttrColor::new_background(
            ground[0], ground[1], ground[2],
        ));
        for part in &self.told {
            part.set_attributes(Some(&colors));
        }
        // On the side that the pointer is not on. One as wide as the pane goes to the top.
        let (x, y) = self.tx.over.get();
        let (width, height) = (f64::from(self.area.width()), f64::from(self.area.height()));
        let (_, size, _, _) = self.hint.measure(gtk::Orientation::Horizontal, -1);
        let (size, low) = (f64::from(size) + 24., y > height - 3. * self.size.get().1);
        let (left, right) = (x < size, x > width - size);
        self.hint.set_halign(if low && left && !right {
            gtk::Align::End
        } else {
            gtk::Align::Start
        });
        self.hint.set_valign(if low && left && right {
            gtk::Align::Start
        } else {
            gtk::Align::End
        });
    }

    /// The pointer moved, or a button went down or up. True if it is for a link and for
    /// nothing else.
    pub(crate) fn event(&self, event: &gdk::Event, button: Option<u8>) -> bool {
        use gdk::EventType as Type;
        self.inside.set(true);
        let held = event
            .modifier_state()
            .contains(gdk::ModifierType::CONTROL_MASK);
        self.look(held);
        let hit = (self.view.borrow()).covered(self.tx.over.get(), self.size.get());
        let link = self.view.borrow().link.clone();
        let link = link.filter(|link| hit.is_some_and(|hit| covers(link, hit)));
        match event.event_type() {
            Type::ButtonPress if button == Some(0) => {
                let Some(link) = link else {
                    return false;
                };
                self.area.grab_focus();
                // A double click opens it once.
                let double = self.area.settings().gtk_double_click_time().unsigned_abs();
                let now = event.time();
                let last = self.pressed.replace(Some((link.target.clone(), now)));
                let again = last.is_some_and(|(target, at)| {
                    target == link.target && now.wrapping_sub(at) < double
                });
                self.opening
                    .replace(Some(if again { String::new() } else { link.target }));
                true
            }
            Type::ButtonRelease if button == Some(0) => {
                let Some(target) = self.opening.take() else {
                    return false;
                };
                // Only what the hint told all along, and only if the pointer did not leave it.
                if link.is_some_and(|link| link.target == target) {
                    (self.tell)(Event::Open(target));
                }
                true
            }
            _ => self.opening.borrow().is_some(),
        }
    }
}

fn covers(link: &Link, hit: Hit) -> bool {
    link.at[0] <= hit && hit <= link.at[1]
}

impl Viewport {
    /// The cell under a place, if one is there.
    pub(crate) fn covered(&self, (x, y): (f64, f64), (w, h): (f64, f64)) -> Option<Hit> {
        let [columns, rows, ..] = self.frame.meta;
        let inside = |at: f64, end: f64| (0. ..end).contains(&at);
        (inside(x, w * f64::from(columns)) && inside(y, h * f64::from(rows)))
            .then(|| self.hit(x, y, w, h))
            .flatten()
    }

    /// The columns of a row that lead to the address under the pointer.
    pub(crate) fn leads(&self, y: usize) -> std::ops::Range<usize> {
        let Some(link) = &self.link else {
            return 0..0;
        };
        let [(top, left), (bottom, right)] = link.at;
        if y < top || y > bottom {
            return 0..0;
        }
        let start = if y == top { left } else { 0 };
        let end = if y == bottom {
            right + 1
        } else {
            self.frame.meta[0].into()
        };
        start..end
    }
}
