//! Work beside the window, the check, and from a tick to a plan the owner has seen.
use super::{helpers::*, run::Missing, steps::steps, *};

/// Whether updating it needs administrator rights, read from its real plan. Other sources never have such a step for an update, and some would ask the internet for theirs.
fn needs_password(item: &Item, plan: impl Fn(&Item) -> Result<Plan>) -> bool {
    matches!(item.source.as_str(), "system" | "aur") && selectable(item) && plan(item).is_ok_and(|p| admin::needed(&p))
}

/// Everything this app ever did, also what a check has just put right. Not for the window's own thread: it takes longer with every update.
pub(super) fn history(demo: Option<&Demo>) -> Vec<Transaction> {
    debug_assert!(std::thread::current().name().is_none(), "the history was read by the window itself");
    demo.map_or_else(engine::history, Demo::history)
}

/// What a check brings: the list, what needs the password, and the history.
type Found = (Scan, HashSet<String>, Vec<Transaction>);

enum Message<E, T> {
    Event(E),
    End(Result<T>),
}

impl Ui {
    /// Runs `job` in its own thread. What it reports arrives here, in order.
    pub(super) fn background<E: Send + 'static, T: Send + 'static>(
        self: &Rc<Self>,
        job: impl FnOnce(&(dyn Fn(E) + Sync)) -> Result<T> + Send + 'static,
        event: impl Fn(&Rc<Self>, E) + 'static,
        done: impl FnOnce(&Rc<Self>, Result<T>) + 'static,
    ) {
        let (tx, rx) = mpsc::sync_channel(256);
        std::thread::spawn(move || {
            let result = job(&|ev| drop(tx.send(Message::Event(ev))));
            crate::util::give_back();
            drop(tx.send(Message::End(result)));
        });
        let ui = self.clone();
        let mut done = Some(done);
        glib::timeout_add_local(Duration::from_millis(35), move || {
            for _ in 0..128 {
                let result = match rx.try_recv() {
                    Ok(Message::Event(ev)) => {
                        event(&ui, ev);
                        continue;
                    }
                    Ok(Message::End(result)) => result,
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => Err("The task stopped before reporting a result.".into()),
                };
                if let Some(done) = done.take() {
                    done(&ui, result);
                }
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

    /// A short job the owner waits for. Presses do nothing until it is over.
    pub(super) fn worker<T: Send + 'static>(self: &Rc<Self>, job: impl FnOnce() -> Result<T> + Send + 'static, done: impl FnOnce(&Rc<Self>, T) + 'static) {
        self.lock(true);
        self.background(
            move |_: &(dyn Fn(()) + Sync)| job(),
            |_, ()| {},
            |ui, result| {
                ui.lock(false);
                match result {
                    Ok(value) => done(ui, value),
                    Err(e) => ui.error(&e),
                }
            },
        );
    }

    /// The settings, from the disk or the demo's story.
    fn read_settings(&self) {
        match self.demo.as_ref().map(|d| d.story()) {
            Some(story) => {
                // Later checks keep what was changed in the demo.
                if self.scan.borrow().finished == 0 {
                    self.settings.replace(story.settings);
                }
            }
            None => match crate::assistant::settings() {
                Ok(s) => drop(self.settings.replace(s)),
                Err(e) => self.troubles.borrow_mut().push(e),
            },
        }
    }

    pub(super) fn rescan(self: &Rc<Self>) {
        self.stop_reading();
        self.round.waiting.take();
        self.end_crew();
        self.notice.take();
        self.remark.take();
        self.troubles.borrow_mut().clear();
        self.checks.borrow_mut().clear();
        self.arrived.set(false);
        self.read_settings();
        self.enter(Phase::Checking);
        if self.page.get() == Page::Home && !self.detail.get() {
            // The keyboard stays where it is, or nowhere when that went away.
            self.draw_page(Page::Home);
            self.leave_search();
        } else {
            self.show(Page::Home);
        }
        let demo = self.demo.clone();
        self.background(
            move |on: &(dyn Fn(Event) + Sync)| {
                let scan = match &demo {
                    None => engine::scan(on),
                    Some(demo) => demo.scan(on)?,
                };
                let plan = |i: &Item| if demo.is_some() { Ok(Demo::plan(i.clone(), Action::Update, None)) } else { engine::plan(i, Action::Update, None) };
                let rights = scan.items.iter().filter(|i| needs_password(i, plan)).map(|i| i.id.clone()).collect();
                Ok((scan, rights, history(demo.as_ref())))
            },
            |ui, event| match event {
                Event::ScanStarted { sources } => {
                    ui.checks.replace(sources.into_iter().map(|s| (s, None)).collect());
                    ui.draw_home();
                }
                Event::SourceDone { source, found, problem } => ui.check_done(&source, found, problem),
                Event::Output { line } => {
                    ui.remark.replace(Some(line));
                    ui.draw_hero();
                }
                _ => {}
            },
            Self::scanned,
        );
    }

    fn scanned(self: &Rc<Self>, found: Result<Found>) {
        // The numbers of the items are new, so an open one cannot stay.
        if self.detail.get() {
            self.show(self.page.get());
        }
        self.checked.borrow_mut().clear();
        self.touched.borrow_mut().clear();
        self.opinions.borrow_mut().clear();
        match found {
            Ok((scan, rights, past)) => {
                self.scan.replace(scan);
                self.past.replace(past);
                self.round.rights.replace(rights);
                self.read_about();
            }
            Err(e) => {
                self.scan.replace(Scan { problems: vec![("The check".into(), e)], ..Scan::default() });
                self.enter(Phase::Rest);
            }
        }
    }

    /// What is ticked, among these or everywhere.
    pub(super) fn selected(&self, among: Option<&[usize]>) -> Vec<usize> {
        let checked = self.checked.borrow();
        let scan = self.scan.borrow();
        (0..scan.items.len()).filter(|i| checked.contains(i) && among.is_none_or(|a| a.contains(i)) && selectable(&scan.items[*i])).collect()
    }

    /// Updates what is ticked. What the owner ticked against the rules is shown once more before. While the assistant reads, the press waits for it.
    pub(super) fn start(self: &Rc<Self>, among: Option<&[usize]>) {
        if self.phase.get() == Phase::Reading {
            return self.start_when_read(among);
        }
        let selected = self.selected(among);
        let scan = self.scan.borrow();
        let by_hand = selected.iter().map(|i| &scan.items[*i]).filter(|i| !self.runs_by_itself(i)).map(|i| i.id.clone()).collect();
        let requests = selected.iter().map(|i| (scan.items[*i].clone(), scan.items[*i].target.clone())).collect();
        self.plan(requests, Action::Update, by_hand);
    }

    pub(super) fn review_one(self: &Rc<Self>, idx: usize, action: Action, target: Option<Candidate>) {
        let item = self.scan.borrow().items[idx].clone();
        if !item.in_use.is_empty() {
            self.error(&format!("Close {} first.", item.name));
            return;
        }
        // What may run without a tick needs no second look either.
        let routine = action == Action::Update && target == item.target && self.runs_by_itself(&item);
        let shown = if routine { HashSet::new() } else { HashSet::from([item.id.clone()]) };
        self.plan(vec![(item, target)], action, shown);
    }

    /// Looks the program up again first, because its version has just changed.
    pub(super) fn go_back_for(self: &Rc<Self>, id: &str) {
        let known = self.index(id).map(|n| self.scan.borrow().items[n].clone());
        let (demo, id) = (self.demo.is_some(), id.to_owned());
        self.worker(
            move || {
                if demo {
                    let item = known.ok_or("It is not in the list any more.")?;
                    return Ok(Demo::plan(item, Action::Rollback, None));
                }
                let scan = engine::scan_some(&|_| {}, Some(&id));
                let item = scan.items.iter().find(|i| i.id == id).ok_or("It was not found any more. Check again first.")?;
                engine::plan(item, Action::Rollback, None)
            },
            |ui, plan| ui.review_and_run(vec![plan], vec![], &HashSet::new()),
        );
    }

    fn plan(self: &Rc<Self>, requests: Vec<(Item, Option<Candidate>)>, action: Action, shown: HashSet<String>) {
        if requests.is_empty() {
            return;
        }
        self.prepare(requests, action, move |ui, plans, missing| {
            if plans.is_empty() {
                ui.error(&missing.iter().map(|m| format!("{}: {}", m.name, m.why)).collect::<Vec<_>>().join("\n"));
            } else if plans.iter().any(|p| shown.contains(&p.item)) {
                ui.review_and_run(plans, missing, &shown);
            } else {
                ui.apply(plans, missing, HashMap::new());
            }
        });
    }

    /// Plans for these, and which could not be made. One of those does not block the others.
    pub(super) fn prepare(self: &Rc<Self>, requests: Vec<(Item, Option<Candidate>)>, action: Action, then: impl FnOnce(&Rc<Self>, Vec<Plan>, Vec<Missing>) + 'static) {
        let demo = self.demo.clone();
        self.worker(
            move || {
                let mut missing: Vec<Missing> = vec![];
                let plans: Vec<Plan> = requests
                    .into_iter()
                    .filter_map(|(item, target)| {
                        let plan = match &demo {
                            Some(demo) => demo.try_plan(&item, action, target),
                            None => engine::plan(&item, action, target.as_ref()),
                        };
                        plan.map_err(|why| missing.push(Missing { id: item.id, name: item.name, why })).ok()
                    })
                    .collect();
                Ok((plans, missing))
            },
            move |ui, (plans, missing)| then(ui, plans, missing),
        );
    }

    /// What the owner says yes to with a review that is shown now.
    pub(super) fn yes_to<'a>(&self, ids: impl Iterator<Item = &'a String>) -> HashMap<String, state::Yes> {
        let scan = self.scan.borrow();
        ids.filter_map(|id| scan.items.iter().find(|i| i.id == *id)).map(|i| (i.id.clone(), state::Yes::to(i, self.opinion(i)))).collect()
    }

    fn review_and_run(self: &Rc<Self>, plans: Vec<Plan>, missing: Vec<Missing>, shown: &HashSet<String>) {
        let yes = self.yes_to(shown.iter());
        let (run, left) = (plans.clone(), missing.clone());
        self.review(&plans, &missing, shown, move |ui| ui.apply(run.clone(), left.clone(), yes.clone()));
    }
}

fn plan_row(plan: &Plan, item: Option<&Item>, opinion: Option<&Opinion>, demo: bool) -> gtk::Box {
    let row = card();
    let head = gtk::Box::new(Horizontal, 13);
    if let Some(item) = item {
        head.append(&style::tile(item));
    }
    head.append(&label(&plan.name, "row-name"));
    row.append(&head);
    // Why the owner is asked comes first.
    if let Some(o) = opinion {
        row.append(&label(&state::verdict(o), "heading"));
        row.append(&label(&o.reason, ""));
    }
    let to = plan.to.as_deref().unwrap_or(match plan.action {
        Action::Rollback => "Previous version",
        Action::Uninstall => "Removed",
        other => other.label(),
    });
    row.append(&label(
        &format!("{} → {to}", plan.from.as_deref().unwrap_or("Current")),
        "",
    ));
    if let Some(item) = item.filter(|_| plan.action != Action::Rollback) {
        row.append(&label(item.risk.label(), if item.risk == Risk::Low { "heading" } else { "warn-text" }));
        if let Some(bytes) = item.bytes {
            row.append(&label(&glib::format_size(bytes), "meta"));
        }
        for reason in &item.reasons {
            if !plan.warnings.contains(reason) {
                row.append(&label(reason, ""));
            }
        }
    }
    for warning in &plan.warnings {
        row.append(&label(warning, ""));
    }
    row.append(&label(&plan.undo, ""));
    if let Some(changes) = item.filter(|_| plan.action == Action::Update).and_then(changes::fold) {
        row.append(&changes);
    }
    row.append(&exact_steps(plan, demo));
    row
}

fn exact_steps(plan: &Plan, demo: bool) -> gtk::Expander {
    let expanded = gtk::Expander::new(Some("Exact steps"));
    let text = if demo {
        "Simulate success. No commands will run.".to_owned()
    } else {
        steps(plan)
    };
    let code = label(&text, "monospace");
    code.set_selectable(true);
    expanded.set_child(Some(&code));
    expanded
}

fn confirmation(plans: &[Plan]) -> gtk::Button {
    let first = &plans[0];
    let destructive = matches!(first.action, Action::Clean | Action::Uninstall);
    let confirm = button(&if plans.len() == 1 {
        format!(
            "{} {}",
            if first.action == Action::Rollback {
                "Go back for"
            } else {
                first.action.label()
            },
            first.name
        )
    } else {
        format!("Update {} items", plans.len())
    });
    confirm.add_css_class(if destructive {
        "destructive-action"
    } else {
        "main"
    });
    confirm
}

impl Ui {
    /// Shows the plans in `shown` before anything happens; none named: all of them. The others go along. `then` follows a yes.
    pub(super) fn review(self: &Rc<Self>, plans: &[Plan], missing: &[Missing], shown: &HashSet<String>, then: impl Fn(&Rc<Self>) + 'static) {
        let dialog = adw::Dialog::builder().title("Look at this first").content_width(540).build();
        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::new());
        let rows = column(12);
        rows.add_css_class("page");
        if self.demo.is_some() {
            rows.append(&label("Demo only. Nothing will change.", "heading"));
        }
        if !missing.is_empty() {
            rows.append(&label("Left out for now", "heading"));
            missing.iter().for_each(|m| rows.append(&label(&format!("{}: {}", m.name, m.why), "")));
        }
        let scan = self.scan.borrow();
        let look: Vec<&Plan> = plans.iter().filter(|p| shown.is_empty() || shown.contains(&p.item)).collect();
        for plan in &look {
            let item = scan.items.iter().find(|i| i.id == plan.item);
            let opinion = item.filter(|_| plan.action == Action::Update).and_then(|i| self.opinion(i));
            rows.append(&plan_row(plan, item, opinion.as_ref(), self.demo.is_some()));
        }
        if look.len() < plans.len() {
            rows.append(&label(&format!("{} go along with it. Those need no look.", state::many(plans.len() - look.len(), "routine update", "routine updates")), "muted"));
        }
        // As high as what is in it, up to 580 with the title and the buttons.
        let scroll = scrolled(&rows);
        scroll.set_propagate_natural_height(true);
        scroll.set_max_content_height(410);
        view.set_content(Some(&scroll));
        view.add_bottom_bar(&self.review_buttons(&dialog, plans, then));
        dialog.set_child(Some(&view));
        dialog.present(self.window.upgrade().as_ref());
    }

    fn review_buttons(self: &Rc<Self>, dialog: &adw::Dialog, plans: &[Plan], then: impl Fn(&Rc<Self>) + 'static) -> gtk::Box {
        let actions = column(8);
        actions.add_css_class("actions");
        let confirm = confirmation(plans);
        let weak = dialog.downgrade();
        self.act(&confirm, move |ui| {
            if let Some(dialog) = weak.upgrade()
                && dialog.close()
            {
                then(ui);
            }
        });
        let cancel = button("Cancel");
        let weak = dialog.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(d) = weak.upgrade() {
                d.close();
            }
        });
        actions.append(&confirm);
        actions.append(&cancel);
        dialog.set_focus(Some(&cancel));
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a hidden display"]
    fn a_rollback_review_shows_only_its_own_warnings() {
        adw::init().unwrap();
        let mut item = crate::policy::tests::update("tool", "jackett");
        let new_release = "The newest release is only a few hours old.";
        let restore = "Settings changed by the newer version may stay changed.";
        item.reasons = vec![new_release.into()];
        let mut plan = crate::sources::new_plan(&item, Action::Rollback, Some("1.0.0".into()), vec![]);
        plan.warnings = vec![restore.into()];
        let shows = |action, text: &str| {
            let row = plan_row(&Plan { action, ..plan.clone() }, Some(&item), None, false);
            std::iter::successors(row.first_child(), gtk::Widget::next_sibling)
                .any(|widget| widget.downcast_ref::<gtk::Label>().is_some_and(|label| label.text() == text))
        };
        assert!(shows(Action::Update, new_release));
        assert!(shows(Action::Rollback, restore));
        assert!(!shows(Action::Rollback, new_release));
    }

    /// Only the plan is made. Nothing of it is started.
    #[test]
    fn the_password_is_expected_where_the_real_plan_needs_it() {
        let with = |source: &str, meta: &[(&str, &str)]| {
            let mut item = crate::policy::tests::update(source, "x");
            item.meta.extend(meta.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())));
            // Which community packages are installed here must not matter.
            needs_password(&item, |i| if source == "aur" { crate::sources::aur::with_old_files(i, Action::Update, &["x"], Some(vec!["/old".into()])) } else { engine::plan(i, Action::Update, None) })
        };
        assert!(with("system", &[("list", "extra/a 2-1")]));
        // A routine community package is built and installed by this app. All others open a terminal, and sudo asks there.
        let routine = [("packages", "x"), ("repo", "/r"), (NEW_COMMIT, "abc")];
        assert!(with("aur", &[&routine[..], &[(ROUTINE, "1")]].concat()));
        assert!(!with("aur", &[&routine[..], &[(ROUTINE, "It needs other things than before.")]].concat()) && !with("aur", &[("packages", "x")]));
        // The others never have such a step for an update.
        assert!(!with("npm", &[]) && !with("flatpak", &[]) && !with("rustup", &[]));
    }
}
