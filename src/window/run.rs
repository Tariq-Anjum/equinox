//! A run: the worker does it, this shows it, and then what happened to each item.
use super::{crew::Crew, demo::Demo, helpers::*, ring::Ink, row::*, state::*, *};
use crate::assistant::Look;
use crate::policy::Known;
use adw::gio;

pub(super) struct Run {
    plans: RefCell<Vec<Plan>>,
    /// Not in this run: id, name, reason.
    pub left_out: Vec<Missing>,
    /// What the owner let go without something it needs: both ids.
    alone: Vec<(String, String)>,
    /// What the owner said yes to, by item id.
    yes: HashMap<String, Yes>,
    /// What the worker has now, by number in `plans`, and its place in it.
    batch: RefCell<Vec<usize>>,
    at: Cell<Option<usize>>,
    /// The list had changed, so it is looked at once more. That happens once in a round.
    looking: Cell<bool>,
    again: Cell<bool>,
    /// The first results of what is looked at or tried once more.
    aside: RefCell<Vec<Transaction>>,
    /// What the owner has to know beside the results.
    warnings: RefCell<Vec<String>>,
    /// What the current item does right now.
    text: RefCell<String>,
    /// Packages loaded and changed so far.
    counted: Cell<[usize; 2]>,
    pub results: RefCell<Vec<Transaction>>,
    started: i64,
    took: Cell<i64>,
    kernel: Cell<bool>,
    stopping: Cell<bool>,
    log: gtk::TextView,
    raw: gtk::Expander,
}

#[derive(Clone)]
pub(super) struct Missing {
    pub id: String,
    pub name: String,
    pub why: String,
}

/// The new version, or the old one when that is what is there now. The system has a number of packages.
pub(super) fn version(plan: &Plan, new: bool) -> &str {
    let version = if new { &plan.to } else { &plan.from }.as_deref().unwrap_or("");
    if plan.item.starts_with("system:") { version.split(' ').next().unwrap_or("") } else { version }
}

fn terminal(plan: &Plan) -> bool {
    plan.steps.iter().any(|s| matches!(s, Step::Terminal { .. }))
}

fn doing(action: Action) -> &'static str {
    match action {
        Action::Update => "Updating",
        Action::Rollback => "Going back for",
        Action::Backup => "Saving a copy of",
        Action::Uninstall => "Removing",
        Action::Test => "Testing",
        Action::Clean => "Clearing",
    }
}

fn percent(part: f64) -> String {
    format!("{:.0}%", part * 100.)
}

impl Run {
    fn new(plans: Vec<Plan>, left_out: Vec<Missing>, alone: Vec<(String, String)>, yes: HashMap<String, Yes>) -> Rc<Self> {
        let (log, raw) = raw_output();
        Rc::new(Self {
            batch: RefCell::new((0..plans.len()).collect()),
            plans: RefCell::new(plans),
            left_out,
            alone,
            yes,
            at: Cell::default(),
            looking: Cell::default(),
            again: Cell::default(),
            aside: RefCell::default(),
            warnings: RefCell::default(),
            text: RefCell::default(),
            counted: Cell::default(),
            results: RefCell::default(),
            started: crate::util::now(),
            took: Cell::default(),
            kernel: Cell::default(),
            stopping: Cell::default(),
            log,
            raw,
        })
    }

    fn current_number(&self) -> Option<usize> {
        self.at.get().and_then(|n| self.batch.borrow().get(n).copied())
    }

    fn current_plan(&self) -> Option<Plan> {
        self.current_number().and_then(|n| self.plans.borrow().get(n).cloned())
    }

    pub fn current(&self) -> Option<String> {
        self.current_plan().map(|p| p.item)
    }

    fn result(&self, id: &str) -> Option<Transaction> {
        self.results.borrow().iter().find(|t| t.plan.item == id).cloned()
    }

    pub fn dash(&self, id: &str) -> Option<(Ink, &'static str)> {
        if let Some(t) = self.result(id) {
            return Some(match t.outcome {
                Outcome::Done => (Ink::Done, "Done"),
                Outcome::Skipped(_) => (Ink::Rest, "Left as it is"),
                Outcome::RolledBack(_) => (Ink::Failed, "The old version is back"),
                _ => (Ink::Failed, "Needs a look"),
            });
        }
        if self.current().as_deref() == Some(id) {
            return Some((Ink::Ready, "Being worked on"));
        }
        self.plans.borrow().iter().any(|p| p.item == id).then_some((Ink::Coming, if self.looking.get() { "Is looked at once more" } else { "Comes later in this run" }))
    }

