//! The window. The worker owns engine calls, only the main thread touches widgets.
use crate::{admin, bar, engine, model::*, policy, worker};
use adw::{glib, gtk, prelude::*};
use gtk::{
    Orientation::{Horizontal, Vertical},
    gdk,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

mod canvas;
mod changes;
mod crew;
mod demo;
mod details;
mod helpers;
mod history;
mod home;
mod pages;
mod password;
mod reader;
mod ring;
mod row;
mod run;
mod settings;
mod side;
pub(crate) mod state;
mod steps;
mod style;
mod system;
mod talk;
mod waiting;
mod work;
use demo::Demo;
use helpers::*;

/// Also the name of the menu entry and its icon, see install.sh.
const APP_ID: &str = "io.github.tariq_anjum.Equinox";

pub fn run() -> i32 {
    // One window: starting the app again, as a click in the bar does, brings the open one to the front. A demo stands apart from it.
    let flags = if std::env::var_os("UPDATE_ALL_DEMO").is_some() { adw::gio::ApplicationFlags::NON_UNIQUE } else { adw::gio::ApplicationFlags::empty() };
    let app = adw::Application::builder().application_id(APP_ID).flags(flags).build();
    app.connect_activate(|app| match app.windows().first() {
        Some(window) => {
            window.present();
            // Some desktops (Hyprland) let no window come to the front by itself, but show a new one where the owner is.
            let window = window.downgrade();
            glib::timeout_add_local_once(Duration::from_millis(300), move || {
                if let Some(window) = window.upgrade().filter(|w| !w.is_active()) {
                    window.set_visible(false);
                    window.present();
                }
            });
        }
        None => {
            Ui::open(app, Demo::from_env());
        }
    });
    app.run_with_args::<&str>(&[]).get().into()
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Home,
    Stage(Stage),
    All,
    History,
    Assistant,
    Settings,
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Stage(Stage::Everyday) => "Apps and tools",
            Self::Stage(Stage::Space) => "Free up space",
            Self::Stage(stage) => stage.title(),
            Self::All => "All installed",
            Self::History => "History",
            Self::Assistant => "Assistant",
            Self::Settings => "Settings",
        }
    }
}

/// What is going on. The home page shows it, the other pages can be opened meanwhile.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Checking,
    Reading,
    /// Nothing: the owner's turn.
    Rest,
    Running,
    Done,
}

type Checked = (String, Option<std::result::Result<usize, String>>);

type Search = Box<dyn Fn(&str)>;

type Here = (Vec<(usize, Rc<row::Row>)>, gtk::Button);

/// What goes with starting and ending a run.
#[derive(Default)]
struct Round {
    /// The worker, from the first thing it is needed for until the round is over.
    crew: RefCell<Option<Arc<crew::Crew>>>,
    /// The main button was pressed while the assistant still reads.
    waiting: RefCell<Option<waiting::Waiting>>,
    /// Items whose update needs the password.
    rights: RefCell<HashSet<String>>,
    asking: RefCell<Option<Rc<password::Asking>>>,
    /// Tells the icon in the bar how far the run is.
    live: RefCell<Option<bar::Live>>,
    /// The question whether to close while it is updating.
    closing: RefCell<Option<adw::AlertDialog>>,
}

