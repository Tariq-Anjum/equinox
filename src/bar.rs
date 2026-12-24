//! The icon in the Noctalia bar: the small file it reads, and switching it on and off. The icon itself is in packaging/noctalia.
use crate::engine::state_dir;
use crate::model::*;
use crate::policy::Known;
use crate::util::{Held, home, now, run, write_atomic};
use crate::window::state::{Place, place};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

/// A sign of life during a run. The widget waits for two of them and a half (`SIGN` there) before it takes the run for broken off:
/// one item can take many minutes without a word, and a crash leaves nobody who could correct the file.
const BEAT: Duration = Duration::from_secs(60);

/// Only counts, names of programs and times.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Shown {
    /// Of this format. The widget shows nothing for one it does not know.
    version: u32,
    written: i64,
    /// Time of the last full check.
    checked: i64,
    /// All that this app can look up, and how many of them are up to date.
    programs: usize,
    current: usize,
    ready: usize,
    /// For the owner.
    waiting: usize,
    not_checked: Vec<String>,
    running: Option<Running>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Running {
    pub done: usize,
    pub total: usize,
    /// What is being worked on, or nothing.
    pub name: String,
}

impl Shown {
    pub fn new(scan: &Scan, opinions: &BTreeMap<String, Opinion>, past: &[Transaction]) -> Self {
        let all = Known { items: &scan.items, opinions, approve: true, past, now: now() };
        // What nobody looks after or can look up can never be up to date, so it would keep the ring open for ever.
        let known = || scan.items.iter().filter(|i| i.stage != Stage::Space && i.status != Status::NotManaged && !i.never_checked());
        let at = |want: Place| known().filter(|i| place(i, &all) == want).count();
        let single = scan.items.iter().filter(|i| matches!(i.status, Status::CannotCheck(_)) && !i.never_checked()).map(|i| i.name.clone());
        Self {
            version: 1,
            written: 0,
            checked: scan.finished,
            programs: known().count() + scan.problems.len(),
            current: at(Place::Current),
            ready: at(Place::Ready),
            waiting: at(Place::Decide),
            not_checked: scan.problems.iter().map(|(source, _)| source.clone()).chain(single).collect(),
            running: None,
        }
    }

    /// Leaves the file alone while a run in another window tells it how far it is.
    pub fn save(self, file: &Path) {
        if let Some(_mine) = turn(file) {
            self.write(file);
        }
    }

    /// Only the icon depends on it, so a full disk is no reason to stop anything.
    fn write(mut self, file: &Path) {
        self.written = now();
        if let Ok(text) = serde_json::to_string(&self) {
            drop(write_atomic(file, &text));
        }
    }
}

/// Whoever holds this writes the file. The lock of the run is not enough: it is free while a round asks for the password or takes its second look.
fn turn(file: &Path) -> Option<Held> {
    std::fs::create_dir_all(file.parent()?).ok()?;
    Held::take(File::create(file.with_extension("lock")).ok()?)
}

pub fn file() -> PathBuf {
    state_dir().join("status.json")
}

/// Keeps the file fresh while a run goes on. Dropped at its end; whoever ends it writes what is true then.
pub struct Live {
    tell: Option<Sender<Running>>,
    thread: Option<JoinHandle<()>>,
}

impl Live {
    /// `last`: what the last check found. It counts again when the run breaks off.
    pub fn start(file: PathBuf, last: Shown, first: Running) -> Self {
        Self::with_beat(file, last, first, BEAT)
    }

