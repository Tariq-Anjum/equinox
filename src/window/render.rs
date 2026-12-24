//! Every state of the window on a hidden display, see scripts/shots.sh. With UPDATE_ALL_SHOTS set to a folder each one is saved as a picture.
use super::*;
use std::time::Instant;

const STORY: &str = "tests/fixtures/demo.json";

fn pump(ms: u64) {
    let ctx = glib::MainContext::default();
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        ctx.iteration(false);
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn until(what: &str, f: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(40);
    while !f() {
        assert!(Instant::now() < end, "never happened: {what}");
        pump(5);
    }
}

fn find<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>, class: &str) -> Option<T> {
    let mut child = root.first_child();
    while let Some(w) = child {
        if w.is_visible()
            && (class.is_empty() || w.has_css_class(class))
            && let Ok(found) = w.clone().downcast::<T>()
        {
            return Some(found);
        }
        if let Some(found) = find(&w, class) {
            return Some(found);
        }
        child = w.next_sibling();
    }
    None
}

/// The demo with some of its parts changed.
fn story(change: impl Fn(&mut serde_json::Value)) -> (tempfile::TempDir, PathBuf) {
    let mut v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(STORY).unwrap()).unwrap();
    change(&mut v);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("demo.json");
    std::fs::write(&file, v.to_string()).unwrap();
    (dir, file)
}

fn keep(v: &mut serde_json::Value, want: impl Fn(&serde_json::Value) -> bool) {
    v["items"].as_array_mut().unwrap().retain(|i| i["status"] != "Available" || want(i));
}

struct Shot {
    ui: Rc<Ui>,
    win: adw::ApplicationWindow,
    size: (i32, i32),
}

impl Shot {
    fn open(file: impl Into<PathBuf>, speed: f64) -> Self {
        let ui = Ui::open(&Self::app(), Some(Demo::new(file, speed)));
        Self::wait_for(ui)
    }

    /// One for all windows of a test, for good.
    fn app() -> adw::Application {
        adw::gio::Application::default().and_downcast::<adw::Application>().unwrap_or_else(|| {
            let app = adw::Application::builder().flags(adw::gio::ApplicationFlags::NON_UNIQUE).build();
            app.register(None::<&adw::gio::Cancellable>).unwrap();
            std::mem::forget(app.clone());
            app
        })
    }

    fn wait_for(ui: Rc<Ui>) -> Self {
        let win = ui.window.upgrade().unwrap();
        let size = std::env::var("UPDATE_ALL_SIZE").unwrap_or("945x1130".into());
        let (w, h) = size.split_once('x').unwrap();
        let size = (w.parse().unwrap(), h.parse().unwrap());
        until("the window", || (win.width(), win.height()) == size);
        pump(100);
        Shot { ui, win, size }
    }

    fn at(self, phase: Phase) -> Self {
        until("the state", || self.ui.phase.get() == phase);
        self
    }

    fn save(&self, name: &str) {
        pump(1300);
        self.save_now(name);
    }

    fn save_now(&self, name: &str) {
        assert_eq!((self.win.width(), self.win.height()), self.size, "{name}");
        if let Some(dir) = std::env::var_os("UPDATE_ALL_SHOTS") {
            let look = if adw::StyleManager::default().is_dark() { "" } else { "-light" };
            let file = PathBuf::from(dir).join(format!("{name}-{}{look}.png", self.size.0));
            assert!(std::process::Command::new("grim").arg(file).status().unwrap().success());
        }
    }

    fn close(self) {
        self.ui.stop_reading();
        self.ui.phase.set(Phase::Rest);
        self.win.destroy();
        pump(100);
    }

    /// With a word that says so.
    fn has_the_most_important_first(&self) {
        let ready = self.ui.sorted(&self.ui.at_place(state::Place::Ready));
        assert_eq!(self.ui.scan.borrow().items[ready[0]].id, "npm:@openai/codex");
        assert!(find_label(&self.ui.home.lists, "Critical.") && find_label(&self.ui.home.lists, "Important."));
        // Nothing in it for the owner.
        assert!(self.ui.at_place(state::Place::CanWait).contains(&self.ui.index("flatpak:user/org.signal.Signal//stable").unwrap()));
    }

