//! Planning, policy and execution. No user interface here.
use crate::admin;
use crate::model::*;
use crate::policy::{self, Prefs};
use crate::sources::{self, Ctx, catalog};
use crate::util::*;
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, IsTerminal, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::{Duration, Instant};

const LOG_LIMIT: usize = 1_000_000;
const BACKUPS_KEPT: usize = 2;
/// A command that says nothing for this long is treated as frozen.
const SILENCE: Duration = Duration::from_secs(20 * 60);

/// Results of a step that installed and removed nothing.
pub const LIST_CHANGED: &str = "The list of changes is not the one you saw any more, so nothing was installed or removed. It needs another look.";
pub const ASKED: &str = "The system asked something that this app does not answer for you, so nothing was installed or removed. It asked:";
/// Not a result of its own step: the system's list changed before this one had its turn. Checked again, it can run with the same password.
pub const NOT_STARTED: &str = "The list of system changes is another one now, so this was not started yet.";
/// Neither the command's end nor the package database says what happened.
pub(crate) const LOST: &str = "The connection to the system was lost, and it could not be confirmed that the change finished.";
const MEANWHILE: &str = "Something changed in the meantime, so this was stopped. Check again first.";

type Emit<'a> = &'a (dyn Fn(Event) + Sync);
/// Gets administrator rights from the owner, once per run.
type Unlock<'a> = &'a dyn Fn() -> Result<()>;

pub(crate) fn state_dir() -> PathBuf {
    std::env::var_os("UPDATE_ALL_STATE").map_or_else(|| home().join(".local/state/update-all"), PathBuf::from)
}

/// Backups are large. A link called `saved` in the state folder sends them to another disk, while that disk is there.
pub(crate) fn data_dir() -> PathBuf {
    kept_in(state_dir())
}

fn kept_in(state: PathBuf) -> PathBuf {
    fs::canonicalize(state.join("saved")).ok().filter(|d| d.is_dir()).unwrap_or(state)
}

fn prefs_file() -> PathBuf {
    state_dir().join("choices.json")
}

pub(crate) fn load_prefs() -> Result<Prefs> {
    match fs::read_to_string(prefs_file()) {
        Ok(t) => serde_json::from_str(&t).map_err(|e| format!("Your saved choices could not be read ({}): {e}", prefs_file().display())),
        Err(_) => Ok(Prefs::default()),
    }
}

pub(crate) fn change_prefs(change: impl FnOnce(&mut Prefs)) -> Result<Prefs> {
    let mut p = load_prefs()?;
    change(&mut p);
    write_atomic(&prefs_file(), &serde_json::to_string_pretty(&p).map_err(|e| e.to_string())?)?;
    Ok(p)
}

/// Looks at everything. Changes nothing. Blocks; call from a worker thread.
pub fn scan(on: Emit) -> Scan {
    scan_some(on, None)
}

/// Like `scan`, but only the source that owns `id` when one is given.
pub fn scan_some(on: Emit, id: Option<&str>) -> Scan {
    let prefix = id.map(|i| i.split(':').next().unwrap_or(i));
    if history().iter().any(|t| t.outcome == Outcome::Running) && lock().map(|_held| settle(on)).is_err() {
        on(Event::Output { line: "Another update is still running.".into() });
    }
    let chosen: Vec<_> = sources::ALL.iter().filter(|(_, p, _)| prefix.is_none_or(|x| x == *p)).collect();
    on(Event::ScanStarted { sources: chosen.iter().map(|(n, ..)| (*n).to_owned()).collect() });
    let mut scan = Scan::default();
    let prefs = load_prefs().unwrap_or_else(|e| {
        scan.problems.push(("Your choices".into(), e));
        Prefs::default()
    });
    let ctx = Ctx { now: now(), prefs, running: processes() };
    let results: Vec<_> = std::thread::scope(|s| {
        let jobs: Vec<_> = chosen
            .iter()
            .map(|(name, _, look)| {
                let ctx = &ctx;
                s.spawn(move || {
                    let r = look(ctx);
                    let (found, problem) = match &r {
                        Ok(i) => (i.len(), None),
                        Err(e) => (0, Some(e.clone())),
                    };
                    on(Event::SourceDone { source: (*name).into(), found, problem });
                    r
                })
            })
            .collect();
        jobs.into_iter().map(|j| j.join().unwrap_or_else(|_| Err("This check stopped unexpectedly.".into()))).collect()
    });
    for ((name, ..), result) in chosen.iter().zip(results) {
        match result {
            Ok(items) => scan.items.extend(items),
            Err(e) => scan.problems.push(((*name).into(), e)),
        }
    }
    let past = history();
    let gone = removed(&past, &scan, prefix);
    scan.items.extend(gone);
    for item in &mut scan.items {
        policy::finish(item, &ctx.prefs);
        // Going back needs either an older version to choose or a saved copy.
        let has_backup = saved_copy(&past, item, None, &complete).is_some();
        let older = item.installed.as_deref().is_some_and(|i| item.candidates.iter().any(|c| item.rules().compare(&c.version, i).is_lt()));
        let from_store = older && !item.meta.contains_key("latest_only") && item.actions.contains(&Action::Update);
        let special = matches!(item.source.as_str(), "rustup" | "flatpak") && previous(&past, item).is_some();
        if (special || has_backup) && !item.actions.contains(&Action::Rollback) {
            item.actions.push(Action::Rollback);
        }
        if !(has_backup || from_store || special) {
            item.actions.retain(|a| *a != Action::Rollback);
        }
    }
    scan.finished = now();
    scan
}

/// Newest saved copy of exactly `version`, or of another version than the installed one. Copies of an unknown version come last.
fn saved_copy<'a>(past: &'a [Transaction], item: &Item, version: Option<&str>, usable: &dyn Fn(&Path) -> bool) -> Option<&'a Transaction> {
    let good = good_copies(copies(past, &item.id), &item.id, usable);
    let copies = fullest(&good);
    let known = copies.iter().find(|t| match version {
        Some(v) => t.plan.from.as_deref() == Some(v),
        None => t.plan.from.is_some() && t.plan.from != item.installed,
    });
    known.or_else(|| copies.iter().find(|t| version.is_none() && t.plan.from.is_none())).copied()
}

/// Every readable saved copy of an item with the places it holds, newest first.
fn copies<'a>(past: &'a [Transaction], id: &str) -> Vec<Copy<'a>> {
    past.iter().filter(|t| t.plan.item == id).filter_map(|t| Some((t, saved_files(t.backup.as_ref()?).ok()?.into_values().collect()))).collect()
}

type Copy<'a> = (&'a Transaction, Vec<PathBuf>);

/// `usable` is `complete` for a quick look and `intact` before anything depends on it.
fn good_copies<'a>(all: Vec<Copy<'a>>, id: &str, usable: &dyn Fn(&Path) -> bool) -> Vec<Copy<'a>> {
    all.into_iter().filter(|(t, _)| t.backup.as_ref().is_some_and(|b| catalog::has_program(id, b) && usable(b))).collect()
}

/// The copies worth going back to, newest first. A copy that misses files another copy of the same version has does not count.
fn fullest<'a>(good: &[Copy<'a>]) -> Vec<&'a Transaction> {
    let fuller = |t: &Transaction, files: &Vec<PathBuf>| {
        good.iter().any(|(o, more)| t.plan.from.is_some() && o.plan.from == t.plan.from && more.len() > files.len() && files.iter().all(|f| more.contains(f)))
    };
    good.iter().filter(|(t, files)| !fuller(t, files)).map(|(t, _)| *t).collect()
}

