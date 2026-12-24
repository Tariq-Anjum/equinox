//! What the assistant reads. The app collects it, never the model. Only program names, versions and public notes are looked up or passed on.
use crate::admin;
use crate::model::*;
use crate::sources::catalog::{self, Lists};
use crate::sources::{key, pacman};
use crate::util::*;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Characters of the maker's log per update.
const NOTES: usize = 8000;
const REPORTS: usize = 1800;
/// A longer difference or system list is not judged at all: something could hide in the part that was cut off.
const WHOLE: usize = 40_000;
const KEY_PARTS: usize = 6;

/// The parts of the system that hurt most when they break, by the name of the package they are built from. A trailing `*` stands for any ending.
const PARTS: &str = "linux linux-lts linux-zen linux-hardened linux-cachyos* mesa nvidia* systemd glibc hyprland niri noctalia* plasma-workspace kwin gnome-shell \
    pipewire wireplumber networkmanager iwd wpa_supplicant limine* grub mkinitcpio dracut";

#[derive(Clone, Default)]
pub(super) struct Material {
    pub text: String,
    /// The only addresses that may be shown with an answer.
    pub links: Vec<String>,
    /// What could not be read, in plain words.
    pub gaps: Vec<String>,
    /// `Opinion::read`
    pub read: bool,
}

/// What a maker says about the new version, and about the ones between it and the installed one.
type Log = (String, String);

const NO_LOG: &str = "The maker's update log for this version was not found.";

impl Material {
    /// The maker's own log: what it says about the new version, and about those before it. It counts as read when words about the new one are really passed on,
    /// so those have at least half of the room.
    fn log(&mut self, (new, before): &Log) {
        let room = NOTES - before.chars().count().min(NOTES / 2);
        let new = shorten(new, room);
        self.read = says_something(&APP_WORDS.iter().fold(new.clone(), |t, own| t.replace(own, "")));
        let before = shorten(before, NOTES - new.chars().count().min(NOTES));
        self.add("The maker's update log, newest first", &format!("{new}\n\n{before}"), usize::MAX);
    }
    fn add(&mut self, title: &str, text: &str, limit: usize) {
        let text = clean(text, limit);
        if !text.is_empty() {
            self.text += &format!("{title}:\n{text}\n\n");
        }
    }
    fn gap(&mut self, what: String) {
        self.text += &format!("({what})\n\n");
        self.gaps.push(what);
    }
}

/// Updates the assistant is asked about.
pub fn is_asked(item: &Item) -> bool {
    item.status == Status::Available && may_be_named(item)
}

/// Our own projects and files, and programs nobody manages, are never sent anywhere.
pub fn may_be_named(item: &Item) -> bool {
    let kind = match item.source.as_str() {
        "system" | "aur" | "flatpak" | "npm" | "uv" | "rustup" => true,
        "tool" => has_public_feed(item),
        _ => false,
    };
    kind && !item.id.contains(char::is_whitespace) && clean(&item.id, 200) == item.id
}

fn feed(item: &Item) -> &str {
    item.meta.get(FEED).map_or("", String::as_str)
}

fn has_public_feed(item: &Item) -> bool {
    let feed = feed(item);
    feed == "claude" || feed.starts_with("github:") || feed.starts_with("npm:") || repo_in(feed).is_some() || elsewhere(feed).is_some()
}

/// Releases on another server that everybody can reach. That any other one answers here does not prove that others may know of it.
fn elsewhere(feed: &str) -> Option<Lists<'_>> {
    Lists::of(feed).filter(|l| matches!(l, Lists::GitLab { host: "gitlab.com", .. } | Lists::Forgejo { host: "codeberg.org", .. }))
}

/// Reads everything for one update. `on` hears what is being read right now. The error is a plain reason why it cannot be judged.
pub(super) fn collect(item: &Item, stop: &AtomicBool, on: &dyn Fn(&str)) -> Result<Material> {
    let mut m = Material::default();
    match item.source.as_str() {
        "system" => system(item, stop, on, &mut m)?,
        "aur" => {
            m.add("What changed in the build files (lines with - went, lines with + are new)", &changed_files(item)?, usize::MAX);
            community(&as_its_maker(item), stop, on, &mut m)?;
            // The difference is what has to be read here. The log of the program only tells what it is worth.
            m.read = true;
        }
        "flatpak" => {
            on("the notes in the app catalogue");
            match app_notes(item) {
                Some(notes) => m.log(&notes),
                None => m.gap(NO_LOG.into()),
            }
            // Without a version number there is nothing to search for but the name.
            let version = item.target.as_ref().and_then(|t| find_version(t.version.split(" (").next()?)).unwrap_or_default();
            search(&item.name, &version, stop, on, &mut m);
        }
        _ => program(item, stop, on, &mut m)?,
    }
    let text = &m.text;
    m.links.retain(|l| l.starts_with("https://") && text.contains(l.as_str()));
    Ok(m)
}

/// The place where the difference of a community package's build files comes in: whoever checks these packages puts it into
/// `Item::meta[CHANGED_FILES]`. Without it there is no opinion.
fn changed_files(item: &Item) -> Result<String> {
    let files = item.meta.get(CHANGED_FILES).filter(|f| !f.trim().is_empty()).ok_or("The changes in its build files are not known, so it was not judged.")?;
    if files.len() > WHOLE {
        return Err("Its build files changed too much to be checked in one go, so it was not judged.".into());
    }
    // Hidden characters are a way to trick a reader, so here they are shown instead of dropped. So are blanks of other kinds, and those at the end of a line.
    let odd = |c: char| is_hidden(c) || c.is_whitespace() && !" \t\n".contains(c);
    let shown: String = files.chars().map(|c| if odd(c) { format!("[hidden character {:04X}]", c as u32) } else { c.to_string() }).collect();
    let line = |l: &str| {
        // The first sign belongs to the difference: an empty line that stayed is one blank.
        let inside = &l[l.chars().next().map_or(0, char::len_utf8)..];
        let blanks = inside.chars().rev().take_while(|c| c.is_whitespace()).count();
        if blanks == 0 { l.to_owned() } else { format!("{l}[blanks at the end of this line: {blanks}]") }
    };
    Ok(shown.split('\n').map(line).collect::<Vec<_>>().join("\n"))
}

// ---- programs -------------------------------------------------------------

/// The GitHub repository of a program, if it names one that is public, and the program's folder in it.
fn repository(item: &Item, m: &mut Material) -> Result<Option<(String, String)>> {
    let feed = feed(item);
    let mut folder = String::new();
    let mut npm_repo = |name: &str| {
        let (repo, place) = npm_repo(name)?;
        folder = place;
        Some(repo)
    };
    let repo = match item.source.as_str() {
        "rustup" => Some("rust-lang/rust".to_owned()),
        "uv" => get_json(&format!("https://pypi.org/pypi/{}/json", key(item))).ok().and_then(|d| {
            let info = &d["info"];
            info["project_urls"].as_object().into_iter().flatten().map(|(_, v)| v).chain([&info["home_page"]]).find_map(|v| repo_in(v.as_str()?))
        }),
        "npm" => npm_repo(key(item)),
        "aur" => item.meta.get(HOME_PAGE).and_then(|url| repo_in(url)),
        _ if feed == "claude" => Some("anthropics/claude-code".to_owned()),
        _ => match feed.split_once(':') {
            Some(("github", r)) => Some(r.to_owned()),
            Some(("npm", name)) => npm_repo(name),
            _ => repo_in(feed),
        },
    };
    // The owner's sign-in at GitHub also opens private ones, and any package can name one of those.
    public_only(item, repo, &|r| catalog::github(&format!("repos/{r}")).is_ok_and(|v| v["private"] == false), m).map(|r| r.map(|r| (r, folder)))
}

const NOT_PUBLIC: &str = "It could not be confirmed that this program is public, so nothing about it was looked up.";

fn public_only(item: &Item, repo: Option<String>, is_public: &dyn Fn(&str) -> bool, m: &mut Material) -> Result<Option<String>> {
    // A package at npm is public itself, also when it names no repository.
    let own = item.source == "tool" && !feed(item).starts_with("npm:");
    match repo {
        Some(r) if is_public(&r) => return Ok(Some(r)),
        None if !own => m.gap("It does not say where its release notes are.".into()),
        // Anyone can add a tool to the catalog, so its name alone could already say too much.
        _ if item.source == "tool" => return Err(NOT_PUBLIC.into()),
        _ => m.gap("It could not be confirmed that its release notes are public, so they were not read.".into()),
    }
    Ok(None)
}

/// The versions of a community package as the maker of the program writes them, without what the packer adds.
fn as_its_maker(item: &Item) -> Item {
    let mut own = item.clone();
    own.installed = own.installed.map(|v| upstream(&v).to_owned());
    if let Some(t) = &mut own.target {
        t.version = upstream(&t.version).to_owned();
    }
    own
}

/// What the maker of the program itself says about it, if its home is at GitHub.
fn community(item: &Item, stop: &AtomicBool, on: &dyn Fn(&str), m: &mut Material) -> Result<()> {
    let target = item.target.as_ref().ok_or("There is no new version to look at.")?;
    if let Some((repo, folder)) = repository(item, m)?.filter(|_| !stop.load(Relaxed)) {
        makers_log(Lists::GitHub { repo: &repo }, &folder, item, target, stop, on, m);
        if !m.read {
            m.gap(NO_LOG.into());
        }
    }
    Ok(())
}