    /// What the icon in the bar reads now.
    fn for_the_bar(&self) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(bar::file()).unwrap()).unwrap()
    }

    /// After Equinox has updated itself. "Restart now" is not pressed: it would start the installed one.
    fn offers_a_restart(self) {
        self.ui.offer_restart();
        until("the offer", || self.win.visible_dialog().is_some());
        self.save("restart");
        self.press("Later");
        until("no offer", || self.win.visible_dialog().is_none());
        self.close();
    }

    fn press_main(&self) {
        find::<gtk::Button>(&self.ui.home.scroll, "hero-button").unwrap().emit_clicked();
    }

    fn password(&self, word: &str) {
        until("the question", || self.win.visible_dialog().is_some());
        pump(400);
        let entry = find::<gtk::PasswordEntry>(&self.win.visible_dialog().unwrap(), "").unwrap();
        assert!(entry.text().is_empty() && entry.is_sensitive());
        let go = find::<gtk::Button>(&self.win.visible_dialog().unwrap(), "main").unwrap();
        // More than one line, or too long, cannot be a password.
        for (text, fits) in [("a\nb", false), ("", false), (word, true), ("a".repeat(501).as_str(), false), (word, true)] {
            entry.set_text(text);
            assert_eq!(!go.has_css_class("off"), fits, "{} characters", text.len());
            if !fits {
                go.emit_clicked();
                assert!(entry.is_sensitive(), "sent {} characters", text.len());
            }
        }
        go.emit_clicked();
        pump(100);
    }
}

#[test]
#[ignore = "requires a hidden display"]
fn before_the_run() {
    adw::init().unwrap();
    let s = Shot::open(STORY, 1.);
    until("half the check", || s.ui.checks.borrow().iter().filter(|(_, r)| r.is_some()).count() == 5);
    s.save_now("checking");
    let s = s.at(Phase::Reading);
    until("half the reading", || s.ui.opinions.borrow().len() == 7);
    s.save_now("reading");
    s.waits_and_takes_it_back();
    let s = s.at(Phase::Rest);
    s.save("home");
    // Eleven run by themselves, one of them a community package, one only because another one needs it, plus the system, because the history has one.
    assert_eq!(s.ui.selected(None).len(), 12);
    s.has_the_most_important_first();
    s.fits("home");
    s.close();

    let open = |change: &dyn Fn(&mut serde_json::Value), name: &str| {
        let (_dir, file) = story(change);
        let s = Shot::open(file, 60.).at(Phase::Rest);
        s.save(name);
        s.close();
    };
    the_first_use();
    let unknown = |i: &serde_json::Value| i["status"].is_object();
    open(
        &|v| {
            keep(v, |_| false);
            v["items"].as_array_mut().unwrap().retain(|i| !unknown(i));
        },
        "nothing",
    );
    open(
        &|v| {
            v["items"] = serde_json::json!([]);
            v["problems"] = serde_json::json!([["System", "No connection to the internet."], ["npm tools", "No connection to the internet."]]);
        },
        "offline",
    );
    open(&|v| keep(v, |i| i["stage"] == "Decide"), "decide");
    open(&|v| v["opinions"] = serde_json::json!({}), "no-assistant");
    open(
        &|v| {
            keep(v, |i| i["source"] != "system");
            v["items"].as_array_mut().unwrap().retain(|i| i["source"] != "system");
            v["problems"] = serde_json::json!([["System", "The system update list could not be downloaded."]]);
        },
        "unchecked",
    );
}

/// Asked once, before anything is read. Without an answer it comes again, after one it does not.
fn the_first_use() {
    let (_dir, file) = story(|v| v["settings"] = serde_json::json!({}));
    let s = Shot::open(file, 60.);
    let asks = || s.win.visible_dialog().is_some();
    let again = || {
        until("a finished check", || s.ui.phase.get() == Phase::Rest);
        s.ui.rescan();
        until("the next one", || s.ui.phase.get() == Phase::Rest);
        pump(300);
    };
    until("the question", asks);
    s.save("first-use");
    s.fits("the first question");
    assert!(s.ui.reader.borrow().is_none() && s.ui.opinions.borrow().is_empty());
    s.win.visible_dialog().unwrap().close();
    until("no question", || !asks());
    assert_eq!(s.ui.settings.borrow().allowed, None);
    again();
    assert!(asks());
    s.press("No, I choose myself");
    until("no question", || !asks());
    s.save("first-use-no");
    again();
    assert!(!asks() && s.ui.opinions.borrow().is_empty() && s.ui.selected(None).is_empty());
    // A question typed before any answer is kept and sent after the yes.
    s.ui.settings.borrow_mut().allowed = None;
    s.ui.show(Page::Assistant);
    pump(300);
    s.press("Anything risky today?");
    until("the question", asks);
    assert_eq!(s.ui.talk_state(), ("Anything risky today?".into(), 0, false));
    pump(400);
    s.press("Yes, it may");
    until("an answer", || s.ui.talk_state() == (String::new(), 2, false));
    again();
    assert!(!asks() && !s.ui.opinions.borrow().is_empty());
    s.offers_a_restart();
}

