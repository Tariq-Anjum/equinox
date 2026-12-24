//! Colours, icons, and what each kind of item looks like. Colours come only from libadwaita's variables, which Noctalia writes.
use super::*;
use adw::gio;
use std::collections::HashMap;

/// Loads our look. The returned watch keeps the colours following the shell while the window is open.
pub(super) fn load(window: &adw::ApplicationWindow) -> Option<gio::FileMonitor> {
    let display = gtk::prelude::WidgetExt::display(window);
    if let Err(e) = gio::resources_register_include!("icons.gresource") {
        eprintln!("The icons could not be loaded: {e}");
    }
    gtk::IconTheme::for_display(&display).add_resource_path("/local/update_all/icons");
    let css = gtk::CssProvider::new();
    css.load_from_string(include_str!("../style.css"));
    gtk::style_context_add_provider_for_display(&display, &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    let manager = adw::StyleManager::default();
    let weak = window.downgrade();
    let light = move |m: &adw::StyleManager| {
        if let Some(w) = weak.upgrade() {
            if m.is_dark() { w.remove_css_class("light") } else { w.add_css_class("light") }
            redraw(w.upcast_ref());
        }
    };
    light(&manager);
    manager.connect_dark_notify(light);
    follow(window, &display)
}

/// What is drawn by hand takes its colours from the style sheet, but nobody tells it when those change.
fn redraw(widget: &gtk::Widget) {
    if widget.is::<canvas::Canvas>() {
        widget.queue_draw();
    }
    let mut child = widget.first_child();
    while let Some(w) = child {
        redraw(&w);
        child = w.next_sibling();
    }
}

/// GTK reads the owner's colours once. When the shell writes new ones, they are read again on top of the old ones.
fn follow(window: &adw::ApplicationWindow, display: &gdk::Display) -> Option<gio::FileMonitor> {
    let folder = glib::user_config_dir().join("gtk-4.0");
    let colours = gtk::CssProvider::new();
    gtk::style_context_add_provider_for_display(display, &colours, gtk::STYLE_PROVIDER_PRIORITY_USER + 1);
    let watch = gio::File::for_path(&folder).monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE).ok()?;
    let waiting = Rc::new(Cell::new(false));
    let window = window.downgrade();
    watch.connect_changed(move |_, _, _, _| {
        // Several files are written one after another.
        if waiting.replace(true) {
            return;
        }
        let (waiting, colours, file, window) = (waiting.clone(), colours.clone(), folder.join("gtk.css"), window.clone());
        glib::timeout_add_local_once(Duration::from_millis(150), move || {
            waiting.set(false);
            colours.load_from_path(&file);
            if let Some(w) = window.upgrade() {
                redraw(w.upcast_ref());
            }
        });
    });
    Some(watch)
}

/// Line icon and tint for where an item comes from.
fn kind(item: &Item) -> (&'static str, &'static str) {
    let id = item.id.to_lowercase();
    match item.source.as_str() {
        _ if id.contains("codex") || id.contains("openai") => ("ua-brand-openai-symbolic", "ok"),
        "system" => ("ua-device-laptop-symbolic", "accent"),
        "aur" => ("ua-users-group-symbolic", "ok"),
        "flatpak" => ("ua-box-symbolic", "ok"),
        "npm" => ("ua-brand-npm-symbolic", "ok"),
        "uv" => ("ua-brand-python-symbolic", "warn"),
        "rustup" => ("ua-brand-rust-symbolic", "accent"),
        "tool" => ("ua-terminal-2-symbolic", "warn"),
        "project" => ("ua-folder-code-symbolic", "accent"),
        "space" => ("ua-database-symbolic", "accent"),
        _ => ("ua-help-hexagon-symbolic", "plain"),
    }
}

/// The same for a whole source, by its name in `sources::ALL`.
pub(super) fn source_kind(source: &str) -> (&'static str, &'static str) {
    let key = crate::sources::ALL.iter().find(|(name, ..)| *name == source).map_or("", |(_, key, _)| key);
    kind(&crate::sources::new_item(key, "", ""))
}

/// Where it comes from, as short as a label can be.
pub(super) fn tag(item: &Item) -> &'static str {
    if item.name == item.source {
        return "";
    }
    match item.source.as_str() {
        "aur" => "Community",
        "flatpak" => "Flatpak",
        "npm" => "npm",
        "uv" => "Python",
        "tool" => "Tool",
        "project" => "Git",
        "other" => "Found",
        _ => "",
    }
}

pub(super) fn line_tile((icon, tint): (&str, &str)) -> gtk::Image {
    let tile = gtk::Image::from_icon_name(icon);
    tile.set_pixel_size(22);
    tile.add_css_class("tile");
    tile.add_css_class(tint);
    tile
}

/// The program's own icon if this computer has one, else the icon of its kind.
pub(super) fn tile(item: &Item) -> gtk::Image {
    let names = names(item);
    let own = names.iter().find_map(|n| program_icon(n));
    let Some(icon) = own.filter(|_| !matches!(item.source.as_str(), "system" | "project" | "space")) else { return line_tile(kind(item)) };
    program_tile(&icon)
}

pub(super) fn program_tile(icon: &gio::Icon) -> gtk::Image {
    let tile = gtk::Image::from_gicon(icon);
    tile.set_pixel_size(38);
    tile.add_css_class("tile");
    tile
}

/// The same, large, for the top of a page.
pub(super) fn big_tile(item: &Item) -> gtk::Image {
    let tile = tile(item);
    tile.set_pixel_size(if tile.gicon().is_some() { 64 } else { 38 });
    tile.add_css_class("big");
    tile.set_valign(gtk::Align::Center);
    tile
}