/// The maker's own log from the repository: its releases, else its file of changes. Returns the day of the new version if a release names it.
fn makers_log(lists: Lists, folder: &str, item: &Item, target: &Candidate, stop: &AtomicBool, on: &dyn Fn(&str), m: &mut Material) -> Option<String> {
    on("the release notes");
    let (Lists::GitHub { repo } | Lists::GitLab { repo, .. } | Lists::Forgejo { repo, .. }) = lists;
    let ask = |what: &str| if stop.load(Relaxed) { None } else { lists.ask(what).ok() };
    let (own, list) = releases(repo, item, target, &ask, &|| package_at_top(repo, item.source == "uv"));
    let is_new = |r: &&Release| own.rules.same(&r.version, &target.version);
    let text = |new: bool| list.iter().filter(|r| is_new(r) == new).map(|r| format!("Version {} of {} ({})\n{}\n\n", r.version, r.day, r.url, r.body)).collect::<String>();
    // The file beside the program is its own, the one at the top that of the main program.
    let places = [(folder, true), ("", own.main)];
    let in_file = |(place, main): &(&str, bool)| {
        // shortcut: files of changes are only read at GitHub; elsewhere the releases have to say it.
        let (url, text) = matches!(lists, Lists::GitHub { .. }).then(|| change_file(repo, place))??;
        let (new, before) = logged(&text, &Own { main: *main, ..own.clone() }, item.installed.as_deref(), &target.version)?;
        Some((url.clone(), (format!("From {url}\n{new}"), before)))
    };
    if list.iter().any(|r| is_new(&r) && says_something(&r.body)) {
        m.links.extend(list.iter().map(|r| r.url.clone()));
        m.log(&(text(true), text(false)));
    } else if let Some((url, log)) = places[usize::from(folder.is_empty())..].iter().find_map(in_file) {
        m.links.push(url);
        m.log(&log);
    }
    list.iter().find(is_new).map(|r| r.day.clone())
}

fn program(item: &Item, stop: &AtomicBool, on: &dyn Fn(&str), m: &mut Material) -> Result<()> {
    let target = item.target.as_ref().ok_or("There is no new version to look at.")?;
    let elsewhere = elsewhere(feed(item));
    let repo = if elsewhere.is_some() { None } else { repository(item, m)? };
    let mut day = target.published.and_then(day);
    let installed = item.installed.as_deref();
    if let Some(lists) = elsewhere {
        // It is asked without a sign-in, so an answer proves that it is public.
        lists.ask("?per_page=1").map_err(|_| NOT_PUBLIC)?;
        let released = makers_log(lists, "", item, target, stop, on, m);
        day = day.or(released);
        m.gap("Problem reports are only read at GitHub.".into());
    }
    if let Some((repo, folder)) = repo.filter(|_| !stop.load(Relaxed)) {
        let released = makers_log(Lists::GitHub { repo: &repo }, &folder, item, target, stop, on, m);
        day = day.or(released);
        if let Some(day) = day.as_ref().filter(|_| !stop.load(Relaxed)) {
            on("problem reports");
            let query = format!("search/issues?q=repo:{repo}+is:issue+created:%3E%3D{day}&sort=comments&order=desc&per_page=8");
            match catalog::github(&query) {
                Ok(found) => {
                    let text = issues(&found, m);
                    m.add(&format!("Problem reports opened since {day}, most discussed first"), if text.is_empty() { "none" } else { &text }, REPORTS);
                }
                Err(_) => m.gap("The problem reports could not be read.".into()),
            }
        }
    }
    if !m.read && !stop.load(Relaxed) {
        // The page of the package itself.
        match store_page(item).and_then(|t| logged(&t, &Own { names: names(item), main: true, rules: item.rules() }, installed, &target.version)) {
            Some(log) => m.log(&log),
            None => m.gap(NO_LOG.into()),
        }
    }
    if let Some(day) = day {
        m.text = format!("Released on {day}.\n\n{}", m.text);
    }
    search(&item.name, &target.version, stop, on, m);
    Ok(())
}

fn day(when: i64) -> Option<String> {
    run_ok(&["date", "-u", "-d", &format!("@{when}"), "+%F"], 5).ok().map(|d| d.trim().to_owned())
}

/// Repository and folder.
fn npm_repo(name: &str) -> Option<(String, String)> {
    let doc = get_json(&format!("https://registry.npmjs.org/{}/latest", name.replace('/', "%2f"))).ok()?;
    let folder = doc["repository"]["directory"].as_str().filter(|d| d.chars().all(|c| c.is_ascii_alphanumeric() || "-_./@".contains(c)) && !d.contains("..")).unwrap_or("");
    Some((repo_in(doc["repository"]["url"].as_str().or(doc["repository"].as_str())?)?, folder.trim_matches(['.', '/']).into()))
}

/// What the maker wrote on the page of its package. Some keep their log there.
fn store_page(item: &Item) -> Option<String> {
    let name = match (item.source.as_str(), feed(item).split_once(':')) {
        ("uv", _) => return get_json(&format!("https://pypi.org/pypi/{}/json", key(item))).ok()?["info"]["description"].as_str().map(str::to_owned),
        ("npm", _) => key(item),
        ("tool", Some(("npm", name))) => name,
        _ => return None,
    };
    get_json(&format!("https://registry.npmjs.org/{}", name.replace('/', "%2f"))).ok()?["readme"].as_str().map(str::to_owned)
}

/// Which parts of a repository's log are about this program. A repository can hold several.
#[derive(Clone, Debug, PartialEq)]
struct Own {
    /// Lower case, with `-` instead of `_`.
    names: Vec<String>,
    /// It is the repository's main program, so entries without a name are about it.
    main: bool,
    rules: Rules,
}

impl Own {
    fn has(&self, before_version: &str) -> bool {
        match part_named(before_version).as_str() {
            "" => self.main,
            name => self.names.iter().any(|n| n == name),
        }
    }

    /// The same for a tag. Those are written by programs, so there is no other word for a plain one than `v`.
    fn tagged(&self, prefix: &str) -> bool {
        self.has(prefix) && (["", "v"].contains(&prefix) || !part_named(prefix).is_empty())
    }
}

/// The name in what stands before a version: `cli` of `cli-v`, `@a/b` of `@a/b@`, none of `v` or `release-`.
fn part_named(before_version: &str) -> String {
    let text = before_version.trim().to_lowercase().replace('_', "-");
    let text = text.strip_suffix('v').filter(|t| !t.ends_with(char::is_alphanumeric)).unwrap_or(&text);
    let name = text.trim_end_matches(|c: char| !c.is_alphanumeric());
    if ["release", "version", "changelog", "changes"].contains(&name) { String::new() } else { name.into() }
}

/// Programs somebody looked at by hand, because nothing else says whose the releases are: package, repository, the name they have there. An empty one: the plain versions.
/// Codex is called after the language it is written in. The repository of piper-tts names its one package only in its `setup.py`.
const OTHER_NAMES: [(&str, &str, &str); 2] = [("@openai/codex", "openai/codex", "rust"), ("piper-tts", "OHF-Voice/piper1-gpl", "")];

/// What this program is called in its repository: its package, with and without the maker's name.
fn names(item: &Item) -> Vec<String> {
    let package = item.meta.get(PACKAGE).and_then(|p| p.split_once(':')).map_or_else(|| feed(item).strip_prefix("npm:").unwrap_or(key(item)), |(_, name)| name);
    // Community packages of finished programs are called after them.
    let package = package.strip_suffix("-bin").filter(|_| item.source == "aur").unwrap_or(package);
    [package, package.rsplit('/').next().unwrap_or(package)].map(|n| n.to_lowercase().replace('_', "-")).into()
}

/// Whose releases and entries count: only what something says to be this program's. Everything else is not read, and then the owner decides.
/// `at_top`: the program in the top folder, `Err` when nobody could look.
fn own(item: &Item, repo: &str, at_top: &dyn Fn() -> Result<Option<String>>) -> Own {
    let mut names = names(item);
    let by_hand = OTHER_NAMES.iter().find(|(package, home, _)| names[0] == *package && repo.eq_ignore_ascii_case(home)).map(|(.., name)| *name);
    let same = |n: &str| names.contains(&n.to_lowercase().replace('_', "-"));
    // The versions of a tool from the catalog are this repository's plain tags already, unless they come from npm.
    let by_feed = item.source == "rustup" || item.source == "tool" && !feed(item).starts_with("npm:");
    let main = by_feed
        || by_hand == Some("")
        || match at_top() {
            Ok(Some(n)) => same(&n),
            Ok(None) => same(repo.rsplit('/').next().unwrap_or(repo)),
            Err(_) => false,
        };
    names.extend(by_hand.filter(|n| !n.is_empty()).map(str::to_owned));
    Own { names, main, rules: item.rules() }
}

/// The name of the package in the top folder of a repository, if there is one.
fn package_at_top(repo: &str, python: bool) -> Result<Option<String>> {
    let file = if python { "pyproject.toml" } else { "package.json" };
    let list = catalog::github(&format!("repos/{repo}/contents"))?;
    if !list.as_array().ok_or("GitHub gave an unexpected answer.")?.iter().any(|f| f["name"] == file) {
        return Ok(None);
    }
    program_in(&get(&format!("https://raw.githubusercontent.com/{repo}/HEAD/{file}"))?, python)
}

/// The name in a `pyproject.toml` or `package.json`. A folder that only holds several packages together is no program itself: npm calls that private.
fn program_in(text: &str, python: bool) -> Result<Option<String>> {
    let name = if python {
        toml::from_str::<toml::Table>(text).map_err(|e| e.to_string())?.get("project").and_then(|p| p.get("name")?.as_str().map(str::to_owned))
    } else {
        let doc: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        doc["name"].as_str().filter(|_| doc["private"] != true).map(str::to_owned)
    };
    Ok(name)
}

/// Address and text of the file in which a project writes down its changes, in this folder of it.
fn change_file(repo: &str, place: &str) -> Option<(String, String)> {
    let list = catalog::github(&format!("repos/{repo}/contents/{place}")).ok()?;
    let names: Vec<&str> = list.as_array()?.iter().filter(|f| f["type"] == "file").filter_map(|f| f["name"].as_str()).collect();
    let name = change_file_in(&names)?;
    let path = if place.is_empty() { name.to_owned() } else { format!("{place}/{name}") };
    Some((format!("https://github.com/{repo}/blob/HEAD/{path}"), get(&format!("https://raw.githubusercontent.com/{repo}/HEAD/{path}")).ok()?))
}

