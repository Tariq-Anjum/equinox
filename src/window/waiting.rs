//! The main button while the assistant still reads: the password first, then the run starts by itself when the reading is over.
use super::{helpers::*, run::Missing, state::*, *};
use crate::assistant;

/// A press that waits.
pub(super) struct Waiting {
    /// Exactly these, when it was pressed on a page. Home's button takes along what the assistant approves meanwhile.
    only: Option<Vec<usize>>,
    yes: HashMap<String, Yes>,
    /// Could not be shown before the yes, so it is not in this run.
    left: Vec<Missing>,
    /// The question for the password is open.
    asking: Cell<bool>,
}

impl Ui {
    pub(super) fn waits(&self) -> bool {
        self.round.waiting.borrow().is_some()
    }

    /// What is ticked, and what may still get its tick from the assistant.
    pub(super) fn could_run(&self, among: Option<&[usize]>) -> Vec<usize> {
        let (scan, touched, past) = (self.scan.borrow(), self.touched.borrow(), self.past.borrow());
        let mut all = self.selected(among);
        if self.settings.borrow().approve {
            let open = |n: &usize| {
                let i = &scan.items[*n];
                !touched.contains(n) && among.is_none_or(|a| a.contains(n)) && assistant::is_asked(i) && selectable(i) && self.opinion(i).is_none() && policy::rules_allow(i, &past).is_ok()
            };
            all.extend((0..scan.items.len()).filter(open));
        }
        all
    }

    pub(super) fn start_when_read(self: &Rc<Self>, among: Option<&[usize]>) {
        if self.waits() {
            return;
        }
        let scan = self.scan.borrow();
        let ticked = self.selected(among);
        let own: Vec<&Item> = ticked.iter().filter(|n| self.touched.borrow().contains(n)).map(|n| &scan.items[*n]).collect();
        let against = |i: &&Item| self.place(i) != Place::Ready;
        let shown: Vec<(Item, Option<Candidate>)> = own.iter().copied().filter(against).map(|i| (i.clone(), i.target.clone())).collect();
        let own: Vec<String> = own.iter().map(|i| i.id.clone()).collect();
        let only = among.map(|_| ticked);
        if shown.is_empty() {
            return self.wait(only, self.yes_to(own.iter()), vec![]);
        }
        self.prepare(shown, Action::Update, move |ui, plans, missing| {
            // With what is known at this moment, which is what the dialog shows.
            let yes = ui.yes_to(own.iter());
            if plans.is_empty() {
                return ui.wait(only, yes, missing);
            }
            let left = missing.clone();
            ui.review(&plans, &missing, &HashSet::new(), move |ui| ui.wait(only.clone(), yes.clone(), left.clone()));
        });
    }

    fn wait(self: &Rc<Self>, only: Option<Vec<usize>>, yes: HashMap<String, Yes>, left: Vec<Missing>) {
        let needs: Vec<String> = {
            let (scan, rights) = (self.scan.borrow(), self.round.rights.borrow());
            self.could_run(only.as_deref()).into_iter().map(|n| &scan.items[n]).filter(|i| rights.contains(&i.id) && !is_in(&left, i)).map(|i| if i.source == "system" { "the system".into() } else { i.name.clone() }).collect()
        };
        // It may have finished reading while the owner looked at the review. Then the run asks by itself.
        let asking = !needs.is_empty() && self.phase.get() == Phase::Reading;
        self.round.waiting.replace(Some(Waiting { only, yes, left, asking: Cell::new(asking) }));
        self.show(Page::Home);
        if self.phase.get() != Phase::Reading {
            return self.reading_over();
        }
        if asking {
            self.unlock(what_for_all(&needs));
        }
    }

    fn unlock(self: &Rc<Self>, what_for: String) {
        let crew = self.crew();
        let answering = crew.clone();
        self.background(
            move |on: &(dyn Fn(Event) + Sync)| crew.unlock(on),
            move |ui, event| {
                if let Event::NeedPassword { wrong } = event {
                    let answering = answering.clone();
                    ui.ask_password(wrong, &what_for, move |p| answering.answer(p));
                    ui.draw_ring();
                }
            },
            |ui, end| {
                ui.password_over(matches!(end, Ok(Ok(()))));
                if let Err(why) | Ok(Err(why)) = end {
                    ui.stop_waiting();
                    return ui.say_refused(&why);
                }
                if let Some(w) = &*ui.round.waiting.borrow() {
                    w.asking.set(false);
                }
                if ui.phase.get() == Phase::Reading { ui.draw_ring() } else { ui.reading_over() }
            },
        );
    }

    /// Nothing runs, and the password does not count any more.
    pub(super) fn stop_waiting(self: &Rc<Self>) {
        self.round.waiting.take();
        self.end_crew();
        self.draw_hero();
        self.draw_ring();
    }

    /// The assistant is done: the owner's turn, or the run that waited for this.
    pub(super) fn reading_over(self: &Rc<Self>) {
        let pressed = self.round.waiting.borrow().as_ref().filter(|w| !w.asking.get()).map(|w| (w.only.clone(), w.yes.clone(), w.left.clone()));
        let Some((only, yes, mut left)) = pressed else { return self.enter(Phase::Rest) };
        let mut requests = vec![];
        let (scan, touched) = (self.scan.borrow(), self.touched.borrow());
        for n in only.unwrap_or_else(|| self.selected(None)) {
            let item = &scan.items[n];
            let own = touched.contains(&n);
            // Shown as left out, or unticked by the owner since the press.
            if is_in(&left, item) || own && !self.checked.borrow().contains(&n) {
                continue;
            }
            let may = match self.known(|all| policy::may_run(item, all)) {
                // Its tick was the assistant's, and that is gone now.
                Err(held) if !own => Err(held.why),
                by_itself => after_reading(item, self.opinion(item).as_ref(), by_itself.is_ok(), yes.get(&item.id)),
            };
            match may {
                Ok(()) => requests.push((item.clone(), item.target.clone())),
                Err(why) => left.push(Missing { id: item.id.clone(), name: item.name.clone(), why }),
            }
        }
        drop((scan, touched));
        if requests.is_empty() {
            return self.nothing_left(&left);
        }
        self.prepare(requests, Action::Update, move |ui, plans, missing| {
            left.extend(missing);
            if plans.is_empty() {
                return ui.nothing_left(&left);
            }
            ui.round.waiting.take();
            ui.apply(plans, left, yes);
        });
    }

    fn nothing_left(self: &Rc<Self>, left: &[Missing]) {
        self.stop_waiting();
        self.notice.replace(Some(nothing_to_run(&left.iter().map(|m| (m.name.as_str(), m.why.as_str())).collect::<Vec<_>>())));
        self.enter(Phase::Rest);
    }
}

fn is_in(left: &[Missing], item: &Item) -> bool {
    left.iter().any(|m| m.id == item.id)
}

fn what_for_all(names: &[String]) -> String {
    run::what_for(&names.iter().map(String::as_str).collect::<Vec<_>>())
}