#[test]
#[ignore = "requires a hidden display"]
fn the_run() {
    adw::init().unwrap();
    let s = Shot::open(STORY, 30.).at(Phase::Rest);
    s.close();
    let (_dir, file) = story(|v| {
        v["run"] = serde_json::json!({});
        v["changes"] = serde_json::json!({});
    });
    let s = Shot::open(file, 3.).at(Phase::Rest);
    let told = s.for_the_bar();
    assert_eq!((told["ready"].as_u64(), told["waiting"].as_u64(), told["running"].is_null()), (Some(12), Some(5), true), "{told}");
    s.press_main();
    until("the question", || s.win.visible_dialog().is_some());
    s.save("password");
    s.password("wrong");
    until("the second question", || s.ui.round.asking.borrow().is_some() && find::<gtk::Label>(&s.win.visible_dialog().unwrap(), "wrong").is_some());
    s.save("password-wrong");
    s.password("right");
    until("the thanks", || s.ui.round.asking.borrow().is_none());
    pump(250);
    s.save_now("password-right");
    // The system comes first.
    pump(2300);
    s.save_now("run");
    let place = s.ui.home.scroll.vadjustment();
    place.set_value(place.upper());
    pump(200);
    s.save_now("run-below");
    find::<gtk::Expander>(&s.ui.home.scroll, "raw").unwrap().set_expanded(true);
    pump(400);
    place.set_value(place.upper());
    pump(100);
    let part = || s.ui.run.borrow().as_ref().map_or(0, |r| r.results.borrow().len());
    assert_eq!((s.ui.phase.get(), part()), (Phase::Running, 0));
    s.save_now("run-output");
    find::<gtk::Expander>(&s.ui.home.scroll, "raw").unwrap().set_expanded(false);
    place.set_value(0.);
    until("the fifth", || part() == 4);
    until("the same in the bar", || s.for_the_bar()["running"]["done"] == 4);
    s.save_now("run-middle");
    let s = s.at(Phase::Done);
    place.set_value(0.);
    s.save("done");
    let after = s.for_the_bar();
    assert!(after["running"].is_null() && after["ready"] == 0 && after["checked"] == told["checked"], "{after}");
    s.close();

    one_is_put_back();
}

fn one_is_put_back() {
    let s = Shot::open(STORY, 30.).at(Phase::Rest);
    s.press_main();
    s.password("right");
    let s = s.at(Phase::Done);
    s.save("done-one-back");
    s.shows_each_program_once();
    assert!(s.ui.round.crew.borrow().is_none());
    s.close();
}

/// The round that goes on by itself: a press while it reads, one password, a list that changes, and a warning at the end.
#[test]
#[ignore = "requires a hidden display"]
fn a_round_by_itself() {
    adw::init().unwrap();
    let s = Shot::open(STORY, 3.).at(Phase::Reading);
    // Ticked by hand before anything is known about it; later the assistant speaks against it.
    let codex = s.ui.index("npm:@openai/codex").unwrap();
    s.ui.set_ticked(codex, true);
    s.press_main();
    s.password("right");
    until("the thanks", || s.ui.round.asking.borrow().is_none());
    until("the second look", || s.win.visible_dialog().is_none() && s.ui.phase.get() == Phase::Running && find_label(&s.ui.home.scroll, "One more look."));
    pump(500);
    s.save_now("second-look");
    let s = s.at(Phase::Done);
    assert!(s.ui.round.asking.borrow().is_none(), "asked twice");
    s.save("done-after-second-look");
    s.close();

    let (_dir, file) = story(|v| {
        v["opinions"]["npm:@openai/codex"] = serde_json::json!(["wait", "normal", [], "Two people write that it forgets its sign-in."]);
        v["stuck"] = true.into();
        v["changes"] = serde_json::json!({});
    });
    let s = Shot::open(file, 8.).at(Phase::Reading);
    let codex = s.ui.index("npm:@openai/codex").unwrap();
    s.ui.set_ticked(codex, true);
    s.press_main();
    s.password("right");
    let s = s.at(Phase::Done);
    // Not in the run, because nobody had seen that opinion, and still ticked.
    let run = s.ui.run.borrow().clone().unwrap();
    assert!(run.results.borrow().iter().all(|t| t.plan.item != "npm:@openai/codex") && s.ui.checked.borrow().contains(&codex));
    assert!(find_label(&s.ui.home.scroll, "Please note"));
    s.save("done-warning");
    let place = s.ui.home.scroll.vadjustment();
    place.set_value(place.upper());
    s.save("done-left-out");
    s.close();

    // The assistant is against everything: nothing runs, and the worker ends.
    let (_dir, file) = story(|v| v["opinions"].as_object_mut().unwrap().values_mut().for_each(|o| *o = serde_json::json!(["wait", "normal", [], "A repair comes this week."])));
    let s = Shot::open(file, 20.).at(Phase::Reading);
    s.press_main();
    s.password("right");
    let s = s.at(Phase::Rest);
    assert!(s.ui.run.borrow().is_none() && s.ui.round.crew.borrow().is_none() && !s.ui.waits());
    s.save("nothing-left");
    s.close();
}

