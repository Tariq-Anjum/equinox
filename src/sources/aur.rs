//! Community packages (AUR). Fixed rules guard who made it, where it comes from and what runs as administrator; what changed in the build is the assistant's to judge.
//! A routine update is built closed off from exactly the build files that were looked at, and installed by this app.
//! For everything else paru shows the build file in a terminal.
use super::*;
use crate::admin;
use crate::engine::{self, LIST_CHANGED};
use crate::util::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::process::Stdio;

/// An installed package that no store of this computer knows.
struct Foreign {
    version: String,
    base: String,
    /// Unix seconds.
    since: i64,
}

type Packages = BTreeMap<String, Foreign>;

fn foreign() -> Result<Packages> {
    let list = run(&[PACMAN, "-Qm"], 20)?.out;
    Ok(list
        .lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(name, version)| {
            let desc = fs::read_to_string(format!("/var/lib/pacman/local/{name}-{version}/desc")).unwrap_or_default();
            let fact = |k: &str| desc.lines().skip_while(|l| *l != k).nth(1);
            let base = fact("%BASE%").unwrap_or(name).to_owned();
            (name.to_owned(), Foreign { version: version.to_owned(), base, since: fact("%INSTALLDATE%").and_then(|d| d.parse().ok()).unwrap_or(0) })
        })
        .collect())
}

pub fn scan(_ctx: &Ctx) -> Result<Vec<Item>> {
    let packages = foreign()?;
    // paru -Qua: exit 1 with no output means nothing to update
    let answer = run(&["paru", "-Qua"], 60)?;
    if answer.code != 0 && !answer.err.trim().is_empty() {
        return Err("The community package list could not be reached.".into());
    }
    let newer: BTreeMap<&str, &str> = answer
        .out
        .lines()
        .filter_map(|l| {
            let (left, new) = l.split_once(" -> ")?;
            Some((left.split_whitespace().next()?, new.split_whitespace().next()?))
        })
        .collect();
    let mut groups: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (name, p) in &packages {
        groups.entry(&p.base).or_default().push(name);
    }
    let (packages, newer, past) = (&packages, &newer, &engine::history());
    // The store is run by volunteers, so only a few at a time.
    let groups: Vec<_> = groups.into_iter().collect();
    let looked_up = crate::assistant::spread(4, &groups, &std::sync::atomic::AtomicBool::new(false), |(base, names)| look_up(base, names, packages, newer, past));
    let mut items: Vec<Item> = looked_up.into_iter().flatten().collect();
    // After the build files were fetched: whatever was changed in between can only look younger.
    let answer = ask_the_store(&packages.keys().map(String::as_str).collect::<Vec<_>>());
    let mut keepers: BTreeMap<String, Keeper> = fs::read_to_string(keepers_file()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let before = keepers.clone();
    for item in &mut items {
        let mut keeper = keepers.remove(key(item));
        by_the_store(item, &answer, &mut keeper);
        keepers.extend(keeper.map(|k| (key(item).to_owned(), k)));
    }
    if keepers != before {
        write_atomic(&keepers_file(), &serde_json::to_string_pretty(&keepers).map_err(|e| e.to_string())?)?;
    }
    Ok(items)
}

fn names_of(item: &Item) -> Vec<&str> {
    item.meta.get("packages").map(|s| s.split(' ').collect()).unwrap_or_default()
}

/// What the store says about each. Those it does not know, and everything when it cannot be reached, are left out.
fn ask_the_store(names: &[&str]) -> Vec<Value> {
    // It refuses addresses over about 4400 letters.
    names.chunks(50).filter_map(|some| get_json(&store_question(some)).ok()?["results"].as_array().cloned()).flatten().collect()
}

fn store_question(names: &[&str]) -> String {
    let safe = |n: &&str| n.replace('+', "%2B").replace('@', "%40");
    format!("https://aur.archlinux.org/rpc/v5/info?arg%5B%5D={}", names.iter().map(safe).collect::<Vec<_>>().join("&arg%5B%5D="))
}

/// Who looks after a package in the store, as noted at the checks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Keeper {
    who: String,
    /// Somebody else, and the version that was installed when that was first seen.
    next: Option<(String, String)>,
}

fn keepers_file() -> PathBuf {
    engine::state_dir().join("maintainers.json")
}

/// Fills in when it was published, and leaves it to the owner when that is not known or somebody else looks after it now.
/// Only the store's own word counts: the date and the author of a commit can be written by anybody.
fn by_the_store(item: &mut Item, answer: &[Value], keeper: &mut Option<Keeper>) {
    let all = |what: &str| names_of(item).iter().map(|n| Some(&answer.iter().find(|r| r["Name"] == *n)?[what])).collect::<Option<Vec<&Value>>>();
    let published = all("LastModified").and_then(|times| times.into_iter().map(Value::as_i64).collect::<Option<Vec<_>>>()?.into_iter().max());
    let who = all("Maintainer").and_then(|w| w[0].as_str().filter(|_| w.iter().all(|x| *x == w[0])));
    let kept = same_keeper(keeper, who, item.installed.as_deref().unwrap_or(""));
    let Some(target) = &mut item.target else { return };
    target.published = published;
    let why = if published.is_none() { Err("The store did not say how new it is.".into()) } else { kept };
    if let Err(why) = why
        && item.meta.get(ROUTINE).is_some_and(|r| r == "1")
    {
        item.stage = Stage::Decide;
        item.reasons.push(why.clone());
        item.meta.insert(ROUTINE.into(), why);
    }
}

/// Somebody else counts as known only after the owner installed a newer version in spite of the warning.
fn same_keeper(note: &mut Option<Keeper>, now: Option<&str>, installed: &str) -> Result<()> {
    let now = now.filter(|n| !n.is_empty()).ok_or("The store names nobody who looks after it.")?;
    let accepted = |k: &Keeper| k.who == now || k.next.as_ref().is_some_and(|(who, at)| who == now && compare(installed, at).is_gt());
    match note {
        Some(k) if !accepted(k) => {
            if k.next.as_ref().is_none_or(|(who, _)| who != now) {
                k.next = Some((now.into(), installed.into()));
            }
            Err("Somebody else looks after it in the store now.".into())
        }
        _ => {
            *note = Some(Keeper { who: now.into(), next: None });
            Ok(())
        }
    }
}

fn look_up(base: &str, names: &[&str], packages: &Packages, newer: &BTreeMap<&str, &str>, past: &[Transaction]) -> Item {
    let mut item = new_item("aur", base, base);
    item.installed = Some(packages[names[0]].version.clone());
    item.meta.insert("packages".into(), names.join(" "));
    item.details = names.iter().map(|n| format!("{n} {}", packages[*n].version)).collect();
    item.notes_url = Some(format!("https://aur.archlinux.org/pkgbase/{base}"));
    item.stage = Stage::Decide;
    item.risk = Risk::Careful;
    item.actions = vec![Action::Uninstall];
    item.undo = if old_files(names, packages, &|_, _| true).is_some() {
        "The installed version is saved first and can be put back."
    } else {
        "This cannot be undone: the installed version's package file is no longer on this computer."
    }
    .into();
    if let Some(new) = names.iter().find_map(|n| newer.get(n)) {
        item.status = Status::Available;
        item.advice = Advice::YourCall;
        item.target = Some(Candidate { version: (*new).into(), channel: channel_of(new), published: None });
        item.actions.insert(0, Action::Update);
        match judge(&mut item, base, names, packages, past) {
            Ok(()) => {
                item.stage = Stage::Everyday;
                item.meta.insert(ROUTINE.into(), "1".into());
                item.reasons.push("Made by a volunteer, not checked by CachyOS. It comes from the same place as before, with the same install script. What changed in its build files is for the assistant to judge.".into());
            }
            Err(why) => {
                item.reasons.push(
                    "Made by a volunteer, not checked by CachyOS. Bad packages were found there in 2025 and 2026. \
                     The terminal shows the build file: stop if it changed in a way you do not expect."
                        .into(),
                );
                // The last reason is the one a list shows.
                item.reasons.push(why.clone());
                item.meta.insert(ROUTINE.into(), why);
            }
        }
    }
    item
}

// ---- is it routine? -------------------------------------------------------

/// Fills in what changed. `Err`: why the owner has to look at this update, in plain words.
fn judge(item: &mut Item, base: &str, names: &[&str], packages: &Packages, past: &[Transaction]) -> Result<()> {
    let newest_state = |n: &&str| ["-git", "-svn", "-hg", "-bzr", "-cvs", "-darcs", "-nightly"].iter().any(|end| n.ends_with(end));
    if names.iter().any(newest_state) || newest_state(&base) {
        return Err("It is made from whatever its source code is at that moment, not from a finished version.".into());
    }
    let installed = &packages[names[0]];
    if names.iter().any(|n| packages[*n].version != installed.version) {
        return Err("Its parts are installed in different versions.".into());
    }
    let place = Place::fetch(base)?;
    let repo = &place.repo;
    let all = versions(repo)?;
    let head = &all.first().ok_or(NO_FILES)?.0;
    item.meta.insert(NEW_COMMIT.into(), head.clone());
    // Without a description the rules below say what is wrong.
    let says = info(&git(repo, &["show", &format!("{head}:.SRCINFO")]).unwrap_or_default());
    item.meta.extend(about_all(&says, "url").first().map(|url| (HOME_PAGE.to_owned(), url.clone())));
    let (old, certain) = old_commit(&all, &installed.version, noted(past, &item.id, names, packages), &|c| tree(repo, c))?;
    let changes = difference(repo, old, head)?;
    item.meta.insert(CHANGED_FILES.into(), changes.clone());
    if !certain {
        return Err("It is not certain which build files yours was made from.".into());
    }
    can_be_judged(&changes)?;
    let (before, after) = (Files::read(repo, old)?, Files::read(repo, head)?);
    fixed_rules(&before, &after)?;
    let info = after.info;
    let version = version(&info).filter(|v| item.target.as_ref().is_some_and(|t| t.version == *v)).ok_or("The store names another version than its build files do. Check again later.")?;
    if let Some(name) = names.iter().find(|n| !info.contains_key(&((**n).to_owned(), "pkgname".to_owned()))) {
        return Err(format!("{name} is not made from these build files any more."));
    }
    no_first_test_version(&installed.version, &version)?;
    if has_newcomers(repo, old, head)? {
        return Err("Somebody who had not worked on it before changed its build files.".into());
    }
    // Early, so that the owner knows before the build.
    downloads(&info, &after.tree)?;
    scripts(repo, head, &info, names)?;
    can_work_here(&info, names, past, &item.id, &version)?;
    if old_files(names, packages, &holds).is_none() {
        return Err("There is no whole package file of the installed version, so there would be no way back.".into());
    }
    place.open(head)?;
    if !describes_itself(&place.look, &info) {
        return Err("Its build file does not say the same as its description.".into());
    }
    item.meta.insert("repo".into(), repo.display().to_string());
    Ok(())
}

fn can_work_here(info: &Info, names: &[&str], past: &[Transaction], id: &str, version: &str) -> Result<()> {
    if !needs_are_there(info, names) {
        return Err("It needs something that is not installed here.".into());
    }
    failed_before(past, id, version).map_or(Ok(()), |why| Err(format!("{FAILED_BEFORE} {why}").trim_end().into()))
}

/// Whoever has a test version already gets the next one like any other update, as in `policy::assess`.
fn no_first_test_version(installed: &str, version: &str) -> Result<()> {
    let new = channel_of(version);
    if new > channel_of(installed) { Err(format!("This is a test version ({}), and yours is a safer one.", new.label().to_lowercase())) } else { Ok(()) }
}

const FAILED_BEFORE: &str = "This app already tried this version, and that did not work.";

/// Everything that changed in the build files, as text whatever the files say about themselves, or a change could be left out here.
fn difference(repo: &Path, old: &str, new: &str) -> Result<String> {
    git(repo, &["diff", "--no-color", "--no-ext-diff", "--no-textconv", "--no-renames", "--text", old, new])
}

/// The assistant sees all of the difference, or the owner decides.
fn can_be_judged(changes: &str) -> Result<()> {
    // As much as `assistant::notes` takes.
    if changes.len() > 40_000 {
        return Err("Too much changed in its build files to be judged in one go.".into());
    }
    if changes.contains(['\0', '\u{fffd}']) { Err("Something that is not text changed in its build files.".into()) } else { Ok(()) }
}

/// Whether somebody changed it since `old` who had never done so up to then.
fn has_newcomers(repo: &Path, old: &str, head: &str) -> Result<bool> {
    let people = |what: &str| git(repo, &["log", "--format=%ae", what]).map(|t| t.lines().map(str::to_owned).collect::<BTreeSet<_>>());
    Ok(!people(&format!("{old}..{head}"))?.is_subset(&people(old)?))
}

const NO_FILES: &str = "Its build files could not be downloaded.";

/// The copy of a package's build files with their history, for one check at a time.
struct Place {
    repo: PathBuf,
    /// Thrown away afterwards.
    look: PathBuf,
    _turn: File,
}

impl Place {
    fn fetch(base: &str) -> Result<Self> {
        if base.starts_with(['.', '-']) || !is_plain(base) {
            return Err("It has a name this app does not handle.".into());
        }
        let dir = engine::data_dir().join("aur");
        let turn = fs::create_dir_all(&dir).and_then(|()| File::create(dir.join(format!("{base}.lock")))).map_err(|e| e.to_string())?;
        turn.lock().map_err(|e| e.to_string())?;
        let place = Place { repo: dir.join(format!("{base}.git")), look: dir.join(format!("{base}.look")), _turn: turn };
        engine::clear(&place.look)?;
        let repo = place.repo.display().to_string();
        // Also repairs one that was cut off.
        git(&dir, &["init", "--quiet", "--bare", "--template=", "--initial-branch=master", &repo])?;
        git(&place.repo, &["fetch", "--quiet", "--no-tags", &format!("https://aur.archlinux.org/{base}.git"), "+HEAD:refs/heads/master"]).map_err(|_| NO_FILES)?;
        Ok(place)
    }

    fn open(&self, commit: &str) -> Result<()> {
        private_dir(&self.look)?;
        open(&self.repo, commit, &self.look)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        drop(engine::clear(&self.look));
    }
}

/// Without the owner's own git settings, because those can start programs.
fn git(dir: &Path, args: &[&str]) -> Result<String> {
    git_bytes(dir, args).map(|out| String::from_utf8_lossy(&out).into_owned())
}

fn git_bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let dir = dir.display().to_string();
    let whole = [&["/usr/bin/env", "GIT_CONFIG_GLOBAL=/dev/null", "/usr/bin/git", "-c", "core.hooksPath=/dev/null", "-C", &dir], args].concat();
    match bytes_on(&whole, 120, Stdio::null()) {
        Ok((0, [out, _])) => Ok(out),
        _ => Err("Its build files could not be read.".into()),
    }
}