    pub fn words(&self) -> Hero {
        let (done, total) = (self.results.borrow().len(), self.plans.borrow().len());
        let (title, sub) = match self.current_plan() {
            None if self.looking.get() => {
                let now = self.text.borrow();
                ("One more look.".into(), format!("The list had changed, so it is looked at once more.{}{now}", if now.is_empty() { "" } else { " " }))
            }
            None => ("Getting ready.".into(), "Nothing has changed yet.".into()),
            Some(p) => {
                let name = in_a_sentence(&p);
                let sub = match self.text.borrow().as_str() {
                    _ if terminal(&p) => "A terminal window opened. Answer its questions there.".into(),
                    "" => "You can walk away.".into(),
                    text => format!("{text}. You can walk away."),
                };
                (format!("{} {name}.", doing(p.action)), sub)
            }
        };
        let last = self.at.get().is_some_and(|n| n + 1 == self.batch.borrow().len());
        let press = match (self.stopping.get(), last) {
            _ if self.looking.get() => (Press::Stop, "Stop here".into(), !self.stopping.get()),
            (true, _) => (Press::Stop, "Stopping after this one".into(), false),
            (false, true) => (Press::Stop, "This is the last one".into(), false),
            _ => (Press::Stop, "Stop after this one".into(), true),
        };
        Hero { number: Some((done, format!("of {total} done"))), title, sub, press: Some(press) }
    }

    pub fn progress(&self) -> String {
        format!("{} of {}", self.results.borrow().len(), self.plans.borrow().len())
    }

    pub fn hint(&self) -> Option<(&'static str, String)> {
        (self.stopping.get() && !self.looking.get()).then(|| ("ua-info-circle-symbolic", "The one that is running is finished first.".into()))
    }

    pub fn end_words(&self) -> Hero {
        after(&self.results.borrow(), self.took.get(), self.kernel.get())
    }

    /// "Upgrading firefox, 63 of 111".
    fn count(&self, text: String) -> String {
        let all = self.current_plan().and_then(|p| p.steps.iter().find_map(|s| match s {
            Step::Admin(Admin::Upgrade { list, .. }) => Some(list.len()),
            _ => None,
        }));
        let kind = match text.split(' ').next() {
            Some("Downloading") => 0,
            Some("Upgrading" | "Installing" | "Reinstalling" | "Downgrading") => 1,
            _ => return text,
        };
        let Some(all) = all else { return text };
        let mut counted = self.counted.get();
        counted[kind] = (counted[kind] + 1).min(all);
        self.counted.set(counted);
        format!("{text}, {} of {all}", counted[kind])
    }

    fn write(&self, line: &str) {
        let buf = self.log.buffer();
        if buf.char_count() != 0 {
            buf.insert(&mut buf.end_iter(), "\n");
        }
        buf.insert(&mut buf.end_iter(), line.trim_end_matches('\n'));
        if buf.line_count() > 2000
            && let Some(mut cut) = buf.iter_at_line(buf.line_count() - 2000)
        {
            buf.delete(&mut buf.start_iter(), &mut cut);
        }
        if self.log.is_mapped() {
            self.log.scroll_to_iter(&mut buf.end_iter(), 0., false, 0., 1.);
        }
    }

    fn warn(&self, line: &str) {
        let mut all = self.warnings.borrow_mut();
        if !all.iter().any(|w| w == line) {
            all.push(line.into());
        }
    }

    /// Nothing is being worked on, so what is heard now comes from the worker itself and not from a program it started.
    fn idle(&self) -> bool {
        self.current().is_none_or(|id| self.result(&id).is_some())
    }

    fn for_bar(&self) -> bar::Running {
        bar::Running { done: self.results.borrow().len(), total: self.plans.borrow().len(), name: self.current_plan().map(|p| p.name).unwrap_or_default() }
    }

    /// The newest result of an item takes the place of an older one.
    fn note(&self, t: Transaction) {
        let mut all = self.results.borrow_mut();
        all.retain(|old| old.plan.item != t.plan.item);
        all.push(t);
    }

