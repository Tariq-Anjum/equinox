//! Every page but the home page.
use super::{helpers::*, row::*, state::*, *};

pub(super) fn origin(source: &str) -> &str {
    match source {
        "system" => "System",
        "aur" => "Community packages",
        "flatpak" => "Flatpak",
        "npm" => "npm",
        "uv" => "Python tools",
        "rustup" => "Rust",
        "tool" => "Installed by hand",
        "project" => "Folder with git",
        "space" => "Disk space",
        "other" => "Not managed yet",
        s => s,
    }
}

impl Ui {
    /// Opens a page. The keyboard goes to what is on it.
    pub(super) fn show(self: &Rc<Self>, page: Page) {
        self.draw_page(page);
        self.focus_content();
    }

    pub(super) fn draw_page(self: &Rc<Self>, page: Page) {
        // Whoever leaves the search has finished with it.
        if self.page.replace(page) == Page::All && page != Page::All {
            self.side.search.set_text("");
        }
        self.detail.set(false);
        self.draw_side();
        if page == Page::Home {
            self.start_page("", false);
            self.pages.set_visible_child_name("home");
            self.home.glow.set_visible(true);
            return self.draw_home();
        }
        self.start_page(page.title(), true);
        match page {
            Page::Home => {}
            // One item needs no list.
            Page::Stage(Stage::System) if let Some(idx) = self.only_system() => self.about_item(idx),
            Page::Stage(stage) => self.stage(stage),
            Page::All => self.all(),
            Page::History => self.history(),
            Page::Assistant => self.assistant_page(),
            Page::Settings => self.settings_page(),
        }
    }

    /// The system itself, when there is nothing else to say about it.
    fn only_system(&self) -> Option<usize> {
        let scan = self.scan.borrow();
        let failed = self.phase.get() == Phase::Checking || scan.problems.iter().any(|(s, _)| stage_of(s) == Stage::System);
        let mut all = (0..scan.items.len()).filter(|n| scan.items[*n].source == "system");
        all.next().filter(|_| !failed && all.next().is_none())
    }

    /// The updates that belong to one line of the side bar.
    pub(super) fn waiting(&self, stage: Stage) -> Vec<usize> {
        if stage == Stage::Decide {
            return self.at_place(Place::Decide);
        }
        let scan = self.scan.borrow();
        let here = |i: &Item| match stage {
            Stage::Everyday => matches!(i.stage, Stage::Everyday | Stage::Decide) && matches!(self.place(i), Place::Ready | Place::CanWait),
            _ => i.stage == stage,
        };
        (0..scan.items.len()).filter(|n| pending(&scan.items[*n]) && here(&scan.items[*n])).collect()
    }

    fn stage(self: &Rc<Self>, stage: Stage) {
        let items = self.waiting(stage);
        let scan = self.scan.borrow();
        self.body.append(&label(stage.subtitle(), "muted"));
        for (source, why) in scan.problems.iter().filter(|(s, _)| stage_of(s) == stage) {
            let c = card();
            c.append(&label(&format!("{source} could not be checked"), "warn-text"));
            c.append(&label(why, ""));
            self.body.append(&c);
        }
        if self.phase.get() == Phase::Checking {
            return self.body.append(&label("Still looking. This page fills when the check is done.", "heading"));
        }
        if items.is_empty() {
            return self.body.append(&label("Nothing waits here.", "heading"));
        }
        let mut rows = vec![];
        let (wait, now): (Vec<usize>, Vec<usize>) = items.iter().partition(|n| self.place(&scan.items[**n]) == Place::CanWait || theirs(&scan.items[**n]));
        for (title, some) in [(if stage == Stage::Everyday { "Ready" } else { "Waiting" }, now), ("Can wait", wait)] {
            if some.is_empty() {
                continue;
            }
            let count = if title == "Can wait" { nothing_to_do(some.len()) } else { some.len().to_string() };
            let (all, list) = group(title, &count, None);
            for n in self.sorted(&some) {
                let row = self.item_row(n);
                list.append(&row.root);
                rows.push((n, row));
            }
            self.body.append(&all);
        }
        // Clearing space is always done one by one, from the item itself.
        if stage != Stage::Space && items.iter().any(|n| selectable(&scan.items[*n])) {
            let b = button("");
            b.add_css_class("main");
            self.here.replace(Some((rows, b.clone())));
            self.count_ticked();
            self.act(&b, move |ui| ui.start(Some(&items)));
            self.action(&b);
        }
    }

    /// The button of the page that is open follows the ticks.
    pub(super) fn count_ticked(&self) {
        if let Some((rows, b)) = &*self.here.borrow() {
            let items: Vec<usize> = rows.iter().map(|(n, _)| *n).collect();
            let (_, text, on) = start(self.selected(Some(&items)).len());
            b.set_label(&text);
            named(b, &text);
            b.set_sensitive(on && self.phase.get() != Phase::Running && !self.waits());
        }
    }