/// Every commit with the full version its description names, newest first. `None`: it has no description that can be read.
fn versions(repo: &Path) -> Result<Vec<(String, Option<String>)>> {
    let commits = git(repo, &["rev-list", "--topo-order", "refs/heads/master"])?;
    let commits: Vec<&str> = commits.lines().collect();
    // Every line of every description.
    let said = git(repo, &[&["grep", "--text", "--no-color", "--no-line-number", "-e", ""], &commits[..], &["--", ".SRCINFO"]].concat())?;
    let mut infos: BTreeMap<&str, String> = BTreeMap::new();
    // <commit>:.SRCINFO:	pkgver = 1.2
    for (commit, line) in said.lines().filter_map(|l| l.split_once(":.SRCINFO:")) {
        *infos.entry(commit).or_default() += &format!("{line}\n");
    }
    Ok(commits.into_iter().map(|c| (c.to_owned(), infos.get(c).and_then(|i| version(&info(i))))).collect())
}

/// The commit this app itself made the installed version from. A later installation by somebody else has another date or other packages.
fn noted<'a>(past: &'a [Transaction], id: &str, names: &[&str], packages: &Packages) -> Option<&'a str> {
    let version = &packages[names[0]].version;
    let fits = |t: &&Transaction| t.plan.item == id && t.outcome == Outcome::Done && t.plan.to.as_ref() == Some(version) && recipe(&t.plan).is_some();
    let t = past.iter().find(fits)?;
    let (from, list) = recipe(&t.plan)?;
    let now: BTreeSet<String> = names.iter().map(|n| format!("local/{n} {}", packages[*n].version)).collect();
    let same = list.iter().cloned().collect::<BTreeSet<_>>() == now && names.iter().all(|n| (t.started..=t.finished.unwrap_or(0)).contains(&packages[*n].since));
    same.then_some(&from.commit)
}

/// What a plan builds before it installs, and the packages that come out.
fn recipe(plan: &Plan) -> Option<(&Recipe, &[String])> {
    plan.steps.iter().find_map(|s| if let Step::Admin(Admin::Install { built_from, list, .. }) = s { Some((built_from.as_ref()?, &list[..])) } else { None })
}

/// The commit the installed version was made from, and whether that is certain. Without a note every commit with this version must hold the same files,
/// and none after it may be unreadable. It is the oldest of them, so that nobody who came later counts as known.
fn old_commit<'a>(all: &'a [(String, Option<String>)], version: &str, noted: Option<&str>, tree: &dyn Fn(&str) -> Result<BTreeMap<String, String>>) -> Result<(&'a str, bool)> {
    let has = |(_, v): &(String, Option<String>)| v.as_deref() == Some(version);
    let last = all.iter().rposition(has).ok_or("The build files of the installed version could not be found.")?;
    let (since, oldest) = (&all[..=last], all[last].0.as_str());
    let mut same = since.iter().filter(|c| has(c)).map(|(c, _)| c.as_str());
    if noted.is_some() {
        // One that is gone from the history was another one than those that are left.
        return Ok(same.find(|c| Some(*c) == noted).map_or((oldest, false), |c| (c, true)));
    }
    if since.iter().any(|(_, v)| v.is_none()) {
        return Ok((oldest, false));
    }
    let files = |commit: &str| {
        tree(commit).map(|mut files| {
            files.remove(".SRCINFO");
            files
        })
    };
    let first = files(oldest)?;
    for commit in same {
        if files(commit)? != first {
            return Ok((oldest, false));
        }
    }
    Ok((oldest, true))
}

/// Whether this app got as far as a failure or a built package with this version, but not to the end, and why if that is known.
fn failed_before<'a>(past: &'a [Transaction], id: &str, version: &str) -> Option<&'a str> {
    past.iter().filter(|t| t.plan.item == id && t.plan.to.as_deref() == Some(version) && recipe(&t.plan).is_some()).find_map(|t| {
        let built = t.plan.steps.iter().any(|s| matches!(s, Step::Admin(Admin::Install { files, .. }) if !files.is_empty()));
        match &t.outcome {
            Outcome::Failed(why) => Some(why.as_str()),
            other => (built && *other != Outcome::Done).then_some(""),
        }
    })
}

/// File name -> kind and number of its content.
fn tree(repo: &Path, commit: &str) -> Result<BTreeMap<String, String>> {
    let list = git(repo, &["ls-tree", "-r", "-z", commit])?;
    Ok(list.split('\0').filter_map(|l| l.split_once('\t')).map(|(what, name)| (name.to_owned(), what.to_owned())).collect())
}

/// What the fixed rules look at in one commit.
struct Files {
    tree: BTreeMap<String, String>,
    info: Info,
}

impl Files {
    fn read(repo: &Path, commit: &str) -> Result<Self> {
        Ok(Files { tree: tree(repo, commit)?, info: info(&git(repo, &["show", &format!("{commit}:.SRCINFO")])?) })
    }
}

/// (package or "" for all of them, key) -> values in their order
type Info = BTreeMap<(String, String), Vec<String>>;

/// Reads a `.SRCINFO`.
fn info(text: &str) -> Info {
    let (mut part, mut found) = (String::new(), Info::new());
    for (key, value) in text.lines().map(str::trim).filter(|l| !l.starts_with('#')).filter_map(|l| l.split_once('=')) {
        let (key, value) = (key.trim(), value.trim());
        if key == "pkgname" {
            part = value.into();
        }
        found.entry((part.clone(), key.into())).or_default().push(value.into());
    }
    found
}

fn about_all<'a>(info: &'a Info, key: &str) -> &'a [String] {
    info.get(&(String::new(), key.to_owned())).map_or(&[], Vec::as_slice)
}

/// As pacman writes it: `1:2.3-1`
fn version(info: &Info) -> Option<String> {
    let one = |key: &str| about_all(info, key).first();
    let epoch = one("epoch").filter(|e| *e != "0").map(|e| format!("{e}:")).unwrap_or_default();
    Some(format!("{epoch}{}-{}", one("pkgver")?, one("pkgrel")?))
}

/// `source_x86_64` -> `source`
fn kind(key: &str) -> &str {
    key.split('_').next().unwrap_or(key)
}

/// Who made it, where it comes from and what runs as administrator: no assistant decides about these. The rest of the difference is the assistant's to judge.
fn fixed_rules(old: &Files, new: &Files) -> Result<()> {
    let same = |name: &str| old.tree.get(name) == new.tree.get(name);
    let ordinary = |name: &str| new.tree.get(name).is_some_and(|what| what.starts_with("100"));
    // A description names "hook" and "hook " alike.
    if let Some(name) = new.tree.keys().find(|n| !is_clear(n)) {
        return Err(format!("A name among its build files can be mistaken for another one: {name:?}."));
    }
    same_description(&old.info, &new.info)?;
    let scripts = new.info.iter().filter(|((_, key), _)| key == "install").flat_map(|(_, names)| names);
    if { scripts }.any(|n| !same(n) || !ordinary(n)) || old.tree.keys().chain(new.tree.keys()).any(|n| n.ends_with(".install") && !same(n)) {
        return Err(INSTALL_SCRIPT.into());
    }
    // A link can lead to something that is not in the difference.
    if let Some(name) = new.tree.keys().find(|n| !same(n) && !ordinary(n)) {
        return Err(format!("{name} in its build files is no ordinary file."));
    }
    same_sources(&old.info, &new.info, &new.tree)
}

/// Whether a name looks like itself and like no other: letters, digits and signs everybody knows, and single blanks only in between.
fn is_clear(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c == ' ' || c.is_ascii_graphic()) && name.split(' ').all(|part| !part.is_empty())
}

const INSTALL_SCRIPT: &str = "What it does while it is being installed changed (its install script).";

/// Everything in the description apart from the version, what is only said about it, what it needs and its sources.
fn same_description(old: &Info, new: &Info) -> Result<()> {
    let number = |info: &Info| about_all(info, "pkgver").first().cloned().unwrap_or_default();
    let (from, to) = (number(old), number(new));
    // The old version in there may have become the new one, and nothing else.
    let moved = |at: &(String, String), may: &dyn Fn(&str, &str) -> bool| {
        let (Some(a), Some(b)) = (old.get(at), new.get(at)) else { return false };
        a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a == b || may(a, b))
    };
    let version = |a: &str, b: &str| with_version(a, &from, &to) == b;
    // The name of something provided stays word for word, also when a version is part of it.
    let provided = |a: &str, b: &str| matches!((a.split_once('='), b.split_once('=')), (Some((name, a)), Some((same, b))) if name == same && version(a, b));
    for at in old.keys().chain(new.keys()).filter(|at| old.get(at) != new.get(at)) {
        match kind(&at.1) {
            "epoch" | "pkgver" | "pkgrel" | "pkgdesc" | "url" | "license" | "source" | "depends" | "makedepends" | "checkdepends" | "optdepends" => {}
            sums if sums.ends_with("sums") => {}
            "provides" if moved(at, &provided) => {}
            "noextract" if moved(at, &version) => {}
            "install" => return Err(INSTALL_SCRIPT.into()),
            _ => return Err(format!("Something in its description changed that is always your decision: {}.", at.1)),
        }
    }
    Ok(())
}

/// `text` with `to` wherever `from` stands as a whole: the 1.2 in `x=1.2` and `x-1.2.zip`, not in `x=1.2.3`, `x=11.2` or `lib1.2`.
fn with_version(text: &str, from: &str, to: &str) -> String {
    let (mut out, mut done) = (String::new(), 0);
    for (at, _) in text.match_indices(from).filter(|_| !from.is_empty()) {
        let mut after = text[at + from.len()..].chars();
        let part = |c: char| c.is_alphanumeric() || c == '.';
        let goes_on = match after.next() {
            Some('.') => after.next().is_some_and(|c| c.is_ascii_digit()),
            c => c.is_some_and(char::is_alphanumeric),
        };
        if !goes_on && !text[..at].ends_with(part) {
            out += &text[done..at];
            out += to;
            done = at + from.len();
        }
    }
    out + &text[done..]
}

/// `name::https://a.example/b` -> `https://a.example/b`, without what a server never sees.
fn address(source: &str) -> &str {
    let place = source.split_once("::").map_or(source, |(_, place)| place);
    place.split('#').next().unwrap_or(place)
}

/// Scheme, host and the first two parts of the path: on the usual hosts the owner and the name of a repository. `None`: it does not say plainly where it leads.
fn origin(address: &str) -> Option<Vec<&str>> {
    let odd = |part: &str| ["", ".", ".."].contains(&part.to_lowercase().replace("%2e", ".").as_str());
    let plain = address.starts_with("https://") && !address.split('/').skip(2).any(odd);
    plain.then(|| address.split('/').take(5).collect())
}

/// As many sources in the same order, from the same places, all of them safe to check.
fn same_sources(old: &Info, new: &Info, files: &BTreeMap<String, String>) -> Result<()> {
    const ELSEWHERE: &str = "It downloads from another place than before.";
    let sources = |info: &Info| info.iter().filter(|((_, key), _)| kind(key) == "source").map(|(at, all)| (at.clone(), all.clone())).collect::<Vec<_>>();
    let known: Vec<_> = sources(old).into_iter().flat_map(|((_, key), all)| all.into_iter().enumerate().map(move |(n, s)| (s, sums_of(old, &key, n)))).collect();
    // A list that only one side has is a change as well.
    for ((part, key), _) in sources(old).into_iter().chain(sources(new)) {
        let (a, b) = (about_all(old, &key), about_all(new, &key));
        // Sources and checksums are always about all packages.
        if !part.is_empty() || a.len() != b.len() {
            return Err(ELSEWHERE.into());
        }
        for (n, (a, b)) in a.iter().zip(b).enumerate() {
            let sums = sums_of(new, &key, n);
            let own = files.contains_key(b);
            if !own && origin(address(b)).is_none() {
                return Err("Not all of its sources are finished files from a protected address.".into());
            }
            if a != b && (own || origin(address(a)) != origin(address(b))) {
                return Err(ELSEWHERE.into());
            }
            let name = b.split_once("::").map_or(address(b), |(name, _)| name);
            if [".sig", ".asc", ".sign"].iter().any(|end| name.ends_with(end)) {
                return Err("It checks a signature of its maker, and this app does not know the right key.".into());
            }
            if strong(&sums).is_empty() {
                return Err("Not all of its downloads are checked with a safe checksum.".into());
            }
            if !own && known.iter().any(|(s, before)| address(s) == address(b) && *before != sums) {
                return Err("A file it downloads changed although its address is the same.".into());
            }
        }
    }
    Ok(())
}

/// The checksums nobody can forge, out of one of each kind in `SUMS`: the program that makes it, and what it has to say.
fn strong(sums: &[Option<String>; 8]) -> Vec<(&'static str, &str)> {
    const PROGRAMS: [(&str, &str, usize); 3] = [("sha256sums", "/usr/bin/sha256sum", 64), ("sha512sums", "/usr/bin/sha512sum", 128), ("b2sums", "/usr/bin/b2sum", 128)];
    let found = |how: &str, long: usize| SUMS.iter().zip(sums).find(|(h, _)| **h == how)?.1.as_deref().filter(|s| s.len() == long && is_hex(s));
    PROGRAMS.iter().filter_map(|(how, program, long)| Some((*program, found(how, *long)?))).collect()
}

const SUMS: [&str; 8] = ["cksums", "md5sums", "sha1sums", "sha224sums", "sha256sums", "sha384sums", "sha512sums", "b2sums"];

/// One of each kind in `SUMS` for the source at `n` of the list `key`.
fn sums_of(info: &Info, key: &str, n: usize) -> [Option<String>; 8] {
    SUMS.map(|how| about_all(info, &key.replacen("source", how, 1)).get(n).cloned())
}

fn is_hex(s: &str) -> bool {
    s.chars().all(|c| c.is_ascii_hexdigit())
}

/// `source_x86_64` -> `source`, but only for the kind of computer this is.
fn here(key: &str) -> &str {
    key.strip_suffix(std::env::consts::ARCH).and_then(|k| k.strip_suffix('_')).unwrap_or(key)
}

/// Everything the build and the packages `names` need is installed.
fn needs_are_there(info: &Info, names: &[&str]) -> bool {
    let wanted = |((part, key), _): &(&(String, String), &Vec<String>)| {
        let plain = here(key);
        (part.is_empty() || names.contains(&part.as_str())) && ["depends", "makedepends", "checkdepends"].contains(&plain)
    };
    let needs: Vec<&str> = info.iter().filter(wanted).flat_map(|(_, v)| v).map(String::as_str).filter(|v| !v.is_empty()).collect();
    needs.is_empty() || run(&[&[PACMAN, "-T", "--"], &needs[..]].concat(), 20).is_ok_and(|r| r.code == 0)
}

// ---- the closed-off build -------------------------------------------------

/// Only the owner can enter it, and it was not there before.
fn private_dir(dir: &Path) -> Result<()> {
    fs::DirBuilder::new().mode(0o700).create(dir).map_err(|e| format!("Could not make {}: {e}", dir.display()))
}

/// Puts the files of one commit into `dir`, without their history, with everything the build needs beside them.
fn open(repo: &Path, commit: &str, dir: &Path) -> Result<()> {
    for d in ["build", "tmp", "out"] {
        private_dir(&dir.join(d))?;
    }
    let [from, files] = [repo, &dir.join("files")].map(|p| p.display().to_string());
    // Not as a local copy: this way git works out the number of everything it takes over.
    git(dir, &["clone", "--quiet", "--no-local", "--no-checkout", "--template=", "--", &from, &files])?;
    git(&dir.join("files"), &["checkout", "--quiet", "--detach", commit])?;
    engine::clear(&dir.join("files/.git"))
}

