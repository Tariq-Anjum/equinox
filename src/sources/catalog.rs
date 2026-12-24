//! Tools described as data in catalog/tools.toml.
use super::*;
use crate::util::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Catalog {
    pub tool: Vec<Tool>,
    pub note: Vec<Note>,
    pub project: Vec<Project>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Tool {
    pub id: String,
    pub name: String,
    pub path: String,
    version: Vec<String>,
    feed: String,
    package: String,
    update: Vec<String>,
    exact: bool,
    pub asset: String,
    member: String,
    into: String,
    files: Vec<String>,
    busy: Vec<String>,
    exit: i32,
    pub claims: Vec<String>,
    live: bool,
    careful: bool,
    notes: String,
    notes_url: String,
    /// What the owner does to update it, when this app cannot.
    by_hand: String,
    breaking: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Note {
    id: String,
    keep: String,
    notes: String,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Project {
    /// The whole path, or with `~/` at its start.
    pub dir: String,
    pub test: Vec<Vec<String>>,
    pub note: String,
    /// Folders beside it that the checks may read.
    pub needs: Vec<String>,
}

pub fn load() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let mut c: Catalog = toml::from_str(include_str!("../../catalog/tools.toml")).expect("built-in catalog is valid (tested)");
        let own = home().join(".config/update-all/tools.toml");
        if let Ok(text) = std::fs::read_to_string(&own) {
            match toml::from_str::<Catalog>(&text) {
                Ok(extra) => {
                    c.tool.retain(|t| extra.tool.iter().all(|e| e.id != t.id));
                    c.tool.extend(extra.tool);
                    c.note.extend(extra.note);
                    c.project.extend(extra.project);
                }
                Err(e) => eprintln!("{} was ignored: {e}", own.display()),
            }
        }
        c
    })
}

/// The tool from the catalog that has this folder as its own.
pub fn owner_of(folder: &Path) -> Option<String> {
    load().tool.iter().filter(|t| expand(&t.path).exists()).find(|t| t.claims.iter().chain(&t.files).any(|c| folder.starts_with(expand(c)))).map(|t| t.name.clone())
}

pub fn annotate(item: &mut Item) {
    for n in load().note.iter().filter(|n| n.id == item.id) {
        for (k, v) in [("keep", &n.keep), ("notes", &n.notes)] {
            if !v.is_empty() {
                item.meta.insert(k.into(), v.clone());
            }
        }
    }
}

pub fn scan(ctx: &Ctx) -> Result<Vec<Item>> {
    let mut items: Vec<Item> = std::thread::scope(|s| {
        let jobs: Vec<_> = load().tool.iter().filter(|t| expand(&t.path).exists()).map(|t| s.spawn(|| look_up(t, ctx))).collect();
        jobs.into_iter().filter_map(|j| j.join().ok()).collect()
    });
    assess_all(&mut items, ctx);
    for i in &mut items {
        if let Some(why) = i.meta.get("problem") {
            i.status = Status::CannotCheck(why.clone());
        } else if let Some(file) = i.meta.get(OTHER_FILE).cloned() {
            by_hand(i, file);
        } else if i.status == Status::Available && !i.actions.contains(&Action::Update) && i.advice != Advice::Keep {
            i.advice = Advice::YourCall;
            i.stage = Stage::Decide;
        }
    }
    Ok(items)
}

fn look_up(t: &Tool, ctx: &Ctx) -> Item {
    let mut item = described(t);
    let path = expand(&t.path);
    if let Some(url) = t.feed.strip_prefix("file:") {
        item.installed = installed(t);
        item.path = Some(path);
        return compared(item, url);
    }
    item.installed = installed(t);
    let busy = busy_paths(t);
    item.in_use = if t.live { vec![] } else { using(&busy, &ctx.running) };
    item.path = Some(path);
    if t.files.iter().all(|f| !expand(f).exists()) {
        item.meta.remove(COPY);
    }
    let offered = if t.asset.is_empty() {
        feed(&t.feed)
    } else {
        with_files(t).map(|all| {
            item.meta.insert(SUMS.into(), sums(t, &all));
            if t.version == ["none"] {
                let problem = match by_file(t, item.path.as_deref().unwrap_or(Path::new("")), &all, &|url, digest| member_sum(url, digest, &t.member)) {
                    Ok(Some(v)) => {
                        item.installed = Some(v);
                        None
                    }
                    Ok(None) => Some(format!("Its version could not be told: it does not say it, and it is none of the {CLOSELY} newest files of its maker.")),
                    Err(e) => Some(format!("Its version could not be told: it does not say it, and comparing it with its maker's files failed. {e}")),
                };
                item.meta.extend(problem.map(|p| ("problem".to_owned(), p)));
            }
            all.into_iter().map(|(c, release)| Candidate { published: asset(t, &release, &c.version).map_or(c.published, |a| out_since(&release, [a])), ..c }).collect()
        })
    };
    match offered {
        Ok(c) => item.candidates = c,
        Err(e) => {
            item.meta.insert("problem".into(), e);
        }
    }
    item.notes_url = if t.notes_url.is_empty() { Lists::of(&t.feed).map(|l| l.page()) } else { Some(t.notes_url.clone()) };
    item
}

/// What the catalog alone says about a tool.
fn described(t: &Tool) -> Item {
    let mut item = new_item("tool", &t.id, &t.name);
    if !t.update.is_empty() || !t.asset.is_empty() {
        item.actions.push(Action::Update);
    }
    if t.files.is_empty() {
        item.undo = "This app cannot undo changes to it.".into();
    } else {
        item.actions.extend([Action::Backup, Action::Rollback, Action::Uninstall]);
        item.undo = "The program is copied first and can be put back. Settings it changed by itself may stay changed.".into();
    }
    let mut fact = |k: &str, v: String| {
        if !v.is_empty() {
            item.meta.insert(k.into(), v);
        }
    };
    fact(FEED, t.feed.clone());
    fact(PACKAGE, t.package.clone());
    fact("notes", t.notes.clone());
    fact("by_hand", t.by_hand.clone());
    fact("breaking", t.breaking.join("\n"));
    fact("careful", if t.careful { "1".into() } else { String::new() });
    let latest_only = !t.update.is_empty() && !names_version(t);
    fact("latest_only", if latest_only { "1".into() } else { String::new() });
    fact(COPY, if latest_only && !t.files.is_empty() && version_check(t, None).is_some() { "1".into() } else { String::new() });
    item
}

/// Whether exactly the wanted version is installed. `exact` alone does not count, so that an entry without {v} cannot claim it.
fn names_version(t: &Tool) -> bool {
    !t.asset.is_empty() || t.exact && t.update.iter().any(|a| a.contains("{v}"))
}

fn busy_paths(t: &Tool) -> Vec<String> {
    std::iter::once(&t.path).chain(&t.busy).chain(t.files.iter().filter(|f| f.contains("/opt/"))).map(|p| expand(p).display().to_string()).collect()
}

