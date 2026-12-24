//! What a system update consists of: programs the owner knows, key parts, and the rest folded away.
use super::{helpers::*, row::*, state::*, *};
use crate::assistant::{Change, base_of, grouped, is_key, upstream};

/// The parts of a system update, each package in exactly one of them.
#[derive(Debug, Default)]
struct Parts {
    /// With the program's own name.
    programs: Vec<(String, Change)>,
    key: Vec<Change>,
    rest: Vec<Change>,
    /// Package or old package, and what happens to it.
    new: Vec<(String, String)>,
    /// Files with a newer version next to them.
    settings: Vec<String>,
}

fn parts(item: &Item, kernel: &str, base_of: &dyn Fn(&str, &str) -> Option<String>, program_of: &dyn Fn(&str, &str) -> Option<String>) -> Parts {
    let mut all = Parts::default();
    for change in grouped(&item.details, base_of) {
        if is_key(&change.base) {
            all.key.push(change);
        } else if let Some(name) = change.packages.iter().find_map(|p| program_of(p, &change.from)) {
            all.programs.push((name, change));
        } else {
            all.rest.push(change);
        }
    }
    all.programs.sort_by_key(|(name, _)| name.to_lowercase());
    // The running kernel first, it is the one that needs a restart, and then the others.
    all.key.sort_by_key(|c| (!is_running(c, kernel), !c.base.starts_with("linux")));
    let mut replaced: Vec<(&str, &str)> = item.meta.get("replaces").map_or("", String::as_str).lines().filter_map(|l| l.split_once(' ')).collect();
    for new in item.details.iter().filter_map(|l| l.strip_prefix("New: ")) {
        let name = new.split(' ').next().unwrap_or(new);
        let old: Vec<&str> = replaced.iter().filter(|(_, n)| *n == name).map(|(o, _)| *o).collect();
        replaced.retain(|(_, n)| *n != name);
        all.new.push((new.into(), if old.is_empty() { "Is new on this computer.".into() } else { format!("Takes the place of {}.", old.join(", ")) }));
    }
    all.new.extend(replaced.iter().map(|(old, new)| ((*old).into(), format!("Goes, {new} takes its place."))));
    all.settings = item.details.iter().filter_map(|l| l.strip_prefix("New settings file: ")).map(str::to_owned).collect();
    all
}

fn is_running(c: &Change, kernel: &str) -> bool {
    c.packages.iter().any(|p| p == kernel)
}

/// Plain words, line icon and tint for a key part.
fn in_plain_words(base: &str) -> (&'static str, &'static str, &'static str) {
    let is = |start: &[&str]| start.iter().any(|s| base.starts_with(s));
    match base {
        b if b.starts_with("linux") && b.contains("lts") => ("Linux kernel, the long-lived one", "ua-cpu-symbolic", "accent"),
        _ if is(&["linux"]) => ("Linux kernel", "ua-cpu-symbolic", "accent"),
        _ if is(&["mesa", "nvidia"]) => ("Graphics driver", "ua-device-desktop-symbolic", "ok"),
        _ if is(&["hyprland", "niri", "noctalia", "plasma-", "kwin", "gnome-shell"]) => ("Desktop", "ua-layout-dashboard-symbolic", "ok"),
        _ if is(&["pipewire", "wireplumber"]) => ("Sound", "ua-volume-symbolic", "ok"),
        _ if is(&["networkmanager", "iwd", "wpa_supplicant"]) => ("Network", "ua-world-symbolic", "ok"),
        _ if is(&["limine", "grub"]) => ("Start menu", "ua-power-symbolic", "warn"),
        _ if is(&["mkinitcpio", "dracut"]) => ("Start-up files", "ua-power-symbolic", "warn"),
        "systemd" => ("Starts and runs everything", "ua-settings-symbolic", "warn"),
        "glibc" => ("What every program is built on", "ua-stack-2-symbolic", "warn"),
        _ => ("Key part", "ua-puzzle-symbolic", "plain"),
    }
}

/// Only what tells them apart: the maker's version when that changes, else the whole one.
fn short_versions(c: &Change) -> (&str, &str) {
    let (from, to) = (upstream(&c.from), upstream(&c.to));
    let bare = |v| str::split_once(v, ':').map_or(v, |(_, v)| v);
    if from == to { (bare(&c.from), bare(&c.to)) } else { (from, to) }
}

fn change_row(tile: &gtk::Image, name: &str, line: &str, c: &Change, restart: bool) -> Rc<Row> {
    let n = c.packages.len();
    let packages = if n > 1 { format!("{n} packages") } else { String::new() };
    let row = Row::new(tile, name, &packages).still();
    // Nothing new in "firefox" below "Firefox".
    let line = if line.eq_ignore_ascii_case(name) { "" } else { line };
    // A narrow row has no room for the number beside the name.
    let below: Vec<&str> = [line, if narrow() { &packages } else { "" }].into_iter().filter(|t| !t.is_empty()).collect();
    if !below.is_empty() {
        row.say("", &format!("{}{}", below.join(", "), if restart { ". Needs a restart." } else { "" }));
    }
    let (from, to) = short_versions(c);
    row.versions(from, to);
    row
}

fn count(list: &[Change]) -> String {
    many(list.iter().map(|c| c.packages.len()).sum(), "package", "packages")
}

