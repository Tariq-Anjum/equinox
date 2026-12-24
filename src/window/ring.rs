//! The ring: one dash for every program the app knows. It moves only while something changes.
use super::{canvas::Canvas, helpers::*, *};
use adw::gtk::{cairo, graphene};
use std::f64::consts::{PI, TAU};

/// Side of the drawing. The ring itself is 236 wide, the rest is room for a dash that stands out.
const SIZE: i32 = 260;
const MOST: usize = 120;
const FEWEST: usize = 48;
/// One turn of the light.
const TURN: u64 = 2400;

/// What a dash stands for, from the least to the most important.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Ink {
    Current,
    Rest,
    /// A check failed. Drawn hollow.
    Unknown,
    Coming,
    Done,
    Ready,
    Owner,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Dash {
    pub id: String,
    pub name: String,
    pub state: String,
    pub ink: Ink,
}

/// Never so few dashes that it is no ring any more, and at most 120. A share of several programs shows its most important one, so nothing that matters gets lost.
fn shares(all: Vec<Dash>) -> Vec<Dash> {
    if all.len() <= MOST {
        let each = FEWEST.div_ceil(all.len().max(1));
        return all.into_iter().flat_map(|d| std::iter::repeat_n(d, each)).collect();
    }
    let n = all.len();
    (0..MOST)
        .filter_map(|k| {
            let share = &all[k * n / MOST..(k + 1) * n / MOST];
            let mut top = share.iter().max_by_key(|d| d.ink)?.clone();
            if share.len() > 1 {
                top.name = format!("{} and {} more", top.name, share.len() - 1);
            }
            Some(top)
        })
        .collect()
}

pub(super) struct Ring {
    pub root: gtk::Overlay,
    canvas: Canvas,
    inks: Vec<gtk::Box>,
    dashes: RefCell<Vec<Dash>>,
    /// How much of the ring is there, from 0 to 1. Grows once.
    grown: Cell<f64>,
    popped: Cell<Option<(usize, f64)>>,
    pointed: Cell<Option<usize>>,
    light: Cell<Option<usize>>,
    live: Cell<bool>,
    timer: RefCell<Option<glib::SourceId>>,
    number: gtk::Label,
    words: gtk::Label,
    shown: Cell<f64>,
    goal: Cell<Option<usize>>,
    travel: RefCell<Option<adw::TimedAnimation>>,
    tick: Canvas,
    drawn: Rc<Cell<f64>>,
    name: gtk::Label,
    state: gtk::Label,
    faces: gtk::Stack,
    face: Cell<&'static str>,
}

fn face(top: &gtk::Label, below: &gtk::Label) -> gtk::Box {
    let face = column(5);
    face.set_valign(gtk::Align::Center);
    for l in [top, below] {
        l.set_xalign(0.5);
        l.set_justify(gtk::Justification::Center);
        face.append(l);
    }
    face
}

fn tick_canvas(drawn: &Rc<Cell<f64>>) -> Canvas {
    let drawn = drawn.clone();
    let tick = Canvas::new(92, gtk::AccessibleRole::Presentation, move |me, snapshot, w, h| {
        let cr = snapshot.append_cairo(&graphene::Rect::new(0., 0., w, h));
        let s = w as f64 / 92.;
        ink(&cr, &me.color(), 1.);
        cr.set_line_width(8.5 * s);
        cr.set_line_cap(cairo::LineCap::Round);
        cr.set_line_join(cairo::LineJoin::Round);
        for (n, (x, y)) in [(17., 47.), (36., 66.), (75., 27.)].into_iter().enumerate() {
            if n == 0 { cr.move_to(x * s, y * s) } else { cr.line_to(x * s, y * s) }
        }
        // 82: the length of both strokes together.
        cr.set_dash(&[82. * s * drawn.get(), 200. * s], 0.);
        if drawn.get() > 0. {
            stroke(&cr);
        }
    });
    tick.set_halign(gtk::Align::Center);
    tick.set_valign(gtk::Align::Center);
    tick.add_css_class("ink-ok");
    tick
}

fn ink(cr: &cairo::Context, c: &gdk::RGBA, alpha: f64) {
    cr.set_source_rgba(c.red().into(), c.green().into(), c.blue().into(), c.alpha() as f64 * alpha);
}

fn stroke(cr: &cairo::Context) {
    if let Err(e) = cr.stroke() {
        eprintln!("Drawing failed: {e}");
    }
}