fn installed(t: &Tool) -> Option<String> {
    if t.version == ["none"] {
        return None;
    }
    if t.version == ["asar"] {
        return asar_version(&expand(&t.path).parent()?.join("resources/app.asar"));
    }
    let path = expand(&t.path).display().to_string();
    if t.version == ["appimage"] {
        return appimage_version(&path).ok();
    }
    let mut argv = vec![path.as_str()];
    if t.version.is_empty() {
        argv.push("--version");
    } else {
        argv.extend(t.version.iter().map(String::as_str));
    }
    let r = run(&argv, 20).ok()?;
    find_version(&r.out).or_else(|| find_version(&r.err))
}

/// Reads the version from an AppImage's own label, without starting the app inside.
pub fn appimage_version(file: &str) -> Result<String> {
    let dir = run_ok(&["mktemp", "-d", "--tmpdir", "update-all.XXXXXX"], 5)?.trim().to_owned();
    let unpacked = run_ok(&["env", "-C", &dir, file, "--appimage-extract", "*.desktop"], 60);
    let label = std::fs::read_dir(format!("{dir}/squashfs-root")).into_iter().flatten().flatten().find_map(|e| std::fs::read_to_string(e.path()).ok());
    let _ = std::fs::remove_dir_all(&dir);
    unpacked?;
    label.and_then(|t| find_version(t.lines().find_map(|l| l.strip_prefix("X-AppImage-Version="))?)).ok_or("This app does not say its version.".into())
}

/// Reads `version` from package.json inside an Electron archive.
fn asar_version(file: &std::path::Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(file).ok()?;
    let mut head = [0u8; 16];
    f.read_exact(&mut head).ok()?;
    let word = |i: usize| u32::from_le_bytes(head[i * 4..i * 4 + 4].try_into().unwrap_or_default());
    let mut json = vec![0; word(3).min(50_000_000) as usize];
    f.read_exact(&mut json).ok()?;
    let index: Value = serde_json::from_slice(&json).ok()?;
    let entry = &index["files"]["package.json"];
    f.seek(SeekFrom::Start(8 + u64::from(word(1)) + entry["offset"].as_str()?.parse::<u64>().ok()?)).ok()?;
    let mut package = vec![0; entry["size"].as_u64()?.min(1_000_000) as usize];
    f.read_exact(&mut package).ok()?;
    find_version(serde_json::from_slice::<Value>(&package).ok()?["version"].as_str()?)
}

/// What a tool that can only take the newest version would take now.
pub fn newest(id: &str, channel: Channel) -> Result<String> {
    let t = load().tool.iter().find(|t| t.id == id).ok_or("This tool is no longer in the catalog.")?;
    feed(&t.feed)?.into_iter().find(|c| c.channel <= channel).map(|c| c.version).ok_or("The maker offers no version right now.".into())
}

fn feed(spec: &str) -> Result<Vec<Candidate>> {
    let (kind, rest) = spec.split_once(':').unwrap_or((spec, ""));
    let one = |v: Option<String>| -> Result<Vec<Candidate>> {
        let version = v.ok_or("The newest version could not be read from the maker's page.")?;
        Ok(vec![Candidate { channel: channel_of(&version), version, published: None }])
    };
    match kind {
        "github" | "gitlab" | "forgejo" => Ok(releases(&Lists::of(spec).ok_or("Bad catalog entry.")?)?.into_iter().map(|(c, _)| c).collect()),
        "git" => Ok(git::versions(rest)?.into_iter().map(|version| Candidate { channel: channel_of(&version), version, published: None }).collect()),
        "npm" => npm::versions(rest),
        "text" => one(get(rest)?.lines().next().and_then(find_version)),
        "json" => {
            let (url, field) = rest.split_once('#').ok_or("Bad catalog entry.")?;
            one(get_json(url)?[field].as_str().and_then(find_version))
        }
        "rst" => one(get(rest)?.lines().take(60).find(|l| l.chars().all(|c| c.is_ascii_digit() || c == '.') && is_version(l)).map(str::to_owned)),
        "page" => {
            let page = get(rest)?;
            one(page.split('"').filter(|w| is_version(w) && w.split('.').count() == 3 && w.chars().all(|c| c.is_ascii_digit() || c == '.')).max_by(|a, b| compare(a, b)).map(str::to_owned))
        }
        "claude" => {
            // The maker's own "stable" is about a week behind "latest"; both are normal releases.
            let read = |name: &str| get(&format!("https://downloads.claude.ai/claude-code-releases/{name}"));
            let dates = get_json("https://registry.npmjs.org/@anthropic-ai%2fclaude-code").ok();
            let (stable, latest) = (read("stable")?, read("latest")?);
            let mut list: Vec<Candidate> = [latest.trim(), stable.trim()]
                .iter()
                .filter(|v| is_version(v))
                .map(|v| Candidate {
                    version: (*v).into(),
                    channel: Channel::Stable,
                    published: dates.as_ref().and_then(|d| d["time"][*v].as_str()).and_then(parse_time),
                })
                .collect();
            list.dedup();
            Ok(list)
        }
        "none" => Err(rest.into()),
        _ => Err("Bad catalog entry.".into()),
    }
}

pub(crate) fn github(path: &str) -> Result<Value> {
    // Signed-in requests are allowed far more often than anonymous ones.
    if let Some(v) = run_ok(&["gh", "api", path], 30).ok().and_then(|t| serde_json::from_str(&t).ok()) {
        return Ok(v);
    }
    get_json(&format!("https://api.github.com/{path}")).map_err(|_| "GitHub did not answer. It limits how often one may ask; try again in an hour.".to_owned())
}

/// A server that lists releases, and the repository there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lists<'a> {
    GitHub { repo: &'a str },
    GitLab { host: &'a str, repo: &'a str },
    /// Codeberg and every other server with Forgejo or Gitea.
    Forgejo { host: &'a str, repo: &'a str },
}

impl<'a> Lists<'a> {
    /// From `github:owner/repo`, `gitlab:server/group/project` or `forgejo:server/owner/repo`.
    pub fn of(feed: &'a str) -> Option<Self> {
        let (kind, rest) = feed.split_once(':')?;
        match kind {
            "github" => Some(Lists::GitHub { repo: rest }),
            "gitlab" => rest.split_once('/').map(|(host, repo)| Lists::GitLab { host, repo }),
            "forgejo" => rest.split_once('/').map(|(host, repo)| Lists::Forgejo { host, repo }),
            _ => None,
        }
    }

    /// For people.
    fn page(self) -> String {
        match self {
            Lists::GitHub { repo } => format!("https://github.com/{repo}/releases"),
            Lists::GitLab { host, repo } => format!("https://{host}/{repo}/-/releases"),
            Lists::Forgejo { host, repo } => format!("https://{host}/{repo}/releases"),
        }
    }

    /// Where every file of its releases lies.
    fn files(self) -> String {
        match self {
            Lists::GitHub { .. } | Lists::Forgejo { .. } => format!("{}/download/", self.page()),
            Lists::GitLab { host, repo } => format!("https://{host}/{repo}/-/"),
        }
    }

