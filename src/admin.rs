//! Administrator rights: the password, the few commands that get them, and pacman's questions.
use crate::engine::{ASKED, LIST_CHANGED, LOST, state_dir};
use crate::model::*;
use crate::sources::aur;
use crate::util::*;
use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Full paths everywhere, so that nothing in the home folder can take their place.
const SUDO: &str = "/usr/bin/sudo";
/// The fixed name also prevents a second one at the same time.
const UNIT: &str = "--unit=update-all-system";
/// An unfinished line that stays as it is for this long is taken for a question.
const PATIENCE: Duration = Duration::from_secs(60);

// ---- the password ---------------------------------------------------------

fn sudo(args: &[&str]) -> Command {
    let mut c = Command::new(SUDO);
    c.args(args).env("LC_ALL", "C").stdin(Stdio::null());
    c
}

/// Whether rights can be used without asking. Also makes the password count for longer.
pub fn ready() -> bool {
    ends_well(&mut sudo(&["-n", "-v"]))
}

const PROMPT: &str = "update-all asks";

/// Asks until the password is right. `ask` gets the number of wrong ones so far; `None` means the owner does not want to.
/// One sudo hears all tries: a new one for each would count every wrong password twice, and three counts lock the account.
pub fn unlock(ask: &dyn Fn(u32) -> Option<Password>) -> Result<()> {
    const NO: &str = "No password was given.";
    let mut first = Some(ask(0).ok_or(NO)?);
    // Not pipes: other programs of this user could read from those.
    let pair = UnixStream::pair().and_then(|(mine, theirs)| Ok((mine, theirs.try_clone()?, theirs)));
    let (mut mine, input, output) = pair.map_err(|e| e.to_string())?;
    let mut cmd = sudo(&["-S", "-p", PROMPT, "-v"]);
    let child = cmd.stdin(OwnedFd::from(input)).stdout(Stdio::null()).stderr(OwnedFd::from(output)).spawn();
    drop(cmd);
    let mut child = child.map_err(|e| format!("Could not ask for the rights: {e}"))?;
    let (mut said, mut tries, mut buf) = (String::new(), 0, [0; 1024]);
    while let Ok(n @ 1..) = mine.read(&mut buf) {
        said += &String::from_utf8_lossy(&buf[..n]);
        let Some(asked) = said.find(PROMPT) else { continue };
        said.drain(..asked + PROMPT.len());
        let Some(password) = first.take().or_else(|| ask(tries)) else {
            // Ending it any other way counts as one more wrong password.
            child.kill().and_then(|()| child.wait()).map_err(|e| e.to_string())?;
            return Err(NO.into());
        };
        // Fails only when sudo has ended, and then the next look says how.
        drop(mine.write_all(password.text().as_bytes()).and_then(|()| mine.write_all(b"\n")));
        tries += 1;
    }
    match child.wait().map_err(|e| e.to_string())?.success() {
        true if ready() => Ok(()),
        true => Err("This computer asks for the password at every single step, so this app cannot do it in one go.".into()),
        false if tries > 2 => Err("Too many wrong passwords. The computer now locks your password for about ten minutes; after that it works again.".into()),
        false if said.contains("timed out") => Err("It took too long to type the password.".into()),
        false => Err("This user may not change the system.".into()),
    }
}

/// For the command line: sudo asks by itself.
pub fn on_terminal() -> Result<()> {
    let asked = Command::new(SUDO).arg("-v").status();
    if asked.is_ok_and(|s| s.success()) && ready() { Ok(()) } else { Err("The password was not accepted.".into()) }
}

/// The rights of one run: the password counts from `keep` until `end` has confirmed that it does not any more.
#[derive(Default)]
pub struct Rights {
    refresh: Option<(Sender<()>, JoinHandle<()>)>,
    stuck: bool,
}

impl Rights {
    pub fn keep(&mut self) {
        self.refresh.get_or_insert_with(|| {
            let (end, ended) = channel();
            let refresh = move || {
                while ended.recv_timeout(Duration::from_secs(60)) == Err(RecvTimeoutError::Timeout) {
                    ready();
                }
            };
            (end, std::thread::spawn(refresh))
        });
    }

    pub fn kept(&self) -> bool {
        self.refresh.is_some()
    }

    /// `Err`: they may still be there, and that stays so. Then nothing else may be started, and the process has to end: the password only counts for that one.
    pub fn end(&mut self) -> Result<()> {
        if let Some((end, refresh)) = self.refresh.take() {
            drop(end);
            // Not judged by asking sudo afterwards: where it never asks for a password that always works.
            self.stuck |= refresh.join().is_err() || !ends_well(&mut sudo(&["-k"]));
        }
        if self.stuck { Err("The administrator rights could not be given up, so nothing more was started.".into()) } else { Ok(()) }
    }
}

impl Drop for Rights {
    fn drop(&mut self) {
        // The process ends here, and with it what was not given up.
        drop(self.end());
    }
}