impl Shot {
    /// The list changed once in this round.
    fn shows_each_program_once(&self) {
        let s = self;
        let run = s.ui.run.borrow().clone().unwrap();
        assert_eq!(run.results.borrow().iter().filter(|t| t.plan.item == "system:pacman").map(|t| t.outcome.clone()).collect::<Vec<_>>(), [Outcome::Done]);
        let past = s.ui.past.borrow().clone();
        let shown = |id: &str| past.iter().enumerate().filter(|(n, t)| t.plan.item == id && t.id.starts_with("demo-") && state::is_last_word(&past, *n)).count();
        assert_eq!((past.iter().filter(|t| t.plan.item == "npm:npm" && t.id.starts_with("demo-")).count(), shown("npm:npm"), shown("system:pacman")), (2, 1, 1));
    }

    fn waits_and_takes_it_back(&self) {
        let s = self;
        s.press_main();
        s.password("right");
        until("the thanks", || s.ui.round.asking.borrow().is_none());
        // The thanks stay for a moment.
        pump(1100);
        assert!(s.ui.phase.get() == Phase::Reading && s.ui.waits() && !s.ui.free());
        s.save_now("waiting");
        s.press_main();
        assert!(!s.ui.waits() && s.ui.round.crew.borrow().is_none() && s.ui.run.borrow().is_none());
    }
}

/// A press starts what it says and what the owner has seen, however long the assistant still reads.
#[test]
#[ignore = "requires a hidden display"]
fn a_press_means_what_it_says() {
    adw::init().unwrap();
    only_those_on_the_page();
    not_what_could_not_be_shown(&["aur:wps-office"]);
    not_what_could_not_be_shown(&["aur:wps-office", "npm:freehand-ai"]);
    nothing_behind_a_system_nobody_could_check();
}

impl Shot {
    /// Ids of what ran, and of what was left out with the reason.
    fn ran_and_left(&self) -> (Vec<String>, Vec<(String, String)>) {
        let run = self.ui.run.borrow().clone().unwrap();
        let ran = run.results.borrow().iter().map(|t| t.plan.item.clone()).collect();
        (ran, run.left_out.iter().map(|m| (m.id.clone(), m.why.clone())).collect())
    }
}

fn only_those_on_the_page() {
    let s = Shot::open(STORY, 3.).at(Phase::Reading);
    s.ui.show(Page::Stage(Stage::Everyday));
    let ticked = || {
        let here = s.ui.here.borrow();
        let (rows, b) = here.as_ref().unwrap();
        (s.ui.selected(Some(&rows.iter().map(|(n, _)| *n).collect::<Vec<_>>())), b.clone())
    };
    until("two ticks", || ticked().0.len() >= 2);
    let (chosen, b) = ticked();
    // The page was opened before there was any tick.
    assert_eq!(b.label().unwrap(), format!("Update these {}", chosen.len()));
    let mut chosen: Vec<String> = chosen.iter().map(|n| s.ui.scan.borrow().items[*n].id.clone()).collect();
    b.emit_clicked();
    pump(200);
    if s.win.visible_dialog().is_some() {
        s.password("right");
    }
    // One of them turns out not to be fine.
    let bad = chosen.remove(0);
    s.ui.opinions.borrow_mut().get_mut(&bad).unwrap().verdict = Verdict::Wait;
    s.ui.tick_again();
    assert!(s.ui.phase.get() == Phase::Reading && s.ui.waits());
    let s = s.at(Phase::Done);
    let (mut ran, left) = s.ran_and_left();
    ran.sort();
    chosen.sort();
    assert_eq!((ran, left), (chosen, vec![(bad, "The assistant says to wait.".to_owned())]));
    // More was approved meanwhile. It is still ticked, for the next press.
    assert!(!s.ui.selected(None).is_empty());
    s.close();
}

