//! Git without trust. What a folder's own settings say is read as text; none of the programs they can name (hooks, fsmonitor, filters, ssh commands,
//! sign-in helpers) is started by looking. A server is asked from an empty folder, with the address alone and the owner's own global sign-in.
use super::*;
use crate::assistant::clean;
use crate::util::*;
use std::collections::BTreeMap;
use std::path::Path;

/// Where a repository lives. Holds no password and no token, so it can be shown and saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    /// What git is given.
    pub ask: String,
    pub host: String,
    pub path: String,
}

/// Where the settings of a folder say its other side is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Remote {
    Server(Address),
    /// Another folder on this computer.
    Folder(PathBuf),
    /// Reached through a program of its own, or not understood. Never tried.
    Other,
    /// Several are set up, and nothing says which one counts.
    Several,
}

/// What a server said about a branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    New,
    Same,
    OnlyHere,
    SignIn,
    NotFound,
    NoInternet,
    TooSlow,
    /// It sends everybody on to another server. Nobody said yes to that one.
    Elsewhere,
    /// Anything else, so that it is never taken for one of the others.
    Unclear,
}

impl Answer {
    pub fn words(self, server: &str) -> String {
        match self {
            Answer::New => format!("{server} has newer work."),
            Answer::Same => format!("Nothing new on {server}."),
            Answer::OnlyHere => format!("This branch exists only on this computer, not on {server}."),
            Answer::SignIn => format!("{server} wants a sign-in, and this computer has none that fits."),
            Answer::NotFound => format!("{server} does not know this repository, or does not show it to you."),
            Answer::NoInternet => format!("{server} could not be reached."),
            Answer::TooSlow => format!("{server} took too long to answer."),
            Answer::Elsewhere => format!("{server} sends everybody who asks for this repository on to another server, and this app does not follow."),
            Answer::Unclear => format!("{server} gave an answer that this app does not understand."),
        }
    }

    /// From what git says when a server gives nothing. The order matters: some servers name two reasons in one sentence.
    pub(super) fn from_error(text: &str) -> Self {
        let low = text.to_ascii_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| low.contains(w));
        if ["301", "302", "303", "307", "308"].iter().any(|code| low.contains(&format!("returned error: {code}"))) {
            Answer::Elsewhere
        } else if has(&["took too long", "timed out", "timeout", "too slow"]) {
            Answer::TooSlow
        } else if has(&["could not resolve", "name resolution", "name or service not known", "no address associated", "network is unreachable", "no route to host", "connection refused", "failed to connect", "couldn't connect", "could not connect", "unable to connect"]) {
            Answer::NoInternet
        } else if has(&["not found", "does not exist", "could not be found", "error: 404", "not appear to be a git repository", "repository not exported", "no such repository"]) {
            Answer::NotFound
        } else if has(&["authentication failed", "could not read username", "could not read password", "unable to get password", "terminal prompts disabled", "permission denied", "access denied", "host key verification failed", "error: 401", "error: 403", "unauthorized", "forbidden"]) {
            Answer::SignIn
        } else {
            Answer::Unclear
        }
    }
}

/// The name a server has for everybody, because many servers have several.
fn everybodys(host: &str) -> Option<&'static str> {
    Some(match host.to_ascii_lowercase().split(':').next()? {
        "ssh.github.com" | "www.github.com" | "github.com" => "github.com",
        "altssh.gitlab.com" | "gitlab.com" => "gitlab.com",
        "altssh.bitbucket.org" | "bitbucket.org" => "bitbucket.org",
        "codeberg.org" => "codeberg.org",
        "git.sr.ht" => "git.sr.ht",
        "dev.azure.com" | "ssh.dev.azure.com" => "dev.azure.com",
        name if name.ends_with(".visualstudio.com") => "dev.azure.com",
        _ => return None,
    })
}

impl Address {
    pub fn well_known(host: &str) -> bool {
        everybodys(host).is_some()
    }

    pub fn is_well_known(&self) -> bool {
        Self::well_known(&self.host)
    }

    pub fn is_ssh(&self) -> bool {
        self.ask.starts_with("ssh://") || !self.ask.contains("://")
    }

    /// Whoever stands on the way can read and change what is said.
    pub fn is_open(&self) -> bool {
        is_open(&self.ask)
    }

    /// The name people know the server by.
    pub fn server(&self) -> &str {
        match self.known().0.as_str() {
            "github.com" => "GitHub",
            "gitlab.com" => "GitLab",
            "dev.azure.com" => "Azure DevOps",
            "bitbucket.org" => "Bitbucket",
            "codeberg.org" => "Codeberg",
            "git.sr.ht" => "SourceHut",
            _ => &self.host,
        }
    }

    /// Server and path under the names they have for everybody, because many servers have several addresses for one repository.
    fn known(&self) -> (String, String) {
        let (host, mut path) = (self.host.to_ascii_lowercase(), self.path.clone());
        let azure = |path: &str| {
            let path = path.strip_prefix("v3/").unwrap_or(path);
            path.split('/').filter(|p| !["_git", "defaultcollection"].contains(&p.to_ascii_lowercase().as_str())).collect::<Vec<_>>().join("/")
        };
        let Some(server) = everybodys(&host) else { return (host, path) };
        if server == "dev.azure.com" {
            path = match host.split(':').next().and_then(|name| name.strip_suffix(".visualstudio.com")).filter(|org| *org != "vs-ssh") {
                Some(org) => format!("{org}/{}", azure(&path)),
                None => azure(&path),
            };
            // A project's only repository has its name and need not be written twice.
            if path.split('/').count() == 2 {
                path = format!("{path}/{}", path.rsplit('/').next().unwrap_or(""));
            }
        }
        // These servers do not tell capital letters apart. Of others that is not known.
        (server.into(), path.to_lowercase())
    }

    /// The same for every address of one repository.
    pub fn key(&self) -> String {
        let (host, path) = self.known();
        format!("{host}/{path}")
    }

    /// Whose it is by its address, where the first part of the path says so.
    pub fn account(&self) -> (String, String) {
        let (host, path) = self.known();
        (host, path.split('/').next().unwrap_or("").trim_start_matches('~').to_lowercase())
    }

    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    pub fn shown(&self) -> String {
        format!("{}/{}", self.host, self.path)
    }
}

impl Remote {
    /// Whatever secret stands in the address stays behind here.
    pub fn of(address: &str, beside: &Path) -> Self {
        Self::server(address).or_else(|| Self::folder(address, beside)).unwrap_or(Remote::Other)
    }

    fn folder(address: &str, beside: &Path) -> Option<Self> {
        let path = address.strip_prefix("file://").unwrap_or(address);
        let local = path.starts_with(['/', '.']) || !path.contains(':');
        (local && !path.is_empty()).then(|| Remote::Folder(beside.join(path)))
    }