/// Tools this app removed. They are no longer on disk, so only the history can offer them back.
fn removed(past: &[Transaction], scan: &Scan, prefix: Option<&str>) -> Vec<Item> {
    let mut seen: Vec<&str> = scan.items.iter().map(|i| i.id.as_str()).collect();
    let mut found = vec![];
    for t in past.iter().filter(|t| t.outcome == Outcome::Done) {
        let (source, key) = t.plan.item.split_once(':').unwrap_or_default();
        if seen.contains(&t.plan.item.as_str()) || prefix.is_some_and(|p| p != source) {
            continue;
        }
        seen.push(&t.plan.item);
        let mut item = sources::new_item(source, key, &t.plan.name);
        if t.plan.action == Action::Uninstall && saved_copy(past, &item, None, &complete).is_some() {
            item.reasons.push("You removed this. The saved copy can still be put back.".into());
            item.undo = "It can be removed again.".into();
            found.push(item);
        }
    }
    found
}

/// Version before the last successful change.
fn previous(past: &[Transaction], item: &Item) -> Option<String> {
    past.iter()
        .find(|t| t.plan.item == item.id && t.outcome == Outcome::Done && matches!(t.plan.action, Action::Update | Action::Rollback))
        .and_then(|t| t.plan.from.clone())
        .filter(|f| Some(f) != item.installed.as_ref())
}

/// Turns a wish into exact steps. Changes nothing. `target` is needed for Update; for Rollback `None` means the previous version.
pub fn plan(item: &Item, action: Action, target: Option<&Candidate>) -> Result<Plan> {
    let installed = item.installed.as_deref().unwrap_or("");
    if action == Action::Update {
        let target = target.or(item.target.as_ref());
        if let (Some(t), false) = (target, item.candidates.is_empty()) {
            if item.rules().compare(&t.version, installed).is_lt() {
                return plan(item, Action::Rollback, Some(t));
            }
            let newest = item.candidates.iter().find(|c| c.channel <= item.channel);
            if item.meta.contains_key("latest_only") && newest.is_some_and(|n| n.version != t.version) {
                return Err(format!("{} can only move to its newest version.", item.name));
            }
        }
        return sources::plan(item, action, target);
    }
    if action != Action::Rollback {
        return sources::plan(item, action, None);
    }
    if target.is_some_and(|t| t.version == installed) {
        return Err(format!("{} {installed} is already installed.", item.name));
    }
    let past = history();
    // Rust's own way back is a download; its copy only helps when an update fails.
    let copy = saved_copy(&past, item, target.map(|v| v.version.as_str()), &intact).filter(|_| item.source != "rustup");
    if let ("aur", Some(t)) = (item.source.as_str(), copy) {
        return sources::aur::plan_back(item, t);
    }
    if let Some(t) = copy {
        // What is there now is copied first, so going back never destroys anything.
        let mut steps = catalog::plan(item, Action::Backup, None)?.steps;
        steps.push(Step::Restore { transaction: t.id.clone() });
        let mut p = sources::new_plan(item, action, t.plan.from.clone(), steps);
        p.check = catalog::check_for(&item.id, t.plan.from.as_deref());
        p.busy = t.plan.busy.clone();
        p.warnings = vec!["The saved copy of the program is put back. Settings it changed by itself may stay changed.".into()];
        p.warnings.extend(copy_warnings(&past, t, p.check.as_ref().is_none_or(|c| c.argv[0] == "test")));
        return Ok(p);
    }
    if item.source != "rustup" && saved_copy(&past, item, target.map(|v| v.version.as_str()), &complete).is_some() {
        return Err("The saved copy is damaged, so it cannot be put back.".into());
    }
    let back = previous(&past, item);
    if item.source == "flatpak" {
        let build = back.as_deref().and_then(|b| b.split("build ").nth(1)).ok_or("No earlier build is known.")?;
        return sources::flatpak::plan_back(item, build.trim_end_matches(')'));
    }
    let choice = target
        .cloned()
        .or_else(|| back.map(|version| Candidate { channel: item.rules().channel(&version), version, published: None }))
        .or_else(|| item.candidates.iter().find(|c| c.channel <= item.channel && item.rules().compare(&c.version, installed).is_lt()).cloned());
    let mut p = sources::plan(item, action, choice.as_ref())?;
    p.warnings = vec!["Settings changed by the newer version may stay changed.".into()];
    Ok(p)
}

/// What the owner should know before this copy is put back.
fn copy_warnings(past: &[Transaction], t: &Transaction, unchecked: bool) -> Vec<String> {
    let all = copies(past, &t.plan.item);
    let held = all.iter().find(|(o, _)| o.id == t.id).map_or(&[][..], |(_, files)| files);
    let mut told: Vec<String> = catalog::missing(&t.plan.item, held).iter().map(|f| format!("{} was not there when this copy was made, so it is not put back.", f.display())).collect();
    let newer = all.iter().take_while(|(o, _)| o.id != t.id).find(|(o, _)| t.plan.from.is_some() && o.plan.from == t.plan.from);
    if let Some(b) = newer.and_then(|(o, _)| o.backup.as_ref()) {
        told.push(format!("A newer copy of this version misses some files, so the complete one is used. Later changes of yours may be in {}.", b.display()));
    }
    if unchecked {
        told.push("This program cannot say its version, so try it yourself afterwards.".into());
    }
    told
}

/// Keep the installed version until released again.
pub fn set_hold(id: &str, hold: bool) -> Result<()> {
    change_prefs(|p| {
        p.holds.retain(|h| h != id);
        if hold {
            p.holds.push(id.into());
        }
    })
    .map(|_| ())
}

/// From now on exactly this server is asked about the git folders that come from it.
pub fn allow_server(host: &str) -> Result<()> {
    change_prefs(|p| {
        if !p.servers.iter().any(|s| s.eq_ignore_ascii_case(host)) {
            p.servers.push(host.into());
        }
    })
    .map(|_| ())
}

/// Hide only this version; a newer one shows up again.
pub fn skip_version(id: &str, version: &str) -> Result<()> {
    change_prefs(|p| {
        p.skipped.insert(id.into(), version.into());
    })
    .map(|_| ())
}

/// Remembers the channel and returns the item re-assessed for it.
pub fn set_channel(item: &Item, channel: Channel) -> Result<Item> {
    if item.candidates.is_empty() {
        return Err("This item has no other versions to choose from.".into());
    }
    let prefs = change_prefs(|p| {
        p.channels.insert(item.id.clone(), channel);
    })?;
    let mut item = item.clone();
    policy::assess(&mut item, &prefs, now());
    policy::finish(&mut item, &prefs);
    Ok(item)
}

// ---- transactions ---------------------------------------------------------

fn tx_dir() -> PathBuf {
    state_dir().join("history")
}

fn save(t: &Transaction) -> Result<()> {
    write_atomic(&tx_dir().join(format!("{}.json", t.id)), &serde_json::to_string_pretty(t).map_err(|e| e.to_string())?)
}

/// Newest first.
pub fn history() -> Vec<Transaction> {
    let mut all: Vec<Transaction> = fs::read_dir(tx_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_str(&fs::read_to_string(e.path()).ok()?).ok())
        .collect();
    all.sort_by(|a, b| b.id.cmp(&a.id));
    all
}

fn is_system(plan: &Plan) -> bool {
    plan.item.starts_with("system:")
}

/// The part of a run a plan belongs to, see `in_order`.
fn part(plan: &Plan) -> u8 {
    match plan {
        p if is_system(p) => 0,
        p if admin::needed(p) => 1,
        p if p.steps.iter().any(|s| matches!(s, Step::Terminal { .. })) => 2,
        _ => 3,
    }
}

