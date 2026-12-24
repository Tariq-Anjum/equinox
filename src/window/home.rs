//! The home page: one ring, one sentence, one button, and below it every update with its row.
use super::{canvas::Canvas, helpers::*, ring::*, row::*, state::*, *};
use crate::policy::Known;
use adw::gtk::{graphene, gsk};
use std::collections::HashMap;

pub(super) struct Home {
    pub scroll: gtk::ScrolledWindow,
    pub ring: Rc<Ring>,
    pub glow: Canvas,
    title: gtk::Label,
    sub: gtk::Label,
    button: gtk::Button,
    face: adw::ButtonContent,
    does: Cell<Press>,
    hint: gtk::Box,
    pub lists: gtk::Box,
    pub rows: RefCell<HashMap<String, Rc<Row>>>,
}

/// A soft light of one colour behind the ring. It lies under the whole page, so nothing cuts it off.
fn glow(scroll: &gtk::ScrolledWindow) -> Canvas {
    let place = scroll.vadjustment();
    let shown = place.clone();
    let glow = Canvas::new(0, gtk::AccessibleRole::Presentation, move |me, snapshot, w, h| {
        let c = me.color();
        let stop = |at: f32, part: f32| gsk::ColorStop::new(at, gdk::RGBA::new(c.red(), c.green(), c.blue(), c.alpha() * part));
        let stops = [stop(0., 1.), stop(0.35, 0.72), stop(0.7, 0.2), stop(1., 0.)];
        let middle = graphene::Point::new(w / 2., 176. - shown.value() as f32);
        snapshot.append_radial_gradient(&graphene::Rect::new(0., 0., w, h), &middle, 330., 290., 0., 1., &stops);
    });
    glow.add_css_class("glow");
    let weak = glow.downgrade();
    place.connect_value_changed(move |_| {
        if let Some(glow) = weak.upgrade() {
            glow.queue_draw();
        }
    });
    glow
}

impl Home {
    pub fn new() -> Self {
        let middle = |style: &str| {
            let l = label("", style);
            l.set_xalign(0.5);
            l.set_justify(gtk::Justification::Center);
            l
        };
        let hint = gtk::Box::new(Horizontal, 7);
        hint.set_halign(gtk::Align::Center);
        hint.add_css_class("hint");
        let lists = column(0);
        let button = gtk::Button::new();
        button.set_halign(gtk::Align::Center);
        let face = adw::ButtonContent::new();
        button.set_child(Some(&face));
        let ring = Ring::new();
        let (title, sub) = (middle("hero-title"), middle("hero-sub"));
        let body = column(0);
        body.add_css_class("home");
        for w in [ring.root.upcast_ref::<gtk::Widget>(), title.upcast_ref(), clamp_to(&sub, 500).upcast_ref(), button.upcast_ref(), hint.upcast_ref(), lists.upcast_ref()] {
            body.append(w);
        }
        let scroll = scrolled(&clamp(&body));
        Self { glow: glow(&scroll), scroll, ring, title, sub, button, face, does: Cell::new(Press::Again), hint, lists, rows: RefCell::default() }
    }

    pub fn focus(&self) {
        self.button.grab_focus();
    }

    /// Puts the keyboard on the first row, or on a button that changes nothing. Never on the one that starts the updates: a key that is still held down would press it.
    pub fn focus_list(&self) -> bool {
        let groups = std::iter::successors(self.lists.first_child(), |w| w.next_sibling());
        let mut rows = groups.filter(|g| g.is::<gtk::Box>()).filter_map(|g| g.last_child());
        rows.any(|r| r.child_focus(gtk::DirectionType::TabForward)) || self.does.get() == Press::Again && self.button.grab_focus()
    }

