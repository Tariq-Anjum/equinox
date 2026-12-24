//! Which AI tool looks at the updates, with which model and how much thinking, whether it may tick, and the icon in the bar.
use super::{helpers::*, row::*, state::many, *};
use crate::assistant::{self, Listed, Model};

/// Which of the two choices: the first, or the one for when that does not answer.
type Which = usize;

#[derive(Clone, Default)]
enum Try {
    #[default]
    Not,
    Going(Arc<AtomicBool>),
    Works(f64),
    Failed(String),
}

pub(super) struct Choosing {
    all: gtk::Box,
    note: gtk::Label,
    tries: [RefCell<Try>; 2],
    icon: Icon,
    /// When the lists were read, and whether that is going on now.
    pub read_at: Cell<Option<i64>>,
    pub reading: Cell<bool>,
}

/// The switch for the icon in the bar, and below its name what there is to say about it.
struct Icon {
    switch: gtk::Switch,
    line: gtk::Label,
    on: Cell<bool>,
    going: Cell<bool>,
}

impl Icon {
    fn new() -> Self {
        let line = label("", "row-line");
        line.set_max_width_chars(46);
        let switch = gtk::Switch::new();
        named(&switch, ICON);
        switch.set_widget_name("icon-in-bar");
        Self { switch, line, on: Cell::default(), going: Cell::default() }
    }

    /// `ready`: it can be pressed.
    fn show(&self, words: &str, ready: bool) {
        self.line.set_text(words);
        self.switch.set_sensitive(ready);
        self.switch.set_active(self.on.get());
    }
}

const ICON: &str = "Icon in the Noctalia bar";
const ABOUT_ICON: &str = "A small ring with the number of updates that are ready, as the last check found them. A click opens this window.";

// ---- rules without widgets ----

/// The wished level if the model has it, else a middle one. Empty when it has none.
fn level(model: &Model, wish: &str) -> String {
    let has = |l: &str| model.efforts.iter().find(|e| *e == l).cloned();
    has(wish).or_else(|| has("medium")).or_else(|| model.efforts.get(model.efforts.len() / 2).cloned()).unwrap_or_default()
}

fn with_model(listed: &Listed, model: &Model, old: &str) -> Choice {
    Choice { tool: listed.tool.clone(), model: model.id.clone(), effort: level(model, old) }
}

/// Tools without any model are not offered.
fn offered(lists: &[Listed]) -> Vec<&Listed> {
    lists.iter().filter(|l| !l.models.is_empty()).collect()
}

fn model_of<'a>(lists: &'a [Listed], c: &Choice) -> Option<&'a Model> {
    lists.iter().find(|l| l.tool == c.tool)?.models.iter().find(|m| m.id == c.model)
}

/// The provider is only named when the tool has more than one.
fn model_names(models: &[Model]) -> Vec<String> {
    let provider = |m: &Model| m.id.split_once('/').map(|(p, _)| p.to_owned());
    let several = models.iter().map(provider).collect::<HashSet<_>>().len() > 1;
    let name = |m: &Model| {
        let from = provider(m).unwrap_or_default();
        let short = m.name.strip_prefix(&format!("{from}/")).unwrap_or(&m.name);
        if several && !from.is_empty() { format!("{short} ({from})") } else { short.to_owned() }
    };
    models.iter().map(name).collect()
}

/// Why a chosen model cannot be found in the lists. It stays chosen.
fn missing(lists: &[Listed], c: &Choice) -> Option<String> {
    if lists.is_empty() || model_of(lists, c).is_some() {
        return None;
    }
    let tool = assistant::tool_name(&c.tool);
    Some(match lists.iter().find(|l| l.tool == c.tool) {
        None => format!("{tool} was not found on this computer. It stays chosen until you pick another."),
        Some(l) if l.models.is_empty() => format!("{tool} offers no models now. It stays chosen until you pick another."),
        Some(_) => format!("{tool} does not list this model any more. It stays chosen until you pick another."),
    })
}

// ---- the page ----

impl Choosing {
    pub fn new() -> Self {
        Self { all: column(0), note: label("", "muted"), tries: Default::default(), icon: Icon::new(), read_at: Cell::default(), reading: Cell::default() }
    }
}

