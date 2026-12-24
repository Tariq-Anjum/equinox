//! The assistant at work: what it reads right now, what it thinks, and which updates get their tick from it.
use super::{state::*, *};
use crate::assistant::{self, Listed, Look};
use std::collections::HashMap;

/// What an AI tool gets to see, in the question and in Settings.
pub(super) const SENT: &str = "Sent: names and versions of waiting updates, what is written about them on the internet, changed build files of community packages, and what you type to the assistant. Not sent: your files, projects and passwords.";

pub(super) struct Reader {
    pub stop: Arc<AtomicBool>,
    pub asked: HashSet<String>,
    /// How far it is with an update, and with what.
    pub stage: RefCell<HashMap<String, (f64, String)>>,
    now: RefCell<String>,
    /// The tool it began with. The choice may change meanwhile.
    who: String,
    answered: Cell<usize>,
}

impl Reader {
    pub fn words(&self) -> Hero {
        Hero { number: Some((self.answered.get(), format!("of {} read", self.asked.len()))), title: format!("{} is reading what changed.", self.who), sub: self.now.borrow().clone(), press: None }
    }
}

impl Ui {
    /// The short name of the chosen AI tool.
    pub(super) fn who(&self) -> String {
        short_name(assistant::tool_name(&self.settings.borrow().first.tool))
    }

    /// The assistant's card: who it is, or what it does right now.
    pub(super) fn assistant_line(&self) -> String {
        let asked = self.reader.borrow().as_ref().map(|r| (r.answered.get(), r.asked.len()));
        match asked {
            _ if self.settings.borrow().allowed != Some(true) => "Switched off".into(),
            Some((n, all)) if self.phase.get() == Phase::Reading => format!("Reading {n} of {all}"),
            Some((0, 1..)) if self.phase.get() != Phase::Checking => "Did not answer".into(),
            _ => self.chosen_line(),
        }
    }

    /// "Claude, Opus 5.6"
    pub(super) fn chosen_line(&self) -> String {
        let first = &self.settings.borrow().first;
        let lists = self.lists.borrow();
        let model = lists.iter().find(|l| l.tool == first.tool).and_then(|l| l.models.iter().find(|m| m.id == first.model));
        format!("{}, {}", self.who(), model.map_or(first.model.as_str(), |m| m.name.as_str()))
    }

    /// Asks every AI tool which models it has now. Shows the saved lists meanwhile.
    pub(super) fn refresh_lists(self: &Rc<Self>) {
        if self.choosing.reading.replace(true) {
            return;
        }
        self.lists_changed();
        let demo = self.demo.clone();
        self.background(
            move |on: &(dyn Fn(Vec<Listed>) + Sync)| match demo {
                Some(d) => Ok(d.lists()),
                None => {
                    on(assistant::lists(false, &|_| {}));
                    Ok(assistant::lists(true, &|_| {}))
                }
            },
            |ui, saved| {
                ui.lists.replace(saved);
                ui.lists_changed();
            },
            |ui, fresh| {
                ui.choosing.reading.set(false);
                if let Ok(fresh) = fresh {
                    ui.lists.replace(fresh);
                    ui.choosing.read_at.set(Some(crate::util::now()));
                }
                ui.lists_changed();
            },
        );
    }

    fn lists_changed(self: &Rc<Self>) {
        self.draw_side();
        match self.page.get() {
            Page::Settings => self.draw_settings(),
            Page::Assistant => self.draw_feed(),
            _ => {}
        }
    }

    pub(super) fn stop_reading(&self) {
        if let Some(reader) = self.reader.take() {
            reader.stop.store(true, Ordering::Release);
        }
    }

