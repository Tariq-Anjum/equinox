//! The assistant's page: who it is, what it said this time, and the talk.
use super::{helpers::*, state::*, *};
use crate::assistant::{self, Said};

#[derive(Clone, Debug, PartialEq)]
enum Bubble {
    Owner(String),
    Assistant(String),
    /// Why the question before it has no answer.
    Trouble(String),
}

pub(super) struct Talk {
    root: gtk::Box,
    who: gtk::Label,
    feed: gtk::Box,
    bubbles: gtk::Box,
    bar: gtk::Box,
    chips: adw::WrapBox,
    field: gtk::TextView,
    hint: gtk::Label,
    go: gtk::Button,
    said: RefCell<Vec<Bubble>>,
    /// Ends the question that is being answered.
    going: RefCell<Option<Arc<AtomicBool>>>,
}

// ---- rules without widgets ----

/// What was answered so far. A question without an answer is left out.
fn answered(said: &[Bubble]) -> Vec<Said> {
    let pairs = said.windows(2).filter_map(|w| match w {
        [Bubble::Owner(q), Bubble::Assistant(a)] => Some([Said { by_owner: true, text: q.clone() }, Said { by_owner: false, text: a.clone() }]),
        _ => None,
    });
    pairs.flatten().collect()
}

/// Three questions that fit what waits right now: (item, its opinion).
fn suggestions(waiting: &[(&Item, Option<&Opinion>)], kernel: &str) -> Vec<String> {
    let mut all = vec![];
    for (i, o) in waiting {
        match o.map(|o| o.verdict) {
            Some(Verdict::Wait) => all.push(format!("Why should {} wait?", i.name)),
            Some(Verdict::Stop) => all.push(format!("What is wrong with {}?", i.name)),
            _ => {}
        }
    }
    all.truncate(1);
    if waiting.iter().any(|(i, _)| i.source == "system" && new_kernel(&i.details, kernel)) {
        all.push("What does the new kernel mean for me?".into());
    }
    if waiting.len() > 1 {
        all.push("Anything risky today?".into());
    }
    all.extend(waiting.iter().filter(|(i, _)| i.source != "system").map(|(i, _)| format!("What is new in {}?", i.name)).take(3));
    all.extend(["What is a kernel?", "What is a snapshot?", "Why do programs need updates?"].map(str::to_owned));
    all.truncate(3);
    all
}

#[derive(Debug, PartialEq)]
struct Line {
    icon: &'static str,
    ink: &'static str,
    /// The first words are strong.
    strong: String,
    rest: String,
    at: Option<i64>,
}

fn names(all: &[&str]) -> String {
    match all {
        [] => String::new(),
        [one] => one.to_string(),
        [one, two] => format!("{one} and {two}"),
        [one, two, three] => format!("{one}, {two} and {three}"),
        [one, two, more @ ..] => format!("{one}, {two} and {} more", more.len()),
    }
}

/// This check in short lines: one for all that are fine, one each for the others and for every trouble.
fn feed(judged: &[(&Item, Opinion)], troubles: &[String]) -> Vec<Line> {
    let mut lines = vec![];
    let of = |v: Verdict| judged.iter().filter(move |(_, o)| o.verdict == v);
    let fine: Vec<&str> = of(Verdict::Fine).map(|(i, _)| i.name.as_str()).collect();
    if !fine.is_empty() {
        lines.push(Line { icon: "ua-check-symbolic", ink: "ink-ok", strong: names(&fine), rest: if fine.len() == 1 { " is fine." } else { " are fine." }.into(), at: of(Verdict::Fine).map(|(_, o)| o.at).max() });
    }
    for (verdict, icon, what) in [(Verdict::Wait, "ua-clock-symbolic", "should wait"), (Verdict::Stop, "ua-hand-stop-symbolic", "needs your eyes")] {
        lines.extend(of(verdict).map(|(i, o)| Line { icon, ink: "ink-warn", strong: i.name.clone(), rest: format!(" {what}. {}", o.reason), at: Some(o.at) }));
    }
    lines.extend(troubles.iter().map(|t| Line { icon: "ua-alert-triangle-symbolic", ink: "ink-bad", strong: String::new(), rest: t.clone(), at: None }));
    lines
}

// ---- the page ----

fn bubble(text: &str, class: &str, end: bool) -> gtk::Box {
    let b = column(8);
    b.add_css_class("bubble");
    b.add_css_class(class);
    b.set_halign(if end { gtk::Align::End } else { gtk::Align::Start });
    let l = label(text, "");
    l.set_natural_wrap_mode(gtk::NaturalWrapMode::Word);
    l.set_max_width_chars(62);
    l.set_selectable(true);
    // Reading it with the keyboard starts at the field, not at every bubble.
    l.set_focusable(false);
    b.append(&l);
    b
}

