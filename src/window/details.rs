//! The page of one item: what the assistant and the rules say, the versions, where it comes from, and what can be done with it.
use super::{helpers::*, row::*, state::*, *};
use crate::assistant;

pub(super) fn origin_in_line(source: &str) -> &'static str {
    match source {
        "system" => "",
        "aur" => "packed by the community",
        "flatpak" => "a Flatpak app",
        "npm" => "from npm",
        "uv" => "a Python tool",
        "rustup" => "from the Rust makers",
        "tool" => "installed by hand",
        "project" => "a folder with git",
        "space" => "disk space",
        _ => "a file nobody manages",
    }
}

/// "0.22.5 → 1.0.8, installed by hand"
fn about(item: &Item) -> String {
    let installed = item.installed.as_deref().unwrap_or("version unknown");
    let state = match (&item.status, &item.target) {
        (Status::Available, Some(t)) if item.source == "system" => format!("{} of {installed} have something new", t.version.split(' ').next().unwrap_or("")),
        (Status::Available, Some(t)) => format!("{installed} → {}", t.version),
        _ if item.stage == Stage::Space => item.bytes.map_or("Can be cleared".into(), crate::util::human),
        (Status::Current, _) => format!("{installed}, up to date"),
        (Status::Held, _) => format!("{installed}, kept at this version"),
        (Status::CannotCheck(_), _) if item.waits_for_yes().is_some() => format!("{installed}, waits for your yes"),
        (Status::CannotCheck(_), _) => format!("{installed}, could not be checked"),
        _ => installed.into(),
    };
    [state.as_str(), origin_in_line(&item.source)].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", ")
}

/// The name of the site of each address. Two pages of one site get a number.
fn sites(links: &[String]) -> Vec<(String, String)> {
    let site = |l: &str| Some(l.strip_prefix("https://")?.split(['/', '?', '#']).next()?.trim_start_matches("www.").to_owned()).filter(|s| !s.is_empty());
    let all: Vec<(String, String)> = links.iter().filter_map(|l| Some((site(l)?, l.clone()))).collect();
    let mut named = vec![];
    for (n, (site, l)) in all.iter().enumerate() {
        let twin = all.iter().filter(|(s, _)| s == site).count() > 1;
        named.push((if twin { format!("{site}, {}", all[..=n].iter().filter(|(s, _)| s == site).count()) } else { site.clone() }, l.clone()));
    }
    named
}

/// A choice on the page: icon, name and what it does.
fn choice(action: Action) -> (&'static str, &'static str) {
    match action {
        Action::Update => ("ua-download-symbolic", "Installs the version chosen above."),
        Action::Test => ("ua-progress-check-symbolic", "Runs the project's own checks on a separate copy."),
        Action::Backup => ("ua-camera-symbolic", "Saves a copy now, so there is something to go back to."),
        Action::Rollback => ("ua-history-symbolic", "Puts an older version back. You see which one first."),
        Action::Uninstall => ("ua-trash-symbolic", "Takes it off this computer. You see what goes first."),
        Action::Clean => ("ua-eraser-symbolic", "Clears this space. You see what goes first."),
    }
}

/// Icon on a tint, a strong line, and more below it.
fn verdict_card(icon: &str, tint: &str, title: &str) -> (gtk::Box, gtk::Box) {
    let c = gtk::Box::new(Horizontal, 13);
    c.add_css_class("panel");
    let tile = style::line_tile((icon, tint));
    tile.set_valign(gtk::Align::Start);
    c.append(&tile);
    let text = column(3);
    text.set_hexpand(true);
    text.set_valign(gtk::Align::Center);
    text.append(&label(title, "heading"));
    c.append(&text);
    (c, text)
}

/// Where it comes from, with its notes and everything known about it.
fn facts(item: &Item) -> gtk::Box {
    let facts = card();
    facts.append(&label("Where it comes from", "heading"));
    facts.append(&label(pages::origin(&item.source), ""));
    if let Some(path) = &item.path {
        let l = label(&path.to_string_lossy(), "muted");
        l.set_selectable(true);
        facts.append(&l);
    }
    if let Some(url) = item.notes_url.as_ref().filter(|u| u.starts_with("https://") || u.starts_with("http://")) {
        facts.append(&web_link("ua-news-symbolic", "Release notes", url));
    }
    // The system has its own groups for these.
    if !item.details.is_empty() && item.source != "system" {
        let more = gtk::Expander::new(Some("Details"));
        let content = label(&item.details.join("\n"), "muted-small");
        content.set_selectable(true);
        more.set_child(Some(&content));
        // What is new in a project stands there.
        more.set_expanded(item.source == "project");
        facts.append(&more);
    }
    facts
}