impl Ring {
    pub fn new() -> Rc<Self> {
        let drawn = Rc::new(Cell::new(0.));
        let me = Rc::new_cyclic(|weak: &std::rc::Weak<Self>| {
            let weak = weak.clone();
            Self {
                root: gtk::Overlay::new(),
                canvas: Canvas::new(SIZE, gtk::AccessibleRole::Img, move |_, snapshot, w, h| {
                    if let Some(ring) = weak.upgrade() {
                        ring.draw(&snapshot.append_cairo(&graphene::Rect::new(0., 0., w, h)), w as f64);
                    }
                }),
                inks: ["ink-ok", "ink-text", "ink-accent", "ink-warn", "ink-bad"].map(probe).into(),
                dashes: RefCell::default(),
                grown: Cell::new(0.),
                popped: Cell::default(),
                pointed: Cell::default(),
                light: Cell::default(),
                live: Cell::default(),
                timer: RefCell::default(),
                number: label("", "ring-number"),
                words: label("", "ring-words"),
                shown: Cell::new(0.),
                goal: Cell::default(),
                travel: RefCell::default(),
                tick: tick_canvas(&drawn),
                drawn,
                name: label("", "ring-name"),
                state: label("", "ring-words"),
                faces: gtk::Stack::new(),
                face: Cell::new("number"),
            }
        });
        me.build();
        me
    }

    fn build(self: &Rc<Self>) {
        self.root.set_child(Some(&self.canvas));
        self.root.set_halign(gtk::Align::Center);
        // GTK works out the colours of real widgets only, so each ink has an empty one.
        let probes = gtk::Box::new(Horizontal, 0);
        self.inks.iter().for_each(|i| probes.append(i));
        probes.set_halign(gtk::Align::Start);
        probes.set_valign(gtk::Align::Start);
        self.root.add_overlay(&probes);
        self.name.set_max_width_chars(14);
        self.faces.add_named(&face(&self.number, &self.words), Some("number"));
        self.faces.add_named(&self.tick, Some("tick"));
        self.faces.add_named(&face(&self.name, &self.state), Some("name"));
        self.faces.set_transition_type(gtk::StackTransitionType::Crossfade);
        self.faces.set_transition_duration(160);
        self.faces.set_halign(gtk::Align::Center);
        self.faces.set_valign(gtk::Align::Center);
        self.faces.set_size_request(150, 110);
        self.faces.set_can_target(false);
        self.root.add_overlay(&self.faces);
        let weak = Rc::downgrade(self);
        let point = gtk::EventControllerMotion::new();
        point.connect_motion(move |_, x, y| {
            if let Some(ring) = weak.upgrade() {
                ring.point(ring.at(x, y));
            }
        });
        let weak = Rc::downgrade(self);
        point.connect_leave(move |_| {
            if let Some(ring) = weak.upgrade() {
                ring.point(None);
            }
        });
        self.canvas.add_controller(point);
        for change in [gtk::Widget::connect_map as fn(&gtk::Widget, Box<dyn Fn(&gtk::Widget)>) -> glib::SignalHandlerId, gtk::Widget::connect_unmap] {
            let weak = Rc::downgrade(self);
            change(self.canvas.upcast_ref(), Box::new(move |_| {
                if let Some(ring) = weak.upgrade() {
                    ring.shine();
                }
            }));
        }
    }

    /// Calls `f` with the id of a pressed dash.
    pub fn connect_pressed(self: &Rc<Self>, f: impl Fn(&str) + 'static) {
        let click = gtk::GestureClick::new();
        let weak = Rc::downgrade(self);
        click.connect_released(move |_, _, x, y| {
            let id = weak.upgrade().and_then(|r| r.at(x, y).map(|n| r.dashes.borrow()[n].id.clone()));
            if let Some(id) = id {
                f(&id);
            }
        });
        self.canvas.add_controller(click);
    }

    /// The dash at a place of the drawing.
    fn at(&self, x: f64, y: f64) -> Option<usize> {
        let (c, n) = (SIZE as f64 / 2., self.dashes.borrow().len());
        let (dx, dy) = (x - c, y - c);
        let far = dx.hypot(dy);
        let turn = (dy.atan2(dx) + PI / 2.).rem_euclid(TAU) / TAU;
        let k = (n > 0 && (80.0..=SIZE as f64 / 2.).contains(&far)).then(|| (turn * n as f64).round() as usize % n)?;
        (!self.dashes.borrow()[k].name.is_empty()).then_some(k)
    }

    fn point(&self, at: Option<usize>) {
        if self.pointed.replace(at) == at {
            return;
        }
        if let Some(d) = at.and_then(|n| self.dashes.borrow().get(n).cloned()) {
            self.name.set_text(&d.name);
            self.state.set_text(&d.state);
        }
        self.canvas.set_cursor_from_name(at.map(|_| "pointer"));
        self.faces.set_visible_child_name(if at.is_some() { "name" } else { self.face.get() });
        self.canvas.queue_draw();
    }