    fn hero(&self, hero: &Hero, hint: Option<(&str, String)>, good: bool) {
        match &hero.number {
            Some((n, words)) => self.ring.number(*n, words),
            None => self.ring.tick(),
        }
        if self.title.text() != hero.title {
            self.title.set_text(&hero.title);
            self.title.announce(&hero.title, gtk::AccessibleAnnouncementPriority::Medium);
        }
        self.sub.set_text(&hero.sub);
        self.button.set_visible(hero.press.is_some());
        if let Some((does, text, on)) = &hero.press {
            self.does.set(*does);
            self.face.set_label(text);
            self.face.set_icon_name(match does {
                Press::Start => "ua-player-play-symbolic",
                Press::Again => "ua-refresh-symbolic",
                Press::Stop | Press::NotNow => "ua-player-stop-symbolic",
                Press::History => "ua-list-search-symbolic",
            });
            self.button.set_css_classes(&["hero-button", if *does == Press::Start { "main" } else { "soft" }]);
            self.button.set_sensitive(*on);
            named(&self.button, text);
        }
        clear(&self.hint);
        if let Some((icon, text)) = hint {
            let image = gtk::Image::from_icon_name(icon);
            image.set_pixel_size(14);
            self.hint.append(&image);
            self.hint.append(&label(&text, ""));
        }
        if good { self.glow.add_css_class("good") } else { self.glow.remove_css_class("good") }
    }
}

fn clamp_to(child: &impl IsA<gtk::Widget>, width: i32) -> adw::Clamp {
    adw::Clamp::builder().maximum_size(width).tightening_threshold(width).child(child).build()
}

/// What waits for the owner's yes did not fail.
fn failed(i: &Item) -> bool {
    matches!(i.status, Status::CannotCheck(_)) && i.waits_for_yes().is_none()
}

impl Ui {
    pub(super) fn connect_home(self: &Rc<Self>) {
        self.click(&self.home.button, |ui| match ui.home.does.get() {
            Press::Start => ui.start(None),
            Press::NotNow => ui.stop_waiting(),
            Press::Again => ui.rescan(),
            Press::Stop => ui.stop(),
            Press::History => ui.show(Page::History),
        });
        let weak = Rc::downgrade(self);
        self.home.ring.connect_pressed(move |id| {
            if let Some(ui) = weak.upgrade()
                && !ui.busy.get()
                && let Some(idx) = ui.index(id)
            {
                ui.details(idx);
            }
        });
    }

    pub(super) fn index(&self, id: &str) -> Option<usize> {
        self.scan.borrow().items.iter().position(|i| i.id == id)
    }

    /// The opinion on exactly this update.
    pub(super) fn opinion(&self, item: &Item) -> Option<Opinion> {
        self.opinions.borrow().get(&item.id).filter(|o| o.about == item.change()).cloned()
    }

    /// Everything the rules need. An update can hang on others, so none is looked at alone.
    pub(super) fn known<R>(&self, ask: impl FnOnce(&Known) -> R) -> R {
        let (scan, opinions, past) = (self.scan.borrow(), self.opinions.borrow(), self.past.borrow());
        ask(&Known { items: &scan.items, opinions: &opinions, approve: self.settings.borrow().approve, past: &past, now: crate::util::now() })
    }

    pub(super) fn place(&self, item: &Item) -> Place {
        self.known(|all| place(item, all))
    }

    pub(super) fn runs_by_itself(&self, item: &Item) -> bool {
        self.known(|all| policy::may_run(item, all)).is_ok()
    }

    /// Everything at one place, by number in the scan.
    pub(super) fn at_place(&self, want: Place) -> Vec<usize> {
        self.scan.borrow().items.iter().enumerate().filter(|(_, i)| self.place(i) == want).map(|(n, _)| n).collect()
    }

    pub(super) fn sorted(&self, some: &[usize]) -> Vec<usize> {
        self.known(|all| sorted(some, all))
    }