/// All are ticked by hand against the rules; the plan of the first one cannot be made for the review.
fn not_what_could_not_be_shown(ids: &[&str]) {
    let (_dir, file) = story(|v| {
        v["unplanned"] = serde_json::json!([ids[0]]);
        ids.iter().for_each(|id| v["opinions"][*id] = serde_json::json!(["fine", "normal", [], "Small repairs."]));
    });
    let s = Shot::open(file, 3.).at(Phase::Reading);
    ids.iter().for_each(|id| s.ui.set_ticked(s.ui.index(id).unwrap(), true));
    s.press_main();
    if ids.len() > 1 {
        until("the review", || s.win.visible_dialog().is_some_and(|d| find_label(&d, "Left out for now")));
        find::<gtk::Button>(&s.win.visible_dialog().unwrap(), "main").unwrap().emit_clicked();
        until("the yes", || s.ui.waits());
    }
    until("the question", || s.ui.round.asking.borrow().is_some());
    s.password("right");
    let s = s.at(Phase::Done);
    let (ran, left) = s.ran_and_left();
    assert!(left.contains(&(ids[0].to_owned(), "The download did not finish.".to_owned())), "{left:?}");
    assert!(ids.iter().map(|id| ran.iter().any(|r| r == id)).eq(ids.iter().enumerate().map(|(n, _)| n > 0)), "{ran:?}");
    s.close();
}

fn nothing_behind_a_system_nobody_could_check() {
    let (_dir, file) = story(|v| v["silent"] = serde_json::json!(["system:pacman"]));
    let s = Shot::open(file, 10.).at(Phase::Rest);
    s.press_main();
    s.password("right");
    let s = s.at(Phase::Done);
    let run = s.ui.run.borrow().clone().unwrap();
    let of = |id: &str| run.results.borrow().iter().find(|t| t.plan.item == id).unwrap().outcome.clone();
    let alone = Outcome::Skipped(state::UNCHECKED.into());
    assert_eq!((of("system:pacman"), of("aur:lazydocker-bin"), of("npm:npm")), (alone.clone(), alone, Outcome::Done));
    assert!(find_label(&s.ui.home.scroll, state::UNCHECKED));
    s.save("done-system-unchecked");
    let place = s.ui.home.scroll.vadjustment();
    place.set_value(place.upper());
    s.save("done-system-unchecked-left");
    s.close();
}

/// Only one check at a time, no run under it, and the history as it is after the check.
#[test]
#[ignore = "requires a hidden display"]
fn a_check_is_alone() {
    adw::init().unwrap();
    let (_dir, file) = story(|v| v["history"][0]["outcome"] = "Running".into());
    let s = Shot::open(file, 2.);
    let done = || s.ui.checks.borrow().iter().filter(|(_, r)| r.is_some()).count();
    until("a check underway", || done() >= 3);
    assert!(s.ui.phase.get() == Phase::Checking);
    s.ui.refresh.emit_clicked();
    assert!(done() >= 3, "started again");
    s.ui.show(Page::History);
    assert!(find_label(&s.ui.body, "Still looking. This page fills when the check is done."));
    let s = s.at(Phase::Rest);
    let past = s.ui.past.borrow().clone();
    assert!(!past.is_empty() && past.iter().all(|t| t.outcome != Outcome::Running));
    let repaired = format!("{}. The result is unknown. Check before trying again.", past[0].plan.action.label());
    assert!(find_label(&s.ui.body, &repaired));
    // The next check, and an update out of the old list meanwhile.
    s.ui.refresh.emit_clicked();
    assert!(s.ui.phase.get() == Phase::Checking);
    s.ui.details(s.ui.index("npm:@openai/codex").unwrap());
    // The bar with the button slides in.
    pump(300);
    s.press("Update");
    pump(100);
    assert!(s.ui.phase.get() == Phase::Checking && s.ui.run.borrow().is_none());
    s.at(Phase::Rest).close();
}