    pub fn set(self: &Rc<Self>, dashes: Vec<Dash>, name: &str) {
        let dashes = shares(dashes);
        named(&self.canvas, name);
        if *self.dashes.borrow() == dashes {
            return;
        }
        self.point(None);
        self.dashes.replace(dashes);
        self.canvas.queue_draw();
    }

    /// Before the first check nobody knows how many there are: a plain ring without names.
    pub fn wait(self: &Rc<Self>) {
        if self.dashes.borrow().is_empty() {
            let plain = Dash { id: String::new(), name: String::new(), state: String::new(), ink: Ink::Rest };
            self.set(vec![plain; 90], "Looking for updates");
        }
    }

    /// The dashes get their colours one after another. Only the first time.
    pub fn grow(self: &Rc<Self>) {
        if self.grown.get() == 0. {
            let me = self.clone();
            animate(&self.canvas, (0., 1.), 700, move |v| {
                me.grown.set(v);
                me.canvas.queue_draw();
            });
        }
    }

    /// A finished item stands out for a moment.
    pub fn pop(self: &Rc<Self>, id: &str) {
        if let Some(n) = self.dashes.borrow().iter().position(|d| d.id == id) {
            let me = self.clone();
            animate(&self.canvas, (0., 1.), 240, move |v| {
                me.popped.set((v < 1.).then_some((n, (v * PI).sin())));
                me.canvas.queue_draw();
            });
        }
    }

    /// The light goes round while something is really going on. Without animations it rests at `at`.
    pub fn live(self: &Rc<Self>, live: bool, at: Option<&str>) {
        self.live.set(live);
        let place = at.and_then(|id| self.dashes.borrow().iter().position(|d| d.id == id));
        if !live || self.light.get().is_none() || !animated() {
            self.light.set(live.then_some(place.unwrap_or(0)));
        }
        self.shine();
        self.canvas.queue_draw();
    }

    /// Starts or stops the light. Nothing runs while the window is hidden.
    pub fn shine(self: &Rc<Self>) {
        let hidden = self.canvas.root().and_downcast::<gtk::Window>().is_none_or(|w| w.is_suspended());
        let go = self.live.get() && self.canvas.is_mapped() && !hidden && animated();
        let n = self.dashes.borrow().len();
        if !go || n == 0 {
            if let Some(timer) = self.timer.take() {
                timer.remove();
            }
        } else if self.timer.borrow().is_none() {
            // It steps from dash to dash, so there are no frames in between.
            let weak = Rc::downgrade(self);
            let timer = glib::timeout_add_local(Duration::from_millis(TURN / n as u64), move || {
                if let Some(ring) = weak.upgrade() {
                    let n = ring.dashes.borrow().len().max(1);
                    ring.light.set(Some(ring.light.get().map_or(0, |l| (l + 1) % n)));
                    ring.canvas.queue_draw();
                }
                glib::ControlFlow::Continue
            });
            self.timer.replace(Some(timer));
        }
    }

    pub fn number(self: &Rc<Self>, to: usize, words: &str) {
        self.words.set_text(words);
        self.show_face("number");
        if self.goal.replace(Some(to)) == Some(to) {
            return;
        }
        if let Some(old) = self.travel.take() {
            old.pause();
        }
        let me = self.clone();
        let travel = animate(&self.canvas, (self.shown.get(), to as f64), 400, move |v| {
            me.shown.set(v);
            me.number.set_text(&v.round().to_string());
        });
        self.travel.replace(Some(travel));
    }

    pub fn tick(self: &Rc<Self>) {
        if self.face.get() == "tick" {
            return;
        }
        self.show_face("tick");
        let (drawn, tick) = (self.drawn.clone(), self.tick.clone());
        animate(&self.canvas, (0., 1.), 340, move |v| {
            drawn.set(v);
            tick.queue_draw();
        });
    }

    fn show_face(&self, face: &'static str) {
        self.face.set(face);
        if self.pointed.get().is_none() {
            self.faces.set_visible_child_name(face);
        }
    }

    fn colour(&self, i: Ink) -> (gdk::RGBA, f64) {
        let probe = |n: usize| self.inks[n].color();
        match i {
            Ink::Current => (probe(0), 0.8),
            Ink::Rest => (probe(1), 0.3),
            Ink::Unknown => (probe(1), 0.55),
            Ink::Coming => (probe(2), 0.36),
            Ink::Done => (probe(0), 1.),
            Ink::Ready => (probe(2), 1.),
            Ink::Owner => (probe(3), 1.),
            Ink::Failed => (probe(4), 1.),
        }
    }