    /// Row of a plan that is waiting, running or finished, while the run goes on.
    fn dress(&self, row: &Rc<Row>, n: usize) {
        let plans = self.plans.borrow();
        let plan = &plans[n];
        let result = self.result(&plan.item);
        row.versions("", version(plan, result.as_ref().is_none_or(|t| t.outcome == Outcome::Done)));
        if let Some(t) = result {
            row.empty();
            row.dim(false);
            let line = if t.outcome == Outcome::Done { done_in(&t) } else { outcome(&t.outcome) };
            row.lines(if t.outcome == Outcome::Done { 1 } else { 3 });
            row.say("", &line);
            return mark_result(row, &t.outcome);
        }
        if self.looking.get() {
            row.dim(false);
            row.empty();
            row.say("", "Is looked at once more");
            return row.arc(0.02, "Is looked at once more");
        }
        if self.current_number() == Some(n) {
            row.dim(false);
            row.say("", if terminal(plan) { "Waits for your answer in the terminal window" } else { "Working on it" });
            return row.running_arc("In progress");
        }
        row.dim(true);
        let after_system = plan.item.starts_with("aur:") && plans.iter().any(|p| p.item.starts_with("system:"));
        let next = self.batch.borrow().get(self.at.get().map_or(0, |at| at + 1)) == Some(&n);
        row.say("", if self.stopping.get() { "Stays as it is" } else if next { "Next" } else if after_system { "Waits for the system" } else { "Later" });
        row.mark("", "off", "Waiting");
    }
}

pub(super) fn mark_result(row: &Row, outcome: &Outcome) {
    match outcome {
        Outcome::Done => row.mark("ua-check-symbolic", "ok", "Done"),
        Outcome::RolledBack(_) => row.mark("ua-arrow-back-up-symbolic", "bad", "The old version is back"),
        Outcome::Skipped(_) => row.mark("ua-player-pause-symbolic", "plain", "Left as it is"),
        _ => row.mark("ua-alert-triangle-symbolic", "bad", "Needs a look"),
    }
}

/// The program's own words, folded away.
fn raw_output() -> (gtk::TextView, gtk::Expander) {
    let log = gtk::TextView::builder().monospace(true).editable(false).cursor_visible(false).wrap_mode(gtk::WrapMode::WordChar).build();
    log.add_css_class("log");
    named(&log, "What is happening, line by line");
    let scroll = scrolled(&log);
    scroll.set_min_content_height(220);
    let raw = gtk::Expander::builder().label("Show what is happening").child(&scroll).build();
    raw.add_css_class("raw");
    (log, raw)
}

impl Ui {
    /// The worker of this round. Made when the round begins, with the password or with the first batch.
    pub(super) fn crew(&self) -> Arc<Crew> {
        self.round.crew.borrow_mut().get_or_insert_with(|| Crew::new(worker::own_program(), self.demo.clone())).clone()
    }

    pub(super) fn end_crew(&self) {
        if let Some(crew) = self.round.crew.take() {
            crew.end();
        }
    }

    pub(super) fn apply(self: &Rc<Self>, mut plans: Vec<Plan>, left_out: Vec<Missing>, yes: HashMap<String, Yes>) {
        let failed: Vec<&str> = left_out.iter().map(|m| m.id.as_str()).collect();
        let alone = self.known(|all| needs_at_first(&mut plans, &failed, all));
        engine::in_order(&mut plans);
        let run = Run::new(plans, left_out, alone, yes);
        self.run.replace(Some(run.clone()));
        self.notice.take();
        self.enter(Phase::Running);
        self.show(Page::Home);
        self.home.scroll.vadjustment().set_value(0.);
        self.next_batch(&run);
    }

    fn next_batch(self: &Rc<Self>, run: &Rc<Run>) {
        run.at.set(None);
        run.text.take();
        let plans: Vec<Plan> = run.batch.borrow().iter().map(|n| run.plans.borrow()[*n].clone()).collect();
        let crew = self.crew();
        let (run, answering, demo) = (run.clone(), crew.clone(), self.demo.clone());
        self.background(
            move |on: &(dyn Fn(Event) + Sync)| Ok((crew.run(plans, on), work::history(demo.as_ref()))),
            move |ui, event| {
                if let Event::NeedPassword { wrong } = event {
                    let answering = answering.clone();
                    ui.ask_password(wrong, &run.needs_password_for(), move |p| answering.answer(p));
                    ui.draw_ring();
                } else {
                    ui.happened(&run, event);
                }
            },
            |ui, end| {
                let end = end.and_then(|(end, past)| {
                    ui.past.replace(past);
                    end
                });
                ui.batch_over(end);
            },
        );
    }