    fn with_beat(file: PathBuf, last: Shown, mut running: Running, beat: Duration) -> Self {
        let (tell, heard) = channel();
        let thread = std::thread::spawn(move || {
            let mut mine = None;
            loop {
                mine = mine.or_else(|| turn(&file));
                if mine.is_some() {
                    Shown { running: Some(running.clone()), ..last.clone() }.write(&file);
                }
                match heard.recv_timeout(beat) {
                    Ok(newer) => running = newer,
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        });
        Self { tell: Some(tell), thread: Some(thread) }
    }

    pub fn tell(&self, running: Running) {
        if let Some(tell) = &self.tell {
            drop(tell.send(running));
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.tell.take();
        // So that it does not write over what comes after.
        if let Some(thread) = self.thread.take() {
            drop(thread.join());
        }
    }
}

// ---- the switch -----------------------------------------------------------

const FILES: [(&str, &str); 3] = [
    ("install.sh", include_str!("../packaging/noctalia/install.sh")),
    ("plugin.toml", include_str!("../packaging/noctalia/plugin.toml")),
    ("widget.luau", include_str!("../packaging/noctalia/widget.luau")),
];

/// Why the icon cannot be had here.
pub fn missing() -> Option<String> {
    too_old(run(&["noctalia", "--version"], 10).ok().filter(|r| r.code == 0).map(|r| r.out).as_deref())
}

fn too_old(said: Option<&str>) -> Option<String> {
    let version = said.and_then(crate::util::find_version);
    match version {
        None => Some("It needs the Noctalia shell, and that is not on this computer.".into()),
        Some(v) if crate::util::compare(&v, "5.8").is_lt() => Some(format!("It needs Noctalia 5.8 or newer. Here is {v}.")),
        Some(_) => None,
    }
}

/// Also when it is only half there: then switching it off clears the rest.
pub fn is_on() -> bool {
    let dir = |name: &str, usual: &str| std::env::var_os(name).filter(|d| !d.is_empty()).map_or_else(|| home().join(usual), PathBuf::from);
    dir("XDG_CONFIG_HOME", ".config").join("noctalia/update-all.toml").exists() || dir("XDG_DATA_HOME", ".local/share").join("noctalia/plugins/update-all/plugin.toml").exists()
}

/// Runs the script that comes with this program. Its words are the answer, also when it did not work.
pub fn switch(on: bool) -> Result<String> {
    let dir = state_dir().join("bar/script");
    for (name, text) in FILES {
        write_atomic(&dir.join(name), text)?;
    }
    let script = dir.join("install.sh").display().to_string();
    let argv = [&["bash", script.as_str()][..], if on { &[] } else { &["--remove"] }].concat();
    // Longer than all its questions together may take when the shell is slow: cut off in the middle it could not put things right.
    let r = run(&argv, 900)?;
    let said = format!("{}{}", r.out, r.err).trim().to_owned();
    if r.code == 0 { Ok(said) } else { Err(said) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::tests::update;

    fn scan() -> Scan {
        let with = |id: &str, change: &dyn Fn(&mut Item)| {
            let mut i = update("npm", id);
            i.name = id.into();
            change(&mut i);
            i
        };
        let items = vec![
            with("ready", &|_| {}),
            with("against", &|_| {}),
            with("mine", &|i| i.stage = Stage::Decide),
            with("fresh", &|i| i.advice = Advice::Wait),
            with("fine", &|i| i.status = Status::Current),
            with("silent", &|i| i.status = Status::CannotCheck("/home/me/secret is gone".into())),
            // As Grok: there is no way to look it up, so nothing failed.
            with("never", &|i| {
                i.status = Status::CannotCheck("The newest version is unknown.".into());
                i.meta.insert(FEED.into(), "none:The newest version is unknown.".into());
            }),
            with("nobody", &|i| i.status = Status::NotManaged),
            with("space", &|i| i.stage = Stage::Space),
        ];
        Scan { finished: 77, items, problems: vec![("System".into(), "no answer from host.example".into())] }
    }

    fn shown() -> Shown {
        let scan = scan();
        let against = scan.items.iter().find(|i| i.name == "against").unwrap();
        let opinion = Opinion { verdict: Verdict::Wait, at: now(), ..crate::policy::tests::fine(against) };
        Shown::new(&scan, &[(against.id.clone(), opinion)].into(), &[])
    }

    #[test]
    fn only_counts_names_and_times_are_written() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("status.json");
        shown().save(&file);
        let mut v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert!((now() - v["written"].as_i64().unwrap()).abs() < 5);
        v["written"] = 0.into();
        // Every field there is. A new one has to be harmless too.
        assert_eq!(v, serde_json::json!({
            "version": 1, "written": 0, "checked": 77, "programs": 7, "current": 1, "ready": 1, "waiting": 2,
            "not_checked": ["System", "silent"], "running": null
        }));
        // With its lock, which is empty.
        assert_eq!((std::fs::read_dir(dir.path()).unwrap().count(), std::fs::metadata(dir.path().join("status.lock")).unwrap().len()), (2, 0));
    }

    #[test]
    fn a_second_window_leaves_the_progress_of_a_run_alone() {
        let dir = tempfile::tempdir().unwrap();
        // The first start of all: the folder is not there yet.
        let file = dir.path().join("new/status.json");
        let read = || serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&file).unwrap_or_default()).unwrap_or_default();
        let until = |name: &str| assert!((0..500).any(|_| read()["running"]["name"] == name || { std::thread::sleep(Duration::from_millis(10)); false }), "{name}: {}", read());
        let run = |name: &str| Live::with_beat(file.clone(), shown(), Running { done: 0, total: 1, name: name.into() }, Duration::from_millis(20));
        let first = run("first");
        until("first");
        // A check in the second window is done, and then it even starts a run.
        shown().save(&file);
        assert_eq!(read()["running"]["name"], "first");
        let second = run("second");
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(read()["running"]["name"], "first");
        // The first one is over: now the other one has its turn, and after that a check again.
        drop(first);
        until("second");
        drop(second);
        shown().save(&file);
        assert!(read()["running"].is_null() && read()["checked"] == 77);
    }

    #[test]
    fn a_run_gives_signs_until_it_ends() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("status.json");
        let read = || serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&file).unwrap_or_default()).unwrap_or_default();
        let until = |what: &str, f: &dyn Fn() -> bool| assert!((0..500).any(|_| f() || { std::thread::sleep(Duration::from_millis(10)); false }), "{what}: {}", read());
        let at = |done, name: &str| Running { done, total: 2, name: name.into() };
        let live = Live::with_beat(file.clone(), shown(), at(0, ""), Duration::from_millis(50));
        until("the start", &|| read()["running"] == serde_json::json!({"done": 0, "total": 2, "name": ""}));
        live.tell(at(1, "npm"));
        until("the second", &|| read()["running"]["name"] == "npm" && read()["ready"] == 1);
        // Nothing happens, and still there is a sign.
        std::fs::remove_file(&file).unwrap();
        until("a sign", &|| read()["running"]["done"] == 1);
        drop(live);
        // Nobody writes any more.
        std::fs::remove_file(&file).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(!file.exists());
        let widget = FILES[2].1.lines().find_map(|l| l.strip_prefix("local SIGN = ")).unwrap().parse::<u64>().unwrap();
        assert!((BEAT * 2..BEAT * 3).contains(&Duration::from_secs(widget)));
    }

    #[test]
    fn the_icon_needs_a_new_enough_shell() {
        assert_eq!(too_old(Some("noctalia v5.8.0 (v5.8.0)\n")), None);
        assert_eq!(too_old(Some("noctalia v5.10.1 (v5.10.1)\n")), None);
        assert!(too_old(Some("noctalia v5.7.9 (v5.7.9)\n")).unwrap().contains("Here is 5.7.9"));
        assert!(too_old(Some("?")).is_some() && too_old(None).unwrap().contains("not on this computer"));
    }
}