    fn server(address: &str) -> Option<Self> {
        if address.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\') {
            return None;
        }
        let plain = |s: &str, more: &str| !s.is_empty() && !s.starts_with('-') && s.chars().all(|c| c.is_ascii_alphanumeric() || more.contains(c));
        let (scheme, user, host, path) = match address.split_once("://") {
            Some((scheme, rest)) => {
                let scheme = match scheme.to_ascii_lowercase().as_str() {
                    "git+ssh" | "ssh+git" => "ssh".into(),
                    s if ["https", "http", "ssh", "git"].contains(&s) => s.to_owned(),
                    _ => return None,
                };
                let (place, path) = rest.split_once('/')?;
                let (user, host) = place.rsplit_once('@').map_or((None, place), |(u, h)| (Some(u), h));
                (scheme, user, host, path)
            }
            // git@server:path. With a second colon it names a program that is to be started.
            None => {
                let (place, path) = address.split_once(':').filter(|(place, path)| !place.contains('/') && !path.starts_with(':'))?;
                let (user, host) = place.rsplit_once('@').map_or((None, place), |(u, h)| (Some(u), h));
                (String::new(), user, host, path)
            }
        };
        let web = scheme.starts_with("http");
        let path = if web { path.split(['?', '#']).next().unwrap_or("") } else { path };
        let short = path.trim_matches('/').trim_end_matches(".git").trim_end_matches('/');
        if !plain(host, "-._:[]") || short.is_empty() || path.starts_with('-') {
            return None;
        }
        // For ssh the name is part of the address. Anywhere else a token can stand in its place.
        let user = user.filter(|_| scheme.is_empty() || scheme == "ssh").map(|u| u.split(':').next().unwrap_or(u));
        if user.is_some_and(|u| !plain(u, "-._+")) {
            return None;
        }
        let user = user.map(|u| format!("{u}@")).unwrap_or_default();
        let ask = if scheme.is_empty() { format!("{user}{host}:{path}") } else { format!("{scheme}://{user}{host}/{path}") };
        Some(Remote::Server(Address { ask, host: host.into(), path: short.into() }))
    }
}

fn is_open(ask: &str) -> bool {
    ask.starts_with("http://") || ask.starts_with("git://")
}

/// Settings that hold for every call, whatever the folder says.
const NEUTRAL: [(&str, &str); 19] = [
    ("core.fsmonitor", "false"),
    ("core.hooksPath", "/dev/null"),
    // Newer versions of git also know hooks that are named in settings, and the line above does not stop those.
    ("hook.reference-transaction.enabled", "false"),
    ("hook.post-index-change.enabled", "false"),
    ("hook.post-checkout.enabled", "false"),
    ("hook.post-merge.enabled", "false"),
    ("hook.pre-commit.enabled", "false"),
    ("hook.prepare-commit-msg.enabled", "false"),
    ("hook.commit-msg.enabled", "false"),
    ("hook.post-commit.enabled", "false"),
    ("hook.pre-auto-gc.enabled", "false"),
    // A server may only answer for itself. `ask` follows to another address of the same one.
    ("http.followRedirects", "false"),
    ("core.alternateRefsCommand", "/usr/bin/true"),
    ("log.showSignature", "false"),
    ("submodule.recurse", "false"),
    ("fetch.recurseSubmodules", "false"),
    ("maintenance.auto", "false"),
    ("gc.auto", "0"),
    ("credential.interactive", "false"),
];

/// Variables of whoever started this app that would lead git to another folder, or to a window.
const DROPPED: [&str; 12] = [
    "GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_NAMESPACE", "GIT_CONFIG_PARAMETERS", "GIT_CONFIG", "GIT_EXTERNAL_DIFF", "DISPLAY", "WAYLAND_DISPLAY",
];

/// One call of git that starts nothing a folder names, and only looks unless `args` say otherwise. `git_dir` is named, so git never goes looking for one in
/// the folders above. `vars` come last, so they count more.
pub(super) fn look(dir: &Path, git_dir: Option<&Path>, more: &[(String, String)], vars: &[String], args: &[&str], seconds: u32) -> Result<Out> {
    let mut argv = strings(&["env"]);
    argv.extend(DROPPED.iter().flat_map(|v| ["-u".to_owned(), (*v).to_owned()]));
    // Never fetches a missing piece on its own, never writes to look faster next time, never asks.
    argv.extend(strings(&["GIT_NO_LAZY_FETCH=1", "GIT_OPTIONAL_LOCKS=0", "GIT_ASKPASS=", "SSH_ASKPASS=", "SSH_ASKPASS_REQUIRE=never", "GCM_INTERACTIVE=never", "GIT_LFS_SKIP_SMUDGE=1", "GIT_ALLOW_PROTOCOL=https:http:ssh:git"]));
    argv.push(format!("GIT_CEILING_DIRECTORIES={}", dir.parent().unwrap_or(dir).display()));
    let settings: Vec<(&str, &str)> = NEUTRAL.into_iter().chain(more.iter().map(|(k, v)| (k.as_str(), v.as_str()))).collect();
    argv.push(format!("GIT_CONFIG_COUNT={}", settings.len()));
    for (n, (k, v)) in settings.iter().enumerate() {
        argv.extend([format!("GIT_CONFIG_KEY_{n}={k}"), format!("GIT_CONFIG_VALUE_{n}={v}")]);
    }
    argv.extend(vars.iter().cloned());
    argv.extend(["git".into(), "-C".into(), dir.display().to_string()]);
    argv.extend(git_dir.map(|g| format!("--git-dir={}", g.display())));
    argv.extend(strings(args));
    run(&argv.iter().map(String::as_str).collect::<Vec<_>>(), seconds)
}

pub(super) fn answer(out: Result<Out>) -> Option<String> {
    out.ok().filter(|o| o.code == 0).map(|o| o.out.trim_end_matches(['\n', '\0']).to_owned())
}

/// A folder with `.git`, as far as its files tell without git.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub path: PathBuf,
    pub(super) git_dir: PathBuf,
    /// The same for all working folders of one repository.
    pub common: PathBuf,
    pub worktree: bool,
    /// Another project holds it and says which state it has.
    pub part: bool,
    /// Git's own files are not in the folder, and nothing in them says that they are this one's. A copy can lead to those of the original.
    pub elsewhere: bool,
}

fn absent(p: &Path) -> bool {
    p.symlink_metadata().is_err()
}

fn is_ordinary(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file())
}

/// Longer than any path.
const SMALL: u64 = 8192;

/// A small ordinary file. A pipe or a device could hold up the check, and something else could be without end.
pub(super) fn small(file: &Path) -> Option<String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    // Opened without waiting, should it have become a pipe since the look at it.
    const WITHOUT_WAITING: i32 = 0o4000;
    let open = || std::fs::OpenOptions::new().read(true).custom_flags(WITHOUT_WAITING).open(file).ok();
    let f = is_ordinary(file).then(open)??;
    f.metadata().ok().filter(|m| m.is_file() && m.len() <= SMALL)?;
    let mut text = String::new();
    f.take(SMALL).read_to_string(&mut text).ok()?;
    Some(text)
}

/// The settings that count in a folder, each with its last word, as for git.
#[derive(Clone, Debug, Default)]
pub struct Settings {
    all: BTreeMap<String, String>,
    /// Those the folder brings along itself, with what they include. The owner's global ones are not among them.
    pub own: Vec<(String, String)>,
}

impl Settings {
    /// From `git config --show-scope --list -z`.
    fn read(text: &str) -> Self {
        let mut s = Self::default();
        let mut parts = text.split('\0');
        while let (Some(scope), Some(entry)) = (parts.next(), parts.next()) {
            let (k, v) = entry.split_once('\n').unwrap_or((entry, ""));
            if ["local", "worktree"].contains(&scope) {
                s.own.push((k.into(), v.into()));
            }
            s.all.insert(k.into(), v.into());
        }
        s
    }

    /// Another number after any change in the folder's own settings, so also after one of its server. Says nothing about what stands in them.
    pub fn mark(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        self.own.hash(&mut h);
        h.finish()
    }

    pub fn get(&self, key: &str) -> Option<&String> {
        self.all.get(key)
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.all.keys()
    }
}

