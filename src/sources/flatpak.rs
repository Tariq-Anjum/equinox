//! Flatpak apps, for the whole computer or for this user only. Builds are compared by commit, because names often keep the same version number.
use super::*;
use crate::util::*;
use std::collections::BTreeSet;

/// See `util::PACMAN`.
const FLATPAK: &str = "/usr/bin/flatpak";
const OSTREE: &str = "/usr/bin/ostree";

fn rows(argv: &[&str]) -> Result<Vec<Vec<String>>> {
    Ok(run_ok(argv, 60)?.lines().map(|l| l.split('\t').map(|c| c.trim().to_owned()).collect()).collect())
}

pub fn scan(ctx: &Ctx) -> Result<Vec<Item>> {
    if run(&[FLATPAK, "--version"], 5).is_err() {
        return Ok(vec![]);
    }
    let installed = rows(&[FLATPAK, "list", "--columns=application,branch,active,version,name,installation,origin,ref,runtime"])?;
    let newer = |scope: &str| match installed.iter().any(|r| r.get(5).is_some_and(|s| s == scope)) {
        true => rows(&[FLATPAK, "remote-ls", &format!("--{scope}"), "--updates", "--columns=ref,commit,version"]),
        false => Ok(vec![]),
    };
    let (system, user) = (newer("system")?, newer("user")?);
    Ok(installed
        .iter()
        // Other installation names are possible, but this app would not know their right commands.
        .filter(|r| r.len() >= 8 && (r[5] == "system" || r[5] == "user"))
        .map(|r| {
            // The same app can be installed twice, so the user's own copy has its own id.
            let app = format!("{}//{}", r[0], r[1]);
            let (id, newer) = if r[5] == "user" { (format!("user/{app}"), &user) } else { (app.clone(), &system) };
            let mut item = new_item("flatpak", &id, &r[4]);
            item.installed = Some(show(&r[3], &r[2]));
            item.meta.insert("commit".into(), r[2].clone());
            item.meta.insert("scope".into(), format!("--{}", r[5]));
            let part = r.get(8).is_none_or(String::is_empty); // shared by apps, not one itself
            if part {
                item.meta.insert("kind".into(), "part".into());
            }
            // As `remote-ls` writes it; `list` leaves out the first part.
            item.meta.insert("ref".into(), format!("{}/{}", if part { "runtime" } else { "app" }, r[7]));
            item.actions = vec![Action::Uninstall];
            item.undo = "The previous build can be downloaded again while the store still keeps it.".into();
            item.in_use = ctx.running.iter().filter(|(_, exe, _)| exe.to_string_lossy().contains(&format!("/{}/", r[0]))).map(|(n, ..)| n.clone()).take(1).collect();
            if let Some(n) = newer.iter().find(|n| n.len() >= 2 && n[0] == item.meta["ref"] && !n[1].starts_with(&r[2])) {
                offer(&mut item, n, &r[6]);
            }
            item
        })
        .collect())
}

fn show(version: &str, commit: &str) -> String {
    let build = &commit[..commit.len().min(7)];
    if version.is_empty() { format!("build {build}") } else { format!("{version} (build {build})") }
}

/// Another build waits in the store. `new` is its row of `remote-ls`: reference, build, version.
fn offer(item: &mut Item, new: &[String], origin: &str) {
    item.status = Status::Available;
    item.advice = Advice::Update;
    // The exact build, so that what is looked at now is what gets installed later.
    let build = full_build(&new[1], &run_ok(&[FLATPAK, "remote-info", "--show-commit", &item.meta["scope"], origin, app(item)], 60).unwrap_or_default());
    item.target = Some(Candidate { version: show(new.get(2).map_or("", String::as_str), if build.is_empty() { &new[1] } else { &build }), channel: Channel::Stable, published: None });
    item.actions.insert(0, Action::Update);
    item.meta.insert("origin".into(), origin.into());
    item.meta.insert(NEW_COMMIT.into(), build);
    if !item.meta.contains_key("kind") {
        warn_of_new_rights(item);
    }
    match repo(item) {
        Some(repo) => drop(item.meta.insert("repo".into(), repo)),
        None => owner_decides(item, NO_REPO.into()),
    }
}

/// The whole number of the build in the list. Empty when the store told of another one in between, because the version in the list is not that one's.
fn full_build(short: &str, answer: &str) -> String {
    let full = answer.trim();
    if !short.is_empty() && full.starts_with(short) { full.to_owned() } else { String::new() }
}

const NO_REPO: &str = "It could not be found out how to compare a downloaded build on this computer, so it cannot be updated here.";