const IN_THE_BACKGROUND: [&str; 7] = ["/usr/bin/nice", "-n", "19", "/usr/bin/ionice", "-c", "3", "/usr/bin/bwrap"];

/// The build sees the system and its own folder, but no home folder, no internet and nothing else that is running, and nothing it starts outlives it.
/// The build files cannot be changed from inside.
fn closed_off(dir: &Path, argv: &[&str]) -> Vec<String> {
    let own = |d: &str| dir.join(d).display().to_string();
    let mut full = strings(&[&IN_THE_BACKGROUND[..], &CLOSED_OFF].concat());
    full.extend(strings(&[
        "--ro-bind", "/var/lib/pacman", "/var/lib/pacman", "--ro-bind", &own("files"), "/files", "--bind", &own("build"), "/build", "--bind", &own("tmp"), "/tmp", "--bind", &own("out"), "/out",
        // Only there once everything in it was compared. A build may change its own copy, for example make a program in it ready to run.
        "--bind-try", &own("got"), "/sources",
    ]));
    // As a package this app can use as a way back later, whatever the computer's own settings say.
    for (k, v) in [("HOME", "/build"), ("PATH", "/usr/bin"), ("LANG", "C.UTF-8"), ("BUILDDIR", "/build"), ("SRCDEST", "/sources"), ("PKGDEST", "/out"), ("PKGEXT", ".pkg.tar.zst")] {
        full.extend(strings(&["--setenv", k, v]));
    }
    full.extend(strings(&["--chdir", "/files", "--"]));
    full.extend(strings(argv));
    full
}

/// Whether the build file in `dir` says the same as the description that was judged.
fn describes_itself(dir: &Path, judged: &Info) -> bool {
    let argv = closed_off(dir, &["/usr/bin/makepkg", "--printsrcinfo"]);
    run_ok(&argv.iter().map(String::as_str).collect::<Vec<_>>(), 60).is_ok_and(|said| info(&said) == *judged)
}

/// Loads one file into the folder `to`. Nothing of the package runs here: there is only curl, the internet and that folder.
fn loader(to: &Path, name: &str, address: &str) -> Vec<String> {
    let mut full = strings(&[&IN_THE_BACKGROUND[..], &CLOSED_OFF].concat());
    full.extend(strings(&["--share-net", "--ro-bind-try", "/run/systemd/resolve", "/run/systemd/resolve", "--bind", &to.display().to_string(), "/got", "--chdir", "/got", "--"]));
    // As makepkg does it, but never without protection, and not for ever when nothing comes any more.
    full.extend(strings(&["/usr/bin/curl", "-qgfsSL", "-b", "", "--proto", "=https", "--proto-redir", "=https", "--retry", "3", "--retry-delay", "3", "--connect-timeout", "30", "--speed-limit", "1", "--speed-time", "120"]));
    full.extend(strings(&["-o", &format!("/got/{name}"), "--", address]));
    full
}

/// File name -> address and checksums.
type Downloads<'a> = BTreeMap<&'a str, (&'a str, [Option<String>; 8])>;

/// What has to be downloaded for a build on this computer, under the names makepkg looks for. `files`: what the package brings itself.
fn downloads<'a>(info: &'a Info, files: &BTreeMap<String, String>) -> Result<Downloads<'a>> {
    let mut all = Downloads::new();
    for key in info.keys().map(|(_, key)| key).filter(|key| here(key) == "source").collect::<BTreeSet<_>>() {
        for (n, source) in about_all(info, key).iter().enumerate().filter(|(_, s)| !files.contains_key(*s)) {
            let name = source.split_once("::").map_or_else(|| source.rsplit('/').next().unwrap_or(""), |(name, _)| name);
            let taken = files.contains_key(name) || all.insert(name, (address(source), sums_of(info, key, n))).is_some();
            if taken || !is_clear(name) || name.contains('/') || [".", ".."].contains(&name) {
                return Err(format!("A file it downloads has a name this app does not handle: {name:?}."));
            }
        }
    }
    Ok(all)
}

/// Downloads into an empty folder and compares. After that the build finds the files there.
fn download(all: &Downloads, dir: &Path, show: &mut dyn FnMut(&[String]) -> Result<()>) -> Result<()> {
    let got = dir.join("got");
    private_dir(&got)?;
    for (name, (address, _)) in all {
        show(&loader(&got, name, address)).map_err(|_| format!("{name} could not be downloaded, so the installed version stays."))?;
    }
    as_announced(all, &got)
}

/// Exactly the announced files, each an ordinary one with every strong checksum it was announced with.
fn as_announced(all: &Downloads, got: &Path) -> Result<()> {
    let there = fs::read_dir(got).map_err(|e| e.to_string())?.map(|e| e.map(|e| e.file_name())).collect::<std::io::Result<Vec<_>>>().map_err(|e| e.to_string())?;
    if let Some(more) = there.iter().find(|n| !n.to_str().is_some_and(|n| all.contains_key(n))) {
        return Err(format!("Something was downloaded that was not announced, so nothing was built: {more:?}."));
    }
    for (name, (_, sums)) in all {
        let wanted = strong(sums);
        let right = |file: File| wanted.iter().all(|(program, sum)| sum_of(program, &file).is_some_and(|s| s.eq_ignore_ascii_case(sum)));
        if wanted.is_empty() || !ordinary(&got.join(name)).is_some_and(right) {
            return Err(format!("{name} is not the file that was announced, so nothing was built."));
        }
    }
    Ok(())
}

/// Package -> the script it runs as administrator while it is installed, as it stands in the build files.
type Scripts = BTreeMap<String, Option<Vec<u8>>>;

fn scripts(repo: &Path, commit: &str, info: &Info, names: &[&str]) -> Result<Scripts> {
    let script = |name: &str| {
        let own = info.get(&(name.to_owned(), "install".to_owned())).map_or_else(|| about_all(info, "install"), Vec::as_slice);
        let Some(file) = own.last().filter(|f| !f.is_empty()) else { return Ok(None) };
        // An empty one could not be told from a link.
        let text = git_bytes(repo, &["cat-file", "blob", &format!("{commit}:{file}")])?;
        if text.is_empty() { Err("Its install script is empty.".to_owned()) } else { Ok(Some(text)) }
    };
    names.iter().map(|n| Ok(((*n).to_owned(), script(n)?))).collect()
}

pub struct Built {
    /// With their SHA-256.
    pub files: Vec<(PathBuf, String)>,
    /// Built along, but not installed.
    pub others: Vec<String>,
}

/// Builds the packages in `list` in the empty folder `dir`. `show` runs a command and shows what it says.
pub fn build(from: &Recipe, list: &[String], dir: &Path, show: &mut dyn FnMut(&[String]) -> Result<()>) -> Result<Built> {
    open(&from.repo, &from.commit, dir)?;
    // The system may have been updated since the check.
    let info = info(&git(&from.repo, &["show", &format!("{}:.SRCINFO", from.commit)])?);
    let names: Vec<&str> = list.iter().map(|l| name_in(l)).collect();
    if !needs_are_there(&info, &names) || !describes_itself(dir, &info) {
        return Err(LIST_CHANGED.into());
    }
    let judged = scripts(&from.repo, &from.commit, &info, &names)?;
    download(&downloads(&info, &tree(&from.repo, &from.commit)?)?, dir, show)?;
    show(&closed_off(dir, &["/usr/bin/makepkg", "--noprogressbar", "--nocolor"])).map_err(|_| NOT_BUILT)?;
    collect(&dir.join("out"), list, &judged)
}

const NOT_BUILT: &str = "It could not be built, so the installed version stays. While it is built it gets no internet; if it needs that, only you can update it, in a terminal.";

/// `local/jq 1.8-1` -> `jq`
pub fn name_in(listed: &str) -> &str {
    admin::without_store(listed).split(' ').next().unwrap_or("")
}

/// The built files that hold exactly the packages in `list` with exactly the install scripts that were `judged`. What counts is what each file says inside.
fn collect(out: &Path, list: &[String], judged: &Scripts) -> Result<Built> {
    let (mut found, mut others) = (BTreeMap::new(), vec![]);
    for entry in fs::read_dir(out).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let Some(Facts { package, sum, script }) = facts(&path).filter(|_| is_plain(&name)) else {
            others.push(name);
            continue;
        };
        let package = format!("local/{package}");
        if !list.contains(&package) {
            others.push(name);
        } else if judged.get(name_in(&package)) != Some(&script) {
            return Err("What it would do while it is being installed (its install script) is not what was looked at, so nothing was installed.".into());
        } else if found.insert(package, (path, sum)).is_some() {
            return Err("The same package was built twice, so nothing was installed.".into());
        }
    }
    let files: Option<Vec<_>> = list.iter().map(|p| found.remove(p)).collect();
    match files {
        Some(files) => Ok(Built { files, others }),
        None => Err(format!("What was built is not what was announced, so nothing was installed. Built: {}.", others.join(", "))),
    }
}

/// An opened file, if it is an ordinary one: no links, and no waiting for something that is no file.
fn ordinary(path: &Path) -> Option<File> {
    const NOFOLLOW_NONBLOCK: i32 = 0o400_000 | 0o4000;
    OpenOptions::new().read(true).custom_flags(NOFOLLOW_NONBLOCK).open(path).ok().filter(|f| f.metadata().is_ok_and(|m| m.is_file()))
}

/// What a program says about a file it reads from the beginning.
fn about(argv: &[&str], mut file: &File) -> Option<Vec<u8>> {
    file.seek(SeekFrom::Start(0)).ok()?;
    let (code, [out, _]) = bytes_on(argv, 600, file.try_clone().ok()?.into()).ok()?;
    (code == 0).then_some(out)
}

fn sum_of(program: &str, file: &File) -> Option<String> {
    let said = String::from_utf8(about(&[program], file)?).ok()?;
    said.split_whitespace().next().filter(|s| s.len() >= 64 && is_hex(s)).map(str::to_owned)
}

/// What a package file says about itself.
struct Facts {
    /// `name version`
    package: String,
    /// SHA-256 of the whole file.
    sum: String,
    /// What it runs as administrator while it is installed.
    script: Option<Vec<u8>>,
}

/// In a language that knows every sign a file name can have; otherwise reading ends with a complaint.
const BSDTAR: [&str; 3] = ["/usr/bin/env", "LC_ALL=C.UTF-8", "/usr/bin/bsdtar"];
const LIST: [&str; 5] = [BSDTAR[0], BSDTAR[1], BSDTAR[2], "-tf", "-"];

/// All from the same opened file. `None`: it is not a package, or not a whole one.
fn facts(path: &Path) -> Option<Facts> {
    let file = ordinary(path)?;
    if !is_whole_kind(&String::from_utf8_lossy(&about(&[&BSDTAR[..], &["-tvvqf", "-", ".PKGINFO"]].concat(), &file)?)) {
        return None;
    }
    let sum = sum_of("/usr/bin/sha256sum", &file)?;
    let part = |name: &str| about(&[&BSDTAR[..], &["-xqOf", "-", name]].concat(), &file);
    let inside = String::from_utf8(part(".PKGINFO")?).ok()?;
    let there = String::from_utf8(about(&LIST, &file)?).ok()?;
    // One that was compressed in pieces can end between two of them, so its own list of what is in it counts too.
    let paths: BTreeSet<&str> = there.lines().map(plain_path).collect();
    if !listed_inside(part(".MTREE")?)?.lines().all(|l| paths.contains(plain_path(l))) {
        return None;
    }
    let scripts: Vec<&str> = there.lines().filter(|t| plain_path(t).split('/').next() == Some(".INSTALL")).collect();
    let script = match scripts[..] {
        [] => None,
        [".INSTALL"] => Some(part(".INSTALL")?),
        // Two of them, or something that is no file: nobody knows which one would run.
        _ => return None,
    };
    let one = |key: &str| {
        let mut values = inside.lines().filter_map(|l| l.split_once(" = ")).filter(|(k, _)| *k == key).map(|(_, v)| v);
        values.next().filter(|_| values.next().is_none())
    };
    Some(Facts { package: format!("{} {}", one("pkgname")?, one("pkgver")?), sum, script })
}

/// By the last line of `bsdtar -tvv`. zst, xz, gz: in these a cut is noticed, and one that is not compressed can end between two files.
/// tar: other kinds can take what is in them from somewhere else at the moment they are read.
fn is_whole_kind(said: &str) -> bool {
    let kind = said.lines().last().and_then(|l| l.strip_prefix("Archive Format: ")?.split_once(",  Compression: "));
    kind.is_some_and(|(format, how)| ["tar", "pax"].iter().any(|f| format.contains(f)) && ["zstd", "xz", "gzip"].contains(&how))
}

/// `./usr/bin/` -> `usr/bin`
fn plain_path(path: &str) -> &str {
    path.trim_start_matches("./").trim_matches('/')
}

/// The names in the list every package brings along (`.MTREE`), written like those of the package itself.
fn listed_inside(list: Vec<u8>) -> Option<String> {
    let (from, mut to) = std::io::pipe().ok()?;
    // Not waited for: it ends when everything is read or nobody reads any more.
    std::thread::spawn(move || to.write_all(&list));
    run_on(&LIST, 600, from.into()).ok().filter(|r| r.code == 0 && !r.out.is_empty()).map(|r| r.out)
}

/// Where a file has a say over what runs as administrator just by lying there, by the beginning of its path. Without `/` in front: below each of `ROOTS`.
/// One that ends without `/` stands for everything that begins so: `systemd/system` is also `system-sleep` and `system-generators`.
const POWERFUL: [&str; 35] = [
    "libalpm/hooks/", "pacman.d/hooks/", "systemd/system", "sudoers", "sudo.conf/", "sudo/", "polkit-1/rules.d/", "polkit-1/actions/", "udev/rules.d/", "udev/hwdb.d/", "dbus-1/system",
    "sysusers.d/", "tmpfiles.d/", "modules/", "modprobe.d/", "modules-load.d/", "dkms/", "/usr/src/", "ld.so.", "profile.d/", "cron.", "crontab/", "anacrontab/", "/var/spool/cron/",
    "pam.d/", "security/", "NetworkManager/dispatcher.d/", "kernel/install.d/", "initcpio/", "dracut/modules.d/", "binfmt.d/", "sysctl.d/", "logrotate.d/", "acpi/", "/root/",
];
const ROOTS: [&str; 8] = ["etc/", "usr/lib/", "usr/share/", "usr/local/lib/", "usr/local/share/", "usr/local/etc/", "run/", "var/lib/"];

/// Whether a file is in one of these places, or is itself such a place or a folder above one: a link there leads all of it elsewhere.
fn is_powerful(path: &str) -> bool {
    let path = format!("{path}/");
    let below = |place: &str, path: &str| path.starts_with(place) || place.starts_with(path);
    POWERFUL.iter().any(|place| match place.strip_prefix('/') {
        Some(place) => below(place, &path),
        None => ROOTS.iter().any(|root| path.strip_prefix(root).is_some_and(|rest| below(place, rest))),
    })
}

/// One file in a package, as pacman would unpack it.
struct Entry {
    path: String,
    /// As tar writes it: 2 is a link, 5 a folder.
    kind: u8,
    mode: u64,
    owner: u64,
    group: u64,
    /// Its special capabilities, as they are written down.
    capability: Option<Vec<u8>>,
    /// Where a link leads.
    link: String,
}

