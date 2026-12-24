//! Small helpers: commands, web, versions, running programs, files.
use crate::model::*;
use serde_json::Value;
use std::cmp::Ordering;
use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

/// By its full path wherever its answer decides something: an installer can put its own "pacman" into the home folder.
pub const PACMAN: &str = "/usr/bin/pacman";

pub struct Out {
    pub code: i32,
    pub out: String,
    pub err: String,
}

/// Everything this app starts, apart from `Step::Admin` and the terminal window, runs without any way to get administrator rights.
/// Otherwise an installer could use the password while it counts.
pub fn without_rights(program: &str) -> Command {
    let mut c = Command::new("/usr/bin/setpriv");
    c.args(["--no-new-privs", program]);
    c
}

/// The two ends of a line: reading, writing.
pub type Ends = (Box<dyn Read + Send>, OwnedFd);

/// Into and out of pipes, other programs of this user could write and read.
pub fn socket() -> std::io::Result<Ends> {
    UnixStream::pair().map(|(mine, theirs)| (Box::new(mine) as _, theirs.into()))
}

/// Some programs open their output once more by its name, and that does not work with a socket.
fn pipe() -> std::io::Result<Ends> {
    std::io::pipe().map(|(mine, theirs)| (Box::new(mine) as _, theirs.into()))
}

/// How long the rest of an answer may take once its program has ended.
const REST: Duration = Duration::from_secs(5);
/// Bytes. No real answer is longer.
const LONGEST: usize = 64 << 20;

/// The next thing, and whether `end` had come by the time it was here: `recv_timeout` also hands over what was waiting or came just after.
pub fn next_until<T>(from: &Receiver<T>, end: Instant, clock: &dyn Fn() -> Instant) -> (std::result::Result<T, RecvTimeoutError>, bool) {
    let next = from.recv_timeout(end.saturating_duration_since(clock()));
    (next, clock() >= end)
}

/// `Command::output`, but `None` when the answer has no end: something the program left behind holds it open, or it goes on and on.
fn output(mut cmd: Command, line: fn() -> std::io::Result<Ends>) -> std::io::Result<(ExitStatus, Option<[Vec<u8>; 2]>)> {
    let ((out, a), (err, b)) = (line()?, line()?);
    let child = cmd.stdout(a).stderr(b).spawn();
    drop(cmd); // closes our copies, so reading ends with the program
    let mut child = child?;
    let (send, parts) = channel();
    for (which, mut from) in [out, err].into_iter().enumerate() {
        let send = send.clone();
        // Not waited for: it ends with the line, or with the next words after nobody listens any more.
        std::thread::spawn(move || {
            let (mut buf, mut room) = ([0; 8192], LONGEST);
            loop {
                let part = from.read(&mut buf).ok().filter(|n| *n <= room).map(|n| buf[..n].to_vec());
                let new = part.as_ref().map_or(0, Vec::len);
                room -= new;
                if send.send((which, part)).is_err() || new == 0 {
                    return;
                }
            }
        });
    }
    drop(send);
    let status = child.wait()?;
    Ok((status, whole(&parts, Instant::now() + REST, &Instant::now)))
}

/// Both texts if they came to their end before `end`. After that nothing counts any more.
fn whole(parts: &Receiver<(usize, Option<Vec<u8>>)>, end: Instant, clock: &dyn Fn() -> Instant) -> Option<[Vec<u8>; 2]> {
    let mut texts = [vec![], vec![]];
    loop {
        match next_until(parts, end, clock) {
            (Ok((which, Some(part))), false) => texts[which].extend(part),
            (Err(RecvTimeoutError::Disconnected), false) => return Some(texts),
            _ => return None,
        }
    }
}

/// A lock on a file for as long as this lives.
pub struct Held(std::fs::File);

impl Held {
    /// `None`: somebody else has it.
    pub fn take(file: std::fs::File) -> Option<Self> {
        file.try_lock().ok().map(|()| Self(file))
    }
}

/// Closing the file is not enough: a program that is being started at this moment has a copy of it until it really runs, and the lock would stay for that long.
impl Drop for Held {
    fn drop(&mut self) {
        drop(self.0.unlock());
    }
}

/// Hands memory that is free again back to the computer. A check reads long lists in many threads at once, and glibc would keep all of that until the window closes.
pub fn give_back() {
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> i32;
    }
    // SAFETY: declared as in malloc_trim(3); it only touches memory nobody uses, and any thread may call it.
    unsafe { malloc_trim(0) };
}

/// How every closed-off program starts: it sees the installed system and nothing else, and has no internet.
pub const CLOSED_OFF: [&str; 26] = [
    "--unshare-all", "--die-with-parent", "--new-session", "--clearenv", "--ro-bind", "/usr", "/usr", "--ro-bind", "/etc", "/etc", "--symlink", "usr/bin", "/bin", "--symlink", "usr/bin", "/sbin",
    "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib", "/lib64", "--proc", "/proc", "--dev", "/dev",
];