    fn batch_over(self: &Rc<Self>, end: Result<Result<Vec<Transaction>>>) {
        let Some(run) = self.run.borrow().clone() else { return };
        match end {
            Ok(Ok(results)) => {
                results.into_iter().for_each(|t| run.note(t));
                let ids = to_look_at(&run.results.borrow(), run.again.get(), run.stopping.get());
                if ids.is_empty() { self.finished(&run) } else { self.look_again(&run, &ids) }
            }
            // The first part of the round did happen.
            Ok(Err(why)) if run.again.get() => {
                self.password_over(false);
                run.aside.take().into_iter().for_each(|t| run.note(t));
                self.finished(&run);
                self.tell("The rest was not started", &why);
            }
            Ok(Err(why)) => self.refused(&why),
            Err(why) => {
                self.password_over(false);
                self.finished(&run);
                self.error(&why);
            }
        }
    }

    /// Looks up what changed and asks the assistant about it, then goes on with what may run. Once in a round.
    fn look_again(self: &Rc<Self>, run: &Rc<Run>, ids: &[String]) {
        let (aside, done) = run.results.take().into_iter().partition(|t| ids.contains(&t.plan.item));
        run.results.replace(done);
        run.aside.replace(aside);
        run.looking.set(true);
        run.again.set(true);
        run.at.set(None);
        run.text.take();
        self.tell_bar();
        self.draw_side();
        self.redraw();
        let open: Vec<Open> = run.aside.borrow().iter().filter_map(|t| {
            // What only waited for the system keeps its plan as long as it is the same update.
            let kept = t.outcome == Outcome::Skipped(engine::NOT_STARTED.into());
            Some(Open { change: self.scan.borrow().items.get(self.index(&t.plan.item)?)?.change(), plan: t.plan.clone(), kept })
        }).collect();
        let (demo, settings, crew) = (self.demo.clone(), self.settings.borrow().clone(), self.crew());
        let hears = run.clone();
        let run = run.clone();
        self.background(
            move |on: &(dyn Fn(Look) + Sync)| Ok(fresh(&open, demo.as_ref(), &settings, &crew.stop, on)),
            move |ui, look| ui.heard_again(&hears, look),
            move |ui, fresh| ui.go_on(&run, fresh.unwrap_or_default()),
        );
    }

    fn heard_again(self: &Rc<Self>, run: &Run, look: Look) {
        let name = |id: &str| self.index(id).map(|n| self.scan.borrow().items[n].name.clone()).unwrap_or_default();
        match look {
            Look::Reading { id, what } => drop(run.text.replace(format!("Right now, {}: {what}.", name(&id)))),
            Look::Asking { by, .. } => drop(run.text.replace(format!("{} is making up its mind.", short_name(&by)))),
            Look::Opinion { id, opinion } => drop(self.opinions.borrow_mut().insert(id, opinion)),
            Look::Trouble { text, .. } => self.troubles.borrow_mut().push(text),
            Look::Finished { .. } => {}
        }
        self.draw_hero();
    }

    fn go_on(self: &Rc<Self>, run: &Rc<Run>, fresh: Vec<Fresh>) {
        run.looking.set(false);
        for f in &fresh {
            if let Some(n) = self.index(&f.item.id) {
                self.scan.borrow_mut().items[n] = f.item.clone();
            }
        }
        // What this run has already done is not waiting any more.
        let mut items = self.scan.borrow().items.clone();
        let done = |i: &Item| run.results.borrow().iter().any(|t| t.plan.item == i.id && t.outcome == Outcome::Done);
        for i in items.iter_mut().filter(|i| done(i)) {
            i.status = Status::Current;
            i.installed = i.target.take().map(|t| t.version).or(i.installed.take());
        }
        let by_itself = |i: &Item| self.known(|all| policy::may_run(i, &Known { items: &items, ..*all })).is_ok();
        let may = |f: &Fresh| f.plan.is_ok() && selectable(&f.item) && (by_itself(&f.item) || run.yes.get(&f.item.id).is_some_and(|y| y.covers(&f.item, self.opinion(&f.item).as_ref())));
        let all: Vec<(&Item, bool, bool)> = fresh.iter().map(|f| (&f.item, may(f), f.plan.as_ref().is_ok_and(admin::needed))).collect();
        let system = run.aside.borrow().iter().any(|t| t.plan.item.starts_with("system:"));
        let mut now: Vec<Plan> = if run.stopping.get() { vec![] } else { fresh.iter().zip(second_part(&all, system)).filter(|(_, goes)| *goes).filter_map(|(f, _)| f.plan.clone().ok()).collect() };
        self.known(|all| needs_again(&mut now, &Known { items: &items, ..*all }, &run.alone));
        engine::in_order(&mut now);
        // What does not go on keeps the sentence it already has, unless nobody knows how the system is now.
        let unchecked = system && fresh.iter().all(|f| f.item.source != "system");
        let (goes, waits): (Vec<_>, Vec<_>) = run.aside.take().into_iter().partition(|t| now.iter().any(|p| p.item == t.plan.item));
        for mut t in waits {
            if unchecked && waits_with_system(&t.plan.item, admin::needed(&t.plan)) {
                t.outcome = Outcome::Skipped(UNCHECKED.into());
            }
            run.note(t);
        }
        run.aside.replace(goes);
        if now.is_empty() {
            return self.finished(run);
        }
        let mut plans = run.plans.borrow_mut();
        run.batch.replace(now.iter().filter_map(|p| plans.iter().position(|old| old.item == p.item)).collect());
        for plan in now {
            if let Some(old) = plans.iter_mut().find(|old| old.item == plan.item) {
                *old = plan;
            }
        }
        drop(plans);
        self.redraw();
        self.next_batch(run);
    }

