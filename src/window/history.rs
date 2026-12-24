//! What was changed before, day by day, and one page for every change.
use super::{helpers::*, row::*, state::*, steps::steps, *};

const DAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/// "Today", "Yesterday", "Saturday, 19 December". The year only when it is another one.
fn day_in_words(then: &glib::DateTime, now: &glib::DateTime) -> String {
    let same = |a: &glib::DateTime| a.ymd() == then.ymd();
    if same(now) {
        return "Today".into();
    }
    if now.add_days(-1).is_ok_and(|y| same(&y)) {
        return "Yesterday".into();
    }
    let day = format!("{}, {} {}", DAYS[then.day_of_week() as usize - 1], then.day_of_month(), MONTHS[then.month() as usize - 1]);
    if then.year() == now.year() { day } else { format!("{day} {}", then.year()) }
}

/// Day and clock time of a moment.
pub(super) fn moment(seconds: i64) -> (String, String) {
    let known = || {
        let (then, now) = (glib::DateTime::from_unix_local(seconds)?, glib::DateTime::now_local()?);
        Ok::<_, glib::BoolError>((day_in_words(&then, &now), then.format("%H:%M")?.into()))
    };
    known().unwrap_or(("Date unknown".into(), String::new()))
}

/// "Today at 14:05, it took 9 seconds."
fn when(t: &Transaction) -> String {
    let (day, time) = moment(t.started);
    let long = t.finished.map_or("When it ended is not known.".into(), |end| format!("It took {}.", took(end - t.started)));
    format!("{day} at {time}. {long}")
}

fn from_to(plan: &Plan) -> String {
    let from = plan.from.as_deref().unwrap_or("version unknown");
    match (&plan.to, plan.action) {
        (Some(to), _) => format!("{from} → {to}"),
        (None, Action::Rollback) => format!("{from} → the version before"),
        (None, Action::Uninstall) => format!("{from} → removed"),
        _ => from.into(),
    }
}

fn part(title: &str, text: &str) -> gtk::Box {
    let c = card();
    c.append(&label(title, "heading"));
    let l = label(text, "");
    l.set_selectable(true);
    c.append(&l);
    c
}

impl Ui {
    pub(super) fn history(self: &Rc<Self>) {
        let past = self.past.borrow();
        if past.is_empty() && self.phase.get() == Phase::Checking {
            return self.body.append(&label("Still looking. This page fills when the check is done.", "heading"));
        }
        if past.is_empty() {
            self.body.append(&label("Nothing has been changed yet.", "heading"));
            return self.body.append(&label("Every update, copy and removal is listed here afterwards, with the way back.", "muted"));
        }
        let mut day = String::new();
        let mut list = column(0);
        for (n, t) in past.iter().enumerate().filter(|(n, _)| is_last_word(&past, *n)).take(200) {
            let (this, time) = moment(t.started);
            if this != day {
                let (all, rows) = group(&this, "", None);
                self.body.append(&all);
                (day, list) = (this, rows);
            }
            list.append(&self.past_row(n, t, &time).root);
        }
    }

    fn past_row(self: &Rc<Self>, n: usize, t: &Transaction, time: &str) -> Rc<Row> {
        let row = Row::new(&self.past_tile(t, false), &t.plan.name, "");
        row.versions("", run::version(&t.plan, t.outcome == Outcome::Done));
        row.lines(2);
        row.say(time, &format!("{}. {}", t.plan.action.label(), if t.outcome == Outcome::Done { "Done.".into() } else { outcome(&t.outcome) }));
        run::mark_result(&row, &t.outcome);
        if let Some(idx) = self.way_back(n) {
            let back = link("Go back", &format!("Go back to an older version of {}", t.plan.name));
            self.act(&back, move |ui| ui.review_one(idx, Action::Rollback, None));
            row.extra(Some(&back));
        }
        self.click(&row.open, move |ui| ui.entry(n));
        row
    }

    fn past_tile(&self, t: &Transaction, big: bool) -> gtk::Image {
        let scan = self.scan.borrow();
        match scan.items.iter().find(|i| i.id == t.plan.item) {
            Some(item) if big => style::big_tile(item),
            Some(item) => style::tile(item),
            None => style::line_tile(("ua-package-symbolic", "plain")),
        }
    }

    /// Only the newest copy can be put back, so only the newest change offers it, and only where the check found one.
    fn way_back(&self, n: usize) -> Option<usize> {
        let past = self.past.borrow();
        let id = &past.get(n)?.plan.item;
        let newest = past.iter().position(|t| t.plan.item == *id) == Some(n);
        self.index(id).filter(|idx| newest && self.scan.borrow().items[*idx].actions.contains(&Action::Rollback))
    }

    /// One change with everything known about it.
    pub(super) fn entry(self: &Rc<Self>, n: usize) {
        let Some(t) = self.past.borrow().get(n).cloned() else { return };
        self.detail.set(true);
        self.start_page("History", true);
        self.body.append(&page_head(&self.past_tile(&t, true), &t.plan.name, &format!("{}: {}", t.plan.action.label(), from_to(&t.plan))));
        let end = card();
        end.append(&label(&if t.outcome == Outcome::Done { "Done.".into() } else { outcome(&t.outcome) }, "heading"));
        end.append(&label(&when(&t), ""));
        self.body.append(&end);
        if !t.plan.steps.is_empty() {
            let fold = gtk::Expander::new(Some("Exact steps"));
            let text = label(&steps(&t.plan), "monospace");
            text.set_selectable(true);
            fold.set_child(Some(&text));
            let c = card();
            c.append(&fold);
            self.body.append(&c);
        }
        if let Some(copy) = t.backup.as_ref().filter(|b| !b.as_os_str().is_empty()) {
            let there = if self.demo.is_some() || copy.exists() { "" } else { "\nIt has been cleared since then." };
            self.body.append(&part("Saved copy", &format!("{}{there}", copy.display())));
        }
        if let Some(idx) = self.way_back(n) {
            let back = button("Go back to an older version");
            self.act(&back, move |ui| ui.review_one(idx, Action::Rollback, None));
            self.action(&back);
        }
        self.focus_content();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_words() {
        let at = |y, m, d, h| glib::DateTime::from_utc(y, m, d, h, 30, 0.).unwrap();
        let now = at(2026, 12, 23, 0);
        for (then, want) in [
            (at(2026, 12, 23, 0), "Today"),
            // Less than a day ago, but not today.
            (at(2026, 12, 22, 23), "Yesterday"),
            (at(2026, 12, 21, 23), "Monday, 21 December"),
            (at(2026, 12, 19, 9), "Saturday, 19 December"),
            (at(2025, 12, 23, 0), "Tuesday, 23 December 2025"),
        ] {
            assert_eq!(day_in_words(&then, &now), want);
        }
        assert_eq!(day_in_words(&at(2026, 12, 31, 23), &at(2027, 1, 1, 0)), "Yesterday");
    }

    #[test]
    fn from_and_to_are_told_for_every_kind() {
        let plan = |action, to: Option<&str>| Plan { from: Some("1".into()), to: to.map(Into::into), ..crate::sources::new_plan(&crate::policy::tests::update("npm", "a"), action, None, vec![]) };
        assert_eq!(from_to(&plan(Action::Update, Some("2"))), "1 → 2");
        assert_eq!(from_to(&plan(Action::Uninstall, None)), "1 → removed");
        assert_eq!(from_to(&plan(Action::Backup, None)), "1");
    }
}