/// Ids of a plan and of everything it needs, over any number of steps, as far as `plans` says.
fn all_it_needs<'a>(plan: &'a Plan, plans: &'a [Plan]) -> Vec<&'a str> {
    let mut all = vec![plan.item.as_str()];
    let mut n = 0;
    while n < all.len() {
        let needs = plans.iter().filter(|p| p.item == all[n]).flat_map(|p| &p.needs).map(|(id, _)| id.as_str());
        let new: Vec<&str> = needs.filter(|id| !all.contains(id)).collect();
        all.extend(new);
        n += 1;
    }
    all
}

/// The system, then whatever else needs rights, then terminal windows, then the rest. So no program from outside the signed stores runs while the password counts.
/// Within each of these parts whatever another one needs goes first.
pub fn in_order(plans: &mut [Plan]) {
    // Whatever is needed needs less itself, so counting puts it first. Those that need each other have the same number and stay side by side.
    let place: BTreeMap<String, (u8, usize)> = plans.iter().map(|p| (p.item.clone(), (part(p), all_it_needs(p, plans).len()))).collect();
    plans.sort_by_key(|p| place.get(&p.item).copied());
}

/// Every reason of `lacks` starts like this.
const NEEDS: &str = "It needs ";

/// Why a plan is left alone because of what it needs. `all`: every plan of the run, so that who belongs to a circle is the same from the first to the last.
/// Whatever is needed over any number of steps must not have failed, also behind something that is done: of a circle nobody goes on after a failure.
fn lacks(plan: &Plan, done: &[Transaction], all: &[Plan]) -> Option<String> {
    let mut needs: Vec<&(String, String)> = plan.needs.iter().collect();
    let mut n = 0;
    while n < needs.len() {
        let (id, name) = needs[n];
        n += 1;
        let there = all.iter().find(|p| p.item == *id);
        let outcome = done.iter().rfind(|t| t.plan.item == *id).map(|t| &t.outcome);
        let why = match outcome {
            _ if *id == plan.item => continue,
            Some(Outcome::Done) => String::new(),
            // Another look is taken at both.
            Some(Outcome::Skipped(why)) if why == LIST_CHANGED || why == NOT_STARTED => return Some(NOT_STARTED.into()),
            Some(Outcome::Skipped(_)) => format!("{name} first, and that was left alone."),
            Some(_) => format!("{name} first, and that did not work."),
            None => match there {
                None => format!("{name} first, and that is not part of this run."),
                Some(p) if !all_it_needs(p, all).contains(&plan.item.as_str()) => format!("{name} first. {name} comes later in this run, so this one goes next time."),
                Some(p) if part(p) != part(plan) => format!("{name}, and {name} needs this one. They cannot go together in one run, so do them one by one."),
                Some(_) => String::new(),
            },
        };
        if !why.is_empty() {
            return Some(format!("{NEEDS}{why}"));
        }
        let new: Vec<_> = there.iter().flat_map(|p| &p.needs).filter(|need| !needs.contains(need)).collect();
        needs.extend(new);
    }
    None
}

/// Why a plan is left alone after a system update with this result.
fn left_alone(plan: &Plan, system: &Outcome) -> Option<&'static str> {
    match system {
        Outcome::Done => (admin::needed(plan) && plan.before.is_none()).then_some("The system was just updated. Check for updates again before changing this."),
        Outcome::Skipped(why) if why == LIST_CHANGED => Some(NOT_STARTED),
        // The package lists can be newer now than what is installed, also when it only waited for something: a try before this one has fetched them.
        // Community packages would be built and installed with those.
        Outcome::Skipped(why) if why.starts_with(ASKED) || why.starts_with(NEEDS) => (admin::needed(plan) || plan.item.starts_with("aur:")).then_some("The system has to be updated first, so this was left alone."),
        _ => Some("The system update did not finish, so this was left alone."),
    }
}

/// Runs plans one by one, see `in_order` and `left_alone`. `stop` ends the run after the current item.
/// `rights` are given up before the first plan that needs none; otherwise the caller ends them. `Err`: the owner gave none, so nothing was started or recorded.
pub fn execute(mut plans: Vec<Plan>, on: Emit, stop: &AtomicBool, unlock: Unlock, rights: &mut admin::Rights) -> Result<Vec<Transaction>> {
    in_order(&mut plans);
    let total = plans.len();
    // Milliseconds, so two quick runs never share an id.
    let start = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let mut done: Vec<Transaction> = vec![];
    let lock = lock();
    let mut blocked = lock.as_ref().err().cloned();
    let mut system: Option<Outcome> = None;
    if blocked.is_none() {
        settle(on);
        if !stop.load(Relaxed) && plans.iter().any(admin::needed) {
            rights.keep();
            if !admin::ready() {
                unlock()?;
            }
        }
    }
    let all = plans.clone();
    for (index, plan) in plans.into_iter().enumerate() {
        // Read before the item is announced, because "after this one" includes the one the owner sees.
        let stopped = stop.load(Relaxed);
        on(Event::Started { index, total, name: plan.name.clone() });
        let mut t = Transaction { id: format!("{start}-{index:03}"), plan, started: now(), finished: None, outcome: Outcome::Running, backup: None };
        let mut left = blocked.clone().or_else(|| left_alone(&t.plan, system.as_ref()?).map(str::to_owned)).or_else(|| lacks(&t.plan, &done, &all));
        if stopped {
            left = Some("You stopped the run.".into());
        } else if left.is_none() && admin::needed(&t.plan) {
            rights.keep();
        } else if left.is_none() {
            blocked = rights.end().err();
            left.clone_from(&blocked);
        }
        t.outcome = left.map_or_else(|| perform(&mut t, on, unlock), Outcome::Skipped);
        t.finished = Some(now());
        if let Err(e) = save(&t) {
            on(Event::Output { line: e });
        }
        if is_system(&t.plan) {
            system = Some(t.outcome.clone());
        }
        if t.outcome == Outcome::Done {
            forget_old_backups(&t.plan.item);
        }
        on(Event::Finished { transaction: Box::new(t.clone()) });
        done.push(t);
    }
    Ok(done)
}

/// Only one run at a time, so with the lock held anything still marked as running was interrupted.
fn settle(on: Emit) {
    for mut t in history().into_iter().filter(|t| t.outcome == Outcome::Running) {
        if admin::needed(&t.plan) && admin::over() != Some(true) {
            on(Event::Output { line: format!("The last change is still finishing: {}. Waiting for it.", t.plan.name) });
            while admin::over() != Some(true) {
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        t.outcome = settled(&t.plan);
        // A build that was cut off leaves much behind.
        if let Err(e) = clear(&data_dir().join("work").join(&t.id)) {
            on(Event::Output { line: e });
        }
        if let Err(e) = save(&t) {
            on(Event::Output { line: e });
        }
    }
}

/// Done only when the package database proves every change. Nothing else can prove it, and no saved command is run to find out.
fn settled(plan: &Plan) -> Outcome {
    let mut changes = plan.steps.iter().filter(|s| !harmless(s)).peekable();
    let proven = changes.peek().is_some() && changes.all(|s| matches!(s, Step::Admin(a) if admin::happened(a) == Some(true)));
    let system = !is_system(plan) || plan.check.as_ref().and_then(system_check).is_some_and(|r| r.is_ok());
    if proven && system { Outcome::Done } else { Outcome::Unknown }
}

/// Changes nothing that is installed.
fn harmless(step: &Step) -> bool {
    matches!(step, Step::Run { argv, .. } if sources::flatpak::only_downloads(argv)) || matches!(step, Step::Backup { .. } | Step::Fetch { .. } | Step::Unpack { .. } | Step::Expect { .. } | Step::Newest { .. } | Step::Verify { .. } | Step::Bring(_))
}

/// The check of a system update, done right here: the program file of this app could have been replaced since it started.
fn system_check(c: &Check) -> Option<Result<()>> {
    match &c.argv[..] {
        [_, what, start] if what == "check-system" => Some(sources::pacman::check_system(start)),
        _ => None,
    }
}

fn lock() -> Result<Held> {
    fs::create_dir_all(state_dir()).map_err(|e| e.to_string())?;
    let f = fs::File::create(state_dir().join("lock")).map_err(|e| e.to_string())?;
    Held::take(f).ok_or_else(|| "Another update is already running.".into())
}

struct Work<'a> {
    id: String,
    dir: PathBuf,
    log: fs::File,
    written: usize,
    on: Emit<'a>,
}

impl Work<'_> {
    fn say(&mut self, line: &str) {
        let line = &without_sign_in(line);
        if self.written < LOG_LIMIT {
            self.written += line.len() + 1;
            let _ = writeln!(self.log, "{line}");
        }
        (self.on)(Event::Output { line: line.to_owned() });
    }
}

