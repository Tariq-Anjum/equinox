//! Folders with git, wherever they are: whose they are, what their server has that they do not, and the way there. Looking changes nothing and starts
//! nothing a folder names (`git.rs`). An update is tried in a throw-away copy first, and the folder only moves forward.
use super::*;
use crate::assistant::clean;
use crate::util::*;
use git::{Address, Answer, Folder, News, Refs, Remote, Settings};
use servers::{Leave, Owner};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

/// The search for folders may take this long. What was found before is looked at in any case.
const SEARCH: Duration = Duration::from_secs(45);
/// The line that says what was searched.
pub const SEARCHED: &str = "project:(search)";
/// Servers are asked side by side, but not all at once.
const AT_ONCE: usize = 8;

/// What a folder with git is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Own,
    Others,
    /// Nothing says whose it is.
    Unknown,
    /// Below a hidden folder. The program is known when the path names it.
    Program(Option<String>),
    /// The same repository as another folder here.
    Copy,
    /// A second working folder that shares its history with another one here.
    Worktree,
    NoServer,
    /// Several servers, and nothing says which one counts.
    Several,
}

impl Kind {
    pub fn words(&self) -> String {
        match self {
            Kind::Own => "Your own project.".into(),
            Kind::Others => "Somebody else's repository.".into(),
            Kind::Unknown => "A repository.".into(),
            Kind::Program(Some(p)) => format!("Belongs to {p}, which looks after it itself."),
            Kind::Program(None) => "Lies in a hidden folder, so the program that made it looks after it.".into(),
            Kind::Copy => "a copy".into(),
            Kind::Worktree => "a second working folder".into(),
            Kind::NoServer => "It is only on this computer: no server is set up for it.".into(),
            Kind::Several => "It has several servers and none of them is chosen, so none was asked.".into(),
        }
    }
}

/// Kept between two checks, so that the search for new folders does not hold up the others.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Memory {
    folders: Vec<(PathBuf, PathBuf)>,
    /// By the two states and the number of tags: what lies between two states never changes.
    /// `None`: the server would not tell, and is not asked for the same once more.
    news: BTreeMap<String, Option<News>>,
}