/// Opens in the browser.
fn web_link(icon: &str, text: &str, url: &str) -> gtk::Button {
    let b = icon_link(icon, text, &format!("{text}, opens in the browser"));
    b.set_halign(gtk::Align::Start);
    b.set_tooltip_text(Some(url));
    let url = url.to_owned();
    b.connect_clicked(move |b| {
        let window = b.root().and_downcast::<gtk::Window>();
        gtk::UriLauncher::new(&url).launch(window.as_ref(), adw::gio::Cancellable::NONE, |r| {
            if let Err(e) = r {
                eprintln!("The page could not be opened: {e}");
            }
        });
    });
    b
}

impl Ui {
    pub(super) fn details(self: &Rc<Self>, idx: usize) {
        self.detail.set(true);
        self.start_page(self.page.get().title(), true);
        self.about_item(idx);
        self.focus_content();
    }

    /// The page without its title, so that a page of the side bar can be it.
    pub(super) fn about_item(self: &Rc<Self>, idx: usize) {
        let scan = self.scan.borrow();
        let item = &scan.items[idx];
        self.body.append(&page_head(&style::big_tile(item), &item.name, &about(item)));
        let judged = adw::Bin::new();
        self.body.append(&judged);
        self.judged.replace(Some((idx, judged)));
        self.draw_judged();
        if !item.reasons.is_empty() || !item.in_use.is_empty() || item.status == Status::Available || item.waits_for_yes().is_some() {
            self.body.append(&self.rules_card(item));
        }
        if let Some(changes) = changes::fold(item) {
            let c = card();
            c.append(&changes);
            self.body.append(&c);
        }
        if item.source == "system" {
            self.system_parts(item);
        }
        let choice = self.versions(idx, item);
        if !item.undo.is_empty() {
            let c = card();
            c.append(&label("If something is wrong afterwards", "heading"));
            c.append(&label(&item.undo, ""));
            self.body.append(&c);
        }
        self.body.append(&facts(item));
        self.options(idx, item, &choice);
        self.main_action(idx, item, choice);
    }

    /// The assistant's words on the open page, also when they arrive while it is open.
    pub(super) fn draw_judged(self: &Rc<Self>) {
        let judged = self.judged.borrow();
        let Some((idx, place)) = &*judged else { return };
        let scan = self.scan.borrow();
        let Some(item) = scan.items.get(*idx).filter(|i| assistant::may_be_named(i)) else { return };
        let opinion = self.opinion(item);
        let reading = self.phase.get() == Phase::Reading && self.reader.borrow().as_ref().is_some_and(|r| r.asked.contains(&item.id));
        let (icon, tint, title) = match opinion.as_ref().map(|o| o.verdict) {
            Some(Verdict::Fine) => ("ua-thumb-up-symbolic", "ok", None),
            Some(Verdict::Wait) => ("ua-clock-symbolic", "warn", None),
            Some(Verdict::Stop) => ("ua-hand-stop-symbolic", "warn", None),
            None if reading => ("ua-sparkles-symbolic", "plain", Some(format!("{} has not read about it yet", self.who()))),
            None if item.status == Status::Available => ("ua-sparkles-symbolic", "plain", Some("The assistant has no opinion on this one".into())),
            None => ("ua-sparkles-symbolic", "plain", Some("There is nothing new to judge".into())),
        };
        let title = title.or(opinion.as_ref().map(verdict)).unwrap_or_default();
        let (all, text) = verdict_card(icon, tint, &title);
        let links = adw::WrapBox::builder().child_spacing(2).build();
        links.add_css_class("links");
        if let Some(o) = &opinion {
            text.append(&label(&o.reason, ""));
        }
        self.known(|all| worth_in_words(item, all)).iter().for_each(|line| text.append(&label(line, "")));
        if let Some(o) = &opinion {
            sites(&o.links).iter().for_each(|(site, url)| links.append(&web_link("ua-external-link-symbolic", site, url)));
        }
        let ask = icon_link("ua-messages-symbolic", "Ask", &format!("Ask the assistant about {}", item.name));
        let question = format!("Tell me more about {}.", item.name);
        self.click(&ask, move |ui| ui.ask_about(&question));
        links.append(&ask);
        text.append(&links);
        place.set_child(Some(&all));
    }