fn perform(t: &mut Transaction, on: Emit, unlock: Unlock) -> Outcome {
    let busy = using(&t.plan.busy, &processes());
    if !busy.is_empty() {
        return Outcome::Skipped("It is running. Close it first.".into());
    }
    if t.plan.before.as_ref().is_some_and(|c| check(c).is_err()) {
        return Outcome::Skipped("It is no longer the version this list was made for. Check for updates again first.".into());
    }
    // The password stops counting when the computer slept in the meantime.
    if admin::needed(&t.plan) && !admin::ready() && let Err(e) = unlock() {
        return Outcome::Skipped(e);
    }
    // Write down what will happen before anything happens.
    if let Err(e) = save(t) {
        return Outcome::Failed(e);
    }
    let dir = data_dir().join("work").join(&t.id);
    // What is built in there is installed later, so nobody else gets in.
    let private = |d: &Path| fs::create_dir_all(data_dir().join("work")).and_then(|()| fs::DirBuilder::new().mode(0o700).create(d));
    let log = private(&dir).and_then(|()| fs::File::create(tx_dir().join(format!("{}.log", t.id))));
    let log = match log {
        Ok(f) => f,
        Err(e) => return Outcome::Failed(format!("Could not prepare the update: {e}")),
    };
    let mut w = Work { id: t.id.clone(), dir: dir.clone(), log, written: 0, on };
    let outcome = attempt(t, &mut w, unlock);
    if let Err(e) = clear(&dir) {
        w.say(&e);
    }
    outcome
}

/// Deletes a folder of this app's own, if it is there.
pub(crate) fn clear(dir: &Path) -> Result<()> {
    if !dir.exists() || fs::remove_dir_all(dir).is_ok() {
        return Ok(());
    }
    // A closed-off copy leaves a locked folder behind.
    let opened = run(&["chmod", "-R", "u+rwX", "--", &dir.display().to_string()], 60);
    opened.and_then(|_| fs::remove_dir_all(dir).map_err(|e| e.to_string())).map_err(|e| format!("The work folder could not be cleared ({e}): {}", dir.display()))
}

fn attempt(t: &mut Transaction, w: &mut Work, unlock: Unlock) -> Outcome {
    let (mut changed, mut closed) = (false, false);
    let mut failure = None;
    for (at, step) in t.plan.steps.clone().into_iter().enumerate() {
        let harmless = harmless(&step);
        // Without a whole copy there is no way back, so nothing is changed.
        let result = t.backup.as_deref().filter(|_| !harmless).map_or(Ok(()), must_be_intact);
        let result = result.and_then(|()| match &step {
            Step::Backup { paths } => {
                let to = data_dir().join("backups").join(&t.id);
                w.say("Saving a copy first");
                sources::aur::can_go_back(&t.plan, paths)?;
                backup(paths, &to).map(|()| t.backup = Some(to)).and_then(|()| save(t))
            }
            Step::Terminal { .. } => terminal(t, w).map(|answer| closed = answer.is_none()),
            Step::Admin(Admin::Install { list, built_from: Some(from), .. }) => build_and_install(t, at, from, list, w, unlock),
            Step::Admin(admin) => with_rights(admin, w),
            _ => {
                changed |= !harmless;
                simple(&step, w)
            }
        });
        if closed {
            return Outcome::Unknown;
        }
        if let Err(e) = result {
            w.say(&e);
            if e == LIST_CHANGED || e.starts_with(ASKED) {
                return Outcome::Skipped(e);
            }
            if e == LOST {
                return Outcome::Unknown;
            }
            // The store or the maker offers something else now than what was looked at, or does not answer.
            let compared = matches!(step, Step::Newest { .. });
            if !changed && (compared || e == MEANWHILE && t.plan.item.starts_with("flatpak:")) {
                return Outcome::Skipped(if e == MEANWHILE { LIST_CHANGED.into() } else { e });
            }
            failure = Some(e);
            break;
        }
    }
    let failure = failure.or_else(|| t.plan.check.as_ref().and_then(|c| check(c).err()));
    let Some(why) = failure else { return Outcome::Done };
    match &t.backup {
        Some(copy) if changed && t.plan.action == Action::Update => put_back(&t.plan, copy, why, w),
        _ => Outcome::Failed(why),
    }
}

fn with_rights(admin: &Admin, w: &mut Work) -> Result<()> {
    let on = w.on;
    admin::carry_out(admin, on, &mut |line| w.say(line))
}

/// Builds the packages of the step at `at` closed off, writes the files down in that step and installs them.
fn build_and_install(t: &mut Transaction, at: usize, from: &Recipe, list: &[String], w: &mut Work, unlock: Unlock) -> Result<()> {
    w.say("Building it closed off. This can take a while");
    let dir = w.dir.clone();
    let built = sources::aur::build(from, list, &dir, &mut |argv| stream(argv, None, w).inspect_err(|e| w.say(e)))?;
    if !built.others.is_empty() {
        w.say(&format!("Built along, but not installed: {}", built.others.join(", ")));
    }
    let saved = t.backup.as_deref().ok_or("There is no saved copy of the installed version.")?;
    let old: Vec<PathBuf> = saved_files(saved)?.into_keys().map(|name| saved.join(name)).collect();
    sources::aur::no_new_powers(&old, t.plan.from.as_deref().unwrap_or(""), &built.files, t.plan.to.as_deref().unwrap_or(""))?;
    let install = Admin::Install { files: built.files.clone(), list: list.to_vec(), built_from: Some(from.clone()) };
    t.plan.steps[at] = Step::Admin(install.clone());
    save(t)?;
    // A build can take long enough for the computer to sleep in between.
    if !admin::ready() {
        unlock()?;
    }
    with_rights(&install, w)?;
    if let Err(e) = sources::aur::keep(&t.plan.item, &built.files) {
        w.say(&format!("The new package file could not be kept for a later way back: {e}"));
    }
    Ok(())
}

/// After an update that did not work.
fn put_back(plan: &Plan, copy: &Path, why: String, w: &mut Work) -> Outcome {
    w.say("That did not work. Putting the earlier version back");
    if let Err(e) = restore(copy) {
        return Outcome::Failed(format!("{why} Putting the earlier version back also failed: {e}. The copy is in {}.", copy.display()));
    }
    let back = plan.check.clone().map(|c| Check { contains: plan.from.clone(), ..c });
    match back.map(|c| check(&c)) {
        Some(Ok(())) => Outcome::RolledBack(why),
        _ => Outcome::Failed(format!("{why} The earlier version was put back, but we could not confirm that it works.")),
    }
}