/// Everything known about one folder without asking anybody.
struct Here {
    folder: Folder,
    settings: Settings,
    /// Its settings could not be read, so nothing else in it was looked at.
    unread: bool,
    head: Option<String>,
    branch: Option<String>,
    /// The name of the server in the settings, the branch there, and whether the settings say so.
    server: Option<(String, String, bool)>,
    remote: Option<Remote>,
    hidden: Option<Hidden>,
    worked: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Hidden {
    program: Option<String>,
    /// It is the settings folder itself, not something deeper in it. Many people keep theirs in git.
    whole: bool,
}

type Question = (String, Option<String>);

/// Answers of servers by address and branch, and the news between two states. Shared by both rounds of a check.
#[derive(Default)]
struct Asked {
    refs: Mutex<BTreeMap<Question, std::result::Result<Refs, Answer>>>,
    news: Mutex<BTreeMap<String, Option<News>>>,
}

pub fn scan(ctx: &Ctx) -> Result<Vec<Item>> {
    let file = crate::engine::state_dir().join("git-folders.json");
    let owner = Owner::of_this_computer(&ctx.prefs.servers);
    Ok(check(&ctx.prefs, &file, &owner, || folders::everywhere(&ctx.prefs.folders, SEARCH)))
}

/// `file`: what the last check left behind.
fn check(prefs: &policy::Prefs, file: &Path, owner: &Owner, search: impl FnOnce() -> folders::Found + Send) -> Vec<Item> {
    let mut memory: Memory = std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let asked = Asked { news: Mutex::new(std::mem::take(&mut memory.news)), ..Asked::default() };
    // What the owner took off the list is not asked about once more either.
    memory.folders.retain(|(f, _)| !prefs.folders.not.iter().any(|n| f.starts_with(n)));
    let (mut found, early) = std::thread::scope(|s| {
        let search = s.spawn(search);
        let early = (!memory.folders.is_empty()).then(|| repositories(&memory.folders, owner, &asked));
        (search.join().unwrap_or_default(), early)
    });
    if found.cut_short {
        let more: Vec<_> = memory.folders.iter().filter(|f| !found.folders.contains(f)).cloned().collect();
        found.folders.extend(more);
        found.folders.sort();
    }
    let same = found.folders == memory.folders;
    let looked = early.filter(|_| same).unwrap_or_else(|| repositories(&found.folders, owner, &asked));
    let used = &looked.used;
    let mut news = asked.news.into_inner().unwrap_or_else(|e| e.into_inner());
    news.retain(|k, _| used.contains(k));
    // Without it the next check only takes longer.
    drop(serde_json::to_string(&Memory { folders: found.folders.clone(), news }).map(|t| write_private(file, &t)));
    let mut items = looked.items;
    for i in &mut items {
        if i.target.as_ref().is_some_and(|t| prefs.skipped.get(&i.id) == Some(&t.version)) {
            i.status = Status::Current;
            i.target = None;
            i.reasons.push("You skipped this one.".into());
        }
    }
    if !found.folders.is_empty() || found.cut_short {
        items.push(overview(&found, items.len(), &looked.counts));
    }
    items
}

#[derive(Default)]
struct Counts {
    copies: usize,
    parts: usize,
    broken: usize,
    /// Programs with a line of their own, by name.
    tools: Vec<String>,
}

#[derive(Default)]
struct Looked {
    items: Vec<Item>,
    counts: Counts,
    used: Vec<String>,
}

/// Where the numbers of the search stand: nobody has to read it, but everybody can.
fn overview(found: &folders::Found, lines: usize, c: &Counts) -> Item {
    let mut item = new_item("project", SEARCHED.trim_start_matches("project:"), "Search for git folders");
    item.stage = Stage::Projects;
    item.installed = Some(format!("{lines} repositories in {}", many(found.folders.len(), "folder")));
    let mut say = |n: usize, what: &str, more: &str| {
        if n > 0 {
            item.details.push(format!("{what}: {n}.{more}"));
        }
    };
    say(c.copies, "Copies and second working folders", " They stand in the details of their repository.");
    say(c.parts, "Parts of another project here", " That one says which state they have.");
    say(c.tools.len(), "Belong to programs with a line of their own", &format!(" {}.", c.tools.join(", ")));
    say(c.broken, "Only look like git", " Their history is gone, or belongs to another user.");
    say(found.caches, "Not searched, because they are caches, trash, downloaded parts, results of builds or containers", "");
    say(found.foreign, "Not entered, because they belong to other users", "");
    say(found.other_disk, "Not entered, because another disk starts there", "");
    say(found.not_wanted, "Left out because you said so", "");
    item.details.extend(found.network.iter().map(|p| format!("Not searched, because it is on another computer: {}", p.display())));
    item.reasons.push("Everything with git below your home folder and on your other disks was looked at.".into());
    if found.cut_short {
        item.status = Status::CannotCheck(format!("The search for git folders was stopped after {} seconds, so new ones can be missing.", SEARCH.as_secs()));
    }
    item
}

fn many(n: usize, what: &str) -> String {
    if n == 1 { format!("1 {what}") } else { format!("{n} {what}s") }
}

/// Does the same with everything, some at a time, and keeps the order.
fn side_by_side<T: Sync, R: Send>(all: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let (next, done) = (AtomicUsize::new(0), Mutex::new(vec![]));
    std::thread::scope(|s| {
        for _ in 0..AT_ONCE.min(all.len()) {
            s.spawn(|| {
                while let Some((n, one)) = Some(next.fetch_add(1, Relaxed)).and_then(|n| Some((n, all.get(n)?))) {
                    let r = work(one);
                    done.lock().unwrap_or_else(|e| e.into_inner()).push((n, r));
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap_or_else(|e| e.into_inner());
    done.sort_by_key(|(n, _)| *n);
    done.into_iter().map(|(_, r)| r).collect()
}

/// One line for each repository.
fn repositories(found: &[(PathBuf, PathBuf)], owner: &Owner, asked: &Asked) -> Looked {
    let mut counts = Counts::default();
    let uid = folders::my_uid();
    let mut mine = vec![];
    for (path, root) in found {
        match git::folder(path, uid) {
            None => counts.broken += 1,
            Some(f) if f.part => counts.parts += 1,
            Some(f) => match catalog::owner_of(path) {
                Some(tool) => counts.tools.push(tool),
                None => mine.push((f, root)),
            },
        }
    }
    let all = side_by_side(&mine, |(f, root)| survey(f, root));
    let groups = grouped(&all);
    counts.copies = all.len() - groups.len();
    let mut done = side_by_side(&groups, |g| line(g, owner, asked));
    set_apart(&mut done);
    let mut looked = Looked { counts, ..Looked::default() };
    for (item, _, used) in done {
        looked.items.push(item);
        looked.used.extend(used);
    }
    looked.items.sort_by(|a, b| (a.name.to_lowercase(), &a.id).cmp(&(b.name.to_lowercase(), &b.id)));
    looked
}

/// Two repositories with one name get more of their address or path in front.
fn set_apart(lines: &mut [(Item, Vec<String>, Option<String>)]) {
    for more in 1..4 {
        let names: Vec<String> = lines.iter().map(|(i, ..)| i.name.clone()).collect();
        for (item, long, _) in lines.iter_mut().filter(|(i, ..)| names.iter().filter(|n| **n == i.name).count() > 1) {
            item.name = long[long.len().saturating_sub(more + 1)..].join("/");
        }
    }
}

fn survey(folder: &Folder, root: &Path) -> Here {
    let read = folder.settings();
    let unread = read.is_none();
    let settings = read.unwrap_or_default();
    let branch = if unread { None } else { folder.branch() };
    let server = server_of(&settings, branch.as_deref());
    let url = server.as_ref().map(|(name, ..)| settings.get(&format!("remote.{name}.url")).unwrap_or(name).clone());
    let several = servers_in(&settings).nth(1).map(|_| Remote::Several);
    Here {
        unread,
        head: if unread { None } else { folder.head() },
        remote: url.map(|u| Remote::of(&u, &folder.path)).or(several),
        hidden: hidden(folder.path.strip_prefix(root).unwrap_or(&folder.path)),
        worked: folder.worked(),
        folder: folder.clone(),
        branch,
        server,
        settings,
    }
}

/// The names of the servers in the settings.
fn servers_in(settings: &Settings) -> impl Iterator<Item = &str> {
    settings.keys().filter_map(|k| k.strip_prefix("remote.")?.strip_suffix(".url"))
}

/// The server a branch follows, and the branch there. Without that: the usual server, or the only one, and the same name.
fn server_of(settings: &Settings, branch: Option<&str>) -> Option<(String, String, bool)> {
    let of = |what: &str| branch.and_then(|b| settings.get(&format!("branch.{b}.{what}"))).filter(|v| !v.is_empty());
    if let (Some(server), Some(there)) = (of("remote").filter(|r| *r != "."), of("merge")) {
        return Some((server.clone(), there.strip_prefix("refs/heads/").unwrap_or(there).to_owned(), true));
    }
    let mut names = servers_in(settings);
    let first = names.next()?;
    let name = match names.next() {
        _ if settings.get("remote.origin.url").is_some() => "origin",
        None => first,
        Some(_) => return None,
    };
    Some((name.into(), branch.unwrap_or("").into(), false))
}

/// By the path below the place where the search began.
fn hidden(path: &Path) -> Option<Hidden> {
    let parts: Vec<String> = path.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    let at = parts.iter().position(|p| p.starts_with('.') && p.len() > 1)?;
    if at > 0 {
        return Some(Hidden { program: None, whole: false });
    }
    let n = match parts[0].as_str() {
        ".local" | ".var" => 2,
        ".config" => 1,
        _ => 0,
    };
    Some(Hidden { program: parts.get(n).map(|p| clean(p.trim_start_matches('.'), 40)), whole: parts.len() == n + 1 })
}

/// Which folders are the same repository: by the address of their server, else by the folder they were copied from, else by their very first state.
/// The folder for the line comes first: one with a server, not hidden, and of those the last one worked in.
fn grouped(all: &[Here]) -> Vec<Vec<&Here>> {
    let served = |h: &Here| if let Some(Remote::Server(a)) = &h.remote { Some(a.key()) } else { None };
    let firsts = if all.iter().any(|h| served(h).is_none()) { side_by_side(all, |h| if h.unread { None } else { h.folder.first() }) } else { vec![None; all.len()] };
    let name = |n: usize| {
        // A copy of a copy leads to a server in a few steps.
        let mut at = n;
        for _ in 0..5 {
            let Some(Remote::Folder(from)) = &all[at].remote else { break };
            let Some(next) = std::fs::canonicalize(from).ok().and_then(|p| all.iter().position(|h| h.folder.path == p || h.folder.common == p)) else { break };
            at = next;
        }
        // Somebody else's and the owner's own version of it have the same first state, so the one worked in last counts.
        let twin = || (0..all.len()).filter(|m| firsts[n].is_some() && firsts[*m] == firsts[n] && served(&all[*m]).is_some()).max_by_key(|m| all[*m].worked);
        let start = || firsts[n].clone().unwrap_or_else(|| all[n].folder.common.display().to_string());
        served(&all[at]).or_else(|| served(&all[twin()?])).unwrap_or_else(start)
    };
    let mut groups: BTreeMap<String, Vec<&Here>> = BTreeMap::new();
    for (n, h) in all.iter().enumerate() {
        groups.entry(name(n)).or_default().push(h);
    }
    let rank = |h: &&Here| (served(h).is_none(), h.hidden.is_some(), std::cmp::Reverse(h.worked), h.folder.path.as_os_str().len(), h.folder.path.clone());
    groups.into_values().map(|mut g| { g.sort_by_key(rank); g }).collect()
}

/// By evidence only. An account of the owner that is not the repository's says it is somebody else's only when none of its last states is the owner's either.
fn whose(address: &Address, email: Option<&str>, writers: &[String], accounts: &[(String, String)]) -> Kind {
    let (host, account) = address.account();
    let here: Vec<&str> = accounts.iter().filter(|(h, _)| *h == host).map(|(_, a)| a.as_str()).collect();
    let own = email.map_or(0, |e| writers.iter().filter(|w| w.eq_ignore_ascii_case(e)).count());
    if here.contains(&account.as_str()) || own > 0 && own * 2 >= writers.len() {
        Kind::Own
    } else if !here.is_empty() && own == 0 {
        Kind::Others
    } else {
        Kind::Unknown
    }
}

fn kind(h: &Here, accounts: &[(String, String)]) -> Kind {
    let whose = match &h.remote {
        Some(Remote::Server(a)) => whose(a, h.settings.get("user.email").map(String::as_str), &h.folder.writers(), accounts),
        Some(Remote::Several) => Kind::Several,
        _ => Kind::NoServer,
    };
    match &h.hidden {
        // The owner's own settings, kept in git.
        Some(hidden) if !(hidden.whole && whose == Kind::Own) => Kind::Program(hidden.program.clone()),
        _ => whose,
    }
}

/// What the server has for a folder.
#[derive(Debug, PartialEq, Eq)]
struct Verdict {
    answer: Answer,
    /// The state to move to, its whole name at the server, and the tag if a version is meant.
    to: Option<(String, String, Option<String>)>,
}

fn judge(head: &str, branch: Option<&str>, tags: &[String], refs: &Refs) -> Verdict {
    let to = |state: &str, name: String, tag: Option<&str>| Verdict { answer: if state == head { Answer::Same } else { Answer::New }, to: Some((state.into(), name, tag.map(str::to_owned))) };
    if let Some(b) = branch {
        return refs.branch.as_ref().map_or(Verdict { answer: Answer::OnlyHere, to: None }, |state| to(state, format!("refs/heads/{b}"), None));
    }
    match (tags.iter().find(|t| git::version_in(t).is_some()), &refs.main) {
        (Some(now), _) => match git::newer_tags(now, &refs.tags).first() {
            Some((tag, state)) => to(state, format!("refs/tags/{tag}"), Some(tag)),
            None => Verdict { answer: Answer::Same, to: None },
        },
        (None, Some((_, state))) => to(state, "HEAD".into(), None),
        (None, None) => Verdict { answer: Answer::OnlyHere, to: None },
    }
}

/// The new work in one sentence.
fn news_words(server: &str, tag: Option<&str>, news: Option<&News>) -> String {
    let newest = news.and_then(|n| n.lines.first()).filter(|l| !l.is_empty()).map(|l| format!(" Newest: “{l}”")).unwrap_or_default();
    let commits = news.map(|n| if n.behind == 1 { "1 new change".to_owned() } else { format!("{} new changes", n.behind) });
    let version = tag.or_else(|| news?.tags.first().map(String::as_str)).and_then(git::version_in).map(|(_, v)| format!("{} {v}", if channel_of(v) == Channel::Stable { "version" } else { "test version" }));
    let what: Vec<String> = version.into_iter().chain(commits).collect();
    if what.is_empty() { Answer::New.words(server) } else { format!("{server} has {}.{newest}", what.join(" with ")) }
}

/// The line of one repository, longer names for it, and the piece of memory it used.
fn line(group: &[&Here], owner: &Owner, asked: &Asked) -> (Item, Vec<String>, Option<String>) {
    let h = group[0];
    let kind = kind(h, &owner.accounts);
    let (mut item, long) = described(h, &kind);
    let tested = entry(&h.folder.path).is_some_and(|c| !c.test.is_empty());
    let when = if tested { " after the checks pass" } else { "" };
    item.undo = format!("Your working folder is only moved forward{when}, and only if nothing of yours is changed by it. The earlier state stays in the project's history.");
    if tested && h.head.is_some() {
        item.actions.push(Action::Test);
    } else if kind == Kind::Own {
        item.details.push("No checks are set up for this project yet.".into());
    }
    let mut used = None;
    match &h.head {
        None if h.unread => item.status = Status::CannotCheck("Its settings could not be read, so nothing else in it was looked at.".into()),
        None => item.status = Status::CannotCheck("It has no saved history yet.".into()),
        Some(head) => {
            let tags = if h.branch.is_none() { h.folder.tags() } else { vec![] };
            let version = tags.iter().find(|t| git::version_in(t).is_some());
            item.installed = Some(version.map_or(head[..7].to_owned(), |t| clean(t, 60)));
            item.details.push(checked_out(h.branch.as_deref(), version));
            match &h.remote {
                Some(Remote::Server(a)) => {
                    let leave = owner.leave(a);
                    if leave.asks() {
                        item.details.extend((leave != Leave::WellKnown).then(|| leave.words(a.server())));
                        used = compare_with_server(&mut item, h, a, head, &tags, &kind, tested, asked);
                    } else {
                        item.status = Status::CannotCheck(leave.words(a.server()));
                        item.advice = Advice::YourCall;
                        item.meta.insert(WAITS.into(), a.host.clone());
                    }
                }
                Some(Remote::Other) => item.status = Status::CannotCheck("Its server is reached through a program of its own, and looking starts none.".into()),
                Some(Remote::Several) => item.reasons.push(Kind::Several.words()),
                _ => item.reasons.push(Kind::NoServer.words()),
            }
        }
    }
    if tested && item.status == Status::Current && forward::starts(&h.folder, &h.settings).is_none() {
        offer_libraries(&mut item, &h.folder.path);
    }
    if group.len() > 1 {
        item.details.push("Also on this computer:".into());
        item.details.extend(group[1..].iter().map(|c| copy(c)));
    }
    (item, long, used)
}

fn described(h: &Here, kind: &Kind) -> (Item, Vec<String>) {
    let path = h.folder.path.display().to_string();
    let words = |p: &str| p.split('/').filter(|w| !w.is_empty()).map(|w| clean(w, 60)).collect::<Vec<_>>();
    let long = if let Some(Remote::Server(a)) = &h.remote { words(&a.shown()) } else { words(&path) };
    let mut item = new_item("project", &path, long.last().map_or("", String::as_str));
    item.stage = Stage::Projects;
    item.path = Some(h.folder.path.clone());
    if !matches!(kind, Kind::NoServer | Kind::Several) {
        item.details.push(kind.words());
    }
    match &h.remote {
        Some(Remote::Server(a)) => item.details.push(format!("Server: {}", clean(&a.shown(), 200))),
        Some(Remote::Folder(from)) => item.details.push(format!("Made from {}", clean(&from.display().to_string(), 200))),
        _ => {}
    }
    (item, long)
}

fn copy(c: &Here) -> String {
    let what = if c.folder.worktree { Kind::Worktree } else { Kind::Copy };
    let branch = c.branch.as_ref().map(|b| format!(", branch {}", clean(b, 60))).unwrap_or_default();
    format!("  {} ({}{branch})", clean(&c.folder.path.display().to_string(), 300), what.words())
}

fn checked_out(branch: Option<&str>, version: Option<&String>) -> String {
    match (branch, version) {
        (Some(b), _) => format!("Branch: {}", clean(b, 100)),
        (None, Some(t)) => format!("Version {} is checked out, no branch", clean(t, 60)),
        (None, None) => "One state is checked out, no branch".into(),
    }
}

fn offer_libraries(item: &mut Item, dir: &Path) {
    let libraries = outdated_libraries(dir);
    if libraries > 0 {
        item.meta.insert("libraries".into(), libraries.to_string());
        item.reasons.push(format!("{libraries} building blocks (libraries) have newer versions that should fit."));
        item.status = Status::Available;
        item.advice = Advice::YourCall;
        item.target = Some(Candidate { version: format!("{libraries} library updates"), channel: Channel::Stable, published: None });
        item.actions.insert(0, Action::Update);
        item.undo = "The result is kept as a separate branch for you to look at. Your current work does not change.".into();
    }
}

/// Looks the answer up, or finds it out and keeps it.
fn remembered<K: Ord + Clone, V: Clone>(all: &Mutex<BTreeMap<K, V>>, key: &K, find: impl FnOnce() -> V) -> V {
    let known = all.lock().unwrap_or_else(|e| e.into_inner()).get(key).cloned();
    known.unwrap_or_else(|| {
        let answer = find();
        all.lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone(), answer.clone());
        answer
    })
}

#[allow(clippy::too_many_arguments)]
fn compare_with_server(item: &mut Item, h: &Here, a: &Address, head: &str, tags: &[String], kind: &Kind, tested: bool, asked: &Asked) -> Option<String> {
    let there = h.branch.as_ref().and(h.server.as_ref()).map(|(_, b, _)| b.clone());
    if h.branch.is_some() && h.server.as_ref().is_some_and(|(.., follows)| !follows) {
        item.details.push("This branch follows none on the server, so it is compared with the one of the same name.".into());
    }
    let refs = match remembered(&asked.refs, &(a.ask.clone(), there.clone()), || git::ask(&a.ask, there.as_deref())) {
        Ok(refs) => refs,
        Err(why) => {
            item.status = Status::CannotCheck(why.words(a.server()));
            return None;
        }
    };
    let verdict = judge(head, there.as_deref(), tags, &refs);
    let Some((state, name, tag)) = verdict.to.filter(|_| verdict.answer == Answer::New) else {
        item.reasons.push(verdict.answer.words(a.server()));
        return None;
    };
    let key = format!("{head}..{state} {}", refs.tags.len());
    let to = NewWork {
        folder: h.folder.path.clone(),
        branch: h.branch.clone().unwrap_or_default(),
        head: head.into(),
        server: h.server.as_ref().map(|(name, ..)| name.clone()).unwrap_or_default(),
        address: refs.at.clone(),
        from: name,
        state: state.clone(),
        settings: h.settings.mark(),
    };
    let news = remembered(&asked.news, &key, || git::news(&h.folder, &to, &refs.tags));
    if let Some(n) = news.as_ref().filter(|n| n.behind == 0) {
        item.reasons.push(format!("{} This computer has {} that {} does not have.", Answer::Same.words(a.server()), many(n.ahead, "change"), a.server()));
        return Some(key);
    }
    item.status = Status::Available;
    item.advice = Advice::YourCall;
    item.risk = Risk::Careful;
    item.target = Some(Candidate { version: tag.as_ref().map_or(state[..7].to_owned(), |t| clean(t, 60)), channel: Channel::Stable, published: None });
    if let Some(n) = &news {
        show(item, a.server(), n);
    }
    let words = news_words(a.server(), tag.as_deref(), news.as_ref());
    if let Kind::Program(_) = kind {
        item.advice = Advice::Wait;
        item.reasons.extend([kind.words(), words]);
    } else {
        offer(item, h, &to, news.as_ref().map(|n| n.ahead), tested, words);
    }
    Some(key)
}

fn show(item: &mut Item, server: &str, n: &News) {
    if !n.tags.is_empty() {
        item.details.push(format!("New versions: {}", n.tags[..n.tags.len().min(10)].join(", ")));
    }
    item.details.push(format!("New on {server}:"));
    item.details.extend(n.lines.iter().map(|l| format!("  {l}")));
    if n.behind > n.lines.len() {
        item.details.push(format!("  and {} more", n.behind - n.lines.len()));
    }
}

/// Whether the folder can be moved forward to the new work, and in `words` what is new. `ahead`: how many changes only this computer has, if that is known.
fn offer(item: &mut Item, h: &Here, to: &NewWork, ahead: Option<usize>, tested: bool, words: String) {
    // Where a list shows one reason, it is the last, or the first when something has to be done before.
    if h.branch.is_none() {
        item.reasons.push("One fixed state is checked out here, so this app does not move it.".into());
    } else if let Some(n @ 1..) = ahead {
        item.reasons.push(format!("This computer has {} of its own, so the two have to be joined by hand.", many(n, "change")));
    } else if ahead.is_none() {
        item.reasons.push("Part of its history is missing, so it could not be told whether this computer has changes of its own. This app does not move it.".into());
    } else if let Some(program) = forward::starts(&h.folder, &h.settings) {
        let there = to.from.trim_start_matches("refs/heads/");
        item.reasons.extend([program.words(), forward::by_hand(&h.folder.path, &to.server, there)]);
    } else {
        let unsaved = h.folder.unsaved(&h.settings);
        if unsaved != Some(0) {
            item.advice = Advice::FixFirst;
            item.reasons.push(match unsaved {
                Some(n) => format!("{words} First save or finish your {}. They will not be touched.", many(n, "unsaved change")),
                None => format!("{words} It could not be told whether something in the folder is unsaved, so it is left alone."),
            });
            return;
        }
        if let Ok(facts) = serde_json::to_string(to) {
            item.meta.insert(NEW_WORK.into(), facts);
            item.actions.insert(0, Action::Update);
            if tested {
                item.advice = Advice::Update;
                item.risk = Risk::Low;
            } else {
                item.reasons.push("No checks are set up, so the new work cannot be tested first.".into());
            }
        }
    }
    item.reasons.push(words);
}

/// Compatible library updates for Rust projects. Writes nothing. A folder can name programs that cargo starts, so only projects whose checks the owner set up are asked.
fn outdated_libraries(dir: &Path) -> usize {
    if !dir.join("Cargo.lock").exists() {
        return 0;
    }
    let manifest = dir.join("Cargo.toml").display().to_string();
    run(&["cargo", "update", "--dry-run", "--color=never", "--manifest-path", &manifest], 45)
        .map_or(0, |r| r.err.lines().filter(|l| l.trim_start().starts_with("Updating ") && l.contains(" -> ")).count())
}

/// The checks the owner set up for exactly this folder. Another copy of the same project has none: nobody said yes to what is in that one.
fn entry(dir: &Path) -> Option<&'static catalog::Project> {
    listed(&catalog::load().project, dir)
}

fn listed<'a>(all: &'a [catalog::Project], dir: &Path) -> Option<&'a catalog::Project> {
    let real = std::fs::canonicalize(dir).ok()?;
    all.iter().find(|p| std::fs::canonicalize(expand(&p.dir)).is_ok_and(|d| d == real))
}

/// Runs a project's own code in a closed-off copy: no home folder, no passwords or keys, no other projects, and
/// internet only while libraries are downloaded.
fn closed_off(argv: &[&str], checks: Option<&catalog::Project>, internet: bool) -> Step {
    let home = home().display().to_string();
    let (cargo, rustup) = (format!("{home}/.cargo/registry"), format!("{home}/.rustup"));
    let mut full = strings(&["bwrap"]);
    full.extend(strings(&CLOSED_OFF));
    full.extend(strings(&[
        "--tmpfs", "/tmp", "--tmpfs", &home,
        "--ro-bind-try", &rustup, &rustup,
        // Already downloaded libraries can be read. New ones land in this run's own folder.
        "--bind", "{work}/cargo", &format!("{home}/.cargo"),
    ]));
    if Path::new(&cargo).is_dir() {
        full.extend(strings(&["--overlay-src", &cargo, "--overlay", "{work}/layer", "{work}/layer-tmp", &cargo]));
    }
    full.extend(strings(&["--bind", "{work}/copy", "{work}/copy", "--ro-bind", "{work}/copy/.git", "{work}/copy/.git", "--chdir", "{work}/copy"]));
    for (k, v) in [("HOME", home.as_str()), ("PATH", "/usr/bin"), ("LANG", "C.UTF-8"), ("NO_COLOR", "1"), ("CARGO_NET_OFFLINE", if internet { "false" } else { "true" })] {
        full.extend(strings(&["--setenv", k, v]));
    }
    for (n, from) in checks.iter().flat_map(|p| p.needs.iter().map(|n| (n, expand(&p.dir).with_file_name(n)))) {
        full.extend(strings(&["--ro-bind", &from.display().to_string(), &format!("{{work}}/{n}")]));
    }
    if internet {
        full.extend(strings(&["--share-net", "--ro-bind-try", "/run/systemd/resolve", "/run/systemd/resolve"]));
    }
    full.push("--".into());
    full.extend(strings(argv));
    Step::Run { argv: full, cwd: None }
}

pub fn plan(item: &Item, action: Action) -> Result<Plan> {
    let dir = item.path.clone().ok_or("Folder unknown.")?;
    let here = dir.to_str().ok_or("Folder unknown.")?;
    let git = |at: &str, args: &[&str]| Step::Git { dir: at.into(), args: strings(args) };
    let head = git::folder(&dir, folders::my_uid()).and_then(|f| f.head()).ok_or("It has no saved history yet.")?;
    // {work} becomes this run's private folder, deleted at the end. Its copy shares nothing with the project.
    let copy = |from: &str, commit: &str| {
        vec![
            Step::Run { argv: strings(&["mkdir", "{work}/cargo", "{work}/layer", "{work}/layer-tmp"]), cwd: None },
            git("{work}", &["clone", "--quiet", "--no-checkout", "--", here, "{work}/copy"]),
            git("{work}/copy", &["fetch", "--quiet", "--", from, commit]),
            git("{work}/copy", &["checkout", "--quiet", "--detach", commit]),
        ]
    };
    let checks = entry(&dir);
    let tests = checks.map_or(&[][..], |p| &p.test);
    let check = || {
        let libraries = tests.iter().any(|t| t[0] == "cargo").then(|| closed_off(&["cargo", "fetch", "--locked"], checks, true));
        libraries.into_iter().chain(tests.iter().map(|t| closed_off(&t.iter().map(String::as_str).collect::<Vec<_>>(), checks, false)))
    };
    let mut steps = vec![];
    let mut to = None;
    let mut warnings = vec![];
    match (action, item.meta.get(NEW_WORK)) {
        (Action::Test, _) => {
            steps.extend(copy("origin", &head));
            steps.extend(check());
            warnings.push("Only saved (committed) work is tested, in a separate copy.".to_owned());
        }
        (Action::Update, Some(facts)) => {
            let new: NewWork = serde_json::from_str(facts).map_err(|_| forward::CHANGED)?;
            if new.head != head || new.folder != dir {
                return Err(forward::CHANGED.into());
            }
            to = Some(new.state[..new.state.len().min(7)].to_owned());
            // Both look first whether the folder is still what it was at the check.
            steps.push(Step::Bring(new.clone()));
            if !tests.is_empty() {
                steps.extend(copy("{work}/store", &new.state));
                steps.extend(check());
            }
            steps.push(Step::Forward(new));
            warnings.push(if tests.is_empty() {
                "No checks are set up for this project, so nothing is tested.".into()
            } else {
                "The new work is tried first in a closed-off copy that cannot see your files, passwords or the internet.".into()
            });
        }
        (Action::Update, None) => {
            let branch = format!("update-all/{}", now());
            steps.extend(copy("origin", &head));
            steps.push(closed_off(&["cargo", "update"], checks, true));
            // Saved before any of the new code runs, so the checks cannot change what is kept.
            steps.push(git("{work}/copy", &["commit", "--quiet", "-am", "Update compatible libraries"]));
            steps.extend(check());
            steps.push(git(here, &["fetch", "--quiet", "--no-tags", "--no-write-fetch-head", "--", "{work}/copy", &format!("HEAD:refs/heads/{branch}")]));
            warnings.push(format!("The tested result is kept on the branch {branch}. Nothing is sent to a server."));
            to = Some(branch);
        }
        _ => return Err("Not possible for projects.".into()),
    }
    let mut p = new_plan(item, action, to, steps);
    p.warnings.extend(warnings);
    p.warnings.extend(checks.map(|p| p.note.clone()).filter(|n| !n.is_empty()));
    p.busy.clear();
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::git::tests::{Server, commit, git};
    use super::*;

    /// A home folder with one server beside it.
    struct World {
        dir: tempfile::TempDir,
        daemon: Server,
    }

    impl World {
        fn new(repositories: &[&str]) -> Self {
            let dir = tempfile::tempdir().unwrap();
            for r in repositories {
                std::fs::create_dir_all(dir.path().join("server").join(r)).unwrap();
                let at = dir.path().join("server").join(r);
                git(&at, &["init", "-q"]);
                commit(&at, &format!("first of {r}"));
            }
            std::fs::create_dir_all(dir.path().join("home")).unwrap();
            Self { daemon: Server::new(&dir.path().join("server")), dir }
        }

        fn server(&self, name: &str) -> PathBuf {
            self.dir.path().join("server").join(name)
        }

        fn home(&self, name: &str) -> PathBuf {
            self.dir.path().join("home").join(name)
        }

        /// A copy that knows its owner by an address nobody else has.
        fn clone(&self, name: &str, to: &str) -> PathBuf {
            git(self.dir.path(), &["clone", "-q", &self.daemon.at(name), self.home(to).to_str().unwrap()]);
            git(&self.home(to), &["config", "user.email", "nobody@example.org"]);
            self.home(to)
        }

        /// Its owner said yes to the server.
        fn owner(&self) -> Owner {
            Owner { yes: vec![self.host()], ..Owner::default() }
        }

        fn host(&self) -> String {
            format!("127.0.0.1:{}", self.daemon.1)
        }

        fn search(&self) -> folders::Found {
            folders::below(&[self.dir.path().join("home")], &[], Duration::from_secs(60))
        }

        fn look(&self) -> Looked {
            repositories(&self.search().folders, &self.owner(), &Asked::default())
        }
    }

    fn new_work(i: &Item) -> NewWork {
        serde_json::from_str(&i.meta[NEW_WORK]).unwrap()
    }

    /// The two steps of an update.
    fn update(n: &NewWork) -> Result<()> {
        let work = tempfile::tempdir().unwrap();
        forward::bring(n, work.path())?;
        forward::forward(n, work.path())
    }

    fn of<'a>(looked: &'a Looked, path: &Path) -> &'a Item {
        looked.items.iter().find(|i| i.path.as_deref() == Some(path)).unwrap_or_else(|| panic!("{path:?} {:?}", looked.items.iter().map(|i| &i.id).collect::<Vec<_>>()))
    }

    fn last(i: &Item) -> &str {
        i.reasons.last().map_or("", String::as_str)
    }

    #[test]
    fn a_line_says_what_is_new() {
        let w = World::new(&["me/app", "you/tool", "you/old", "you/plugin"]);
        git(&w.server("you/tool"), &["tag", "v1.0.0"]);
        let (app, tool, old, plugin) = (w.clone("me/app", "work/app"), w.clone("you/tool", "tool"), w.clone("you/old", "old"), w.clone("you/plugin", ".local/share/editor/plugin"));
        // A version, not a branch.
        git(&tool, &["checkout", "-q", "v1.0.0"]);
        for r in ["me/app", "you/tool", "you/plugin"] {
            commit(&w.server(r), "Repairs the door");
            git(&w.server(r), &["tag", "v1.1.0"]);
        }
        let looked = w.look();
        assert_eq!((looked.items.len(), looked.counts.copies, looked.counts.broken), (4, 0, 0));
        let new = "127.0.0.1";
        let host = format!("{new}:{}", w.daemon.1);
        let app = of(&looked, &app);
        assert_eq!((&app.status, app.advice, app.name.as_str()), (&Status::Available, Advice::YourCall, "app"));
        assert_eq!(last(app), format!("{host} has version 1.1.0 with 1 new change. Newest: “Repairs the door”"));
        assert!(app.actions.contains(&Action::Update) && app.details.iter().any(|d| d == "  Repairs the door"), "{app:?}");
        let to = new_work(app);
        assert_eq!((to.branch.as_str(), to.server.as_str(), to.from.as_str(), to.address, to.head), ("main", "origin", "refs/heads/main", w.daemon.at("me/app"), git(&w.home("work/app"), &["rev-parse", "HEAD"])));
        let tool = of(&looked, &tool);
        assert_eq!((tool.installed.as_deref(), tool.target.as_ref().map(|t| t.version.as_str()), tool.actions.len()), (Some("v1.0.0"), Some("v1.1.0"), 0));
        let old = of(&looked, &old);
        assert_eq!((&old.status, last(old)), (&Status::Current, format!("Nothing new on {host}.").as_str()));
        let plugin = of(&looked, &plugin);
        assert_eq!((plugin.advice, plugin.actions.len(), plugin.reasons[0].as_str()), (Advice::Wait, 0, "Belongs to editor, which looks after it itself."));
        assert!(looked.items.iter().all(|i| !format!("{i:?}").contains("GitHub")));
    }

    #[test]
    fn the_real_upstream_counts() {
        let w = World::new(&["a", "b"]);
        let mine = w.clone("a", "x");
        git(&w.server("b"), &["pull", "-q", w.server("a").to_str().unwrap(), "main", "--allow-unrelated-histories", "--no-rebase"]);
        git(&w.server("b"), &["branch", "-m", "trunk"]);
        git(&mine, &["remote", "add", "work", &w.daemon.at("b")]);
        git(&mine, &["fetch", "-q", "work"]);
        git(&mine, &["switch", "-qc", "own", "work/trunk"]);
        let item = w.look().items.remove(0);
        assert_eq!((&item.status, item.name.as_str()), (&Status::Current, "b"));
        commit(&w.server("b"), "news");
        let mut item = w.look().items.remove(0);
        let to = new_work(&item);
        assert_eq!((to.branch.as_str(), to.server.as_str(), to.from.as_str()), ("own", "work", "refs/heads/trunk"));
        assert_eq!(plan(&item, Action::Update).unwrap().steps, [Step::Bring(to.clone()), Step::Forward(to)]);
        item.meta.insert(NEW_WORK.into(), "{}".into());
        assert!(plan(&item, Action::Update).is_err());
        // A branch the server does not have.
        git(&mine, &["switch", "-qc", "alone"]);
        let item = w.look().items.remove(0);
        assert!(item.status == Status::Current && last(&item).starts_with("This branch exists only on this computer"), "{item:?}");
    }

    #[test]
    fn unsaved_and_own_work_stops_an_update() {
        let w = World::new(&["a", "b"]);
        let (dirty, both) = (w.clone("a", "dirty"), w.clone("b", "both"));
        std::fs::write(dirty.join("new.txt"), "x").unwrap();
        // Its settings must not hide that.
        git(&dirty, &["config", "status.showUntrackedFiles", "no"]);
        commit(&both, "mine");
        assert!(last(of(&w.look(), &both)).ends_with("This computer has 1 change that 127.0.0.1:0 does not have.".replace(":0", &format!(":{}", w.daemon.1)).as_str()));
        ["a", "b"].iter().for_each(|r| drop(commit(&w.server(r), "theirs")));
        let looked = w.look();
        let (dirty, both) = (of(&looked, &dirty), of(&looked, &both));
        assert_eq!((dirty.advice, dirty.actions.len()), (Advice::FixFirst, 0));
        assert!(dirty.reasons[0].contains("“theirs” First save or finish your 1 unsaved change."), "{dirty:?}");
        assert_eq!((both.advice, both.actions.len()), (Advice::YourCall, 0));
        assert!(both.reasons[0].contains("joined by hand"));
    }

    #[test]
    fn copies_are_one_line_and_nothing_is_lost() {
        let w = World::new(&["me/app"]);
        let (first, second) = (w.clone("me/app", "first"), w.clone("me/app", "second"));
        git(w.dir.path(), &["clone", "-q", first.to_str().unwrap(), w.home("from-first").to_str().unwrap()]);
        run_ok(&["cp", "-a", first.to_str().unwrap(), w.home("without").to_str().unwrap()], 10).unwrap();
        git(&w.home("without"), &["remote", "remove", "origin"]);
        git(&second, &["worktree", "add", "-q", w.home("tree").to_str().unwrap(), "-b", "side"]);
        // An own one without a server, one without any history, a name without anything behind it, and a part of another project.
        for name in ["lonely", "empty"] {
            std::fs::create_dir(w.home(name)).unwrap();
            git(&w.home(name), &["init", "-q"]);
        }
        commit(&w.home("lonely"), "alone");
        std::fs::create_dir_all(w.home("fake/.git")).unwrap();
        git(&w.home("lonely"), &["-c", "protocol.file.allow=always", "submodule", "--quiet", "add", w.server("me/app").to_str().unwrap(), "part"]);
        // Worked in last.
        let time = |git_dir: PathBuf, when: &str| drop(run_ok(&["touch", "-d", when, git_dir.join("logs/HEAD").to_str().unwrap()], 5).unwrap());
        [(&first, "2026-01-01"), (&second, "2026-03-01"), (&w.home("from-first"), "2026-05-01"), (&w.home("without"), "2026-06-01")].into_iter().for_each(|(p, t)| time(p.join(".git"), t));
        time(second.join(".git/worktrees/tree"), "2026-02-01");
        let looked = w.look();
        assert_eq!((looked.items.len(), looked.counts.copies, looked.counts.broken, looked.counts.parts), (3, 4, 1, 1));
        let app = of(&looked, &second);
        let copies: Vec<&String> = app.details.iter().skip_while(|d| *d != "Also on this computer:").skip(1).collect();
        assert_eq!(copies.len(), 4);
        for (name, what) in [("first", "a copy, branch main"), ("from-first", "a copy, branch main"), ("without", "a copy, branch main"), ("tree", "a second working folder, branch side")] {
            assert!(copies.iter().any(|c| **c == format!("  {} ({what})", w.home(name).display())), "{name} {copies:?}");
        }
        // The last one worked in counts, also when it is a second working folder.
        time(second.join(".git/worktrees/tree"), "2026-04-01");
        assert!(of(&w.look(), &w.home("tree")).details.iter().any(|d| d.ends_with("second (a copy, branch main)")));
        let lonely = of(&looked, &w.home("lonely"));
        assert_eq!((&lonely.status, last(lonely)), (&Status::Current, Kind::NoServer.words().as_str()));
        assert!(of(&looked, &w.home("empty")).never_checked());
        let found = folders::Found { folders: vec![Default::default(); 9], caches: 3, network: vec!["/mnt/nas".into()], ..Default::default() };
        let line = overview(&found, 3, &looked.counts);
        for part in ["Copies and second working folders: 4.", "Only look like git: 1.", "Parts of another project here: 1.", "or containers: 3.", "/mnt/nas"] {
            assert!(line.details.iter().any(|d| d.contains(part)), "{part} {line:?}");
        }
        assert!(matches!(overview(&folders::Found { cut_short: true, ..found }, 3, &looked.counts).status, Status::CannotCheck(w) if w.contains("45 seconds")));
    }

    #[test]
    fn a_server_that_does_not_answer_is_named() {
        let w = World::new(&["a"]);
        let mine = w.clone("a", "x");
        git(&mine, &["remote", "set-url", "origin", &w.daemon.at("gone")]);
        let item = w.look().items.remove(0);
        assert_eq!(item.status, Status::CannotCheck(Answer::NotFound.words(&format!("127.0.0.1:{}", w.daemon.1))));
        git(&mine, &["remote", "set-url", "origin", "ext::sh -c x"]);
        assert!(matches!(w.look().items.remove(0).status, Status::CannotCheck(why) if why.contains("a program of its own")));
    }

    #[test]
    fn whose_it_is_needs_evidence() {
        let Remote::Server(a) = Remote::of("https://github.com/Me/x", Path::new("/")) else { panic!() };
        let mine = [("github.com".to_owned(), "me".to_owned())];
        let you = [("github.com".to_owned(), "you".to_owned())];
        let wrote = |n: usize| [vec!["me@x.org".to_owned(); n], vec!["else@x.org".to_owned(); 4 - n]].concat();
        for (accounts, wrote, kind) in [
            (&mine[..], wrote(0), Kind::Own), (&you, wrote(0), Kind::Others), (&you, wrote(1), Kind::Unknown), (&you, wrote(2), Kind::Own), (&[], wrote(0), Kind::Unknown), (&[], wrote(4), Kind::Own), (&[], vec![], Kind::Unknown),
        ] {
            assert_eq!(whose(&a, Some("Me@x.org"), &wrote, accounts), kind, "{accounts:?} {wrote:?}");
        }
        assert_eq!(whose(&a, None, &wrote(4), &[]), Kind::Unknown);
    }

    #[test]
    fn a_strange_server_is_not_asked_before_a_yes() {
        let w = World::new(&["a"]);
        let mine = w.clone("a", "x");
        // Somebody listens there and would notice.
        let strange = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        strange.set_nonblocking(true).unwrap();
        let host = strange.local_addr().unwrap().to_string();
        for (scheme, leave) in [("http", Leave::Open), ("git", Leave::Open), ("https", Leave::Near), ("ssh", Leave::Near)] {
            git(&mine, &["remote", "set-url", "origin", &format!("{scheme}://{host}/a")]);
            let item = w.look().items.remove(0);
            assert_eq!((&item.status, item.waits_for_yes(), item.never_checked()), (&Status::CannotCheck(leave.words(&host)), Some(&host), true), "{scheme}");
        }
        assert!(strange.accept().is_err());
        // The yes is for this one, and it says why it is asked.
        git(&mine, &["remote", "set-url", "origin", &w.daemon.at("a")]);
        let item = w.look().items.remove(0);
        assert!(item.status == Status::Current && item.details.contains(&Leave::Allowed.words(&w.host())), "{item:?}");
    }

    #[test]
    fn what_was_taken_off_the_list_is_not_asked_again() {
        let w = World::new(&["a", "b"]);
        let (a, b) = (w.clone("a", "a"), w.clone("b", "deep/b"));
        let file = w.dir.path().join("state/git-folders.json");
        let mut prefs = policy::Prefs::default();
        assert_eq!(check(&prefs, &file, &w.owner(), || w.search()).len(), 3);
        // Nobody but the owner reads what is remembered.
        let mode = |p: &Path| std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(p).unwrap().permissions()) & 0o777;
        assert_eq!((mode(&file), mode(file.parent().unwrap())), (0o600, 0o700));
        // From now on somebody else listens for b.
        let strange = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        strange.set_nonblocking(true).unwrap();
        let host = strange.local_addr().unwrap().to_string();
        git(&b, &["remote", "set-url", "origin", &format!("git://{host}/b")]);
        prefs.folders.not = vec![w.home("deep")];
        let owner = Owner { yes: vec![w.host(), host], ..Owner::default() };
        let items = check(&prefs, &file, &owner, || folders::below(&[w.dir.path().join("home")], &prefs.folders.not, Duration::from_secs(60)));
        assert_eq!(items.iter().filter_map(|i| i.path.clone()).collect::<Vec<_>>(), [a]);
        assert!(strange.accept().is_err());
    }