/// After every way to open a page the keyboard is on that page.
#[test]
#[ignore = "requires a hidden display"]
fn the_keyboard_follows() {
    adw::init().unwrap();
    let s = Shot::open(STORY, 60.).at(Phase::Rest);
    let on = |what: &str, inside: &gtk::Widget| {
        pump(60);
        let f = s.ui.focused();
        assert!(f.as_ref().is_some_and(|f| f.is_ancestor(inside)), "{what}: {f:?}");
    };
    for (page, b, _) in &s.ui.side.places {
        b.grab_focus();
        b.emit_clicked();
        let place = if *page == Page::Home { s.ui.home.lists.upcast_ref::<gtk::Widget>() } else { s.ui.view.upcast_ref() };
        on(page.title(), place);
    }
    s.ui.show(Page::Home);
    s.ui.shortcut(gdk::Key::comma, gdk::ModifierType::CONTROL_MASK);
    on("Ctrl+comma", &settings::by_name(s.ui.body.upcast_ref(), "choice-tool-0").unwrap());
    // From a row to its page and back.
    s.ui.show(Page::Stage(Stage::Decide));
    let open = s.ui.focused().and_downcast::<gtk::Button>().unwrap();
    open.emit_clicked();
    on("details", s.ui.body.upcast_ref());
    s.ui.shortcut(gdk::Key::Escape, gdk::ModifierType::empty());
    on("back", s.ui.body.upcast_ref());
    s.ui.show(Page::History);
    let with_steps = s.ui.past.borrow().iter().position(|t| !t.plan.steps.is_empty()).unwrap();
    s.ui.entry(with_steps);
    on("an entry", s.ui.body.upcast_ref());
    // This one has only text: nothing has the keyboard, least of all the search field.
    s.ui.entry(0);
    pump(60);
    assert!(s.ui.focused().is_none());
    // New rows under the keyboard do not send it to the search field.
    s.ui.show(Page::Stage(Stage::Everyday));
    s.ui.redraw();
    on("drawn again", s.ui.body.upcast_ref());
    // But whoever is typing there stays.
    s.ui.shortcut(gdk::Key::f, gdk::ModifierType::CONTROL_MASK);
    s.ui.side.search.set_text("npm");
    pump(400);
    assert!(s.ui.page.get() == Page::All && s.ui.typing());
    s.ui.side.search.emit_activate();
    on("Enter in the search", s.ui.body.upcast_ref());
    s.close();
}

fn by_text(root: &impl IsA<gtk::Widget>, text: &str) -> Option<gtk::Button> {
    let mut child = root.first_child();
    while let Some(w) = child {
        if let Some(b) = w.downcast_ref::<gtk::Button>()
            && b.is_mapped()
            && (b.label().is_some_and(|l| l == text) || find_label(b, text))
        {
            return Some(b.clone());
        }
        if let Some(found) = by_text(&w, text) {
            return Some(found);
        }
        child = w.next_sibling();
    }
    None
}

fn build_files(root: &impl IsA<gtk::Widget>) -> Option<gtk::Expander> {
    let mut child = root.first_child();
    while let Some(w) = child {
        let this = w.clone().downcast::<gtk::Expander>().ok().filter(|e| e.label().is_some_and(|l| l == "What changed in its build files"));
        if let Some(found) = this.or_else(|| build_files(&w)) {
            return Some(found);
        }
        child = w.next_sibling();
    }
    None
}

fn find_label(root: &impl IsA<gtk::Widget>, text: &str) -> bool {
    let mut child = root.first_child();
    while let Some(w) = child {
        if w.downcast_ref::<gtk::Label>().is_some_and(|l| l.text() == text) || find_label(&w, text) {
            return true;
        }
        child = w.next_sibling();
    }
    false
}

impl Shot {
    fn press(&self, text: &str) {
        by_text(&self.win, text).unwrap_or_else(|| panic!("no button {text}")).emit_clicked();
    }

    fn bottom(&self) {
        let place = self.ui.scroll.vadjustment();
        place.set_value(place.upper());
    }

    /// A page may not be wider than the window: nothing would show what is cut off.
    fn fits(&self, name: &str) {
        let (least, ..) = self.win.measure(gtk::Orientation::Horizontal, -1);
        assert!(least <= self.size.0, "{name} needs {least}");
    }
}

#[test]
#[ignore = "requires a hidden display"]
fn other_pages() {
    adw::init().unwrap();
    let s = Shot::open(STORY, 60.).at(Phase::Rest);
    pump(300);
    let home = s.ui.home.scroll.vadjustment();
    home.set_value(home.upper());
    s.save("home-below");
    s.ui.details(s.ui.index("project:mindbook").unwrap());
    s.save("page-details-project");
    s.fits("details of a project");
    s.ui.details(s.ui.index("project:verre").unwrap());
    s.save("page-details-yes");
    s.fits("details of a server that waits for a yes");
    for (page, name) in [
        (Page::Stage(Stage::Everyday), "apps"),
        (Page::Stage(Stage::Decide), "decision"),
        (Page::Stage(Stage::Projects), "projects"),
        (Page::Stage(Stage::Space), "space"),
        (Page::All, "all"),
        (Page::History, "history"),
        (Page::Stage(Stage::System), "system"),
    ] {
        s.ui.show(page);
        s.save(&format!("page-{name}"));
        s.fits(name);
    }
    s.system_below();
    s.searching();
    s.dialogs();
    s.ui.show(Page::Home);
    if s.ui.split.is_collapsed() {
        s.ui.split.set_show_sidebar(true);
        s.save("side");
    }
    s.close();
}