/// Runs a read-only command with a time limit. Never goes through a shell.
/// A program given by its full path is one whose answer decides something, so nobody else gets at that answer.
pub fn run(argv: &[&str], seconds: u32) -> Result<Out> {
    run_on(argv, seconds, Stdio::null())
}

/// `run` with something to read.
pub fn run_on(argv: &[&str], seconds: u32, input: Stdio) -> Result<Out> {
    let (code, [out, err]) = bytes_on(argv, seconds, input)?;
    Ok(Out { code, out: String::from_utf8_lossy(&out).into_owned(), err: String::from_utf8_lossy(&err).into_owned() })
}

/// `run_on` with every byte as it is: the exit code, the answer and what was said beside it.
pub fn bytes_on(argv: &[&str], seconds: u32, input: Stdio) -> Result<(i32, [Vec<u8>; 2])> {
    let name = argv[0].rsplit('/').next().unwrap_or(argv[0]);
    let mut cmd = without_rights("/usr/bin/timeout");
    cmd.args(["-k", "5", &seconds.to_string()]).args(argv).stdin(input).env("LC_ALL", "C").env("NO_COLOR", "1").env("GIT_TERMINAL_PROMPT", "0");
    let (status, texts) = output(cmd, if argv[0].starts_with("/usr/bin/") { socket } else { pipe }).map_err(|e| format!("Could not start {name}: {e}"))?;
    let code = status.code().unwrap_or(-1);
    match code {
        124 | 137 => return Err(format!("{name} took too long to answer.")),
        127 => return Err(format!("{name} is not installed.")),
        _ => {}
    }
    Ok((code, texts.ok_or_else(|| format!("The answer of {name} did not come to an end, so it was not used."))?))
}

/// Like `run`, but any non-zero exit is an error.
pub fn run_ok(argv: &[&str], seconds: u32) -> Result<String> {
    let r = run(argv, seconds)?;
    if r.code == 0 {
        return Ok(r.out);
    }
    let why = r.err.lines().chain(r.out.lines()).rfind(|l| !l.trim().is_empty()).unwrap_or("no message");
    Err(format!("{} failed: {}", argv[0].rsplit('/').next().unwrap_or(argv[0]), why.trim()))
}

pub fn get(url: &str) -> Result<String> {
    run_ok(
        &["curl", "-fsSL", "--proto", "=https", "--proto-redir", "=https", "--max-redirs", "5", "--max-filesize",
          "60000000", "--retry", "1", "-A", "update-all", url],
        30,
    )
    .map_err(|_| format!("Could not reach {}.", url.split('/').nth(2).unwrap_or(url)))
}

pub fn get_json(url: &str) -> Result<Value> {
    serde_json::from_str(&get(url)?).map_err(|_| format!("Unexpected answer from {url}"))
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Where this program lies. Linux adds " (deleted)" once another version took its place, as after Equinox has updated itself.
pub fn own_path() -> Result<String> {
    let path = std::env::current_exe().map_err(|e| e.to_string())?.display().to_string();
    Ok(path.strip_suffix(" (deleted)").map_or(path.clone(), str::to_owned))
}

/// `get_json` with a question that does not fit into the address.
pub fn ask_json(url: &str, question: &Value) -> Result<Value> {
    let answer = run_ok(&["curl", "-fsSL", "--proto", "=https", "--proto-redir", "=https", "--max-redirs", "5", "--max-filesize", "60000000", "--retry", "1", "-A", "update-all", "--json", &question.to_string(), url], 30);
    serde_json::from_str(&answer.map_err(|_| format!("Could not reach {}.", url.split('/').nth(2).unwrap_or(url)))?).map_err(|_| format!("Unexpected answer from {url}"))
}

/// Unix seconds from `2026-12-22T01:02:03...` (UTC; the fraction and zone are ignored).
pub fn parse_time(s: &str) -> Option<i64> {
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let (h, min, sec) = (n(11, 13).unwrap_or(0), n(14, 16).unwrap_or(0), n(17, 19).unwrap_or(0));
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some(days * 86_400 + h * 3600 + min * 60 + sec)
}

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").expect("HOME is not set"))
}

pub fn expand(p: &str) -> PathBuf {
    p.strip_prefix("~/").map_or_else(|| PathBuf::from(p), |rest| home().join(rest))
}

pub fn dir_size(paths: &[PathBuf]) -> u64 {
    let args: Vec<String> = paths.iter().filter(|p| p.exists()).map(|p| p.display().to_string()).collect();
    if args.is_empty() {
        return 0;
    }
    let mut argv = vec!["du", "-scxB1", "--"];
    argv.extend(args.iter().map(String::as_str));
    run(&argv, 60).ok().and_then(|r| r.out.lines().last()?.split_whitespace().next()?.parse().ok()).unwrap_or(0)
}

pub fn human(bytes: u64) -> String {
    match bytes {
        b if b >= 1_000_000_000 => format!("{:.1} GB", b as f64 / 1e9),
        b if b >= 1_000_000 => format!("{} MB", b / 1_000_000),
        b => format!("{} KB", b / 1000),
    }
}