/// A few programs the owner knows that are part of a system update. In a narrow window the name needs the room.
pub(super) fn known_programs(item: &Item) -> gtk::Box {
    let stack = gtk::Box::new(Horizontal, 5);
    let known = item.details.iter().filter(|l| state::package(l).is_some()).filter_map(|l| {
        let mut words = l.split(' ');
        program_in(words.next()?, words.next()?)
    });
    for app in known.take(if narrow() { 2 } else { 5 }) {
        let image = gtk::Image::from_gicon(&app.icon);
        image.set_pixel_size(19);
        stack.append(&image);
    }
    stack.set_valign(gtk::Align::Center);
    stack
}

/// What the program may be called: its key, the last part of it, its Flatpak id, its file.
fn names(item: &Item) -> Vec<String> {
    let key = item.id.split_once(':').map_or("", |(_, k)| k);
    let app = key.split('/').find(|p| p.matches('.').count() >= 2);
    let file = item.path.as_ref().and_then(|p| p.file_name()).map(|f| f.to_string_lossy().into_owned());
    let mut all: Vec<String> = [app, Some(key), key.rsplit('/').next()].into_iter().flatten().map(str::to_owned).chain(file).collect();
    all.push(item.name.clone());
    all.iter_mut().for_each(|n| *n = n.to_lowercase());
    all.retain(|n| !n.is_empty());
    all
}

fn program_icon(name: &str) -> Option<gio::Icon> {
    desktop_icon(name).or_else(|| {
        let theme = gtk::IconTheme::for_display(&gdk::Display::default()?);
        theme.has_icon(name).then(|| gio::ThemedIcon::new(name).upcast())
    })
}

/// An installed desktop program.
#[derive(Clone)]
pub(super) struct App {
    pub name: String,
    pub icon: gio::Icon,
    /// Is in the menu, so the owner may know it.
    shown: bool,
}

fn app(name: &str) -> Option<App> {
    thread_local!(static APPS: HashMap<String, App> = desktop_apps());
    APPS.with(|apps| apps.get(&name.to_lowercase()).cloned())
}

fn desktop_icon(name: &str) -> Option<gio::Icon> {
    app(name).map(|a| a.icon)
}

/// The program in the menu that a system package brings, by the package's own list of files. Without that list its name has to do.
pub(super) fn program_in(package: &str, version: &str) -> Option<App> {
    thread_local!(static KNOWN: RefCell<HashMap<String, Option<App>>> = RefCell::default());
    let key = format!("{package}-{version}");
    if let Some(known) = KNOWN.with_borrow(|k| k.get(&key).cloned()) {
        return known;
    }
    let found = match std::fs::read(format!("/var/lib/pacman/local/{key}/files")) {
        Ok(files) => desktop_ids(&String::from_utf8_lossy(&files)).iter().filter_map(|id| app(id)).find(|a| a.shown),
        Err(_) => app(package).filter(|a| a.shown),
    };
    KNOWN.with_borrow_mut(|k| k.insert(key, found.clone()));
    found
}

fn desktop_ids(files: &str) -> Vec<&str> {
    files.lines().filter_map(|l| l.strip_prefix("usr/share/applications/")?.strip_suffix(".desktop")).collect()
}

/// All installed desktop programs by id, last part of the id, and program file.
fn desktop_apps() -> HashMap<String, App> {
    /// Start other programs, or are named after something else.
    const SHARED: [&str; 14] = ["env", "sh", "bash", "flatpak", "python", "python3", "java", "electron", "xdg-open", "steam", "wine", "desktop", "app", "client"];
    let mut found = HashMap::new();
    let mut later = vec![];
    for app in gio::AppInfo::all() {
        let Some(icon) = app.icon() else { continue };
        let known = App { name: app.name().into(), icon, shown: app.should_show() };
        let id = app.id().map(|i| i.strip_suffix(".desktop").unwrap_or(&i).to_lowercase()).unwrap_or_default();
        let file = app.executable().and_then(|e| Some(e.file_name()?.to_string_lossy().to_lowercase()));
        later.extend(id.rsplit('.').next().map(str::to_owned).into_iter().chain(file).map(|n| (n, known.clone())));
        found.insert(id, known);
    }
    for (name, known) in later.into_iter().filter(|(n, _)| !SHARED.contains(&n.as_str())) {
        found.entry(name).or_insert(known);
    }
    found
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_package_names_its_programs() {
        let files = "%FILES%\nusr/\nusr/bin/vlc\nusr/share/applications/\nusr/share/applications/vlc.desktop\nusr/share/vlc/x.desktop\n";
        assert_eq!(super::desktop_ids(files), ["vlc"]);
    }

    #[test]
    fn every_icon_in_the_code_is_packed_and_no_other() {
        let mut used = std::collections::BTreeSet::new();
        for file in std::fs::read_dir("src/window").unwrap().flatten().map(|f| f.path()).chain(["src/style.css".into()]) {
            let text = std::fs::read_to_string(file).unwrap();
            for part in text.split("ua-").skip(1) {
                let name: String = part.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
                if let Some(name) = name.strip_suffix("-symbolic") {
                    used.insert(format!("ua-{name}-symbolic.svg"));
                }
            }
        }
        let list = include_str!("../../assets/icons.gresource.xml");
        let packed = list.split("<file>").skip(1).filter_map(|p| p.split_once("</file>")).map(|(n, _)| n.to_owned()).collect();
        assert_eq!(used, packed);
    }
}