/// Three dots that breathe while an answer is on its way. The words say it too.
fn thinking(who: &str) -> gtk::Box {
    let b = bubble(&format!("{who} is answering"), "theirs", false);
    b.set_orientation(Horizontal);
    for _ in 0..3 {
        let dot = gtk::Box::new(Horizontal, 0);
        dot.add_css_class("dot");
        dot.set_valign(gtk::Align::Center);
        b.append(&dot);
    }
    b
}

fn field() -> (gtk::TextView, gtk::Label, gtk::Overlay) {
    let field = gtk::TextView::builder().wrap_mode(gtk::WrapMode::WordChar).accepts_tab(false).top_margin(11).bottom_margin(11).build();
    named(&field, "Ask about any update");
    let scroll = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).propagate_natural_height(true).vscrollbar_policy(gtk::PolicyType::External).max_content_height(120).hexpand(true).valign(gtk::Align::Center).child(&field).build();
    let hint = label("Ask about any update", "muted");
    hint.set_can_target(false);
    hint.set_valign(gtk::Align::Center);
    hint.set_wrap(false);
    let all = gtk::Overlay::builder().child(&scroll).build();
    all.add_overlay(&hint);
    (field, hint, all)
}

impl Talk {
    pub fn new() -> Self {
        let (root, feed, bubbles, bar) = (column(8), column(2), column(10), column(10));
        let head = gtk::Box::new(Horizontal, 13);
        head.add_css_class("panel");
        let tile = style::line_tile(("ua-sparkles-symbolic", "ok"));
        tile.set_valign(gtk::Align::Center);
        head.append(&tile);
        let (text, who) = (column(2), label("", "row-name"));
        text.append(&who);
        text.append(&label("Reads and judges. It cannot run or change anything.", "muted"));
        head.append(&text);
        [head.upcast_ref::<gtk::Widget>(), feed.upcast_ref(), bubbles.upcast_ref()].iter().for_each(|w| root.append(*w));
        let chips = adw::WrapBox::builder().child_spacing(8).line_spacing(8).build();
        let (field, hint, words) = field();
        let go = icon_button("ua-send-symbolic", "Send");
        go.add_css_class("send");
        go.set_valign(gtk::Align::End);
        let ask = gtk::Box::new(Horizontal, 10);
        ask.add_css_class("ask-field");
        ask.append(&words);
        ask.append(&go);
        bar.append(&chips);
        bar.append(&ask);
        Self { root, who, feed, bubbles, bar, chips, field, hint, go, said: RefCell::default(), going: RefCell::default() }
    }

    pub fn focus(&self) -> bool {
        self.field.grab_focus()
    }

    fn typed(&self) -> String {
        let b = self.field.buffer();
        b.text(&b.start_iter(), &b.end_iter(), false).trim().to_owned()
    }

    /// The button sends, or ends the answer that is on its way.
    fn draw_button(&self) {
        let going = self.going.borrow().is_some();
        let (icon, name) = if going { ("ua-player-stop-symbolic", "Stop") } else { ("ua-send-symbolic", "Send") };
        self.go.set_icon_name(icon);
        self.go.set_tooltip_text(Some(name));
        named(&self.go, name);
        ready(&self.go, going || !self.typed().is_empty());
        self.chips.set_sensitive(!going);
    }
}

impl Ui {
    pub(super) fn connect_talk(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.talk.field.buffer().connect_changed(move |b| {
            if let Some(ui) = weak.upgrade() {
                ui.talk.hint.set_visible(b.char_count() == 0);
                ui.talk.draw_button();
            }
        });
        // While a sign is being put together from several keys, Enter belongs to that.
        let composing = Rc::new(Cell::new(false));
        let c = composing.clone();
        self.talk.field.connect_preedit_changed(move |_, text| c.set(!text.is_empty()));
        let weak = Rc::downgrade(self);
        on_keys(&self.talk.field, move |key, mods| {
            let enter = matches!(key, gdk::Key::Return | gdk::Key::KP_Enter) && !mods.contains(gdk::ModifierType::SHIFT_MASK) && !composing.get();
            if enter && let Some(ui) = weak.upgrade() {
                ui.send_typed();
            }
            enter
        });
        self.click(&self.talk.go, |ui| {
            if ui.talk.going.borrow().is_some() { ui.stop_talking() } else { ui.send_typed() }
        });
    }