    /// The answer of its list of releases, in GitHub's words. Only GitHub is asked with the owner's sign-in.
    pub fn ask(self, what: &str) -> Result<Value> {
        let all = |doc: Value, one: fn(&Value) -> Value| match doc {
            Value::Array(list) => Value::Array(list.iter().map(one).collect()),
            doc => one(&doc),
        };
        match self {
            Lists::GitHub { repo } => github(&format!("repos/{repo}/releases{what}")),
            Lists::GitLab { host, repo } => {
                let what = what.replace("/tags/", "/").replace("/latest", "/permalink/latest");
                get_json(&format!("https://{host}/api/v4/projects/{}/releases{what}", repo.replace('/', "%2F"))).map(|d| all(d, from_gitlab))
            }
            // A file there can get another name, and the server does not say when. So its files have no day until its answer has `updated_at`, like GitHub's.
            Lists::Forgejo { host, repo } => get_json(&format!("https://{host}/api/v1/repos/{repo}/releases{}", what.replace("per_page", "limit"))),
        }
    }
}

/// Its files are only addresses, and nobody says since when each leads to the file it leads to now, so they have no day.
fn from_gitlab(r: &Value) -> Value {
    let link = |l: &Value| json!({"name": l["name"], "browser_download_url": l["direct_asset_url"].as_str().or(l["url"].as_str())});
    let files: Vec<Value> = r["assets"]["links"].as_array().into_iter().flatten().map(link).collect();
    // One with a day in the future is announced, not published.
    json!({"tag_name": r["tag_name"], "draft": r["upcoming_release"] == true, "prerelease": false, "published_at": r["released_at"], "html_url": r["_links"]["self"], "body": r["description"], "assets": files})
}

/// The checksum of `file` in a list as `sha256sum` writes it. A list for one file alone may leave its name out.
fn sum_in(list: &str, file: &str, alone: bool) -> Option<String> {
    let is_sum = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    let mut found: Vec<String> = vec![];
    for line in list.lines() {
        let mut words = line.split_whitespace();
        let (Some(sum), name) = (words.next().filter(|s| is_sum(s)), words.next()) else { continue };
        if name.map_or(alone, |n| n.trim_start_matches('*').trim_start_matches("./") == file) {
            found.push(sum.to_ascii_lowercase());
        }
    }
    found.dedup();
    // Two answers are none.
    if found.len() == 1 { found.pop() } else { None }
}

/// So many of the newest releases are looked at closely: their lists of checksums are read, and the installed file is compared with theirs.
const CLOSELY: usize = 6;

/// The releases of a tool that this app downloads, each with the checksum of its file if there is one.
fn with_files(t: &Tool) -> Result<Vec<(Candidate, Value)>> {
    if let Some(url) = t.feed.strip_prefix("text:") {
        let version = get(url)?.lines().next().and_then(find_version).ok_or("The newest version could not be read from the maker's page.")?;
        return single_file(t, &version).map(|release| parse_releases(&[release]));
    }
    let lists = Lists::of(&t.feed).ok_or("Bad catalog entry.")?;
    let mut all = releases(&lists)?;
    for (c, release) in all.iter_mut().filter(|(c, r)| asset(t, r, &c.version).is_some()).take(CLOSELY) {
        if !matches!(lists, Lists::GitHub { .. }) {
            add_sum(release, &t.asset.replace("{v}", &c.version), &|url| if url.starts_with(&lists.files()) { get(url) } else { Err("Another place.".into()) });
        }
    }
    Ok(all)
}

/// Other servers than GitHub publish no checksums themselves, but many makers put a list of them beside their files.
fn add_sum(release: &mut Value, file: &str, read: &dyn Fn(&str) -> Result<String>) {
    let files = release["assets"].as_array().cloned().unwrap_or_default();
    let list = files.iter().filter_map(|f| {
        let name = f["name"].as_str()?;
        let alone = name.strip_suffix(".sha256").or(name.strip_suffix(".sha256sum")) == Some(file);
        let low = name.to_ascii_lowercase();
        (alone || ["sha256sums", "sha256sums.txt", "checksums.txt", "checksums-sha256.txt"].contains(&low.as_str())).then_some((!alone, f["browser_download_url"].as_str()?, alone))
    });
    let Some((_, url, alone)) = list.min() else { return };
    if let Some(sum) = read(url).ok().and_then(|text| sum_in(&text, file, alone))
        && let Some(f) = release["assets"].as_array_mut().and_then(|all| all.iter_mut().find(|f| f["name"] == file))
    {
        f["digest"] = format!("sha256:{sum}").into();
    }
}

/// A maker without a list of releases, but with a file for each version and its checksum beside it (`.sha256`), written like a release at GitHub.
fn single_file(t: &Tool, v: &str) -> Result<Value> {
    let url = t.asset.replace("{v}", v);
    let name = url.rsplit('/').next().unwrap_or(&url);
    let sum = get(&format!("{url}.sha256")).ok().and_then(|text| sum_in(&text, name, true));
    let day = head(&url)?.day;
    Ok(json!({"tag_name": v, "draft": false, "prerelease": false, "published_at": day,
        "assets": [{"name": url, "browser_download_url": url, "digest": sum.map(|s| format!("sha256:{s}")), "created_at": day, "updated_at": day}]}))
}

/// What a server says about a file without sending it.
#[derive(Debug, Default, PartialEq, Eq)]
struct Head {
    size: Option<u64>,
    /// As `parse_time` reads it.
    day: Option<String>,
    /// Another one for every other content.
    mark: String,
}

fn head(url: &str) -> Result<Head> {
    let text = run_ok(&["curl", "-fsSIL", "--proto", "=https", "--proto-redir", "=https", "--max-redirs", "5", "--retry", "1", "-A", "update-all", url], 30);
    text.map(|t| head_in(&t)).map_err(|_| format!("Could not reach {}.", url.split('/').nth(2).unwrap_or(url)))
}

/// From the last answer: those before it only lead there.
fn head_in(text: &str) -> Head {
    let text = text.replace('\r', "");
    let last = text.trim_end().rsplit("\n\n").next().unwrap_or("");
    let of = |name: &str| last.lines().filter_map(|l| l.split_once(':')).find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim());
    let day = of("last-modified").and_then(|d| {
        // Sat, 12 Dec 2026 07:13:32 GMT
        let [_, day, month, year, time, "GMT"] = d.split(' ').collect::<Vec<_>>()[..] else { return None };
        let month = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"].iter().position(|m| *m == month)? + 1;
        Some(format!("{year}-{month:02}-{day:0>2}T{time}Z"))
    });
    Head { size: of("content-length").and_then(|s| s.parse().ok()), day, mark: of("etag").unwrap_or_default().into() }
}