    pub(super) fn stop(self: &Rc<Self>) {
        if let Some(run) = self.run.borrow().clone() {
            self.crew().stop();
            run.stopping.set(true);
            self.draw_hero();
            self.dress_run(&run);
        }
    }

    fn dress_run(&self, run: &Run) {
        let rows = self.home.rows.borrow();
        for (n, plan) in run.plans.borrow().iter().enumerate() {
            if let Some(row) = rows.get(&plan.item) {
                run.dress(row, n);
            }
        }
    }

    fn happened(self: &Rc<Self>, run: &Run, event: Event) {
        if let Event::Output { line } = &event
            && run.idle()
            && (line == crew::REPLACED || crew::is_stuck(line))
        {
            // Not an answer to a password: a worker that has just ended may have asked for one.
            self.password_over(false);
            run.warn(line);
            return run.write(line);
        }
        if self.password_over(true) {
            self.draw_ring();
        }
        let row = run.current().and_then(|id| self.home.rows.borrow().get(&id).cloned());
        match event {
            Event::Started { index, .. } => {
                run.at.set(Some(index));
                run.text.take();
                run.counted.take();
                self.dress_run(run);
                self.draw_ring();
                self.tell_bar();
            }
            Event::Output { line } => return run.write(&line),
            Event::Part { done, text } => {
                let text = run.count(text);
                if let Some(row) = row {
                    row.fill(done.clamp(0., 1.));
                    row.say("", &text);
                    row.versions("", &percent(done.clamp(0., 1.)));
                }
                run.text.replace(text);
            }
            Event::Finished { transaction } => {
                let id = transaction.plan.item.clone();
                run.note(*transaction);
                self.dress_run(run);
                self.draw_ring();
                self.home.ring.pop(&id);
                self.draw_side();
                self.tell_bar();
            }
            _ => return,
        }
        self.draw_hero();
    }

    /// What the icon in the bar shows from now on. The demo tells it only when it has a state folder of its own.
    pub(super) fn tell_bar(&self) {
        let phase = self.phase.get();
        // Before the first check there is nothing to tell.
        if phase == Phase::Checking || self.scan.borrow().finished == 0 || self.demo.is_some() && std::env::var_os("UPDATE_ALL_STATE").is_none() {
            return;
        }
        let shown = || bar::Shown::new(&self.scan.borrow(), &self.opinions.borrow(), &self.past.borrow());
        let run = self.run.borrow().clone().filter(|_| phase == Phase::Running);
        let mut live = self.round.live.borrow_mut();
        match (run, &*live) {
            (Some(run), None) => *live = Some(bar::Live::start(bar::file(), shown(), run.for_bar())),
            (Some(run), Some(live)) => live.tell(run.for_bar()),
            (None, _) => {
                live.take();
                shown().save(&bar::file());
            }
        }
    }

    /// No password, or something else was wrong before the start.
    fn refused(self: &Rc<Self>, why: &str) {
        self.password_over(false);
        self.run.take();
        self.end_crew();
        self.enter(Phase::Rest);
        self.say_refused(why);
    }

    pub(super) fn say_refused(&self, why: &str) {
        if why == "No password was given." {
            self.toast("Nothing was changed.");
        } else {
            self.tell("Nothing was changed", why);
        }
    }