struct Ui {
    window: glib::WeakRef<adw::ApplicationWindow>,
    split: adw::OverlaySplitView,
    side: side::Side,
    title: gtk::Label,
    back: gtk::Button,
    refresh: gtk::Button,
    toasts: adw::ToastOverlay,
    view: adw::ToolbarView,
    footer: gtk::Box,
    pages: gtk::Stack,
    home: home::Home,
    scroll: gtk::ScrolledWindow,
    body: gtk::Box,
    page: Cell<Page>,
    detail: Cell<bool>,
    phase: Cell<Phase>,
    scan: RefCell<Scan>,
    /// Ticked items, by number in the scan.
    checked: RefCell<HashSet<usize>>,
    /// Ticked or unticked by the owner's own hand.
    touched: RefCell<HashSet<usize>>,
    /// Sources of the running check with their results.
    checks: RefCell<Vec<Checked>>,
    remark: RefCell<Option<String>>,
    past: RefCell<Vec<Transaction>>,
    settings: RefCell<Settings>,
    lists: RefCell<Vec<crate::assistant::Listed>>,
    opinions: RefCell<BTreeMap<String, Opinion>>,
    reader: RefCell<Option<Rc<reader::Reader>>>,
    troubles: RefCell<Vec<String>>,
    run: RefCell<Option<Rc<run::Run>>>,
    round: Round,
    /// The package of the kernel that is running.
    kernel: String,
    /// The owner was typing in the search field when the page was drawn.
    sought: Cell<bool>,
    /// The list on the open page, by number in the scan, and its button.
    here: RefCell<Option<Here>>,
    /// Shows only what the search asks for, on the page with everything.
    found: RefCell<Option<Search>>,
    /// The assistant's words on the details page that is open, for this item.
    judged: RefCell<Option<(usize, adw::Bin)>>,
    talk: talk::Talk,
    choosing: settings::Choosing,
    /// Shown at the top of the home page until the next check.
    notice: RefCell<Option<String>>,
    arrived: Cell<bool>,
    /// A short job is under way.
    busy: Cell<bool>,
    demo: Option<Demo>,
    _colours: Option<adw::gio::FileMonitor>,
}

impl Ui {
    fn open(app: &adw::Application, demo: Option<Demo>) -> Rc<Self> {
        let (ui, window) = Self::build(app, demo);
        ui.rescan();
        ui.refresh_lists();
        window.present();
        // GTK gives the keyboard to the search field by itself. Nobody has asked for it yet.
        gtk::prelude::GtkWindowExt::set_focus(&window, None::<&gtk::Widget>);
        ui
    }