/// The parts of a path, however it is written.
fn parts_of(path: &str) -> Vec<&str> {
    path.split('/').filter(|p| !["", "."].contains(p)).collect()
}

/// Everything in a package that works as administrator: path and why, with the account and the group it belongs to. `None`: it cannot be read.
/// Its own list (`.MTREE`) knows nothing about capabilities. bsdtar reads with the same library as pacman and writes down plainly what it understood.
fn powers(mut package: &File) -> Option<BTreeSet<(String, String)>> {
    package.seek(SeekFrom::Start(0)).ok()?;
    let (said, end) = socket().ok()?;
    let mut cmd = without_rights("/usr/bin/timeout");
    cmd.args(["-k", "5", "600"]).args(BSDTAR).args(["--format=pax", "-cf", "-", "@-"]);
    let child = cmd.stdin(package.try_clone().ok()?).stdout(end).stderr(Stdio::null()).spawn();
    drop(cmd); // closes our copy, so reading ends with the program
    let all = entries(said);
    if !child.ok()?.wait().ok()?.success() {
        return None;
    }
    let (all, mut found, mut before) = (all?, BTreeSet::new(), BTreeMap::new());
    for e in &all {
        let parts = parts_of(&e.path);
        // A hard link is the file it leads to. If it says something else about itself, nobody knows what will be there.
        let itself = (e.mode, e.owner, e.group, &e.capability);
        if e.kind == b'1' && before.get(&parts_of(&e.link)) != Some(&itself) {
            return None;
        }
        before.insert(parts.clone(), itself);
        if parts.contains(&"..") {
            return None;
        }
        // The old names of these folders lead to the same place.
        let path = match parts[..] {
            ["lib" | "lib64", ref rest @ ..] | ["usr", "lib64", ref rest @ ..] => [&["usr", "lib"], rest].concat(),
            // The source of a kernel module counts as one thing, whatever files are in it. The `/` at the end tells it from a file or link of that name.
            ["usr", "src", module, _, ..] => vec!["usr", "src", module, ""],
            _ => parts,
        }
        .join("/");
        let mut add = |why: &str| found.extend([(path.clone(), format!("{why} {}:{}", e.owner, e.group))]);
        if is_powerful(&path) {
            if e.kind != b'5' {
                add("place");
            }
            if e.owner != 0 || e.mode & 0o002 != 0 && e.kind != b'2' {
                add("others may change it");
            }
        }
        if e.kind != b'5' {
            [(0o4000, "setuid"), (0o2000, "setgid")].iter().filter(|(bit, _)| e.mode & bit != 0).for_each(|(_, why)| add(why));
        }
        if let Some(c) = &e.capability {
            add(&format!("{c:?}"));
        }
    }
    Some(found)
}

/// Reads what bsdtar writes: before each file its header, and before that, if there is more to say, a list of `length key=value` lines.
fn entries(from: impl Read) -> Option<Vec<Entry>> {
    let mut from = std::io::BufReader::new(from);
    let (mut all, mut more) = (vec![], BTreeMap::<String, Vec<u8>>::new());
    loop {
        let mut head = [0; 512];
        from.read_exact(&mut head).ok()?;
        if head == [0; 512] {
            // The rest is empty too. Whoever stops listening early makes bsdtar fail.
            return std::io::copy(&mut from, &mut std::io::sink()).ok().map(|_| all);
        }
        let text = |at: std::ops::Range<usize>| head[at].split(|b| *b == 0).next().map(|t| String::from_utf8_lossy(t).trim().to_owned()).unwrap_or_default();
        let number = |at, name: &str| match more.get(name) {
            Some(n) => std::str::from_utf8(n).ok()?.parse().ok(),
            None => u64::from_str_radix(&text(at), 8).ok(),
        };
        let (size, kind) = (number(124..136, "size")?, head[156]);
        let mut inside = from.by_ref().take(size.next_multiple_of(512));
        if kind == b'x' {
            let mut list = vec![];
            inside.take(16 << 20).read_to_end(&mut list).ok().filter(|n| *n as u64 == size.next_multiple_of(512))?;
            more = records(list.get(..size as usize)?)?;
            continue;
        }
        // A file with holes goes by a stand-in name, and its own is written beside it.
        let name = more.get("GNU.sparse.name").or(more.get("path")).map_or_else(|| [text(345..500), text(0..100)].join("/"), |p| String::from_utf8_lossy(p).into_owned());
        let link = more.get("linkpath").map_or_else(|| text(157..257), |l| String::from_utf8_lossy(l).into_owned());
        if !(b'0'..=b'7').contains(&kind) {
            return None;
        }
        all.push(Entry { path: name, kind, mode: number(100..108, "")?, owner: number(108..116, "uid")?, group: number(116..124, "gid")?, capability: more.get("SCHILY.xattr.security.capability").cloned(), link });
        if std::io::copy(&mut inside, &mut std::io::sink()).ok()? != size.next_multiple_of(512) {
            return None;
        }
        more.clear();
    }
}

/// `30 path=usr/bin/x` and a line end: the length is that of the whole line, because a value can have any sign in it.
fn records(mut list: &[u8]) -> Option<BTreeMap<String, Vec<u8>>> {
    let mut all = BTreeMap::new();
    while !list.is_empty() {
        let blank = list.iter().position(|b| *b == b' ')?;
        let line = list.get(..std::str::from_utf8(&list[..blank]).ok()?.parse().ok()?)?;
        let (key, value) = line.get(blank + 1..)?.strip_suffix(b"\n")?.split_at_checked(line[blank + 1..].iter().position(|b| *b == b'=')?)?;
        all.insert(String::from_utf8_lossy(key).into_owned(), value[1..].to_vec());
        list = &list[line.len()..];
    }
    Some(all)
}

/// Whether finished packages have nothing that works as administrator and was not in the saved files of the installed version `from`.
/// Other content of what was there before is not looked at here: the difference of the build files is.
pub fn no_new_powers(old: &[PathBuf], from: &str, new: &[(PathBuf, String)], to: &str) -> Result<()> {
    let old = old.iter().map(|f| powers(&ordinary(f)?)).collect::<Option<Vec<_>>>();
    // The very file that will be installed.
    let same = |f: &File, sum: &String| sum_of("/usr/bin/sha256sum", f).as_ref() == Some(sum);
    let new = new.iter().map(|(f, sum)| ordinary(f).filter(|f| same(f, sum)).and_then(|f| powers(&f))).collect::<Option<Vec<_>>>();
    let (Some(old), Some(new)) = (old, new) else {
        return Err("What in it works as administrator could not be read, so nothing was installed and you decide.".into());
    };
    let [old, new] = [old, new].map(|p| p.into_iter().flatten().collect::<BTreeSet<_>>());
    let [from, to] = [from, to].map(crate::assistant::upstream);
    // The folder of a kernel module's source has the version in its name. Only there may it move, and only if the old folder goes.
    let goes = |path: &str| !new.iter().any(|(p, _)| p == path);
    let module = |path: &str| Some(format!("usr/src/{}-{to}/", path.strip_prefix("usr/src/")?.strip_suffix('/')?.strip_suffix(from)?.strip_suffix('-')?));
    let moved: BTreeSet<_> = old.iter().filter(|(path, _)| goes(path)).filter_map(|(path, why)| Some((module(path)?, why.clone()))).collect();
    let more: BTreeSet<&str> = new.iter().filter(|p| !old.contains(p) && !moved.contains(p)).map(|(path, _)| path.as_str()).collect();
    let Some(first) = more.first() else { return Ok(()) };
    let rest = if more.len() > 1 { format!(" and {} more", more.len() - 1) } else { String::new() };
    Err(format!("It brings something new that works as administrator (/{first}{rest}), so nothing was installed and you decide."))
}

/// Keeps the files of the version that is installed now, for the next undo.
pub fn keep(item: &str, files: &[(PathBuf, String)]) -> Result<()> {
    let to = kept(item.split_once(':').map_or("", |(_, base)| base));
    engine::clear(&to)?;
    fs::create_dir_all(&to).map_err(|e| e.to_string())?;
    files.iter().try_for_each(|(f, _)| fs::rename(f, to.join(f.file_name().unwrap_or_default())).map_err(|e| e.to_string()))
}

fn kept(base: &str) -> PathBuf {
    engine::data_dir().join("packages").join(base)
}

// ---- plans ----------------------------------------------------------------

/// As a finished package is called, so not `.part` or `.sig`, and only the kinds `facts` takes.
fn is_package(name: &str) -> bool {
    name.rsplit_once(".pkg.tar").is_some_and(|(_, how)| [".zst", ".xz", ".gz"].contains(&how))
}

/// Whether a file is exactly this package (`name version`), whatever it is called. Reads all of it.
fn holds(file: &Path, package: &str) -> bool {
    facts(file).is_some_and(|f| f.package == package)
}

/// The package files of the installed versions. `None` unless there is one that is `good` for every one of them.
fn old_files(names: &[&str], packages: &Packages, good: &dyn Fn(&Path, &str) -> bool) -> Option<Vec<PathBuf>> {
    let base = &packages.get(*names.first()?)?.base;
    let dirs = [kept(base), "/var/cache/pacman/pkg".into(), home().join(".cache/paru/clone").join(base), home().join(".cache/yay").join(base)];
    names.iter().map(|n| package_in(&dirs, n, &packages.get(*n)?.version, good)).collect()
}

fn package_in(dirs: &[PathBuf], name: &str, version: &str, good: &dyn Fn(&Path, &str) -> bool) -> Option<PathBuf> {
    let (start, package) = (format!("{name}-{version}-"), format!("{name} {version}"));
    let fits = |p: &PathBuf| p.file_name().is_some_and(|f| f.to_string_lossy().starts_with(&start) && is_package(&f.to_string_lossy())) && good(p, &package);
    dirs.iter().find_map(|d| fs::read_dir(d).ok()?.flatten().map(|e| e.path()).find(fits))
}

/// Right before the backup of a routine update: what will be saved can still bring the installed version back.
pub fn can_go_back(plan: &Plan, saves: &[PathBuf]) -> Result<()> {
    let (Some((_, list)), Some(from)) = (recipe(plan), &plan.from) else { return Ok(()) };
    let whole = saves.len() == list.len() && list.iter().zip(saves).all(|(l, file)| holds(file, &format!("{} {from}", name_in(l))));
    if whole { Ok(()) } else { Err(LIST_CHANGED.into()) }
}

/// Puts back the package files saved before an earlier change.
pub fn plan_back(item: &Item, t: &Transaction) -> Result<Plan> {
    let saved = t.backup.as_ref().ok_or("The saved copy is gone.")?;
    let from = t.plan.from.clone().ok_or("The saved copy is incomplete.")?;
    let (mut names, mut files) = (vec![], vec![]);
    for name in engine::saved_files(saved)?.into_keys() {
        // The administrator's check reads names and sums line by line.
        if !is_plain(&name) {
            return Err("A saved package file has a name this app does not handle, so nothing was put back.".into());
        }
        let file = saved.join(&name);
        // 00-name-version-release-arch.pkg.tar.zst
        let Facts { package, sum, .. } = facts(&file).filter(|_| is_package(&name)).ok_or("A saved package file is damaged, so nothing was put back.")?;
        let package = package.strip_suffix(&format!(" {from}")).filter(|p| name.split_once('-').is_some_and(|(_, n)| n.starts_with(&format!("{p}-{from}-"))));
        names.push(package.ok_or("A saved package file is not the version it was saved as, so nothing was put back.")?.to_owned());
        files.push((file, sum));
    }
    let own: Vec<String> = names.iter().map(|n| format!("local/{n} {from}")).collect();
    let list = admin::listed(&Admin::Install { files: files.clone(), list: vec![], built_from: None }).unwrap_or_else(|_| own.clone());
    let along: Vec<&str> = list.iter().filter(|l| !own.contains(l)).map(|l| admin::without_store(l)).collect();
    let warning = (!along.is_empty()).then(|| format!("It needs these, so they are installed too: {}.", along.join(", ")));
    let mut p = new_plan(item, Action::Rollback, Some(from.clone()), vec![Step::Verify { transaction: t.id.clone() }, Step::Admin(Admin::Install { files, list, built_from: None })]);
    p.warnings.extend(warning);
    p.busy.clear();
    p.check = Some(installed_as(&names, &from));
    Ok(p)
}

fn is_plain(name: &str) -> bool {
    name.chars().all(|c| c.is_ascii_alphanumeric() || "@._+:-".contains(c))
}

/// `pacman -Q a b` answers one line per package, in the same order.
fn installed_as(names: &[String], version: &str) -> Check {
    let mut argv = strings(&[PACMAN, "-Q", "--"]);
    argv.extend(names.iter().cloned());
    Check { argv, contains: Some(names.iter().map(|n| format!("{n} {version}")).collect::<Vec<_>>().join("\n")), exit: 0 }
}

/// With its review of the build file: no --skipreview, no --noconfirm.
pub fn by_paru(names: &[&str]) -> Vec<String> {
    strings(&[&["paru", "-S", "--aur", "--review"], names].concat())
}

/// Builds and installs exactly what was judged.
fn routine(item: &Item, names: &[&str]) -> Option<Step> {
    let fact = |k: &str| item.meta.get(k).filter(|v| !v.is_empty());
    let from = Recipe { repo: fact("repo")?.into(), commit: fact(NEW_COMMIT).filter(|_| fact(ROUTINE).is_some_and(|r| r == "1"))?.clone() };
    let version = &item.target.as_ref()?.version;
    Some(Step::Admin(Admin::Install { files: vec![], list: names.iter().map(|n| format!("local/{n} {version}")).collect(), built_from: Some(from) }))
}

pub fn plan(item: &Item, action: Action) -> Result<Plan> {
    let (names, packages) = (names_of(item), foreign()?);
    let by_itself = action == Action::Update && routine(item, &names).is_some();
    // Another run may have tried it since the check.
    if by_itself && item.target.as_ref().is_some_and(|t| failed_before(&engine::history(), &item.id, &t.version).is_some()) {
        return Err(format!("{FAILED_BEFORE} Check again first."));
    }
    let good: &dyn Fn(&Path, &str) -> bool = if by_itself { &holds } else { &|_, _| true };
    with_old_files(item, action, &names, old_files(&names, &packages, good))
}