fn check(c: &Check) -> Result<()> {
    if let Some(result) = system_check(c) {
        return result;
    }
    let argv: Vec<&str> = c.argv.iter().map(String::as_str).collect();
    let r = run(&argv, 60)?;
    let text = r.out + &r.err;
    match &c.contains {
        Some(want) if !says_version(&text, want) && !want.contains('.') => Err("It is not the one you saw that is installed now.".into()),
        Some(want) if !says_version(&text, want) => Err(format!("Version {want} was not found afterwards.")),
        _ if r.code != c.exit => Err(text.lines().rfind(|l| c.contains.is_none() && !l.trim().is_empty()).unwrap_or("The program does not start correctly.").into()),
        _ => Ok(()),
    }
}

/// The first version a program prints is its own, as in the scan: "1.0.0, 2.0.0 is available" is not 2.0.0. Nor is "installed=1.0.0 newest 2.0.0":
/// a number before it that cannot be read could be the real one.
// shortcut: a program that names the newer version first is misread; none in the catalog does (all run on 2026-12-22), look when adding one.
fn says_version(text: &str, want: &str) -> bool {
    if !is_version(want) {
        return contains_version(text, want);
    }
    let number = |w: &str| w.as_bytes().windows(3).any(|w| w[0].is_ascii_digit() && w[1] == b'.' && w[2].is_ascii_digit());
    let first = text.split(|c: char| c.is_whitespace() || "(),\"'/".contains(c)).find(|w| number(w));
    first.and_then(find_version).as_deref() == Some(want)
}

/// `1.2.3` must not match inside `11.2.3`, `1.2.34`, `1.2.3.4`, `1.2.3-beta` or `1.2.3rc1`.
fn contains_version(text: &str, want: &str) -> bool {
    text.match_indices(want).any(|(i, _)| {
        let mut after = text[i + want.len()..].chars();
        let ends = match after.next() {
            Some('.') => !after.next().is_some_and(|c| c.is_ascii_alphanumeric()),
            Some(c) => !(c.is_ascii_alphanumeric() || "-+_~".contains(c)),
            None => true,
        };
        ends && !text[..i].ends_with(|c: char| c.is_ascii_digit() || c == '.')
    })
}

fn simple(step: &Step, w: &mut Work) -> Result<()> {
    match step {
        Step::Run { argv, cwd } => {
            let place = |s: &str| s.replace("{work}", &w.dir.display().to_string());
            let argv: Vec<String> = argv.iter().map(|a| place(a)).collect();
            let cwd = cwd.as_ref().map(|c| PathBuf::from(place(&c.display().to_string())));
            stream(&argv, cwd.as_deref(), w)
        }
        Step::Verify { transaction } => must_be_intact(&saved_in(transaction)?),
        Step::Restore { transaction } => {
            let from = saved_in(transaction)?;
            must_be_intact(&from)?;
            nothing_lost(&from, saved_in(&w.id).ok().as_deref())?;
            restore(&from)
        }
        Step::Fetch { url, sha256, file } => {
            let to = w.dir.join(file);
            let to = to.to_str().ok_or("Bad file name.")?.to_owned();
            w.say(&format!("Downloading {file}"));
            run_ok(&["curl", "-fsSL", "--proto", "=https", "--proto-redir", "=https", "--max-redirs", "5", "--retry", "2", "-o", &to, url], 1800)
                .map_err(|_| "The download did not finish.")?;
            let sum = run_ok(&["sha256sum", "--", &to], 120)?;
            if sum.split_whitespace().next() != Some(sha256.as_str()) {
                return Err("The download does not match the maker's checksum. It was not used.".into());
            }
            Ok(())
        }
        Step::Unpack { file } => {
            let to = w.dir.join("unpacked");
            fs::create_dir_all(&to).map_err(|e| e.to_string())?;
            run_ok(&["tar", "-xzf", &w.dir.join(file).display().to_string(), "--no-same-owner", "-C", &to.display().to_string()], 300).map(|_| ())
        }
        Step::Swap { from, to } => swap(&w.dir.join(from), to),
        Step::Newest { item, channel, version } => {
            if sources::newest(item, *channel)? == *version { Ok(()) } else { Err(MEANWHILE.into()) }
        }
        Step::Expect { argv, cwd, prints } => {
            let mut full = vec!["/usr/bin/env".to_owned(), "-C".into(), cwd.display().to_string()];
            full.extend(argv.iter().cloned());
            let now = run_ok(&full.iter().map(String::as_str).collect::<Vec<_>>(), 60)?;
            if now.trim() == prints { Ok(()) } else { Err(MEANWHILE.into()) }
        }
        Step::Git { dir, args } => {
            let work = w.dir.display().to_string();
            let args: Vec<String> = args.iter().map(|a| a.replace("{work}", &work)).collect();
            w.say(&format!("$ git {}", args.join(" ")));
            sources::forward::quietly(Path::new(&dir.display().to_string().replace("{work}", &work)), &args)
        }
        Step::Bring(n) => {
            w.say(&format!("Fetching the new work from {}", n.at()));
            sources::forward::bring(n, &w.dir)
        }
        Step::Forward(n) => {
            w.say(&format!("Moving {} forward to {}", n.folder.display(), n.state));
            sources::forward::forward(n, &w.dir)
        }
        Step::Remove { paths } => {
            for p in paths {
                removable(p)?;
                let gone = if p.is_dir() && !p.is_symlink() { fs::remove_dir_all(p) } else { fs::remove_file(p) };
                gone.map_err(|e| format!("Could not remove {}: {e}", p.display()))?;
                w.say(&format!("Removed {}", p.display()));
            }
            Ok(())
        }
        Step::Backup { .. } | Step::Terminal { .. } | Step::Admin(_) => unreachable!("handled by attempt"),
    }
}

fn saved_in(transaction: &str) -> Result<PathBuf> {
    history().into_iter().find(|t| t.id == transaction).and_then(|t| t.backup).ok_or("The saved copy is gone.".into())
}

/// Only things at least two folders below home may ever be deleted, also after following links in the folders above them.
fn removable(p: &Path) -> Result<()> {
    let deep = |p: &Path, home: &Path| p.strip_prefix(home).is_ok_and(|r| r.components().count() >= 2);
    let plain = p.components().all(|c| !matches!(c, std::path::Component::ParentDir));
    let real = || Some(fs::canonicalize(p.parent()?).ok()?.join(p.file_name()?));
    let inside = || deep(&real()?, &fs::canonicalize(home()).ok()?).then_some(());
    if plain && deep(p, &home()) && inside().is_some() { Ok(()) } else { Err(format!("{} is outside the places this app may clear.", p.display())) }
}