fn change_file_in<'a>(names: &[&'a str]) -> Option<&'a str> {
    ["changelog", "changes", "news", "history", "releases", "release_notes"].iter().find_map(|want| {
        names.iter().copied().find(|n| n.split('.').next().is_some_and(|stem| stem.to_lowercase().replace('-', "_") == *want) && n.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)))
    })
}

/// A line about a version.
#[derive(Debug, PartialEq)]
struct Headline {
    /// What stands before the version.
    name: String,
    /// Empty: it speaks of a version or of a test, but not in a form that is known here.
    version: String,
    /// Nothing else is in it that could make it another version.
    plain: bool,
}

/// `## [1.2.0] - 2026-12-01`, `# Version 1.2.0`, `## @a/b@1.2.0`, `## cli 1.2.0`. `next` is the line below, which can underline it.
/// Without a mark it is never plain, because a line of text can look the same.
fn headline(line: &str, next: &str) -> Option<Headline> {
    let underlined = next.trim().len() > 2 && next.trim().chars().all(|c| "=-~".contains(c));
    let marked = underlined || line.trim().starts_with('#');
    let text = line.trim().replace(['[', ']', '*', '`'], " ");
    let words: Vec<&str> = text.trim_start_matches(['#', ' ']).split_whitespace().filter(|w| !is_link(w)).collect();
    if !marked && words.len() > 4 {
        return None;
    }
    let version = |w: &str| Some(w.trim_start_matches(['v', 'V']).trim_end_matches([':', ',', '.'])).filter(|w| is_version(w)).map(str::to_owned);
    let at = usize::from(["version", "release", "v"].contains(&words.first()?.to_lowercase().as_str()));
    let word = words.get(at)?;
    let (before, number) = word.rsplit_once('@').unwrap_or(("", word));
    // `cli-v1.2.0`, or the version is the next word.
    let inside = || version_at(word.trim_end_matches([':', ',', '.'])).and_then(|n| Some((&word[..n], version(&word[n..])?, at + 1)));
    let found = version(number).map(|v| (before, v, at + 1)).or_else(inside).or_else(|| Some((*word, version(words.get(at + 1)?)?, at + 2)));
    let tests = words.iter().any(|w| is_test_word(w));
    match found {
        Some((name, version, end)) if marked => {
            // `>= 1.2.0` and `Fixed in: 1.2.0` are no names.
            let named = name.is_empty() || name.contains(char::is_alphanumeric) && !name.ends_with(':');
            Some(Headline { name: name.into(), version, plain: named && !tests && is_date(&words[end..]) })
        }
        Some(("", version, _)) => Some(Headline { name: String::new(), version, plain: false }),
        None if marked && (tests || text.as_bytes().windows(3).any(|w| w[0].is_ascii_digit() && w[1] == b'.' && w[2].is_ascii_digit())) => {
            Some(Headline { name: String::new(), version: String::new(), plain: false })
        }
        _ => None,
    }
}

/// An address, with nothing glued to its end.
fn is_link(word: &str) -> bool {
    let address = word.trim_start_matches(['(', '<']);
    (address.starts_with("https://") || address.starts_with("http://")) && address.split_once([')', '>']).is_none_or(|(_, rest)| !rest.contains(char::is_alphanumeric))
}

/// Nothing but signs, or one date: `(2026-12-01)`, `/ 01/12/2026`, `- December 1st, 2026`, `1 Dec 2026`.
fn is_date(words: &[&str]) -> bool {
    const MONTHS: [&str; 12] = ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];
    let words: Vec<String> = words.iter().map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase()).filter(|w| !w.is_empty()).collect();
    let year = |w: &str| w.len() == 4 && w.starts_with("20") && w.bytes().all(|b| b.is_ascii_digit());
    let day = |w: &str| w.len() < 3 && w.parse::<u8>().is_ok_and(|n| (1..32).contains(&n));
    let month = |w: &str| w.len() > 2 && MONTHS.iter().any(|m| m.starts_with(w));
    let numbers = |w: &str| ['-', '/'].iter().any(|sign| matches!(w.split(*sign).collect::<Vec<_>>()[..], [a, b, c] if day(b) && (year(a) && day(c) || day(a) && year(c))));
    let nth = |w: &str| day(["st", "nd", "rd", "th"].iter().find_map(|end| w.strip_suffix(end)).unwrap_or(w));
    match &words[..] {
        [] => true,
        [date] => numbers(date),
        [a, b, last] => year(last) && (month(a) && nth(b) || nth(a) && month(b)),
        _ => false,
    }
}

fn is_test_word(word: &str) -> bool {
    let word = word.trim_start_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
    ["alpha", "beta", "rc", "pre", "prerelease", "preview", "dev", "nightly", "canary", "snapshot", "test", "candidate", "unstable", "experimental"].contains(&word.split(|c: char| !c.is_alphabetic()).next().unwrap_or(""))
}

/// Where the version begins in a tag or headline such as `v1.2.0`, `cli-v1.2.0` or `cli2-1.2.0`: at a number with a dot behind it, unless it begins with one anyway.
fn version_at(text: &str) -> Option<usize> {
    let dotted = |t: &str| t.trim_start_matches(|c: char| c.is_ascii_digit()).starts_with(['.', '!']);
    text.char_indices().map(|(at, _)| at).find(|at| is_version(&text[*at..]) && (*at == 0 || dotted(&text[*at..])))
}

/// The parts of a change file about this program after the installed version, up to the new one. `None` when it says nothing about the new one itself.
/// Only what stands under a plain headline of the new one counts. What stands under one that cannot be read is passed on with it as something else, so that no warning gets lost.
fn logged(file: &str, own: &Own, installed: Option<&str>, target: &str) -> Option<Log> {
    let lines: Vec<&str> = file.lines().collect();
    // Whether it is about the new one, its headline, its text.
    let mut parts: Vec<(bool, String, String)> = vec![];
    let (mut inside, mut unclear, mut code, mut chapter) = (false, false, false, false);
    // A smaller headline that names something else, such as `### Python 3.12`, belongs to the version above it.
    let (mut size, size_of) = (usize::MAX, |line: &str| line.trim().chars().take_while(|c| *c == '#').count());
    for (n, line) in lines.iter().enumerate() {
        // In an example `# 1.2.0` is no headline.
        code ^= line.trim_start().starts_with("```");
        let ends = |h: &Headline| size_of(line) <= size || !h.version.is_empty() && (part_named(&h.name).is_empty() || own.has(&h.name));
        // `# Server` behind `## 1.2.0` begins something else, and the versions in there can be another program's.
        let bigger = !code && size != usize::MAX && size_of(line) < size && line.trim_start_matches('#').starts_with(' ') && line.starts_with('#');
        let named = headline(line, lines.get(n + 1).unwrap_or(&""));
        if let Some(h) = named.or_else(|| bigger.then(|| Headline { name: String::new(), version: String::new(), plain: false })).filter(ends) {
            if chapter && !h.version.is_empty() {
                break;
            }
            chapter |= bigger && h.version.is_empty();
            size = size_of(line);
            let (plain, new) = (h.plain && !code, own.rules.same(&h.version, target));
            let mine = !h.version.is_empty() && own.has(&h.name) && (new || is_between(own.rules, &h.version, installed, target));
            // Only the first one behind something of this program: from there on nobody knows.
            inside = mine || !plain && inside && !unclear;
            unclear = !plain && !mine;
            if inside {
                let title = if plain { format!("Version {}", h.version) } else { line.trim_matches(['#', ' ']).to_owned() };
                parts.push((plain && new, title, String::new()));
            }
        } else if let Some((.., text)) = parts.last_mut().filter(|_| inside) {
            *text += &format!("{line}\n");
        }
    }
    let (new, before): (Vec<_>, Vec<_>) = parts.into_iter().partition(|(new, ..)| *new);
    let text = |parts: Vec<(bool, String, String)>| parts.iter().map(|(_, title, text)| format!("{title}\n{}\n", text.trim())).collect::<String>();
    new.iter().any(|(.., text)| says_something(text)).then(|| (text(new), text(before)))
}

/// Many releases are only a number and an address.
fn says_something(text: &str) -> bool {
    let empty = ["full", "changelog", "release", "releases", "released", "version", "what's", "changed", "changes", "see", "the", "for", "details", "notes", "and"];
    let words = text.split_whitespace().filter(|w| !w.contains("://")).map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase());
    words.filter(|w| w.chars().filter(|c| c.is_alphabetic()).count() > 2 && !empty.contains(&w.as_str())).count() > 2
}

/// `owner/name` from any kind of GitHub address.
fn repo_in(address: &str) -> Option<String> {
    let rest = ["github.com/", "github.com:", "raw.githubusercontent.com/"].iter().find_map(|h| address.split_once(h))?.1;
    let mut parts = rest.split(['/', '#', '?']);
    let (owner, name) = (parts.next()?, parts.next()?.trim_end_matches(".git"));
    let plain = |s: &str| !s.is_empty() && !s.starts_with('.') && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    (plain(owner) && plain(name) && owner != "sponsors").then(|| format!("{owner}/{name}"))
}

struct Release {
    version: String,
    /// What stands before the version, such as `v` or `rust-v`.
    prefix: String,
    day: String,
    url: String,
    body: String,
}

fn release(r: &Value) -> Option<Release> {
    let tag = r["tag_name"].as_str()?;
    let at = version_at(tag)?;
    let text = |k: &str| r[k].as_str().unwrap_or("").to_owned();
    (r["draft"] != true).then(|| Release {
        version: tag[at..].into(),
        prefix: tag[..at].into(),
        day: text("published_at").chars().take(10).collect(),
        url: text("html_url"),
        body: text("body"),
    })
}