fn sum_of(file: &Path) -> Result<String> {
    let text = run_ok(&["sha256sum", "--", &file.display().to_string()], 120)?;
    Ok(text.split_whitespace().next().unwrap_or("").trim_start_matches('\\').to_owned())
}

/// Finds something out once: the answer for the same `key` never changes, and is kept beside the choices.
fn once(key: &str, find: &dyn Fn() -> Result<String>) -> Result<String> {
    static TURN: Mutex<()> = Mutex::new(());
    let file = crate::engine::state_dir().join("files.json");
    let read = || std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str::<BTreeMap<String, String>>(&t).ok()).unwrap_or_default();
    if let Some(known) = read().remove(key) {
        return Ok(known);
    }
    let answer = find()?;
    let _mine = TURN.lock();
    let mut all = read();
    all.insert(key.into(), answer.clone());
    // Not kept only means asked again.
    drop(serde_json::to_string(&all).map(|t| write_private(&file, &t)));
    Ok(answer)
}

/// Downloads to a folder of its own and hands the file to `look`.
fn downloaded(url: &str, look: &dyn Fn(&Path, &str) -> Result<String>) -> Result<String> {
    let dir = run_ok(&["mktemp", "-d", "--tmpdir", "update-all.XXXXXX"], 5)?.trim().to_owned();
    let to = format!("{dir}/file");
    let got = run_ok(&["curl", "-fsSL", "--proto", "=https", "--proto-redir", "=https", "--max-redirs", "5", "--max-filesize", "200000000", "-o", &to, url], 120);
    let answer = got.and_then(|_| look(Path::new(&to), &dir));
    let _ = std::fs::remove_dir_all(&dir);
    answer
}

/// The SHA-256 of one file in the archive of a release.
fn member_sum(url: &str, digest: &str, member: &str) -> Result<String> {
    once(&format!("{digest} {member}"), &|| {
        downloaded(url, &|file, dir| {
            if sum_of(file)? != digest {
                return Err("The download does not match the maker's checksum.".into());
            }
            run_ok(&["tar", "-xzf", &file.display().to_string(), "--no-same-owner", "-C", dir, "--", member], 60)?;
            let inside = Path::new(dir).join(member);
            if inside.symlink_metadata().is_ok_and(|m| m.is_file()) { sum_of(&inside) } else { Err("That is no file.".into()) }
        })
    })
}

/// The version of a program that does not say it: that of the release with exactly this file. `inside` gives the checksum of the program in an archive.
/// `None` only when every one of them was compared: what could not be looked at is not another file.
fn by_file(t: &Tool, program: &Path, all: &[(Candidate, Value)], inside: &dyn Fn(&str, &str) -> Result<String>) -> Result<Option<String>> {
    let own = sum_of(program)?;
    let files = all.iter().filter_map(|(c, r)| asset(t, r, &c.version).and_then(|a| Some((c, sha256(a)?, own_address(t, a)?))));
    let mut failed = Some("They have no file with a checksum for this computer.".to_owned());
    for (n, (c, digest, url)) in files.take(CLOSELY).enumerate() {
        if n == 0 {
            failed = None;
        }
        match if t.member.is_empty() { Ok(digest.to_owned()) } else { inside(url, digest) } {
            Ok(sum) if sum == own => return Ok(Some(c.version.clone())),
            Ok(_) => {}
            Err(e) => failed = Some(e),
        }
    }
    failed.map_or(Ok(None), Err)
}

/// For a maker who only offers one file, always the newest: compared by its content, because nothing names its version.
fn compared(mut item: Item, url: &str) -> Item {
    let path = item.path.clone().unwrap_or_default();
    let fetch = |head: &Head| {
        let find = || downloaded(url, &|file, _| sum_of(file));
        if head.mark.is_empty() { find() } else { once(&format!("{url} {} {}", head.mark, head.day.as_deref().unwrap_or("")), &find) }
    };
    let own_day = std::fs::metadata(&path).ok().and_then(|m| m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64);
    match head(url).and_then(|h| Ok((is_same(&path, &h, &fetch)?, h.day))) {
        Ok((true, _)) => item.candidates = item.installed.iter().map(|v| Candidate { version: v.clone(), channel: Channel::Stable, published: None }).collect(),
        Ok((false, day)) => {
            let (file, words) = other_file(day.as_deref(), own_day);
            item.meta.extend([(OTHER_FILE.to_owned(), file), (OTHER_WORDS.to_owned(), words.to_owned())]);
        }
        Err(e) => drop(item.meta.insert("problem".into(), e)),
    }
    item
}

/// What the other file is called, and what can be said about it: only a later day than the installed file's shows that it is newer.
fn other_file(day: Option<&str>, own: Option<i64>) -> (String, &'static str) {
    let newer = day.and_then(parse_time).zip(own).is_some_and(|(theirs, own)| theirs > own);
    let file = day.and_then(|d| d.get(..10)).map_or("another file".into(), |d| format!("file of {d}"));
    (file, if newer { "Its maker offers a newer file." } else { "Its maker offers a different file than yours. Whether it is newer is not known." })
}

/// Its maker's file has no checksum to trust, so the owner takes it.
fn by_hand(item: &mut Item, file: String) {
    item.reasons.push(format!("{} {}", item.meta.get(OTHER_WORDS).map_or("", String::as_str), item.meta.get("by_hand").map_or("Take it from its page by hand.", String::as_str)));
    item.target = Some(Candidate { version: file, channel: Channel::Stable, published: None });
    (item.status, item.advice, item.stage) = (Status::Available, Advice::YourCall, Stage::Decide);
}

/// In `Item::meta`: the maker offers another file than the installed one.
const OTHER_FILE: &str = "other_file";
/// In `Item::meta`: what is known about that file, in a sentence.
const OTHER_WORDS: &str = "other_words";

fn is_same(file: &Path, head: &Head, fetch: &dyn Fn(&Head) -> Result<String>) -> Result<bool> {
    let size = std::fs::metadata(file).map_err(|_| "The installed file could not be read.")?.len();
    if head.size.is_some_and(|s| s != size) {
        return Ok(false);
    }
    Ok(sum_of(file)? == fetch(head)?)
}

/// Releases as (candidate, release data), newest first.
fn releases(from: &Lists) -> Result<Vec<(Candidate, Value)>> {
    let ask = |what: &str| from.ask(what);
    let list = parse_releases(ask("?per_page=40")?.as_array().map_or(&[], Vec::as_slice));
    // Projects with many automatic builds hide their real releases far down the list.
    if list.iter().any(|(c, _)| c.channel == Channel::Stable) {
        return Ok(list);
    }
    // Some projects have no stable release at all. Then the test versions are all there is.
    match ask("/latest") {
        Ok(latest) => Ok(parse_releases(&[latest]).into_iter().chain(list).collect()),
        Err(e) if list.is_empty() => Err(e),
        Err(_) => Ok(list),
    }
}