pub(crate) fn with_old_files(item: &Item, action: Action, names: &[&str], old: Option<Vec<PathBuf>>) -> Result<Plan> {
    let names_owned = strings(names);
    let mut along = vec![];
    let step = match action {
        Action::Update => routine(item, names).unwrap_or_else(|| Step::Terminal { commands: vec![by_paru(names)] }),
        Action::Uninstall => {
            let list = admin::listed(&Admin::Remove { names: names_owned.clone(), list: vec![] }).map_err(|e| format!("It cannot be removed. {e}"))?;
            along = list.iter().filter(|l| !names_owned.contains(l)).cloned().collect();
            Step::Admin(Admin::Remove { names: names_owned.clone(), list })
        }
        _ => return Err("Not possible for community packages.".into()),
    };
    if old.is_none() && matches!(step, Step::Admin(Admin::Install { .. })) {
        return Err("The package file of the installed version is gone meanwhile. Check again first.".into());
    }
    let mut steps: Vec<Step> = old.map(|paths| Step::Backup { paths }).into_iter().collect();
    steps.push(step);
    let to = item.target.as_ref().filter(|_| action == Action::Update).map(|t| t.version.clone());
    let mut p = new_plan(item, action, to, steps);
    p.busy.clear();
    if !along.is_empty() {
        p.warnings.push(format!("These go too, because nothing else needs them: {}.", along.join(", ")));
    }
    p.before = item.installed.as_ref().map(|v| installed_as(&names_owned, v));
    if action == Action::Update {
        p.check = item.target.as_ref().map(|t| installed_as(&names_owned, &t.version));
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real build files of a package before and after an update, as they were on 2026-12-23.
    fn real(package: &str) -> (Files, Files) {
        let one = |when: &str| {
            let text = fs::read_to_string(format!("{}/tests/fixtures/aur/{package}-{when}/SRCINFO", env!("CARGO_MANIFEST_DIR"))).unwrap();
            let own = ["PKGBUILD", ".SRCINFO"].map(|n| (n, when));
            let same = ["brave-bin.sh", "brave-browser.desktop", "fix-wps-python-parse.patch", "wps-office.install"].map(|n| (n, "same"));
            Files { tree: own.into_iter().chain(same).map(|(n, w)| (n.to_owned(), format!("100644 blob {w}"))).collect(), info: info(&text) }
        };
        (one("old"), one("new"))
    }

    #[test]
    fn real_updates_are_told_apart() {
        let said = |package: &str| {
            let (old, new) = real(package);
            fixed_rules(&old, &new)
        };
        assert_eq!(said("lazydocker-bin"), Ok(()));
        // It needs more than before; whether that is there is looked at apart from this.
        assert_eq!(said("paru-bin"), Ok(()));
        // The version stands in what it provides and in the names of files.
        assert_eq!(said("brave-bin"), Ok(()));
        assert!(said("wps-office").unwrap_err().contains("another place"));
    }

    /// Both sides of a real update with something replaced in the descriptions: (from, old, new).
    fn changed(package: &str, changes: &[(&str, &str, &str)]) -> Result<()> {
        let one = |when: &str, new: bool| {
            let mut text = fs::read_to_string(format!("{}/tests/fixtures/aur/{package}-{when}/SRCINFO", env!("CARGO_MANIFEST_DIR"))).unwrap();
            for (from, a, b) in changes {
                assert!(text.contains(from) || a == from || b == from, "{from}");
                text = text.replace(from, if new { b } else { a });
            }
            info(&text)
        };
        let (mut old, mut new) = real(package);
        (old.info, new.info) = (one("old", false), one("new", true));
        fixed_rules(&old, &new)
    }

    #[test]
    fn only_the_version_may_move_in_what_it_provides() {
        let (new, zip) = ("provides = brave=1.101.68", "noextract = brave-bin-1.101.68-x86_64.zip");
        for (from, to, key) in [
            (new, "provides = brave=1.101.69", "provides"),
            (new, "provides = sudo=1.101.68", "provides"),
            (new, "provides = brave=1.101.68.1", "provides"),
            (new, "provides = brave=1.101.68\n\tprovides = sudo", "provides"),
            ("\tprovides = brave-browser\n", "", "provides"),
            (zip, "noextract = other-1.101.68-x86_64.zip", "noextract"),
            (zip, "noextract = brave-bin-1.101.68-x86_64.zip.1", "noextract"),
            // Other lists stay word for word, also where only the version moves.
            ("conflicts = brave\n", "conflicts = brave=1.101.68\n", "conflicts"),
        ] {
            let (old, mut files) = real("brave-bin");
            let text = fs::read_to_string(format!("{}/tests/fixtures/aur/brave-bin-new/SRCINFO", env!("CARGO_MANIFEST_DIR"))).unwrap();
            assert!(text.contains(from), "{from}");
            files.info = info(&text.replace(from, to));
            assert!(fixed_rules(&old, &files).unwrap_err().ends_with(&format!("always your decision: {key}.")), "{from} -> {to}");
        }
        // Not even where the name has the version in it.
        for (a, b) in [("brave-1.101.67=", "brave-1.101.68="), ("brave-1.101.67\n\tprovides = brave=", "brave-1.101.68\n\tprovides = brave=")] {
            assert!(changed("brave-bin", &[("provides = brave=", &format!("provides = {a}"), &format!("provides = {b}"))]).unwrap_err().contains("provides"), "{b}");
        }
        assert!(changed("brave-bin", &[("conflicts = brave\n", "conflicts = brave=1.101.67\n", "conflicts = brave=1.101.68\n")]).unwrap_err().contains("conflicts"));
        for (text, want) in [
            ("x=1.2", "x=1.3"), ("x-1.2.zip", "x-1.3.zip"), ("x-1.2-1.2", "x-1.3-1.3"), ("1.2", "1.3"),
            ("x=1.2.3", "x=1.2.3"), ("x=11.2", "x=11.2"), ("x=0.1.2", "x=0.1.2"), ("lib1.2", "lib1.2"), ("x=1.25", "x=1.25"), ("x=1.2b", "x=1.2b"),
        ] {
            assert_eq!(with_version(text, "1.2", "1.3"), want);
        }
        assert_eq!(with_version("x", "", "1"), "x");
    }

    #[test]
    fn one_more_change_and_the_owner_decides() {
        let sum = "0d9dbfc26068b218e7ed84b104748cadc6e3cf733c0afd35465306fb39b9523c";
        let (old, new) = real("lazydocker-bin");
        let text = fs::read_to_string(format!("{}/tests/fixtures/aur/lazydocker-bin-new/SRCINFO", env!("CARGO_MANIFEST_DIR"))).unwrap();
        for (from, to, why) in [
            // Where it comes from.
            ("https://github.com/jesseduffield/lazydocker/releases", "https://github.example/jesseduffield/lazydocker/releases", "another place"),
            ("jesseduffield/lazydocker/releases", "someone/lazydocker/releases", "another place"),
            ("lazydocker/releases/download/v0.25.2/lazydocker_0.25.2_Linux_x86_64", "lazydocker/../../someone/x/lazydocker_0.25.2_Linux_x86_64", "protected address"),
            ("lazydocker/releases/download/v0.25.2/lazydocker_0.25.2_Linux_x86_64", "lazydocker/%2E%2e/%2e./someone/x/lazydocker_0.25.2_Linux_x86_64", "protected address"),
            ("source_x86_64 = https", "source_x86_64 = http", "protected address"),
            ("source_x86_64 = https", "source_x86_64 = git+https", "protected address"),
            ("\tsource_x86_64 = ", "\tsource_x86_64 = https://github.com/x\n\tsource_x86_64 = ", "another place"),
            ("pkgname = lazydocker-bin", "pkgname = lazydocker-bin\n\tsource = https://github.com/jesseduffield/lazydocker/x", "another place"),
            // How it is checked.
            (sum, "SKIP", "safe checksum"),
            (sum, "0d9dbfc2", "safe checksum"),
            ("sha256sums_x86_64", "sha1sums_x86_64", "safe checksum"),
            // What it says about itself.
            ("pkgver = 0.25.2", "pkgver = 0.25.2\n\tinstall = x.install", "install script"),
            ("pkgver = 0.25.2", "pkgver = 0.25.2\n\tvalidpgpkeys = AB", "validpgpkeys"),
            ("conflicts = lazydocker", "conflicts = lazydocker\n\treplaces = pacman", "replaces"),
            ("provides = lazydocker", "provides = sudo", "provides"),
            ("pkgname = lazydocker-bin", "pkgname = lazydocker-bin\n\npkgname = more", "pkgname"),
            ("arch = i686", "arch = any", "arch"),
        ] {
            assert!(text.contains(from), "{from}");
            let said = fixed_rules(&old, &Files { tree: new.tree.clone(), info: info(&text.replace(from, to)) }).unwrap_err();
            assert!(said.contains(why), "{from} -> {to}: {said}");
        }
        // These are the assistant's to judge.
        for (from, to) in [("pkgrel = 1", "pkgrel = 2"), ("pkgdesc = A", "pkgdesc = Another"), ("source_x86_64 = ", "source_x86_64 = other::"), ("license = MIT", "license = MIT\n\tdepends = curl")] {
            assert_eq!(fixed_rules(&old, &Files { tree: new.tree.clone(), info: info(&text.replace(from, to)) }), Ok(()), "{from}");
        }
    }

    /// An example from a review: `_tag=team1` changes to `_tag=team2`, and that stands in an address.
    #[test]
    fn another_owner_of_the_repository_waits_for_the_owner() {
        let from = "https://github.com/jesseduffield/";
        assert!(changed("lazydocker-bin", &[(from, "https://github.com/team1/", "https://github.com/team2/")]).unwrap_err().contains("another place"));
        assert_eq!(changed("lazydocker-bin", &[(from, "https://github.com/team1/", "https://github.com/team1/")]), Ok(()));
        // Another repository of the same owner.
        assert!(changed("lazydocker-bin", &[("jesseduffield/lazydocker/", "a/b/", "a/c/")]).unwrap_err().contains("another place"));
    }

    #[test]
    fn the_same_address_keeps_its_checksum() {
        let fixed = "https://github.com/jesseduffield/lazydocker/x.tar.gz";
        let at = |n: &str| format!("https://github.com/jesseduffield/lazydocker/releases/download/v{n}/lazydocker_{n}_Linux_x86_64.tar.gz");
        let (old, new) = (at("0.25.0"), at("0.25.2"));
        let sums = ["9c17b1458b214af50168f5f5e981f1f9c4b34d13a22734b7318bf9a05132ff3d", "0d9dbfc26068b218e7ed84b104748cadc6e3cf733c0afd35465306fb39b9523c"];
        for named in [fixed.to_owned(), format!("other::{fixed}"), format!("{fixed}#2")] {
            let said = |same: bool| {
                let (mut a, mut b) = real("lazydocker-bin");
                let put = |i: &mut Info, from: &str, to: &str| i.values_mut().flatten().filter(|v| *v == from).for_each(|v| *v = to.into());
                put(&mut a.info, &old, fixed);
                put(&mut b.info, &new, &named);
                if same {
                    put(&mut b.info, sums[1], sums[0]);
                }
                fixed_rules(&a, &b)
            };
            assert!(said(false).unwrap_err().contains("address is the same"), "{named}");
            assert_eq!(said(true), Ok(()), "{named}");
        }
    }

    #[test]
    fn a_bad_source_is_not_routine_even_when_it_was_there_before() {
        for (from, to, why) in [
            ("source_x86_64 = https", "source_x86_64 = http", "protected address"),
            ("source_x86_64 = https", "source_x86_64 = git+https", "protected address"),
            ("source_x86_64 = https", "source_x86_64 = lp:x", "protected address"),
            ("Linux_x86_64.tar.gz", "Linux_x86_64.sig", "signature"),
            ("sha256sums_x86_64", "md5sums_x86_64", "safe checksum"),
        ] {
            let said = changed("lazydocker-bin", &[(from, to, to)]).unwrap_err();
            assert!(said.contains(why), "{from} -> {to}: {said}");
        }
    }

    const TWO_PACKAGES: &str = "pkgbase = x\n\tpkgver = 1.2\n\tpkgrel = 1\n\npkgname = x\n\tinstall = hook-1.2.install\n\npkgname = x-docs\n";

    /// The review's example (blocker 1): both scripts were there all the time, and the version chooses.
    #[test]
    fn another_install_script_is_the_owners_decision() {
        let tree = |more: &[(&str, &str)]| [("PKGBUILD", "100644 blob 1"), ("hook-1.2.install", "100644 blob 2"), ("hook-1.3.install", "100644 blob 3"), ("hook", "100644 blob 4")].iter().chain(more).map(|(n, w)| ((*n).to_owned(), (*w).to_owned())).collect::<BTreeMap<_, _>>();
        let new = TWO_PACKAGES.replace("pkgver = 1.2", "pkgver = 1.3");
        let said = |old: &str, new: &str, more: &[(&str, &str)]| fixed_rules(&Files { tree: tree(&[]), info: info(old) }, &Files { tree: tree(more), info: info(new) });
        assert_eq!(said(TWO_PACKAGES, &new, &[]), Ok(()));
        let script = |r: Result<()>| assert!(r.unwrap_err().contains("install script"));
        script(said(TWO_PACKAGES, &new.replace("hook-1.2", "hook-1.3"), &[]));
        // For all packages, and for the other one only.
        let all = |t: &str, n: &str| t.replacen("\n\n", &format!("\n\tinstall = hook-{n}.install\n\n"), 1);
        script(said(&all(TWO_PACKAGES, "1.2"), &all(&new, "1.3"), &[]));
        script(said(TWO_PACKAGES, &format!("{new}\tinstall = hook-1.2.install\n"), &[]));
        // The same one with something else in it, whatever it is called, or one that leads elsewhere or is not there.
        script(said(TWO_PACKAGES, &new, &[("hook-1.2.install", "100644 blob 9")]));
        script(said(TWO_PACKAGES, &new, &[("hook-1.4.install", "100644 blob 9")]));
        let named = |n: &str| [TWO_PACKAGES, &new].map(|t| t.replace("hook-1.2.install", n));
        let [a, b] = named("hook");
        assert_eq!(said(&a, &b, &[]), Ok(()));
        script(said(&a, &b, &[("hook", "100644 blob 9")]));
        let [a, b] = named("./hook-1.2.install");
        script(said(&a, &b, &[]));
        let link = Files { tree: tree(&[("hook-1.2.install", "120000 blob 2")]), info: info(TWO_PACKAGES) };
        script(fixed_rules(&link, &link));
    }

    #[test]
    fn other_files_may_change_if_they_are_files() {
        let said = |name: &str, what: Option<&str>| {
            let (old, mut new) = real("lazydocker-bin");
            match what {
                Some(w) => drop(new.tree.insert(name.into(), w.into())),
                None => drop(new.tree.remove(name)),
            }
            fixed_rules(&old, &new)
        };
        for (name, what) in [("fix.patch", Some("100644 blob 9")), ("brave-bin.sh", Some("100755 blob 9")), ("brave-bin.sh", None)] {
            assert_eq!(said(name, what), Ok(()), "{name}");
        }
        for (name, what) in [("PKGBUILD", "120000 blob 9"), ("x", "160000 commit 9")] {
            assert!(said(name, Some(what)).unwrap_err().contains("no ordinary file"), "{name}");
        }
        // A source that is one of its own files: new content is in the difference, another file is another place.
        let own = |file: &str, sum: &str| Files { tree: real("brave-bin").0.tree, info: info(&format!("pkgbase = x\n\tsource = {file}\n\tsha256sums = {}\n", sum.repeat(64))) };
        assert_eq!(fixed_rules(&own("brave-bin.sh", "a"), &own("brave-bin.sh", "b")), Ok(()));
        assert!(fixed_rules(&own("brave-bin.sh", "a"), &own("brave-browser.desktop", "b")).unwrap_err().contains("another place"));
        assert!(fixed_rules(&own("gone", "a"), &own("gone", "a")).unwrap_err().contains("finished files"));
    }

    #[test]
    fn the_store_says_how_new_it_is_and_who_looks_after_it() {
        const DAY: i64 = 86_400;
        let says = |all: &[(&str, i64, &str)]| all.iter().map(|(n, at, who)| serde_json::json!({"Name": n, "LastModified": at * DAY, "Maintainer": who})).collect::<Vec<_>>();
        let asked = |routine: &str, answer: &[Value], keeper: &mut Option<Keeper>| {
            let mut i = policy::tests::update("aur", "x");
            i.installed = Some("1-1".into());
            i.meta.extend([("packages", "x x-docs"), (ROUTINE, routine)].map(|(k, v)| (k.to_owned(), v.to_owned())));
            by_the_store(&mut i, answer, keeper);
            i
        };
        // The youngest of them counts, and its age by itself decides nothing here.
        let mut keeper = None;
        let i = asked("1", &says(&[("x", 90, "a"), ("x-docs", 99, "a")]), &mut keeper);
        assert_eq!((i.stage, i.meta[ROUTINE].as_str(), i.target.unwrap().published), (Stage::Everyday, "1", Some(99 * DAY)));
        assert_eq!(keeper, Some(Keeper { who: "a".into(), next: None }));
        // No answer, one of them missing, no time; nobody or two different people.
        let none = serde_json::json!({"Name": "x", "LastModified": 1, "Maintainer": null});
        for (answer, why) in [
            (vec![], "how new"),
            (says(&[("x", 90, "a")]), "how new"),
            (vec![serde_json::json!({"Name": "x", "Maintainer": "a"}), serde_json::json!({"Name": "x-docs", "Maintainer": "a"})], "how new"),
            ([vec![none], says(&[("x-docs", 1, "a")])].concat(), "names nobody"),
            (says(&[("x", 90, "a"), ("x-docs", 90, "b")]), "names nobody"),
            (says(&[("x", 90, "b"), ("x-docs", 90, "b")]), "Somebody else"),
        ] {
            let i = asked("1", &answer, &mut keeper);
            assert!(i.stage == Stage::Decide && i.meta[ROUTINE].contains(why) && i.reasons.last() == Some(&i.meta[ROUTINE]), "{why}: {}", i.meta[ROUTINE]);
            assert!(policy::rules_allow(&i, &[]).is_err() && routine(&i, &["x"]).is_none());
        }
        // Another reason stays.
        assert_eq!(asked("Something else.", &[], &mut keeper).meta[ROUTINE], "Something else.");
        assert_eq!(store_question(&["a", "c++@1"]), "https://aur.archlinux.org/rpc/v5/info?arg%5B%5D=a&arg%5B%5D=c%2B%2B%401");
    }

    #[test]
    fn somebody_else_is_known_only_after_the_owner_installed_it() {
        let mut note = None;
        let mut look = |who: &str, installed: &str| same_keeper(&mut note, Some(who), installed).is_ok();
        assert!(look("a", "1-1") && look("a", "2-1"));
        // Looking again does not help, going back neither, and a third one is new again.
        assert!(!look("b", "2-1") && !look("b", "2-1") && !look("b", "1-1"));
        assert!(!look("c", "3-1") && !look("c", "3-1"));
        assert!(look("c", "4-1") && look("c", "4-1") && !look("a", "4-1"));
        // The first one is back before anything was installed.
        assert!(look("c", "4-1") && !look("a", "5-1"));
        for nobody in [None, Some("")] {
            let before = note.clone();
            assert!(same_keeper(&mut note, nobody, "5-1").is_err() && note == before);
        }
    }

    #[test]
    fn a_test_version_is_called_one() {
        let packages: Packages = [("x-git".to_owned(), Foreign { version: "1.0-1".into(), base: "x-git".into(), since: 0 })].into();
        let of = |new: &str| look_up("x-git", &["x-git"], &packages, &[("x-git", new)].into(), &[]).target.unwrap().channel;
        assert_eq!((of("2.0-1"), of("2.0beta1-1"), of("1:2.0rc1-1")), (Channel::Stable, Channel::Beta, Channel::Rc));
    }

    #[test]
    fn some_are_never_routine() {
        let said = |all: &[(&str, &str)]| {
            let packages: Packages = all.iter().map(|(n, v)| ((*n).to_owned(), Foreign { version: (*v).into(), base: "x".into(), since: 0 })).collect();
            let names: Vec<&str> = all.iter().map(|(n, _)| *n).collect();
            judge(&mut new_item("aur", "x", "x"), "x", &names, &packages, &[]).unwrap_err()
        };
        assert!(said(&[("x-git", "1.r5.gabc-1")]).contains("not from a finished version"));
        assert!(said(&[("x", "1-1"), ("x-docs", "2-1")]).contains("different versions"));
    }

    /// A small history: each commit is (author, files).
    fn history(dir: &Path, commits: &[(&str, &[(&str, &str)])]) -> Vec<String> {
        git(dir, &["init", "--quiet", "--template=", "--initial-branch=master"]).unwrap();
        let commit = |(who, files): &(&str, &[(&str, &str)])| {
            files.iter().for_each(|(name, text)| fs::write(dir.join(name), text).unwrap());
            git(dir, &["add", "-A"]).unwrap();
            git(dir, &["-c", "user.name=x", "-c", &format!("user.email={who}"), "commit", "--quiet", "--allow-empty", "-m", "x"]).unwrap();
            git(dir, &["rev-parse", "HEAD"]).unwrap().trim().to_owned()
        };
        commits.iter().map(commit).collect()
    }

    const ONE: &str = "pkgbase = x\n\tpkgver = 1\n\tpkgrel = 1\n\npkgname = x\n";
    const TWO: &str = "pkgbase = x\n\tpkgver = 2\n\tpkgrel = 1\n\tepoch = 1\n\npkgname = x\n";

    #[test]
    fn the_old_build_files_have_to_be_certain() {
        let d = tempfile::tempdir().unwrap();
        let ids = history(d.path(), &[
            ("a@x", &[("PKGBUILD", "0"), (".SRCINFO", "pkgbase = x\n\tpkgver = 0\n\tpkgrel = 1\n")]),
            ("a@x", &[("PKGBUILD", "1"), (".SRCINFO", ONE)]),
            // Only the description, by somebody new: still the same files, but that person does not count as known.
            ("b@x", &[(".SRCINFO", &format!("{ONE}\n"))]),
            ("a@x", &[("PKGBUILD", "2"), (".SRCINFO", TWO)]),
        ]);
        let all = versions(d.path()).unwrap();
        assert_eq!(all.iter().map(|(_, v)| v.as_deref().unwrap()).collect::<Vec<_>>(), ["1:2-1", "1-1", "1-1", "0-1"]);
        let files = |c: &str| tree(d.path(), c);
        assert_eq!(old_commit(&all, "1-1", None, &files), Ok((ids[1].as_str(), true)));
        assert!(old_commit(&all, "3-1", None, &files).unwrap_err().contains("could not be found"));
        assert!(has_newcomers(d.path(), &ids[1], &ids[3]).unwrap() && !has_newcomers(d.path(), &ids[2], &ids[3]).unwrap());
        // The one this app noted is gone: what is left is another one, however sure it looks.
        assert_eq!(old_commit(&all, "1-1", Some("gone"), &files), Ok((ids[1].as_str(), false)));

        // Two different ones with the same version. An install script is enough, and only this app's own note helps.
        for file in ["PKGBUILD", "x.install"] {
            let d = tempfile::tempdir().unwrap();
            let ids = history(d.path(), &[("a@x", &[("PKGBUILD", "1"), (".SRCINFO", ONE)]), ("a@x", &[(file, "another")]), ("a@x", &[("PKGBUILD", "2"), (".SRCINFO", TWO)])]);
            let (all, files) = (versions(d.path()).unwrap(), |c: &str| tree(d.path(), c));
            assert_eq!(old_commit(&all, "1-1", None, &files), Ok((ids[0].as_str(), false)), "{file}");
            assert_eq!(old_commit(&all, "1-1", Some(&ids[1]), &files), Ok((ids[1].as_str(), true)));
            // A note about another version says nothing.
            assert_eq!(old_commit(&all, "1-1", Some(&ids[2]), &files), Ok((ids[0].as_str(), false)));
        }
    }

    #[test]
    fn a_description_is_read_as_everywhere_else() {
        let tight = ONE.replace(" = ", "=");
        let second = |info: &str, build: &str| {
            let d = tempfile::tempdir().unwrap();
            history(d.path(), &[("a@x", &[("PKGBUILD", "1"), (".SRCINFO", ONE)]), ("a@x", &[("PKGBUILD", build), (".SRCINFO", info)]), ("a@x", &[("PKGBUILD", "2"), (".SRCINFO", TWO)])]);
            let all = versions(d.path()).unwrap();
            old_commit(&all, "1-1", None, &|c| tree(d.path(), c)).unwrap().1
        };
        // Without blanks around the sign it is still the same version, with another build file.
        assert!(second(&tight, "1") && !second(&tight, "another"));
        // Nobody knows which version these are.
        assert!(!second("", "1") && !second("pkgbase = x\n\tpkgver = 1\n", "1"));
    }

    /// The review's example (blocker 2): a command changes together with the version. The assistant has to see it.
    #[test]
    fn every_changed_line_is_in_the_difference() {
        let d = tempfile::tempdir().unwrap();
        let build = |v: &str| format!("pkgver={v}\nbuild() {{\n  python{v} setup.py\n}}\n");
        let (old, new) = (build("3.11"), build("3.12"));
        let ids = history(d.path(), &[
            ("a@x", &[("PKGBUILD", &old), (".SRCINFO", ONE), ("fix.patch", "one\n"), (".gitattributes", "PKGBUILD binary\nfix.patch -diff\n")]),
            ("a@x", &[("PKGBUILD", &new), (".SRCINFO", TWO), ("fix.patch", "two\n")]),
            ("a@x", &[("logo", "\0\u{1}")]),
        ]);
        let changes = difference(d.path(), &ids[0], &ids[1]).unwrap();
        for line in ["-  python3.11 setup.py", "+  python3.12 setup.py", "-one", "+two", "+\tepoch = 1"] {
            assert!(changes.lines().any(|l| l == line), "{line}: {changes}");
        }
        assert_eq!(can_be_judged(&changes), Ok(()));
        // What is no text, and what is too long to be read in one go.
        assert!(can_be_judged(&difference(d.path(), &ids[1], &ids[2]).unwrap()).unwrap_err().contains("not text"));
        fs::write(d.path().join("logo"), [b'a', 0xff]).unwrap();
        let ids = [&ids[1..2], &history(d.path(), &[("a@x", &[])])].concat();
        assert!(can_be_judged(&difference(d.path(), &ids[0], &ids[1]).unwrap()).unwrap_err().contains("not text"));
        assert!(can_be_judged(&"x".repeat(40_000)).is_ok() && can_be_judged(&"x".repeat(40_001)).unwrap_err().contains("Too much"));
    }

    #[test]
    fn the_build_gets_one_state_without_its_history() {
        let d = tempfile::tempdir().unwrap();
        let (repo, place) = (d.path().join("repo"), d.path().join("place"));
        fs::create_dir(&repo).unwrap();
        let ids = history(&repo, &[("a@x", &[("PKGBUILD", "1")]), ("a@x", &[("PKGBUILD", "2")])]);
        private_dir(&place).unwrap();
        open(&repo, &ids[0], &place).unwrap();
        let names: Vec<_> = fs::read_dir(place.join("files")).unwrap().flatten().map(|f| f.file_name()).collect();
        assert_eq!((names, fs::read_to_string(place.join("files/PKGBUILD")).unwrap()), (vec!["PKGBUILD".into()], "1".into()));
    }

    #[test]
    fn an_opinion_and_a_build_are_for_one_commit() {
        let with = |commit: &str| {
            let mut i = policy::tests::update("aur", "x");
            i.meta.extend([("repo", "/r"), (ROUTINE, "1"), (CHANGED_FILES, "+same"), (NEW_COMMIT, commit)].map(|(k, v)| (k.to_owned(), v.to_owned())));
            i
        };
        assert_ne!(with("a").change(), with("b").change());
        assert!(matches!(routine(&with("a"), &["x"]), Some(Step::Admin(Admin::Install { built_from: Some(from), .. })) if from.commit == "a"));
    }

    fn done(files: &[&str], outcome: Outcome) -> Transaction {
        let mut item = new_item("aur", "x", "x");
        item.installed = Some("1-1".into());
        let files = files.iter().map(|f| ((*f).into(), String::new())).collect();
        let step = Step::Admin(Admin::Install { files, list: vec!["local/x 2-1".into()], built_from: Some(Recipe { repo: "/r".into(), commit: "abc".into() }) });
        Transaction { id: "1".into(), plan: new_plan(&item, Action::Update, Some("2-1".into()), vec![step]), started: 100, finished: Some(200), outcome, backup: None }
    }

    #[test]
    fn the_own_note_counts_only_for_that_installation() {
        let past = [done(&["/f"], Outcome::Done)];
        let note = |past: &[Transaction], id: &str, version: &str, since: &[(&str, i64)]| {
            let packages: Packages = since.iter().map(|(n, at)| ((*n).to_owned(), Foreign { version: version.into(), base: "x".into(), since: *at })).collect();
            noted(past, id, &since.iter().map(|(n, _)| *n).collect::<Vec<_>>(), &packages).map(str::to_owned)
        };
        for at in [100, 200] {
            assert_eq!(note(&past, "aur:x", "2-1", &[("x", at)]).as_deref(), Some("abc"));
        }
        // Another package, another version, and one that was installed again later.
        assert_eq!((note(&past, "aur:y", "2-1", &[("x", 150)]), note(&past, "aur:x", "1-1", &[("x", 150)]), note(&past, "aur:x", "2-1", &[("x", 201)])), (None, None, None));
        // Other packages than this app installed.
        assert_eq!((note(&past, "aur:x", "2-1", &[("x", 150), ("x-docs", 150)]), note(&past, "aur:x", "2-1", &[("x-docs", 150)])), (None, None));
        assert_eq!(note(&[done(&["/f"], Outcome::Unknown)], "aur:x", "2-1", &[("x", 150)]), None);
        // An entry from before there were notes.
        let old: Admin = serde_json::from_str(r#"{"Install":{"files":[["/f","00"]],"list":["local/x 1-1"]}}"#).unwrap();
        assert!(matches!(old, Admin::Install { built_from: None, .. }));
    }

    #[test]
    fn what_did_not_work_is_not_tried_again_by_itself() {
        // The note is about commit "abc"; that does not matter.
        let failed = |files: &[&str], outcome| failed_before(&[done(files, outcome)], "aur:x", "2-1").map(str::to_owned);
        // The reason comes along, so the owner still knows after the next check.
        assert_eq!((failed(&[], Outcome::Failed("x".into())), failed(&["/f"], Outcome::Skipped(LIST_CHANGED.into()))), (Some("x".into()), Some(String::new())));
        // Stopped before anything was built, or fine.
        assert_eq!((failed(&[], Outcome::Skipped(LIST_CHANGED.into())), failed(&[], Outcome::Unknown), failed(&["/f"], Outcome::Done)), (None, None, None));
        let past = [done(&[], Outcome::Failed("x".into()))];
        assert_eq!((failed_before(&past, "aur:x", "3-1"), failed_before(&past, "aur:y", "2-1")), (None, None));
    }

    #[test]
    fn only_the_announced_packages_are_taken() {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("out");
        fs::create_dir(&out).unwrap();
        let make = |file: &str, says: &str| archive(&out.join(file), "--zstd", says, &[]);
        let none: Scripts = ["x", "x-docs"].map(|n| (n.to_owned(), None)).into();
        let list = strings(&["local/x 2-1", "local/x-docs 2-1"]);
        let missing = || collect(&out, &list, &none).err().unwrap();
        // The name of the file says nothing.
        make("x-2-1-any.pkg.tar", "pkgname = evil\npkgver = 2-1\n");
        make("x-docs.pkg.tar", "pkgname = x-docs\npkgver = 2-1\n");
        assert!(missing().contains("not what was announced"));
        for says in ["pkgname = x\npkgver = 3-1\n", "pkgname = x\npkgname = y\npkgver = 2-1\n", "pkgver = 2-1\n"] {
            make("x-2-1-any.pkg.tar", says);
            assert!(missing().contains("x-2-1-any.pkg.tar"), "{says}");
        }
        // Neither does a link to a good file count, nor a good file with a strange name.
        make("good", "pkgname = x\npkgver = 2-1\n");
        fs::rename(out.join("good"), d.path().join("good")).unwrap();
        fs::remove_file(out.join("x-2-1-any.pkg.tar")).unwrap();
        std::os::unix::fs::symlink(d.path().join("good"), out.join("x-2-1-any.pkg.tar")).unwrap();
        fs::copy(d.path().join("good"), out.join("x 2")).unwrap();
        assert!(missing().contains("x 2"));
        fs::copy(d.path().join("good"), out.join("anything")).unwrap();
        make("x-debug", "pkgname = x-debug\npkgver = 2-1\n");
        let built = collect(&out, &list, &none).unwrap();
        let sum = run_ok(&["sha256sum", &out.join("anything").display().to_string()], 20).unwrap();
        assert_eq!(built.files[0], (out.join("anything"), sum[..64].to_owned()));
        assert_eq!((built.files[1].0.clone(), built.others.len()), (out.join("x-docs.pkg.tar"), 3));
        fs::copy(d.path().join("good"), out.join("twice")).unwrap();
        assert!(collect(&out, &list, &none).err().unwrap().contains("twice"));
    }

    #[test]
    fn a_question_nobody_answers_leads_to_paru() {
        let commands = admin::by_hand(&done(&["/gone"], Outcome::Skipped(engine::ASKED.into())).plan).steps;
        assert_eq!(commands, [Step::Terminal { commands: vec![strings(&["paru", "-S", "--aur", "--review", "x"])] }]);
        // Not routine: paru as well.
        let mut i = new_item("aur", "x", "x");
        i.target = Some(Candidate { version: "2-1".into(), channel: Channel::Stable, published: None });
        i.meta = [(NEW_COMMIT, "abc"), ("repo", "/r"), (ROUTINE, "It needs other things than before.")].map(|(k, v)| (k.into(), v.into())).into();
        assert_eq!(with_old_files(&i, Action::Update, &["x"], None).unwrap().steps, commands);
        // Routine, but there is no way back any more.
        i.meta.insert(ROUTINE.into(), "1".into());
        assert!(with_old_files(&i, Action::Update, &["x"], None).unwrap_err().contains("gone"));
    }

    /// Makes a package file with this `.PKGINFO`, the way makepkg does: its own list first. `more`: arguments for more files.
    fn archive(place: &Path, how: &str, says: &str, more: &[&str]) {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join(".PKGINFO"), says).unwrap();
        // Names of every kind, and long enough that something can be missing at the end.
        for name in ["grüße und mehr", "last"] {
            fs::write(d.path().join(name), (0..60_000u32).flat_map(|n| n.wrapping_mul(2_654_435_761).to_le_bytes()).collect::<Vec<_>>()).unwrap();
        }
        let tar = |args: &[&str]| run_ok(&[&["/usr/bin/env", "LC_ALL=C.UTF-8", "/usr/bin/bsdtar", "-C", &d.path().display().to_string()], args].concat(), 20).unwrap();
        tar(&["--gzip", "--format=mtree", "-cf", &d.path().join(".MTREE").display().to_string(), ".PKGINFO", "grüße und mehr", "last"]);
        tar(&[&[how, "-cf", &place.display().to_string()], &[".MTREE", ".PKGINFO", "grüße und mehr", "last"][..], more].concat());
    }

    fn pack(place: &Path, name: &str, version: &str) {
        archive(place, "--zstd", &format!("pkgname = {name}\npkgver = {version}\n"), &[]);
    }

    /// The review's example (a27, blocker 8): cut exactly between two files, a package still reads well to its end.
    #[test]
    fn a_cut_package_file_is_noticed_wherever_it_is_cut() {
        let d = tempfile::tempdir().unwrap();
        let at = |name: &str| d.path().join(name);
        let good = |bytes: &[u8]| {
            fs::write(at("try"), bytes).unwrap();
            holds(&at("try"), "x 1-1")
        };
        let says = "pkgname = x\npkgver = 1-1\n";
        archive(&at("tar"), "--no-xattrs", says, &[]);
        let tar = fs::read(at("tar")).unwrap();
        // Where the last file begins.
        let border = (0..tar.len()).step_by(512).rfind(|n| tar[*n..].starts_with(b"last\0")).unwrap();
        // Not compressed: never, because reading does not notice the cut.
        fs::write(at("try"), &tar[..border]).unwrap();
        assert_eq!(run_on(&LIST, 20, File::open(at("try")).unwrap().into()).unwrap().code, 0);
        assert!(!good(&tar[..border]) && !good(&tar));
        for (how, program) in [("--zstd", "/usr/bin/zstd"), ("--xz", "/usr/bin/xz"), ("--gzip", "/usr/bin/gzip")] {
            archive(&at("whole"), how, says, &[]);
            let whole = fs::read(at("whole")).unwrap();
            assert!(good(&whole), "{how}");
            for left_over in [1, 8, 9, 20, 600, whole.len() / 3, whole.len() / 2, whole.len() - 100] {
                assert!(!good(&whole[..whole.len() - left_over]), "{how} without the last {left_over}");
            }
            // In two pieces, cut between them.
            let piece = |bytes: &[u8]| {
                fs::write(at("piece"), bytes).unwrap();
                bytes_on(&[program, "-c"], 20, File::open(at("piece")).unwrap().into()).unwrap().1[0].clone()
            };
            let (a, b) = (piece(&tar[..border]), piece(&tar[border..]));
            assert!(good(&[&a[..], &b].concat()) && !good(&a), "{how} in pieces");
        }
        // The other kinds are not known to notice it, and one that is no tar can bring in files from elsewhere.
        archive(&at("whole"), "--bzip2", says, &[]);
        assert!(!good(&fs::read(at("whole")).unwrap()));
        let line = |format: &str| is_whole_kind(&format!("x\nArchive Format: {format},  Compression: zstd\n"));
        assert!(line("POSIX ustar format") && line("POSIX pax interchange format") && line("GNU tar format") && !line("mtree") && !line("ZIP 2.0 (deflation)"));
        for (name, fits) in [("x.pkg.tar.zst", true), ("x.pkg.tar.xz", true), ("x.pkg.tar.gz", true), ("x.pkg.tar", false), ("x.pkg.tar.bz2", false)] {
            assert_eq!(is_package(name), fits, "{name}");
        }
    }

    /// Blocker 1 of a27: whatever a build file did, only the script that was looked at gets to the administrator.
    #[test]
    fn only_the_judged_install_script_is_installed() {
        let d = tempfile::tempdir().unwrap();
        let (out, script) = (d.path().join("out"), d.path().join(".INSTALL"));
        fs::create_dir(&out).unwrap();
        let (own, list) = (d.path().display().to_string(), strings(&["local/x 2-1"]));
        let said = |judged: Option<&[u8]>, more: &[&str]| {
            archive(&out.join("x"), "--zstd", "pkgname = x\npkgver = 2-1\n", more);
            collect(&out, &list, &[("x".to_owned(), judged.map(<[u8]>::to_vec))].into()).map(|b| b.files.len())
        };
        // Every byte counts, also those that are no text, and the blank at the end.
        let text = b"post_upgrade() { :; } \r\n\xff\n\n";
        let with = ["-C", &own, ".INSTALL"];
        fs::write(&script, text).unwrap();
        assert_eq!((said(Some(text), &with), said(None, &[])), (Ok(1), Ok(1)));
        let other = |r: Result<usize>| assert!(r.unwrap_err().contains("install script"));
        other(said(None, &with));
        other(said(Some(text), &[]));
        other(said(Some(&text[..text.len() - 1]), &with));
        other(said(Some(b"post_upgrade() { :; }\r\n\xff\n\n"), &with));
        // Two of them that are the judged one together, one under another spelling, and a link.
        let more = d.path().join("more");
        fs::create_dir(&more).unwrap();
        fs::write(more.join(".INSTALL"), &text[10..]).unwrap();
        fs::write(&script, &text[..10]).unwrap();
        assert!(said(Some(text), &["-C", &own, ".INSTALL", "-C", &more.display().to_string(), ".INSTALL"]).is_err());
        fs::write(&script, text).unwrap();
        assert!(said(None, &["-C", &own, "./.INSTALL"]).is_err());
        fs::remove_file(&script).unwrap();
        std::os::unix::fs::symlink("/etc/hostname", &script).unwrap();
        assert!(said(Some(text), &with).is_err() && said(None, &with).is_err());
    }

    /// A package file with just these: "path kind mode owner[:group]", as in `Entry`, and a capability behind that. A hard link leads to usr/bin/x.
    fn with_files(place: &Path, files: &[&str]) -> (PathBuf, String) {
        let make = "import sys,tarfile as t
with t.open(sys.argv[1],'w:gz',format=t.PAX_FORMAT) as f:
  for a in sys.argv[2:]:
    n,k,m,o,*c=a.split(' ');i=t.TarInfo(n);i.type=k.encode();i.mode=int(m,8);i.uid,i.gid=map(int,(o+':0').split(':')[:2]);i.linkname='usr/bin/x' if k in '12' else ''
    if c: i.pax_headers={'SCHILY.xattr.security.capability':c[0]}
    f.addfile(i)";
        run_ok(&[&["python3", "-Ic", make, &place.display().to_string()], files].concat(), 20).unwrap();
        (place.to_path_buf(), sum_of("/usr/bin/sha256sum", &File::open(place).unwrap()).unwrap())
    }

    /// What the rule says about an update from 1.2-1 to 1.3-1 with these files.
    fn said(old: &[&str], new: &[&str]) -> Result<()> {
        let d = tempfile::tempdir().unwrap();
        let always = ["usr/ 5 755 0", "usr/bin/x 0 755 0"];
        let (old, _) = with_files(&d.path().join("old"), &[&always, old].concat());
        no_new_powers(&[old], "1.2-1", &[with_files(&d.path().join("new"), &[&always, new].concat())], "1.3-1")
    }

    fn waits(old: &[&str], new: &[&str]) {
        assert!(said(old, new).is_err_and(|e| e.contains("something new that works as administrator (/")), "{old:?} {new:?}");
    }

    #[test]
    fn something_new_with_rights_waits_for_the_owner() {
        for place in [
            "usr/share/libalpm/hooks/x.hook", "etc/pacman.d/hooks/x.hook", "usr/lib/systemd/system/x.service", "etc/systemd/system/x.timer", "usr/lib/systemd/system/a.service.d/x.conf",
            "etc/systemd/system.conf.d/x.conf", "usr/lib/systemd/system-generators/x", "usr/lib/systemd/system-sleep/x", "usr/lib/systemd/system-shutdown/x", "etc/sudoers", "etc/sudoers.d/x",
            "usr/share/polkit-1/rules.d/x.rules", "etc/polkit-1/rules.d/x.rules", "usr/share/polkit-1/actions/x.policy", "usr/lib/udev/rules.d/x.rules", "etc/udev/rules.d/x.rules",
            "usr/share/dbus-1/system-services/x.service", "usr/share/dbus-1/system.d/x.conf", "etc/dbus-1/system.d/x.conf", "usr/lib/sysusers.d/x.conf", "usr/lib/tmpfiles.d/x.conf", "etc/tmpfiles.d/x.conf",
            "usr/lib/modules/7/x.ko", "usr/lib/modprobe.d/x.conf", "etc/modprobe.d/x.conf", "usr/lib/modules-load.d/x.conf", "usr/src/x-1/dkms.conf", "etc/ld.so.conf.d/x.conf", "etc/ld.so.preload",
            "etc/profile.d/x.sh", "etc/cron.d/x", "etc/pam.d/x",
        ] {
            let file = format!("{place} 0 644 0");
            waits(&[], &[&file]);
            // It was there before, whatever is in it now; or it goes.
            assert_eq!((said(&[&file], &[&file]), said(&[&file], &[])), (Ok(()), Ok(())), "{place}");
            // A link instead of a file, and other ways to write the same place.
            waits(&[], &[&format!("{place} 2 777 0")]);
            waits(&[], &[&format!("./{} 0 644 0", place.replace('/', "//"))]);
            waits(&[], &[&format!("{} 0 644 0", place.replacen("usr/lib/", "lib/", 1))]);
            // The whole folder is a link.
            waits(&[], &[&format!("{} 2 777 0", place.rsplit_once('/').unwrap().0)]);
            // Somebody else could put something in.
            waits(&[&file], &[&file, &format!("{} 5 755 1000", place.rsplit_once('/').unwrap().0)]);
        }
        // What programs usually bring, also in folders whose names begin alike, and those folders themselves.
        for calm in ["usr/share/applications/x.desktop 0 644 0", "usr/lib/systemd/user/x.service 0 644 0", "usr/lib/x/modules/y.so 0 755 0", "usr/share/doc/sudoers 0 644 0", "opt/x/etc/sudoers.d/x 0 644 0", "usr/lib/systemd/system/ 5 755 0", "usr/lib/x 5 2755 0", "usr/bin/y 2 777 0", "usr/lib/udevx 0 644 0"] {
            assert_eq!(said(&[], &[calm]), Ok(()), "{calm}");
        }
        // Programs that run with more rights than who starts them.
        let caps = "\u{1}\u{2}";
        let with_caps = format!("usr/bin/y 0 755 0 {caps}");
        for file in ["usr/bin/y 0 4755 0", "usr/bin/y 0 2755 0", "opt/y 0 6755 0", &with_caps] {
            waits(&["usr/bin/y 0 755 0"], &[file]);
            assert_eq!(said(&[file], &[file]), Ok(()), "{file}");
        }
        waits(&["usr/bin/y 0 2755 0"], &["usr/bin/y 0 6755 0"]);
        waits(&[&with_caps], &[&format!("{with_caps}\u{3}")]);
        assert!(said(&[], &["etc/pam.d/a 0 644 0", "etc/pam.d/b 0 644 0"]).unwrap_err().contains("/etc/pam.d/a and 1 more"));
    }

    /// Blocker 2 of a29.
    #[test]
    fn another_owner_or_a_second_version_is_something_new() {
        // The account and the group it belongs to count too, there and in the powerful places.
        for (file, others) in [("usr/bin/y 0 4755", ["1000", "0:1000"]), ("usr/bin/y 0 2755", ["1000", "0:1000"]), ("usr/share/libalpm/hooks/x.hook 0 644", ["1000", "0:1000"])] {
            for other in others {
                let [root, other] = ["0", other].map(|o| format!("{file} {o}"));
                waits(&[&other], &[&root]);
                waits(&[&root], &[&other]);
                assert_eq!(said(&[&other], &[&other]), Ok(()), "{other}");
            }
        }
        // The version in a name moves only for the source of a kernel module, and only if the old one goes.
        let [hook, next] = ["1.2", "1.3"].map(|v| format!("usr/share/libalpm/hooks/x-{v}.hook 0 644 0"));
        waits(&[&hook], &[&hook, &next]);
        waits(&[&hook], &[&next]);
        let [source, next] = ["1.2", "1.3"].map(|v| format!("usr/src/x-{v}/a.c 0 644 0"));
        waits(&[&source], &[&source, &next]);
        waits(&[&source], &["usr/src/x-1.2/b.c 0 644 0", &next]);
        waits(&[&source], &["usr/src/x-1.3 2 777 0"]);
        waits(&[&source], &["usr/src/x-1.3/a.c 0 644 1000"]);
        waits(&["usr/src/x-1.2.conf 0 644 0"], &["usr/src/x-1.3.conf 0 644 0"]);
        // More files in the source of the same module are nothing new.
        assert_eq!(said(&["usr/src/x-1.2/a.c 0 644 0"], &["usr/src/x-1.3/a.c 0 644 0", "usr/src/x-1.3/b/c.c 0 644 0"]), Ok(()));
        waits(&["usr/src/x-1.2/a.c 0 644 0"], &["usr/src/y-1.3/a.c 0 644 0"]);
    }

    #[test]
    fn a_package_that_cannot_be_read_well_waits_for_the_owner() {
        let d = tempfile::tempdir().unwrap();
        let at = |name: &str| d.path().join(name);
        let (good, sum) = with_files(&at("good"), &["usr/bin/x 0 755 0"]);
        let unread = |old: &Path, new: &Path, sum: &str| assert!(no_new_powers(&[old.to_path_buf()], "1", &[(new.to_path_buf(), sum.to_owned())], "2").unwrap_err().contains("could not be read"), "{new:?}");
        assert_eq!(no_new_powers(std::slice::from_ref(&good), "1", &[(good.clone(), sum.clone())], "2"), Ok(()));
        let (up, up_sum) = with_files(&at("up"), &["usr/bin/../../etc/x 0 644 0"]);
        unread(&good, &up, &up_sum);
        // A hard link is the file it leads to, whatever it says about itself.
        for (link, fits) in [("0 755 0", true), ("0 644 0", false), ("0 755 1000", false), ("0 755 0:1000", false), ("0 755 0 \u{1}", false)] {
            let (linked, linked_sum) = with_files(&at("linked"), &["usr/bin/x 0 755 0", &format!("usr/bin/z {}", link.replacen('0', "1", 1))]);
            assert!(!fits || no_new_powers(std::slice::from_ref(&good), "1", &[(linked.clone(), linked_sum.clone())], "2").is_ok());
            if !fits { unread(&good, &linked, &linked_sum) }
        }
        let (lost, lost_sum) = with_files(&at("lost"), &["usr/bin/z 1 755 0"]);
        unread(&good, &lost, &lost_sum);
        // Another file than the one that will be installed, one that is gone, one that is cut and one that is no package.
        unread(&good, &good, &up_sum);
        unread(&at("gone"), &good, &sum);
        for (name, bytes) in [("cut", fs::read(&good).unwrap()[..60].to_vec()), ("text", b"no package".to_vec())] {
            fs::write(at(name), bytes).unwrap();
            unread(&at(name), &good, &sum);
            unread(&good, &at(name), &sum_of("/usr/bin/sha256sum", &File::open(at(name)).unwrap()).unwrap());
        }
        // A file with a hole in it stands in the list under another name, and one with a long name too.
        let long = "a".repeat(200);
        for name in ["x", &long] {
            let dir = tempfile::tempdir().unwrap();
            let folder = dir.path().join("etc/sudoers.d");
            fs::create_dir_all(&folder).unwrap();
            let file = File::create(folder.join(name)).unwrap();
            file.set_len(3 << 20).unwrap();
            (&file).seek(SeekFrom::End(0)).unwrap();
            (&file).write_all(b"end").unwrap();
            let package = at("holes").display().to_string();
            run_ok(&["/usr/bin/bsdtar", "--uid", "0", "--gid", "0", "--zstd", "-cf", &package, "-C", &dir.path().display().to_string(), "etc"], 20).unwrap();
            let found = powers(&File::open(at("holes")).unwrap()).unwrap();
            assert_eq!(found, [(format!("etc/sudoers.d/{name}"), "place 0:0".to_owned())].into());
        }
    }

    #[test]
    fn the_judged_script_is_the_one_of_each_package() {
        let d = tempfile::tempdir().unwrap();
        let ids = history(d.path(), &[("a@x", &[("a.install", "one \n"), ("b.install", "two"), ("empty", "")])]);
        let said = |text: &str| scripts(d.path(), &ids[0], &info(text), &["x", "x-docs"]).map(|s| s.into_values().collect::<Vec<_>>());
        let script = |t: &str| Some(t.as_bytes().to_vec());
        assert_eq!(said("pkgbase = x\npkgname = x\n\tinstall = b.install\npkgname = x-docs\n"), Ok(vec![script("two"), None]));
        assert_eq!(said("pkgbase = x\n\tinstall = a.install\npkgname = x\n\tinstall = b.install\npkgname = x-docs\n"), Ok(vec![script("two"), script("one \n")]));
        assert_eq!(said("pkgbase = x\n\tinstall = a.install\npkgname = x\npkgname = x-docs\n\tinstall = \n"), Ok(vec![script("one \n"), None]));
        assert!(said("pkgbase = x\n\tinstall = empty\n").unwrap_err().contains("empty"));
        assert!(said("pkgbase = x\n\tinstall = gone\n").is_err());
    }

    #[test]
    fn a_name_that_looks_like_another_is_refused_early() {
        for (name, clear) in [("hook", true), ("my hook", true), ("a+b@1:2_[x].patch", true), ("hook ", false), (" hook", false), ("my  hook", false), ("hook\t", false), ("hook\n", false), ("hook\u{a0}", false), ("hook\u{200b}", false), ("hоok", false), ("", false)] {
            assert_eq!(is_clear(name), clear, "{name:?}");
            if !name.is_empty() {
                let (old, mut new) = real("lazydocker-bin");
                new.tree.insert(name.into(), "100644 blob 9".into());
                assert_eq!(fixed_rules(&old, &new).is_ok(), clear, "{name:?}");
            }
        }
    }

    const GOOD: &str = "https://github.com/a/b/x-1.tar.gz";

    #[test]
    fn every_download_has_one_plain_name() {
        let sum = "0".repeat(64);
        let said = |sources: &[&str]| {
            let text: String = sources.iter().map(|s| format!("source = {s}\nsha256sums = {sum}\n")).collect();
            let i = info(&format!("{text}source_x86_64 = more::{GOOD}\nsha256sums_x86_64 = {sum}\nsource_armv7h = https://a.example/b/c/d\n"));
            downloads(&i, &[("own.patch".to_owned(), String::new())].into()).map(|all| all.iter().map(|(name, (from, _))| format!("{name} {from}")).collect::<Vec<_>>())
        };
        // What the package brings itself and what is for other computers is not downloaded.
        assert_eq!(said(&["own.patch", GOOD, &format!("y z::{GOOD}")]).unwrap(), [format!("more {GOOD}"), format!("x-1.tar.gz {GOOD}"), format!("y z {GOOD}")]);
        // As makepkg calls it; the part after # never leaves this computer.
        assert_eq!(said(&[&format!("{GOOD}#v2")]).unwrap()[1], format!("x-1.tar.gz#v2 {GOOD}"));
        for bad in ["own.patch::", "more::", "../x::", "a/b::", "..::", ".::", "::", "x\u{a0}y::", "x  y::"] {
            assert!(said(&[&format!("{bad}{GOOD}")]).unwrap_err().contains("does not handle"), "{bad:?}");
        }
    }

    /// Blocker 2 of a27: the build gets exactly the judged files.
    #[test]
    fn only_what_was_announced_goes_to_the_build() {
        let text = b"what the maker put there\n";
        let sums = ["/usr/bin/sha256sum", "/usr/bin/b2sum"].map(|p| {
            let d = tempfile::tempdir().unwrap();
            fs::write(d.path().join("x"), text).unwrap();
            sum_of(p, &ordinary(&d.path().join("x")).unwrap()).unwrap()
        });
        let said = |b2: &str, put: &dyn Fn(&Path)| {
            let d = tempfile::tempdir().unwrap();
            let got = d.path().join("got");
            fs::create_dir(&got).unwrap();
            put(&got);
            let i = info(&format!("source = {GOOD}\nsha256sums = {}\nb2sums = {b2}\n", sums[0].to_uppercase()));
            as_announced(&downloads(&i, &BTreeMap::new()).unwrap(), &got)
        };
        let good = |got: &Path| fs::write(got.join("x-1.tar.gz"), text).unwrap();
        assert_eq!(said(&sums[1], &good), Ok(()));
        // Every checksum has to fit, not only one.
        assert!(said(&"0".repeat(128), &good).unwrap_err().contains("not the file that was announced"));
        assert!(said(&sums[1], &|_| {}).is_err());
        assert!(said(&sums[1], &|got| fs::write(got.join("x-1.tar.gz"), "another").unwrap()).is_err());
        assert!(said(&sums[1], &|got| {
            good(got);
            fs::write(got.join("PKGBUILD"), "").unwrap();
        }).unwrap_err().contains("not announced"));
        assert!(said(&sums[1], &|got| {
            good(got);
            fs::rename(got.join("x-1.tar.gz"), got.with_file_name("elsewhere")).unwrap();
            std::os::unix::fs::symlink("../elsewhere", got.join("x-1.tar.gz")).unwrap();
        }).is_err());
    }

    #[test]
    fn whatever_has_the_internet_sees_nothing_and_whatever_builds_has_none() {
        let (build, load) = (closed_off(Path::new("/w"), &["makepkg"]).join(" "), loader(Path::new("/w/got"), "x", GOOD).join(" "));
        assert!(build.contains("--unshare-all") && !build.contains("--share-net"));
        assert!(load.contains("--share-net") && load.contains("--bind /w/got /got") && load.matches("/w/").count() == 1 && load.ends_with(&format!("-o /got/x -- {GOOD}")));
    }

    #[test]
    fn the_first_test_version_waits_and_the_next_does_not() {
        let said = |from: &str, to: &str| no_first_test_version(from, to).is_ok();
        assert!(said("1.0-1", "1.1-1") && said("1.1rc1-1", "1.1rc2-1") && said("1:1.0.3alpha-1", "1:1.0.4alpha-1") && said("1.1beta1-1", "1.1-1") && said("1.1beta1-1", "1.1rc1-1"));
        assert!(!said("1.0-1", "1.1rc1-1") && !said("1.0-1", "1:1.1beta-1") && !said("1.1rc1-1", "1.2alpha-1"));
        assert!(no_first_test_version("1.0-1", "1.1beta-1").unwrap_err().contains("(beta)"));
    }

    fn cut_short(file: &Path) {
        let whole = fs::read(file).unwrap();
        fs::write(file, &whole[..whole.len() - 20]).unwrap();
    }

    #[test]
    fn only_a_whole_package_of_that_version_is_a_way_back() {
        let d = tempfile::tempdir().unwrap();
        let at = |name: &str| d.path().join(name);
        let found = |good: &dyn Fn(&Path, &str) -> bool| package_in(&[at("none"), at("")], "x", "1-1", good);
        let good = at("x-1-1-any.pkg.tar.zst");
        for other in ["x-1-1-any.pkg.tar.zst.part", "x-1-1-any.pkg.tar.zst.sig", "x-1-10-any.pkg.tar.zst"] {
            pack(&at(other), "x", "1-1");
        }
        assert_eq!(found(&|_, _| true), None);
        for (name, version) in [("x", "1-2"), ("y", "1-1")] {
            pack(&good, name, version);
            assert_eq!((found(&|_, _| true), found(&holds)), (Some(good.clone()), None));
        }
        pack(&good, "x", "1-1");
        assert_eq!(found(&holds), Some(good.clone()));
        // Once more right before the backup.
        let mut plan = done(&[], Outcome::Running).plan;
        assert_eq!(can_go_back(&plan, std::slice::from_ref(&good)), Ok(()));
        assert!(can_go_back(&plan, &[]).is_err());
        cut_short(&good);
        assert_eq!((found(&holds), can_go_back(&plan, std::slice::from_ref(&good))), (None, Err(LIST_CHANGED.into())));
        // Only what this app installs by itself.
        plan.steps.clear();
        assert_eq!(can_go_back(&plan, &[good]), Ok(()));
    }

    #[test]
    fn going_back_uses_the_saved_package_files() {
        let dir = tempfile::tempdir().unwrap();
        let files = ["00-wps-office-11.1-2-x86_64.pkg.tar.zst", "01-wps-office-mime-11.1-2-x86_64.pkg.tar.zst"];
        let [a, b] = files.map(|f| dir.path().join(f));
        let saved = |names: &[&str]| fs::write(dir.path().join("index.json"), serde_json::to_string(&names.iter().map(|n| (*n, "/a")).collect::<BTreeMap<_, _>>()).unwrap()).unwrap();
        pack(&a, "wps-office", "11.1-2");
        pack(&b, "wps-office-mime", "11.1-2");
        saved(&files);
        let mut item = new_item("aur", "wps-office", "WPS");
        item.installed = Some("11.1-2".into());
        let old = Transaction { id: "1".into(), plan: new_plan(&item, Action::Update, None, vec![]), started: 0, finished: None, outcome: Outcome::Done, backup: Some(dir.path().into()) };
        let plan = plan_back(&item, &old).unwrap();
        let check = plan.check.unwrap();
        assert_eq!(check.argv.join(" "), "/usr/bin/pacman -Q -- wps-office wps-office-mime");
        assert_eq!(check.contains.unwrap(), "wps-office 11.1-2\nwps-office-mime 11.1-2");
        let sum = run_ok(&["sha256sum", &a.display().to_string()], 20).unwrap()[..64].to_owned();
        assert!(matches!(&plan.steps[1], Step::Admin(Admin::Install { files, .. }) if files[0] == (a, sum)));
        let refused = || plan_back(&item, &old).unwrap_err();
        // Another package or version inside, one that is cut off, one that is not finished, and one that is gone.
        for (name, version) in [("wps-office", "11.1-2"), ("wps-office-mime", "11.1-3")] {
            pack(&b, name, version);
            assert!(refused().contains("not the version it was saved as"), "{name} {version}");
        }
        pack(&b, "wps-office-mime", "11.1-2");
        cut_short(&b);
        assert!(refused().contains("damaged"));
        fs::remove_file(&b).unwrap();
        assert!(refused().contains("incomplete"));
        let part = format!("{}.part", files[1]);
        pack(&dir.path().join(&part), "wps-office-mime", "11.1-2");
        saved(&[files[0], &part]);
        assert!(refused().contains("damaged"));
        // A name that would be two lines in a list of names.
        let odd = format!("{}\nx", files[0]);
        fs::write(dir.path().join(&odd), "").unwrap();
        saved(&[&odd]);
        assert!(refused().contains("a name this app does not handle"));
    }
}