/// The releases of this program after the installed version, up to the new one, and what in the repository is about it.
/// `ask` asks GitHub about the repository's releases, `at_top` as in `own`.
fn releases(repo: &str, item: &Item, target: &Candidate, ask: &dyn Fn(&str) -> Option<Value>, at_top: &dyn Fn() -> Result<Option<String>>) -> (Own, Vec<Release>) {
    let doc = ask("?per_page=60").unwrap_or_default();
    let all: Vec<Release> = doc.as_array().into_iter().flatten().filter_map(release).collect();
    let own = own(item, repo, at_top);
    let mut list: Vec<Release> = all.into_iter().filter(|r| own.tagged(&r.prefix)).collect();
    // Makers with many test versions push the real ones off the first page.
    if !list.iter().any(|r| own.rules.same(&r.version, &target.version)) {
        let mut prefixes: Vec<String> = list.iter().map(|r| r.prefix.clone()).chain(["v".into(), String::new()].into_iter().filter(|_| own.main)).collect();
        let mut seen = BTreeSet::new();
        prefixes.retain(|p| seen.insert(p.clone()));
        list.extend(prefixes.iter().take(3).find_map(|p| release(&ask(&format!("/tags/{p}{}", target.version))?)));
    }
    (own.clone(), between(own.rules, list, item.installed.as_deref(), &target.version))
}

fn is_between(rules: Rules, v: &str, installed: Option<&str>, target: &str) -> bool {
    rules.compare(v, target).is_lt() && installed.is_some_and(|i| rules.compare(v, i).is_gt())
}

fn between(rules: Rules, mut list: Vec<Release>, installed: Option<&str>, target: &str) -> Vec<Release> {
    list.retain(|r| rules.same(&r.version, target) || rules.channel(&r.version) <= rules.channel(target) && is_between(rules, &r.version, installed, target));
    list.sort_by(|a, b| rules.compare(&b.version, &a.version));
    list
}

fn issues(found: &Value, m: &mut Material) -> String {
    let mut text = String::new();
    for i in found["items"].as_array().into_iter().flatten() {
        let t = |k: &str| i[k].as_str().unwrap_or("");
        text += &format!(
            "- {} [{}, {} comments, {} reactions, {}] {}\n  {}\n",
            clean(t("title"), 150), t("state"), i["comments"], i["reactions"]["total_count"], t("created_at").get(..10).unwrap_or(""), t("html_url"),
            clean(t("body"), 160).replace('\n', " ")
        );
        m.links.push(t("html_url").into());
    }
    text
}

/// The first two numbers of a version: 26.3 of 26.3.3.
fn series(version: &str) -> &str {
    version.match_indices('.').nth(1).map_or(version, |(at, _)| &version[..at])
}

/// Search machines fill up with pages that have nothing to do with it, so a hit has to name the program and its version.
fn is_about(hit: &str, name: &str, version: &str) -> bool {
    let hit = hit.to_lowercase();
    let mut words = name.split(|c: char| !c.is_alphanumeric()).filter(|w| w.len() > 2).map(str::to_lowercase).peekable();
    let numbers = |c: char| c.is_ascii_digit() || c == '.';
    let named = words.peek().is_none() || words.any(|w| hit.contains(&w));
    named && (version.is_empty() || hit.split(|c| !numbers(c)).any(|v| v == version || series(v) == series(version)))
}

/// Our own search on this computer. Sends the name and the version, nothing else.
fn search(name: &str, version: &str, stop: &AtomicBool, on: &dyn Fn(&str), m: &mut Material) {
    let what = format!("{name} {version}").replace(['@', '/'], " ").trim().to_owned();
    if stop.load(Relaxed) {
        return;
    }
    on("the web, for known problems");
    let tool = expand("~/.local/bin/web-search").display().to_string();
    let found = run_ok(&[&tool, "-n", "12", "-s", "240", &format!("{what} problem bug regression")], 30).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let Some(Value::Array(found)) = found else {
        return m.gap(format!("The web could not be searched for problems with {what}."));
    };
    let (mut text, mut hits) = (String::new(), 0);
    for f in &found {
        let t = |k: &str| f[k].as_str().unwrap_or("");
        if hits < 5 && t("url").starts_with("https://") && t("url").len() < 300 && is_about(&format!("{} {}", t("title"), t("snippet")), name, version) {
            hits += 1;
            text += &format!("- {} {}\n  {}\n", clean(t("title"), 150), t("url"), clean(t("snippet"), 240).replace('\n', " "));
            m.links.push(t("url").into());
        }
    }
    m.add(&format!("Web search for problems with {what} (may be about other versions)"), if text.is_empty() { "nothing about it found" } else { &text }, REPORTS);
}

// ---- Flatpak --------------------------------------------------------------

fn app_id(item: &Item) -> &str {
    // app/org.x/x86_64/stable
    item.meta.get("ref").and_then(|r| r.split('/').nth(1)).unwrap_or_else(|| key(item).split('/').next().unwrap_or(""))
}

/// Release notes from the catalogue that Flatpak keeps on disk of the store this app comes from. Another store can have another program with the same name.
/// `None` when they do not reach the version that waits.
fn app_notes(item: &Item) -> Option<Log> {
    let place = || {
        let fact = |k: &str| item.meta.get(k).filter(|v| !v.is_empty());
        // <installation>/repo, and app/org.x/x86_64/stable
        let (installation, arch) = (Path::new(fact("repo")?).parent()?, fact("ref")?.split('/').nth(2)?);
        Some(installation.join("appstream").join(fact("origin")?).join(arch).join("active"))
    };
    // "1.2.0 (build abc)"
    let number = |v: Option<&str>| v.and_then(|v| v.split(' ').next()).unwrap_or("").to_owned();
    let (installed, target) = (number(item.installed.as_deref()), number(item.target.as_ref().map(|t| t.version.as_str())));
    let own = place().and_then(|p| notes_in(&catalogue(&p)?, app_id(item), &installed, &target));
    // The list on this computer can be older than the update.
    let at_flathub = || {
        let page = get_json(&format!("https://flathub.org/api/v2/appstream/{}", app_id(item))).ok()?;
        let text = |r: &Value, k: &str| r[k].as_str().unwrap_or("").to_owned();
        app_log(page["releases"].as_array()?.iter().map(|r| (text(r, "version"), plain_text(&text(r, "description")))).collect(), &installed, &target)
    };
    own.or_else(|| item.meta.get("origin").filter(|o| *o == "flathub").and_then(|_| at_flathub()))
}

/// The notes of all versions after the installed one, or of the last three when that one is not in there. Newest first.
fn app_log(list: Vec<(String, String)>, installed: &str, target: &str) -> Option<Log> {
    let new = list.iter().position(|(v, _)| v == installed).filter(|n| *n > 0).unwrap_or(3);
    let (new, before): (Vec<_>, Vec<_>) = list.into_iter().take(new).filter(|(_, notes)| !notes.is_empty()).partition(|(v, _)| v == target);
    let text = |list: Vec<(String, String)>| list.iter().map(|(v, notes)| format!("Version {v}\n{notes}\n")).collect::<String>();
    (!new.is_empty()).then(|| (text(new), text(before)))
}

fn catalogue(dir: &Path) -> Option<String> {
    let packed = dir.join("appstream.xml.gz");
    std::fs::read_to_string(dir.join("appstream.xml")).ok().or_else(|| run_ok(&["gzip", "-dc", "--", &packed.display().to_string()], 30).ok())
}

fn notes_in(catalogue: &str, app: &str, installed: &str, target: &str) -> Option<Log> {
    let start = [format!("<id>{app}</id>"), format!("<id>{app}.desktop</id>")].iter().find_map(|id| catalogue.find(id))?;
    let own = catalogue[start..].split("</component>").next()?;
    let list = own.split_once("<releases")?.1.split("</releases>").next()?;
    let release = |r: &str| (part(r, "version=\"", "\"").unwrap_or("").to_owned(), part(r, "<description>", "</description>").map(plain_text).unwrap_or_default());
    app_log(list.split("<release ").skip(1).map(release).collect(), installed, target)
}

// ---- system ---------------------------------------------------------------

/// Packages that are built from one base and change in the same way.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Change {
    pub base: String,
    pub from: String,
    pub to: String,
    pub packages: Vec<String>,
}

/// What an installed package was built from.
pub(crate) fn base_of(name: &str, version: &str) -> Option<String> {
    let own = std::fs::read_to_string(format!("/var/lib/pacman/local/{name}-{version}/desc")).ok()?;
    part(&own, "%BASE%\n", "\n").map(str::to_owned)
}

fn system(item: &Item, stop: &AtomicBool, on: &dyn Fn(&str), m: &mut Material) -> Result<()> {
    let list = grouped(&item.details, &base_of);
    m.add("The list of changes (a change only after the last dash means it was rebuilt, not changed)", &whole_list(item, &list)?, usize::MAX);
    if stop.load(Relaxed) {
        return Ok(());
    }
    on("the Arch news");
    let log = std::fs::read("/var/log/pacman.log").map(|l| String::from_utf8_lossy(&l).into_owned()).unwrap_or_default();
    // The log has local time and the news has not, so one day more is read.
    let since = last_upgrade(&log).map_or(0, |t| t - 86_400);
    match pacman::arch_news() {
        Ok(feed) => {
            let news = news(&feed, since);
            m.links.extend(news.iter().map(|n| n.1.clone()));
            let text: Vec<String> = news.iter().take(6).map(|(title, link, text)| format!("{title} ({link})\n{}", clean(text, 1200))).collect();
            m.add("Arch news since the last full update", if text.is_empty() { "none".into() } else { text.join("\n\n") }.as_str(), 6000);
            m.read = true;
        }
        Err(_) => m.gap("The Arch news could not be read.".into()),
    }
    for c in key_parts(&list) {
        // Nobody writes about "linux-cachyos 7.4.0", but many about "CachyOS kernel 7.4".
        let name = match c.base.strip_prefix("linux") {
            Some("-cachyos") => "CachyOS kernel",
            Some(_) => "Linux kernel",
            None => &c.base,
        };
        search(name, if name.ends_with("kernel") { series(upstream(&c.to)) } else { upstream(&c.to) }, stop, on, m);
    }
    Ok(())
}