/// Since when these files are there for everybody. A maker can put another file into an old release or give one another name, and can upload
/// long before publishing, so the latest of all these days counts. `None` when one of them is not known.
fn out_since<'a>(release: &'a Value, files: impl IntoIterator<Item = &'a Value>) -> Option<i64> {
    let days = files.into_iter().flat_map(|f| [&f["created_at"], &f["updated_at"]]).chain([&release["published_at"]]);
    days.map(|d| d.as_str().and_then(parse_time)).collect::<Option<Vec<_>>>()?.into_iter().max()
}

fn parse_releases(doc: &[Value]) -> Vec<(Candidate, Value)> {
    let mut list: Vec<(Candidate, Value)> = doc
        .iter()
        .filter(|r| r["draft"] == false)
        .filter_map(|r| {
            let version = r["tag_name"].as_str()?.trim_start_matches('v').to_owned();
            let named = channel_of(&version);
            let channel = if r["prerelease"] == true { named.max(Channel::Rc) } else { named };
            is_version(&version).then(|| (Candidate { version, channel, published: out_since(r, r["assets"].as_array().into_iter().flatten()) }, r.clone()))
        })
        .collect();
    list.sort_by(|a, b| compare(&b.0.version, &a.0.version));
    list
}

pub fn plan(item: &Item, action: Action, target: Option<&Candidate>) -> Result<Plan> {
    let t = load().tool.iter().find(|t| t.id == key(item)).ok_or("This tool is no longer in the catalog.")?;
    let own: Vec<PathBuf> = t.claims.iter().map(|c| expand(c)).collect();
    let files = with_targets(t.files.iter().map(|f| expand(f)).filter(|p| p.symlink_metadata().is_ok()).collect(), &own)?;
    let mut steps = if files.is_empty() { vec![] } else { vec![Step::Backup { paths: files.clone() }] };
    match action {
        Action::Backup => return Ok(new_plan(item, action, None, steps)),
        Action::Uninstall => {
            // What a link points to may be shared with other programs, so it only goes when it is in the tool's own folders.
            // Everything in those (`claims`) counts as the tool's; it is in the copy made by the step before.
            let listed: Vec<PathBuf> = t.files.iter().map(|f| expand(f)).collect();
            steps.push(Step::Remove { paths: files.into_iter().filter(|f| listed.contains(f) || own.iter().any(|o| f.starts_with(o))).collect() });
            let mut p = new_plan(item, action, None, steps);
            p.undo = "The program is copied first, so it can be put back. Your settings are not deleted.".into();
            p.busy = busy_paths(t);
            return Ok(p);
        }
        Action::Update | Action::Rollback => {}
        _ => return Err("Not possible for this tool.".into()),
    }
    let v = want(target)?;
    let path = expand(&t.path).display().to_string();
    if !t.asset.is_empty() {
        let release = with_files(t)?.into_iter().find(|(c, _)| c.version == v).ok_or("That version is no longer offered.")?.1;
        steps.extend(download(t, &release, v, item.sum(v))?);
    } else if action == Action::Update || names_version(t) {
        if !names_version(t) {
            steps.push(still_newest(item, v));
        }
        steps.push(Step::Run { argv: t.update.iter().map(|a| a.replace("{path}", &path).replace("{v}", v)).collect(), cwd: None });
    } else {
        return Err("Only a copy saved on this computer can be put back for this tool.".into());
    }
    let mut p = new_plan(item, action, Some(v.into()), steps);
    p.busy = if t.live { vec![] } else { busy_paths(t) };
    p.check = version_check(t, Some(v));
    if action == Action::Update {
        p.before = item.installed.as_deref().and_then(|i| version_check(t, Some(i)));
    }
    Ok(p)
}

/// The file of one release for this computer.
fn asset<'a>(t: &Tool, release: &'a Value, v: &str) -> Option<&'a Value> {
    release["assets"].as_array()?.iter().find(|a| a["name"] == t.asset.replace("{v}", v).as_str())
}

fn sha256(asset: &Value) -> Option<&str> {
    asset["digest"].as_str()?.strip_prefix("sha256:")
}

/// `SUMS` of a tool.
fn sums(t: &Tool, all: &[(Candidate, Value)]) -> String {
    all.iter().filter_map(|(c, release)| Some(format!("{}\t{}", c.version, sha256(asset(t, release, &c.version)?)?))).collect::<Vec<_>>().join("\n")
}

/// Its address, if it is where this maker's files are.
fn own_address<'a>(t: &Tool, asset: &'a Value) -> Option<&'a str> {
    let place = match t.feed.strip_prefix("text:") {
        Some(url) => url.rsplit_once('/')?.0.to_owned() + "/",
        None => Lists::of(&t.feed)?.files(),
    };
    // These servers take small and capital letters in names for the same, and answer with their own spelling.
    asset["browser_download_url"].as_str().filter(|u| u.get(..place.len()).is_some_and(|p| p.eq_ignore_ascii_case(&place)) && !u.contains("/../"))
}

/// The file of one release, only with its checksum, and only if that is still the `seen` one: the maker can put another file in its place.
fn download(t: &Tool, release: &Value, v: &str, seen: Option<&str>) -> Result<Vec<Step>> {
    let asset = asset(t, release, v).ok_or("That version has no download for this computer.")?;
    let name = asset["name"].as_str().and_then(|n| n.rsplit('/').next()).unwrap_or("download").to_owned();
    let url = own_address(t, asset);
    let sha = sha256(asset).ok_or("That download has no checksum, so it cannot be trusted.")?;
    if seen != Some(sha) {
        return Err("Its maker put another file in the place of this download. Check for updates again first.".into());
    }
    let mut steps = vec![Step::Fetch { url: url.ok_or("The download address looks wrong.")?.into(), sha256: sha.into(), file: name.clone() }];
    let from = if t.member.is_empty() {
        name
    } else {
        steps.push(Step::Unpack { file: name });
        format!("unpacked/{}", t.member)
    };
    let to = expand(if t.into.is_empty() { &t.path } else { &t.into }.replace("{v}", v).as_str());
    steps.push(Step::Swap { from: from.clone(), to: to.clone() });
    // It cannot be asked for its version, so its file has to be the checked one, byte for byte.
    if version_check(t, None).is_none() {
        steps.push(Step::Run { argv: vec!["cmp".into(), "--".into(), format!("{{work}}/{from}"), to.display().to_string()], cwd: None });
    }
    // Every version has a file of its own, and the program is a link to one of them.
    if t.into.contains("{v}") {
        steps.push(Step::Run { argv: vec!["ln".into(), "-s".into(), "--".into(), beside(&expand(&t.path), &to).display().to_string(), "{work}/link".into()], cwd: None });
        steps.push(Step::Swap { from: "link".into(), to: expand(&t.path) });
    }
    Ok(steps)
}

/// How the link names `to`, as makers' installers do: from its own folder if both are in neighbouring ones.
fn beside(link: &Path, to: &Path) -> PathBuf {
    let above = |p: &Path| p.parent().and_then(Path::parent).map(Path::to_owned);
    match above(to).filter(|a| above(link).as_ref() == Some(a)).and_then(|a| to.strip_prefix(a).ok().map(Path::to_owned)) {
        Some(rest) => Path::new("..").join(rest),
        None => to.to_owned(),
    }
}