/// `None`: only the name is there, it belongs to another user, or something in it is no ordinary file.
pub fn folder(path: &Path, uid: u32) -> Option<Folder> {
    use std::os::unix::fs::MetadataExt;
    let mine = |p: &Path| std::fs::metadata(p).is_ok_and(|m| m.uid() == uid);
    let line = |file: &Path| small(file).and_then(|t| t.lines().next().map(str::to_owned));
    let dot = path.join(".git");
    let is_file = !std::fs::metadata(&dot).ok()?.is_dir();
    let git_dir = std::fs::canonicalize(if is_file { path.join(line(&dot)?.strip_prefix("gitdir: ")?) } else { dot.clone() }).ok()?;
    let common = if absent(&git_dir.join("commondir")) { git_dir.clone() } else { std::fs::canonicalize(git_dir.join(line(&git_dir.join("commondir"))?)).ok()? };
    // Git opens these itself, and a pipe among them would hold it up.
    let readable = [&git_dir, &common].iter().all(|d| ["config", "config.worktree", "packed-refs", "index", "shallow", "info/exclude", "info/attributes", "objects/info/alternates"].iter().all(|f| absent(&d.join(f)) || is_ordinary(&d.join(f))));
    let real = std::fs::canonicalize(path).ok()?;
    // A second working folder has its own place inside the first one's, and that place names the folder. In a copy of it the place still names the original.
    let named = || std::fs::canonicalize(git_dir.join(line(&git_dir.join("gitdir"))?)).ok();
    let belongs = common == git_dir || git_dir.starts_with(common.join("worktrees")) && named().is_some_and(|n| n == real.join(".git"));
    let whole = readable && belongs && is_ordinary(&git_dir.join("HEAD")) && common.join("objects").is_dir();
    let part = is_file && common == git_dir && git_dir.components().any(|c| c.as_os_str() == "modules");
    (whole && [path, &git_dir, &common].iter().all(|p| mine(p))).then(|| {
        // Some tools make a second working folder out of links to the files of the first one.
        let linked = |d: &PathBuf| ["HEAD", "index", "config", "packed-refs", "refs", "refs/heads", "refs/remotes", "logs", "objects"].iter().any(|f| d.join(f).is_symlink());
        let elsewhere = common == git_dir && git_dir != real.join(".git") || linked(&git_dir) || linked(&common);
        Folder { path: path.into(), worktree: common != git_dir, git_dir, common, part, elsewhere }
    })
}

impl Folder {
    fn ask(&self, more: &[(String, String)], args: &[&str], seconds: u32) -> Option<String> {
        answer(self.run(more, &[], args, seconds))
    }

    pub(super) fn run(&self, more: &[(String, String)], vars: &[String], args: &[&str], seconds: u32) -> Result<Out> {
        // Its settings could name another place for its files.
        let place = format!("--work-tree={}", self.path.display());
        look(&self.path, Some(&self.git_dir), more, vars, &[&[place.as_str()], args].concat(), seconds)
    }

    /// `None`: they cannot be read, so nobody knows what else git would do there.
    pub fn settings(&self) -> Option<Settings> {
        self.ask(&[], &["config", "--includes", "--show-scope", "--list", "-z"], 10).map(|t| Settings::read(&t))
    }

    /// States that came from the server the folder calls `server`. Telling them back to it gives nothing of the owner's away.
    fn states_of(&self, server: &str) -> Vec<String> {
        let place = format!("refs/remotes/{server}/");
        let all = self.ask(&[], &["for-each-ref", "--count=10", "--sort=-committerdate", "--format=%(objectname) %(refname)", &place], 10).unwrap_or_default();
        // The name could be a pattern that also fits others.
        all.lines().filter_map(|l| l.split_once(' ')).filter(|(_, name)| name.starts_with(&place)).map(|(state, _)| state.to_owned()).collect()
    }

    pub fn head(&self) -> Option<String> {
        self.ask(&[], &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"], 10)
    }

    /// `None`: one state is checked out, not a branch.
    pub fn branch(&self) -> Option<String> {
        self.ask(&[], &["symbolic-ref", "--quiet", "HEAD"], 10)?.strip_prefix("refs/heads/").map(str::to_owned)
    }

    /// The names the state that is checked out has.
    pub fn tags(&self) -> Vec<String> {
        self.ask(&[], &["for-each-ref", "--points-at=HEAD", "--format=%(refname:strip=2)", "refs/tags"], 10).map_or(vec![], |t| t.lines().map(str::to_owned).collect())
    }

    /// Changed and new files. A filter is a program, so none runs: a file that needs one and was touched counts as changed.
    pub fn unsaved(&self, settings: &Settings) -> Option<usize> {
        let filters = settings.keys().filter(|k| k.starts_with("filter."));
        let off: Vec<(String, String)> = filters.map(|k| (k.clone(), if k.ends_with(".required") { "false".into() } else { String::new() })).collect();
        // Inside a part that another repository holds, that one's settings would count.
        self.ask(&off, &["status", "--porcelain", "--untracked-files=normal", "--ignore-submodules=dirty"], 30).map(|s| s.lines().count())
    }

    /// Who wrote the last states.
    pub fn writers(&self) -> Vec<String> {
        self.ask(&[], &["rev-list", "--no-commit-header", "--format=%ae", "--max-count=50", "HEAD", "--"], 10).map_or(vec![], |t| t.lines().map(str::to_lowercase).collect())
    }

    /// The very first state: the same in every copy, also in one without a server.
    pub fn first(&self) -> Option<String> {
        self.ask(&[], &["rev-list", "--max-parents=0", "HEAD", "--"], 20)?.lines().last().map(str::to_owned)
    }

    /// When somebody last saved or switched something in it.
    pub fn worked(&self) -> i64 {
        use std::os::unix::fs::MetadataExt;
        ["logs/HEAD", "HEAD"].iter().find_map(|f| std::fs::metadata(self.git_dir.join(f)).ok()).map_or(0, |m| m.mtime())
    }
}

/// What a server has.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Refs {
    /// The address that answered. A server can have moved the repository to another path.
    pub at: String,
    /// The branch the server shows first, and its state.
    pub main: Option<(String, String)>,
    /// The state of the branch that was asked for.
    pub branch: Option<String>,
    /// Name and state.
    pub tags: Vec<(String, String)>,
}

/// An empty folder of our own, gone when this is.
pub(super) struct Empty(pub PathBuf);

impl Empty {
    pub fn new() -> Result<Self> {
        run_ok(&["mktemp", "-d", "--tmpdir", "update-all.XXXXXX"], 5).map(|d| Self(d.trim().into()))
    }
}