// ---- versions -------------------------------------------------------------

/// First thing in `text` that looks like a version, such as `1.2.3-rc.4`.
pub fn find_version(text: &str) -> Option<String> {
    text.split(|c: char| c.is_whitespace() || "(),\"'/".contains(c))
        .map(|w| w.trim_start_matches(['v', 'V']).trim_end_matches(['.', ':', ';']))
        .find(|w| is_version(w))
        .map(str::to_owned)
}

/// Accepts only harmless characters, because versions end up in command arguments.
pub fn is_version(v: &str) -> bool {
    // PyPI starts a new count with `1!`.
    let rest = v.split_once('!').filter(|(count, _)| is_number(count)).map_or(v, |(_, rest)| rest);
    v.len() <= 80
        && rest.starts_with(|c: char| c.is_ascii_digit())
        && rest.contains('.')
        && rest.chars().all(|c| c.is_ascii_alphanumeric() || ".-+_:~".contains(c))
}

fn is_number(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

pub fn channel_of(version: &str) -> Channel {
    let v = version.to_ascii_lowercase();
    // PEP 440 short forms: 1.0a1, 1.0b2
    let short = |letter: char| {
        v.char_indices().any(|(i, c)| {
            c == letter
                && v[..i].ends_with(|p: char| p.is_ascii_digit())
                && v[i + 1..].starts_with(|n: char| n.is_ascii_digit())
        })
    };
    match channel_named(&v) {
        Channel::Stable | Channel::Rc | Channel::Beta if short('a') => Channel::Alpha,
        Channel::Stable | Channel::Rc if short('b') => Channel::Beta,
        named => named,
    }
}

/// By the words in it alone. `v` in lower case.
fn channel_named(v: &str) -> Channel {
    let has = |words: &[&str]| words.iter().any(|w| v.contains(w));
    let starts = |words: &[&str]| v.split(|c: char| !c.is_ascii_alphabetic()).any(|part| words.iter().any(|w| part.starts_with(w)));
    if has(&["nightly", "canary", "dev", "snapshot"]) || starts(&["insider", "experimental", "unstable", "edge"]) {
        Channel::Nightly
    } else if has(&["alpha"]) {
        Channel::Alpha
    } else if has(&["beta", "preview"]) {
        Channel::Beta
    } else if has(&["rc", "next"]) || starts(&["pre", "test", "eap"]) {
        Channel::Rc
    } else {
        Channel::Stable
    }
}

fn numbers(s: &str) -> Vec<u64> {
    s.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty()).filter_map(|p| p.parse().ok()).collect()
}

/// (release numbers, pre-release numbers)
fn split_version(v: &str) -> (Vec<u64>, Vec<u64>) {
    let v = v.trim_start_matches('v').split('+').next().unwrap_or("");
    let cut = if channel_of(v) == Channel::Stable {
        v.len()
    } else {
        v.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(v.len())
    };
    let mut main = numbers(&v[..cut]);
    while main.last() == Some(&0) {
        main.pop();
    }
    (main, numbers(&v[cut..]))
}

pub fn compare(a: &str, b: &str) -> Ordering {
    let ((am, ap), (bm, bp)) = (split_version(a), split_version(b));
    // A lower channel number is safer, so a stable 1.0 is newer than 1.0-rc.
    am.cmp(&bm).then_with(|| channel_of(b).cmp(&channel_of(a))).then_with(|| ap.cmp(&bp))
}

/// Whose rules say which of two versions is the newer one, and which is a test version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rules {
    /// semver.org
    Npm,
    /// PEP 440
    Python,
    /// GitHub and everything else: `compare` and `channel_of`.
    Plain,
}

impl Rules {
    /// Of a kind of package, as `PACKAGE` and the list of holes name it.
    pub fn of(kind: &str) -> Self {
        match kind {
            "npm" => Rules::Npm,
            "PyPI" => Rules::Python,
            _ => Rules::Plain,
        }
    }

    pub fn compare(self, a: &str, b: &str) -> Ordering {
        match self {
            Rules::Npm => semver(a).cmp(&semver(b)),
            // What is no version by these rules is below everything that is one.
            Rules::Python => match (python(a), python(b)) {
                (None, None) => compare(a, b),
                (a, b) => a.cmp(&b),
            },
            Rules::Plain => compare(a, b),
        }
    }

    /// Whether both are the same release. Of the public lists only PyPI knows several ways to write one: `1.0` is `1.0.0`.
    pub fn same(self, a: &str, b: &str) -> bool {
        a == b || self == Rules::Python && python(a).is_some_and(|a| Some(a) == python(b))
    }

    pub fn channel(self, version: &str) -> Channel {
        let v = version.to_ascii_lowercase();
        match self {
            Rules::Npm => match v.split('+').next().and_then(|v| v.split_once('-')).map(|(_, test)| channel_named(test)) {
                None => Channel::Stable,
                // Whatever stands behind the `-`, the maker says it is not the finished one.
                Some(named) => named.max(Channel::Rc),
            },
            Rules::Python => match python(&v) {
                None => channel_of(&v),
                Some(v) if v.dev < Dev::Finished => Channel::Nightly,
                Some(Python { test: Test::Named(n, _), .. }) => [Channel::Alpha, Channel::Beta, Channel::Rc][usize::from(n)],
                Some(_) => Channel::Stable,
            },
            Rules::Plain => channel_of(&v),
        }
    }
}