    #[test]
    fn checks_belong_to_exactly_one_folder() {
        let w = World::new(&["a"]);
        let (first, second) = (w.clone("a", "first"), w.clone("a", "second"));
        std::os::unix::fs::symlink(&first, w.home("link")).unwrap();
        let all = [catalog::Project { dir: w.home("link").display().to_string(), ..Default::default() }];
        assert!(listed(&all, &first).is_some() && listed(&all, &second).is_none() && listed(&all, &w.home("none")).is_none());
    }

    #[test]
    fn a_folder_whose_settings_cannot_be_read_is_left_alone() {
        let w = World::new(&["a"]);
        let mine = w.clone("a", "x");
        std::fs::write(mine.join(".git/config"), "[broken").unwrap();
        assert!(matches!(&w.look().items[0].status, Status::CannotCheck(why) if why.contains("settings could not be read")));
    }

    #[test]
    fn several_servers_are_not_no_server() {
        let w = World::new(&["a"]);
        let mine = w.clone("a", "x");
        git(&mine, &["remote", "rename", "origin", "one"]);
        git(&mine, &["remote", "add", "two", &w.daemon.at("a")]);
        git(&mine, &["switch", "-qc", "new", "--no-track"]);
        let item = w.look().items.remove(0);
        assert_eq!((&item.status, last(&item)), (&Status::Current, Kind::Several.words().as_str()));
    }