    pub(super) fn assistant_page(self: &Rc<Self>) {
        self.body.append(&self.talk.root);
        self.footer.append(&self.talk.bar);
        self.view.set_reveal_bottom_bars(true);
        self.draw_feed();
        self.draw_talk();
    }

    /// Opens the page with a question in the field. Not sent: the owner may change it first.
    pub(super) fn ask_about(self: &Rc<Self>, question: &str) {
        self.show(Page::Assistant);
        self.talk.field.buffer().set_text(question);
        self.talk.field.grab_focus();
    }

    /// Who it is, this check, and the questions that fit it.
    pub(super) fn draw_feed(self: &Rc<Self>) {
        self.talk.who.set_text(&self.chosen_line());
        let scan = self.scan.borrow();
        let judged: Vec<(&Item, Opinion)> = scan.items.iter().filter_map(|i| Some((i, self.opinion(i)?))).collect();
        let asked = self.reader.borrow().as_ref().map_or(0, |r| r.asked.len());
        let title = match self.phase.get() {
            Phase::Checking => "The check has just begun".into(),
            Phase::Reading => format!("read {} of {asked} so far", judged.len()),
            _ if judged.is_empty() => "nothing read".into(),
            _ => format!("read {}", many(judged.len(), "update", "updates")),
        };
        clear(&self.talk.feed);
        let (all, list) = row::group("This check", &title, None);
        list.remove_css_class("rows");
        for l in feed(&judged, &self.troubles.borrow()) {
            let line = gtk::Box::new(Horizontal, 11);
            line.add_css_class("feed-line");
            let icon = gtk::Image::from_icon_name(l.icon);
            icon.add_css_class(l.ink);
            icon.set_valign(gtk::Align::Start);
            line.append(&icon);
            let text = bold_start(&format!("{}{}", l.strong, l.rest), l.strong.len());
            text.set_hexpand(true);
            line.append(&text);
            if let Some(at) = l.at {
                let (day, time) = history::moment(at);
                let time = label(&if day == "Today" { time } else { day }, "muted-small");
                time.set_wrap(false);
                time.set_valign(gtk::Align::Start);
                line.append(&time);
            }
            list.append(&line);
        }
        self.talk.feed.append(&all);
        self.draw_chips(&scan);
    }

    fn draw_chips(self: &Rc<Self>, scan: &Scan) {
        let waiting: Vec<(&Item, Option<Opinion>)> = scan.items.iter().filter(|i| assistant::is_asked(i)).map(|i| (i, self.opinion(i))).collect();
        self.talk.chips.remove_all();
        for question in suggestions(&waiting.iter().map(|(i, o)| (*i, o.as_ref())).collect::<Vec<_>>(), &self.kernel) {
            let chip = button(&question);
            chip.add_css_class("chip");
            self.click(&chip, move |ui| ui.send(question.clone()));
            self.talk.chips.append(&chip);
        }
        self.talk.draw_button();
    }

    fn draw_talk(self: &Rc<Self>) {
        let said = self.talk.said.borrow();
        clear(&self.talk.bubbles);
        for (n, b) in said.iter().enumerate() {
            let shown = match b {
                Bubble::Owner(text) => bubble(text, "mine", true),
                Bubble::Assistant(text) => bubble(text, "theirs", false),
                Bubble::Trouble(text) => {
                    let shown = bubble(text, "trouble", false);
                    if n + 1 == said.len() {
                        let again = icon_link("ua-refresh-symbolic", "Try again", "Ask the same question again");
                        again.set_halign(gtk::Align::Start);
                        self.click(&again, Self::ask_again);
                        shown.append(&again);
                    }
                    shown
                }
            };
            self.talk.bubbles.append(&shown);
        }
        if self.talk.going.borrow().is_some() {
            self.talk.bubbles.append(&thinking(&self.who()));
        }
        self.talk.draw_button();
        if !said.is_empty() {
            // The new bubble has its place only after the next layout.
            let place = self.scroll.vadjustment();
            glib::timeout_add_local_once(Duration::from_millis(60), move || place.set_value(place.upper()));
        }
    }

    fn send_typed(self: &Rc<Self>) {
        let question = self.talk.typed();
        if !question.is_empty() && self.talk.going.borrow().is_none() {
            self.talk.field.buffer().set_text("");
            self.send(question);
        }
    }

    fn ask_again(self: &Rc<Self>) {
        let mut said = self.talk.said.borrow_mut();
        said.pop();
        if let Some(Bubble::Owner(question)) = said.pop() {
            drop(said);
            self.send(question);
        }
    }