/// Where Flatpak keeps what it downloaded for this app, if `ostree` can really tell the build there.
fn repo(item: &Item) -> Option<String> {
    let place = run_ok(&[FLATPAK, "info", "--show-location", &item.meta["scope"], app(item)], 20).ok()?;
    let repo = repo_in(&place, app(item))?;
    let [ostree, how @ ..] = &downloaded(&repo, &item.meta["origin"], app(item))[..] else { return None };
    let argv: Vec<&str> = std::iter::once(ostree).chain(how).map(String::as_str).collect();
    run_ok(&argv, 20).ok().map(|_| repo)
}

/// `/var/lib/flatpak/app/org.x/x86_64/stable/0123...` -> `/var/lib/flatpak/repo`
fn repo_in(place: &str, app: &str) -> Option<String> {
    let (installation, _) = place.trim().rsplit_once(&format!("/{app}/"))?;
    installation.starts_with('/').then(|| format!("{installation}/repo"))
}

/// Prints the full number of the build that was downloaded last.
fn downloaded(repo: &str, origin: &str, app: &str) -> Vec<String> {
    strings(&[OSTREE, "rev-parse", &format!("--repo={repo}"), &format!("{origin}:{app}")])
}

/// Whether this command leaves everything that is installed as it is.
pub fn only_downloads(argv: &[String]) -> bool {
    argv.first().is_some_and(|p| p == FLATPAK) && argv.iter().any(|a| a == "--no-deploy")
}

fn owner_decides(item: &mut Item, reason: String) {
    item.reasons.push(reason);
    item.risk = Risk::Careful;
    item.stage = Stage::Decide;
    item.advice = Advice::YourCall;
}

fn warn_of_new_rights(item: &mut Item) {
    let [scope, origin, build] = ["scope", "origin", NEW_COMMIT].map(|k| item.meta[k].as_str());
    let metadata = |argv: &[&str]| run_ok(&[&[FLATPAK], argv, &[app(item)]].concat(), 60);
    let (old, new) = (metadata(&["info", "--show-metadata", scope]), metadata(&["remote-info", "--show-metadata", &format!("--commit={build}"), scope, origin]));
    let reason = match (old, new) {
        (Ok(old), Ok(new)) => new_rights(&old, &new),
        _ => None,
    };
    let reason = match reason {
        Some(more) if more.is_empty() => return,
        Some(more) => format!("The new version wants to do more than before: {}.", more.join(", ")),
        None => "It could not be checked whether the new version wants to do more than before.".into(),
    };
    owner_decides(item, reason);
}

/// What the new build may do and the installed one may not, in plain words. Reads the `metadata` files of both. `None` when one cannot be read.
fn new_rights(old: &str, new: &str) -> Option<Vec<String>> {
    let (old, new) = (rights(old)?, rights(new)?);
    // `home:ro` is less than `home`.
    let had = |(kind, what): &(String, String)| old.contains(&(kind.clone(), what.clone())) || kind == "filesystems" && old.contains(&(kind.clone(), what.trim_end_matches(":ro").into()));
    let more = new.iter().filter(|(_, what)| !what.starts_with('!')).filter(|r| !had(r));
    // Something the old build was kept away from.
    let freed = old.iter().filter(|(_, what)| what.starts_with('!')).filter(|r| !new.contains(r));
    let words: BTreeSet<String> = more.chain(freed).map(|(kind, what)| in_words(kind, what.trim_start_matches('!'))).collect();
    Some(words.into_iter().collect())
}

/// (kind, what). `!what` is something the build is kept away from. `None` when this is not the description of an app or a shared part.
fn rights(metadata: &str) -> Option<BTreeSet<(String, String)>> {
    let (mut section, mut found, mut known) = ("", BTreeSet::new(), false);
    for line in metadata.lines().map(str::trim) {
        if line.starts_with('[') && line.ends_with(']') {
            section = line;
            known |= matches!(line, "[Application]" | "[Runtime]");
            continue;
        }
        let Some((key, value)) = line.split_once('=').filter(|_| !line.starts_with('#')) else { continue };
        let value = value.trim_start();
        match (section, key.trim_end()) {
            ("[Context]", key @ ("shared" | "sockets" | "devices" | "filesystems" | "features")) => found.extend(value.split(';').filter(|v| !v.is_empty()).map(|v| (key.to_owned(), v.to_owned()))),
            (bus, key) if bus.ends_with(" Bus Policy]") && value == "none" => drop(found.insert((format!("bus {bus}"), format!("!{key}")))),
            // Each bus and each kind of access on its own.
            (bus, key) if bus.ends_with(" Bus Policy]") => drop(found.insert((format!("bus {bus} {value}"), key.to_owned()))),
            _ => {}
        }
    }
    known.then_some(found)
}