    fn facts(&self) -> Facts {
        let scan = self.scan.borrow();
        let ready = self.at_place(Place::Ready);
        let by: Vec<String> = ready.iter().filter_map(|n| self.opinion(&scan.items[*n])).map(|o| o.by).collect();
        let who = by.first().filter(|first| by.iter().all(|b| b == *first)).map_or("The assistant".into(), |b| short_name(b.split(',').next().unwrap_or(b)));
        Facts {
            ready: ready.len(),
            fine: by.len(),
            decide: self.at_place(Place::Decide).len(),
            wait: self.at_place(Place::CanWait).iter().filter(|n| scan.items[**n].status != Status::Held).count(),
            projects: scan.items.iter().filter(|i| i.stage == Stage::Projects && i.status == Status::Available && !theirs(i)).count(),
            unchecked: scan.problems.len() + scan.items.iter().filter(|i| failed(i)).count(),
            all: scan.items.iter().filter(|i| i.stage != Stage::Space).count(),
            ticked: self.selected(None).len(),
            approve: self.settings.borrow().approve,
            allowed: self.settings.borrow().allowed == Some(true),
            who,
            at: glib::DateTime::from_unix_local(scan.finished).and_then(|d| d.format("%H:%M")).map(|d| d.to_string()).unwrap_or_default(),
        }
    }

    /// Only the words, the number and the button.
    pub(super) fn draw_hero(self: &Rc<Self>) {
        let at_work = self.reader.borrow().clone();
        let run = self.run.borrow().clone();
        let (hero, hint, good) = match (self.phase.get(), at_work, run) {
            (Phase::Checking, ..) => (self.checking_words(), None, false),
            (Phase::Reading, Some(reader), _) => {
                let could = self.could_run(None);
                let press = while_reading(self.waits(), could.len());
                let hint = if self.waits() { Some(("ua-hourglass-symbolic", "Starts when it is done.".into())) } else { self.start_hint(&could) };
                (Hero { press: Some(press), ..reader.words() }, hint, false)
            }
            (Phase::Running, _, Some(run)) => (run.words(), run.hint(), false),
            (Phase::Done, _, Some(run)) => {
                let hero = run.end_words();
                let good = hero.number.is_none();
                (hero, None, good)
            }
            _ => {
                let hero = at_rest(&self.facts());
                let good = hero.number.is_none();
                (hero, self.start_hint(&self.selected(None)), good)
            }
        };
        self.home.hero(&hero, hint, good);
    }

    fn start_hint(&self, items: &[usize]) -> Option<(&'static str, String)> {
        let (scan, rights) = (self.scan.borrow(), self.round.rights.borrow());
        hint(&items.iter().map(|n| &scan.items[*n]).map(|i| (i, rights.contains(&i.id))).collect::<Vec<_>>())
    }

    fn checking_words(&self) -> Hero {
        let checks = self.checks.borrow();
        let done = checks.iter().filter(|(_, r)| r.is_some()).count();
        Hero {
            number: Some((done, if checks.is_empty() { "checked".into() } else { format!("of {} checked", checks.len()) })),
            title: "Looking for updates.".into(),
            sub: self.remark.borrow().clone().unwrap_or("Nothing changes until you press the button.".into()),
            press: None,
        }
    }