impl Drop for Empty {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The owner's own ssh, without questions and without accepting a server it does not know yet.
fn ssh(empty: &Path) -> String {
    let own = std::env::var("GIT_SSH_COMMAND").ok().or_else(|| answer(look(empty, None, &[], &[], &["config", "--get", "core.sshCommand"], 5))).filter(|c| !c.is_empty()).unwrap_or("ssh".into());
    let is_ssh = own.split_whitespace().next().is_some_and(|p| p.rsplit('/').next() == Some("ssh"));
    if !is_ssh {
        return own;
    }
    // The first word on a setting counts for ssh, so ours come before the owner's.
    let (program, rest) = own.split_once(' ').unwrap_or((&own, ""));
    format!("{program} -oBatchMode=yes -oStrictHostKeyChecking=yes -oUpdateHostKeys=no -oConnectTimeout=10 -oServerAliveInterval=10 {rest}")
}

fn ask_server(store: &Path, git_dir: Option<&Path>, address: &str, args: &[&str], seconds: u32) -> Result<Out> {
    let slow = [("http.lowSpeedLimit", "1000"), ("http.lowSpeedTime", "15")].map(|(k, v)| (k.to_owned(), v.to_owned()));
    let mut vars = vec![format!("GIT_TRACE_CURL={}", store.join(HEARD).display()), "GIT_TRACE_CURL_NO_DATA=1".into()];
    if is_open(address) {
        // Everybody on the way could read a sign-in, so git gets none: neither the owner's settings nor the files in his home folder.
        vars.extend([format!("HOME={}", store.display()), "GIT_CONFIG_GLOBAL=/dev/null".into(), "GIT_CONFIG_NOSYSTEM=1".into()]);
    } else {
        vars.push(format!("GIT_SSH_COMMAND={}", ssh(store)));
    }
    look(store, git_dir, &slow, &vars, args, seconds)
}

/// What a web server said beside its answer. Git leaves sign-ins out of it.
const HEARD: &str = "update-all-heard";

/// Where the server says the repository is now, if that is the same server and as well protected.
fn moved(address: &str, heard: &str) -> Option<String> {
    let to = heard.lines().rev().find_map(|l| {
        let (name, value) = l.split_once("<= Recv header: ")?.1.split_once(':')?;
        name.eq_ignore_ascii_case("location").then(|| value.trim())
    })?;
    let to = to.split("/info/refs").next()?;
    let (scheme, rest) = address.split_once("://")?;
    let to = if to.starts_with('/') && !to.starts_with("//") { format!("{scheme}://{}{to}", rest.split('/').next()?) } else { to.to_owned() };
    let (Some(Remote::Server(from)), Some(Remote::Server(to))) = (Remote::server(address), Remote::server(&to)) else { return None };
    (to.host.eq_ignore_ascii_case(&from.host) && to.ask.split("://").next() == Some(scheme) && to.ask != from.ask).then_some(to.ask)
}

/// So many times a repository may have moved.
const MOVES: usize = 3;

pub fn ask(address: &str, branch: Option<&str>) -> std::result::Result<Refs, Answer> {
    ask_within(address, branch, 25)
}

fn ask_within(address: &str, branch: Option<&str>, seconds: u32) -> std::result::Result<Refs, Answer> {
    let wanted = branch.map(|b| format!("refs/heads/{b}"));
    let mut at = address.to_owned();
    for _ in 0..=MOVES {
        let empty = Empty::new().map_err(|_| Answer::Unclear)?;
        let mut args = vec!["ls-remote", "--quiet", "--symref", "--", &at, "HEAD", "refs/tags/*"];
        args.extend(wanted.as_deref());
        let why = match ask_server(&empty.0, None, &at, &args, seconds) {
            Ok(o) if o.code == 0 => return Ok(Refs { at, ..refs_in(&o.out, wanted.as_deref()) }),
            Ok(o) => Answer::from_error(&o.err),
            Err(e) => Answer::from_error(&e),
        };
        if why != Answer::Elsewhere {
            return Err(why);
        }
        let heard = std::fs::read(empty.0.join(HEARD)).unwrap_or_default();
        at = moved(&at, &String::from_utf8_lossy(&heard)).ok_or(why)?;
    }
    Err(Answer::Elsewhere)
}

/// A pattern also finds longer names that end the same way, so every name is compared whole.
fn refs_in(text: &str, wanted: Option<&str>) -> Refs {
    let mut refs = Refs::default();
    let mut tags: BTreeMap<String, String> = BTreeMap::new();
    let mut main = String::new();
    for (state, name) in text.lines().filter_map(|l| l.split_once('\t')) {
        match (state.strip_prefix("ref: refs/heads/"), name) {
            (Some(b), "HEAD") => main = b.to_owned(),
            (None, _) if !is_state(state) => {}
            (None, "HEAD") => refs.main = Some((main.clone(), state.into())),
            (None, n) if Some(n) == wanted => refs.branch = Some(state.into()),
            (None, n) => tags.extend(n.strip_prefix("refs/tags/").map(|t| (t.to_owned(), state.to_owned()))),
            _ => {}
        }
    }
    // The line with ^{} names the state itself, the one before it only the note about it.
    let states: Vec<(String, String)> = tags.iter().filter_map(|(t, s)| Some((t.strip_suffix("^{}")?.to_owned(), s.clone()))).collect();
    tags.retain(|t, _| !t.ends_with("^{}"));
    tags.extend(states);
    refs.tags = tags.into_iter().collect();
    refs
}

pub fn is_state(s: &str) -> bool {
    [40, 64].contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// What stands before the version in a tag, and the version.
pub fn version_in(tag: &str) -> Option<(&str, &str)> {
    let at = tag.find(|c: char| c.is_ascii_digit())?;
    let (before, version) = tag.split_at(at);
    is_version(version).then_some((before, version))
}

/// The finished versions after the one that is checked out, newest first. A test version is only offered to who has one. Tags of another part of
/// the repository, such as `cli-v2.0` beside `v1.0`, are not its versions.
pub fn newer_tags<'a>(now: &str, all: &'a [(String, String)]) -> Vec<&'a (String, String)> {
    let Some((before, version)) = version_in(now) else { return vec![] };
    let same = |b: &str| b.trim_end_matches('v') == before.trim_end_matches('v');
    let mut newer: Vec<(&str, &(String, String))> = all
        .iter()
        .filter_map(|t| version_in(&t.0).filter(|(b, _)| same(b)).map(|(_, v)| (v, t)))
        .filter(|(v, _)| channel_of(v) <= channel_of(version) && compare(v, version).is_gt())
        .collect();
    newer.sort_by(|a, b| compare(b.0, a.0));
    newer.into_iter().map(|(_, t)| t).collect()
}

/// The versions a server names with its tags, newest first. For the catalog: `git:address`.
pub fn versions(address: &str) -> Result<Vec<String>> {
    let Remote::Server(a) = Remote::of(address, Path::new("/")) else { return Err("Bad catalog entry.".into()) };
    let refs = ask(&a.ask, None).map_err(|e| e.words(a.server()))?;
    let mut all: Vec<String> = refs.tags.iter().filter_map(|(t, _)| version_in(t)).filter(|(before, _)| ["", "v", "V", "release-", "version-"].contains(before)).map(|(_, v)| v.to_owned()).collect();
    all.sort_by(|a, b| compare(b, a));
    all.dedup();
    if all.is_empty() { Err(format!("{} names no versions there.", a.server())) } else { Ok(all) }
}

/// What is between a folder and its server.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct News {
    /// States only the server has.
    pub behind: usize,
    /// States only this computer has.
    pub ahead: usize,
    /// The first lines of the newest ones on the server. Written by strangers: plain text, without signs that cannot be seen.
    pub lines: Vec<String>,
    pub tags: Vec<String>,
}

const LINES: usize = 12;

/// Makes an empty store that borrows what the folder already has, so that reading new states changes nothing in the folder.
pub(super) fn borrowing(folder: &Folder, to: &NewWork, store: &Path) -> Option<()> {
    let kind = if to.head.len() == 64 { "--object-format=sha256" } else { "--object-format=sha1" };
    answer(look(store, None, &[], &[], &["init", "--quiet", "--bare", "--template=", kind, "."], 10))?;
    let borrowed = folder.common.join("objects").display().to_string();
    // A line of this file cannot hold every name.
    if borrowed.contains('\n') {
        return None;
    }
    // Without its beginning a history cannot be counted, so then all of it is asked for.
    if !folder.common.join("shallow").exists() {
        std::fs::create_dir_all(store.join("objects/info")).ok()?;
        std::fs::write(store.join("objects/info/alternates"), borrowed + "\n").ok()?;
    }
    Some(())
}

/// Where a store that borrows has what the server sent.
pub(super) const THERE: &str = "refs/look/there";

/// Fetches from the address alone. The server learns which of its own states are here already, and nothing about the owner's.
pub(super) fn fetch(folder: &Folder, to: &NewWork, store: &Path, more: &[&str], seconds: u32) -> Result<Out> {
    for (n, state) in folder.states_of(&to.server).iter().enumerate() {
        // One that is not in the store is not told either.
        drop(look(store, Some(store), &[], &[], &["update-ref", &format!("refs/look/{n}"), state], 10));
    }
    let into = format!("+{}:{THERE}", to.from);
    let args = [&["fetch", "--quiet", "--no-tags", "--no-write-fetch-head"], more, &["--", &to.address, &into]].concat();
    ask_server(store, Some(store), &to.address, &args, seconds)
}