fn ends_well(cmd: &mut Command) -> bool {
    cmd.output().is_ok_and(|o| o.status.success())
}

// ---- the commands ---------------------------------------------------------

pub fn needed(plan: &Plan) -> bool {
    plan.steps.iter().any(|s| matches!(s, Step::Admin(_)))
}

/// Copies the files to a place only the administrator can enter, checks them there and installs them from there.
/// The limits are for a file that was swapped for something endless.
const INSTALL: &str = r#"PATH=/usr/bin; d=$(mktemp -d /var/tmp/update-all.XXXXXX); trap 'rm -rf -- "$d"' EXIT
sums=$1; shift
(ulimit -f 4194304; exec timeout 300 cp --no-preserve=all -- "$@" "$d"); cd "$d"
sha256sum --check --strict --quiet <<<"$sums"
/usr/bin/pacman -U -- ./*"#;

/// The fixed command behind a step.
pub fn argv(admin: &Admin) -> Vec<String> {
    match admin {
        Admin::Upgrade { .. } => strings(&[PACMAN, "-Syu"]),
        Admin::Install { files, .. } => {
            let sums: Vec<String> = files.iter().map(|(f, sum)| format!("{sum}  {}", f.file_name().unwrap_or_default().display())).collect();
            [strings(&["/usr/bin/bash", "-euc", INSTALL, "update-all", &sums.join("\n")]), paths(files)].concat()
        }
        Admin::Remove { names, .. } => [strings(&[PACMAN, "-Rs", "--"]), names.clone()].concat(),
        Admin::OldPackages => strings(&["/usr/bin/paccache", "-rk2"]),
        Admin::FlatpakBack { reference, commit } => strings(&["/usr/bin/flatpak", "update", "--system", "--noninteractive", &format!("--commit={commit}"), "--", reference]),
    }
}

fn paths(files: &[(PathBuf, String)]) -> Vec<String> {
    files.iter().map(|(f, _)| f.display().to_string()).collect()
}

/// The same plan with its questions in a terminal window, for what this app does not answer itself.
pub fn by_hand(plan: &Plan) -> Plan {
    let mut plan = plan.clone();
    for step in &mut plan.steps {
        if let Step::Admin(admin) = step {
            let command = match admin {
                // The built files are gone by then.
                Admin::Install { list, built_from: Some(_), .. } => aur::by_paru(&list.iter().map(|l| aur::name_in(l)).collect::<Vec<_>>()),
                _ => [vec![SUDO.into()], argv(admin)].concat(),
            };
            *step = Step::Terminal { commands: vec![command] };
        }
    }
    plan
}

/// What pacman would change right now, as this user and without changing anything. Works while another pacman waits for its answer.
/// The store is part of it, because another one can offer the same name and version.
pub fn listed(admin: &Admin) -> Result<Vec<String>> {
    let (how, what, targets) = match admin {
        Admin::Upgrade { .. } => ("-Sup", "%r/%n %v", vec![]),
        Admin::Install { files, .. } => ("-Up", "%r/%n %v", paths(files)),
        Admin::Remove { names, .. } => ("-Rsp", "%n", names.clone()),
        _ => return Err("It has no list.".into()),
    };
    let full = [strings(&[PACMAN, how, "--print-format", what, "--"]), targets].concat();
    Ok(run_ok(&full.iter().map(String::as_str).collect::<Vec<_>>(), 60)?.lines().map(str::to_owned).collect())
}

fn approved(admin: &Admin) -> &[String] {
    match admin {
        Admin::Upgrade { list, .. } | Admin::Install { list, .. } | Admin::Remove { list, .. } => list,
        _ => &[],
    }
}

/// Whether the computer now has what this was for. `None` when the package database cannot tell.
pub fn happened(admin: &Admin) -> Option<bool> {
    let list = approved(admin);
    let gone = match admin {
        Admin::Upgrade { .. } | Admin::Install { .. } => false,
        Admin::Remove { .. } => true,
        _ => return None,
    };
    let now = run_ok(&[PACMAN, if gone { "-Qq" } else { "-Q" }], 20).ok()?;
    let now: std::collections::HashSet<&str> = now.lines().collect();
    Some(!list.is_empty() && list.iter().all(|p| now.contains(without_store(p)) != gone))
}

/// `extra/jq 1.8-1` -> `jq 1.8-1`
pub fn without_store(listed: &str) -> &str {
    listed.split_once('/').map_or(listed, |(_, package)| package)
}

/// Whether the last command from here is over. It goes on when the app is gone. `None`: the system gave no answer, as while its own parts are updated.
/// That proves nothing, so ask again.
pub fn over() -> Option<bool> {
    at_rest(&run(&["/usr/bin/systemctl", "is-active", &UNIT[7..]], 20).ok()?.out)
}

/// From the word `systemctl is-active` prints. Something that is not known any more is "inactive", too.
fn at_rest(said: &str) -> Option<bool> {
    let state = said.trim();
    if state.is_empty() { None } else { Some(matches!(state, "inactive" | "failed")) }
}

/// Carries out one command and answers its questions.
pub fn carry_out(admin: &Admin, on: &dyn Fn(Event), say: &mut dyn FnMut(&str)) -> Result<()> {
    if matches!(admin, Admin::Install { files, .. } if files.is_empty()) {
        return Err("There is nothing to install.".into());
    }
    let mut cmd = sudo(&["-n", "/usr/bin/systemd-run", "--quiet", "--pipe", "--wait", "--collect", UNIT, "--setenv=LC_ALL=C.UTF-8", "--setenv=HOME=/root", "--"]);
    cmd.args(argv(admin));
    say(&match admin {
        Admin::Install { files, .. } => format!("$ sudo pacman -U {}", paths(files).join(" ")),
        _ => format!("$ sudo {}", argv(admin).join(" ")),
    });
    converse(cmd, Talk::new(admin, &|| listed(admin), PATIENCE), on, say)
}

/// A file without a name, and none can be given to it. Questions are read from it, so no other program may write into it.
fn nameless() -> Result<File> {
    const TMPFILE_EXCL: i32 = 0o20_200_000 | 0o200;
    let open = |dir: &Path| OpenOptions::new().read(true).write(true).mode(0o600).custom_flags(TMPFILE_EXCL).open(dir);
    open(&state_dir()).or_else(|_| open(Path::new("/dev/shm"))).map_err(|e| format!("The answers of the system have no safe place: {e}"))
}

/// The command writes into a file, so nothing breaks when the app ends early.
fn converse(mut cmd: Command, mut talk: Talk, on: &dyn Fn(Event), say: &mut dyn FnMut(&str)) -> Result<()> {
    let text = nameless()?;
    let copy = || text.try_clone().map_err(|e| e.to_string());
    // Not a pipe: any program of this user could write its own answer into that.
    let (mine, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
    cmd.stdin(OwnedFd::from(theirs)).stdout(copy()?).stderr(copy()?);
    let child = cmd.spawn().map_err(|e| format!("Could not start it: {e}"))?;
    drop(cmd);
    talk.stdin = Some(mine);
    let ended_well = follow(child, &text, &over, &mut |new| talk.hear(new, on, say));
    talk.result(ended_well)
}

/// Reads along until the system has confirmed that the command is over, because nothing else may start before that. Whatever goes wrong here is no such proof.
/// Says whether it ended well, `None` when that is not known.
fn follow(mut child: Child, text: &File, over: &dyn Fn() -> Option<bool>, hear: &mut dyn FnMut(std::io::Result<&[u8]>)) -> Option<bool> {
    let (mut lost, mut place, mut buf) = (false, 0, [0; 8192]);
    loop {
        let ended = child.try_wait();
        let gone = !matches!(ended, Ok(None));
        let over = gone.then(over).flatten();
        // An update of the system's own parts can cut the line to a command that goes on. So its end is only the command's own
        // when the system confirms that at the first question. Without an answer nobody knows.
        lost |= gone && over != Some(true);
        let mut new = vec![];
        // Its own place: the command's writing moves the one they share.
        while let n @ 1.. = text.read_at(&mut buf, place).unwrap_or_else(|e| {
            hear(Err(e));
            0
        }) {
            new.extend(&buf[..n]);
            place += n as u64;
        }
        hear(Ok(&new));
        if over == Some(true) {
            return ended.ok().flatten().filter(|_| !lost).map(|s| s.success());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// What was said yes to.
#[derive(Debug, PartialEq)]
enum Yes {
    Whole,
    /// (old, new)
    Replacement(String, String),
    /// A damaged download goes.
    Damaged,
}

/// One conversation with a command: replacements first, then the whole change once, and after that only damaged files.
struct Talk<'a> {
    admin: &'a Admin,
    /// What pacman would change now.
    now: &'a dyn Fn() -> Result<Vec<String>>,
    patience: Duration,
    heard: Instant,
    /// Closing it means no to everything.
    stdin: Option<UnixStream>,
    refused: Option<String>,
    agreed: bool,
    replaced: BTreeSet<(String, String)>,
    /// How many packages pacman's own table has.
    table: Option<usize>,
    tail: Vec<u8>,
    /// The lines since the last ones that start with `::`, because some questions are longer than one line.
    context: Vec<String>,
    /// What the command itself said was wrong.
    error: Option<String>,
    /// Why it could not be heard any more. Says nothing about the command.
    unheard: Option<String>,
    count: Count,
}

impl<'a> Talk<'a> {
    fn new(admin: &'a Admin, now: &'a dyn Fn() -> Result<Vec<String>>, patience: Duration) -> Self {
        Talk {
            admin, now, patience, heard: Instant::now(), stdin: None, refused: None, agreed: false, replaced: BTreeSet::new(), table: None, tail: vec![], context: vec![], error: None,
            unheard: None, count: Count::default(),
        }
    }

    fn hear(&mut self, new: std::io::Result<&[u8]>, on: &dyn Fn(Event), say: &mut dyn FnMut(&str)) {
        let new = new.unwrap_or_else(|e| {
            // Its questions are not heard any more, so each gets a no. What was agreed on goes on to its end.
            if self.stdin.take().is_some() {
                self.unheard = Some(format!("what it said could not be read ({e})"));
            }
            &[]
        });
        if !new.is_empty() {
            self.heard = Instant::now();
        }
        self.tail.extend(new);
        while let Some(end) = self.tail.iter().position(|b| *b == b'\n') {
            let line = String::from_utf8_lossy(&self.tail.drain(..=end).collect::<Vec<_>>()).trim_end().to_owned();
            say(&line);
            self.note(line, on);
        }
        let tail = String::from_utf8_lossy(&self.tail).into_owned();
        if self.stdin.is_none() || tail.trim().is_empty() {
            return;
        }
        if is_question(&tail) {
            let verdict = self.answer(&tail);
            self.reply(&tail, verdict, say);
        } else if self.heard.elapsed() > self.patience {
            self.reply(&tail, Err(self.unknown(tail.trim())), say);
        }
    }

    fn note(&mut self, line: String, on: &dyn Fn(Event)) {
        if let Some((done, text)) = self.count.part(&line, approved(self.admin).len()) {
            on(Event::Part { done, text });
        }
        if let Some(e) = line.strip_prefix("error: ") {
            self.error = Some(e.to_owned());
        }
        // "Package (3)  Old Version  New Version" or "Packages (3) a-1  b-2  c-3 [removal]"
        if let Some(rest) = line.strip_prefix("Packages (").or_else(|| line.strip_prefix("Package (")) {
            self.table = rest.split(')').next().and_then(|n| n.parse().ok());
        }
        if line.starts_with("::") && !self.context.last().is_some_and(|l| l.starts_with("::")) {
            self.context.clear();
        }
        if self.context.len() < 20 {
            self.context.push(line);
        }
    }

    fn reply(&mut self, question: &str, verdict: Result<Yes>, say: &mut dyn FnMut(&str)) {
        // Said first, because the answer makes it go on.
        say(&format!("{question}{}", if verdict.is_ok() { "yes" } else { "no" }));
        self.tail.clear();
        let sent = verdict.is_ok() && self.stdin.as_mut().is_some_and(|s| s.write_all(b"y\n").is_ok());
        if !sent {
            self.stdin = None;
        }
        match verdict {
            Ok(Yes::Whole) => self.agreed = sent,
            Ok(Yes::Replacement(old, new)) => self.replaced.extend([(old, new)]),
            Ok(Yes::Damaged) => {}
            Err(why) => self.refused = Some(why),
        }
    }

    fn unknown(&self, text: &str) -> String {
        let text: String = text.chars().take(400).collect();
        if self.agreed { format!("In the middle of the change the system asked something that this app does not answer for you: “{text}”") } else { format!("{ASKED} “{text}”") }
    }

    /// Decides about one question. `Err`: no, and why.
    fn answer(&self, question: &str) -> Result<Yes> {
        let plain = question.trim_start_matches(":: ").trim_end().trim_end_matches("[Y/n]").trim_end_matches("[y/N]").trim_end();
        let last_step = match self.admin {
            Admin::Upgrade { .. } | Admin::Install { .. } => "Proceed with installation?",
            Admin::Remove { .. } => "Do you want to remove these packages?",
            _ => return Err(self.unknown(plain)),
        };
        if self.agreed {
            // Only the damaged download goes. The update then stops by itself.
            if plain == "Do you want to delete it?" && self.context.last().is_some_and(|l| l.starts_with(":: File ") && l.contains(" is corrupted")) {
                return Ok(Yes::Damaged);
            }
        } else if plain == last_step {
            let now = (self.now)().map_err(|e| self.unknown(&format!("{plain} (The list could not be compared: {e})")))?;
            return if self.is_approved(now) { Ok(Yes::Whole) } else { Err(LIST_CHANGED.into()) };
        } else if let (Admin::Upgrade { replaces, .. }, Some((old, new))) = (self.admin, plain.strip_prefix("Replace ").and_then(|r| r.trim_end_matches('?').split_once(" with "))) {
            let pair = (old.to_owned(), without_store(new).to_owned());
            if replaces.contains(&pair) && !self.replaced.contains(&pair) {
                return Ok(Yes::Replacement(pair.0, pair.1));
            }
        }
        if question.starts_with("::") && !plain.contains("above") {
            return Err(self.unknown(plain));
        }
        let before = self.context.iter().map(|l| l.trim_start_matches(":: ").trim()).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
        Err(self.unknown(&format!("{before} {plain}")))
    }

    /// Exactly the approved packages, and pacman's own table has no more and no less than those and what they replace.
    fn is_approved(&self, mut now: Vec<String>) -> bool {
        let mut then = approved(self.admin).to_vec();
        now.sort();
        then.sort();
        let go: BTreeSet<&String> = self.replaced.iter().map(|(old, _)| old).collect();
        !then.is_empty() && now == then && self.table == Some(then.len() + go.len())
    }

    /// The result once the command has ended.
    fn result(self, ended_well: Option<bool>) -> Result<()> {
        let has_list = !approved(self.admin).is_empty();
        if let Some(why) = self.refused {
            // What the computer has now counts more than a question at the end.
            let done = (self.agreed || !has_list) && happened(self.admin).unwrap_or(ended_well == Some(true));
            return match ended_well {
                _ if done => Ok(()),
                None if self.agreed || !has_list => Err(LOST.into()),
                _ => Err(why),
            };
        }
        match ended_well {
            Some(true) => {}
            Some(false) => return Err(self.error.or(self.unheard).map_or("The system reported a problem.".into(), |e| format!("The system reported a problem: {e}."))),
            // Whatever was said or not heard: only the package database can tell.
            None if happened(self.admin) == Some(true) => {}
            None => return Err(LOST.into()),
        }
        // pacman found nothing left to do, so this is not what was agreed on.
        if !self.agreed && has_list { Err(LIST_CHANGED.into()) } else { Ok(()) }
    }
}

/// A question is a last line without an end.
fn is_question(tail: &str) -> bool {
    let t = tail.trim_end();
    t.len() < tail.len() && (t.ends_with("[Y/n]") || t.ends_with("[y/N]") || t.ends_with("):") && t.contains("(default="))
}

/// How far pacman is, from its lines. Downloads count for the first part, then the packages, then what runs after them.
#[derive(Default)]
struct Count {
    /// Package lists are downloaded before; those do not count.
    packages: bool,
    loaded: usize,
    changed: usize,
}

impl Count {
    fn part(&mut self, line: &str, total: usize) -> Option<(f64, String)> {
        let share = |n: usize, all: usize| n.min(all) as f64 / all.max(1) as f64;
        let words = line.trim().trim_end_matches("...");
        self.packages |= line == ":: Retrieving packages...";
        if let Some(name) = line.strip_prefix(' ').and_then(|l| l.strip_suffix(" downloading...")).filter(|_| self.packages && self.changed == 0) {
            self.loaded += 1;
            return Some((0.4 * share(self.loaded, total), format!("Downloading {name}")));
        }
        let change = words.split_once(' ').filter(|(verb, name)| line.ends_with("...") && !name.contains(' ') && ["upgrading", "installing", "removing", "reinstalling", "downgrading"].contains(verb));
        if let Some((verb, name)) = change {
            self.changed += 1;
            let text = format!("{}{} {name}", verb[..1].to_uppercase(), &verb[1..]);
            return Some((0.4 + 0.4 * share(self.changed, total), text));
        }
        // (n/m) lines come before the change, too.
        let (n, rest) = line.strip_prefix('(').filter(|_| self.changed > 0)?.split_once('/')?;
        let (m, text) = rest.split_once(") ")?;
        Some((0.8 + 0.2 * share(n.trim().parse().ok()?, m.trim().parse().ok()?), text.trim_end_matches("...").to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upgrade() -> Admin {
        Admin::Upgrade { list: strings(&["r/b 2-1", "r/a 2-1"]), replaces: vec![("old".into(), "new".into())] }
    }

    #[test]
    fn a_question_is_an_unfinished_last_line() {
        for t in [":: Proceed with installation? [Y/n] ", ":: a-1 and b-1 are in conflict. Remove b? [y/N] ", "Enter a number (default=1): "] {
            assert!(is_question(t), "{t}");
        }
        for t in ["", "upgrading a...", ":: Proceed with installation? [Y/n]", ":: Proceed with inst", "loading (default) "] {
            assert!(!is_question(t), "{t}");
        }
    }

    type Now<'a> = &'a dyn Fn() -> Result<Vec<String>>;

    fn asked(admin: &Admin, context: &[&str], question: &str, now: Now, prepare: impl Fn(&mut Talk)) -> Result<Yes> {
        let mut talk = Talk::new(admin, now, PATIENCE);
        context.iter().for_each(|l| talk.note((*l).into(), &|_| {}));
        prepare(&mut talk);
        talk.answer(question)
    }

    #[test]
    fn only_the_approved_list_goes_ahead() {
        let ask = |admin: &Admin, q: &str, table: &str, now: Result<Vec<String>>| asked(admin, &[table], q, &|| now.clone(), |_| {});
        let (go, two, changed) = (":: Proceed with installation? [Y/n] ", "Package (2)  Old Version  New Version  Net Change", Err(LIST_CHANGED.to_owned()));
        let same = || Ok(strings(&["r/a 2-1", "r/b 2-1"]));
        assert_eq!(ask(&upgrade(), go, two, same()), Ok(Yes::Whole));
        assert_eq!(ask(&upgrade(), go, "Packages (2) a-2-1  b-2-1", same()), Ok(Yes::Whole));
        // The last one is the same package from another store.
        for other in [&["r/a 2-1"][..], &["r/a 2-1", "r/b 2-2"], &["r/a 2-1", "r/b 2-1", "r/c 1-1"], &[], &["r/a 2-1", "other/b 2-1"]] {
            assert_eq!(ask(&upgrade(), go, two, Ok(strings(other))), changed);
        }
        // pacman's own table has more, less, or cannot be read.
        for table in ["Package (3)  Old Version  New Version", "Packages (1) a-2-1", "Package (x)", "no table"] {
            assert_eq!(ask(&upgrade(), go, table, same()), changed, "{table}");
        }
        // One replacement was agreed to, so one more goes.
        let replaced = |t: &mut Talk| t.replaced.extend([("old".into(), "new".into())]);
        assert_eq!(asked(&upgrade(), &["Package (3)  Old"], go, &same, replaced), Ok(Yes::Whole));
        assert_eq!(asked(&upgrade(), &[two], go, &same, replaced), changed);
        assert_eq!(ask(&Admin::Upgrade { list: vec![], replaces: vec![] }, go, "Package (0)", Ok(vec![])), changed);
        assert!(ask(&upgrade(), go, two, Err("x".into())).unwrap_err().starts_with(ASKED));
        let remove = Admin::Remove { names: strings(&["a"]), list: strings(&["a", "dep"]) };
        let gone = ":: Do you want to remove these packages? [Y/n] ";
        assert_eq!(ask(&remove, gone, two, Ok(strings(&["dep", "a"]))), Ok(Yes::Whole));
        assert_eq!(ask(&remove, gone, two, Ok(strings(&["a"]))), changed);
        assert_eq!(ask(&remove, gone, "Package (3)", Ok(strings(&["dep", "a"]))), changed);
        // The last question of another command is not this one's.
        assert!(ask(&upgrade(), gone, two, same()).unwrap_err().starts_with(ASKED));
        assert!(ask(&Admin::OldPackages, go, two, Ok(vec![])).is_err());
    }

    #[test]
    fn every_other_question_is_answered_with_no() {
        let now = || Ok(strings(&["r/a 2-1", "r/b 2-1"]));
        let no = |context: &[&str], q: &str| asked(&upgrade(), context, q, &now, |_| {});
        let later = |context: &[&str], q: &str| asked(&upgrade(), context, q, &now, |t| t.agreed = true);
        let replace = ":: Replace old with extra/new? [Y/n] ";
        let yes = Yes::Replacement("old".into(), "new".into());
        assert_eq!(no(&[], replace), Ok(yes));
        assert_eq!(no(&[], ":: Replace old with extra/other? [Y/n] "), Err(format!("{ASKED} “Replace old with extra/other?”")));
        assert!(no(&[], ":: Replace other with extra/new? [Y/n] ").is_err());
        // Each only once and in its order.
        assert!(asked(&upgrade(), &[], replace, &now, |t| t.replaced.extend([("old".into(), "new".into())])).is_err());
        assert!(later(&[], replace).is_err() && later(&["Package (2)"], ":: Proceed with installation? [Y/n] ").is_err());
        let damaged = ":: File /var/cache/pacman/pkg/a-2-1.pkg.tar.zst is corrupted (invalid or corrupted package (checksum)).";
        assert_eq!(later(&[damaged], "Do you want to delete it? [Y/n] "), Ok(Yes::Damaged));
        assert!(no(&[damaged], "Do you want to delete it? [Y/n] ").is_err() && later(&[":: Something else."], "Do you want to delete it? [Y/n] ").is_err());
        assert_eq!(no(&[], ":: a-2-1 and c-1-1 are in conflict. Remove c? [y/N] "), Err(format!("{ASKED} “a-2-1 and c-1-1 are in conflict. Remove c?”")));
        let several = no(&[":: There are 2 providers available for x:", ":: Repository extra", "   1) p  2) q", ""], "Enter a number (default=1): ").unwrap_err();
        assert!(several.contains("There are 2 providers available for x: Repository extra 1) p  2) q Enter a number"), "{several}");
        let skipped = no(&[":: The following package cannot be upgraded due to unresolvable dependencies:", "      a", ""], ":: Do you want to skip the above package for this upgrade? [y/N] ").unwrap_err();
        assert!(skipped.contains("unresolvable dependencies: a Do you want to skip"), "{skipped}");
        assert!(no(&[], ":: Import PGP key 0123, \"Someone\"? [Y/n] ").is_err());
        assert!(no(&[], ":: b is in IgnorePkg/IgnoreGroup. Install anyway? [Y/n] ").is_err());
    }

    /// A whole conversation with a pretend pacman.
    fn pretend(script: &str, admin: &Admin) -> (Result<()>, String) {
        let mut cmd = Command::new("/usr/bin/bash");
        cmd.args(["-c", script]);
        let (now, mut said) = (|| Ok(strings(&["r/a 2-1", "r/b 2-1"])), String::new());
        let result = converse(cmd, Talk::new(admin, &now, Duration::from_millis(400)), &|_| {}, &mut |l| said += &format!("{l}\n"));
        (result, said)
    }

    #[test]
    fn a_conversation_ends_well_or_with_a_no() {
        let go = "read -r x && echo \"heard $x\" || { echo closed; exit 1; }";
        let (end, said) = pretend(&format!("echo 'Package (2)  Old'; printf ':: Proceed with installation? [Y/n] '; {go}"), &upgrade());
        assert!(end.is_ok() && said.contains("[Y/n] yes\nheard y"), "{end:?} {said}");
        // Nobody knows this question. It gets a no after a while, and the program itself is left to end.
        let (end, said) = pretend(&format!("printf 'Which colour do you want: '; {go}"), &upgrade());
        assert!(end.unwrap_err().starts_with(&format!("{ASKED} “Which colour")) && said.contains("closed"), "{said}");
        // The same question a second time.
        let twice = format!("echo 'Package (2)  Old'; for i in 1 2; do printf ':: Proceed with installation? [Y/n] '; {go}; done");
        let (end, said) = pretend(&twice, &upgrade());
        assert!(end.unwrap_err().starts_with("In the middle of the change") && said.contains("heard y") && said.contains("closed"), "{said}");
        // Slow, but nothing asked; and a command without a list that ends well after an unknown question.
        assert!(pretend("echo -n 'working'; sleep 0.2; echo ' done'", &Admin::OldPackages).0.is_ok());
        assert!(pretend("echo -n 'working'; sleep 0.8; echo ' done'", &Admin::OldPackages).0.is_ok());
        assert_eq!(pretend("echo nothing to do", &upgrade()).0, Err(LIST_CHANGED.into()));
        assert_eq!(pretend("echo 'error: no'; exit 1", &upgrade()).0, Err("The system reported a problem: no.".into()));
    }

    #[test]
    fn a_late_question_does_not_hide_a_finished_change() {
        let end = |package: &str, agreed: bool| {
            let admin = Admin::Remove { names: strings(&[package]), list: strings(&[package]) };
            let now = || Ok(vec![]);
            let mut talk = Talk::new(&admin, &now, PATIENCE);
            (talk.agreed, talk.refused) = (agreed, Some("why".into()));
            talk.result(Some(false))
        };
        assert_eq!(end("no-such-package", true), Ok(()));
        assert!(end("no-such-package", false).is_err() && end("pacman", true).is_err());
    }

    #[test]
    fn nothing_is_judged_before_the_end_is_sure() {
        let states = ["inactive\n", "failed\n", "active\n", "activating\n", "deactivating\n", "reloading\n", "", "\n"];
        assert_eq!(states.map(at_rest), [Some(true), Some(true), Some(false), Some(false), Some(false), Some(false), None, None]);
        let followed = |answers: &[Option<bool>]| {
            let asked = std::cell::Cell::new(0);
            let over = || {
                asked.set(asked.get() + 1);
                answers[asked.get() - 1]
            };
            let child = Command::new("/usr/bin/true").spawn().unwrap();
            (follow(child, &nameless().unwrap(), &over, &mut |_| {}), asked.get())
        };
        // A short command whose unit is gone at the first question ended by itself.
        assert_eq!(followed(&[Some(true)]), (Some(true), 1));
        // No answer at that moment: the line may have been cut, and the work ended before the next question.
        assert_eq!(followed(&[None, None, Some(true)]), (None, 3));
        assert_eq!(followed(&[None, Some(true)]), (None, 2));
        // The work went on without the line to it, so nobody knows how it ended.
        assert_eq!(followed(&[None, Some(false), Some(true)]), (None, 3));
    }

    #[test]
    fn what_nobody_can_hear_gets_a_no() {
        // Nothing can be read from this one.
        let mute = OpenOptions::new().write(true).open("/dev/null").unwrap();
        let (mine, theirs) = UnixStream::pair().unwrap();
        let child = Command::new("/usr/bin/bash").args(["-c", "read -r x && exit 0; exit 3"]).stdin(OwnedFd::from(theirs)).spawn().unwrap();
        let (admin, now) = (upgrade(), || Ok(vec![]));
        let mut talk = Talk::new(&admin, &now, PATIENCE);
        talk.stdin = Some(mine);
        let ended_well = follow(child, &mute, &|| Some(true), &mut |new| talk.hear(new, &|_| {}, &mut |_| {}));
        assert_eq!(ended_well, Some(false));
        assert!(talk.result(ended_well).unwrap_err().contains("what it said could not be read"));
    }

    #[test]
    fn what_nobody_can_tell_is_unknown() {
        // The computer has pacman, and nothing called no-such-package.
        let end = |package: &str, ended_well: Option<bool>, error: Option<&str>| {
            let admin = Admin::Remove { names: strings(&[package]), list: strings(&[package]) };
            let now = || Ok(vec![]);
            let mut talk = Talk::new(&admin, &now, PATIENCE);
            (talk.agreed, talk.error) = (true, error.map(str::to_owned));
            talk.result(ended_well)
        };
        assert_eq!(end("pacman", None, None), Err(LOST.into()));
        assert_eq!(end("no-such-package", None, None), Ok(()));
        assert_eq!(end("pacman", Some(false), None), Err("The system reported a problem.".into()));
        assert_eq!(end("pacman", Some(false), Some("disk full")), Err("The system reported a problem: disk full.".into()));
        // What it said is no proof of how it ended.
        assert_eq!(end("pacman", None, Some("disk full")), Err(LOST.into()));
        assert_eq!(end("no-such-package", None, Some("disk full")), Ok(()));
        // A command without a list: only its own end can tell.
        let now = || Ok(vec![]);
        assert_eq!(Talk::new(&Admin::OldPackages, &now, PATIENCE).result(None), Err(LOST.into()));
        // Nor does it say anything that the reading failed.
        let unheard = |ended_well| {
            let mut talk = Talk::new(&Admin::OldPackages, &now, PATIENCE);
            talk.stdin = Some(UnixStream::pair().unwrap().0);
            talk.hear(Err(std::io::Error::other("x")), &|_| {}, &mut |_| {});
            assert!(talk.stdin.is_none() && talk.error.is_none());
            talk.result(ended_well)
        };
        assert_eq!((unheard(None), unheard(Some(true))), (Err(LOST.into()), Ok(())));
        assert!(unheard(Some(false)).unwrap_err().contains("could not be read"));
    }

    #[test]
    fn rights_are_only_gone_when_that_ended_well() {
        // Stand-ins for sudo: ends well, reports a problem, cannot be started.
        assert_eq!(["/usr/bin/true", "/usr/bin/false", "/no/such/sudo"].map(|p| ends_well(&mut Command::new(p))), [true, false, false]);
        assert!(Rights::default().end().is_ok());
        // Once it failed it stays failed, whatever is kept or tried later.
        let mut rights = Rights { refresh: None, stuck: true };
        assert!(rights.end().is_err() && rights.end().is_err() && !rights.kept());
    }

    #[test]
    fn nobody_can_open_the_file_with_the_questions() {
        use std::os::fd::AsRawFd;
        let f = nameless().unwrap();
        let place = std::fs::read_link(format!("/proc/self/fd/{}", f.as_raw_fd())).unwrap();
        assert!(place.to_string_lossy().ends_with(" (deleted)"), "{place:?}");
    }

    #[test]
    fn progress_only_moves_forward() {
        let mut count = Count::default();
        let lines = [
            " cachyos-core-v3 downloading...", ":: Retrieving packages...", " a-2-1-any downloading...", " b-2-1-any downloading...", "(1/1) checking snapshots...", "upgrading a...", "installing b...",
            "(1/2) Reloading...", "(2/2) Arming ConditionNeedsUpdate...",
        ];
        let parts: Vec<(f64, String)> = lines.iter().filter_map(|l| count.part(l, 2)).collect();
        assert!(parts.windows(2).all(|p| p[0].0 <= p[1].0), "{parts:?}");
        assert_eq!(parts.iter().map(|p| p.1.as_str()).collect::<Vec<_>>(), ["Downloading a-2-1-any", "Downloading b-2-1-any", "Upgrading a", "Installing b", "Reloading", "Arming ConditionNeedsUpdate"]);
        assert_eq!(parts.last().unwrap().0, 1.0);
        assert!(count.part("no progress here", 2).is_none() && count.part("(x", 2).is_none() && count.part("(1/2)", 2).is_none());
    }

    #[test]
    fn a_plan_can_be_done_by_hand() {
        let mut plan = crate::sources::new_plan(&crate::sources::new_item("aur", "x", "x"), Action::Uninstall, None, vec![]);
        assert!(!needed(&plan));
        plan.steps = vec![Step::Verify { transaction: "1".into() }, Step::Admin(Admin::Remove { names: strings(&["x"]), list: strings(&["x"]) })];
        assert!(needed(&plan));
        let hand = by_hand(&plan);
        assert!(!needed(&hand) && hand.steps[0] == plan.steps[0]);
        assert_eq!(hand.steps[1], Step::Terminal { commands: vec![strings(&["/usr/bin/sudo", "/usr/bin/pacman", "-Rs", "--", "x"])] });
    }
}