    /// The whole page. Called when something other than a single row changed.
    pub(super) fn draw_home(self: &Rc<Self>) {
        // The row the owner is on with the keyboard keeps it, although all rows are made again.
        let on = self.focused().and_then(|f| self.home.rows.borrow().iter().find(|(_, r)| f.is_ancestor(&r.root)).map(|(id, r)| (id.clone(), f == r.open)));
        clear(&self.home.lists);
        self.home.rows.borrow_mut().clear();
        if let Some(notice) = &*self.notice.borrow() {
            let c = card();
            c.append(&label(notice, ""));
            self.home.lists.append(&c);
        }
        match self.phase.get() {
            Phase::Checking => self.list_checks(),
            Phase::Reading => {
                let mut found: Vec<usize> = [Place::Ready, Place::Decide, Place::CanWait].iter().flat_map(|p| self.at_place(*p)).collect();
                found.sort();
                found.retain(|n| self.scan.borrow().items[*n].status == Status::Available);
                self.list("Found", &many(found.len(), "update", "updates"), None, &found);
            }
            Phase::Running | Phase::Done => self.list_run(),
            Phase::Rest => {}
        }
        if self.phase.get() == Phase::Rest {
            self.list_ready();
        }
        if matches!(self.phase.get(), Phase::Rest | Phase::Done) {
            let title = if self.phase.get() == Phase::Done { "Still needs a word from you" } else { "Needs a word from you" };
            self.list_all(title, &self.at_place(Place::Decide));
        }
        if self.phase.get() == Phase::Rest {
            let wait = self.sorted(&self.at_place(Place::CanWait));
            self.list("Can wait", &nothing_to_do(wait.len()), None, &wait);
            self.list_unchecked();
        }
        self.draw_hero();
        self.draw_ring();
        let kept = on.and_then(|(id, open)| Some((self.home.rows.borrow().get(&id)?.clone(), open)));
        if let Some((row, open)) = kept {
            row.take_focus(open);
        }
    }

    fn list_all(self: &Rc<Self>, title: &str, items: &[usize]) {
        self.list(title, &items.len().to_string(), None, &self.sorted(items));
    }

    fn list(self: &Rc<Self>, title: &str, count: &str, link: Option<&gtk::Button>, items: &[usize]) {
        if items.is_empty() {
            return;
        }
        let (all, list) = group(title, count, link);
        for idx in items {
            let row = self.item_row(*idx);
            list.append(&row.root);
            self.home.rows.borrow_mut().insert(self.scan.borrow().items[*idx].id.clone(), row);
        }
        self.arrive(&list);
        self.home.lists.append(&all);
    }

    /// Rows come in one after another, once per check.
    fn arrive(&self, list: &gtk::Box) {
        if !self.arrived.replace(true) {
            list.add_css_class("arrive");
        }
    }

    fn list_ready(self: &Rc<Self>) {
        let ready = self.at_place(Place::Ready);
        let on = ready.iter().any(|n| self.checked.borrow().contains(n));
        let all = link(if on { "Untick all" } else { "Tick all" }, if on { "Untick all that are ready" } else { "Tick all that are ready" });
        let items = ready.clone();
        self.click(&all, move |ui| {
            for n in &items {
                ui.set_ticked(*n, !on);
            }
            ui.draw_home();
        });
        self.list("Ready", &ready.len().to_string(), Some(&all), &self.sorted(&ready));
    }

    fn list_checks(self: &Rc<Self>) {
        let checks = self.checks.borrow();
        if checks.is_empty() {
            return;
        }
        let (all, list) = group("Where it looks", &checks.len().to_string(), None);
        for (source, result) in checks.iter() {
            let row = Row::new(&style::line_tile(style::source_kind(source)), source, "").still();
            self.home.rows.borrow_mut().insert(source.clone(), row.clone());
            dress_check(&row, source, result.as_ref());
            list.append(&row.root);
        }
        self.home.lists.append(&all);
    }

    pub(super) fn check_done(self: &Rc<Self>, source: &str, found: usize, problem: Option<String>) {
        if let Some((_, result)) = self.checks.borrow_mut().iter_mut().find(|(s, _)| s == source) {
            *result = Some(problem.map_or(Ok(found), Err));
            if let Some(row) = self.home.rows.borrow().get(source) {
                dress_check(row, source, result.as_ref());
            }
        }
        self.draw_hero();
    }