    /// Everything, or what the search field in the side bar asks for. A program found twice is one line.
    fn all(self: &Rc<Self>) {
        let (all, list) = group("Everything found", "", None);
        self.body.append(&all);
        let empty = column(12);
        let nothing = label("", "heading");
        empty.append(&nothing);
        let clear = button("Clear the search");
        clear.set_halign(gtk::Align::Start);
        self.click(&clear, |ui| ui.side.search.set_text(""));
        empty.append(&clear);
        self.body.append(&empty);
        let mut rows = vec![];
        let scan = self.scan.borrow();
        for same in same_programs(&scan.items) {
            let row = if let [one] = same[..] { self.item_row(one) } else { self.twin_row(&same) };
            list.append(&row.root);
            let text = |n: &usize| format!("{} {} {}", scan.items[*n].name, origin(&scan.items[*n].source), scan.items[*n].id);
            rows.push((same.iter().map(text).collect::<Vec<_>>().join(" ").to_lowercase(), row));
        }
        let count = all.first_child().and_then(|head| head.last_child()).and_downcast::<gtk::Label>();
        self.found.replace(Some(Box::new(move |query| {
            let key = query.trim().to_lowercase();
            let mut found = 0;
            for (text, row) in &rows {
                let show = text.contains(&key);
                row.root.set_visible(show);
                found += usize::from(show);
            }
            nothing.set_text(&if key.is_empty() { "Nothing was found.".into() } else { format!("Nothing here is called “{}”.", query.trim()) });
            clear.set_visible(!key.is_empty());
            empty.set_visible(found == 0);
            all.set_visible(found > 0);
            if let Some(count) = &count {
                count.set_text(&found.to_string());
            }
        })));
        self.search();
    }

    /// One line for a program that came from two sources. It opens the choice between them.
    fn twin_row(self: &Rc<Self>, same: &[usize]) -> Rc<Row> {
        let scan = self.scan.borrow();
        let new: Vec<usize> = same.iter().copied().filter(|n| selectable(&scan.items[*n])).collect();
        // The one with something new is the one that matters.
        let main = new.first().copied().unwrap_or(same[0]);
        let item = &scan.items[main];
        let row = Row::new(&style::tile(item), &item.name, "");
        if let [one] = new[..] {
            self.dress(&row, one);
        } else {
            row.mark("ua-chevron-right-symbolic", "plain", "Open it to choose one");
        }
        let from: Vec<&str> = same.iter().map(|n| details::origin_in_line(&scan.items[*n].source)).collect();
        row.say("", &format!("Is here {}: {}.", if from.len() == 2 { "twice".into() } else { format!("{} times", from.len()) }, from.join(" and ")));
        let same = same.to_vec();
        self.click(&row.open, move |ui| ui.choose_twin(&same));
        row
    }

    fn choose_twin(self: &Rc<Self>, same: &[usize]) {
        let dialog = adw::Dialog::builder().title("Which one?").content_width(440).build();
        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::new());
        let list = column(3);
        list.add_css_class("rows");
        for idx in same {
            let scan = self.scan.borrow();
            let item = &scan.items[*idx];
            let row = Row::new(&style::tile(item), origin(&item.source), "");
            row.say("", item.path.as_ref().map_or(item.name.clone(), |p| p.display().to_string()).as_str());
            row.versions("", item.installed.as_deref().unwrap_or(""));
            row.mark("ua-chevron-right-symbolic", "plain", "Open it");
            let (weak, idx) = (dialog.downgrade(), *idx);
            self.click(&row.open, move |ui| {
                if let Some(d) = weak.upgrade() {
                    d.close();
                }
                ui.details(idx);
            });
            list.append(&row.root);
        }
        let page = column(0);
        page.add_css_class("page");
        page.append(&list);
        view.set_content(Some(&page));
        dialog.set_child(Some(&view));
        dialog.present(self.window.upgrade().as_ref());
    }

    pub(super) fn search(&self) {
        if let Some(found) = &*self.found.borrow() {
            found(&self.side.search.text());
        }
    }

    /// After the switch: ticks by the owner stay, all others follow the rules.
    pub(super) fn tick_again(&self) {
        if self.phase.get() == Phase::Running {
            return;
        }
        let scan = self.scan.borrow();
        let own = self.touched.borrow();
        let mut checked = self.checked.borrow_mut();
        checked.retain(|n| own.contains(n));
        checked.extend((0..scan.items.len()).filter(|n| !own.contains(n) && self.runs_by_itself(&scan.items[*n])));
    }
}