    fn draw(&self, cr: &cairo::Context, size: f64) {
        let dashes = self.dashes.borrow();
        let n = dashes.len();
        let s = 236. / 220. * size / SIZE as f64;
        cr.translate(size / 2., size / 2.);
        cr.set_line_cap(cairo::LineCap::Round);
        // Never so wide that neighbours touch.
        let wide = (TAU * 87. / n.max(1) as f64 * 0.66).min(4.4);
        let far = self.grown.get() * (n as f64 + 6.);
        for (k, dash) in dashes.iter().enumerate() {
            let there = ((far - k as f64) / 6.).clamp(0., 1.);
            let turn = k as f64 / n as f64 * TAU - PI / 2.;
            let pop = self.popped.get().filter(|(at, _)| *at == k).map_or(0., |(_, v)| 3. * v) + if self.pointed.get() == Some(k) { 3. } else { 0. };
            // The light has a short tail.
            let behind = self.light.get().map(|l| (l + n - k) % n).filter(|b| *b < 4);
            let (colour, alpha) = self.colour(dash.ink);
            let lit = behind.map_or(0., |b| [1., 0.55, 0.3, 0.12][b]);
            let long = 104. + pop + 8. * lit * lit;
            let (from, to) = ((87. + pop) * s, long * s);
            let (plain, faint) = self.colour(Ink::Rest);
            if there < 1. {
                line(cr, turn, (from, to), wide * s);
                ink(cr, &plain, faint * (1. - there));
                stroke(cr);
            }
            line(cr, turn, (from, to), wide * s);
            if dash.ink == Ink::Unknown {
                hollow(cr, &colour, alpha * there, wide * s);
            } else {
                ink(cr, &colour, alpha * there);
                stroke(cr);
            }
            if lit > 0. {
                line(cr, turn, (from, to), wide * s * (1. + 0.15 * lit));
                ink(cr, &plain, lit);
                stroke(cr);
            }
        }
    }
}

fn line(cr: &cairo::Context, turn: f64, (from, to): (f64, f64), wide: f64) {
    let (x, y) = (turn.cos(), turn.sin());
    cr.set_line_width(wide);
    cr.move_to(x * from, y * from);
    cr.line_to(x * to, y * to);
}

/// Only the edge of the dash that was just laid out.
fn hollow(cr: &cairo::Context, colour: &gdk::RGBA, alpha: f64, wide: f64) {
    cr.push_group();
    ink(cr, colour, alpha);
    let path = cr.copy_path();
    stroke(cr);
    if let Ok(path) = path {
        cr.append_path(&path);
        cr.set_operator(cairo::Operator::Clear);
        cr.set_line_width(wide * 0.45);
        stroke(cr);
        cr.set_operator(cairo::Operator::Over);
    }
    if let Err(e) = cr.pop_group_to_source().and_then(|()| cr.paint()) {
        eprintln!("Drawing failed: {e}");
    }
}

/// The small ring next to the app's name.
pub(super) fn logo() -> gtk::Overlay {
    let inks = ["ink-ok", "ink-accent", "ink-warn"].map(probe);
    let root = gtk::Overlay::new();
    let probes = gtk::Box::new(Horizontal, 0);
    inks.iter().for_each(|i| probes.append(i));
    probes.set_halign(gtk::Align::Start);
    let canvas = Canvas::new(28, gtk::AccessibleRole::Presentation, move |_, snapshot, w, h| {
        let cr = snapshot.append_cairo(&graphene::Rect::new(0., 0., w, h));
        cr.translate(w as f64 / 2., h as f64 / 2.);
        cr.set_line_cap(cairo::LineCap::Round);
        for k in 0..14 {
            line(&cr, k as f64 / 14. * TAU - PI / 2., (8.4, 13.), 1.9);
            ink(&cr, &inks[match k { 0..9 => 0, 9..12 => 1, _ => 2 }].color(), 1.);
            stroke(&cr);
        }
    });
    root.set_child(Some(&canvas));
    root.add_overlay(&probes);
    root
}

fn probe(class: &str) -> gtk::Box {
    let b = gtk::Box::new(Horizontal, 0);
    b.add_css_class(class);
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_share_shows_what_matters_most() {
        let dash = |n: usize, ink| Dash { id: n.to_string(), name: n.to_string(), state: String::new(), ink };
        let few: Vec<Dash> = (0..120).map(|n| dash(n, Ink::Current)).collect();
        assert_eq!(shares(few.clone()), few);
        let mut all: Vec<Dash> = (0..350).map(|n| dash(n, Ink::Current)).collect();
        all[201].ink = Ink::Failed;
        let short = shares(all);
        assert_eq!(short.len(), MOST);
        let failed: Vec<&Dash> = short.iter().filter(|d| d.ink == Ink::Failed).collect();
        assert!(failed.len() == 1 && failed[0].id == "201" && failed[0].name.starts_with("201 and "), "{failed:?}");
    }
}