/// Every single thing the system update changes, or an error.
fn whole_list(item: &Item, list: &[Change]) -> Result<String> {
    let lines = |k: &str| item.meta.get(k).into_iter().flat_map(|t| t.lines());
    let shown: BTreeSet<&str> = item.details.iter().filter(|l| l.contains(" -> ")).filter_map(|l| l.split(' ').next()).collect();
    let mut text = String::new();
    for c in list {
        text += &format!("{} {} -> {}{}\n", c.base, c.from, c.to, if c.packages.len() > 1 { format!(" ({} packages)", c.packages.len()) } else { String::new() });
    }
    // The exact list also has what checkupdates does not name.
    lines("list").map(admin::without_store).filter(|l| !l.split(' ').next().is_some_and(|n| shown.contains(n))).for_each(|l| text += &format!("New package: {l}\n"));
    lines("replaces").filter_map(|l| l.split_once(' ')).for_each(|(old, new)| text += &format!("{old} is removed and replaced by {new}\n"));
    if text.chars().count() > WHOLE { Err("Too many changes to check in one go, so it was not judged.".into()) } else { Ok(text) }
}

/// `name old -> new` lines, one entry per package they are built from. Other lines are about this computer and are left out.
pub(crate) fn grouped(details: &[String], base_of: &dyn Fn(&str, &str) -> Option<String>) -> Vec<Change> {
    let mut all: BTreeMap<(String, String, String), Vec<String>> = BTreeMap::new();
    for line in details {
        if let [name, from, "->", to] = line.split_whitespace().collect::<Vec<_>>()[..] {
            all.entry((base_of(name, from).unwrap_or_else(|| name.into()), from.into(), to.into())).or_default().push(name.into());
        }
    }
    all.into_iter().map(|((base, from, to), packages)| Change { base, from, to, packages }).collect()
}

/// The maker's own version: `3:26.3.3-1` is 26.3.3.
pub(crate) fn upstream(version: &str) -> &str {
    let v = version.split_once(':').map_or(version, |(_, v)| v);
    v.rsplit_once('-').map_or(v, |(v, _)| v)
}

pub(crate) fn is_key(base: &str) -> bool {
    PARTS.split_whitespace().any(|p| p.strip_suffix('*').map_or(base == p, |start| base.starts_with(start)))
}

/// Parts whose own version changes, not those that were only built again.
fn key_parts(list: &[Change]) -> Vec<&Change> {
    let mut parts: Vec<&Change> = list.iter().filter(|c| is_key(&c.base) && upstream(&c.from) != upstream(&c.to)).collect();
    parts.dedup_by(|a, b| a.base == b.base);
    parts.truncate(KEY_PARTS);
    parts
}

/// When the last full update that changed something was started. One that was only tried does not count.
fn last_upgrade(log: &str) -> Option<i64> {
    let (mut started, mut done) = (None, None);
    for l in log.lines() {
        if l.contains("starting full system upgrade") {
            started = parse_time(l.trim_start_matches('['));
        } else if l.contains("[ALPM] upgraded ") {
            done = started.or(done);
        }
    }
    done
}

/// (title, address, text) of the news after `since`.
fn news(feed: &str, since: i64) -> Vec<(String, String, String)> {
    let tag = |i: &str, t: &str| part(i, &format!("<{t}>"), &format!("</{t}>")).map(|s| plain_text(&unescape(s)));
    feed.split("<item>")
        .skip(1)
        .filter_map(|i| Some((tag(i, "title")?, tag(i, "link")?, tag(i, "description").unwrap_or_default(), pacman::rfc822(&tag(i, "pubDate")?)?)))
        .filter(|n| n.3 > since)
        .map(|(title, link, text, _)| (title, link, text))
        .collect()
}

// ---- text -----------------------------------------------------------------

fn part<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
    text.split_once(start)?.1.split(end).next()
}

fn unescape(s: &str) -> String {
    [("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#39;", "'"), ("&nbsp;", " "), ("&amp;", "&")].iter().fold(s.to_owned(), |t, (a, b)| t.replace(a, b))
}

/// Text without its markup.
fn plain_text(html: &str) -> String {
    let mut text = String::new();
    for (n, piece) in html.split('<').enumerate() {
        text += if n == 0 { piece } else { piece.split_once('>').map_or("", |(_, t)| t) };
    }
    let lines: Vec<String> = unescape(&text).lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|l| !l.is_empty()).collect();
    lines.join("\n")
}