/// Side by side, or a list where they have no room beside each other.
fn level_control(efforts: &[String], chosen: Option<&str>, f: impl Fn(&str) + 'static) -> gtk::Widget {
    if narrow() && efforts.len() > 5 {
        let all = efforts.to_vec();
        return pick(efforts, efforts.iter().position(|e| Some(e.as_str()) == chosen), move |n| f(&all[n])).upcast();
    }
    let levels = adw::ToggleGroup::new();
    levels.add_css_class("levels");
    for l in efforts {
        levels.add(adw::Toggle::builder().name(l.as_str()).label(l.as_str()).build());
    }
    levels.set_active_name(chosen);
    levels.connect_active_name_notify(move |g| {
        if let Some(name) = g.active_name() {
            f(&name);
        }
    });
    levels.upcast()
}

impl Ui {
    pub(super) fn connect_settings(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.choosing.icon.switch.connect_active_notify(move |switch| {
            if let Some(ui) = weak.upgrade()
                && switch.is_active() != ui.choosing.icon.on.get()
                && !ui.choosing.icon.going.get()
            {
                ui.switch_icon(switch.is_active());
            }
        });
    }

    fn icon_row(self: &Rc<Self>) -> gtk::Box {
        let icon = &self.choosing.icon;
        let text = column(1);
        text.append(&label(ICON, "row-name"));
        // Both are kept from one visit of the page to the next.
        icon.line.unparent();
        icon.switch.unparent();
        text.append(&icon.line);
        let row = setting_with(&text, &icon.switch);
        if !icon.going.get() {
            icon.show("Looking for Noctalia…", false);
            let demo = self.demo.clone();
            self.background(
                move |_: &(dyn Fn(()) + Sync)| Ok(demo.map_or_else(|| (bar::missing(), Some(bar::is_on())), |d| (d.story().no_icon, None))),
                |_, ()| {},
                |ui, found| {
                    let icon = &ui.choosing.icon;
                    let (missing, on) = found.unwrap_or_else(|why| (Some(why), None));
                    if !icon.going.get() {
                        icon.on.set(on.unwrap_or(icon.on.get()));
                        icon.show(missing.as_deref().unwrap_or(ABOUT_ICON), missing.is_none());
                    }
                },
            );
        }
        row
    }

    fn switch_icon(self: &Rc<Self>, on: bool) {
        let icon = &self.choosing.icon;
        icon.going.set(true);
        icon.on.set(on);
        let typing = icon.switch.has_focus();
        icon.show("Asking Noctalia…", false);
        let demo = self.demo.clone();
        self.background(
            move |_: &(dyn Fn(()) + Sync)| match demo {
                Some(d) => Ok((d.switch_icon(on), on)),
                None => Ok((bar::switch(on).unwrap_or_else(|why| why), bar::is_on())),
            },
            |_, ()| {},
            move |ui, end| {
                let icon = &ui.choosing.icon;
                let (said, on) = end.unwrap_or_else(|why| (why, bar::is_on()));
                icon.on.set(on);
                icon.show(&said, true);
                icon.going.set(false);
                icon.line.announce(&said, gtk::AccessibleAnnouncementPriority::Medium);
                if typing && ui.focused().is_none() {
                    icon.switch.grab_focus();
                }
            },
        );
    }

    pub(super) fn settings_page(self: &Rc<Self>) {
        self.body.append(&self.choosing.note);
        self.body.append(&self.choosing.all);
        self.draw_settings();
        self.draw_note();
        let (approving, list) = group("Approving", "", None);
        let approve = gtk::Switch::builder().active(self.settings.borrow().approve).valign(gtk::Align::Center).build();
        named(&approve, "Tick safe updates by itself");
        let weak = Rc::downgrade(self);
        approve.connect_active_notify(move |switch| {
            if let Some(ui) = weak.upgrade() {
                ui.settings.borrow_mut().approve = switch.is_active();
                ui.save_settings();
                ui.tick_again();
            }
        });
        list.append(&setting("Tick safe updates by itself", "What is useful, and fine for the assistant and our fixed rules, is ticked for you. What is too new or has nothing in it for you can wait. Anything that could do harm, or that nobody could read about, waits for your word.", &approve));
        self.body.append(&approving);
        let (outside, list) = group("Outside this window", "", None);
        list.append(&self.icon_row());
        self.body.append(&outside);
        let keys = icon_link("ua-info-circle-symbolic", "Keyboard shortcuts", "Show the keyboard shortcuts");
        keys.set_halign(gtk::Align::Start);
        self.click(&keys, |ui| ui.show_keys());
        self.body.append(&keys);
    }