    fn send(self: &Rc<Self>, question: String) {
        if self.talk.going.borrow().is_some() {
            return;
        }
        if self.settings.borrow().allowed.is_none() {
            // Kept in the field, so that it is not lost without a yes.
            self.talk.field.buffer().set_text(&question);
            return self.first_use(Self::send_typed);
        }
        let before = answered(&self.talk.said.borrow());
        self.talk.said.borrow_mut().push(Bubble::Owner(question.clone()));
        let stop = Arc::new(AtomicBool::new(false));
        self.talk.going.replace(Some(stop.clone()));
        self.draw_talk();
        let (demo, theirs) = (self.demo.clone(), stop.clone());
        let (settings, items, opinions) = (self.settings.borrow().clone(), self.scan.borrow().items.clone(), self.opinions.borrow().clone());
        self.background(
            move |_: &(dyn Fn(()) + Sync)| match demo {
                Some(d) => d.chat(&question, &theirs),
                None => assistant::chat(&settings, &items, &opinions, &before, &question, &theirs),
            },
            |_, ()| {},
            move |ui, end| {
                if !stop.load(Ordering::Acquire) {
                    ui.talk.going.take();
                    ui.said(end.map_or_else(Bubble::Trouble, Bubble::Assistant));
                }
            },
        );
    }

    fn said(self: &Rc<Self>, bubble: Bubble) {
        if self.page.get() == Page::Assistant
            && let Bubble::Assistant(text) | Bubble::Trouble(text) = &bubble
        {
            self.talk.bubbles.announce(text, gtk::AccessibleAnnouncementPriority::Medium);
        }
        self.talk.said.borrow_mut().push(bubble);
        self.draw_talk();
    }

    /// What is typed, how much was said, and whether an answer is on its way.
    #[cfg(test)]
    pub(super) fn talk_state(&self) -> (String, usize, bool) {
        (self.talk.typed(), self.talk.said.borrow().len(), self.talk.going.borrow().is_some())
    }

    pub(super) fn stop_talking(self: &Rc<Self>) {
        if let Some(stop) = self.talk.going.take() {
            stop.store(true, Ordering::Release);
            self.said(Bubble::Trouble("You stopped the answer.".into()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::tests::{fine, update};

    fn says(i: &Item, verdict: Verdict) -> Opinion {
        Opinion { verdict, reason: "Because.".into(), by: "Claude Code, opus".into(), at: 5, ..fine(i) }
    }

    #[test]
    fn only_answered_questions_are_given_along() {
        let (q, a, t) = (|s: &str| Bubble::Owner(s.into()), |s: &str| Bubble::Assistant(s.into()), Bubble::Trouble("no".into()));
        let said = answered(&[q("1"), a("one"), q("2"), t, q("3"), a("three"), q("4")]);
        assert_eq!(said.iter().map(|s| (s.by_owner, s.text.as_str())).collect::<Vec<_>>(), [(true, "1"), (false, "one"), (true, "3"), (false, "three")]);
    }

    #[test]
    fn questions_fit_what_waits() {
        let (a, b, mut s) = (update("npm", "a"), update("npm", "b"), update("system", "pacman"));
        s.details = vec!["linux-cachyos 1-1 -> 2-1".into()];
        let (fine, wait) = (says(&a, Verdict::Fine), says(&b, Verdict::Wait));
        assert_eq!(suggestions(&[(&s, None), (&a, Some(&fine)), (&b, Some(&wait))], "linux-cachyos"), ["Why should b wait?", "What does the new kernel mean for me?", "Anything risky today?"]);
        assert_eq!(suggestions(&[(&a, Some(&fine))], "")[0], "What is new in a?");
        assert_eq!(suggestions(&[], "").len(), 3);
    }

    #[test]
    fn the_check_in_short_lines() {
        let items = ["a", "b", "c", "d", "e"].map(|k| update("npm", k));
        let verdicts = [Verdict::Fine, Verdict::Wait, Verdict::Fine, Verdict::Stop, Verdict::Fine];
        let judged: Vec<(&Item, Opinion)> = items.iter().zip(verdicts).map(|(i, v)| (i, says(i, v))).collect();
        let lines: Vec<String> = feed(&judged, &["The web could not be searched.".into()]).iter().map(|l| format!("{}{}", l.strong, l.rest)).collect();
        assert_eq!(lines, ["a, c and e are fine.", "b should wait. Because.", "d needs your eyes. Because.", "The web could not be searched."]);
        assert_eq!((names(&["a"]), names(&["a", "b", "c", "d"])), ("a".into(), "a, b and 2 more".into()));
    }
}