/// A link alone is no copy, so the program it points to comes along, first. `own` are the tool's own folders.
fn with_targets(files: Vec<PathBuf>, own: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut all: Vec<PathBuf> = files
        .iter()
        .filter(|f| f.is_symlink())
        .filter_map(|f| std::fs::canonicalize(f).ok())
        .filter(|real| real.starts_with(home()) && !files.iter().any(|f| !f.is_symlink() && real.starts_with(f)))
        .collect();
    all.sort();
    all.dedup();
    if let Some(shared) = all.iter().find(|p| p.is_dir() && !own.iter().any(|o| p.starts_with(o))) {
        return Err(format!("It leads to a folder that other programs may use too ({}), so this app leaves it alone.", shared.display()));
    }
    all.extend(files);
    Ok(all)
}

/// Without `v` the program only has to answer.
fn version_check(t: &Tool, v: Option<&str>) -> Option<Check> {
    if t.version == ["asar"] || t.version == ["none"] {
        return None;
    }
    if t.version == ["appimage"] {
        let me = std::env::current_exe().ok()?.display().to_string();
        return Some(Check { argv: vec![me, "appimage-version".into(), expand(&t.path).display().to_string()], contains: v.map(Into::into), exit: 0 });
    }
    let mut argv = vec![expand(&t.path).display().to_string()];
    argv.extend(if t.version.is_empty() { vec!["--version".into()] } else { t.version.clone() });
    Some(Check { argv, contains: v.map(Into::into), exit: t.exit })
}

fn tool(id: &str) -> Option<&'static Tool> {
    load().tool.iter().find(|t| id.strip_prefix("tool:") == Some(&t.id))
}

/// The check that proves an earlier version is back. A program that cannot say its version must at least be there.
pub fn check_for(id: &str, v: Option<&str>) -> Option<Check> {
    let t = tool(id)?;
    let path = expand(&t.path).display().to_string();
    version_check(t, v).or_else(|| Some(Check { argv: vec!["test".into(), "-f".into(), path.clone(), "-a".into(), "-x".into(), path], ..Check::default() }))
}

/// What a tool consists of according to the catalog, but `saved` does not have.
pub fn missing(id: &str, saved: &[PathBuf]) -> Vec<PathBuf> {
    let files = tool(id).map_or(&[][..], |t| &t.files);
    files.iter().map(|f| expand(f)).filter(|f| !saved.contains(f)).collect()
}