    pub(super) fn save_settings(&self) {
        let saved = if self.demo.is_some() { Ok(()) } else { assistant::save_settings(&self.settings.borrow()) };
        if let Err(e) = saved {
            self.error(&e);
        }
    }

    /// A check that is under way keeps the choice it began with.
    pub(super) fn draw_note(&self) {
        self.choosing.note.set_text("A check is reading right now, with the choice it began with. What you change here counts from the next check or question.");
        self.choosing.note.set_visible(self.phase.get() == Phase::Reading);
    }

    /// Both choices again. The control the owner has just used keeps the keyboard.
    pub(super) fn draw_settings(self: &Rc<Self>) {
        let all = &self.choosing.all;
        let on = self.focused().and_then(|f| std::iter::successors(Some(f), |w| w.parent()).map(|w| w.widget_name().to_string()).find(|n| n.starts_with("choice-")));
        clear(all);
        let (first, second) = (self.settings.borrow().first.clone(), self.settings.borrow().second.clone());
        let (group_one, list) = group("Assistant", "", Some(&self.lists_link()));
        let allowed = gtk::Switch::builder().active(self.settings.borrow().allowed == Some(true)).valign(gtk::Align::Center).build();
        named(&allowed, "Use the assistant");
        allowed.set_widget_name("choice-allowed");
        let weak = Rc::downgrade(self);
        allowed.connect_active_notify(move |switch| {
            if let Some(ui) = weak.upgrade() {
                ui.settings.borrow_mut().allowed = Some(switch.is_active());
                ui.save_settings();
                ui.draw_side();
            }
        });
        list.append(&setting("Use the assistant", reader::SENT, &allowed));
        self.choice_rows(&list, 0, Some(&first));
        all.append(&group_one);
        let (group_two, list) = group("If that one does not answer", "", None);
        self.choice_rows(&list, 1, second.as_ref());
        all.append(&group_two);
        if let Some(w) = on.and_then(|name| by_name(all.upcast_ref(), &name)) {
            w.child_focus(gtk::DirectionType::TabForward);
        }
    }

    fn lists_link(self: &Rc<Self>) -> gtk::Button {
        let text = match self.choosing.read_at.get() {
            _ if self.choosing.reading.get() => "Reading the lists…".into(),
            Some(at) => format!("Lists read at {}", history::moment(at).1),
            None => "Lists not read yet".into(),
        };
        let b = icon_link("ua-refresh-symbolic", &text, &format!("{text}. Read them again"));
        b.set_widget_name("choice-lists");
        b.set_tooltip_text(Some("Read them again"));
        b.set_sensitive(!self.choosing.reading.get());
        self.click(&b, Self::refresh_lists);
        b
    }

    fn choice_rows(self: &Rc<Self>, list: &gtk::Box, which: Which, chosen: Option<&Choice>) {
        self.tool_row(list, which, chosen);
        let Some(c) = chosen else { return };
        self.model_row(list, which, c);
        self.level_row(list, which, c);
        self.try_row(list, which, c);
    }

    fn tool_row(self: &Rc<Self>, list: &gtk::Box, which: Which, chosen: Option<&Choice>) {
        let lists = self.lists.borrow();
        let mut options: Vec<(String, Option<Listed>)> = offered(&lists).into_iter().map(|l| (l.name.clone(), Some(l.clone()))).collect();
        let mut pos = chosen.and_then(|c| options.iter().position(|(_, l)| l.as_ref().is_some_and(|l| l.tool == c.tool)));
        if let (None, Some(c)) = (pos, chosen) {
            options.insert(0, (assistant::tool_name(&c.tool).into(), None));
            pos = Some(0);
        }
        if which == 1 {
            options.push(("Nobody".into(), None));
            pos = pos.or(Some(options.len() - 1));
        }
        let names: Vec<String> = options.iter().map(|(n, _)| n.clone()).collect();
        let old = chosen.map_or(String::new(), |c| c.effort.clone());
        let last = options.len() - 1;
        let weak = Rc::downgrade(self);
        let tools = pick(&names, pos, move |n| {
            let Some(ui) = weak.upgrade() else { return };
            match &options[n].1 {
                Some(l) => ui.choose(which, Some(with_model(l, &l.models[0], &old))),
                None if which == 1 && n == last => ui.choose(which, None),
                None => {}
            }
        });
        tools.set_widget_name(&format!("choice-tool-{which}"));
        named(&tools, "AI tool");
        let problem = chosen.and_then(|c| lists.iter().find(|l| l.tool == c.tool)).and_then(|l| l.problem.as_ref()).map(|p| format!("Its list is the last good one. {p}"));
        list.append(&setting("AI tool", problem.as_deref().unwrap_or("Only those that offer models here"), &tools));
    }