/// Digits of any length, in their order as a number.
type Number = (usize, String);

fn number(digits: &str) -> Number {
    let digits = digits.trim_start_matches('0');
    (digits.len(), digits.into())
}

/// Its numbers, whether it is a finished one, and the parts of a test version: numbers below words, and more parts above fewer.
fn semver(v: &str) -> (Vec<Number>, bool, Vec<(bool, Number, String)>) {
    let v = v.trim_start_matches('v').split('+').next().unwrap_or("");
    let (numbers, test) = v.split_once('-').map_or((v, None), |(n, t)| (n, Some(t)));
    let mut numbers: Vec<Number> = numbers.split('.').map(number).collect();
    numbers.resize(numbers.len().max(3), number(""));
    let part = |p: &str| if is_number(p) { (false, number(p), String::new()) } else { (true, number(""), p.into()) };
    (numbers, test.is_none(), test.into_iter().flat_map(|t| t.split('.')).map(part).collect())
}

/// Compared field by field, from the first to the last.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Python {
    epoch: Number,
    /// Without zeros at the end.
    release: Vec<Number>,
    test: Test,
    post: Option<Number>,
    dev: Dev,
    /// Behind the `+`: words below numbers.
    local: Option<Vec<(bool, Number, String)>>,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Test {
    /// `1.0.dev1` comes before `1.0a1`.
    OnlyDev,
    /// 0 is alpha, 1 beta, 2 release candidate.
    Named(u8, Number),
    None,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Dev {
    Number(Number),
    Finished,
}

/// `None`: not a version by PEP 440.
fn python(v: &str) -> Option<Python> {
    let v = v.to_ascii_lowercase();
    let v = v.strip_prefix('v').unwrap_or(&v);
    let (v, local) = v.split_once('+').map_or((v, None), |(v, l)| (v, Some(l)));
    let (epoch, v) = v.split_once('!').unwrap_or(("0", v));
    let end = v.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(v.len());
    let numbers = v[..end].strip_suffix('.').unwrap_or(&v[..end]);
    if !is_number(epoch) || !numbers.split('.').all(is_number) {
        return None;
    }
    let mut release: Vec<Number> = numbers.split('.').map(number).collect();
    while release.last().is_some_and(|n| n.0 == 0) {
        release.pop();
    }
    let mut rest = &v[numbers.len()..];
    let test = [("alpha", 0), ("a", 0), ("beta", 1), ("b", 1), ("preview", 2), ("pre", 2), ("rc", 2), ("c", 2)].iter().find_map(|(word, n)| Some((*n, suffix(&mut rest, word)?)));
    // `1.0-1` is `1.0.post1`.
    let bare = rest.strip_prefix('-').filter(|r| r.starts_with(|c: char| c.is_ascii_digit()));
    let post = match bare {
        Some(r) => {
            rest = r;
            Some(leading(&mut rest))
        }
        None => ["post", "rev", "r"].iter().find_map(|word| suffix(&mut rest, word)),
    };
    let dev = suffix(&mut rest, "dev");
    let part = |p: &str| if is_number(p) { (true, number(p), String::new()) } else { (false, number(""), p.into()) };
    let local = local.map(|l| l.split(['.', '-', '_']).map(part).collect::<Vec<_>>());
    let plain = local.iter().flatten().all(|(number, _, word)| *number || !word.is_empty() && word.bytes().all(|b| b.is_ascii_alphanumeric()));
    let test = match test {
        Some((n, number)) => Test::Named(n, number),
        None if post.is_none() && dev.is_some() => Test::OnlyDev,
        None => Test::None,
    };
    (rest.is_empty() && plain).then(|| Python { epoch: number(epoch), release, test, post, dev: dev.map_or(Dev::Finished, Dev::Number), local })
}

/// Takes `.word1` from the beginning of `rest`, however the signs around the word are written, and gives its number: 0 when there is none.
fn suffix(rest: &mut &str, word: &str) -> Option<Number> {
    let sign = ['.', '-', '_'];
    let after = rest.strip_prefix(sign).unwrap_or(rest).strip_prefix(word)?;
    *rest = after.strip_prefix(sign).filter(|r| r.starts_with(|c: char| c.is_ascii_digit())).unwrap_or(after);
    Some(leading(rest))
}

fn leading(rest: &mut &str) -> Number {
    let (digits, after) = rest.split_at(rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len()));
    *rest = after;
    number(digits)
}