    #[test]
    fn a_folder_with_a_program_of_its_own_is_only_shown() {
        let w = World::new(&["a", "b", "c"]);
        let (filter, hook, fine) = (w.clone("a", "filter"), w.clone("b", "my hook"), w.clone("c", "fine"));
        git(&filter, &["config", "filter.x.clean", "program"]);
        std::fs::write(hook.join(".git/hooks/post-merge"), "#!/bin/sh\n").unwrap();
        run_ok(&["chmod", "+x", hook.join(".git/hooks/post-merge").to_str().unwrap()], 5).unwrap();
        ["a", "b", "c"].iter().for_each(|r| drop(commit(&w.server(r), "theirs")));
        let looked = w.look();
        assert!(of(&looked, &fine).actions.contains(&Action::Update));
        for (dir, named, path) in [(&filter, "filter.x.clean", filter.display().to_string()), (&hook, "post-merge", format!("'{}'", hook.display()))] {
            let item = of(&looked, dir);
            assert_eq!((&item.status, item.actions.len(), item.meta.contains_key(NEW_WORK)), (&Status::Available, 0, false));
            assert!(item.reasons[0].contains(named) && item.reasons[1].ends_with(&format!("git -C {path} pull --ff-only origin main")) && last(item).contains("“theirs”"), "{item:?}");
        }
    }