    /// What our own fixed rules say.
    fn rules_card(&self, item: &Item) -> gtk::Box {
        let (icon, tint) = match item.risk {
            Risk::Low => ("ua-shield-check-symbolic", "ok"),
            Risk::Careful => ("ua-alert-triangle-symbolic", "warn"),
            Risk::Danger => ("ua-alert-triangle-symbolic", "bad"),
        };
        // Whether it goes, waits or asks stands in the card above, because that depends on what it is worth. What goes by itself is nobody's call.
        let advice = if item.advice == Advice::Update || self.place(item) == Place::Ready { String::new() } else { format!(" {}.", item.advice.label()) };
        let (all, text) = verdict_card(icon, tint, &format!("{}.{advice}", item.risk.label()));
        if !item.in_use.is_empty() {
            text.append(&label(&format!("Close {} first.", item.name), "warn-text"));
        }
        // The card above has it too.
        let hole = item.target.as_ref().and_then(|t| policy::closes(item, &t.version)).filter(|_| assistant::may_be_named(item));
        item.reasons.iter().filter(|r| Some(*r) != hole.as_ref()).for_each(|r| text.append(&label(r, "")));
        if let Status::CannotCheck(why) = &item.status {
            text.append(&label(why, ""));
        }
        all
    }

    fn versions(self: &Rc<Self>, idx: usize, item: &Item) -> Rc<RefCell<Option<Candidate>>> {
        let choice = Rc::new(RefCell::new(item.target.clone()));
        // The system is always updated as a whole.
        if item.candidates.is_empty() || item.source == "system" {
            return choice;
        }
        let list = column(3);
        list.add_css_class("rows");
        list.append(&self.channels(idx, item));
        let versions: Vec<_> = item.candidates.iter().filter(|c| c.channel == item.channel).cloned().collect();
        if !versions.is_empty() {
            let pos = versions.iter().position(|c| Some(c) == item.target.as_ref()).unwrap_or(0);
            choice.replace(Some(versions[pos].clone()));
            let names: Vec<String> = versions.iter().map(|c| c.version.clone()).collect();
            let selected = choice.clone();
            let drop = pick(&names, Some(pos), move |n| drop(selected.replace(versions.get(n).cloned())));
            named(&drop, "Version");
            list.append(&setting("Version", "", &drop));
        }
        self.body.append(&list);
        choice
    }

    fn channels(self: &Rc<Self>, idx: usize, item: &Item) -> gtk::Box {
        let mut channels: Vec<_> = item.candidates.iter().map(|c| c.channel).collect();
        channels.sort();
        channels.dedup();
        let names: Vec<String> = channels.iter().map(|c| c.label().to_owned()).collect();
        let pos = channels.iter().position(|c| *c == item.channel);
        let weak = Rc::downgrade(self);
        let drop = pick(&names, pos, move |n| {
            if let (Some(ui), Some(&ch)) = (weak.upgrade(), channels.get(n))
                && ui.free()
            {
                ui.preference(idx, Preference::Channel(ch));
            }
        });
        named(&drop, "Release channel");
        setting("Release channel", "How finished a version has to be", &drop)
    }

    /// Updating or clearing stays at the bottom of the window.
    fn main_action(self: &Rc<Self>, idx: usize, item: &Item, choice: Rc<RefCell<Option<Candidate>>>) {
        let Some(action) = item.actions.iter().copied().find(|a| matches!(a, Action::Update | Action::Clean)) else { return };
        if action == Action::Update && (item.status == Status::Held || choice.borrow().is_none()) {
            return;
        }
        let b = button(action.label());
        b.add_css_class(if action == Action::Clean { "destructive-action" } else { "main" });
        b.set_sensitive(item.in_use.is_empty() && (action == Action::Clean || item.advice != Advice::FixFirst));
        self.act(&b, move |ui| {
            let target = choice.borrow().clone().filter(|_| action == Action::Update);
            ui.review_one(idx, action, target);
        });
        self.action(&b);
    }