/// A title with "Show" that makes its rows when they are wanted.
fn folded(title: &str, count: &str, fill: impl Fn(&gtk::Box) + 'static) -> gtk::Box {
    let show = link("Show", &format!("Show: {title}"));
    let (all, list) = group(title, count, Some(&show));
    list.set_visible(false);
    show.add_css_class("fold");
    show.connect_clicked(move |show| {
        let open = !list.is_visible();
        if list.first_child().is_none() {
            fill(&list);
        }
        list.set_visible(open);
        show.set_label(if open { "Hide" } else { "Show" });
    });
    all
}

fn plain_tile() -> gtk::Image {
    style::line_tile(("ua-package-symbolic", "plain"))
}

fn plain_rows(rows: &[(String, String)], list: &gtk::Box) {
    for (name, line) in rows {
        let row = Row::new(&plain_tile(), name, "").still();
        row.say("", line);
        list.append(&row.root);
    }
}

impl Ui {
    pub(super) fn system_parts(&self, item: &Item) {
        let bases = self.demo.as_ref().map(|d| d.story().bases);
        let base = |name: &str, version: &str| bases.as_ref().map_or_else(|| base_of(name, version), |b| b.get(name).cloned());
        let parts = parts(item, &self.kernel, &base, &|name, version| style::program_in(name, version).map(|a| a.name));
        if !parts.programs.is_empty() {
            let (all, list) = group("Programs you know", &parts.programs.len().to_string(), None);
            for (name, c) in &parts.programs {
                let tile = c.packages.iter().find_map(|p| style::program_in(p, &c.from)).map_or_else(plain_tile, |a| style::program_tile(&a.icon));
                list.append(&change_row(&tile, name, &c.base, c, false).root);
            }
            self.body.append(&all);
        }
        if !parts.key.is_empty() {
            let (all, list) = group("Key parts", &parts.key.len().to_string(), None);
            for c in &parts.key {
                let (name, icon, tint) = in_plain_words(&c.base);
                list.append(&change_row(&style::line_tile((icon, tint)), name, &c.base, c, is_running(c, &self.kernel)).root);
            }
            self.body.append(&all);
        }
        if !parts.new.is_empty() {
            let (all, list) = group("New or replaced", &parts.new.len().to_string(), None);
            plain_rows(&parts.new, &list);
            self.body.append(&all);
        }
        if !parts.rest.is_empty() {
            let count = count(&parts.rest);
            let rest = parts.rest;
            self.body.append(&folded("Everything else", &count, move |list| rest.iter().for_each(|c| list.append(&change_row(&plain_tile(), &c.base, "", c, false).root))));
        }
        if !parts.settings.is_empty() {
            let count = many(parts.settings.len(), "file", "files");
            let files: Vec<_> = parts.settings.iter().map(|f| (f.clone(), "Has a newer version next to it. Nothing is broken.".to_owned())).collect();
            self.body.append(&folded("Settings files to look at one day", &count, move |list| plain_rows(&files, list)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_package_is_in_one_part() {
        let mut item = crate::policy::tests::update("system", "pacman");
        item.details = [
            "vlc 3.0.24-7.1 -> 3.0.24-8", "vlc-plugin-opus 3.0.24-7.1 -> 3.0.24-8", "vlc-old 2-1 -> 3-1", "mesa 3:26.3.2-3 -> 3:26.3.3-1", "linux-cachyos 7.3.10-1 -> 7.4.0-1",
            "linux-cachyos-headers 7.3.10-1 -> 7.4.0-1", "acl 2-1 -> 3-1", "New: jack3 1-1", "New: fresh 2-1", "New settings file: /etc/pacman.conf.pacnew",
        ].map(str::to_owned).into();
        item.meta.insert("replaces".into(), "jack2 jack3\ngone mesa".into());
        let base = |name: &str, _: &str| Some(name.strip_suffix("-headers").unwrap_or(name).replace("vlc-plugin-opus", "vlc").replace("vlc-old", "vlc"));
        let p = parts(&item, "linux-cachyos", &base, &|name, _| (name == "vlc").then(|| "VLC media player".into()));
        assert_eq!(p.programs.iter().map(|(n, c)| (n.as_str(), c.packages.len())).collect::<Vec<_>>(), [("VLC media player", 2)]);
        assert_eq!(p.key.iter().map(|c| (in_plain_words(&c.base).0, c.packages.len(), short_versions(c))).collect::<Vec<_>>(), [("Linux kernel", 2, ("7.3.10", "7.4.0")), ("Graphics driver", 1, ("26.3.2", "26.3.3"))]);
        // The same base with other versions is a line of its own.
        assert_eq!((count(&p.rest), p.rest.len()), ("2 packages".into(), 2));
        assert_eq!(p.new.iter().map(|(n, t)| format!("{n}: {t}")).collect::<Vec<_>>(), ["jack3 1-1: Takes the place of jack2.", "fresh 2-1: Is new on this computer.", "gone: Goes, mesa takes its place."]);
        assert_eq!(p.settings, ["/etc/pacman.conf.pacnew"]);
        assert!(is_running(&p.key[0], "linux-cachyos") && !is_running(&p.key[0], "linux-cachyos-lts") && !is_running(&p.key[1], "linux-cachyos"));
    }

    #[test]
    fn a_rebuilt_package_shows_its_whole_version() {
        let c = Change { base: "mesa".into(), from: "3:26.3.2-3".into(), to: "3:26.3.2-4".into(), packages: vec![] };
        assert_eq!(short_versions(&c), ("26.3.2-3", "26.3.2-4"));
    }
}