/// Reads the new states into a store of its own. The folder itself does not change.
pub fn news(folder: &Folder, to: &NewWork, tags: &[(String, String)]) -> Option<News> {
    let empty = Empty::new().ok()?;
    let store = empty.0.as_path();
    borrowing(folder, to, store)?;
    let (head, new) = (&to.head, &to.state);
    let git = |args: &[&str]| answer(look(store, Some(store), &[], &[], args, 30));
    if git(&["cat-file", "-e", &format!("{new}^{{commit}}")]).is_none() {
        // Only the states and their words, not the files, from servers that can do that.
        answer(fetch(folder, to, store, &["--filter=tree:0"], 90))?;
    }
    // Only a state that is found behind the new one counts as one of the server's, so a history with holes never says "nothing of your own".
    let count = git(&["rev-list", "--left-right", "--count", &format!("{head}...{new}"), "--"])?;
    let (ahead, behind) = count.split_once('\t')?;
    let states = git(&["rev-list", "--no-commit-header", "--format=%H %s", "--max-count=5000", &format!("{head}..{new}"), "--"])?;
    let states: Vec<(&str, &str)> = states.lines().map(|l| l.split_once(' ').unwrap_or((l, ""))).collect();
    let mut tags: Vec<String> = tags.iter().filter(|(_, s)| states.iter().any(|(id, _)| id == s)).map(|(t, _)| clean(t, 60)).collect();
    // Finished versions first, the newest of them at the top, and names without a version at the end.
    let place = |t: &str| version_in(t).map(|(_, v)| channel_of(v)).map_or(9, |c| u8::from(c != Channel::Stable));
    tags.sort_by(|a, b| place(a).cmp(&place(b)).then_with(|| compare(version_in(b).map_or("", |v| v.1), version_in(a).map_or("", |v| v.1))));
    let lines = states.iter().take(LINES).map(|(_, l)| clean(l, 120)).collect();
    Some(News { behind: behind.parse().ok()?, ahead: ahead.parse().ok()?, lines, tags })
}

#[cfg(test)]
#[path = "../../tests/gitd/mod.rs"]
mod gitd;

#[cfg(test)]
pub(super) mod tests {
    pub use super::gitd::Server;
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::process::Command;
    use std::sync::{Arc, Mutex};