impl Shot {
    fn system_below(&self) {
        let s = self;
        let place = s.ui.scroll.vadjustment();
        place.set_value(place.upper() / 3.);
        s.save("page-system-parts");
        s.press("Show");
        pump(300);
        place.set_value(place.value() + 600.);
        s.save("page-system-open");
        s.bottom();
        s.save("page-system-below");
    }

    fn searching(&self) {
        let s = self;
        s.ui.show(Page::All);
        s.ui.side.search.set_text("agent-b");
        pump(400);
        s.press("agent-browser");
        s.save("page-all-two");
        s.win.visible_dialog().unwrap().force_close();
        s.ui.side.search.set_text("photoshop");
        s.save("page-all-nothing");
        s.press("Clear the search");
        pump(400);
        assert!(s.ui.side.search.text().is_empty());
        // Whoever leaves the search has finished with it.
        s.ui.side.search.set_text("agent-b");
        pump(400);
        s.ui.go_back();
        assert!(s.ui.side.search.text().is_empty() && s.ui.page.get() == Page::Home);
    }

    /// One entry of the history, the review and the keys.
    fn dialogs(&self) {
        let s = self;
        let old = s.ui.past.borrow().iter().position(|t| t.backup.is_some()).unwrap();
        s.ui.show(Page::History);
        s.ui.entry(old);
        find::<gtk::Expander>(&s.ui.body, "").unwrap().set_expanded(true);
        s.save("page-history-entry");
        s.ui.show(Page::Stage(Stage::Decide));
        let hermes = s.ui.index("tool:hermes").unwrap();
        s.ui.set_ticked(hermes, true);
        s.ui.start(None);
        until("the review", || s.win.visible_dialog().is_some());
        s.save("review");
        s.win.visible_dialog().unwrap().force_close();
        s.ui.show_keys();
        s.save("keys");
        s.win.visible_dialog().unwrap().force_close();
    }
}

#[test]
#[ignore = "requires a hidden display"]
fn details_talk_and_settings() {
    adw::init().unwrap();
    let s = Shot::open(STORY, 60.).at(Phase::Rest);
    s.ui.show(Page::Stage(Stage::Decide));
    s.ui.details(s.ui.index("tool:hermes").unwrap());
    s.save("page-details");
    s.fits("details");
    s.bottom();
    s.save("page-details-below");
    s.changed_build_files();
    s.ui.show(Page::Assistant);
    s.save("page-assistant");
    s.fits("assistant");
    s.close();

    // Slow enough to see it answer.
    let s = Shot::open(STORY, 4.).at(Phase::Rest);
    s.talk();
    s.choices();
    s.close();

    let (_dir, file) = story(|v| v["no_icon"] = "It needs Noctalia 5.8 or newer. Here is 5.7.2.".into());
    let s = Shot::open(file, 60.).at(Phase::Rest);
    s.ui.show(Page::Settings);
    until("the reason", || find_label(&s.ui.body, "It needs Noctalia 5.8 or newer. Here is 5.7.2."));
    assert!(!s.icon().is_sensitive() && !s.icon().is_active());
    s.bottom();
    s.save("page-settings-no-icon");
    s.close();
}

impl Shot {
    /// On the page of a community package, and before the yes to one that was ticked by hand.
    fn changed_build_files(&self) {
        let s = self;
        for (id, name) in [("npm:@openai/codex", "page-critical"), ("npm:npm", "page-needed"), ("flatpak:user/org.signal.Signal//stable", "page-can-wait"), ("uv:docling-mcp", "page-unread"), ("npm:hermes-web", "page-needs")] {
            s.ui.show(Page::Home);
            s.ui.details(s.ui.index(id).unwrap());
            s.save(name);
            s.fits(name);
        }
        for (id, name) in [("aur:lazydocker-bin", "page-changes-routine"), ("aur:wps-office", "page-changes")] {
            s.ui.details(s.ui.index(id).unwrap());
            build_files(&s.ui.body).unwrap().set_expanded(true);
            s.save(name);
            s.fits(name);
            // Only what waits for the owner is their call.
            assert_eq!(find_label(&s.ui.body, "Be careful. Your call."), id == "aur:wps-office");
        }
        let wps = s.ui.index("aur:wps-office").unwrap();
        s.ui.set_ticked(wps, true);
        s.ui.start(None);
        until("the review", || s.win.visible_dialog().is_some());
        let dialog = s.win.visible_dialog().unwrap();
        let changes = build_files(&dialog).unwrap();
        changes.set_expanded(true);
        changes.grab_focus();
        s.save("review-changes");
        dialog.force_close();
        s.ui.set_ticked(wps, false);
    }