    /// The round is over, with one result for each program.
    fn finished(self: &Rc<Self>, run: &Rc<Run>) {
        self.end_crew();
        let mut results = run.results.take();
        for t in &results {
            self.settle(run, t);
        }
        let plans = run.plans.borrow();
        let missing: Vec<&Plan> = plans.iter().filter(|p| results.iter().all(|t| t.plan.item != p.item)).collect();
        results.extend(missing.into_iter().map(|p| Transaction { id: String::new(), plan: p.clone(), started: run.started, finished: None, outcome: Outcome::Unknown, backup: None }));
        results.sort_by_key(|t| plans.iter().position(|p| p.item == t.plan.item));
        run.results.replace(results);
        run.at.set(None);
        run.took.set(crate::util::now() - run.started);
        self.enter(Phase::Done);
        self.notify(&run.end_words());
        if run.result("tool:equinox").is_some_and(|t| t.outcome == Outcome::Done && matches!(t.plan.action, Action::Update | Action::Rollback)) {
            self.offer_restart();
        }
    }

    /// This window goes on as the version it was started from.
    pub(super) fn offer_restart(&self) {
        let dialog = adw::AlertDialog::builder().heading("Equinox itself was changed").body("The new version is there as soon as you open Equinox again.").close_response("later").build();
        dialog.add_responses(&[("later", "Later"), ("now", "Restart now")]);
        dialog.set_response_appearance("now", adw::ResponseAppearance::Suggested);
        let window = self.window.clone();
        dialog.connect_response(Some("now"), move |_, _| {
            // Only one can run, so the new one waits until this one has ended, for ten seconds at most.
            let wait = r#"for _ in $(seq 50); do kill -0 "$1" 2>/dev/null || break; sleep 0.2; done; exec "$0""#;
            let started = crate::util::own_path().and_then(|me| std::process::Command::new("/bin/sh").args(["-c", wait, &me, &std::process::id().to_string()]).spawn().map_err(|e| e.to_string()));
            if let (Ok(_), Some(w)) = (started, window.upgrade()) {
                w.close();
            }
        });
        dialog.present(self.window.upgrade().as_ref());
    }

    /// The list shows the new state at once. The next check proves it.
    fn settle(&self, run: &Run, t: &Transaction) {
        let Some(idx) = self.index(&t.plan.item) else { return };
        self.checked.borrow_mut().remove(&idx);
        if t.outcome != Outcome::Done {
            return;
        }
        let item = &mut self.scan.borrow_mut().items[idx];
        match t.plan.action {
            Action::Update => {}
            Action::Clean => item.bytes = None,
            Action::Rollback | Action::Uninstall => {
                item.status = Status::CannotCheck("It was changed just now. Check again to see how it is.".into());
                return;
            }
            Action::Backup | Action::Test => return,
        }
        if item.source == "system" {
            run.kernel.set(new_kernel(&item.details, &self.kernel));
        } else {
            item.installed = t.plan.to.clone();
        }
        item.target = None;
        item.status = Status::Current;
        item.advice = Advice::Nothing;
        self.opinions.borrow_mut().remove(&t.plan.item);
    }

    /// Tells the owner, but only when the window is not in front. Asked for directly: GTK's own way needs a program that runs only once at a time.
    fn notify(&self, hero: &Hero) {
        if self.window.upgrade().is_none_or(|w| w.is_active()) {
            return;
        }
        // Most desktops read the text as markup.
        let body = glib::markup_escape_text(&hero.sub);
        let hints = std::collections::HashMap::from([("desktop-entry", APP_ID.to_variant())]);
        let note = ("Equinox", 0u32, APP_ID, hero.title.as_str(), body.as_str(), Vec::<String>::new(), hints, -1i32).to_variant();
        gio::spawn_blocking(move || {
            let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
            bus.call_sync(Some("org.freedesktop.Notifications"), "/org/freedesktop/Notifications", "org.freedesktop.Notifications", "Notify", Some(&note), None, gio::DBusCallFlags::NONE, 3000, gio::Cancellable::NONE)
        });
    }

    // ---- the list below the ring ----

    fn run_row(self: &Rc<Self>, id: &str, name: &str) -> Rc<Row> {
        let scan = self.scan.borrow();
        let Some(idx) = scan.items.iter().position(|i| i.id == id) else {
            return Row::new(&style::line_tile(("ua-package-symbolic", "plain")), name, "").still();
        };
        // In the history these would be the programs of today's update, not of that one.
        self.known_row(idx, self.page.get() == Page::Home)
    }