    #[test]
    fn a_folder_with_its_history_elsewhere_and_large_files_are_left_alone() {
        let w = World::new(&["a", "b"]);
        let (apart, large) = (w.home("apart"), w.clone("b", "large"));
        git(w.dir.path(), &["clone", "-q", "--separate-git-dir", w.dir.path().join("files").to_str().unwrap(), &w.daemon.at("a"), apart.to_str().unwrap()]);
        commit(&w.server("a"), "theirs");
        std::fs::write(w.server("b").join(".gitattributes"), "*.bin filter=lfs diff=lfs merge=lfs -text\n").unwrap();
        git(&w.server("b"), &["add", ".gitattributes"]);
        commit(&w.server("b"), "theirs");
        let looked = w.look();
        let item = of(&looked, &apart);
        assert_eq!((&item.status, item.actions.len()), (&Status::Available, 0));
        assert!(item.reasons[0].contains("kept in another place"), "{item:?}");
        let old = git(&large, &["rev-parse", "HEAD"]);
        let why = update(&new_work(of(&looked, &large))).unwrap_err();
        assert!(why.contains("Git LFS"), "{why}");
        assert_eq!(git(&large, &["rev-parse", "HEAD"]), old);
    }

    #[test]
    fn missing_history_is_not_no_changes() {
        let w = World::new(&["a"]);
        (0..3).for_each(|n| drop(commit(&w.server("a"), &format!("old {n}"))));
        let mine = w.home("x");
        git(w.dir.path(), &["clone", "-q", "--depth=1", &w.daemon.at("a"), mine.to_str().unwrap()]);
        commit(&w.server("a"), "theirs");
        // Its beginning is asked for, so it is proven to be only behind.
        let item = w.look().items.remove(0);
        assert!(item.actions.contains(&Action::Update), "{item:?}");
        update(&new_work(&item)).unwrap();
        assert_eq!(git(&mine, &["log", "-1", "--format=%s"]), "theirs");
        // A change of its own is nowhere in what the server sends.
        commit(&mine, "mine");
        commit(&w.server("a"), "theirs again");
        let item = w.look().items.remove(0);
        assert_eq!((&item.status, item.actions.len()), (&Status::Available, 0));
        assert!(item.reasons[0].contains("Part of its history is missing"), "{item:?}");
    }