fn in_words(kind: &str, what: &str) -> String {
    let known = match (kind, what) {
        ("shared", "network") => "use the internet",
        ("shared", "ipc") => "share memory with other programs",
        ("sockets", "x11" | "fallback-x11") => "see the windows and keys of other programs",
        ("sockets", "wayland") => "open windows",
        ("sockets", "pulseaudio") => "play and record sound",
        ("sockets", "session-bus") => "talk to all your programs",
        ("sockets", "system-bus") => "talk to all parts of the system",
        ("sockets", "ssh-auth") => "use your SSH keys",
        ("sockets", "cups") => "use printers",
        ("devices", "dri") => "use the graphics card",
        ("devices", "all") => "use all devices, also the camera",
        ("filesystems", "host") => "read and change all your files",
        ("filesystems", "home") => "read and change your home folder",
        _ => "",
    };
    match (kind, what.strip_suffix(":ro")) {
        _ if !known.is_empty() => known.into(),
        ("filesystems", Some(place)) => format!("read {place}"),
        ("filesystems", None) => format!("read and change {}", what.trim_end_matches(":create")),
        _ if kind.starts_with("bus [System") => format!("talk to {what} of the system"),
        _ if kind.starts_with("bus ") => format!("talk to {what}"),
        _ => format!("use {what}"),
    }
}

pub fn plan(item: &Item, action: Action) -> Result<Plan> {
    let scope = item.meta.get("scope").map_or("--system", String::as_str);
    let run = |how: &[&str]| Step::Run { argv: strings(&[&[FLATPAK], how, &["--noninteractive", scope, app(item)]].concat()), cwd: None };
    match action {
        Action::Uninstall => return Ok(new_plan(item, action, None, vec![run(&["uninstall"])])),
        Action::Update => {}
        _ => return Err("Not possible for Flatpak apps.".into()),
    }
    let known = |k: &str, or: &'static str| item.meta.get(k).filter(|v| !v.is_empty()).ok_or(or);
    let unsaid = "The store did not say which build it offers. Check again.";
    let (origin, build, repo) = (known("origin", unsaid)?, known(NEW_COMMIT, unsaid)?, known("repo", NO_REPO)?);
    // A normal user cannot ask for one build of an app that is there for the whole computer. So it is downloaded, compared, and only then installed,
    // without looking into the store again.
    let compare = Step::Expect { argv: downloaded(repo, origin, app(item)), cwd: home(), prints: build.clone() };
    let steps = vec![run(&["update", "--no-deploy"]), compare, run(&["update", "--no-pull"])];
    let mut p = new_plan(item, action, item.target.as_ref().map(|t| t.version.clone()), steps);
    p.check = Some(is_build(scope, app(item), build));
    Ok(p)
}

fn is_build(scope: &str, app: &str, build: &str) -> Check {
    Check { argv: strings(&[FLATPAK, "info", scope, "--show-commit", app]), contains: Some(build.into()), exit: 0 }
}

fn app(item: &Item) -> &str {
    item.meta.get("ref").map_or(key(item), String::as_str)
}

