//! The side bar: search, the pages with their numbers, the assistant's card, settings.
use super::{helpers::*, ring, state::*, *};

pub(super) struct Side {
    pub root: adw::ToolbarView,
    pub search: gtk::SearchEntry,
    pub places: Vec<(Page, gtk::Button, gtk::Label)>,
    doing: gtk::Label,
}

impl Page {
    fn icon(self) -> &'static str {
        match self {
            Page::Home => "ua-home-symbolic",
            Page::Stage(Stage::System) => "ua-device-laptop-symbolic",
            Page::Stage(Stage::Everyday) => "ua-terminal-2-symbolic",
            Page::Stage(Stage::Decide) => "ua-hand-stop-symbolic",
            Page::Stage(Stage::Projects) => "ua-folder-code-symbolic",
            Page::Stage(Stage::Space) => "ua-database-symbolic",
            Page::All => "ua-apps-symbolic",
            Page::History => "ua-history-symbolic",
            Page::Assistant => "ua-sparkles-symbolic",
            Page::Settings => "ua-adjustments-horizontal-symbolic",
        }
    }
}

fn place(page: Page) -> (Page, gtk::Button, gtk::Label) {
    let line = gtk::Box::new(Horizontal, 11);
    let icon = gtk::Image::from_icon_name(page.icon());
    icon.set_pixel_size(18);
    line.append(&icon);
    let name = label(page.title(), "");
    name.set_hexpand(true);
    name.set_wrap(false);
    name.set_ellipsize(gtk::pango::EllipsizeMode::End);
    line.append(&name);
    let count = label("", "count");
    count.set_wrap(false);
    count.set_valign(gtk::Align::Center);
    line.append(&count);
    let b = gtk::Button::builder().child(&line).build();
    b.add_css_class("flat");
    b.add_css_class("place");
    (page, b, count)
}

fn card_face(doing: &gtk::Label) -> gtk::Box {
    let face = gtk::Box::new(Horizontal, 10);
    let tile = style::line_tile(("ua-sparkles-symbolic", "ok"));
    tile.set_valign(gtk::Align::Center);
    face.append(&tile);
    let text = column(1);
    text.set_valign(gtk::Align::Center);
    text.append(&label("Assistant", "row-name"));
    doing.set_wrap(false);
    doing.set_ellipsize(gtk::pango::EllipsizeMode::End);
    text.append(doing);
    face.append(&text);
    face
}

impl Side {
    pub fn new() -> Self {
        let search = gtk::SearchEntry::builder().placeholder_text("Search").build();
        named(&search, "Search everything that is installed");
        let list = column(2);
        list.add_css_class("side");
        list.append(&search);
        let mut places = vec![];
        let mut add = |to: &gtk::Box, page| {
            let place = place(page);
            to.append(&place.1);
            places.push(place);
        };
        list.append(&label("Updates", "part"));
        for page in [Page::Home, Page::Stage(Stage::System), Page::Stage(Stage::Everyday), Page::Stage(Stage::Decide), Page::Stage(Stage::Projects)] {
            add(&list, page);
        }
        list.append(&label("On this computer", "part"));
        for page in [Page::Stage(Stage::Space), Page::All, Page::History] {
            add(&list, page);
        }
        let below = column(6);
        below.add_css_class("side");
        add(&below, Page::Assistant);
        add(&below, Page::Settings);
        let doing = label("", "muted-small");
        if let Some((_, card, _)) = places.iter().find(|(p, ..)| *p == Page::Assistant) {
            card.set_child(Some(&card_face(&doing)));
            card.add_css_class("who");
        }
        let head = adw::HeaderBar::builder().show_title(false).build();
        let brand = gtk::Box::new(Horizontal, 10);
        brand.add_css_class("side-head");
        brand.append(&ring::logo());
        brand.append(&label("Equinox", "brand"));
        head.pack_start(&brand);
        let root = adw::ToolbarView::new();
        root.add_top_bar(&head);
        root.set_content(Some(&scrolled(&list)));
        root.add_bottom_bar(&below);
        Self { root, search, places, doing }
    }
}

impl Ui {
    pub(super) fn connect_side(self: &Rc<Self>) {
        for (page, b, _) in &self.side.places {
            let page = *page;
            self.click(b, move |ui| ui.show(page));
        }
        let weak = Rc::downgrade(self);
        self.side.search.connect_search_changed(move |entry| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.page.get() == Page::All && !ui.detail.get() {
                ui.search();
            } else if !entry.text().is_empty() {
                ui.show(Page::All);
            }
        });
        // In a narrow window the side bar covers the list.
        let weak = Rc::downgrade(self);
        self.side.search.connect_activate(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.draw_page(Page::All);
                ui.close_side();
                // Enter in the search means: to what was found.
                ui.sought.set(false);
                ui.focus_content();
            }
        });
    }

    pub(super) fn draw_side(&self) {
        for (page, b, count) in &self.side.places {
            if *page == self.page.get() { b.add_css_class("chosen") } else { b.remove_css_class("chosen") }
            let text = self.count(*page);
            count.set_text(&text);
            count.set_visible(!text.is_empty());
            let hot = *page == Page::Stage(Stage::Decide) && text != "0" && text != "?";
            if hot { count.add_css_class("hot") } else { count.remove_css_class("hot") }
            named(b, format!("{} {text}", page.title()).trim());
        }
        let doing = self.assistant_line();
        if let Some((_, card, _)) = self.side.places.iter().find(|(p, ..)| *p == Page::Assistant) {
            named(card, &format!("Assistant. {doing}"));
        }
        self.side.doing.set_text(&doing);
    }

    /// Empty while nobody knows. "?" where a check failed: that is not zero.
    fn count(&self, page: Page) -> String {
        let scan = self.scan.borrow();
        if page == Page::Home {
            let run = self.run.borrow().clone().filter(|_| self.phase.get() == Phase::Running);
            return run.map(|r| r.progress()).unwrap_or_default();
        }
        if self.phase.get() == Phase::Checking {
            return String::new();
        }
        // What needs a decision can come from any source.
        let failed = |stage| scan.problems.iter().any(|(s, _)| stage_of(s) == stage || stage == Stage::Decide || s == "The check");
        match page {
            Page::Stage(stage) => {
                let items = self.waiting(stage);
                let bytes: u64 = items.iter().filter_map(|n| scan.items[*n].bytes).sum();
                match stage {
                    _ if items.is_empty() && failed(stage) => "?".into(),
                    Stage::System => items.first().and_then(|n| scan.items[*n].target.as_ref()).map_or("0".into(), |t| t.version.split(' ').next().unwrap_or("").into()),
                    Stage::Space if bytes > 0 => crate::util::human(bytes),
                    _ => items.len().to_string(),
                }
            }
            Page::All if scan.items.is_empty() && !scan.problems.is_empty() => "?".into(),
            Page::All => same_programs(&scan.items).len().to_string(),
            _ => String::new(),
        }
    }
}