fn stream(argv: &[String], cwd: Option<&Path>, w: &mut Work) -> Result<()> {
    w.say(&format!("$ {}", argv.join(" ")));
    let (reader, writer) = std::io::pipe().map_err(|e| e.to_string())?;
    let mut cmd = without_rights(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(writer.try_clone().map_err(|e| e.to_string())?)
        .stderr(writer)
        .env("NO_COLOR", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .process_group(0);
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    let mut child = cmd.spawn().map_err(|e| format!("Could not start {}: {e}", argv[0]))?;
    drop(cmd); // closes our copy of the pipe, so reading ends with the program
    let (send, lines) = channel();
    std::thread::spawn(move || BufReader::new(reader).split(b'\n').map_while(|l| l.ok()).try_for_each(|l| send.send(l)));
    let mut heard = Instant::now();
    let (mut ended, mut last) = (false, String::new());
    loop {
        match lines.recv_timeout(Duration::from_secs(1)) {
            Ok(line) => {
                heard = Instant::now();
                last = String::from_utf8_lossy(&line).rsplit('\r').next().unwrap_or("").to_owned();
                w.say(&last);
            }
            Err(RecvTimeoutError::Disconnected) if child.try_wait().is_ok_and(|s| s.is_some()) => break,
            // It closed its output but is still working, or frozen.
            Err(RecvTimeoutError::Disconnected) => std::thread::sleep(Duration::from_millis(50)),
            // The program is done, but something it started keeps the line open.
            Err(RecvTimeoutError::Timeout) if ended => break,
            Err(RecvTimeoutError::Timeout) => ended = child.try_wait().is_ok_and(|s| s.is_some()),
        }
        if heard.elapsed() > silence() {
            let _ = run(&["kill", "-KILL", "--", &format!("-{}", child.id())], 5);
            let _ = child.wait();
            return Err(format!("{} stopped answering and was ended.", argv[0].rsplit('/').next().unwrap_or("")));
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() { Ok(()) } else { Err(no_good(&argv[0], &last, status)) }
}

/// `last`: the last line it said.
fn no_good(program: &str, last: &str, status: std::process::ExitStatus) -> String {
    match program {
        "bwrap" if last.starts_with("bwrap: ") => "The closed-off copy could not be started, so nothing was tested or changed.".into(),
        "bwrap" => "The project's own checks found a problem.".into(),
        "cmp" => "The installed file is not the one that was checked.".into(),
        _ => format!("{} reported a problem ({status}).", program.rsplit('/').next().unwrap_or("")),
    }
}

fn silence() -> Duration {
    std::env::var("UPDATE_ALL_SILENCE").ok().and_then(|s| s.parse().ok()).map_or(SILENCE, Duration::from_secs)
}

// ---- files ----------------------------------------------------------------

fn copy(from: &Path, to: &Path) -> Result<()> {
    run_ok(&["cp", "-a", "--reflink=auto", "--", &from.display().to_string(), &to.display().to_string()], 1800).map(|_| ())
}

fn backup(paths: &[PathBuf], to: &Path) -> Result<()> {
    let need = dir_size(paths);
    fs::create_dir_all(to).map_err(|e| format!("Could not make the backup folder: {e}"))?;
    if sources::pacman::free_bytes(&to.display().to_string()) < need + 1_000_000_000 {
        return Err("There is not enough room for the backup.".into());
    }
    let mut index = BTreeMap::new();
    for (n, p) in paths.iter().enumerate() {
        // The name stays readable, because pacman wants its package files to keep theirs.
        let name = format!("{n:02}-{}", p.file_name().unwrap_or_default().to_string_lossy());
        copy(p, &to.join(&name))?;
        index.insert(name, p.clone());
    }
    write_atomic(&to.join("index.json"), &serde_json::to_string(&index).map_err(|e| e.to_string())?)?;
    write_atomic(&to.join(SUMS), &sums(to)?)?;
    write_atomic(&to.join(CONTENTS), &contents(to)?)
}

const CONTENTS: &str = "contents.txt";
const SUMS: &str = "sums.txt";

/// What `find` says about a saved copy, apart from the two lists themselves, in a fixed order.
fn list(copy: &Path, how: &[&str]) -> Result<String> {
    let dir = copy.display().to_string();
    let mut argv = vec!["env", "-C", &dir, "find", ".", "-mindepth", "1", "-not", "-path", "./contents.txt", "-not", "-path", "./sums.txt"];
    argv.extend(how);
    let text = run_ok(&argv, 1800)?;
    let mut lines: Vec<&str> = text.lines().collect();
    lines.sort_unstable();
    Ok(lines.join("\n"))
}

/// One line per saved file, folder and link, with sizes and link targets. Quick enough for every check for updates.
fn contents(copy: &Path) -> Result<String> {
    list(copy, &["(", "-type", "d", "-printf", "%P d\n", "-o", "-printf", "%P %y %s %l\n", ")"])
}

fn sums(copy: &Path) -> Result<String> {
    list(copy, &["-type", "f", "-exec", "sha256sum", "{}", "+"])
}

/// Nothing got lost from the saved copy since it was made.
fn complete(copy: &Path) -> bool {
    saved_files(copy).is_ok() && fs::read_to_string(copy.join(CONTENTS)).is_ok_and(|then| contents(copy) == Ok(then))
}

/// Nothing in it changed either. Reads everything, so only before the copy is relied on or cleared.
fn intact(copy: &Path) -> bool {
    complete(copy) && fs::read_to_string(copy.join(SUMS)).is_ok_and(|then| sums(copy) == Ok(then))
}

/// Saved name -> original place. Fails unless every saved file is still there.
pub fn saved_files(from: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let index: BTreeMap<String, PathBuf> =
        serde_json::from_str(&fs::read_to_string(from.join("index.json")).map_err(|_| "The saved copy is incomplete.")?).map_err(|e| e.to_string())?;
    if index.is_empty() || index.keys().any(|n| from.join(n).symlink_metadata().is_err()) {
        return Err("The saved copy is incomplete.".into());
    }
    Ok(index)
}

fn must_be_intact(copy: &Path) -> Result<()> {
    if intact(copy) { Ok(()) } else { Err(format!("The saved copy is damaged, so this was stopped. What is left of it is in {}.", copy.display())) }
}

/// Putting `from` back may only replace what was `saved` just before, or what is the same anyway.
/// Anything else belongs to another program by now.
fn nothing_lost(from: &Path, saved: Option<&Path>) -> Result<()> {
    let saved = saved.map(saved_files).transpose()?.unwrap_or_default();
    for (name, place) in saved_files(from)? {
        let kept = saved.values().any(|s| place == *s || !s.is_symlink() && place.starts_with(s));
        // `diff` takes a file and a folder for the same when the folder holds that file.
        let kind = |p: &Path| p.symlink_metadata().ok().map(|m| m.file_type());
        let same = || kind(&from.join(&name)) == kind(&place) && run(&["diff", "-rq", "--no-dereference", "--", &from.join(&name).display().to_string(), &place.display().to_string()], 600).is_ok_and(|r| r.code == 0);
        if place.symlink_metadata().is_ok() && !kept && !same() {
            return Err(format!("{} changed since this copy was made and may belong to another program now. Nothing was put back. Move it away first.", place.display()));
        }
    }
    Ok(())
}

fn restore(from: &Path) -> Result<()> {
    must_be_intact(from)?;
    let index = saved_files(from)?;
    index.iter().try_for_each(|(n, p)| swap(&from.join(n), p))
}

/// Copies next to the target first, then renames, so a crash never leaves half a program.
fn swap(from: &Path, to: &Path) -> Result<()> {
    let fail = |e: std::io::Error| format!("Could not replace {}: {e}", to.display());
    let name = to.file_name().ok_or("Bad path.")?.to_string_lossy();
    // Names nobody else uses, so a file that was already there is never touched.
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let ours = format!(".{name}.update-all-{}-{}-{}", now(), std::process::id(), COUNT.fetch_add(1, Relaxed));
    let (new, old) = (to.with_file_name(format!("{ours}.new")), to.with_file_name(format!("{ours}.old")));
    if new.symlink_metadata().is_ok() || old.symlink_metadata().is_ok() {
        return Err(format!("Could not replace {}: a temporary name is taken.", to.display()));
    }
    let clear = |p: &Path| if p.is_dir() && !p.is_symlink() { fs::remove_dir_all(p) } else { fs::remove_file(p) };
    fs::create_dir_all(to.parent().ok_or("Bad path.")?).map_err(fail)?;
    if let Err(e) = copy(from, &new) {
        let _ = clear(&new);
        return Err(e);
    }
    if new.is_file() && !new.is_symlink() {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&new, fs::Permissions::from_mode(0o755)).map_err(fail)?;
    }
    let had = to.symlink_metadata().is_ok();
    if had {
        fs::rename(to, &old).map_err(fail)?;
    }
    if let Err(e) = fs::rename(&new, to) {
        if had {
            let _ = fs::rename(&old, to);
        }
        let _ = clear(&new);
        return Err(fail(e));
    }
    let _ = clear(&old);
    Ok(())
}

fn forget_old_backups(id: &str) {
    let past = history();
    for b in superseded(&past, id, &intact) {
        let _ = fs::remove_dir_all(b);
    }
}

/// The copies that may go. Keeps the last ones whatever they hold, because they may have recent work in them, and the newest whole
/// copy of each of the last known versions, so repeated or unreadable copies never push out the earlier version.
/// Everything is read once: a copy that fails any check now is neither relied on nor cleared.
fn superseded<'a>(past: &'a [Transaction], id: &str, usable: &dyn Fn(&Path) -> bool) -> Vec<&'a Path> {
    let all = copies(past, id);
    let mut kept: Vec<&str> = all.iter().take(BACKUPS_KEPT).map(|(t, _)| t.id.as_str()).collect();
    let good = good_copies(all, id, usable);
    let mut versions: Vec<&Transaction> = vec![];
    for t in fullest(&good) {
        if versions.len() < BACKUPS_KEPT && t.plan.from.is_some() && versions.iter().all(|k| k.plan.from != t.plan.from) {
            versions.push(t);
        }
    }
    kept.extend(versions.iter().map(|t| t.id.as_str()));
    good.iter().filter(|(t, _)| !kept.contains(&t.id.as_str())).filter_map(|(t, _)| t.backup.as_deref()).collect()
}

// ---- terminal -------------------------------------------------------------

/// `Ok(None)` means the window closed before a result was written.
fn terminal(t: &Transaction, w: &mut Work) -> Result<Option<()>> {
    let result = tx_dir().join(format!("{}.result", w.id));
    let _ = fs::remove_file(&result);
    if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        run_in_terminal(&t.id, false)?;
    } else {
        let me = own_path()?;
        w.say("A terminal window opened. Answer its questions there.");
        let windows: [&[&str]; 3] = [&["/usr/bin/kitty", "--title", "Equinox"], &["/usr/bin/ghostty", "--gtk-single-instance=false", "-e"], &["/usr/bin/alacritty", "-e"]];
        let window = windows.iter().find(|w| Path::new(w[0]).exists()).ok_or("No terminal program was found.")?;
        // In a session of its own, because the password typed into the app counts for this one.
        Command::new("/usr/bin/setsid").arg("--wait").args(*window).args([&me, "terminal", &t.id]).stdin(Stdio::null()).stdout(Stdio::null()).status().map_err(|e| e.to_string())?;
    }
    let answer = fs::read_to_string(&result).ok();
    let _ = fs::remove_file(&result);
    match answer.as_deref() {
        Some("0") => Ok(Some(())),
        Some(_) => Err("The terminal step was cancelled or reported a problem.".into()),
        None => Ok(None),
    }
}