/// A copy without the program itself is nothing to go back to.
pub fn has_program(id: &str, copy: &std::path::Path) -> bool {
    let Some(t) = tool(id) else { return true };
    let program = expand(&t.path);
    let inside = |(name, place): (String, PathBuf)| program.strip_prefix(&place).is_ok_and(|rest| copy.join(name).components().chain(rest.components()).collect::<PathBuf>().symlink_metadata().is_ok_and(|m| !m.is_dir()));
    crate::engine::saved_files(copy).is_ok_and(|files| files.into_iter().any(inside))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_link_brings_its_program() {
        let dir = tempfile::tempdir_in(home()).unwrap();
        let (program, link) = (dir.path().join("2.1.0"), dir.path().join("tool"));
        std::fs::write(&program, "x").unwrap();
        std::os::unix::fs::symlink(&program, &link).unwrap();
        assert_eq!(with_targets(vec![link.clone()], &[]).unwrap(), [program.clone(), link.clone()]);
        assert_eq!(with_targets(vec![program.clone(), link.clone()], &[]).unwrap(), [program, link]);
        // A shared folder is never copied, replaced or removed as if it were the tool's.
        let (shared, bin) = (dir.path().join("shared"), dir.path().join("bin"));
        std::fs::create_dir(&shared).unwrap();
        std::os::unix::fs::symlink(&shared, &bin).unwrap();
        assert!(with_targets(vec![bin.clone()], &[]).is_err());
        assert_eq!(with_targets(vec![bin.clone()], std::slice::from_ref(&shared)).unwrap(), [shared, bin]);
    }

    #[test]
    fn an_exchanged_file_makes_a_release_young_again() {
        let file = |name: &str, created: &str, updated: &str| serde_json::json!({"name": name, "created_at": created, "updated_at": updated});
        let (old, new) = ("2026-12-01T10:00:00Z", "2026-12-20T10:00:00Z");
        let release = |published: &str, files: &[Value]| serde_json::json!({"tag_name": "v1.2.0", "draft": false, "prerelease": false, "published_at": published, "created_at": old, "assets": files});
        let t = Tool { asset: "own".into(), ..Tool::default() };
        // What the release as a whole says, and the one file this computer takes.
        let since = |published: &str, files: &[Value]| {
            let r = release(published, files);
            [parse_releases(std::slice::from_ref(&r))[0].0.published, asset(&t, &r, "1.2.0").and_then(|a| out_since(&r, [a]))].map(|p| if p == parse_time(old) { "old" } else if p == parse_time(new) { "new" } else { "unknown" })
        };
        assert_eq!(since(old, &[file("own", old, old), file("other", old, old)]), ["old", "old"]);
        assert_eq!(since(old, &[file("own", new, new), file("other", old, old)]), ["new", "new"]);
        // Only the file of another computer. Whoever does not know which file will be taken has to wait.
        assert_eq!(since(old, &[file("own", old, old), file("other", new, new)]), ["new", "old"]);
        // It lay there under another name, or in a release nobody could see yet.
        assert_eq!(since(old, &[file("own", old, new)]), ["new", "new"]);
        assert_eq!(since(new, &[file("own", old, old)]), ["new", "new"]);
        assert_eq!(since(old, &[file("own", "", old)]), ["unknown", "unknown"]);
        assert_eq!(since(old, &[]), ["old", "unknown"]);
    }

    #[test]
    fn built_in_catalog_is_complete() {
        let c = load();
        let mut ids: Vec<&str> = c.tool.iter().map(|t| t.id.as_str()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), c.tool.len());
        for t in &c.tool {
            assert!(!t.name.is_empty() && t.feed.contains(':') || t.feed == "claude", "{}", t.id);
            // A download comes with its list of releases, or with a version and a checksum file at the same place.
            let own = json!({"browser_download_url": Lists::of(&t.feed).map_or(t.asset.clone(), |l| l.files() + &t.asset)});
            assert!(t.asset.is_empty() || own_address(t, &own).is_some(), "{}", t.id);
            assert!(!t.into.contains("{v}") || t.member.is_empty() && t.asset.contains("{v}"), "{}", t.id);
            assert!(t.package.is_empty() || t.package.split_once(':').is_some_and(|(kind, name)| ["npm", "PyPI"].contains(&kind) && !name.is_empty()), "{}", t.id);
            // It is only looked at when `path` is there, so then there is something to copy.
            assert!(t.update.is_empty() && t.asset.is_empty() || t.files.iter().any(|f| expand(&t.path).starts_with(expand(f))), "{} updates without a backup", t.id);
            assert!(t.breaking.iter().all(|b| b.split_once('|').is_some_and(|(v, _)| is_version(v))), "{}", t.id);
        }
    }

    #[test]
    fn a_checksum_is_read_from_the_makers_own_list() {
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        let list = format!("{a}  x.tar.gz\n{b} *y.tar.gz\nnothing here\n");
        assert_eq!((sum_in(&list, "x.tar.gz", false), sum_in(&list, "y.tar.gz", false), sum_in(&list, "z", false)), (Some(a.clone()), Some(b.clone()), None));
        assert_eq!((sum_in(&a, "x", true), sum_in(&a, "x", false), sum_in(&format!("{a} x\n{b} x"), "x", false), sum_in(&"g".repeat(64), "x", true)), (Some(a.clone()), None, None, None));
        // The one for the file alone is better than the one for all.
        let mut release = json!({"assets": [{"name": "x", "digest": null}, {"name": "SHA256SUMS", "browser_download_url": "all"}, {"name": "x.sha256", "browser_download_url": "one"}]});
        add_sum(&mut release, "x", &|url| Ok(if url == "one" { a.clone() } else { format!("{b} x") }));
        assert_eq!(sha256(&release["assets"][0]), Some(a.as_str()));
        let mut release = json!({"assets": [{"name": "x"}, {"name": "sha256sums.txt", "browser_download_url": "all"}]});
        add_sum(&mut release, "x", &|_| Err("gone".into()));
        assert_eq!(sha256(&release["assets"][0]), None);
    }

    #[test]
    fn other_servers_speak_the_same_words() {
        let gitlab = json!([{"tag_name": "v1.2.0", "released_at": "2026-12-01T10:00:00Z", "upcoming_release": false, "description": "Better", "_links": {"self": "https://gitlab.com/g/p/-/releases/v1.2.0"},
            "assets": {"links": [{"name": "x", "url": "https://elsewhere.org/x", "direct_asset_url": "https://gitlab.com/g/p/-/releases/v1.2.0/downloads/x"}]}},
            {"tag_name": "v1.3.0", "released_at": "2027-12-01T10:00:00Z", "upcoming_release": true, "assets": {"links": []}}, {"tag_name": "v1.1.0", "released_at": "2026-11-01T10:00:00Z", "assets": {"links": []}}]);
        let list = parse_releases(&gitlab.as_array().unwrap().iter().map(from_gitlab).collect::<Vec<_>>());
        // Not the one that is only announced. Nobody says since when a linked file is what it is.
        assert_eq!(list.iter().map(|(c, _)| (c.version.as_str(), c.published)).collect::<Vec<_>>(), [("1.2.0", None), ("1.1.0", parse_time("2026-11-01T10:00:00Z"))]);
        assert_eq!((list[0].1["body"].as_str(), list[0].1["html_url"].as_str()), (Some("Better"), Some("https://gitlab.com/g/p/-/releases/v1.2.0")));
        let t = Tool { feed: "gitlab:gitlab.com/g/p".into(), asset: "x".into(), ..Tool::default() };
        assert!(own_address(&t, asset(&t, &list[0].1, "1.2.0").unwrap()).is_some());
        let codeberg = json!({"tag_name": "v2.0.0", "draft": false, "prerelease": true, "published_at": "2026-12-01T10:00:00Z", "assets": [{"name": "x", "created_at": "2026-12-05T10:00:00Z", "browser_download_url": "https://codeberg.org/o/r/releases/download/v2.0.0/x"}]});
        // Its file could have had another name until a minute ago, and nothing there would tell.
        let list = parse_releases(&[codeberg]);
        assert_eq!((list[0].0.published, list[0].0.channel), (None, Channel::Rc));
        let t = Tool { feed: "forgejo:codeberg.org/o/r".into(), ..t };
        assert!(own_address(&t, asset(&t, &list[0].1, "2.0.0").unwrap()).is_some());
        for bad in ["https://codeberg.org/o/other/releases/download/x", "http://codeberg.org/o/r/releases/download/x", "https://codeberg.org/o/r/releases/download/../../../x/y"] {
            assert_eq!(own_address(&t, &json!({"browser_download_url": bad})), None, "{bad}");
        }
        // Without a checksum the app installs nothing.
        assert!(download(&t, &list[0].1, "2.0.0", None).unwrap_err().contains("no checksum"));
        assert_eq!((Lists::of("gitlab:x"), Lists::of("npm:x"), Lists::of("claude")), (None, None, None));
    }

    #[test]
    fn a_maker_with_one_file_is_compared_by_content() {
        let answer = "HTTP/2 302 \r\nlocation: x\r\nlast-modified: Mon, 01 Jan 2024 00:00:00 GMT\r\n\r\nHTTP/2 200 \r\nContent-Length: 3\r\nLast-Modified: Sat, 12 Dec 2026 07:13:32 GMT\r\nETag: \"74f\"\r\n\r\n";
        let head = head_in(answer);
        assert_eq!(head, Head { size: Some(3), day: Some("2026-12-12T07:13:32Z".into()), mark: "\"74f\"".into() });
        assert_eq!(head_in("HTTP/2 200\r\nlast-modified: soon\r\n\r\n"), Head::default());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("x");
        std::fs::write(&file, "one").unwrap();
        let sum = sum_of(&file).unwrap();
        let never = |_: &Head| -> Result<String> { panic!("downloaded without need") };
        assert_eq!(is_same(&file, &Head { size: Some(4), ..Head::default() }, &never), Ok(false));
        assert_eq!(is_same(&file, &head, &|_| Ok(sum.clone())), Ok(true));
        assert_eq!(is_same(&file, &head, &|_| Ok("0".repeat(64))), Ok(false));
        assert!(is_same(&file, &head, &|_| Err("offline".into())).is_err());
        let mut item = new_item("tool", "x", "X");
        item.meta.insert("by_hand".into(), "Type: x update".into());
        let own = parse_time("2026-12-12T07:13:32Z");
        let (name, words) = other_file(head.day.as_deref(), own.map(|d| d - 1));
        item.meta.insert(OTHER_WORDS.into(), words.into());
        by_hand(&mut item, name);
        assert_eq!((&item.status, item.advice, item.reasons[0].as_str()), (&Status::Available, Advice::YourCall, "Its maker offers a newer file. Type: x update"));
        assert_eq!(item.target.unwrap().version, "file of 2026-12-12");
        for (day, own) in [(head.day.as_deref(), own), (head.day.as_deref(), None), (None, own)] {
            assert!(other_file(day, own).1.starts_with("Its maker offers a different file"), "{day:?} {own:?}");
        }
    }

    #[test]
    fn a_program_without_a_version_is_compared_after_installing() {
        let release = json!({"assets": [{"name": "x.tar.gz", "digest": "sha256:abc", "browser_download_url": "https://github.com/o/r/releases/download/v2.0/x.tar.gz"}]});
        let silent = Tool { feed: "github:o/r".into(), path: "/p/x".into(), version: vec!["none".into()], asset: "x.tar.gz".into(), member: "in/x".into(), ..Tool::default() };
        let steps = |t: &Tool| download(t, &release, "2.0", Some("abc")).unwrap();
        let compare = Step::Run { argv: strings(&["cmp", "--", "{work}/unpacked/in/x", "/p/x"]), cwd: None };
        assert_eq!(steps(&silent).last(), Some(&compare));
        // The others say their version, and that is looked at.
        assert!(!steps(&Tool { version: vec![], ..silent }).contains(&compare));
    }

    #[test]
    fn a_program_is_known_by_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("x");
        std::fs::write(&program, "two").unwrap();
        let own = sum_of(&program).unwrap();
        let release = |v: &str, digest: &str| (Candidate { version: v.into(), channel: Channel::Stable, published: None }, json!({"assets": [{"name": "x", "digest": format!("sha256:{digest}"), "browser_download_url": format!("https://github.com/o/r/releases/download/v{v}/x")}]}));
        let all = [release("3.0.0", "ccc"), release("2.0.0", "bbb"), release("1.0.0", &own)];
        let t = Tool { feed: "github:o/r".into(), asset: "x".into(), member: "x".into(), ..Tool::default() };
        let inside = |_: &str, digest: &str| if digest == "bbb" { Ok(own.clone()) } else { Err("offline".into()) };
        assert_eq!(by_file(&t, &program, &all, &inside).unwrap().as_deref(), Some("2.0.0"));
        // One that could not be looked at is not another file.
        assert_eq!(by_file(&t, &program, &all[..1], &inside), Err("offline".into()));
        assert_eq!(by_file(&t, &program, &all[..1], &|_, _| Ok("0".repeat(64))), Ok(None));
        assert!(by_file(&t, &program, &[], &inside).is_err());
        // The server spells the name its own way.
        assert_eq!(by_file(&Tool { feed: "github:O/R".into(), ..t.clone() }, &program, &all, &inside).unwrap().as_deref(), Some("2.0.0"));
        // Not in an archive: the checksum of the release is that of the program.
        assert_eq!(by_file(&Tool { member: String::new(), ..t }, &program, &all, &|_, _| panic!()).unwrap().as_deref(), Some("1.0.0"));
    }

    #[test]
    fn a_link_moves_to_the_new_file() {
        let t = load().tool.iter().find(|t| t.id == "grok").unwrap();
        let url = t.asset.replace("{v}", "9.8.7");
        let release = json!({"assets": [{"name": url, "browser_download_url": url, "digest": "sha256:abc"}]});
        let steps = download(t, &release, "9.8.7", Some("abc")).unwrap();
        let name = "agent-host-9.8.7-linux-x86_64";
        assert_eq!(steps, [
            Step::Fetch { url: format!("https://x.ai/cli/unified/{name}"), sha256: "abc".into(), file: name.into() },
            Step::Swap { from: name.into(), to: expand(&format!("~/.grok/downloads/{name}")) },
            Step::Run { argv: strings(&["ln", "-s", "--", &format!("../downloads/{name}"), "{work}/link"]), cwd: None },
            Step::Swap { from: "link".into(), to: expand("~/.grok/bin/agent-host") },
        ]);
        assert_eq!(beside(Path::new("/a/b/x"), Path::new("/c/d/y")), Path::new("/c/d/y"));
    }

    #[test]
    fn the_catalog_names_no_projects() {
        let shipped: Catalog = toml::from_str(include_str!("../../catalog/tools.toml")).unwrap();
        assert!(shipped.project.is_empty());
    }

    #[test]
    fn what_can_only_take_the_newest_is_compared_and_copied_first() {
        const V: &str = "9.8.7";
        let target = Candidate { version: V.into(), channel: Channel::Stable, published: None };
        // As a check for updates makes it on a good day.
        let waiting = |t: &Tool| Item { status: Status::Available, advice: Advice::Update, target: Some(target.clone()), ..described(t) };
        let mut held = vec![];
        for t in load().tool.iter().filter(|t| !t.update.is_empty() || !t.asset.is_empty()) {
            if policy::rules_allow(&waiting(t), &[]).is_err() {
                held.push(t.id.as_str());
            } else if t.asset.is_empty() {
                let p = plan(&waiting(t), Action::Update, Some(&target)).unwrap();
                let named = p.steps.iter().any(|s| matches!(s, Step::Run { argv, .. } if argv.iter().any(|a| a == V)));
                let compared = p.steps.windows(2).any(|s| matches!(s, [Step::Newest { version, .. }, Step::Run { .. }] if version == V)) && p.check.is_some_and(|c| c.contains.as_deref() == Some(V)) && !t.files.is_empty();
                assert!(named || compared, "{}: {:?}", t.id, p.steps);
            } else {
                let name = t.asset.replace("{v}", V);
                let release = |digest: Value| serde_json::json!({"assets": [{"name": name, "digest": digest, "browser_download_url": Lists::of(&t.feed).map_or(name.clone(), |l| format!("{}v{V}/{name}", l.files()))}]});
                let get = |digest: Value, seen: Option<&str>| download(t, &release(digest), V, seen);
                assert!(matches!(&get("sha256:abc".into(), Some("abc")).unwrap()[0], Step::Fetch { sha256, .. } if sha256 == "abc"), "{}", t.id);
                assert!(get(Value::Null, None).is_err() && get("sha256:new".into(), Some("abc")).is_err() && get("sha256:new".into(), None).is_err(), "{}", t.id);
                // An opinion is about this one file.
                let looked = |digest: &str| Item { meta: [(SUMS.into(), sums(t, &[(target.clone(), release(digest.into()))]))].into(), ..waiting(t) };
                assert_eq!(looked("sha256:abc").sum(V), Some("abc"));
                assert_ne!(looked("sha256:abc").change(), looked("sha256:new").change());
            }
        }
        for newest_only in ["agy", "qoder", "hermes", "pi"] {
            assert!(!held.contains(&newest_only), "{newest_only}");
        }
        // Without a copy or a version that can be checked afterwards it is held back, also when it claims to name its version.
        let claims = Tool { id: "x".into(), exact: true, update: strings(&["{path}", "update"]), ..Tool::default() };
        assert!(policy::rules_allow(&waiting(&claims), &[]).unwrap_err().contains("newest version"));
        let copied = Tool { files: vec!["~/x".into()], ..claims.clone() };
        assert_eq!(policy::rules_allow(&waiting(&copied), &[]), Ok(()));
        assert!(policy::rules_allow(&waiting(&Tool { version: strings(&["none"]), ..copied }), &[]).unwrap_err().contains("newest version"));
        assert_eq!(policy::rules_allow(&waiting(&Tool { update: strings(&["{path}", "{v}"]), ..claims }), &[]), Ok(()));
    }
}