    pub(super) fn list_run(self: &Rc<Self>) {
        let Some(run) = self.run.borrow().clone() else { return };
        for warning in &*run.warnings.borrow() {
            let c = card();
            c.append(&label("Please note", "warn-text"));
            c.append(&label(warning, ""));
            self.home.lists.append(&c);
        }
        if self.phase.get() == Phase::Running {
            let plans = run.plans.borrow();
            let (all, list) = group("This round", &plans.len().to_string(), None);
            for (n, plan) in plans.iter().enumerate() {
                let row = self.run_row(&plan.item, &plan.name);
                run.dress(&row, n);
                list.append(&row.root);
                self.home.rows.borrow_mut().insert(plan.item.clone(), row);
            }
            self.home.lists.append(&all);
        } else {
            self.list_results(&run);
        }
        self.list_left_out(&run);
        self.home.lists.append(&run.raw);
    }

    fn list_results(self: &Rc<Self>, run: &Run) {
        let results = run.results.borrow();
        let good = |t: &Transaction| t.outcome == Outcome::Done;
        let left = |t: &Transaction| matches!(t.outcome, Outcome::Skipped(_));
        let updated = if results.iter().all(|t| t.plan.action == Action::Update) { "Just updated" } else { "Just done" };
        for (title, want) in [("Did not work", &(|t: &Transaction| !good(t) && !left(t)) as &dyn Fn(&Transaction) -> bool), (updated, &good), ("Left as it is", &left)] {
            let rows: Vec<&Transaction> = results.iter().filter(|t| want(t)).collect();
            if rows.is_empty() {
                continue;
            }
            let (all, list) = group(title, &rows.len().to_string(), None);
            for t in rows {
                list.append(&self.result_row(t).root);
            }
            self.home.lists.append(&all);
        }
    }

    pub(super) fn result_row(self: &Rc<Self>, t: &Transaction) -> Rc<Row> {
        let row = self.run_row(&t.plan.item, &t.plan.name);
        row.versions("", version(&t.plan, t.outcome == Outcome::Done));
        row.lines(if t.outcome == Outcome::Done { 2 } else { 4 });
        row.say("", &result_line(t, &t.plan.undo));
        mark_result(&row, &t.outcome);
        if t.outcome == Outcome::Done && t.plan.action == Action::Update && t.backup.is_some() {
            let back = link("Go back", &format!("Go back to the old version of {}", t.plan.name));
            let id = t.plan.item.clone();
            self.act(&back, move |ui| ui.go_back_for(&id));
            row.extra(Some(&back));
        }
        if matches!(&t.outcome, Outcome::Skipped(why) if why == engine::LIST_CHANGED || why == UNCHECKED) {
            let again = link("Check again", "Check for updates again");
            self.act(&again, Self::rescan);
            row.extra(Some(&again));
        }
        if matches!(&t.outcome, Outcome::Skipped(why) if why.starts_with(engine::ASKED)) {
            let answer = link("Answer it in a terminal", &format!("Answer the question about {} in a terminal", t.plan.name));
            let plan = admin::by_hand(&t.plan);
            self.act(&answer, move |ui| ui.apply(vec![plan.clone()], vec![], HashMap::new()));
            row.extra(Some(&answer));
        }
        row
    }

    fn list_left_out(self: &Rc<Self>, run: &Run) {
        if run.left_out.is_empty() {
            return;
        }
        let (all, list) = group("Left out this time", &run.left_out.len().to_string(), None);
        for m in &run.left_out {
            let row = self.run_row(&m.id, &m.name);
            row.lines(3);
            row.say("", &m.why);
            row.mark("ua-player-pause-symbolic", "plain", "Left out this time");
            list.append(&row.root);
        }
        self.home.lists.append(&all);
    }
}

impl Run {
    fn needs_password_for(&self) -> String {
        let plans = self.plans.borrow();
        what_for(&self.batch.borrow().iter().map(|n| &plans[*n]).filter(|p| admin::needed(p)).map(in_a_sentence).collect::<Vec<_>>())
    }
}

/// Why the password is asked for.
pub(super) fn what_for(names: &[&str]) -> String {
    match names {
        [] => "It is needed to change the system.".into(),
        [one] => format!("For {one}."),
        [one, more @ ..] => format!("For {one} and {} more.", more.len()),
    }
}