    fn talk(&self) {
        let s = self;
        s.ui.show(Page::Stage(Stage::Decide));
        s.ui.details(s.ui.index("tool:hermes").unwrap());
        s.press("Ask");
        assert_eq!(s.ui.talk_state(), ("Tell me more about Hermes.".into(), 0, false));
        pump(300);
        s.press("Why should Hermes wait?");
        pump(300);
        assert_eq!(s.ui.talk_state().1, 1);
        s.save_now("page-assistant-answering");
        let answered = |n| until("an answer", || matches!(s.ui.talk_state(), (_, said, false) if said == n));
        answered(2);
        s.save("page-assistant-answer");
        for n in [4, 6] {
            s.ui.ask_about("Anything risky today?");
            find::<gtk::Button>(&s.ui.footer, "send").unwrap().emit_clicked();
            answered(n);
        }
        s.save("page-assistant-error");
        s.press("Try again");
        pump(100);
        // The same question again, not a second one.
        assert_eq!((s.ui.talk_state().1, s.ui.talk_state().2), (5, true));
        find::<gtk::Button>(&s.ui.footer, "send").unwrap().emit_clicked();
        assert_eq!((s.ui.talk_state().1, s.ui.talk_state().2), (6, false));
    }

    fn choices(&self) {
        let s = self;
        s.ui.show(Page::Settings);
        s.save("page-settings");
        s.fits("settings");
        s.press("Try it");
        until("it works", || find_label(&s.ui.body, "Works. It answered in 3 seconds."));
        s.press("Try it");
        until("it fails", || find_label(&s.ui.body, "Codex could not answer: you are not signed in there."));
        s.save("page-settings-tried");
        s.the_icon();
        // More levels than have room beside each other in a narrow window.
        s.ui.choose(1, Some(Choice { tool: "codex".into(), model: "gpt-6.2-sol".into(), effort: "ultra".into() }));
        s.save("page-settings-levels");
        s.fits("settings with seven levels");
        s.ui.choose(1, Some(Choice { tool: "claude".into(), model: "opus-3".into(), effort: "low".into() }));
        s.ui.choose(0, Some(Choice { tool: "pi".into(), model: "openrouter/maker/kimi-k3".into(), effort: "high".into() }));
        s.save("page-settings-gone");
        s.fits("settings with long names");
        named_drop(s, "choice-model-0").activate();
        s.save("page-settings-models");
    }
}

impl Shot {
    fn icon(&self) -> gtk::Switch {
        settings::by_name(self.ui.body.upcast_ref(), "icon-in-bar").and_downcast().unwrap()
    }

    fn the_icon(&self) {
        let s = self;
        let icon = s.icon();
        assert!(icon.is_sensitive() && !icon.is_active());
        icon.set_active(true);
        assert!(!icon.is_sensitive());
        until("the answer", || find_label(&s.ui.body, "Demo: the icon would be in your bar now."));
        assert!(icon.is_sensitive() && icon.is_active());
        s.bottom();
        s.save("page-settings-icon");
        s.fits("settings with an answer");
    }
}

fn named_drop(s: &Shot, name: &str) -> gtk::DropDown {
    settings::by_name(s.ui.body.upcast_ref(), name).and_downcast().unwrap()
}

/// The real assistant: two tiny questions. No check runs, so nothing else is asked or looked up.
#[test]
#[ignore = "requires a hidden display and asks the real assistant twice"]
fn the_real_assistant() {
    assert!(std::env::var_os("UPDATE_ALL_STATE").is_some());
    adw::init().unwrap();
    let (ui, window) = Ui::build(&Shot::app(), None);
    window.present();
    let s = Shot::wait_for(ui);
    s.ui.phase.set(Phase::Rest);
    s.ui.settings.borrow_mut().allowed = Some(true);
    s.ui.save_settings();
    s.ui.refresh_lists();
    s.ui.show(Page::Assistant);
    pump(300);
    s.press("What is a snapshot?");
    let start = Instant::now();
    until("an answer", || !s.ui.talk_state().2);
    println!("talk: {:.1} s", start.elapsed().as_secs_f64());
    s.save("real-talk");
    s.ui.show(Page::Settings);
    until("the lists", || !s.ui.lists.borrow().is_empty());
    pump(300);
    s.press("Try it");
    until("an end", || by_text(&s.ui.body, "Try again").is_some());
    s.save("real-settings");
    println!("lists: {:?}", s.ui.lists.borrow().iter().map(|l| (l.name.clone(), l.models.len(), l.problem.clone())).collect::<Vec<_>>());
    s.close();
}