/// Whether a version is in a range as npm, PyPI and GitHub write them: `^20.17 || >=22.9`, `>=3.10,!=3.11.*`, `>= 1.0, < 2.0`. `None`: not understood.
pub fn fits(range: &str, version: &str) -> Option<bool> {
    let mut any = false;
    for part in range.split("||") {
        let mut conditions: Vec<String> = vec![];
        for word in part.split(|c: char| c.is_whitespace() || c == ',').filter(|w| !w.is_empty()) {
            // `>= 1.0` is one condition.
            match conditions.last_mut().filter(|c| c.ends_with(['<', '>', '=', '~', '^'])) {
                Some(sign) => sign.push_str(word),
                None => conditions.push(word.into()),
            }
        }
        let mut all = true;
        for c in &conditions {
            all &= holds(c, version)?;
        }
        any |= all;
    }
    Some(any)
}

fn holds(condition: &str, version: &str) -> Option<bool> {
    let (sign, wanted) = condition.split_at(condition.find(|c: char| c.is_ascii_alphanumeric() || c == '*')?);
    let parts: Vec<&str> = wanted.trim_start_matches('v').split('.').collect();
    let fixed: Vec<&str> = parts.iter().copied().take_while(|p| !matches!(*p, "*" | "x" | "X")).collect();
    if fixed.iter().any(|p| !p.starts_with(|c: char| c.is_ascii_digit())) {
        return None;
    }
    let (have, want) = (split_version(version).0, numbers(&fixed.join(".")));
    let same = |n: usize| (0..n).all(|i| have.get(i).copied().unwrap_or(0) == want.get(i).copied().unwrap_or(0));
    let order = compare(version, &fixed.join("."));
    Some(match sign {
        _ if fixed.is_empty() => sign != "!=",
        "" => same(fixed.len()) && (fixed.len() < 3 || order.is_eq()),
        "=" | "==" if fixed.len() < parts.len() => same(fixed.len()),
        "=" | "==" => order.is_eq(),
        "!=" if fixed.len() < parts.len() => !same(fixed.len()),
        "!=" => order.is_ne(),
        ">=" => order.is_ge(),
        ">" => order.is_gt(),
        "<=" => order.is_le(),
        "<" => order.is_lt(),
        // Up to the first number that is not 0.
        "^" => order.is_ge() && same(want.iter().position(|n| *n > 0).map_or(fixed.len(), |n| n + 1)),
        "~" => order.is_ge() && same(fixed.len().min(2)),
        "~=" => order.is_ge() && same(fixed.len() - 1),
        _ => return None,
    })
}

// ---- running programs -----------------------------------------------------

/// Every running program of this user: (short name, program file, script file).
pub fn processes() -> Vec<(String, PathBuf, PathBuf)> {
    let Ok(dir) = std::fs::read_dir("/proc") else { return vec![] };
    let me = std::process::id().to_string();
    dir.flatten()
        .filter(|e| e.file_name().to_string_lossy().chars().all(|c| c.is_ascii_digit()))
        .filter(|e| e.file_name().to_string_lossy() != me)
        .filter_map(|e| {
            let p = e.path();
            let exe = std::fs::read_link(p.join("exe")).ok()?;
            let exe = PathBuf::from(exe.to_string_lossy().trim_end_matches(" (deleted)"));
            let cmd = std::fs::read(p.join("cmdline")).ok()?;
            let script = cmd.split(|b| *b == 0).nth(1).map(|a| String::from_utf8_lossy(a).into_owned()).unwrap_or_default();
            let script = if script.starts_with('/') { std::fs::canonicalize(&script).unwrap_or_default() } else { PathBuf::new() };
            let name = std::fs::read_to_string(p.join("comm")).ok()?.trim().to_owned();
            Some((name, exe, script))
        })
        .collect()
}

/// Names of running programs whose file is one of `paths` or lives below it. An entry without `/` is a program name.
pub fn using(paths: &[String], running: &[(String, PathBuf, PathBuf)]) -> Vec<String> {
    let real: Vec<PathBuf> = paths.iter().map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p))).collect();
    let mut names: Vec<String> = running
        .iter()
        .filter(|(name, exe, script)| paths.contains(name) || real.iter().any(|r| exe.starts_with(r) || script.starts_with(r)))
        .map(|(name, ..)| name.clone())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Every write has its own unfinished file, so several windows and threads can save the same one.
pub fn write_atomic(path: &Path, text: &str) -> Result<()> {
    write_with(path, text, 0o666)
}

/// `write_atomic` for what nobody but the owner may read. The folder it is in is closed too.
pub fn write_private(path: &Path, text: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = path.parent().unwrap_or(Path::new("/"));
    let closed = std::fs::create_dir_all(dir).and_then(|()| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)));
    closed.map_err(|e| format!("Could not close {}: {e}", dir.display()))?;
    write_with(path, text, 0o600)
}

fn write_with(path: &Path, text: &str, mode: u32) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let fail = |e: std::io::Error| format!("Could not save {}: {e}", path.display());
    std::fs::create_dir_all(path.parent().unwrap_or(Path::new("/"))).map_err(fail)?;
    let tmp = path.with_extension(format!("{}-{}.tmp", std::process::id(), COUNT.fetch_add(1, Relaxed)));
    let file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(mode).open(&tmp);
    file.and_then(|mut f| f.write_all(text.as_bytes())).and_then(|()| std::fs::rename(&tmp, path)).map_err(|e| {
        drop(std::fs::remove_file(&tmp));
        fail(e)
    })
}