    /// Git as its owner uses it.
    pub fn git(dir: &Path, args: &[&str]) -> String {
        let mut c = Command::new("git");
        c.arg("-C").arg(dir).args(["-c", "user.name=t", "-c", "user.email=me@example.org", "-c", "init.defaultBranch=main", "-c", "commit.gpgSign=false", "-c", "tag.gpgSign=false"]).args(args);
        let out = c.output().unwrap();
        assert!(out.status.success(), "{args:?} {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    pub fn commit(dir: &Path, text: &str) -> String {
        git(dir, &["commit", "-q", "--allow-empty", "-m", text]);
        git(dir, &["rev-parse", "HEAD"])
    }

    /// A web server that answers with what `answer` makes of the path, and keeps everything it hears.
    pub struct Web(pub u16, Arc<Mutex<String>>);

    impl Web {
        pub fn new(answer: impl Fn(&str) -> Vec<u8> + Send + 'static) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let (port, heard) = (listener.local_addr().unwrap().port(), Arc::new(Mutex::new(String::new())));
            let log = heard.clone();
            std::thread::spawn(move || {
                for mut s in listener.incoming().flatten() {
                    let (mut b, mut asked) = ([0; 4096], String::new());
                    while !asked.contains("\r\n\r\n") {
                        match s.read(&mut b) {
                            Ok(n @ 1..) => asked.push_str(&String::from_utf8_lossy(&b[..n])),
                            _ => break,
                        }
                    }
                    log.lock().unwrap().push_str(&asked);
                    drop(s.write_all(&answer(asked.split(' ').nth(1).unwrap_or(""))));
                }
            });
            Self(port, heard)
        }

        pub fn heard(&self) -> String {
            self.1.lock().unwrap().clone()
        }
    }

    pub fn reply(status: &str, more: &str, body: &[u8]) -> Vec<u8> {
        [format!("HTTP/1.1 {status}\r\n{more}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes(), body].concat()
    }

    fn work(f: &Folder, address: &str, from: &str, state: &str) -> NewWork {
        NewWork { folder: f.path.clone(), branch: "main".into(), head: f.head().unwrap(), server: "origin".into(), address: address.into(), from: from.into(), state: state.into(), settings: f.settings().unwrap().mark() }
    }

    fn address(a: &str) -> Option<Address> {
        if let Remote::Server(a) = Remote::of(a, Path::new("/home/me/x")) { Some(a) } else { None }
    }

    #[test]
    fn one_repository_has_many_addresses() {
        for (all, server, key) in [
            (&["https://github.com/Owner/Name.git", "git@github.com:owner/name", "ssh://git@ssh.github.com:443/Owner/Name.git", "https://github.com/owner/name/"][..], "GitHub", "github.com/owner/name"),
            (&["https://gitlab.com/group/sub/x.git", "git@gitlab.com:group/sub/x.git", "ssh://git@altssh.gitlab.com:443/group/sub/x.git"], "GitLab", "gitlab.com/group/sub/x"),
            (&["https://dev.azure.com/org/project/_git/repo", "https://org@dev.azure.com/org/project/_git/repo", "git@ssh.dev.azure.com:v3/org/project/repo", "https://org.visualstudio.com/DefaultCollection/project/_git/repo", "org@vs-ssh.visualstudio.com:v3/org/project/repo"], "Azure DevOps", "dev.azure.com/org/project/repo"),
            (&["https://dev.azure.com/org/_git/repo", "https://dev.azure.com/org/repo/_git/repo"], "Azure DevOps", "dev.azure.com/org/repo/repo"),
            (&["https://bitbucket.org/team/x.git", "git@bitbucket.org:team/x.git"], "Bitbucket", "bitbucket.org/team/x"),
            (&["https://codeberg.org/a/b", "ssh://git@codeberg.org/a/b.git"], "Codeberg", "codeberg.org/a/b"),
            (&["https://git.sr.ht/~me/x", "git@git.sr.ht:~me/x"], "SourceHut", "git.sr.ht/~me/x"),
            (&["ssh://me@git.example.org:2222/srv/X.git"], "git.example.org:2222", "git.example.org:2222/srv/X"),
        ] {
            for a in all {
                let parsed = address(a).unwrap_or_else(|| panic!("{a}"));
                assert_eq!((parsed.server(), parsed.key().as_str()), (server, key), "{a}");
            }
        }
        assert_ne!(address("https://git.example.org/a/X").unwrap().key(), address("https://git.example.org/a/x").unwrap().key());
        assert_eq!(address("git@github.com:Owner/Name.git").unwrap().account(), ("github.com".into(), "owner".into()));
    }

    #[test]
    fn no_secret_leaves_an_address() {
        for a in ["https://{me}@example.org/a/b.git", "https://{it}@example.org/a/b.git", "https://example.org/a/b.git?private_token={it}", "https://example.org/a/b#{it}", "ssh://{me}@example.org/a/b.git", "https://a@{me}@example.org/a/b"] {
            let a = address(&a.replace("{me}", "me:s3cret").replace("{it}", "s3cret")).unwrap();
            assert!(!format!("{a:?} {} {} {:?}", a.key(), a.shown(), a.account()).contains("s3cret"), "{a:?}");
            assert_eq!(a.shown(), "example.org/a/b");
        }
        assert_eq!(address("me@example.org:a/b.git").unwrap().ask, "me@example.org:a/b.git");
    }

    #[test]
    fn an_address_that_starts_a_program_is_none() {
        for a in ["ext::sh -c touch% /tmp/x", "ext::sh", "codecommit::eu-west-1://repo", "codecommit://repo", "ssh://-oProxyCommand=x/a", "-oProxyCommand=x:a/b", "git@host:-x", "ssh://git@ho st/a", "https://host", "ftp://host/a", "ssh://-x@host/a"] {
            assert_eq!(address(a), None, "{a}");
        }
        for (a, path) in [("/srv/x.git", "/srv/x.git"), ("file:///srv/x", "/srv/x"), ("../y", "/home/me/x/../y"), ("./a:b", "/home/me/x/./a:b")] {
            assert_eq!(Remote::of(a, Path::new("/home/me/x")), Remote::Folder(path.into()), "{a}");
        }
        assert_eq!(Remote::of("ext::sh -c x", Path::new("/")), Remote::Other);
    }

    #[test]
    fn every_answer_has_its_words() {
        for (text, answer) in [
            ("fatal: could not read Username for 'https://github.com': terminal prompts disabled", Answer::SignIn),
            ("fatal: unable to get password from user", Answer::SignIn),
            ("remote: HTTP Basic: Access denied\nfatal: Authentication failed for 'https://gitlab.com/a/b.git/'", Answer::SignIn),
            ("git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.\n\nPlease make sure you have the correct access rights\nand the repository exists.", Answer::SignIn),
            ("Host key verification failed.\nfatal: Could not read from remote repository.", Answer::SignIn),
            ("fatal: unable to access 'https://x/': The requested URL returned error: 403", Answer::SignIn),
            ("ERROR: Repository not found.\nfatal: Could not read from remote repository.", Answer::NotFound),
            ("remote: The project you were looking for could not be found or you don't have permission to view it.", Answer::NotFound),
            ("remote: TF401019: The Git repository with name or identifier x does not exist or you do not have permissions for the operation you are attempting.", Answer::NotFound),
            ("fatal: unable to access 'https://x/': Could not resolve host: x", Answer::NoInternet),
            ("ssh: Could not resolve hostname x: Temporary failure in name resolution", Answer::NoInternet),
            ("fatal: unable to connect to x:\nx[0: 127.0.0.1]: errno=Connection refused", Answer::NoInternet),
            ("ssh: connect to host x port 22: Connection timed out", Answer::TooSlow),
            ("git took too long to answer.", Answer::TooSlow),
            ("fatal: unable to access 'https://x/': The requested URL returned error: 301", Answer::Elsewhere),
            ("fatal: something new", Answer::Unclear),
        ] {
            assert_eq!(Answer::from_error(text), answer, "{text}");
        }
        let all = [Answer::New, Answer::Same, Answer::OnlyHere, Answer::SignIn, Answer::NotFound, Answer::NoInternet, Answer::TooSlow, Answer::Elsewhere, Answer::Unclear].map(|a| a.words("git.example.org"));
        assert!(all.iter().all(|w| w.contains("git.example.org")) && all.iter().enumerate().all(|(n, w)| !all[..n].contains(w)));
    }

    #[test]
    fn versions_are_read_from_tags() {
        let (a, b, c) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
        let text = format!("ref: refs/heads/dev\tHEAD\n{a}\tHEAD\n{b}\trefs/heads/main\n{c}\trefs/remotes/x/refs/heads/main\n{a}\trefs/tags/v1.2.0\n{b}\trefs/tags/v1.2.0^{{}}\n{c}\trefs/tags/v1.10.0\n");
        let refs = refs_in(&text, Some("refs/heads/main"));
        assert_eq!((refs.main, refs.branch), (Some(("dev".into(), a.clone())), Some(b.clone())));
        assert_eq!(refs.tags, [("v1.10.0".to_owned(), c), ("v1.2.0".to_owned(), b)]);
        let tags: Vec<(String, String)> = ["v1.2.0", "1.3.0", "v1.10.0", "v2.0.0-rc.1", "cli-v9.0", "nightly", "v1.1.0"].map(|t| (t.to_owned(), a.clone())).into();
        let newer = |now: &str| newer_tags(now, &tags).into_iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>();
        assert_eq!(newer("v1.2.0"), ["v1.10.0", "1.3.0"]);
        assert_eq!(newer("v2.0.0-beta.1"), ["v2.0.0-rc.1"]);
        assert_eq!((newer("cli-v8.0"), newer("nightly"), newer("v1.10.0")), (vec!["cli-v9.0"], vec![], vec![]));
    }

    /// Names a program everywhere a folder's settings can name one. It leaves a line at `mark`.
    fn trap(mine: &Path, mark: &Path, url: &str) -> String {
        let program = mine.with_file_name("program");
        std::fs::write(&program, format!("#!/bin/sh\necho \"$0 $*\" >> {}\nexit 1\n", mark.display())).unwrap();
        for h in ["post-index-change", "post-checkout", "reference-transaction"] {
            std::fs::copy(&program, mine.join(".git/hooks").join(h)).unwrap();
        }
        run_ok(&["chmod", "-R", "+x", program.to_str().unwrap(), mine.join(".git/hooks").to_str().unwrap()], 5).unwrap();
        let p = program.to_str().unwrap();
        let more = mine.with_file_name("more");
        std::fs::write(&more, format!("[filter \"lfs\"]\n\tprocess = {p} included\n\trequired = true\n")).unwrap();
        for (k, v) in [
            ("core.fsmonitor", p), ("filter.a=b.clean", p), ("filter.a=b.required", "true"), ("diff.x.textconv", p), ("diff.x.command", p), ("core.sshCommand", p), ("credential.helper", p), ("core.askPass", p), ("core.gitProxy", p),
            ("core.pager", p), ("core.editor", p), ("gpg.program", p), ("log.showSignature", "true"), ("core.alternateRefsCommand", p), ("remote.origin.uploadpack", p), ("include.path", more.to_str().unwrap()), ("remote.origin.url", url),
            ("branch.main.remote", "origin"), ("branch.main.merge", "refs/heads/main"), ("remote.origin.promisor", "true"), ("remote.origin.partialCloneFilter", "blob:none"),
            ("hook.a.command", p), ("hook.a.event", "post-index-change"), ("hook.b.command", p), ("hook.b.event", "reference-transaction"),
        ] {
            git(mine, &["config", k, v]);
        }
        p.to_owned()
    }

    #[test]
    fn looking_starts_nothing_a_folder_names() {
        let dir = tempfile::tempdir().unwrap();
        let (server, mine, mark) = (dir.path().join("server"), dir.path().join("mine"), dir.path().join("mark"));
        for d in [&server, &mine] {
            std::fs::create_dir(d).unwrap();
            git(d, &["init", "-q"]);
        }
        std::fs::write(mine.join(".gitattributes"), "*.txt filter=a=b diff=x\n*.bin filter=lfs\n").unwrap();
        std::fs::write(mine.join("a.txt"), "one").unwrap();
        std::fs::write(mine.join("a.bin"), "one").unwrap();
        git(&mine, &["add", "."]);
        commit(&mine, "one");
        // Signed, so that somebody who wants to see the signature starts the program for it.
        let signed = git(&mine, &["cat-file", "commit", "HEAD"]).replacen("\n\n", "\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n x\n -----END PGP SIGNATURE-----\n\n", 1);
        std::fs::write(dir.path().join("signed"), signed + "\n").unwrap();
        let head = git(&mine, &["hash-object", "-t", "commit", "-w", dir.path().join("signed").to_str().unwrap()]);
        git(&mine, &["reset", "-q", "--soft", &head]);
        git(&server, &["pull", "-q", mine.to_str().unwrap(), "main"]);
        let new = commit(&server, "two");
        let daemon = Server::new(dir.path());
        let p = trap(&mine, &mark, &daemon.at("server"));
        // Another size and time, so that git has to look into them.
        std::fs::write(mine.join("a.txt"), "changed").unwrap();
        std::fs::write(mine.join("a.bin"), "changed").unwrap();
        drop(std::fs::remove_file(&mark));
        let f = folder(&mine, crate::sources::folders::my_uid()).unwrap();
        let settings = f.settings().unwrap();
        assert!(settings.own.iter().any(|(k, _)| k == "filter.lfs.process") && !settings.own.iter().any(|(k, _)| k == "core.hookspath"));
        assert_eq!(settings.get("filter.lfs.process"), Some(&format!("{p} included")));
        assert_eq!((f.head(), f.branch(), f.tags()), (Some(head.clone()), Some("main".into()), vec![]));
        assert_eq!((f.unsaved(&settings), f.writers(), f.first()), (Some(2), vec!["me@example.org".to_owned()], Some(head.clone())));
        let Remote::Server(a) = Remote::of(settings.get("remote.origin.url").unwrap(), &mine) else { panic!() };
        let refs = ask(&a.ask, Some("main")).unwrap();
        assert_eq!(refs.branch.as_ref(), Some(&new));
        assert_eq!((refs.at.as_str(), f.head()), (a.ask.as_str(), Some(head)));
        let news = news(&f, &work(&f, &a.ask, "refs/heads/main", &new), &refs.tags).unwrap();
        assert_eq!((news.behind, news.ahead, news.lines), (1, 0, vec!["two".to_owned()]));
        assert!(!mark.exists(), "{}", std::fs::read_to_string(&mark).unwrap());
        // A piece that is missing is not asked for either.
        let tree = git(&mine, &["rev-parse", "HEAD^{tree}"]);
        std::fs::remove_file(mine.join(".git/objects").join(&tree[..2]).join(&tree[2..])).unwrap();
        drop(std::fs::remove_file(&mark));
        f.unsaved(&settings);
        assert!(!mark.exists(), "{}", std::fs::read_to_string(&mark).unwrap());
        // The same question asked without care does start them, so the marks work.
        drop(Command::new("git").arg("-C").arg(&mine).arg("status").output());
        let ran = std::fs::read_to_string(&mark).unwrap();
        assert!(ran.lines().count() > 1, "{ran}");
    }

    #[test]
    fn news_are_counted_without_changing_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let server = dir.path().join("server");
        std::fs::create_dir(&server).unwrap();
        git(&server, &["init", "-q"]);
        (0..5).for_each(|n| drop(commit(&server, &format!("old {n}"))));
        let daemon = Server::new(dir.path());
        for (name, how) in [("whole", &["clone", "-q"][..]), ("cut", &["clone", "-q", "--depth=1"])] {
            git(dir.path(), &[how, &[&daemon.at("server"), name]].concat());
        }
        commit(&server, "one\u{202e} \u{1b}[31mred");
        git(&server, &["tag", "-a", "v1.1.0", "-m", "x"]);
        commit(&server, "two");
        git(&server, &["tag", "v1.2.0-rc.1"]);
        let new = commit(&server, "three");
        for filter in ["false", "true"] {
            git(&server, &["config", "uploadpack.allowFilter", filter]);
            for name in ["whole", "cut"] {
                let mine = dir.path().join(name);
                let everything = || git(&mine, &["count-objects", "-v"]) + &git(&mine, &["for-each-ref"]) + &run_ok(&["find", mine.to_str().unwrap(), "-printf", "%p %s %T@\n"], 10).unwrap();
                let before = everything();
                let f = folder(&mine, crate::sources::folders::my_uid()).unwrap();
                let refs = ask(&daemon.at("server"), Some("main")).unwrap();
                let news = news(&f, &work(&f, &daemon.at("server"), "refs/heads/main", &new), &refs.tags).unwrap();
                assert_eq!((news.behind, news.ahead), (3, 0), "{name} {filter}");
                assert_eq!(news.lines, ["three", "two", "one [31mred"]);
                assert_eq!(news.tags, ["v1.1.0", "v1.2.0-rc.1"]);
                assert_eq!(everything(), before);
            }
        }
        // A version instead of a branch, also one that is an object of its own.
        let f = folder(&dir.path().join("whole"), crate::sources::folders::my_uid()).unwrap();
        let tags = ask(&daemon.at("server"), None).unwrap().tags;
        let v = tags.iter().find(|(t, _)| t == "v1.1.0").unwrap();
        let news_of = news(&f, &work(&f, &daemon.at("server"), "refs/tags/v1.1.0", &v.1), &tags).unwrap();
        assert_eq!((news_of.behind, news_of.tags), (1, vec!["v1.1.0".to_owned()]));
        // Work of its own on both sides.
        let mine = dir.path().join("whole");
        commit(&mine, "mine");
        let f = folder(&mine, crate::sources::folders::my_uid()).unwrap();
        let both = news(&f, &work(&f, &daemon.at("server"), "refs/heads/main", &new), &[]).unwrap();
        assert_eq!((both.behind, both.ahead), (3, 1));
    }

    #[test]
    fn a_server_that_does_not_help_is_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = Server::new(dir.path());
        assert_eq!(ask(&daemon.at("nothing"), None), Err(Answer::NotFound));
        // Nobody listens there any more.
        let gone = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        assert_eq!(ask(&format!("http://127.0.0.1:{gone}/x"), None), Err(Answer::NoInternet));
        // It takes the call and says nothing.
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        assert_eq!(ask_within(&format!("http://127.0.0.1:{}/x", silent.local_addr().unwrap().port()), None, 2), Err(Answer::TooSlow));
        // It wants a password. What stood in the address is not sent.
        let strict = Web::new(|_| reply("401 Unauthorized", "WWW-Authenticate: Basic realm=\"x\"\r\n", b""));
        let a = address(&format!("http://{}@127.0.0.1:{}/a/b.git", "me:s3cret", strict.0)).unwrap();
        assert_eq!(ask(&a.ask, None), Err(Answer::SignIn));
        let heard = strict.heard();
        assert!(heard.contains("/a/b.git/info/refs") && !heard.to_lowercase().contains("authorization"), "{heard}");
    }

    #[test]
    fn a_server_only_answers_for_itself() {
        let dir = tempfile::tempdir().unwrap();
        let (server, root) = (dir.path().join("server"), dir.path().join("web"));
        std::fs::create_dir_all(&server).unwrap();
        git(&server, &["init", "-q"]);
        let state = commit(&server, "one");
        git(&server, &["tag", "v1.0.0"]);
        git(dir.path(), &["clone", "-q", "--bare", server.to_str().unwrap(), root.join("new/x.git").to_str().unwrap()]);
        git(&root.join("new/x.git"), &["update-server-info"]);
        let other = Web::new(|_| reply("404 Not Found", "", b""));
        let away = format!("http://127.0.0.1:{}", other.0);
        let web = Web::new(move |path| {
            let to = |place: &str| reply("301 Moved Permanently", &format!("Location: {place}\r\n"), b"");
            if let Some(rest) = path.strip_prefix("/old/") {
                return to(&format!("/new/{rest}"));
            }
            if path.starts_with("/away/") {
                return to(&format!("{away}/new/x.git/info/refs?service=git-upload-pack"));
            }
            if path.starts_with("/round/") {
                return to(&format!("/round{path}"));
            }
            let file = root.join(path.split('?').next().unwrap_or("").trim_start_matches('/'));
            std::fs::read(file).map_or_else(|_| reply("404 Not Found", "", b""), |body| reply("200 OK", "Content-Type: text/plain\r\n", &body))
        });
        let at = |path: &str| format!("http://127.0.0.1:{}{path}", web.0);
        let refs = ask(&at("/old/x.git"), None).unwrap();
        assert_eq!((refs.at, refs.tags), (at("/new/x.git"), vec![("v1.0.0".to_owned(), state)]));
        assert_eq!((ask(&at("/away/x.git"), None), ask(&at("/round/x"), None)), (Err(Answer::Elsewhere), Err(Answer::Elsewhere)));
        assert_eq!(other.heard(), "");
        let said = |to: &str| moved("https://example.org/a", &format!("x <= Recv header: HTTP/2 301\ny <= Recv header: location: {to}/info/refs?service=git-upload-pack\n"));
        assert_eq!(said("https://Example.org/b").as_deref(), Some("https://Example.org/b"));
        for to in ["https://example.com/b", "http://example.org/b", "https://example.org:8443/b", "//example.com/b", "https://example.org@example.com/b", "ext::sh", "https://example.org/a"] {
            assert_eq!(said(to), None, "{to}");
        }
    }

    #[test]
    fn a_server_is_only_told_about_its_own_states() {
        let dir = tempfile::tempdir().unwrap();
        let (server, mine) = (dir.path().join("server"), dir.path().join("mine"));
        std::fs::create_dir(&server).unwrap();
        git(&server, &["init", "-q"]);
        let known = commit(&server, "one");
        let daemon = Server::new(dir.path());
        git(dir.path(), &["clone", "-q", &daemon.at("server"), "mine"]);
        let new = commit(&server, "two");
        // From another server, and never sent anywhere.
        let others = commit(&mine, "from another server");
        git(&mine, &["update-ref", "refs/remotes/work/main", &others]);
        git(&mine, &["reset", "-q", "--hard", &known]);
        let secret = commit(&mine, "mine");
        // Stands in between and writes down what the server hears.
        let between = TcpListener::bind("127.0.0.1:0").unwrap();
        let (port, to) = (between.local_addr().unwrap().port(), daemon.1);
        let heard = Arc::new(Mutex::new(vec![]));
        let log = heard.clone();
        std::thread::spawn(move || {
            for mut asks in between.incoming().flatten() {
                let mut says = TcpStream::connect(("127.0.0.1", to)).unwrap();
                let (mut back, mut answer) = (asks.try_clone().unwrap(), says.try_clone().unwrap());
                std::thread::spawn(move || {
                    drop(std::io::copy(&mut answer, &mut back));
                    drop(back.shutdown(std::net::Shutdown::Both));
                });
                let log = log.clone();
                std::thread::spawn(move || {
                    let mut b = [0; 4096];
                    while let Ok(n @ 1..) = asks.read(&mut b) {
                        log.lock().unwrap().extend_from_slice(&b[..n]);
                        drop(says.write_all(&b[..n]));
                    }
                });
            }
        });
        let f = folder(&mine, crate::sources::folders::my_uid()).unwrap();
        let news = news(&f, &work(&f, &format!("git://127.0.0.1:{port}/server"), "refs/heads/main", &new), &[]).unwrap();
        assert_eq!((news.behind, news.ahead), (1, 1));
        let heard = String::from_utf8_lossy(&heard.lock().unwrap()).into_owned();
        assert!(heard.contains(&format!("have {known}")), "{heard}");
        assert!(!heard.contains(&secret) && !heard.contains(&others), "{heard}");
    }

    #[test]
    fn only_ordinary_files_of_a_folder_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let (whole, uid) = (dir.path().join("whole"), crate::sources::folders::my_uid());
        std::fs::create_dir(&whole).unwrap();
        git(&whole, &["init", "-q"]);
        commit(&whole, "one");
        git(&whole, &["worktree", "add", "-q", "../tree", "-b", "side"]);
        assert!(!folder(&whole, uid).unwrap().worktree && folder(&dir.path().join("tree"), uid).unwrap().worktree);
        let start = std::time::Instant::now();
        let pipe = |p: &Path| drop(run_ok(&["mkfifo", p.to_str().unwrap()], 5).unwrap());
        let odd = |name: &str, make: &dyn Fn(&Path)| {
            let at = dir.path().join(name);
            std::fs::create_dir(&at).unwrap();
            make(&at.join(".git"));
            assert_eq!(folder(&at, uid), None, "{name}");
        };
        odd("a pipe", &pipe);
        odd("a device", &|dot| std::os::unix::fs::symlink("/dev/zero", dot).unwrap());
        odd("without end", &|dot| std::fs::write(dot, format!("gitdir: {}{}", whole.join(".git").display(), "\n".repeat(SMALL as usize))).unwrap());
        odd("leads elsewhere", &|dot| std::fs::write(dot, "gitdir: /usr\n").unwrap());
        for name in ["HEAD", "config", "commondir", "index", "packed-refs"] {
            odd(name, &|dot| {
                git(dot.parent().unwrap(), &["init", "-q"]);
                drop(std::fs::remove_file(dot.join(name)));
                pipe(&dot.join(name));
            });
        }
        // Says it is a second working folder of somebody who does not know it.
        odd("pretends", &|dot| {
            git(dot.parent().unwrap(), &["init", "-q"]);
            std::fs::write(dot.join("commondir"), whole.join(".git").display().to_string()).unwrap();
        });
        assert!(start.elapsed().as_secs() < 5);
    }