    /// Everything else that can be done, removing it last.
    fn options(self: &Rc<Self>, idx: usize, item: &Item, choice: &Rc<RefCell<Option<Candidate>>>) {
        let (all, list) = group("What you can do", "", None);
        let add = |icon: &str, name: &str, line: &str, bad: bool| {
            let row = Row::new(&style::line_tile((icon, if bad { "bad" } else { "plain" })), name, "");
            row.lines(2);
            row.say("", line);
            row.mark("ua-chevron-right-symbolic", "plain", "");
            if bad {
                row.root.add_css_class("bad-row");
            }
            list.append(&row.root);
            row
        };
        let offer = |action: Action| {
            if item.actions.contains(&action) {
                let (icon, line) = self::choice(action);
                let row = add(icon, action.label(), line, action == Action::Uninstall);
                row.root.set_sensitive(item.in_use.is_empty());
                self.act(&row.open, move |ui| ui.review_one(idx, action, None));
            }
        };
        if let Some(server) = item.waits_for_yes().cloned() {
            let yes = add("ua-world-symbolic", "Ask this server from now on", &format!("{server} is asked at every check whether there is something new. No other server is meant by that."), false);
            self.act(&yes.open, move |ui| ui.preference(idx, Preference::Server(server.clone())));
        }
        [Action::Test, Action::Backup, Action::Rollback].into_iter().for_each(offer);
        if item.installed.is_some() && item.stage != Stage::Space && item.status != Status::NotManaged && item.id != crate::sources::projects::SEARCHED {
            let held = item.status == Status::Held;
            let hold = if held {
                add("ua-player-play-symbolic", "Allow updates again", "New versions are offered again.", false)
            } else {
                add("ua-player-pause-symbolic", "Keep this version", "Nothing newer is offered until you allow it again.", false)
            };
            self.act(&hold.open, move |ui| ui.preference(idx, Preference::Hold(!held)));
            if choice.borrow().is_some() && !held {
                let skip = add("ua-eye-off-symbolic", "Skip this one version", if item.source == "system" { "Hides these updates. The next ones are offered again." } else { "Hides the version chosen above. The next one is offered again." }, false);
                let choice = choice.clone();
                self.act(&skip.open, move |ui| {
                    if let Some(c) = &*choice.borrow() {
                        ui.preference(idx, Preference::Skip(c.version.clone()));
                    }
                });
            }
        }
        offer(Action::Uninstall);
        if list.first_child().is_some() {
            self.body.append(&all);
        }
    }

    fn preference(self: &Rc<Self>, idx: usize, change: Preference) {
        let mut item = self.scan.borrow().items[idx].clone();
        let demo = self.demo.is_some();
        self.worker(
            move || {
                if demo {
                    change.simulate(&mut item);
                    return Ok(Some(item));
                }
                match change {
                    Preference::Channel(c) => return engine::set_channel(&item, c).map(Some),
                    Preference::Hold(hold) => engine::set_hold(&item.id, hold)?,
                    Preference::Skip(v) => engine::skip_version(&item.id, &v)?,
                    Preference::Server(host) => engine::allow_server(&host)?,
                }
                Ok(None)
            },
            move |ui, result| {
                if let Some(item) = result {
                    ui.checked.borrow_mut().remove(&idx);
                    ui.scan.borrow_mut().items[idx] = item;
                    ui.draw_side();
                    ui.details(idx);
                } else {
                    ui.rescan();
                }
            },
        );
    }
}

enum Preference {
    Channel(Channel),
    Hold(bool),
    Skip(String),
    /// Yes to a server.
    Server(String),
}

impl Preference {
    fn simulate(self, item: &mut Item) {
        match self {
            Self::Channel(channel) => item.channel = channel,
            Self::Hold(hold) => {
                if hold {
                    item.status = Status::Held;
                    item.advice = Advice::Keep;
                    return;
                }
                item.status = Status::Current;
            }
            Self::Skip(v) => item.candidates.retain(|c| c.version != v),
            Self::Server(_) => drop(item.meta.remove(WAITS)),
        }
        item.target = item.candidates.iter().find(|c| c.channel == item.channel).cloned();
        if item.target.is_some() {
            item.status = Status::Available;
            item.advice = Advice::YourCall;
        } else {
            item.status = Status::Current;
            item.advice = Advice::Nothing;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_named_after_their_site() {
        let links = ["https://www.archlinux.org/news/x/", "https://github.com/a/b/issues/1", "https://github.com/a/b/issues/2", "http://no.example/", "https://"].map(str::to_owned);
        assert_eq!(sites(&links).iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>(), ["archlinux.org", "github.com, 1", "github.com, 2"]);
    }

    #[test]
    fn the_line_below_the_name_is_true() {
        let mut i = crate::policy::tests::update("tool", "hermes");
        assert_eq!(about(&i), "1.0.0 → 1.0.1, installed by hand");
        i.status = Status::Held;
        assert_eq!(about(&i), "1.0.0, kept at this version, installed by hand");
        let mut s = crate::policy::tests::update("system", "pacman");
        (s.installed, s.target.as_mut().unwrap().version) = (Some("1352 packages".into()), "116 updates".into());
        assert_eq!(about(&s), "116 of 1352 packages have something new");
    }
}