/// Addresses in `text` without what stands before the `@`: that can be a password or a token.
pub fn without_sign_in(text: &str) -> String {
    let mut parts = text.split("://");
    let mut clean = parts.next().unwrap_or("").to_owned();
    for part in parts {
        let end = part.find(|c: char| c == '/' || c.is_whitespace() || "'\"<>".contains(c)).unwrap_or(part.len());
        clean.push_str("://");
        clean.push_str(&part[part[..end].rfind('@').map_or(0, |at| at + 1)..]);
    }
    clean
}

pub fn wipe(secret: &mut [u8]) {
    secret.fill(0);
    std::hint::black_box(secret);
}

pub fn strings(argv: &[&str]) -> Vec<String> {
    argv.iter().map(|s| (*s).to_owned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sign_in_is_taken_out_of_an_address() {
        for (text, clean) in [
            ("'https://s3cret@example.org' and ssh://git@x/y@z", "'https://example.org' and ssh://x/y@z"), ("a@b https://example.org/@scope/x", "a@b https://example.org/@scope/x"),
            ("https://a@s3cret@example.org", "https://example.org"), ("", ""),
        ] {
            assert_eq!(without_sign_in(text), clean);
        }
        assert_eq!(without_sign_in(&format!("From https://{}@example.org/a/b.git", "me:s3cret")), "From https://example.org/a/b.git");
    }

    #[test]
    fn versions_sort_and_classify() {
        for (old, new) in [
            ("1.9.9", "1.10.0"), ("0.3.0-rc.2", "0.3.0-rc.4"), ("0.3.0-rc.4", "0.3.0"), ("0.3.0-alpha.9", "0.3.0-rc.1"),
            ("1.0a2", "1.0b1"), ("v1.10.1", "2.0.3"), ("2026.9.24", "2026.12.1"),
        ] {
            assert_eq!(compare(old, new), Ordering::Less, "{old} < {new}");
        }
        assert_eq!(compare("1.0", "1.0.0"), Ordering::Equal);
        assert_eq!(channel_of("3.13.0rc1"), Channel::Rc);
        assert_eq!(channel_of("canary.20261221T065238Z-v1.0.8"), Channel::Nightly);
        assert_eq!(channel_of("2.1.0"), Channel::Stable);
        for (version, want) in [("1.2.0-pre", Channel::Rc), ("1.2.0-preview.1", Channel::Beta), ("1.2.0-insiders", Channel::Nightly), ("1.2.0.test3", Channel::Rc), ("1.2.0-express", Channel::Stable), ("1.2.0-1", Channel::Stable)] {
            assert_eq!(channel_of(version), want, "{version}");
        }
        assert_eq!(compare("1.2.0-pre", "1.2.0"), Ordering::Less);
        assert!(is_version("1!2.0") && !is_version("!2.0") && !is_version("2.0!") && !is_version("a!2.0") && !is_version("1!2!3.0"));
    }

    /// From the oldest to the newest. Those on one line are the same.
    const NPM: &str = "0.9.9
        1.0.0-0 1.0.0-0+build
        1.0.0-2
        1.0.0-10
        1.0.0-99999999999999999999
        1.0.0-1a
        1.0.0-A
        1.0.0-alpha
        1.0.0-alpha.1
        1.0.0-alpha.beta
        1.0.0-beta
        1.0.0-beta.2
        1.0.0-beta.11
        1.0.0-beta.11.0
        1.0.0-pre
        1.0.0-rc.1
        1.0.0-x-y.1
        1.0.0 1.0.0+a 1.0.0+b.2
        1.0.1-1
        1.0.1
        1.0.10
        1.10.0-0
        1.10.0
        2026.12.1";
    const PYPI: &str = "0.9
        1.0.dev0 1.0dev 1.0.0-dev.0
        1.0.dev2
        1.0a0.dev1
        1.0a1.dev2
        1.0a1 1.0.alpha-1 1.0-a.1 1.0A1
        1.0a1.post1
        1.0a2
        1.0a10
        1.0b1 1.0beta1
        1.0rc1.dev3
        1.0rc1 1.0c1 1.0pre1 1.0-preview_1
        1.0rc2
        1.0 1.0.0 v1.0
        1.0+abc
        1.0+abc.5
        1.0+5 1.0+05
        1.0+5.a
        1.0.post0.dev1
        1.0.post0 1.0.post 1.0-0
        1.0.post1.dev2
        1.0.post1 1.0-1 1.0.rev1 1.0r1
        1.0.post1+a
        1.0.post2
        1.0.1
        1.1.dev1
        1.1
        1.10
        2026.12.1
        1!0.1.dev1
        1!0.1
        2!0.0";

    fn in_order(list: &str) -> Vec<(&str, usize)> {
        list.lines().enumerate().flat_map(|(n, line)| line.split_whitespace().map(move |v| (v, n))).collect()
    }

    #[test]
    fn each_store_has_its_own_order() {
        for (rules, list) in [(Rules::Npm, NPM), (Rules::Python, PYPI)] {
            for (a, m) in in_order(list) {
                for (b, n) in in_order(list) {
                    assert_eq!(rules.compare(a, b), m.cmp(&n), "{a} {b}");
                }
            }
        }
        // Something that is no version there is below all that are, and those among themselves are in some order.
        assert!(Rules::Python.compare("2.0-final-1", "0.1").is_lt() && Rules::Python.compare("1.0-x", "2.0-x").is_lt());
        let channels = |rules: Rules, list: &[&str]| list.iter().map(|v| rules.channel(v)).collect::<Vec<_>>();
        use Channel::*;
        assert_eq!(channels(Rules::Npm, &["1.2.0", "1.2.0+dev", "1.2.0-1", "1.2.0-x", "1.2.0-pre.2", "1.2.0-beta.1", "1.2.0-alpha", "1.2.0-nightly.3"]), [Stable, Stable, Rc, Rc, Rc, Beta, Alpha, Nightly]);
        assert_eq!(channels(Rules::Python, &["1.2.0", "1.2.post1", "1.2+dev1", "1.2-1", "1.2c1", "1.2pre1", "1.2b1", "1.2a1", "1.2.dev1", "1.2a1.dev1", "1.2.post1.dev1"]), [Stable, Stable, Stable, Stable, Rc, Rc, Beta, Alpha, Nightly, Nightly, Nightly]);
        assert!(Rules::Python.same("1.0", "1.0.0") && Rules::Python.same("1.0pre1", "1.0rc1") && !Rules::Python.same("1.0-x", "1.0-y") && !Rules::Npm.same("1.0", "1.0.0") && !Rules::Plain.same("1.2.0-foo", "1.2.0"));
    }

    #[test]
    #[ignore = "needs npm's semver and Python's packaging"]
    fn the_real_ones_have_the_same_order() {
        let all = |list: &str| serde_json::to_string(&in_order(list).iter().map(|(v, _)| *v).collect::<Vec<_>>()).unwrap();
        let root = run_ok(&["npm", "root", "-g"], 20).unwrap();
        let node = format!("const s = require({:?}), l = {}; console.log(JSON.stringify(l.map(a => l.map(b => s.compare(a, b)))))", format!("{}/npm/node_modules/semver", root.trim()), all(NPM));
        let python = format!("import json; from packaging.version import Version as V; l = [V(v) for v in {}]; print(json.dumps([[(a > b) - (a < b) for b in l] for a in l]))", all(PYPI));
        for (rules, list, said) in [(Rules::Npm, NPM, run_ok(&["node", "-e", &node], 20)), (Rules::Python, PYPI, run_ok(&["python3", "-Ic", &python], 20))] {
            let said: Vec<Vec<i32>> = serde_json::from_str(&said.unwrap()).unwrap();
            let list = in_order(list);
            for (m, (a, _)) in list.iter().enumerate() {
                for (n, (b, _)) in list.iter().enumerate() {
                    assert_eq!(rules.compare(a, b), said[m][n].cmp(&0), "{a} {b}");
                }
            }
            println!("{rules:?}: {} pairs", list.len() * list.len());
        }
    }

    #[test]
    fn ranges_of_npm_pypi_and_github() {
        for (range, version, want) in [
            (">=22.0.0", "26.15.1", Some(true)), (">=28", "26.15.1", Some(false)), ("^20.17.0 || >=22.9.0", "21.0.0", Some(false)), ("^20.17.0 || >=22.9.0", "20.18.1", Some(true)),
            (">= 18", "18.1.0", Some(true)), ("18.x || 20", "20.3.1", Some(true)), ("18.x", "19.0.0", Some(false)), ("^0.2.3", "0.3.0", Some(false)), ("~1.2.3", "1.2.9", Some(true)), ("~1.2.3", "1.3.0", Some(false)),
            (">=3.10,<3.14,!=3.11.*", "3.13.1", Some(true)), (">=3.10,!=3.11.*", "3.11.4", Some(false)), ("~=3.10", "3.13", Some(true)), ("==3.12.*", "3.12.7", Some(true)), ("<4,>=3.9", "4.0", Some(false)),
            (">= 0.2.0, <= 0.38.0", "0.38.0", Some(true)), (">= 0.2.0, <= 0.38.0", "0.39.0", Some(false)), ("= 1.0.0", "1.0.1", Some(false)), ("*", "1.0.0", Some(true)), ("", "1.0.0", Some(true)),
            ("1.2 - 2", "1.5.0", None), ("latest", "1.0.0", None),
        ] {
            assert_eq!(fits(range, version), want, "{range} {version}");
        }
    }

    #[test]
    fn finds_versions_in_program_output() {
        for (text, want) in [
            ("2.1.354 (Claude Code)", "2.1.354"), ("omp/19.1.1", "19.1.1"), ("Hermes Agent v0.22.5 (2026.9.24) · stable", "0.22.5"),
            ("aws-cli/2.40.3 Python/3.14.8", "2.40.3"), ("version: 0.8.0 (build 1, commit 8642541)", "0.8.0"), ("Jackett v0.25.118", "0.25.118"),
        ] {
            assert_eq!(find_version(text).as_deref(), Some(want));
        }
        assert!(!is_version("1.0; rm -rf /"));
        assert!(!is_version("--flag"));
    }

    #[test]
    fn an_answer_that_is_held_open_is_an_error() {
        // Over sockets and over pipes.
        for bash in ["/usr/bin/bash", "bash"] {
            let ask = |script: &str| run(&[bash, "-c", script], 20);
            let started = Instant::now();
            let e = ask("sleep 60 & echo half an answer").err().expect("cut off");
            assert!(e.contains("did not come to an end") && started.elapsed() < REST * 2, "{e} {:?}", started.elapsed());
            // Something left behind that talks all the time does not make it longer.
            let started = Instant::now();
            assert!(ask("(for i in {1..600}; do echo x; sleep 0.1; done) & echo half").is_err() && started.elapsed() < REST * 2);
            // Nor does something that never stops, and only so much of it is kept.
            let started = Instant::now();
            assert!(ask("yes & echo half").is_err() && started.elapsed() < REST * 2);
            let r = ask("(sleep 1; echo late) & head -c 3000000 /dev/zero; echo no >&2; exit 3").ok().unwrap();
            assert_eq!((r.code, r.out.len(), r.err.as_str()), (3, 3_000_005, "no\n"));
        }
    }

    #[test]
    fn what_comes_after_the_end_does_not_count() {
        let start = Instant::now();
        let end = start + Duration::from_secs(60);
        // The clock at the first look, before the wait, and at every later one, when something is there.
        let read = |later: Instant| {
            let (send, parts) = channel();
            send.send((0, Some(b"x".to_vec()))).unwrap();
            drop(send);
            let looks = std::cell::Cell::new(0);
            whole(&parts, end, &|| if looks.replace(looks.get() + 1) == 0 { start } else { later })
        };
        assert_eq!(read(end - Duration::from_millis(1)), Some([b"x".to_vec(), vec![]]));
        assert_eq!((read(end), read(end + Duration::from_millis(1))), (None, None));
    }

    #[test]
    fn writers_at_the_same_time_do_not_share_a_half_file() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("a.json");
        let texts: Vec<String> = (0..8).map(|n| n.to_string().repeat(300_000)).collect();
        std::thread::scope(|s| {
            let jobs: Vec<_> = texts.iter().map(|t| s.spawn(|| (0..20).try_for_each(|_| write_atomic(&file, t)))).collect();
            jobs.into_iter().for_each(|j| assert_eq!(j.join().unwrap(), Ok(())));
        });
        assert!(texts.contains(&std::fs::read_to_string(&file).unwrap()));
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    }

    #[test]
    fn reads_dates() {
        assert_eq!(parse_time("1970-01-02T00:00:01Z"), Some(86_401));
        assert_eq!(parse_time("2026-12-22T00:00:00.000Z"), Some(1_797_897_600));
        assert_eq!(parse_time("soon"), None);
    }

    #[test]
    fn a_lock_ends_also_when_a_starting_program_has_a_copy() {
        let dir = tempfile::tempdir().unwrap();
        let open = || std::fs::File::create(dir.path().join("lock")).unwrap();
        let file = open();
        let copy = file.try_clone().unwrap();
        let held = Held::take(file).unwrap();
        assert!(Held::take(open()).is_none());
        drop(held);
        assert!(Held::take(open()).is_some());
        drop(copy);
    }

    /// In a process of its own, because the other tests here take and free memory at the same time.
    #[test]
    fn memory_that_is_free_again_goes_back() {
        let me = std::env::current_exe().unwrap();
        let r = std::process::Command::new(me).args(["--ignored", "--exact", "util::tests::free_memory_goes_back"]).output().unwrap();
        let said = String::from_utf8_lossy(&r.stdout);
        assert!(r.status.success() && said.contains("1 passed"), "{said}");
    }

    #[test]
    #[ignore = "started by the test above"]
    fn free_memory_goes_back() {
        // In pages.
        let used = || -> usize { std::fs::read_to_string("/proc/self/statm").unwrap().split(' ').nth(1).unwrap().parse().unwrap() };
        // One small piece at the end of each thread's memory stays in use, as after a real check.
        let kept: Vec<Vec<u8>> = std::thread::scope(|s| {
            let jobs: Vec<_> = (0..8).map(|_| s.spawn(|| { let all = vec![vec![1_u8; 4000]; 10_000]; let last = vec![1; 4000]; drop(all); last })).collect();
            jobs.into_iter().map(|j| j.join().unwrap()).collect()
        });
        let before = used();
        give_back();
        assert!(used() + 40_000 < before, "{before} pages before, {} after", used());
        drop(kept);
    }
}