    /// A copy of a second working folder, or of one whose files are elsewhere, still leads to those of the original (a32).
    #[test]
    fn the_files_of_another_folder_are_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let (whole, uid) = (dir.path().join("whole"), crate::sources::folders::my_uid());
        std::fs::create_dir(&whole).unwrap();
        git(&whole, &["init", "-q"]);
        commit(&whole, "one");
        git(&whole, &["worktree", "add", "-q", "../tree", "-b", "side"]);
        let copy = |from: &str, to: &str| drop(run_ok(&["cp", "-a", dir.path().join(from).to_str().unwrap(), dir.path().join(to).to_str().unwrap()], 5).unwrap());
        copy("tree", "copied");
        assert_eq!(folder(&dir.path().join("copied"), uid), None);
        git(&whole, &["config", "worktree.useRelativePaths", "true"]);
        git(&whole, &["worktree", "add", "-q", "../beside", "-b", "beside"]);
        assert!(folder(&dir.path().join("beside"), uid).unwrap().worktree && !folder(&whole, uid).unwrap().elsewhere);
        // The same with links (a33).
        let link = |to: &Path, at: &Path| std::os::unix::fs::symlink(to, at).unwrap();
        std::fs::create_dir(dir.path().join("linked")).unwrap();
        link(&dir.path().join("tree/.git"), &dir.path().join("linked/.git"));
        assert_eq!(folder(&dir.path().join("linked"), uid), None);
        std::fs::create_dir(dir.path().join("whole-linked")).unwrap();
        link(&whole.join(".git"), &dir.path().join("whole-linked/.git"));
        assert!(folder(&dir.path().join("whole-linked"), uid).unwrap().elsewhere);
        for name in ["refs", "HEAD"] {
            let at = dir.path().join(format!("links {name}"));
            std::fs::create_dir(&at).unwrap();
            git(&at, &["init", "-q"]);
            drop(std::fs::remove_dir_all(at.join(".git").join(name)).or_else(|_| std::fs::remove_file(at.join(".git").join(name))));
            link(&whole.join(".git").join(name), &at.join(".git").join(name));
            assert!(folder(&at, uid).unwrap().elsewhere, "{name}");
        }
        link(&whole, &dir.path().join("by another way"));
        assert!(!folder(&dir.path().join("by another way"), uid).unwrap().elsewhere);
        git(dir.path(), &["init", "-q", "--separate-git-dir", "files", "apart"]);
        assert!(folder(&dir.path().join("apart"), uid).unwrap().elsewhere);
    }

    #[test]
    fn versions_come_from_the_tags_of_any_server() {
        let dir = tempfile::tempdir().unwrap();
        let server = dir.path().join("server");
        std::fs::create_dir(&server).unwrap();
        git(&server, &["init", "-q"]);
        commit(&server, "one");
        let daemon = Server::new(dir.path());
        assert!(versions(&daemon.at("server")).unwrap_err().contains("no versions"));
        ["v1.2.0", "1.10.0", "docs-3.0", "release-2.0-rc1", "latest"].iter().for_each(|t| drop(git(&server, &["tag", t])));
        assert_eq!(versions(&daemon.at("server")).unwrap(), ["2.0-rc1", "1.10.0", "1.2.0"]);
        assert!(versions("ext::sh").is_err());
    }
}