/// Control characters, and those that are invisible or turn the reading direction.
fn is_hidden(c: char) -> bool {
    c.is_control() && c != '\n' && c != '\t'
        || matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

const RISKY: [&str; 17] = [
    "security", "vulnerab", "cve-", "data loss", "lose", "corrupt", "crash", "freez", "breaking", "removed", "no longer", "renamed", "deprecated", "migrat", "incompatible", "manual", "deletes",
];

/// A line that names something risky, or of a long one the words around each such place.
fn risky_part(line: &str) -> Option<String> {
    // Keeps the length, so that the places are the same in both.
    let low = line.to_ascii_lowercase();
    let mut places: Vec<usize> = RISKY.iter().flat_map(|w| low.match_indices(w).map(|(at, _)| at)).collect();
    places.sort_unstable();
    if line.len() <= 300 {
        return (!places.is_empty()).then(|| line.to_owned());
    }
    let (mut parts, mut end) = (vec![], 0);
    for at in places {
        if at + 60 < end {
            continue;
        }
        let start = line.floor_char_boundary(at.saturating_sub(120)).max(end);
        end = line.floor_char_boundary(at + 180);
        parts.push(&line[start..end]);
    }
    (!parts.is_empty()).then(|| parts.join(" … "))
}

/// What `shorten` itself adds.
const APP_WORDS: [&str; 3] = ["(These notes are long. Parts of them were left out.)", "Lines from all of the notes that may matter most:", "The beginning of the notes:"];

/// Cuts long notes: what names something risky comes first, then the beginning.
fn shorten(notes: &str, limit: usize) -> String {
    let notes = clean(notes, usize::MAX);
    if notes.chars().count() <= limit {
        return notes;
    }
    let risky: Vec<String> = notes.lines().filter_map(risky_part).collect();
    let text = if risky.is_empty() { notes } else { format!("{}\n{}\n\n{}\n{notes}", APP_WORDS[1], risky.join("\n"), APP_WORDS[2]) };
    format!("{}\n{}", APP_WORDS[0], clean(&text, limit))
}

/// Drops hidden characters and cuts after `limit` characters.
pub(crate) fn clean(text: &str, limit: usize) -> String {
    let mut kept = text.trim().chars().filter(|c| !is_hidden(*c));
    let mut short: String = kept.by_ref().take(limit).collect();
    if kept.next().is_some() {
        short.pop();
        short.push('…');
    }
    short
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::new_item;

    #[test]
    fn texts_are_cut_and_cleaned() {
        assert_eq!(clean("  a\u{1b}[31mb\r\n\u{202e}c\u{200b}\u{e0041} ", 50), "a[31mb\nc");
        assert_eq!(clean("äöüß", 4), "äöüß");
        assert_eq!(clean("äöüßx", 4), "äöü…");
        assert_eq!(plain_text("&lt;p>Read <a href=\"x\">this</a> &amp; that</p>\n\n<p>now</p>"), "<p>Read this & that\nnow");
    }

    #[test]
    fn hidden_characters_in_build_files_are_shown_and_long_changes_refused() {
        let mut i = new_item("aur", "x", "x");
        assert!(changed_files(&i).is_err());
        i.meta.insert(CHANGED_FILES.into(), "+echo \u{202e}hi".into());
        assert_eq!(changed_files(&i).unwrap(), "+echo [hidden character 202E]hi");
        // The review's example (a27, blocker 1): "hook" and "hook " are two files. On the last line it was cut off.
        i.meta.insert(CHANGED_FILES.into(), "-hook\n \n+\n+a \t\r\n+x\u{a0}\n+hook ".into());
        assert_eq!(changed_files(&i).unwrap(), "-hook\n \n+\n+a \t[hidden character 000D]\n+x[hidden character 00A0]\n+hook [blanks at the end of this line: 1]");
        let mut m = Material::default();
        m.add("x", &changed_files(&i).unwrap(), usize::MAX);
        assert!(m.text.contains("+hook [blanks at the end of this line: 1]"));
        i.meta.insert(CHANGED_FILES.into(), "x".repeat(WHOLE + 1));
        assert!(changed_files(&i).is_err());
    }

    fn community_package(url: &str, from: &str, to: &str) -> Item {
        let mut i = new_item("aur", "x", "x");
        i.installed = Some(from.into());
        i.target = Some(Candidate { version: to.into(), channel: Channel::Stable, published: None });
        i.meta = [(CHANGED_FILES, "+pkgver=2"), (HOME_PAGE, url)].map(|(k, v)| (k.into(), v.into())).into();
        i
    }

    #[test]
    fn a_community_package_is_read_with_its_makers_versions() {
        let i = as_its_maker(&community_package("https://x.example", "1:0.25.0-1", "1:0.25.2-3"));
        assert_eq!((i.installed.as_deref(), i.target.unwrap().version.as_str()), (Some("0.25.0"), "0.25.2"));
        // Without a repository only the difference is read, and that counts. Without a difference nothing does.
        let (stop, read) = (AtomicBool::new(false), std::cell::Cell::new(0));
        let mut i = community_package("https://x.example/a/b", "0.25.0-1", "0.25.2-1");
        let m = collect(&i, &stop, &|_| read.set(read.get() + 1)).unwrap();
        assert!(m.read && m.text.contains("+pkgver=2") && m.gaps == ["It does not say where its release notes are."] && read.get() == 0, "{}", m.text);
        i.meta.remove(CHANGED_FILES);
        assert!(collect(&i, &stop, &|_| {}).is_err());
    }

    #[test]
    #[ignore = "needs the internet"]
    fn the_log_of_a_community_package_is_found() {
        let m = collect(&community_package("https://github.com/jesseduffield/lazydocker", "0.23.0-1", "0.24.1-1"), &AtomicBool::new(false), &|_| {}).unwrap();
        println!("{}\n{:?}", m.text, m.links);
        assert!(m.read && m.gaps.is_empty() && m.text.contains("+pkgver=2") && m.text.contains("update log") && m.text.contains("Version 0.24.1"));
        assert!(m.links.iter().all(|l| l.starts_with("https://github.com/jesseduffield/lazydocker/")) && !m.links.is_empty());
    }

    #[test]
    fn nothing_private_is_ever_asked_about() {
        let asked = |source: &str, key: &str, feed: &str| {
            let mut i = new_item(source, key, key);
            i.status = Status::Available;
            i.meta.insert(FEED.into(), feed.into());
            is_asked(&i)
        };
        for (source, key, feed) in [
            ("project", "mindbook", ""), ("space", "cargo", ""), ("other", "/home/x/tool", ""), ("tool", "snipt", "none:Our own program."), ("tool", "x", "page:https://x.org"), ("tool", "x", ""), ("npm", "a b", ""),
            ("project", "/home/x/y", "github:a/b"), ("tool", "x", "gitlab:git.work.example/a/b"), ("tool", "x", "git:https://codeberg.org/a/b"),
        ] {
            assert!(!asked(source, key, feed), "{source}:{key}");
        }
        for (source, key, feed) in [
            ("system", "pacman", ""), ("aur", "x", ""), ("npm", "@openai/codex", ""), ("tool", "uv", "github:astral-sh/uv"), ("tool", "claude", "claude"),
            ("tool", "aws", "rst:https://raw.githubusercontent.com/aws/aws-cli/v2/CHANGELOG.rst"),
            ("tool", "x", "gitlab:gitlab.com/a/b/c"), ("tool", "x", "forgejo:codeberg.org/a/b"),
        ] {
            assert!(asked(source, key, feed), "{source}:{key}");
        }
    }

    #[test]
    fn finds_repositories_and_releases() {
        for (address, want) in [
            ("git+https://github.com/openai/codex.git", Some("openai/codex")), ("git@github.com:a/b.git", Some("a/b")), ("https://github.com/a/b/issues", Some("a/b")),
            ("rst:https://raw.githubusercontent.com/aws/aws-cli/v2/CHANGELOG.rst", Some("aws/aws-cli")), ("https://github.com/sponsors/x", None),
            ("https://github.com/a", None), ("https://github.com/a b/c", None), ("https://example.org/a/b", None),
        ] {
            assert_eq!(repo_in(address).as_deref(), want, "{address}");
        }
        let all_tags = |list: &[&str], from: &str, to: &str| -> Vec<String> {
            let all = list.iter().filter_map(|t| release(&serde_json::json!({"tag_name": t, "published_at": "2026-12-01T00:00:00Z"}))).collect();
            between(Rules::Plain, all, Some(from), to).into_iter().map(|r| format!("{}{}", r.prefix, r.version)).collect()
        };
        assert_eq!(all_tags(&["v1.1.0", "v1.2.0", "v1.3.0-beta.1", "v1.0.0", "v1.4.0", "latest"], "1.0.0", "1.2.0"), ["v1.2.0", "v1.1.0"]);
        assert_eq!(all_tags(&["rust-v0.180.0-alpha.2", "rust-v0.179.0", "rust-v0.178.0"], "0.178.0", "0.179.0"), ["rust-v0.179.0"]);
    }

    fn own_of(names: &[&str], main: bool) -> Own {
        Own { names: strings(names), main, rules: Rules::Plain }
    }

    fn known_by(source: &str, key: &str, feed: &str) -> Item {
        let mut i = new_item(source, key, key);
        i.meta.insert(FEED.into(), feed.into());
        i
    }

    #[test]
    fn only_this_program_of_a_repository_counts() {
        for (before, name) in [("v", ""), ("", ""), ("release-v", ""), ("rust-v", "rust"), ("cli-rs-v", "cli-rs"), ("@a/b@", "@a/b"), ("canary.", "canary"), ("my_tool-", "my-tool"), ("dev", "dev")] {
            assert_eq!(part_named(before), name, "{before}");
        }
        let item = known_by;
        // What its top folder says it is.
        let main = |i: &Item, repo: &str, top: Option<&str>| own(i, repo, &|| Ok(top.map(str::to_owned))).main;
        let npm = |key: &str| item("npm", key, "");
        assert!(main(&npm("pnpm"), "pnpm/pnpm", None) && main(&npm("npm"), "npm/cli", Some("npm")) && main(&item("uv", "my_tool", ""), "a/x", Some("my-tool")));
        assert!(main(&item("tool", "x", "github:a/b"), "a/b", None) && main(&item("rustup", "stable", ""), "rust-lang/rust", None));
        // Another program of the repository, or nothing says whose it is (a29, blocker 1).
        assert!(!main(&npm("@a/cli"), "a/b", None) && !main(&npm("@a/cli"), "a/b", Some("b")) && !main(&npm("@a/cli"), "a/cli", Some("b")) && !main(&item("tool", "x", "npm:@a/cli"), "a/b", None));
        // Looked at by hand, and only at that place.
        assert!(main(&item("uv", "piper-tts", ""), "OHF-voice/piper1-gpl", None) && !main(&item("uv", "piper-tts", ""), "a/piper1-gpl", None) && !main(&item("uv", "piper", ""), "OHF-Voice/piper1-gpl", None));
        // Whose tag it is.
        let cli = own(&npm("@a/my-app"), "a/b", &|| Ok(None));
        assert!(["my-app-v", "my_app-v", "@a/my-app@", "my-app@", "my-app/v", "@a/my-app/v", "My-App-"].iter().all(|p| cli.tagged(p)), "{cli:?}");
        assert!(["v", "", "server-v", "@a/server@", "my-app-core-v", "my-app-core@", "@b/my-app@", "@b/my-app-core@", "a-my-app-v", "my-app2-", "app-v", "b-v", "rust-v", "release-v"].iter().all(|p| !cli.tagged(p)), "{cli:?}");
        // Of the main program there is only one way to write a plain one, and nobody could look what the main one is.
        let same = own(&npm("@a/b"), "a/b", &|| Ok(None));
        assert!(same.tagged("v") && same.tagged("") && !same.tagged("release-") && !same.tagged("android-v") && same.has("Changelog "));
        assert!(!own(&npm("@a/b"), "a/b", &|| Err("no answer".into())).main);
        // Only Codex is called "rust", and only at its own place.
        assert!(own(&npm("@openai/codex"), "openai/codex", &|| Ok(None)).tagged("rust-v"));
        assert!(!own(&npm("@openai/codex"), "a/codex", &|| Ok(None)).tagged("rust-v") && !own(&npm("@a/codex"), "openai/codex", &|| Ok(None)).tagged("rust-v"));
        for (tag, want) in [("my-app2-1.2.0", "my-app2- 1.2.0"), ("x86_64-v1.2.0", "x86_64-v 1.2.0"), ("v1.2.0-rc.1", "v 1.2.0-rc.1"), ("1.2.0-2.1", " 1.2.0-2.1"), ("rust-v0.180.0-alpha.2", "rust-v 0.180.0-alpha.2"), ("b13669", "")] {
            assert_eq!(version_at(tag).map_or(String::new(), |at| format!("{} {}", &tag[..at], &tag[at..])), want, "{tag}");
        }
        // What only holds several packages together is no program.
        for (text, python, want) in [(r#"{"name": "x"}"#, false, Some("x")), (r#"{"name": "x-monorepo", "private": true}"#, false, None), ("{}", false, None), ("[project]\nname = \"x\"", true, Some("x")), ("[tool.uv]", true, None)] {
            assert_eq!(program_in(text, python).unwrap().as_deref(), want, "{text}");
        }
        assert!(program_in("<html>", false).is_err() && program_in("<html>", true).is_err());
    }

    #[test]
    fn only_releases_of_this_program_are_read() {
        let npm = |key: &str| known_by("npm", key, "");
        // What GitHub lists on its first page, and what it finds when asked for one tag.
        let found = |i: &Item, repo: &str, page: &[&str], tags: &[&str], top: Option<&str>| {
            let entry = |t: &str| serde_json::json!({"tag_name": t, "published_at": "2026-12-01T00:00:00Z"});
            let ask = |what: &str| match what.strip_prefix("/tags/") {
                Some(t) => tags.contains(&t).then(|| entry(t)),
                None => Some(page.iter().map(|t| entry(t)).collect()),
            };
            let i = Item { installed: Some("1.0.0".into()), ..i.clone() };
            let target = Candidate { version: "1.2.0".into(), channel: Channel::Stable, published: None };
            releases(repo, &i, &target, &ask, &|| Ok(top.map(str::to_owned))).1.into_iter().map(|r| format!("{}{}", r.prefix, r.version)).collect::<Vec<_>>()
        };
        let part = npm("@a/cli");
        assert_eq!(found(&part, "a/b", &["v1.2.0", "cli-v1.2.0", "server-v1.1.0", "cli-v1.1.0"], &[], None), ["cli-v1.2.0", "cli-v1.1.0"]);
        assert!(found(&part, "a/b", &["v1.2.0", "server-v1.2.0"], &["v1.2.0"], None).is_empty());
        assert_eq!(found(&part, "a/cli", &["v1.2.0", "server-v1.2.0", "server-v1.1.0"], &[], None), ["v1.2.0"]);
        // The real one is not on the first page, and a part has the same number.
        assert_eq!(found(&part, "a/cli", &["android-v1.2.0"], &["v1.2.0"], None), ["v1.2.0"]);
        // One name for all releases tells nothing when it is another one. Only for Codex it is known.
        for repo in ["a/cli", "a/b"] {
            assert!(found(&part, repo, &["android-v1.2.0", "android-v1.1.0"], &[], None).is_empty());
            assert!(found(&part, repo, &["rust-v1.2.0", "rust-v1.1.0"], &[], None).is_empty());
        }
        // The review's example (a29): only plain tags, and nothing says that they are this program's.
        assert!(found(&part, "a/b", &["v1.2.0", "v1.1.0"], &["v1.2.0"], None).is_empty());
        assert_eq!(found(&npm("@openai/codex"), "openai/codex", &["rust-v1.2.0", "sdk-v1.2.0", "rust-v1.1.0"], &[], None), ["rust-v1.2.0", "rust-v1.1.0"]);
        // A name that begins alike.
        assert!(found(&npm("my-app"), "a/b", &["my-app-core-v1.2.0", "my-app2-1.2.0"], &["v1.2.0"], None).is_empty());

        // One file for all of them, with the same number for two.
        let file = "# Changelog\n## @a/server@1.2.0\n- Closes a hole in the server\n## @a/cli@1.2.0\n- Colours for the whole list\n### Python 3.12\n- is needed from now on\n## server v1.1.0\n- The server is faster now\n## cli-v1.1.0\n- The list can be sorted\n";
        assert_eq!(logged(file, &own_of(&["@a/cli", "cli"], false), Some("1.0.0"), "1.2.0").unwrap(), ("Version 1.2.0\n- Colours for the whole list\n### Python 3.12\n- is needed from now on\n".into(), "Version 1.1.0\n- The list can be sorted\n".into()));
        // Only the other one has words about this number, or it does not say whose number it is.
        for text in ["## @a/server@1.2.0\n- Closes a hole in the server\n", "## 1.2.0\n- Closes a hole in the server\n", "server 1.2.0\n======\n- Closes a hole in the server\n"] {
            assert_eq!(logged(text, &own_of(&["cli"], false), Some("1.0.0"), "1.2.0"), None, "{text}");
        }
    }

    #[test]
    fn groups_the_system_list_and_picks_what_really_changes() {
        let details = strings(&[
            "vlc 3.0.24-7.1 -> 3.0.24-8.1", "vlc-cli 3.0.24-7.1 -> 3.0.24-8.1", "linux-cachyos 7.3.10-1 -> 7.4.0-1", "linux-cachyos-headers 7.3.10-1 -> 7.4.0-1",
            "mesa 3:26.3.2-3 -> 3:26.3.3-1", "systemd 259-1 -> 259-2", "New settings file: /etc/pacman.conf.pacnew",
        ]);
        let list = grouped(&details, &|n, _| Some(n.split_once("-cli").or(n.split_once("-headers")).map_or(n, |(b, _)| b).to_owned()));
        assert_eq!(list.iter().map(|c| (c.base.as_str(), c.packages.len())).collect::<Vec<_>>(), [("linux-cachyos", 2), ("mesa", 1), ("systemd", 1), ("vlc", 2)]);
        assert_eq!(key_parts(&list).iter().map(|c| (c.base.as_str(), upstream(&c.to))).collect::<Vec<_>>(), [("linux-cachyos", "7.4.0"), ("mesa", "26.3.3")]);
        let many: Vec<String> = PARTS.split_whitespace().map(|p| format!("{} 1-1 -> 2-1", p.trim_end_matches('*'))).collect();
        assert_eq!(key_parts(&grouped(&many, &|_, _| None)).len(), KEY_PARTS);
    }

    #[test]
    fn the_whole_system_list_is_shown_or_nothing_is_judged() {
        let mut i = new_item("system", "pacman", "x");
        i.details = strings(&["mesa 1-1 -> 2-1", "New: extra 1-1", "New settings file: /etc/secret.pacnew"]);
        i.meta = [("list", "extra/mesa 2-1\ncore/extra 1-1\ncore/new 3-1"), ("replaces", "old new")].map(|(k, v)| (k.into(), v.into())).into();
        let text = |i: &Item| whole_list(i, &grouped(&i.details, &|_, _| None));
        assert_eq!(text(&i).unwrap(), "mesa 1-1 -> 2-1\nNew package: extra 1-1\nNew package: new 3-1\nold is removed and replaced by new\n");
        i.details = (0..3000).map(|n| format!("package-{n} 1-1 -> 2-1")).collect();
        assert!(text(&i).unwrap_err().contains("Too many changes"));
    }

    #[test]
    fn long_notes_keep_what_matters() {
        assert_eq!(shorten("Breaking: short", 100), "Breaking: short");
        let long = format!("Start\n{}Settings are no longer kept\n{}The old format was REMOVED", "fine\n".repeat(900), "fine\n".repeat(900));
        let text = shorten(&long, 500);
        assert!(text.contains("left out") && text.contains("no longer kept") && text.contains("REMOVED") && text.contains("Start\nfine"), "{text}");
        assert!(text.chars().count() < 600);
        // The words around it count, also far behind in a long line and more than once.
        let long = format!("{}Saved ü logins are removed on start. {}Old plugins are incompatible.", "fine ü ".repeat(200), "fine ".repeat(200));
        let text = shorten(&long, 1000);
        assert!(text.contains("logins are removed on start") && text.contains("plugins are incompatible"), "{text}");
    }

    #[test]
    fn nothing_is_read_from_a_repository_that_may_be_private() {
        let look = |source: &str, name: &str, repo: Option<&str>, public: bool| {
            let mut m = Material::default();
            public_only(&new_item(source, name, "x"), repo.map(str::to_owned), &|_| public, &mut m).map(|r| (r.is_some(), m.gaps.len()))
        };
        for (source, name) in [("npm", "x"), ("uv", "x"), ("rustup", "stable"), ("tool", "uv"), ("aur", "x")] {
            assert_eq!(look(source, name, Some("a/b"), true), Ok((true, 0)), "{source}");
        }
        assert_eq!(look("npm", "x", Some("a/b"), false), Ok((false, 1)));
        assert_eq!(look("aur", "x", Some("a/b"), false), Ok((false, 1)));
        assert_eq!(look("uv", "x", None, true), Ok((false, 1)));
        assert!(look("tool", "uv", Some("a/b"), false).is_err() && look("tool", "uv", None, true).is_err());
    }

    #[test]
    fn only_hits_about_this_program_and_version_are_read() {
        assert_eq!((series("26.3.3"), series("7.4"), series("7")), ("26.3", "7.4", "7"));
        for (hit, name, version, want) in [
            ("Kernel 7.4 problem with Nvidia - CachyOS Forum", "CachyOS kernel", "7.4", true),
            ("Mesa 26.3.3 Release Notes", "mesa", "26.3.3", true),
            ("codex-cli 0.179.0-alpha.5 fails", "@openai/codex", "0.179.0", true),
            ("Mesa 25.1.0 crashes", "mesa", "26.3.3", false),
            ("At sign - Wikipedia", "@openai/codex", "0.179.0", false),
            ("Some video 26.3.3", "mesa", "26.3.3", false),
            ("Chrome crashes", "Google Chrome", "", true),
        ] {
            assert_eq!(is_about(hit, name, version), want, "{hit}");
        }
    }

    #[test]
    fn news_since_the_last_finished_upgrade() {
        let log = "[2026-12-01T10:00:00+0530] [PACMAN] starting full system upgrade\n[2026-12-01T10:01:00+0530] [ALPM] upgraded mesa (1 -> 2)\n[2026-12-09T10:00:00+0530] [PACMAN] starting full system upgrade\n";
        // The second one was only tried.
        assert_eq!(last_upgrade(log), parse_time("2026-12-01T10:00:00"));
        assert_eq!(last_upgrade(""), None);
        let feed = "<title>Arch</title><item><title>Update to php ≥ 8 &amp; more</title><link>https://archlinux.org/news/php/</link><description>&lt;p&gt;Run &lt;code&gt;x&lt;/code&gt; first.&lt;/p&gt;</description><pubDate>Tue, 08 Dec 2026 15:42:33 +0000</pubDate></item><item><title>Old</title><link>https://archlinux.org/news/old/</link><description></description><pubDate>Sun, 01 Nov 2026 15:42:33 +0000</pubDate></item>";
        let n = news(feed, last_upgrade(log).unwrap());
        assert_eq!(n, [("Update to php ≥ 8 & more".into(), "https://archlinux.org/news/php/".into(), "Run x first.".into())]);
    }

    #[test]
    fn flatpak_notes_come_from_the_apps_own_store() {
        let d = tempfile::tempdir().unwrap();
        let store = |place: &str, notes: &str| {
            let dir = d.path().join(place).join("active");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("appstream.xml"), format!("<component><id>org.x</id><releases><release version=\"2\"><description>{notes}</description></release></releases></component>")).unwrap();
        };
        store("user/appstream/hub/x86_64", "other place");
        store("system/appstream/another/x86_64", "other store");
        store("system/appstream/hub/aarch64", "other computer");
        let mut i = new_item("flatpak", "org.x//stable", "X");
        i.meta = [("ref", "app/org.x/x86_64/stable"), ("origin", "hub")].map(|(k, v)| (k.into(), v.into())).into();
        i.target = Some(Candidate { version: "2".into(), channel: Channel::Stable, published: None });
        assert_eq!(app_notes(&i), None);
        i.meta.insert("repo".into(), d.path().join("system/repo").display().to_string());
        assert_eq!(app_notes(&i), None);
        store("system/appstream/hub/x86_64", "own");
        assert_eq!(app_notes(&i).unwrap().0, "Version 2\nown\n");
    }

    #[test]
    fn reads_flatpak_notes() {
        let store = r#"<component><id>org.x.App</id><releases><release version="2.0" timestamp="1"><description><p>Faster.</p><ul><li>Fixes</li></ul></description></release><release version="1.0"/></releases></component><component><id>org.y</id></component>"#;
        assert_eq!(notes_in(store, "org.x.App", "", "2.0").unwrap(), ("Version 2.0\nFaster.Fixes\n".into(), String::new()));
        assert_eq!((notes_in(store, "org.y", "", "2.0"), notes_in(store, "org.z", "", "2.0")), (None, None));
        let release = |n: u32| format!("<release version=\"{n}\"><description>Notes {n}</description></release>");
        let store = format!("<id>a</id><releases>{}</releases>", (1..9).rev().map(release).collect::<String>());
        let count = |installed: &str| notes_in(&store, "a", installed, "8").map(|(new, before)| new + &before).unwrap().matches("Version").count();
        assert_eq!((count("3"), count("8"), count("build")), (5, 3, 3));
        // The list can be older than the update, or name it without a word about it.
        assert_eq!(notes_in(&store, "a", "3", "9"), None);
        assert_eq!(notes_in(&store.replace("<description>Notes 8</description>", ""), "a", "3", "8"), None);
    }

    #[test]
    fn a_change_file_counts_only_with_words_about_the_new_version() {
        let file = "# Changelog\nAbout this file, since 1.2.0.\n\n## [Unreleased]\n- Later\n\n## [1.3.0] - 2026-12-20\n- Not yet offered\n\n## [1.2.0] - 2026-12-10\n### Fixed\n- Closes a hole in the file reader\n- 1.1.0 files open again\n\n## 1.1.0 (2026-12-01)\n- Faster start on Linux\n\n## v1.0.0\n- First one\n";
        let logged = |file: &str, installed: Option<&str>, target: &str| super::logged(file, &own_of(&["b", "@a/b"], true), installed, target);
        assert_eq!(logged(file, Some("1.0.0"), "1.2.0").unwrap(), ("Version 1.2.0\n### Fixed\n- Closes a hole in the file reader\n- 1.1.0 files open again\n".into(), "Version 1.1.0\n- Faster start on Linux\n".into()));
        assert_eq!(logged(file, Some("1.1.0"), "1.2.0").unwrap().1, "");
        assert_eq!((logged(file, Some("1.0.0"), "1.4.0"), logged("", Some("1.0.0"), "1.2.0"), logged(file, Some("1.0.0"), "1.2.5")), (None, None, None));
        // A test version of the same number is another one, whoever names it so, and so is one that only sorts beside it.
        for near in ["1.2.0-pre", "1.2.0-beta.1", "1.2.0 beta 2", "1.2.0 (Preview)", "1.2.0-foo", "1.2", "1.2.0.1"] {
            assert_eq!(logged(&format!("## {near}\n- Closes a hole in the reader\n"), Some("1.0.0"), "1.2.0"), None, "{near}");
        }
        let python = Own { rules: Rules::Python, ..own_of(&["b"], true) };
        assert!(super::logged("## 1.2\n- Closes a hole in the reader\n", &python, Some("1.0"), "1.2.0").is_some() && super::logged("## 1.2rc1\n- Closes a hole in the reader\n", &python, Some("1.0"), "1.2.0").is_none());
        // Only a number, or a number and an address, tells nothing.
        assert_eq!(logged("## 1.2.0\nhttps://x.org/1.2.0\n## 1.1.0\n- Faster start on Linux\n", Some("1.0.0"), "1.2.0"), None);
        // As aws and npm packages write theirs.
        assert!(logged("Next Release\n============\n\n2.36.0\n======\n\n* api-change: New command for the queue\n\n2.35.0\n======\n* Older thing is here\n", Some("2.35.0"), "2.36.0").unwrap().0.ends_with("New command for the queue\n"));
        for (line, next, want) in [
            ("## [1.2.0] - 2026-12-01", "", "1.2.0"), ("# Version 1.2.0", "", "1.2.0"), ("## v1.2.0 / 2026-12-01", "", "1.2.0"), ("## [1.2.0](https://x.org/v1.1.0-beta.1...v1.2.0) - 2026-12-01", "", "1.2.0"),
            ("## 1.2.0 (December 1st, 2026)", "", "1.2.0"), ("## 1.2.0 – 1 Dec 2026", "", "1.2.0"), ("### **1.2.0** :", "", "1.2.0"), ("1.2.0 (2026-12-01)", "=====", "1.2.0"),
            ("## @a/b@1.2.0", "", "@a/b 1.2.0"), ("## cli 1.2.0", "", "cli 1.2.0"), ("cli-v1.2.0", "=====", "cli-v 1.2.0"),
        ] {
            let h = headline(line, next).unwrap();
            assert!(h.plain && format!("{} {}", h.name, h.version).trim() == want, "{line}: {h:?}");
        }
        // Another one, or nobody can tell. Without a mark it can be a line of the text.
        for line in [
            "## 1.2.0 - beta 2", "## 1.2.0 (beta)", "## Beta: 1.2.0", "## beta 1.2.0", "## 1.2.0 – Release candidate 2", "## 1.2.0 β", "## 1.2.0 [YANKED]", "## 1.2.0 (2026-12-01) beta", "## 1.2.0 (https://x.org/1.2.0)beta", "## 1.2.0 - 2", "## 1.2.0 / 1.3.0",
            "## 1.2.0 build 7", "## 1.2.0 Dashboard", "## Beta release 1.2.0", "## Release candidate for 1.2.0", "## >=1.2.0", "## < 1.2.0", "## Fixed in: 1.2.0", "## Changes since 1.2.0", "## (1.2.0)", "## Beta", "### Node 22.1 is needed now", "v1.2.0 (2026-12-01)", "**1.2.0**",
        ] {
            assert!(headline(line, "").is_some_and(|h| !h.plain), "{line}: {:?}", headline(line, ""));
        }
        for (line, next) in [("- 1.2.0 was bad", ""), ("1.2.0 files can be opened again by all", ""), ("cli 1.2.0", ""), ("## Fixed", ""), ("Release notes", "====="), ("", "")] {
            assert_eq!(headline(line, next), None, "{line}");
        }
        // None of these says anything about 1.2.0, whatever stands above or below.
        for near in ["## 1.2.0 - beta 2", "## Beta: 1.2.0", "## Beta release 1.2.0", "## My server 1.2.0", "# Nightly", "```sh\n# 1.2.0", "1.2.0", "* 1.2.0"] {
            for file in [format!("{near}\n- Closes a hole in the reader\n"), format!("## 1.2.0\nhttps://x.org\n{near}\n- Closes a hole in the reader\n"), format!("## 1.1.0\n- Older thing is here\n{near}\n- Closes a hole in the reader\n")] {
                assert_eq!(logged(&file, Some("1.0.0"), "1.2.0"), None, "{file}");
            }
        }
        // A chapter for each program.
        assert_eq!(logged("# Changelog\n## 1.3.0\n- Not yet offered here\n# Server\n## 1.2.0\n- Closes a hole in the server\n", Some("1.0.0"), "1.2.0"), None);
        assert_eq!(logged("## 1.2.0\nhttps://x.org\n# Server\n- Closes a hole in the server\n", Some("1.0.0"), "1.2.0"), None);
        assert_eq!(logged("## 1.2.0\n- Faster start on Linux\n```sh\n# install\n```\n## 1.1.0\n- Older thing is here\n", Some("1.0.0"), "1.2.0").unwrap().1, "Version 1.1.0\n- Older thing is here\n");
        // But a warning behind the real one is passed on.
        assert_eq!(logged("## 1.2.0\n- Faster start on Linux\n## Breaking changes in 1.2.0\n- Old files are lost\n## 1.0.0\n- First one\n", Some("1.0.0"), "1.2.0").unwrap(), ("Version 1.2.0\n- Faster start on Linux\n".into(), "Breaking changes in 1.2.0\n- Old files are lost\n".into()));
        assert!(says_something("- Fixes a crash on start") && !says_something("**Full Changelog**: https://github.com/a/b/compare/v1...v2") && !says_something("Release v1.2.0"));
        assert_eq!((change_file_in(&["README.md", "news.txt", "CHANGELOG.md"]), change_file_in(&["change log.md", "src"])), (Some("CHANGELOG.md"), None));
    }

    #[test]
    fn what_matters_most_survives_the_cut() {
        let long = format!("Start\n{}Closes CVE-2026-1: a page could read any file\n{}A crash on wake-up is gone\n{}", "fine\n".repeat(2000), "fine\n".repeat(2000), "fine\n".repeat(2000));
        let mut m = Material::default();
        m.log(&(long.clone(), String::new()));
        assert!(m.read && m.text.contains("CVE-2026-1") && m.text.contains("crash on wake-up") && m.text.contains("left out") && m.text.chars().count() < NOTES + 300, "{}", m.text.len());
        // However much the versions before have to say, the new one is heard, and only its words count as read.
        let before = "Closes a security hole with data loss after a crash\n".repeat(2000);
        let mut m = Material::default();
        m.log(&("Version 1.2.0\nThe list has colours now".into(), before.clone()));
        assert!(m.read && m.text.contains("The list has colours now") && m.text.contains("security hole") && m.text.chars().count() < NOTES + 300, "{}", m.text.len());
        for nothing in ["Version 1.2.0".to_owned(), format!("Version 1.2.0\n{}", "https://x.org/a-long-address-about-a-crash \n".repeat(400))] {
            let mut m = Material::default();
            m.log(&(nothing, before.clone()));
            assert!(!m.read);
        }
    }
}