    /// Servers not asked yet, whole sources that failed, and single programs without an answer.
    fn list_unchecked(self: &Rc<Self>) {
        let scan = self.scan.borrow();
        let waits: Vec<usize> = (0..scan.items.len()).filter(|n| scan.items[*n].waits_for_yes().is_some()).collect();
        if !waits.is_empty() {
            let (all, list) = group("Servers that wait for your yes", &waits.len().to_string(), None);
            waits.into_iter().for_each(|idx| list.append(&self.item_row(idx).root));
            self.home.lists.append(&all);
        }
        let items: Vec<usize> = (0..scan.items.len()).filter(|n| failed(&scan.items[*n])).collect();
        if scan.problems.is_empty() && items.is_empty() {
            return;
        }
        let (all, list) = group("Could not be checked", &(scan.problems.len() + items.len()).to_string(), None);
        for (source, why) in &scan.problems {
            let row = Row::new(&style::line_tile(style::source_kind(source)), source, "").still();
            dress_check(&row, source, Some(&Err(why.clone())));
            list.append(&row.root);
        }
        for idx in items {
            list.append(&self.item_row(idx).root);
        }
        self.home.lists.append(&all);
    }

    pub(super) fn draw_ring(self: &Rc<Self>) {
        let ring = &self.home.ring;
        if self.phase.get() == Phase::Checking {
            ring.wait();
            ring.live(true, None);
            return;
        }
        let scan = self.scan.borrow();
        let reader = self.reader.borrow().clone().filter(|_| self.phase.get() == Phase::Reading);
        let run = self.run.borrow().clone().filter(|_| matches!(self.phase.get(), Phase::Running | Phase::Done));
        let mut dashes: Vec<(u8, Dash)> = vec![];
        for item in scan.items.iter().filter(|i| i.stage != Stage::Space) {
            let place = self.place(item);
            let unread = reader.as_ref().is_some_and(|r| r.asked.contains(&item.id)) && self.opinion(item).is_none();
            let (rank, ink, state) = match (run.as_ref().and_then(|r| r.dash(&item.id)), place) {
                (Some((ink, state)), _) => (0, ink, state),
                _ if unread => (1, Ink::Coming, "Not read yet"),
                (_, Place::Ready) => (1, Ink::Ready, in_words(place, item)),
                (_, Place::Decide) => (2, Ink::Owner, in_words(place, item)),
                (_, Place::CanWait | Place::Elsewhere) => (3, Ink::Rest, in_words(place, item)),
                (_, Place::Current) => (4, Ink::Current, in_words(place, item)),
                (_, Place::Unknown) => (5, Ink::Unknown, in_words(place, item)),
            };
            dashes.push((rank, Dash { id: item.id.clone(), name: item.name.clone(), state: state.into(), ink }));
        }
        dashes.extend(scan.problems.iter().map(|(s, _)| (5, Dash { id: String::new(), name: s.clone(), state: "Could not be checked".into(), ink: Ink::Unknown })));
        // During the reading the finished ones come first, so the ring fills in one direction.
        dashes.sort_by_key(|(rank, d)| (*rank, reader.is_some() && d.ink == Ink::Coming));
        let f = self.facts();
        let name = format!("{} programs: {} ready, {} wait for you, {} can wait, {} not checked", f.all, f.ready, f.decide, f.wait, f.unchecked);
        ring.set(dashes.into_iter().map(|(_, d)| d).collect(), &name);
        ring.grow();
        let at = run.as_ref().and_then(|r| r.current());
        // While the password dialog waits nothing is going on.
        let at_work = self.round.asking.borrow().is_none() && (reader.is_some() || self.phase.get() == Phase::Running);
        ring.live(at_work, at.as_deref());
    }

    // ---- rows of items, also for the other pages ----

    pub(super) fn item_row(self: &Rc<Self>, idx: usize) -> Rc<Row> {
        let row = self.known_row(idx, true);
        self.dress(&row, idx);
        row
    }

    /// Name and icon, opens the details. With the icons of programs the owner knows for the system.
    pub(super) fn known_row(self: &Rc<Self>, idx: usize, programs: bool) -> Rc<Row> {
        let scan = self.scan.borrow();
        let item = &scan.items[idx];
        let row = Row::new(&style::tile(item), &item.name, style::tag(item));
        if programs && item.source == "system" {
            row.names.append(&style::known_programs(item));
        }
        self.click(&row.open, move |ui| ui.details(idx));
        row
    }