    fn model_row(self: &Rc<Self>, list: &gtk::Box, which: Which, c: &Choice) {
        let lists = self.lists.borrow();
        let listed = lists.iter().find(|l| l.tool == c.tool).cloned();
        let models = listed.as_ref().map_or(vec![], |l| l.models.clone());
        let mut names = model_names(&models);
        let known = models.iter().position(|m| m.id == c.model);
        if known.is_none() {
            names.insert(0, c.model.clone());
        }
        let (skip, old) = (usize::from(known.is_none()), c.effort.clone());
        let weak = Rc::downgrade(self);
        let drop = pick(&names, Some(known.unwrap_or(0)), move |n| {
            let model = n.checked_sub(skip).and_then(|n| models.get(n));
            if let (Some(ui), Some(l), Some(m)) = (weak.upgrade(), &listed, model) {
                ui.choose(which, Some(with_model(l, m, &old)));
            }
        });
        drop.set_widget_name(&format!("choice-model-{which}"));
        named(&drop, "Model");
        list.append(&setting("Model", missing(&lists, c).as_deref().unwrap_or(""), &drop));
    }

    fn level_row(self: &Rc<Self>, list: &gtk::Box, which: Which, c: &Choice) {
        let lists = self.lists.borrow();
        let Some(model) = model_of(&lists, c).filter(|m| !m.efforts.is_empty()) else { return };
        let has = model.efforts.contains(&c.effort);
        let (weak, old) = (Rc::downgrade(self), c.clone());
        let levels = level_control(&model.efforts, has.then_some(c.effort.as_str()), move |name| {
            if let Some(ui) = weak.upgrade() {
                ui.choose(which, Some(Choice { effort: name.into(), ..old.clone() }));
            }
        });
        levels.set_widget_name(&format!("choice-level-{which}"));
        named(&levels, "Thinking");
        let gone = format!("“{}” is not offered any more. Pick another.", c.effort);
        list.append(&setting("Thinking", if has { "Slower, and uses more of your allowance" } else { &gone }, &levels));
    }

    fn try_row(self: &Rc<Self>, list: &gtk::Box, which: Which, c: &Choice) {
        let name = assistant::tool_name(&c.tool);
        let now = self.choosing.tries[which].borrow().clone();
        let (icon, tint, text, press) = match &now {
            Try::Not => ("ua-help-hexagon-symbolic", "ink-quiet", "Not tried yet. One tiny question shows whether it answers.".to_owned(), "Try it"),
            Try::Going(_) => ("ua-hourglass-symbolic", "ink-quiet", format!("Asking {name}…"), "Stop"),
            Try::Works(s) => ("ua-circle-check-symbolic", "ink-ok", format!("Works. It answered in {}.", many(s.round().max(1.) as usize, "second", "seconds")), "Try again"),
            Try::Failed(why) => ("ua-alert-triangle-symbolic", "ink-bad", why.clone(), "Try again"),
        };
        let b = button(press);
        b.add_css_class("small");
        b.set_widget_name(&format!("choice-try-{which}"));
        let choice = c.clone();
        self.click(&b, move |ui| ui.try_out(which, choice.clone()));
        let line = gtk::Box::new(Horizontal, 11);
        let image = gtk::Image::from_icon_name(icon);
        image.add_css_class(tint);
        image.set_pixel_size(18);
        line.append(&image);
        line.append(&label(&text, ""));
        list.append(&setting_with(&line, &b));
    }