fn in_a_sentence(plan: &Plan) -> &str {
    if plan.item.starts_with("system:") { "the system" } else { &plan.name }
}

/// Something that was left undone, and what it would have changed.
pub(super) struct Open {
    pub plan: Plan,
    pub change: String,
    /// It was never started, so its plan stays good for the same change.
    pub kept: bool,
}

/// The same thing as it is now.
pub(super) struct Fresh {
    pub item: Item,
    pub plan: Result<Plan>,
}

/// Looks only at the sources of what is open, and lets the assistant read what is new about it. Changes nothing.
fn fresh(open: &[Open], demo: Option<&Demo>, settings: &Settings, stop: &AtomicBool, on: &(dyn Fn(Look) + Sync)) -> Vec<Fresh> {
    let by_source: BTreeMap<&str, &str> = open.iter().map(|o| (o.plan.item.split(':').next().unwrap_or(""), o.plan.item.as_str())).collect();
    let items: Vec<Item> = match demo {
        Some(demo) => demo.look_again(),
        None => by_source.values().flat_map(|id| engine::scan_some(&|_| {}, Some(id)).items).collect(),
    };
    let items: Vec<Item> = items.into_iter().filter(|i| open.iter().any(|o| o.plan.item == i.id)).collect();
    match demo {
        Some(demo) => demo.look(&items, stop, on),
        None => drop(crate::assistant::look(&items, settings, stop, on)),
    }
    let plan = |item: &Item| match open.iter().find(|o| o.plan.item == item.id && o.kept && o.change == item.change()) {
        Some(same) => Ok(same.plan.clone()),
        None if demo.is_some() => Ok(Demo::plan(item.clone(), Action::Update, item.target.clone())),
        None => engine::plan(item, Action::Update, None),
    };
    items.into_iter().map(|item| Fresh { plan: plan(&item), item }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_second_look_keeps_only_plans_that_are_still_the_same() {
        let demo = Demo::new("tests/fixtures/demo.json", 1000.);
        let scan = demo.scan(&|_| {}).unwrap();
        let of = |id: &str| scan.items.iter().find(|i| i.id == id).unwrap().clone();
        let (system, npm) = (of("system:pacman"), of("npm:npm"));
        let marked = |item: &Item| Plan { undo: "the first plan".into(), ..Demo::plan(item.clone(), Action::Update, item.target.clone()) };
        let plans = vec![marked(&system), marked(&npm)];
        let results = demo.run(plans, &|_| {}, &AtomicBool::new(false), &{
            let (say, answers) = mpsc::channel();
            say.send(Password::try_from("x".to_owned()).ok()).unwrap();
            answers
        });
        let results = results.unwrap();
        assert_eq!(results.iter().map(|t| t.outcome.clone()).collect::<Vec<_>>(), [Outcome::Skipped(engine::LIST_CHANGED.into()), Outcome::Skipped(engine::NOT_STARTED.into())]);
        let open: Vec<Open> = results.iter().zip([&system, &npm]).map(|(t, i)| Open { plan: t.plan.clone(), change: i.change(), kept: t.outcome == Outcome::Skipped(engine::NOT_STARTED.into()) }).collect();
        let said = Mutex::new(vec![]);
        let now = fresh(&open, Some(&demo), &Settings::default(), &AtomicBool::new(false), &|l| if let Look::Opinion { id, opinion } = l { said.lock().unwrap().push((id, opinion)) });
        assert_eq!(now.iter().map(|f| (f.item.id.as_str(), f.plan.as_ref().unwrap().undo == "the first plan")).collect::<Vec<_>>(), [("system:pacman", false), ("npm:npm", true)]);
        // Another list, and an opinion about exactly that one.
        assert!(now[0].item.change() != system.change());
        assert!(said.lock().unwrap().iter().any(|(id, o)| id == "system:pacman" && o.about == now[0].item.change()));
        // An old yes does not cover it, what did not change keeps its yes.
        assert!(!Yes::to(&system, None).covers(&now[0].item, None) && Yes::to(&npm, None).covers(&now[1].item, None));
        // The next time the list stays as it is.
        let plan = now[0].plan.clone().unwrap();
        let end = demo.run(vec![Plan { steps: vec![], ..plan }], &|_| {}, &AtomicBool::new(false), &mpsc::channel().1).unwrap();
        assert_eq!(end[0].outcome, Outcome::Done);
        assert_eq!(what_for(&["the system"]), "For the system.");
    }
}