    /// The whole window, before anything is looked up.
    fn build(app: &adw::Application, demo: Option<Demo>) -> (Rc<Self>, adw::ApplicationWindow) {
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Equinox")
            .default_width(960)
            .default_height(860)
            .width_request(380)
            .height_request(320)
            .build();
        window.add_css_class("ua");
        let ui = Self::new(&window, demo);
        ui.lay_out(&window);
        ui.header(&window);
        ui.connect_side();
        ui.connect_home();
        ui.connect_talk();
        ui.connect_settings();
        let keep = ui.clone();
        window.connect_close_request(move |_| keep.ask_to_close().into());
        let weak = Rc::downgrade(&ui);
        window.connect_suspended_notify(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.home.ring.shine();
            }
        });
        (ui, window)
    }

    fn new(window: &adw::ApplicationWindow, demo: Option<Demo>) -> Rc<Self> {
        let (body, footer) = (column(12), column(8));
        body.add_css_class("page");
        footer.add_css_class("actions");
        Rc::new(Self {
            window: window.downgrade(),
            split: adw::OverlaySplitView::builder().min_sidebar_width(250.).max_sidebar_width(250.).build(),
            side: side::Side::new(),
            title: one_line("", "heading"),
            back: icon_button("ua-arrow-back-up-symbolic", "Back"),
            refresh: icon_button("ua-refresh-symbolic", "Check again"),
            toasts: adw::ToastOverlay::new(),
            view: adw::ToolbarView::new(),
            footer,
            pages: gtk::Stack::new(),
            home: home::Home::new(),
            scroll: scrolled(&clamp(&body)),
            body,
            page: Cell::new(Page::Home),
            detail: Cell::default(),
            phase: Cell::new(Phase::Checking),
            scan: RefCell::default(),
            checked: RefCell::default(),
            touched: RefCell::default(),
            checks: RefCell::default(),
            remark: RefCell::default(),
            past: RefCell::default(),
            settings: RefCell::default(),
            lists: RefCell::default(),
            opinions: RefCell::default(),
            reader: RefCell::default(),
            troubles: RefCell::default(),
            run: RefCell::default(),
            round: Round::default(),
            kernel: demo.as_ref().map_or_else(state::running_kernel, |d| d.story().kernel),
            sought: Cell::default(),
            here: RefCell::default(),
            found: RefCell::default(),
            judged: RefCell::default(),
            talk: talk::Talk::new(),
            choosing: settings::Choosing::new(),
            notice: RefCell::default(),
            arrived: Cell::default(),
            busy: Cell::default(),
            demo,
            _colours: style::load(window),
        })
    }

    fn lay_out(&self, window: &adw::ApplicationWindow) {
        self.pages.add_named(&self.home.scroll, Some("home"));
        self.pages.add_named(&self.scroll, Some("page"));
        self.pages.set_transition_type(gtk::StackTransitionType::Crossfade);
        self.pages.set_transition_duration(160);
        self.view.set_content(Some(&self.pages));
        self.view.add_bottom_bar(&clamp(&self.footer));
        self.view.set_reveal_bottom_bars(false);
        self.toasts.set_child(Some(&self.view));
        let content = gtk::Overlay::builder().child(&self.home.glow).build();
        content.add_overlay(&self.toasts);
        content.set_measure_overlay(&self.toasts, true);
        content.add_css_class("content");
        self.split.set_sidebar(Some(&self.side.root));
        self.split.set_content(Some(&content));
        window.set_content(Some(&self.split));
    }

    fn header(self: &Rc<Self>, window: &adw::ApplicationWindow) {
        let head = adw::HeaderBar::builder().show_title(false).build();
        let menu = icon_button("sidebar-show-symbolic", "Show the side bar");
        self.click(&menu, |ui| ui.split.set_show_sidebar(true));
        menu.set_visible(false);
        let narrow = adw::Breakpoint::new(adw::BreakpointCondition::new_length(adw::BreakpointConditionLengthType::MaxWidth, 680., adw::LengthUnit::Sp));
        narrow.add_setter(&self.split, "collapsed", Some(&true.to_value()));
        narrow.add_setter(&menu, "visible", Some(&true.to_value()));
        narrow.add_setter(&head, "decoration-layout", Some(&":close".to_value()));
        for (add, change) in [(true, adw::Breakpoint::connect_apply as fn(&adw::Breakpoint, Box<dyn Fn(&adw::Breakpoint)>) -> glib::SignalHandlerId), (false, adw::Breakpoint::connect_unapply)] {
            let (window, weak) = (window.downgrade(), Rc::downgrade(self));
            change(&narrow, Box::new(move |_| {
                if let Some(w) = window.upgrade() {
                    if add { w.add_css_class("narrow") } else { w.remove_css_class("narrow") }
                }
                if let Some(ui) = weak.upgrade()
                    && set_narrow(add)
                {
                    // Rows have fewer icons and more lines then. Not while the window is laying itself out.
                    glib::idle_add_local_once(move || ui.redraw());
                }
            }));
        }
        window.add_breakpoint(narrow);
        self.click(&self.back, Self::go_back);
        self.act(&self.refresh, Self::rescan);
        head.pack_start(&menu);
        head.pack_start(&self.back);
        head.pack_start(&self.title);
        head.pack_end(&self.refresh);
        if self.demo.is_some() {
            let badge = label("Demo", "tag");
            badge.set_wrap(false);
            badge.set_valign(gtk::Align::Center);
            head.pack_end(&badge);
        }
        self.view.add_top_bar(&head);
        let weak = Rc::downgrade(self);
        on_keys(window, move |key, mods| weak.upgrade().is_some_and(|ui| ui.shortcut(key, mods)));
    }

    /// Every one of these is named in `show_keys`.
    fn shortcut(self: &Rc<Self>, key: gdk::Key, mods: gdk::ModifierType) -> bool {
        if self.busy.get() || self.window.upgrade().is_some_and(|w| w.visible_dialog().is_some()) {
            return false;
        }
        let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
        match key {
            gdk::Key::f if ctrl => {
                self.split.set_show_sidebar(true);
                self.side.search.grab_focus();
            }
            gdk::Key::r if ctrl => {
                if self.free() {
                    self.rescan();
                }
            }
            gdk::Key::comma if ctrl => self.show(Page::Settings),
            gdk::Key::F1 => self.show_keys(),
            gdk::Key::question if ctrl => self.show_keys(),
            gdk::Key::Left if mods.contains(gdk::ModifierType::ALT_MASK) && self.back.is_visible() => self.go_back(),
            gdk::Key::Escape if self.split.is_collapsed() && self.split.shows_sidebar() => self.close_side(),
            gdk::Key::Escape if self.back.is_visible() => self.go_back(),
            _ => return false,
        }
        true
    }

    fn show_keys(&self) {
        let dialog = adw::ShortcutsDialog::new();
        let keys = adw::ShortcutsSection::new(None);
        for (what, key) in [("Search", "<Control>f"), ("Check again", "<Control>r"), ("Settings", "<Control>comma"), ("Back", "<Alt>Left Escape"), ("Show these keys", "F1 <Control>question")] {
            keys.add(adw::ShortcutsItem::new(what, key));
        }
        dialog.add(keys);
        let talk = adw::ShortcutsSection::new(Some("Talking to the assistant"));
        for (what, key) in [("Send", "Return"), ("New line", "<Shift>Return")] {
            talk.add(adw::ShortcutsItem::new(what, key));
        }
        dialog.add(talk);
        dialog.present(self.window.upgrade().as_ref());
    }

    /// For looking around: works all the time.
    fn click(self: &Rc<Self>, button: &gtk::Button, f: impl Fn(&Rc<Self>) + 'static) {
        let weak = Rc::downgrade(self);
        button.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade()
                && !ui.busy.get()
            {
                f(&ui);
            }
        });
    }

    /// For changing something: not while a check or a run is going on.
    fn act(self: &Rc<Self>, button: &gtk::Button, f: impl Fn(&Rc<Self>) + 'static) {
        self.click(button, move |ui| {
            if ui.free() {
                f(ui);
            }
        });
    }

    /// False while a check or a run is going on, and then says so. So there is only one of them, and no late result changes the list under a run.
    fn free(&self) -> bool {
        let why = match self.phase.get() {
            _ if self.waits() => "Your updates start when the assistant is done. Press “Not now” first.",
            Phase::Running => "This has to wait until the run is finished.",
            Phase::Checking => "This has to wait until the check is finished.",
            _ => return !self.busy.get(),
        };
        self.toast(why);
        false
    }

    fn enter(self: &Rc<Self>, phase: Phase) {
        self.phase.set(phase);
        ready(&self.refresh, !matches!(phase, Phase::Checking | Phase::Running));
        // The question whether to close during a run means nothing after it.
        if phase != Phase::Running
            && let Some(question) = self.round.closing.take().filter(|q| q.is_mapped())
        {
            question.close();
        }
        self.tell_bar();
        self.draw_side();
        self.redraw();
        // Enter starts the updates then, unless the owner is somewhere else with the keyboard.
        if phase == Phase::Rest && state::takes_focus(self.page.get() == Page::Home, self.focused().is_some()) {
            self.home.focus();
        }
    }

    /// Draws the lists again. Pages the owner may be typing on only change what is new.
    fn redraw(self: &Rc<Self>) {
        self.draw_home();
        match self.page.get() {
            Page::Assistant => self.draw_feed(),
            Page::Settings => self.draw_note(),
            Page::Home => {}
            page if !self.detail.get() => {
                let inside = self.focused().is_some_and(|f| f.is_ancestor(&self.view));
                self.draw_page(page);
                // All rows are new, so the one that had the keyboard is gone.
                if inside { self.focus_content() } else { self.leave_search() }
            }
            _ => {}
        }
    }

    /// What has the keyboard, if it can be seen.
    fn focused(&self) -> Option<gtk::Widget> {
        self.window.upgrade().and_then(|w| gtk::prelude::GtkWindowExt::focus(&w)).filter(|f| f.is_mapped())
    }

    fn start_page(&self, title: &str, back: bool) {
        self.title.set_text(title);
        self.back.set_visible(back);
        self.sought.set(self.typing());
        if !self.sought.get() {
            self.close_side();
        }
        clear(&self.body);
        clear(&self.footer);
        self.here.take();
        self.found.take();
        self.judged.take();
        self.view.set_reveal_bottom_bars(false);
        self.pages.set_visible_child_name("page");
        self.home.glow.set_visible(false);
        self.scroll.vadjustment().set_value(0.);
    }

    /// Puts the keyboard on what the open page shows, unless the owner is typing in the search field.
    fn focus_content(&self) {
        if self.sought.get() {
            return;
        }
        let there = match self.page.get() {
            Page::Home if !self.detail.get() => self.home.focus_list(),
            Page::Settings => settings::by_name(self.body.upcast_ref(), "choice-tool-0").is_some_and(|w| w.child_focus(gtk::DirectionType::TabForward)),
            Page::Assistant if !self.detail.get() => self.talk.focus(),
            _ => self.body.child_focus(gtk::DirectionType::TabForward),
        };
        if !there && let Some(w) = self.window.upgrade() {
            gtk::prelude::GtkWindowExt::set_focus(&w, None::<&gtk::Widget>);
        }
    }

    /// GTK gives the keyboard to the search field when the widget that had it goes away. Nobody has asked for that.
    fn leave_search(&self) {
        if !self.sought.get()
            && self.typing()
            && let Some(w) = self.window.upgrade()
        {
            gtk::prelude::GtkWindowExt::set_focus(&w, None::<&gtk::Widget>);
        }
    }

    /// The owner is typing in the search field, so the side bar has to stay.
    fn typing(&self) -> bool {
        self.focused().is_some_and(|f| f.is_ancestor(&self.side.search))
    }

    fn close_side(&self) {
        if self.split.is_collapsed() {
            self.split.set_show_sidebar(false);
        }
    }

    fn action(&self, b: &gtk::Button) {
        b.add_css_class("hero-button");
        b.set_halign(gtk::Align::Center);
        self.footer.append(b);
        self.view.set_reveal_bottom_bars(true);
    }

    fn go_back(self: &Rc<Self>) {
        self.show(if self.detail.get() { self.page.get() } else { Page::Home });
    }

    fn lock(&self, busy: bool) {
        self.busy.set(busy);
        self.refresh.set_sensitive(!busy);
        self.footer.set_sensitive(!busy);
        self.body.set_sensitive(!busy);
        if let Some(w) = self.window.upgrade() {
            w.set_cursor_from_name(busy.then_some("progress"));
        }
    }

    /// True keeps the window open. A running step goes on without it, so closing is allowed, but not by accident.
    fn ask_to_close(self: &Rc<Self>) -> bool {
        if self.phase.get() != Phase::Running {
            self.end_crew();
            self.stop_reading();
            self.stop_talking();
            self.stop_trying();
            return false;
        }
        let dialog = adw::AlertDialog::builder()
            .heading("Close while it is updating?")
            .body("What is running now is finished in the background. Everything after it stays as it is.")
            .close_response("stay")
            .default_response("stay")
            .build();
        dialog.add_responses(&[("stay", "Keep it open"), ("close", "Close")]);
        let weak = self.window.clone();
        dialog.connect_response(Some("close"), move |_, _| {
            if let Some(w) = weak.upgrade() {
                w.destroy();
            }
        });
        dialog.present(self.window.upgrade().as_ref());
        self.round.closing.replace(Some(dialog));
        true
    }

    fn toast(&self, text: &str) {
        self.toasts.add_toast(adw::Toast::builder().title(text).use_markup(false).timeout(3).build());
    }

    fn error(&self, message: &str) {
        self.tell("Could not finish", message);
    }

    fn tell(&self, heading: &str, message: &str) {
        let dialog = adw::AlertDialog::builder().heading(heading).body(message).build();
        dialog.add_response("close", "Close");
        dialog.present(self.window.upgrade().as_ref());
    }
}

#[cfg(test)]
mod render;