    /// Saved at once. What was tried before says nothing about a new choice.
    pub(super) fn choose(self: &Rc<Self>, which: Which, choice: Option<Choice>) {
        match (which, choice) {
            (0, Some(c)) => self.settings.borrow_mut().first = c,
            (0, None) => return,
            (_, c) => self.settings.borrow_mut().second = c,
        }
        self.end_try(which);
        self.save_settings();
        self.draw_side();
        // Not inside the signal of a control that goes away with this.
        let ui = self.clone();
        glib::idle_add_local_once(move || ui.draw_settings());
    }

    fn end_try(&self, which: Which) {
        if let Try::Going(stop) = self.choosing.tries[which].take() {
            stop.store(true, Ordering::Release);
        }
    }

    pub(super) fn stop_trying(&self) {
        (0..2).for_each(|n| self.end_try(n));
    }

    /// Also the stop button while a try is going on.
    fn try_out(self: &Rc<Self>, which: Which, choice: Choice) {
        if self.settings.borrow().allowed.is_none() {
            return self.first_use(move |ui| ui.try_out(which, choice.clone()));
        }
        let going = matches!(*self.choosing.tries[which].borrow(), Try::Going(_));
        self.end_try(which);
        if !going {
            let stop = Arc::new(AtomicBool::new(false));
            self.choosing.tries[which].replace(Try::Going(stop.clone()));
            let (demo, theirs) = (self.demo.clone(), stop.clone());
            self.background(
                move |_: &(dyn Fn(()) + Sync)| match demo {
                    Some(d) => d.try_out(&choice),
                    None => assistant::try_out(&choice, &theirs),
                },
                |_, ()| {},
                move |ui, end| {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    ui.choosing.tries[which].replace(end.map_or_else(Try::Failed, Try::Works));
                    ui.draw_settings();
                },
            );
        }
        self.draw_settings();
    }
}

pub(super) fn by_name(root: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
    let mut child = root.first_child();
    while let Some(w) = child {
        if w.widget_name() == name {
            return Some(w);
        }
        if let Some(found) = by_name(&w, name) {
            return Some(found);
        }
        child = w.next_sibling();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str, name: &str, efforts: &[&str]) -> Model {
        Model { id: id.into(), name: name.into(), efforts: efforts.iter().map(|e| (*e).to_owned()).collect() }
    }

    fn listed(tool: &str, models: Vec<Model>) -> Listed {
        Listed { tool: tool.into(), name: tool.into(), models, problem: None }
    }

    #[test]
    fn no_level_is_left_behind_that_the_model_does_not_have() {
        let l = listed("codex", vec![model("a", "A", &["low", "medium", "high"]), model("b", "B", &["low", "high", "max"]), model("c", "C", &[])]);
        let to = |n: usize, old: &str| with_model(&l, &l.models[n], old).effort;
        assert_eq!((to(0, "high"), to(0, "xhigh"), to(1, "medium"), to(2, "high")), ("high".into(), "medium".into(), "high".into(), String::new()));
    }

    #[test]
    fn a_model_that_is_gone_stays_chosen_and_says_so() {
        let lists = [listed("claude", vec![model("opus", "Opus 5.6", &["low"])]), listed("codex", vec![])];
        let choice = |tool: &str, model: &str| Choice { tool: tool.into(), model: model.into(), effort: "low".into() };
        assert_eq!(missing(&lists, &choice("claude", "opus")), None);
        assert!(missing(&lists, &choice("claude", "old")).unwrap().contains("does not list this model any more. It stays chosen"));
        assert!(missing(&lists, &choice("codex", "x")).unwrap().contains("offers no models"));
        assert!(missing(&lists, &choice("pi", "x")).unwrap().contains("not found"));
        // Before the first list nobody knows.
        assert_eq!(missing(&[], &choice("claude", "old")), None);
        assert_eq!(offered(&lists).len(), 1);
    }

    #[test]
    fn the_provider_is_named_when_there_are_several() {
        assert_eq!(model_names(&[model("opus", "Opus 5.6", &[]), model("sonnet", "Sonnet", &[])]), ["Opus 5.6", "Sonnet"]);
        assert_eq!(model_names(&[model("google/a", "google/a", &[]), model("openrouter/x/b", "openrouter/x/b", &[])]), ["a (google)", "x/b (openrouter)"]);
        assert_eq!(model_names(&[model("google/a", "google/a", &[])]), ["a"]);
    }
}