    #[test]
    fn only_what_was_seen_happens_to_the_folder() {
        let w = World::new(&["a"]);
        let mine = w.clone("a", "x");
        let old = git(&mine, &["rev-parse", "HEAD"]);
        let seen = commit(&w.server("a"), "seen");
        let to = new_work(&w.look().items.remove(0));
        // More came since then: only what was seen is taken.
        commit(&w.server("a"), "later");
        let stopped = |change: &dyn Fn(), back: &dyn Fn()| {
            change();
            let answer = update(&to).unwrap_err();
            back();
            assert_eq!(git(&mine, &["rev-parse", "main"]), old);
            answer
        };
        let hook = mine.join(".git/hooks/post-merge");
        let put = || {
            std::fs::write(&hook, "#!/bin/sh\n").unwrap();
            run_ok(&["chmod", "+x", hook.to_str().unwrap()], 5).unwrap();
        };
        assert_eq!(stopped(&put, &|| std::fs::remove_file(&hook).unwrap()), forward::CHANGED);
        assert_eq!(stopped(&|| drop(git(&mine, &["config", "core.fsmonitor", "x"])), &|| drop(git(&mine, &["config", "--unset", "core.fsmonitor"]))), forward::CHANGED);
        let url = git(&mine, &["config", "remote.origin.url"]);
        assert_eq!(stopped(&|| drop(git(&mine, &["config", "remote.origin.url", "https://example.org/x"])), &|| drop(git(&mine, &["config", "remote.origin.url", &url]))), forward::CHANGED);
        assert_eq!(stopped(&|| std::fs::write(mine.join("new"), "x").unwrap(), &|| std::fs::remove_file(mine.join("new")).unwrap()), forward::CHANGED);
        assert_eq!(stopped(&|| drop(git(&mine, &["switch", "-qc", "other"])), &|| drop(git(&mine, &["switch", "-q", "main"]))), forward::CHANGED);
        assert_eq!(stopped(&|| drop(commit(&mine, "mine")), &|| drop(git(&mine, &["reset", "-q", "--hard", &old]))), forward::CHANGED);
        // The state that was seen is no longer part of the branch there.
        let later = git(&w.server("a"), &["rev-parse", "HEAD"]);
        let gone = stopped(&|| { git(&w.server("a"), &["reset", "-q", "--hard", &old]); commit(&w.server("a"), "another"); }, &|| drop(git(&w.server("a"), &["reset", "-q", "--hard", &later])));
        assert!(gone.contains("does not have the state any more"), "{gone}");
        update(&to).unwrap();
        assert_eq!([git(&mine, &["rev-parse", "main"]), git(&mine, &["rev-parse", "origin/main"])], [seen, later]);
    }

    #[test]
    fn hidden_folders_belong_to_a_program() {
        let h = |p: &str| hidden(Path::new(p)).map(|h| (h.program.unwrap_or_default(), h.whole));
        for (path, want) in [
            (".local/share/nvim/lazy/x", Some(("nvim", false))), (".config/herdr/plugins/x", Some(("herdr", false))), (".hermes/agent", Some(("hermes", false))), (".config/nvim", Some(("nvim", true))), (".dotfiles", Some(("dotfiles", true))),
            ("work/app/.worktrees/x", Some(("", false))), ("work/app", None), ("", None),
        ] {
            assert_eq!(h(path), want.map(|(p, w)| (p.to_owned(), w)), "{path}");
        }
        // Every kind has words of its own.
        let all = [Kind::Own, Kind::Others, Kind::Unknown, Kind::Program(Some("x".into())), Kind::Program(None), Kind::Copy, Kind::Worktree, Kind::NoServer].map(|k| k.words());
        assert!(all.iter().enumerate().all(|(n, w)| !w.is_empty() && !all[..n].contains(w)));
    }
}