    /// Asked once, before anything is sent for the first time. Closed without an answer, it comes again the next time.
    pub(super) fn first_use(self: &Rc<Self>, then: impl Fn(&Rc<Self>) + 'static) {
        let names: Vec<String> = self.settings.borrow().choices().map(|c| assistant::tool_name(&c.tool).to_owned()).collect();
        let dialog = adw::AlertDialog::builder()
            .heading("May the assistant read about your updates?")
            .body(format!("It asks {} whether an update is safe. That sends something to the company behind it, through your own account there.\n\n{SENT}\n\nWithout it everything else works, and you tick the updates yourself. You can change your answer in Settings.", names.join(" or else ")))
            .close_response("later")
            .build();
        dialog.add_responses(&[("no", "No, I choose myself"), ("yes", "Yes, it may")]);
        dialog.set_response_appearance("yes", adw::ResponseAppearance::Suggested);
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, answer| {
            let Some(ui) = weak.upgrade().filter(|_| answer != "later") else { return };
            ui.settings.borrow_mut().allowed = Some(answer == "yes");
            ui.save_settings();
            ui.draw_side();
            ui.redraw();
            if answer == "yes" {
                then(&ui);
            }
        });
        dialog.present(self.window.upgrade().as_ref());
    }

    pub(super) fn read_about(self: &Rc<Self>) {
        let items = self.scan.borrow().items.clone();
        let asked: HashSet<String> = items.iter().filter(|i| assistant::is_asked(i)).map(|i| i.id.clone()).collect();
        if asked.is_empty() {
            return self.enter(Phase::Rest);
        }
        let allowed = self.settings.borrow().allowed;
        if allowed != Some(true) {
            self.enter(Phase::Rest);
            if allowed.is_none() {
                self.first_use(Self::read_about);
            }
            return;
        }
        let reader = Rc::new(Reader { stop: Arc::default(), asked, stage: RefCell::default(), who: self.who(), now: RefCell::new("It starts with the release notes.".into()), answered: Cell::default() });
        self.reader.replace(Some(reader.clone()));
        self.enter(Phase::Reading);
        let (demo, settings, stop) = (self.demo.clone(), self.settings.borrow().clone(), reader.stop.clone());
        let old = reader.clone();
        self.background(
            move |on: &(dyn Fn(Look) + Sync)| {
                match demo {
                    Some(d) => d.look(&items, &stop, on),
                    None => drop(assistant::look(&items, &settings, &stop, on)),
                }
                Ok(())
            },
            move |ui, look| {
                if !reader.stop.load(Ordering::Acquire) {
                    ui.heard(&reader, look);
                }
            },
            move |ui, end| {
                if old.stop.load(Ordering::Acquire) {
                    return;
                }
                if let Err(why) = end {
                    ui.troubles.borrow_mut().push(why);
                }
                if ui.phase.get() == Phase::Reading {
                    ui.reading_over();
                }
            },
        );
    }

    fn heard(self: &Rc<Self>, reader: &Reader, look: Look) {
        let name = |id: &str| self.index(id).map(|n| self.scan.borrow().items[n].name.clone());
        let mut changed = vec![];
        match look {
            Look::Reading { id, what } => {
                reader.now.replace(format!("Right now, {}: {what}.", name(&id).unwrap_or_default()));
                reader.stage.borrow_mut().insert(id.clone(), (0.35, what));
                changed.push(id);
            }
            Look::Asking { ids, by } => {
                reader.now.replace(format!("{} is making up its mind about {}.", short_name(&by), many(ids.len(), "update", "updates")));
                reader.stage.borrow_mut().extend(ids.iter().map(|id| (id.clone(), (0.75, "is done, now it makes up its mind".to_owned()))));
                changed = ids;
            }
            Look::Opinion { id, opinion } => {
                reader.answered.set(reader.answered.get() + 1);
                self.opinions.borrow_mut().insert(id.clone(), opinion);
                if self.phase.get() == Phase::Reading {
                    // It can settle others too: those it needs, and those that need it.
                    let before = self.checked.borrow().clone();
                    self.tick_again();
                    changed.extend(self.checked.borrow().symmetric_difference(&before).map(|n| self.scan.borrow().items[*n].id.clone()).filter(|other| *other != id));
                }
                self.draw_ring();
                self.home.ring.pop(&id);
                self.draw_side();
                changed.push(id);
            }
            Look::Trouble { id, text } => self.troubles.borrow_mut().push(name(&id).map_or(text.clone(), |n| format!("{n}: {text}"))),
            Look::Finished { .. } => {}
        }
        if self.page.get() == Page::Assistant {
            self.draw_feed();
        }
        if self.judged.borrow().as_ref().is_some_and(|(idx, _)| self.scan.borrow().items.get(*idx).is_some_and(|i| changed.contains(&i.id))) {
            self.draw_judged();
        }
        if self.phase.get() == Phase::Reading {
            for id in changed {
                let Some(idx) = self.index(&id) else { continue };
                // The page that is open shows and counts the same ticks.
                let here: Vec<Rc<row::Row>> = self.here.borrow().iter().flat_map(|(rows, _)| rows).filter(|(n, _)| *n == idx).map(|(_, row)| row.clone()).collect();
                let home = self.home.rows.borrow().get(&id).cloned();
                here.iter().chain(&home).for_each(|row| self.dress(row, idx));
            }
            self.count_ticked();
            self.draw_hero();
        }
    }
}