/// Runs inside the terminal window. Commands come from the saved transaction.
pub fn run_in_terminal(id: &str, pause: bool) -> Result<()> {
    let t = history().into_iter().find(|t| t.id == id && t.outcome == Outcome::Running).ok_or("This update is not waiting for a terminal.")?;
    let mut ok = true;
    for argv in t.plan.steps.iter().filter_map(|s| if let Step::Terminal { commands } = s { Some(commands) } else { None }).flatten() {
        println!("\n{}: {}\n", t.plan.name, argv.join(" "));
        ok = Command::new(&argv[0]).args(&argv[1..]).status().is_ok_and(|s| s.success());
        if !ok {
            break;
        }
    }
    write_atomic(&tx_dir().join(format!("{id}.result")), if ok { "0" } else { "1" })?;
    if pause {
        // The owner may act on what this window says, so it looks at the result first. The app looks again after it closes.
        let last = matches!(t.plan.steps.last(), Some(Step::Terminal { .. }));
        let checked = t.plan.check.as_ref().filter(|_| last).map_or(Ok(()), |c| {
            println!("\nChecking the result.");
            check(c)
        });
        let word = match checked {
            Err(e) => e,
            _ if !ok => "This did not finish.".into(),
            _ if last => "Done.".into(),
            _ => "This part is done.".into(),
        };
        println!("\n{word}\nPress Enter to close this window.");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[test]
    fn saved_copies_follow_the_link_while_its_disk_is_there() {
        let (state, big) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let here = state.path().to_path_buf();
        assert_eq!(kept_in(here.clone()), here);
        std::os::unix::fs::symlink(big.path(), here.join("saved")).unwrap();
        assert_eq!(kept_in(here.clone()), fs::canonicalize(big.path()).unwrap());
        drop(big);
        assert_eq!(kept_in(here.clone()), here);
    }

    #[test]
    fn what_the_system_result_means_for_the_rest() {
        let plan = |id: &str, proof: bool, step: Step| {
            let (source, key) = id.split_once(':').unwrap();
            let mut p = sources::new_plan(&sources::new_item(source, key, key), Action::Update, None, vec![step]);
            p.before = proof.then(Check::default);
            p
        };
        let (run, window, admin) = (|| Step::Run { argv: vec![], cwd: None }, || Step::Terminal { commands: vec![] }, || Step::Admin(Admin::OldPackages));
        let mut plans = vec![
            plan("npm:a", true, run()), plan("aur:b", true, window()), plan("space:c", false, admin()), plan("tool:d", false, run()), plan("aur:e", true, admin()), plan("space:f", false, window()),
            plan("system:g", false, admin()),
        ];
        in_order(&mut plans);
        let go = |system: Outcome| plans[1..].iter().filter(|p| left_alone(p, &system).is_none()).map(|p| p.item.as_str()).collect::<Vec<_>>();
        assert_eq!(plans[0].item, "system:g");
        // All of them in their order, without those that need rights and have no proof.
        assert_eq!(go(Outcome::Done), ["aur:e", "aur:b", "space:f", "npm:a", "tool:d"]);
        for why in [format!("{ASKED} “x”"), format!("{NEEDS}npm first. npm comes later in this run, so this one goes next time.")] {
            assert_eq!(go(Outcome::Skipped(why)), ["space:f", "npm:a", "tool:d"]);
        }
        let none: [&str; 0] = [];
        for end in [Outcome::Skipped(LIST_CHANGED.into()), Outcome::Skipped("x".into()), Outcome::Failed("x".into()), Outcome::Unknown] {
            assert_eq!(go(end), none);
        }
        assert_eq!(left_alone(&plans[1], &Outcome::Skipped(LIST_CHANGED.into())), Some(NOT_STARTED));
    }

    #[test]
    fn what_is_needed_goes_first_and_takes_the_other_along() {
        let plan = |id: &str, needs: &[&str]| {
            let (source, key) = id.split_once(':').unwrap();
            let mut p = sources::new_plan(&sources::new_item(source, key, key), Action::Update, None, vec![]);
            p.needs = needs.iter().map(|n| ((*n).to_owned(), n.split(':').nth(1).unwrap().to_owned())).collect();
            p
        };
        let order = |mut plans: Vec<Plan>| {
            in_order(&mut plans);
            plans.into_iter().map(|p| p.item).collect::<Vec<_>>()
        };
        assert_eq!(order(vec![plan("npm:a", &["uv:c"]), plan("npm:b", &[]), plan("uv:c", &["tool:d"]), plan("tool:d", &[]), plan("system:s", &["npm:a"])]), ["system:s", "npm:b", "tool:d", "uv:c", "npm:a"]);
        // Two that need each other still go before what needs them.
        assert_eq!(order(vec![plan("npm:c", &["npm:a"]), plan("npm:a", &["npm:b"]), plan("npm:b", &["npm:a"])]).last().unwrap(), "npm:c");

        let ended = |outcome| [Transaction { id: "1".into(), plan: plan("tool:d", &[]), started: 0, finished: None, outcome, backup: None }];
        let why = |outcome| lacks(&plan("npm:a", &["tool:d"]), &ended(outcome), &[]).unwrap_or_default();
        assert_eq!(why(Outcome::Done), "");
        for (outcome, said) in [
            (Outcome::Failed("x".into()), "did not work"), (Outcome::RolledBack("x".into()), "did not work"), (Outcome::Unknown, "did not work"),
            (Outcome::Skipped("x".into()), "left alone"), (Outcome::Skipped(LIST_CHANGED.into()), NOT_STARTED),
        ] {
            assert!(why(outcome.clone()).contains(said), "{outcome:?}: {}", why(outcome.clone()));
        }
        assert!(lacks(&plan("npm:a", &["tool:d"]), &[], &[]).unwrap().contains("d first, and that is not part"));
        // What needs it too has the same turn. Anything else that still comes is too late, and so is a circle over two parts of a run.
        let with_rights = |mut p: Plan| {
            p.steps = vec![Step::Admin(Admin::OldPackages)];
            p
        };
        let first = |plan: &Plan, later: &[Plan]| lacks(plan, &[], later).unwrap_or_default();
        assert_eq!(first(&plan("npm:a", &["tool:d"]), &[plan("tool:d", &["npm:a"])]), "");
        assert_eq!(first(&with_rights(plan("aur:a", &["npm:x"])), &[plan("npm:x", &[])]), "It needs x first. x comes later in this run, so this one goes next time.");
        assert!(first(&with_rights(plan("aur:a", &["npm:x"])), &[plan("npm:x", &["aur:a"])]).contains("one by one"));
        // The other one of the circle needs something that failed, comes too late, or is not there.
        let circle = [plan("tool:b", &["npm:a", "tool:d"])];
        assert!(lacks(&plan("npm:a", &["tool:b"]), &ended(Outcome::Failed("x".into())), &circle).unwrap().contains("d first, and that did not work"));
        assert_eq!(lacks(&plan("npm:a", &["tool:b"]), &ended(Outcome::Done), &circle), None);
        assert!(first(&plan("npm:a", &["tool:b"]), &circle).contains("d first, and that is not part"));
        assert!(first(&with_rights(plan("aur:a", &["aur:b"])), &[with_rights(plan("aur:b", &["aur:a", "npm:x"])), plan("npm:x", &[])]).contains("x comes later"));
    }

    /// Every order of `0..n`.
    fn orders(n: usize) -> Vec<Vec<usize>> {
        if n == 0 {
            return vec![vec![]];
        }
        let put = |o: &Vec<usize>, at: usize| [&o[..at], &[n - 1], &o[at..]].concat();
        orders(n - 1).iter().flat_map(|o| (0..n).map(|at| put(o, at)).collect::<Vec<_>>()).collect()
    }

    /// The run without its commands. `fails`: the one that does not work.
    fn as_executed(mut all: Vec<Plan>, fails: &str) -> Vec<Transaction> {
        in_order(&mut all);
        let mut done: Vec<Transaction> = vec![];
        for p in &all {
            let outcome = match lacks(p, &done, &all) {
                Some(why) => Outcome::Skipped(why),
                None if p.item == fails => Outcome::Failed("x".into()),
                None => Outcome::Done,
            };
            done.push(Transaction { id: String::new(), plan: p.clone(), started: 0, finished: None, outcome, backup: None });
        }
        done
    }

    #[test]
    fn a_circle_of_any_length_stays_together() {
        // Each needs the next one; and the same with a shortcut through it.
        for (len, shortcut) in [(2, false), (3, false), (4, false), (4, true)] {
            let plan = |n: usize| {
                let mut p = sources::new_plan(&sources::new_item("npm", &n.to_string(), &n.to_string()), Action::Update, None, vec![]);
                let next = [Some((n + 1) % len), (shortcut && n == 0).then_some(2)];
                p.needs = next.iter().flatten().map(|n| (format!("npm:{n}"), n.to_string())).collect();
                p
            };
            for order in orders(len) {
                // Nobody fails, or one of them does.
                for fails in 0..=len {
                    let done = as_executed(order.iter().map(|n| plan(*n)).collect(), &format!("npm:{fails}"));
                    let failed = done.iter().position(|t| t.plan.item == format!("npm:{fails}")).unwrap_or(len);
                    let right = |(n, t): (usize, &Transaction)| if n < failed { t.outcome == Outcome::Done } else { matches!(&t.outcome, Outcome::Failed(_)) == (n == failed) && t.outcome != Outcome::Done };
                    assert!(done.iter().enumerate().all(right), "{order:?} {fails}: {:?}", done.iter().map(|t| (&t.plan.item, &t.outcome)).collect::<Vec<_>>());
                }
            }
        }
    }

    #[test]
    fn a_check_needs_one_clear_version() {
        for (text, want) in [
            ("tool 2.0.0", true), ("omp/2.0.0", true), ("v2.0.0", true), ("Tool v2.0.0 (2026.9.24)", true), ("aws-cli/2.0.0 Python/3.14.8", true), ("1.0.0, 2.0.0 is available", false),
            ("installed=2.0.1 compatible=2.0.0", false), ("installed=2.0.1 compatible 2.0.0", false), ("compatible=2.0.0", false), ("2.0.0-beta", false), ("2.0.0.1", false), ("", false),
        ] {
            assert_eq!(says_version(text, "2.0.0"), want, "{text}");
        }
        // A manager's list names the package too.
        assert!(says_version("/lib\n+-- a@1.0.0\n`-- b@2.0.0", "b@2.0.0") && !says_version("b@2.0.0-rc.1", "b@2.0.0"));
    }

    #[test]
    fn a_brief_read_failure_never_clears_the_only_earlier_version() {
        let dir = tempfile::tempdir().unwrap();
        // Newest first: twice the same version, then the only copy of the one before, then two older ones.
        let past: Vec<Transaction> = [("5", "2.0.0"), ("4", "2.0.0"), ("3", "1.0.0"), ("2", "1.0.0"), ("1", "0.9.0")]
            .iter()
            .map(|(id, from)| {
                let copy = dir.path().join(id);
                fs::create_dir(&copy).unwrap();
                fs::write(copy.join("00-x"), "x").unwrap();
                fs::write(copy.join("index.json"), r#"{"00-x":"/nowhere/x"}"#).unwrap();
                let plan = Plan {
                    item: "npm:x".into(), name: "x".into(), action: Action::Update, from: Some((*from).into()), to: None, steps: vec![], before: None, check: None,
                    warnings: vec![], undo: String::new(), busy: vec![], needs: vec![],
                };
                Transaction { id: (*id).into(), plan, started: 0, finished: None, outcome: Outcome::Done, backup: Some(copy) }
            })
            .collect();
        let names = |v: Vec<&Path>| v.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(names(superseded(&past, "npm:x", &|_| true)), ["2", "1"]);
        // The check of copy 3 fails: the next whole one takes its place and 3 itself stays.
        assert_eq!(names(superseded(&past, "npm:x", &|b| !b.ends_with("3"))), ["1"]);
        // The list of a copy cannot be read any more once the copies were checked: each is asked once, and the answer holds.
        let (asked, broken) = (RefCell::new(vec![]), Cell::new(false));
        let gone = superseded(&past, "npm:x", &|b| {
            asked.borrow_mut().push(b.to_path_buf());
            if b.ends_with("1") {
                broken.set(true);
                fs::rename(dir.path().join("3/index.json"), dir.path().join("3/away")).unwrap();
            }
            true
        });
        assert_eq!(names(gone), ["2", "1"]);
        assert!(broken.get() && asked.borrow().len() == 5);
        // The list cannot be read at the start: that copy is not touched, and the next one of its version is kept.
        assert_eq!(names(superseded(&past, "npm:x", &|_| true)), ["1"]);
    }
}