/// Used by the engine when the history knows the earlier build. The store needs the full build number.
pub fn plan_back(item: &Item, short: &str) -> Result<Plan> {
    let scope = item.meta.get("scope").map_or("--system", String::as_str);
    let origin = run_ok(&[FLATPAK, "info", scope, "--show-origin", app(item)], 20)?;
    let log = run_ok(&[FLATPAK, "remote-info", scope, "--log", origin.trim(), app(item)], 60)?;
    let commit = log
        .split_whitespace()
        .find(|w| w.len() == 64 && w.starts_with(short) && w.chars().all(|c| c.is_ascii_hexdigit()))
        .ok_or("The store no longer keeps that build.")?;
    // Only the user's own apps can go back without rights, and those must never be changed as administrator.
    let step = if scope == "--user" {
        Step::Run { argv: strings(&[FLATPAK, "update", "--noninteractive", scope, &format!("--commit={commit}"), app(item)]), cwd: None }
    } else {
        Step::Admin(Admin::FlatpakBack { reference: app(item).into(), commit: commit.into() })
    };
    let mut p = new_plan(item, Action::Rollback, Some(format!("build {short}")), vec![step]);
    p.check = Some(is_build(scope, app(item), commit));
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_users_own_app_is_never_changed_as_administrator() {
        let mut i = new_item("flatpak", "user/org.x//stable", "X");
        i.meta = [("ref", "app/org.x/x86_64/stable"), ("scope", "--user")].map(|(k, v)| (k.into(), v.into())).into();
        let Step::Run { argv, .. } = &plan(&i, Action::Uninstall).unwrap().steps[0] else { panic!() };
        assert_eq!(argv.join(" "), "/usr/bin/flatpak uninstall --noninteractive --user app/org.x/x86_64/stable");
    }

    #[test]
    fn only_the_build_that_was_looked_at_is_installed() {
        let mut i = new_item("flatpak", "org.x//stable", "X");
        i.actions = vec![Action::Update];
        assert!(plan(&i, Action::Update).is_err());
        let app = "app/org.x/x86_64/stable";
        i.meta = [("ref", app), ("scope", "--system"), ("origin", "hub"), (NEW_COMMIT, "abc123")].map(|(k, v)| (k.into(), v.into())).into();
        // Without a way to compare there is no other way.
        assert_eq!(plan(&i, Action::Update).unwrap_err(), NO_REPO);
        i.meta.insert("repo".into(), repo_in(&format!("/var/lib/flatpak/{app}/0123\n"), app).unwrap());
        let p = plan(&i, Action::Update).unwrap();
        let [Step::Run { argv: load, .. }, Step::Expect { argv: compare, prints, .. }, Step::Run { argv: install, .. }] = &p.steps[..] else { panic!("{:?}", p.steps) };
        assert_eq!(load.join(" "), format!("/usr/bin/flatpak update --no-deploy --noninteractive --system {app}"));
        assert_eq!((compare.join(" "), prints.as_str()), (format!("/usr/bin/ostree rev-parse --repo=/var/lib/flatpak/repo hub:{app}"), "abc123"));
        assert_eq!(install.join(" "), format!("/usr/bin/flatpak update --no-pull --noninteractive --system {app}"));
        assert!(only_downloads(load) && !only_downloads(install) && !only_downloads(&strings(&["flatpak", "--no-deploy"])));
        assert_eq!(p.check.unwrap().contains.unwrap(), "abc123");
    }

    #[test]
    fn empty_lines_and_comments_hide_no_right() {
        let old = "[Application]\nname=org.x\n\n[Context]\nshared=ipc;\n";
        let new = "# made by hand\n[Application]\nname=org.x\n\n[Context]\nshared=ipc;\n\n# filesystems=host;\nodd line\nfilesystems = home;\n";
        assert_eq!(new_rights(old, new).unwrap(), ["read and change your home folder"]);
        // Not a description of an app: the owner decides.
        for bad in ["", "shared=network;\n", "[Context]\nshared=ipc;\n", "error: nothing\n", "[Application\nname=org.x\n"] {
            assert_eq!(new_rights(old, bad), None, "{bad}");
            assert_eq!(new_rights(bad, old), None, "{bad}");
        }
    }

    #[test]
    fn version_and_build_belong_together() {
        let full = "0123456789ab".repeat(5) + "cdef";
        assert_eq!(full_build("0123456789ab", &format!("{full}\n")), full);
        for (short, answer) in [("0123456789ac", full.as_str()), ("", &full), ("0123456789ab", "")] {
            assert_eq!(full_build(short, answer), "");
        }
    }

    #[test]
    fn only_more_rights_are_reported() {
        let new_rights = |old: &str, new: &str| super::new_rights(&format!("[Application]\n{old}"), &format!("[Runtime]\n{new}")).unwrap();
        let old = "[Application]\nname=org.x\n[Context]\nshared=network;ipc;\nsockets=wayland;\nfilesystems=home;xdg-music:ro;\n[Session Bus Policy]\norg.a=talk\n";
        assert_eq!(new_rights(old, old), Vec::<String>::new());
        assert_eq!(new_rights(old, "[Context]\nshared=network;\nfilesystems=home:ro;!host;\n"), Vec::<String>::new());
        let new = "[Context]\nshared=network;ipc;\nsockets=wayland;pulseaudio;\ndevices=all;\nfilesystems=home;xdg-music;/srv:ro;\n[Session Bus Policy]\norg.a=own\norg.b=none\n[System Bus Policy]\norg.c=talk\n";
        let words = new_rights(old, new);
        for w in ["play and record sound", "use all devices, also the camera", "read and change xdg-music", "read /srv", "talk to org.a", "talk to org.c of the system"] {
            assert!(words.iter().any(|x| x == w), "{w} {words:?}");
        }
        assert_eq!(words.len(), 6);
        // The same name on the other bus, and a door that is no longer closed.
        let (session, system) = ("[Session Bus Policy]\norg.a=talk\n", "[System Bus Policy]\norg.a=talk\n");
        assert_eq!(new_rights(session, system), ["talk to org.a of the system"]);
        let closed = "[Context]\nfilesystems=!home;\nsockets=!x11;\n[Session Bus Policy]\norg.b=none\n";
        assert_eq!(new_rights(closed, "[Context]\nsockets=!x11;\n"), ["read and change your home folder", "talk to org.b"]);
        assert_eq!(new_rights("", closed), Vec::<String>::new());
    }
}