    /// Sentence, versions and control as they are now.
    pub(super) fn dress(self: &Rc<Self>, row: &Rc<Row>, idx: usize) {
        let scan = self.scan.borrow();
        let item = &scan.items[idx];
        let (old, new) = versions(item);
        row.versions(&old, &new);
        if self.phase.get() == Phase::Reading && self.opinion(item).is_none() && self.dress_reading(row, &item.id) {
            return;
        }
        let (lead, text) = self.known(|all| row_words(item, all));
        row.say(lead, &text);
        let place = self.place(item);
        if !selectable(item) || place == Place::Elsewhere && item.stage == Stage::Space {
            return match place {
                Place::Decide => row.mark("ua-hand-stop-symbolic", "warn", "Needs you first"),
                Place::CanWait => row.mark("ua-clock-symbolic", "quiet", in_words(place, item)),
                Place::Unknown => row.mark("ua-help-hexagon-symbolic", "plain", in_words(place, item)),
                Place::Current => row.mark("ua-check-symbolic", "quiet", "Up to date"),
                _ => row.mark("ua-chevron-right-symbolic", "plain", "Open it for your choices"),
            };
        }
        // A quiet clock asks nothing of the owner, the hand does.
        let look = match place {
            Place::CanWait => "wait",
            Place::Decide => "look",
            _ => "",
        };
        let tick = row.tick(&item.name, look, self.checked.borrow().contains(&idx));
        tick.set_sensitive(self.phase.get() != Phase::Running);
        let weak = Rc::downgrade(self);
        tick.connect_toggled(move |tick| {
            if let Some(ui) = weak.upgrade() {
                ui.set_ticked(idx, tick.is_active());
                ui.draw_hero();
                ui.count_ticked();
            }
        });
    }

    /// How far the reading about it is. `false`: nobody reads about this one.
    fn dress_reading(&self, row: &Row, id: &str) -> bool {
        let reader = self.reader.borrow();
        let Some(reader) = reader.as_ref().filter(|r| r.asked.contains(id)) else { return false };
        match reader.stage.borrow().get(id) {
            Some((part, what)) => {
                row.say("Reading", what);
                row.arc(*part, "The assistant is reading about it");
            }
            None => {
                row.wait_for_words();
                row.arc(0.02, "Not read yet");
            }
        }
        true
    }

    /// A tick by the owner. From now on the app leaves this one alone.
    pub(super) fn set_ticked(&self, idx: usize, on: bool) {
        self.touched.borrow_mut().insert(idx);
        if on {
            self.checked.borrow_mut().insert(idx);
        } else {
            self.checked.borrow_mut().remove(&idx);
        }
    }
}

fn versions(item: &Item) -> (String, String) {
    let installed = item.installed.clone().unwrap_or_default();
    match (&item.target, &item.status) {
        (Some(t), Status::Available) if item.source == "system" => (String::new(), t.version.split(' ').next().unwrap_or("").into()),
        (Some(t), Status::Available | Status::Held) => (installed, t.version.clone()),
        _ if item.stage == Stage::Space => (String::new(), item.bytes.map(crate::util::human).unwrap_or_default()),
        _ => (String::new(), installed),
    }
}

fn dress_check(row: &Row, source: &str, result: Option<&std::result::Result<usize, String>>) {
    match result {
        None => {
            row.wait_for_words();
            row.arc(0.02, "Being checked");
        }
        Some(Ok(n)) => {
            row.say("", &looked_up(source, *n));
            row.mark("ua-check-symbolic", "ok", "Checked");
        }
        Some(Err(why)) => {
            row.lines(3);
            row.say("", why);
            row.mark("ua-alert-triangle-symbolic", "bad", "Could not be checked");
        }
    }
}
