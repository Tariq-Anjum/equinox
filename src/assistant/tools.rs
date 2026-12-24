//! The AI tools on this computer: which models they offer, and one closed-off question at a time.
use super::{notes::clean, wait_for_turn};
use crate::engine::state_dir;
use crate::model::*;
use crate::util::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Key, name, and where the program is below the home folder. Each model family has its own tool (local-policy/MODEL_HARNESS_ROUTING.md).
const TOOLS: [(&str, &str, &str); 6] = [
    ("claude", "Claude Code", ".local/bin/claude"),
    ("codex", "Codex", ".local/bin/codex"),
    ("opencode", "OpenCode", ".opencode/bin/opencode"),
    ("pi", "Pi", ".pi/agent/bin/pi"),
    ("omp", "omp", ".local/bin/omp"),
    ("agy", "Antigravity", ".local/bin/agy"),
];
const ANSWER_SECONDS: u64 = 240;
const LIST_SECONDS: u64 = 40;
/// More than this is a fault, not an answer. Codex's own list is close to 1 MB.
const OUTPUT_LIMIT: usize = 8_000_000;
/// Linux takes at most 128 KB as one argument, and Antigravity gets the question as one.
pub(super) const PROMPT_LIMIT: usize = 120_000;

/// Everything Codex could act with. Unknown names would be an error, so only those it knows are passed on.
const CODEX_OFF: &str = "shell_tool unified_exec apps plugins hooks multi_agent multi_agent_v2 browser_use browser_use_external computer_use image_generation \
    view_image in_app_browser tool_suggest goals sleep_tool code_mode_host model_catalog_lookup model_catalog_in_context workspace_dependencies plugin_sharing \
    remote_plugin skill_mcp_dependency_install";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Model {
    /// What `Choice::model` holds.
    pub id: String,
    pub name: String,
    /// Empty when there is nothing to choose.
    pub efforts: Vec<String>,
}

/// The models of one installed tool.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listed {
    pub tool: String,
    pub name: String,
    /// Empty: not signed in, or never read successfully. Do not offer the tool then.
    pub models: Vec<Model>,
    /// Why the last refresh failed. The models are then the last good ones.
    pub problem: Option<String>,
}

pub fn tool_name(key: &str) -> &str {
    TOOLS.iter().find(|t| t.0 == key).map_or(key, |t| t.1)
}

fn program(key: &str) -> Option<PathBuf> {
    let place = TOOLS.iter().find(|t| t.0 == key)?.2;
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::iter::once(home().join(place)).chain(std::env::split_paths(&path).map(|d| d.join(key))).find_map(|p| fs::canonicalize(p).ok().filter(|p| p.is_file()))
}

// ---- lists ----------------------------------------------------------------

/// The saved lists. With `refresh` every tool is asked first, all at the same time; `on` gets each one as it arrives. Uses no model.
pub fn lists(refresh: bool, on: &(dyn Fn(&Listed) + Sync)) -> Vec<Listed> {
    let file = state_dir().join("assistant/models.json");
    let saved: Vec<Listed> = fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    if !refresh {
        return saved;
    }
    let mut fresh: Vec<Listed> = std::thread::scope(|s| {
        let jobs: Vec<_> = TOOLS
            .iter()
            .filter_map(|(key, name, _)| Some((*key, *name, program(key)?)))
            .map(|(key, name, path)| {
                let last = saved.iter().find(|l| l.tool == key).map(|l| l.models.clone()).unwrap_or_default();
                s.spawn(move || {
                    let (models, problem) = match read_list(key, name, &path) {
                        Ok(m) => (m, None),
                        Err(why) => (last, Some(why)),
                    };
                    let l = Listed { tool: key.into(), name: name.into(), models, problem };
                    on(&l);
                    l
                })
            })
            .collect();
        jobs.into_iter().filter_map(|j| j.join().ok()).collect()
    });
    if let Err(e) = serde_json::to_string_pretty(&fresh).map_err(|e| e.to_string()).and_then(|t| write_atomic(&file, &t)) {
        fresh.iter_mut().for_each(|l| l.problem = l.problem.take().or(Some(e.clone())));
    }
    fresh
}

fn read_list(key: &str, name: &str, path: &Path) -> Result<Vec<Model>> {
    let args: &[&str] = match key {
        "claude" => &["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--safe-mode", "--no-session-persistence"],
        "codex" => &["debug", "models"],
        "pi" => &["--list-models"],
        "omp" => &["models", "--json"],
        _ => &["models"],
    };
    // Claude Code only answers this while its input stays open.
    let say = if key == "claude" { "{\"type\":\"control_request\",\"request_id\":\"1\",\"request\":{\"subtype\":\"initialize\"}}\n" } else { "" };
    let enough = |out: &[u8]| key == "claude" && out.ends_with(b"\n") && String::from_utf8_lossy(out).contains("\"control_response\"");
    let argv: Vec<String> = std::iter::once(path.display().to_string()).chain(strings(args)).collect();
    let got = exchange(name, &argv, if say.is_empty() { Stdio::null() } else { Stdio::piped() }, say, LIST_SECONDS, &AtomicBool::new(false), &enough)?;
    if !got.ok {
        return Err(format!("{name} could not give its list: {}", last_line(&got.err)));
    }
    let list = models(key, &got.out);
    if list.is_empty() { Err(format!("{name} offers no models. You may have to sign in there first.")) } else { Ok(list) }
}

/// Reads a tool's own list. Anything unexpected is left out.
fn models(key: &str, text: &str) -> Vec<Model> {
    let mut list = match key {
        "claude" => claude_models(text),
        "codex" => codex_models(text),
        "omp" => omp_models(text),
        "pi" => pi_models(text),
        "opencode" => text.lines().map(str::trim).filter(|l| l.starts_with("opencode/") || l.starts_with("opencode-go/")).map(|l| model(l, l, vec![])).collect(),
        _ => agy_models(text),
    };
    list.retain(|m| is_argument(&m.id) && m.efforts.iter().all(|e| is_argument(e)));
    list
}

fn model(id: &str, name: &str, efforts: Vec<String>) -> Model {
    Model { id: id.into(), name: clean(name, 80), efforts }
}

fn words(list: &Value) -> Vec<String> {
    entries(list).iter().filter_map(|e| Some(e.as_str()?.to_owned())).collect()
}

fn entries(list: &Value) -> &[Value] {
    list.as_array().map_or(&[], Vec::as_slice)
}

fn claude_models(text: &str) -> Vec<Model> {
    let answer = text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find(|v| v["type"] == "control_response").unwrap_or_default();
    entries(&answer["response"]["response"]["models"])
        .iter()
        // "default" is one of the others under a second name.
        .filter(|m| m["value"] != "default")
        .filter_map(|m| Some(model(m["value"].as_str()?, m["displayName"].as_str()?, words(&m["supportedEffortLevels"]))))
        .collect()
}

fn codex_models(text: &str) -> Vec<Model> {
    let all: Value = serde_json::from_str(text).unwrap_or_default();
    let efforts = |m: &Value| entries(&m["supported_reasoning_levels"]).iter().filter_map(|l| Some(l["effort"].as_str()?.to_owned())).collect();
    let shown = entries(&all["models"]).iter().filter(|m| m["visibility"] == "list");
    shown.filter_map(|m| Some(model(m["slug"].as_str()?, m["display_name"].as_str()?, efforts(m)))).collect()
}

fn omp_models(text: &str) -> Vec<Model> {
    let all: Value = serde_json::from_str(text).unwrap_or_default();
    let own = entries(&all["models"]).iter().filter(|m| m["provider"] == "nvidia" && m["kind"] == "chat");
    own.filter_map(|m| Some(model(m["selector"].as_str()?, m["name"].as_str()?, words(&m["thinking"])))).collect()
}

/// A table: provider, model, context, longest answer, thinking, images.
fn pi_models(text: &str) -> Vec<Model> {
    let rows = text.lines().map(|l| l.split_whitespace().collect::<Vec<_>>()).filter(|c| c.len() >= 5 && ["openrouter", "google"].contains(&c[0]));
    rows.map(|c| {
        let id = format!("{}/{}", c[0], c[1]);
        model(&id, &id, if c[4] == "yes" { strings(&["low", "medium", "high", "xhigh"]) } else { vec![] })
    })
    .collect()
}

/// One line per model and effort: "gemini-helium-high<TAB>Gemini Helium (High)".
fn agy_models(text: &str) -> Vec<Model> {
    const EFFORTS: [&str; 6] = ["none", "low", "medium", "high", "xhigh", "max"];
    let mut list: Vec<Model> = vec![];
    for (id, name) in text.lines().filter_map(|l| l.split_once('\t')) {
        let (base, effort) = id.rsplit_once('-').filter(|(_, e)| EFFORTS.contains(e)).unwrap_or((id, ""));
        let known = list.iter().position(|m| m.id == base).unwrap_or_else(|| {
            list.push(model(base, name.split(" (").next().unwrap_or(name), vec![]));
            list.len() - 1
        });
        if !effort.is_empty() {
            list[known].efforts.push(effort.into());
        }
    }
    list.iter_mut().for_each(|m| m.efforts.sort_by_key(|e| EFFORTS.iter().position(|o| o == e)));
    list
}

/// Names from lists and saved choices end up in command arguments.
fn is_argument(s: &str) -> bool {
    !s.is_empty() && s.len() <= 120 && !s.starts_with('-') && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.:/~@[]".contains(c))
}

// ---- one question ---------------------------------------------------------

pub(super) struct Reply {
    pub text: String,
    /// What it cost, when the tool says so.
    pub tokens: Option<u64>,
}

/// The only answer shape there is.
pub(super) fn shape() -> Value {
    json!({"type": "object", "additionalProperties": false, "required": ["answers"], "properties": {"answers": {"type": "array", "items": {
        "type": "object", "additionalProperties": false, "required": ["id", "verdict", "importance", "needs", "reason", "links"], "properties": {
            "id": {"type": "string"}, "verdict": {"type": "string", "enum": ["fine", "wait", "stop"]},
            "importance": {"type": "string", "enum": ["critical", "important", "normal", "none"]}, "needs": {"type": "array", "items": {"type": "string"}},
            "reason": {"type": "string"}, "links": {"type": "array", "items": {"type": "string"}}}}}}})
}

/// Folder for one question. It can hold copies of keys, so only this user may enter it, and it goes away with the question.
struct Work(PathBuf);

/// What their names start with; the number of the process that made it follows.
const WORK: &str = "update-all-ask-";

fn remove(dir: &Path) -> Result<()> {
    if fs::remove_dir_all(dir).is_ok() {
        return Ok(());
    }
    // A program may have made folders that cannot be entered.
    run_ok(&["chmod", "-R", "u+rwX", "--", &dir.display().to_string()], 20)?;
    fs::remove_dir_all(dir).map_err(|e| e.to_string())
}

/// Folders of processes that no longer exist, for example after the app was killed.
// shortcut: a number that another program got meanwhile keeps its folder until that one ends or the computer restarts.
fn remove_left_over(base: &Path) -> Result<()> {
    for e in fs::read_dir(base).map_err(|e| e.to_string())?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let owner = name.strip_prefix(WORK).and_then(|n| n.split('-').next()?.parse::<u32>().ok());
        if owner.is_some_and(|p| !Path::new("/proc").join(p.to_string()).exists()) {
            remove(&e.path()).map_err(|e| format!("A left-over copy of a sign-in could not be removed: {e}"))?;
        }
    }
    Ok(())
}

impl Work {
    fn new() -> Result<Work> {
        // In memory, so that no copy of a sign-in ever reaches the disk.
        let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|p| p.is_dir());
        let base = base.ok_or("This computer offers no private place in memory (XDG_RUNTIME_DIR), so no AI tool is asked.")?;
        remove_left_over(&base)?;
        let dir = base.join(format!("{WORK}{}-{}", std::process::id(), random()?));
        fs::DirBuilder::new().mode(0o700).create(&dir).map_err(|e| format!("Could not prepare the closed-off folder: {e}"))?;
        let work = Work(dir);
        fs::create_dir(work.home()).map_err(|e| e.to_string())?;
        Ok(work)
    }
    fn home(&self) -> PathBuf {
        self.0.join("home")
    }
    fn write(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        let to = self.0.join(path);
        fs::create_dir_all(to.parent().unwrap_or(&self.0)).map_err(|e| e.to_string())?;
        let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(to).map_err(|e| e.to_string())?;
        f.write_all(bytes).map_err(|e| e.to_string())
    }
    /// Copies a file from the real home folder to the same place in the throw-away one, if it is there.
    fn copy(&self, file: &str) -> Result<()> {
        match fs::read(home().join(file)) {
            Ok(bytes) => self.write(&Path::new("home").join(file), &bytes),
            Err(_) => Ok(()),
        }
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        if let Err(e) = remove(&self.0) {
            eprintln!("{} may hold copies of sign-ins and could not be removed: {e}", self.0.display());
        }
    }
}

/// Ends a helper program together with the question it serves.
struct Helper(Child);

impl Drop for Helper {
    fn drop(&mut self) {
        if let Err(e) = end(&mut self.0) {
            eprintln!("{e}");
        }
    }
}

/// 16 characters nobody can guess.
pub(super) fn random() -> Result<String> {
    let mut b = [0u8; 8];
    fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).map_err(|e| e.to_string())?;
    Ok(b.iter().map(|b| format!("{b:02x}")).collect())
}

/// The last thing a program said.
fn last_line(text: &str) -> String {
    clean(text.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("no message"), 200)
}

/// Asks one question in a closed-off place: no commands, no files of the owner, no password. `shaped` asks for `shape()`.
pub(super) fn ask(choice: &Choice, prompt: &str, shaped: bool, renewals: &Renewals, stop: &AtomicBool) -> Result<Reply> {
    super::allowed()?;
    let (key, name) = (choice.tool.as_str(), tool_name(&choice.tool));
    let path = program(key).ok_or(format!("{name} is not installed."))?;
    if !is_argument(&choice.model) || !(choice.effort.is_empty() || is_argument(&choice.effort)) {
        return Err(format!("The model chosen for {name} has an unusual name. Choose it again in Settings."));
    }
    if prompt.len() > PROMPT_LIMIT {
        return Err("The question is too long.".into());
    }
    renewals.renew(choice, &path, stop)?;
    let work = Work::new()?;
    let mut call = Call::new(&path);
    match key {
        "claude" => claude(&mut call, choice, shaped, &work)?,
        "codex" => codex(&mut call, choice, shaped, &work)?,
        "opencode" => opencode(&mut call, choice, &work)?,
        "pi" => pi(&mut call, choice, &work)?,
        "omp" => omp(&mut call, choice, shaped, &work)?,
        "agy" => agy(&mut call, choice, shaped, &work, prompt)?,
        _ => return Err(format!("{name} is not known to this app.")),
    }
    let _bus = if key == "agy" { Some(keyring_only(&work, &mut call)?) } else { None };
    // Antigravity has the question among its arguments already.
    call.ask(name, &work, if key == "agy" { "" } else { prompt }, stop).and_then(|got| reply(key, name, &got, shaped))
}

fn reply(key: &str, name: &str, got: &Got, shaped: bool) -> Result<Reply> {
    match read_reply(key, &got.out, shaped) {
        Ok(r) if got.ok && !r.text.trim().is_empty() => Ok(r),
        Err(why) if !why.is_empty() => Err(format!("{name} could not answer: {}", clean(&why, 200))),
        _ if !got.err.trim().is_empty() => Err(format!("{name} could not answer: {}", last_line(&got.err))),
        _ => Err(format!("{name} gave no answer.")),
    }
}

/// What one closed-off program sees and is told.
struct Call {
    /// Extra files and folders it can only read.
    places: Vec<PathBuf>,
    /// The one real folder it can change. Only `Renewals` sets it.
    own: Option<PathBuf>,
    env: Vec<(&'static str, String)>,
    extra: Vec<String>,
    command: Vec<String>,
}

impl Call {
    fn new(program: &Path) -> Call {
        // Programs in /usr are there anyway.
        let places = if program.starts_with("/usr") { vec![] } else { vec![program.to_path_buf()] };
        let env = vec![("HOME", home().display().to_string()), ("PATH", "/usr/bin".into()), ("LANG", "C.UTF-8".into()), ("NO_COLOR", "1".into()), ("TERM", "dumb".into())];
        let command = if program.extension().is_some_and(|e| e == "js") { strings(&["node", &program.display().to_string()]) } else { vec![program.display().to_string()] };
        Call { places, own: None, env, extra: vec![], command }
    }
    fn say(&mut self, args: &[&str]) {
        self.command.extend(strings(args));
    }
    fn see(&mut self, below_home: &str) {
        self.places.push(home().join(below_home));
    }
    fn ask(&self, name: &str, work: &Work, prompt: &str, stop: &AtomicBool) -> Result<Got> {
        work.write(Path::new("question"), prompt.as_bytes())?;
        let question = fs::File::open(work.0.join("question")).map_err(|e| e.to_string())?;
        let seconds = std::env::var("UPDATE_ALL_ANSWER_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(ANSWER_SECONDS);
        exchange(name, &self.argv(work), question.into(), "", seconds, stop, &|_| false)
    }
    fn argv(&self, work: &Work) -> Vec<String> {
        let (real, own) = (home().display().to_string(), work.home().display().to_string());
        let mut full = strings(&[
            "bwrap", "--unshare-all", "--share-net", "--die-with-parent", "--new-session", "--clearenv",
            "--ro-bind", "/usr", "/usr", "--ro-bind", "/etc", "/etc", "--symlink", "usr/bin", "/bin", "--symlink", "usr/bin", "/sbin",
            "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib", "/lib64", "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp",
            "--bind", &own, &real, "--ro-bind-try", "/run/systemd/resolve", "/run/systemd/resolve",
        ]);
        if let Some(folder) = &self.own {
            let p = folder.display().to_string();
            full.extend(strings(&["--bind", &p, &p]));
        }
        for place in &self.places {
            let p = place.display().to_string();
            full.extend(strings(&["--ro-bind-try", &p, &p]));
        }
        full.extend(self.extra.iter().cloned());
        for (k, v) in &self.env {
            full.extend(strings(&["--setenv", k, v]));
        }
        full.extend(strings(&["--chdir", "/tmp", "--"]));
        full.extend(self.command.iter().cloned());
        full
    }
}

fn read_json(below_home: &str) -> Value {
    fs::read_to_string(home().join(below_home)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Only these entries of a list of keys.
fn only(all: &Value, names: &[&str]) -> Value {
    names.iter().filter_map(|n| Some(((*n).to_owned(), all.get(*n)?.clone()))).collect::<serde_json::Map<_, _>>().into()
}

const CLAUDE_KEYS: &str = ".claude/.credentials.json";

const CODEX_KEYS: &str = ".codex/auth.json";
/// Claude Code (tried with 2.1.356 and a made-up sign-in without internet: with 4.8 minutes left it renews, with 5.3 not) and Codex
/// (`CHATGPT_ACCESS_TOKEN_REFRESH_WINDOW_MINUTES` in its source, 0.178.0) both renew when less than this is left. An answer takes at most four minutes.
const RENEW_SECONDS: i64 = 300;

/// When the sign-in of a tool that renews it itself ends. `None`: not one of those, not signed in, or it does not say.
fn sign_in_ends(key: &str) -> Option<i64> {
    match key {
        "claude" => read_json(CLAUDE_KEYS)["claudeAiOauth"]["expiresAt"].as_i64().map(|ms| ms / 1000),
        "codex" => {
            let keys = read_json(CODEX_KEYS);
            let inside = from_base64(keys["tokens"]["access_token"].as_str()?.split('.').nth(1)?)?;
            serde_json::from_slice::<Value>(&inside).ok()?["exp"].as_i64()
        }
        _ => None,
    }
}

/// The kind without padding that is safe in web addresses.
fn from_base64(text: &str) -> Option<Vec<u8>> {
    const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let (mut bytes, mut bits, mut count) = (vec![], 0u32, 0);
    for c in text.bytes() {
        bits = bits << 6 | LETTERS.iter().position(|l| *l == c)? as u32;
        count += 6;
        if count >= 8 {
            count -= 8;
            bytes.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    Some(bytes)
}

/// The renewals of one check, by tool, with what went wrong.
/// Only the tool itself can renew its sign-in, in its real folder. It does that with a question that holds nothing from outside; every
/// other question gets a copy that cannot be renewed.
#[derive(Default)]
pub(super) struct Renewals(Mutex<BTreeMap<String, String>>);

impl Renewals {
    fn renew(&self, choice: &Choice, path: &Path, stop: &AtomicBool) -> Result<()> {
        let mut tried = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let key = &choice.tool;
        let ends_within = |seconds: i64| sign_in_ends(key).is_some_and(|end| end <= now() + seconds);
        if ends_within(RENEW_SECONDS) && !tried.contains_key(key) {
            // Another file than the one for a look, which holds that one all the time.
            let turn = wait_for_turn("renewal-lock", stop, &|| {});
            // Another check, talk or window may have renewed it meanwhile.
            if ends_within(RENEW_SECONDS) {
                let asked = turn.and_then(|_turn| ask_in_real_folder(choice, path, stop));
                tried.insert(key.clone(), asked.err().unwrap_or(format!("{} could not renew its sign-in. Open it once and try again.", tool_name(key))));
            }
        }
        // One that still counts is good enough.
        match tried.get(key) {
            Some(why) if ends_within(0) => Err(why.clone()),
            _ => Ok(()),
        }
    }
}

fn ask_in_real_folder(choice: &Choice, path: &Path, stop: &AtomicBool) -> Result<Reply> {
    let (key, name) = (choice.tool.as_str(), tool_name(&choice.tool));
    let (work, mut call) = (Work::new()?, Call::new(path));
    if key == "claude" {
        claude_call(&mut call, "haiku", &work)?;
    } else {
        codex_call(&mut call, &Choice { effort: "low".into(), ..choice.clone() }, false, &work)?;
    }
    call.own = Some(home().join(if key == "claude" { ".claude" } else { ".codex" }));
    call.ask(name, &work, "Answer with the one word: ready", stop).and_then(|got| reply(key, name, &got, false))
}

fn claude_call(c: &mut Call, model: &str, work: &Work) -> Result<()> {
    // Never the real one: it is rewritten under a lock the closed-off program cannot see, and it names projects and other services.
    let known = only(&read_json(".claude.json"), &["hasCompletedOnboarding", "oauthAccount", "userID", "machineID"]);
    work.write(Path::new("home/.claude.json"), known.to_string().as_bytes())?;
    c.say(&["-p", "--model", model, "--tools", "", "--safe-mode", "--strict-mcp-config", "--no-session-persistence", "--output-format", "json"]);
    Ok(())
}

fn claude(c: &mut Call, choice: &Choice, shaped: bool, work: &Work) -> Result<()> {
    let mut keys = only(&read_json(CLAUDE_KEYS), &["claudeAiOauth"]);
    // Without this it cannot renew the copy, which would make the real one useless.
    if let Some(own) = keys["claudeAiOauth"].as_object_mut() {
        own.remove("refreshToken");
    }
    work.write(&Path::new("home").join(CLAUDE_KEYS), keys.to_string().as_bytes())?;
    claude_call(c, &choice.model, work)?;
    if !choice.effort.is_empty() {
        c.say(&["--effort", &choice.effort]);
    }
    if shaped {
        c.say(&["--json-schema", &shape().to_string()]);
    }
    Ok(())
}

fn codex(c: &mut Call, choice: &Choice, shaped: bool, work: &Work) -> Result<()> {
    // Without "last_refresh" Codex 0.178.0 says it is not logged in.
    let mut keys = only(&read_json(CODEX_KEYS), &["auth_mode", "OPENAI_API_KEY", "tokens", "last_refresh"]);
    // As with Claude Code, but Codex insists on the field.
    if let Some(own) = keys["tokens"].as_object_mut() {
        own.insert("refresh_token".into(), "".into());
    }
    work.write(&Path::new("home").join(CODEX_KEYS), keys.to_string().as_bytes())?;
    [".codex/installation_id", ".codex/models_cache.json"].iter().try_for_each(|f| work.copy(f))?;
    // Should it try to renew the copy all the same, it reaches nobody.
    c.env.push(("CODEX_REFRESH_TOKEN_URL_OVERRIDE", "http://127.0.0.1:9/".into()));
    codex_call(c, choice, shaped, work)
}

fn codex_call(c: &mut Call, choice: &Choice, shaped: bool, work: &Work) -> Result<()> {
    let path = program("codex").ok_or("Codex is not installed.")?;
    // The npm package brings the real program in a second folder next to it.
    c.places.extend(path.ancestors().find(|p| p.ends_with("node_modules/@openai")).map(Path::to_path_buf));
    // Its databases hold old talks, so it gets new, empty ones in any case.
    c.env.push(("CODEX_SQLITE_HOME", "/tmp".into()));
    c.say(&["exec", "-m", &choice.model, "-c", "approval_policy=\"never\"", "-s", "read-only", "--skip-git-repo-check", "--ephemeral", "--ignore-user-config", "--ignore-rules", "--json"]);
    if !choice.effort.is_empty() {
        c.say(&["-c", &format!("model_reasoning_effort=\"{}\"", choice.effort)]);
    }
    let known = run_ok(&[&path.display().to_string(), "features", "list"], 20)?;
    if !known.lines().any(|l| l.split_whitespace().next() == Some("shell_tool")) {
        return Err("This version of Codex could not be closed off, so it was not asked.".into());
    }
    for off in CODEX_OFF.split_whitespace().filter(|f| known.lines().any(|l| l.split_whitespace().next() == Some(f))) {
        c.say(&["--disable", off]);
    }
    if shaped {
        work.write(Path::new("home/shape.json"), shape().to_string().as_bytes())?;
        c.say(&["--output-schema", &home().join("shape.json").display().to_string()]);
    }
    c.say(&["-"]);
    Ok(())
}

fn opencode(c: &mut Call, choice: &Choice, work: &Work) -> Result<()> {
    let keys = only(&read_json(".local/share/opencode/auth.json"), &["opencode", "opencode-go"]);
    work.write(Path::new("home/.local/share/opencode/auth.json"), keys.to_string().as_bytes())?;
    let rules = json!({"permission": {"*": "deny"}, "tools": {"*": false}, "share": "disabled", "autoupdate": false});
    c.env.push(("OPENCODE_CONFIG_CONTENT", rules.to_string()));
    c.say(&["run", "--standalone", "--title", "update-check", "--model", &choice.model, "--format", "json"]);
    Ok(())
}

fn pi(c: &mut Call, choice: &Choice, work: &Work) -> Result<()> {
    [".pi/agent/install", ".pi/agent/bin", ".local/share/pi-node"].iter().for_each(|p| c.see(p));
    // Of all the keys only the one for this provider.
    let provider = choice.model.split('/').next().unwrap_or("");
    let keys = only(&read_json(".pi/agent/auth.json"), &[provider]);
    work.write(Path::new("home/.pi/agent/auth.json"), keys.to_string().as_bytes())?;
    work.copy(".pi/agent/models.json")?;
    work.copy(".pi/agent/models-store.json")?;
    c.say(&[
        "-p", "--no-tools", "--no-mcp", "--no-session", "--no-extensions", "--no-skills", "--no-prompt-templates", "--no-themes", "--no-context-files", "--no-approve",
        "--mode", "json", "--model", &choice.model,
    ]);
    if !choice.effort.is_empty() {
        c.say(&["--thinking", &choice.effort]);
    }
    Ok(())
}

/// Takes every other sign-in out of a copy of omp's database.
fn one_sign_in(copy: &str, provider: &str) -> Result<()> {
    let sql = format!("PRAGMA secure_delete = ON; DELETE FROM auth_credentials WHERE provider <> '{provider}'; VACUUM; PRAGMA wal_checkpoint(TRUNCATE);");
    let done = run_ok(&["/usr/bin/sqlite3", "-batch", "-bail", "-init", "/dev/null", copy, &sql], 20);
    done.map(|_| ()).map_err(|_| "The other sign-ins of omp could not be taken out of its copy, so it was not asked.".into())
}

fn omp(c: &mut Call, choice: &Choice, shaped: bool, work: &Work) -> Result<()> {
    c.see(".omp/natives");
    ["agent.db", "agent.db-wal", "models.db", "config.yml"].iter().try_for_each(|f| work.copy(&format!(".omp/agent/{f}")))?;
    // Of all the sign-ins only the one for this provider. The name of a model never holds a quote mark (`is_argument`).
    let provider = choice.model.split('/').next().unwrap_or("");
    let copy = work.home().join(".omp/agent/agent.db").display().to_string();
    one_sign_in(&copy, provider)?;
    c.say(&[
        "-p", "--no-tools", "--no-session", "--no-extensions", "--no-skills", "--no-rules", "--no-context-files", "--no-lsp", "--no-title", "--max-time", "200",
        "--model", &choice.model,
    ]);
    if !choice.effort.is_empty() {
        c.say(&["--thinking", &choice.effort]);
    }
    if shaped {
        work.write(Path::new("home/shape.json"), shape().to_string().as_bytes())?;
        c.say(&["--output-schema", &home().join("shape.json").display().to_string()]);
    }
    Ok(())
}

fn agy(c: &mut Call, choice: &Choice, shaped: bool, work: &Work, prompt: &str) -> Result<()> {
    // Its sign-in is in the keyring, so it needs nothing real.
    [".gemini/antigravity-cli/installation_id", ".gemini/antigravity-cli/cache/onboarding.json"].iter().try_for_each(|f| work.copy(f))?;
    let model = if choice.effort.is_empty() { choice.model.clone() } else { format!("{}-{}", choice.model, choice.effort) };
    let rules = json!({"permissions": {"allow": [], "ask": [], "deny": ["command(*)", "read_file(*)", "write_file(*)", "read_url(*)", "mcp(*)"]}, "allowNonWorkspaceAccess": false});
    c.say(&["-p", prompt, "--model", &model, "--no-server", "--output-format", "json", "--sandbox", "--disable-slash-commands", "--settings", &rules.to_string()]);
    if shaped {
        c.say(&["--json-schema", &shape().to_string()]);
    }
    Ok(())
}

/// Antigravity keeps its sign-in in the keyring, so of everything on the session bus it gets only that.
fn keyring_only(work: &Work, c: &mut Call) -> Result<Helper> {
    let missing = "Antigravity needs the keyring of your desktop, which was not found.";
    let (bus, dir) = (std::env::var("DBUS_SESSION_BUS_ADDRESS").map_err(|_| missing)?, std::env::var("XDG_RUNTIME_DIR").map_err(|_| missing)?);
    let (own, inside) = (work.0.join("bus").display().to_string(), format!("{dir}/bus"));
    let child = Command::new("setpriv")
        .args(["--no-new-privs", "--pdeathsig", "KILL", "--", "xdg-dbus-proxy", &bus, &own, "--filter", "--talk=org.freedesktop.secrets"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let helper = Helper(child);
    for _ in 0..100 {
        if Path::new(&own).exists() {
            c.extra = strings(&["--bind", &own, &inside]);
            c.env.extend([("XDG_RUNTIME_DIR", dir), ("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={inside}"))]);
            return Ok(helper);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(missing.into())
}

#[derive(Deserialize)]
struct Shaped<'a> {
    #[serde(borrow)]
    structured_output: Option<&'a RawValue>,
    result: Option<String>,
    response: Option<String>,
}

const TWO_ANSWERS: &str = "It said more than its one answer, so nothing of it counts.";

/// The answer of Claude Code or Antigravity as it was written: `Value` would keep only the last of two fields with the same name.
/// Claude Code (2.1.357) repeats the shaped one in `result`, letter by letter. Any other text beside it could be a warning.
fn as_written(out: &str) -> Result<String> {
    let all: Shaped = serde_json::from_str(out.trim()).map_err(|_| String::new())?;
    let shaped = all.structured_output.map(|s| s.get().to_owned());
    let mut texts: Vec<String> = [shaped, all.result, all.response].into_iter().flatten().map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()).collect();
    texts.dedup();
    if texts.len() > 1 { Err(TWO_ANSWERS.into()) } else { Ok(texts.pop().unwrap_or_default()) }
}

/// Finds the answer in what a tool printed. A failure anywhere in it counts more than any text. The error is the tool's own explanation, or empty.
/// A `shaped` answer has to be the only thing the tool said. In a talk several messages are one text.
fn read_reply(key: &str, out: &str, shaped: bool) -> Result<Reply> {
    let whole = |said: Vec<String>, between: &str, tokens: Option<u64>| {
        let several = said.iter().filter(|t| !t.trim().is_empty()).count() > 1;
        if shaped && several { Err(TWO_ANSWERS.into()) } else { Ok(Reply { text: said.join(between), tokens }) }
    };
    let text = |v: &Value| v.as_str().map(str::to_owned);
    let events = || out.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok());
    let sum = |v: &Value, names: &[&str]| Some(names.iter().filter_map(|n| v[*n].as_u64()).sum()).filter(|n| *n > 0);
    let message = |v: &Value| [&v["message"], &v["error"]["message"], &v["error"]["data"]["message"]].iter().find_map(|m| text(m));
    match key {
        "claude" | "agy" => {
            let v: Value = serde_json::from_str(out.trim()).unwrap_or_default();
            let said = [&v["result"], &v["response"]].iter().find_map(|m| text(m));
            if v["is_error"] == true || v["status"] == "ERROR" || v["subtype"].as_str().is_some_and(|s| s != "success") {
                return Err(said.or_else(|| text(&v["error"])).or_else(|| message(&v)).unwrap_or_default());
            }
            let tokens = sum(&v["usage"], &["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens", "output_tokens"]);
            Ok(Reply { text: as_written(out)?, tokens })
        }
        "codex" => {
            let of = |kind: &str| events().filter(|v| v["type"] == kind).collect::<Vec<_>>();
            if let Some(v) = events().rfind(|v| v["type"] == "turn.failed" || v["type"] == "error") {
                return Err(message(&v).unwrap_or_default());
            }
            let end = of("turn.completed").pop().ok_or("")?;
            let said = of("item.completed").iter().filter(|v| v["item"]["type"] == "agent_message").filter_map(|v| text(&v["item"]["text"])).collect();
            whole(said, "\n", sum(&end["usage"], &["input_tokens", "output_tokens"]))
        }
        "opencode" => {
            let said = events().filter(|v| v["type"] == "text").filter_map(|v| text(&v["part"]["text"])).collect();
            match events().find(|v| v["type"] == "error") {
                Some(v) => Err(message(&v).unwrap_or_default()),
                None => whole(said, "", None),
            }
        }
        "pi" => {
            let all: Vec<Value> = events().filter(|v| v["type"] == "message_end" && v["message"]["role"] == "assistant").map(|v| v["message"].clone()).collect();
            if let Some(m) = all.iter().find(|m| m["errorMessage"].is_string() || m["stopReason"] == "error" || m["stopReason"] == "aborted") {
                return Err(text(&m["errorMessage"]).unwrap_or_default());
            }
            let said = all.iter().flat_map(|m| entries(&m["content"])).filter(|p| p["type"] == "text").filter_map(|p| text(&p["text"])).collect();
            let tokens = Some(all.iter().filter_map(|m| m["usage"]["totalTokens"].as_u64()).sum()).filter(|n| *n > 0);
            whole(said, "\n", tokens)
        }
        _ => Ok(Reply { text: out.trim().into(), tokens: None }),
    }
}

// ---- running --------------------------------------------------------------

struct Got {
    ok: bool,
    out: String,
    err: String,
}

type Heard = Arc<Mutex<Vec<u8>>>;

/// Collects at most `limit` bytes and reads on, so the program never blocks. The thread ends when the program closes its side.
fn listen(mut from: impl Read + Send + 'static, limit: usize) -> (Heard, std::thread::JoinHandle<()>) {
    let heard = Heard::default();
    let ours = heard.clone();
    let reader = std::thread::spawn(move || {
        let mut part = [0u8; 65_536];
        while let Ok(n @ 1..) = from.read(&mut part) {
            let mut all = ours.lock().unwrap_or_else(|e| e.into_inner());
            let room = limit.saturating_sub(all.len()).min(n);
            all.extend_from_slice(&part[..room]);
        }
    });
    (heard, reader)
}

fn heard_text(heard: &Heard) -> String {
    String::from_utf8_lossy(&heard.lock().unwrap_or_else(|e| e.into_inner())).into_owned()
}

/// A program without any extra rights, which also ends when this app does.
fn start(name: &str, argv: &[String], stdin: Stdio) -> Result<Child> {
    Command::new("setpriv")
        .args(["--no-new-privs", "--pdeathsig", "KILL", "--"])
        .args(argv)
        .current_dir("/tmp")
        .env("NO_COLOR", "1")
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("Could not start {name}: {e}"))
}

/// Runs a program until it ends, `enough` was heard, the time is up, it says far too much or `stop` is set.
/// `say` is written first; its input then stays open.
fn exchange(name: &str, argv: &[String], stdin: Stdio, say: &str, seconds: u64, stop: &AtomicBool, enough: &dyn Fn(&[u8]) -> bool) -> Result<Got> {
    let mut child = start(name, argv, stdin)?;
    let (out, out_reader) = listen(child.stdout.take().ok_or("No output.")?, OUTPUT_LIMIT);
    let (err, err_reader) = listen(child.stderr.take().ok_or("No output.")?, 100_000);
    // A program that ended already says why itself, so a closed line is no reason to stop here.
    let asked = child.stdin.as_mut().map_or(Ok(()), |i| i.write_all(say.as_bytes())).or_else(|e| if e.kind() == ErrorKind::BrokenPipe { Ok(()) } else { Err(e) });
    let started = Instant::now();
    let mut problem = asked.err().map(|e| format!("{name} could not be asked: {e}"));
    let mut done = false;
    while problem.is_none() && !done && child.try_wait().is_ok_and(|s| s.is_none()) {
        let full = out.lock().map_or(true, |o| {
            done = enough(&o);
            o.len() >= OUTPUT_LIMIT
        });
        if stop.load(Relaxed) {
            problem = Some("You stopped it.".into());
        } else if full {
            problem = Some(format!("{name} said far too much and was ended."));
        } else if started.elapsed() > Duration::from_secs(seconds) {
            problem = Some(format!("{name} took too long to answer and was ended."));
        } else {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    if let Some(why) = problem {
        return Err(end(&mut child).err().map_or(why.clone(), |e| format!("{why} {e}")));
    }
    // Closing its input lets it tidy up after itself. Something it left running may keep the lines open, so this does not wait for ever.
    drop(child.stdin.take());
    let heard = Instant::now();
    while !(out_reader.is_finished() && err_reader.is_finished() && child.try_wait().is_ok_and(|s| s.is_some())) && heard.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(10));
    }
    // Having heard enough only counts for a program that has to be ended.
    let ok = child.try_wait().map_err(|e| e.to_string())?.map_or(done, |s| s.success());
    // Also when it ended by itself: something it started may still run.
    end(&mut child)?;
    if out.lock().is_ok_and(|o| o.len() >= OUTPUT_LIMIT) {
        return Err(format!("{name} said far too much and was ignored."));
    }
    Ok(Got { ok, out: heard_text(&out), err: heard_text(&err) })
}

/// Ends a program and everything in its group, if there is still something. A closed-off one takes all its children along.
fn end(child: &mut Child) -> Result<()> {
    let group = run(&["kill", "-KILL", "--", &format!("-{}", child.id())], 5);
    child.kill().and_then(|()| child.wait()).map_err(|e| format!("It could not be ended: {e}"))?;
    group.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn short(key: &str, text: &str) -> Vec<(String, String, String)> {
        models(key, text).into_iter().map(|m| (m.id, m.name, m.efforts.join(" "))).collect()
    }
    fn row(id: &str, name: &str, efforts: &str) -> (String, String, String) {
        (id.into(), name.into(), efforts.into())
    }

    /// Shortened real answers of 2026-12-23.
    #[test]
    fn reads_the_lists_of_all_tools() {
        let claude = r#"{"type":"system","subtype":"init"}
{"type":"control_response","response":{"subtype":"success","request_id":"1","response":{"commands":[],"models":[{"value":"default","resolvedModel":"claude-opus-5-6","displayName":"Default (recommended)","supportedEffortLevels":["low"]},{"value":"opus","resolvedModel":"claude-opus-5-6","displayName":"Opus 5.6","supportsEffort":true,"supportedEffortLevels":["low","medium","high"]},{"value":"claude-haiku-4-5-20251001","displayName":"Haiku 4.5","overflow":true}]}}}"#;
        assert_eq!(short("claude", claude), [row("opus", "Opus 5.6", "low medium high"), row("claude-haiku-4-5-20251001", "Haiku 4.5", "")]);
        let codex = r#"{"models":[{"slug":"gpt-6.3-astra","display_name":"GPT-6.3-Astra","visibility":"list","supported_reasoning_levels":[{"effort":"low","description":"x"},{"effort":"medium"}]},{"slug":"codex-auto-review","display_name":"Codex Auto Review","visibility":"hide","supported_reasoning_levels":[]}]}"#;
        assert_eq!(short("codex", codex), [row("gpt-6.3-astra", "GPT-6.3-Astra", "low medium")]);
        assert_eq!(short("opencode", "openai/gpt-6-sol\nopencode/big-pickle\nopencode-go/glm-5.4\n").iter().map(|m| m.0.as_str()).collect::<Vec<_>>(), ["opencode/big-pickle", "opencode-go/glm-5.4"]);
        let pi = "provider     model                      context  max-out  thinking  images\ngoogle       gemini-2.5-pro             1.0M     65.5K    yes       yes   \nopenai       gpt-6-sol                  1.0M     65.5K    yes       yes   \nopenrouter   ~z-ai/glm-latest:free      1.0M     943.7K   no        no    \n";
        assert_eq!(short("pi", pi), [row("google/gemini-2.5-pro", "google/gemini-2.5-pro", "low medium high xhigh"), row("openrouter/~z-ai/glm-latest:free", "openrouter/~z-ai/glm-latest:free", "")]);
        let omp = r#"{"models":[{"provider":"nvidia","kind":"chat","id":"a/b","selector":"nvidia/a/b","name":"B","thinking":["low","high"]},{"provider":"nvidia","kind":"chat","id":"c","selector":"nvidia/c","name":"C","thinking":null},{"provider":"openrouter","kind":"chat","id":"d","selector":"openrouter/d","name":"D"}]}"#;
        assert_eq!(short("omp", omp), [row("nvidia/a/b", "B", "low high"), row("nvidia/c", "C", "")]);
        let agy = "gemini-helium-high\tGemini Helium (High)\ngemini-helium-low\tGemini Helium (Low)\ngemini-4-hydrogen-medium\tGemini Hydrogen (Medium)\n";
        assert_eq!(short("agy", agy), [row("gemini-helium", "Gemini Helium", "low high"), row("gemini-4-hydrogen", "Gemini Hydrogen", "medium")]);
        for (key, ..) in TOOLS {
            assert!(models(key, "").is_empty() && models(key, "Please sign in first.").is_empty(), "{key}");
        }
    }

    #[test]
    fn reads_when_a_sign_in_ends() {
        assert_eq!(from_base64("eyJleHAiOjF9").unwrap(), br#"{"exp":1}"#);
        assert_eq!((from_base64("_-8").unwrap(), from_base64("YQ").unwrap(), from_base64("a b")), (vec![0xff, 0xef], b"a".to_vec(), None));
    }

    #[test]
    fn folders_of_ended_processes_go_away() {
        let d = tempfile::tempdir().unwrap();
        // The numbers of processes never get this high.
        let names = [format!("{WORK}4294967295-a"), format!("{WORK}{}-b", std::process::id()), "update-all-other".into(), format!("{WORK}x")];
        for n in &names {
            fs::create_dir_all(d.path().join(n).join("home")).unwrap();
        }
        remove_left_over(d.path()).unwrap();
        assert_eq!(names.map(|n| d.path().join(n).exists()), [false, true, true, true]);
    }

    #[test]
    fn nothing_a_program_started_stays() {
        let mark = format!("8{}", std::process::id());
        // It ends by itself and leaves something behind that does not hold its lines open.
        let argv = strings(&["sh", "-c", &format!("sleep {mark} >/dev/null 2>&1 & echo hi")]);
        let got = exchange("x", &argv, Stdio::null(), "", 10, &AtomicBool::new(false), &|_| false).unwrap();
        assert_eq!((got.ok, got.out.as_str()), (true, "hi\n"));
        assert_ne!(run(&["pgrep", "-f", &format!("^sleep {mark}")], 5).unwrap().code, 0);
    }

    #[test]
    #[ignore = "asks a real AI tool one question in its real folder"]
    fn renewing_works_in_the_real_folder() {
        // Another one: UPDATE_ALL_TRY="codex gpt-5.6-luna"
        let words = std::env::var("UPDATE_ALL_TRY").unwrap_or("claude haiku".into());
        let (tool, model) = words.split_once(' ').unwrap();
        let choice = Choice { tool: tool.into(), model: model.into(), effort: String::new() };
        assert!(ask_in_real_folder(&choice, &program(tool).unwrap(), &AtomicBool::new(false)).unwrap().text.to_lowercase().contains("ready"));
    }

    #[test]
    fn a_bad_end_counts_more_than_a_first_answer() {
        // Says something, waits until its input is closed, then ends.
        let ask = |code: &str| exchange("x", &strings(&["sh", "-c", &format!("echo hi; read x; exit {code}")]), Stdio::piped(), "", 10, &AtomicBool::new(false), &|o| o == b"hi\n").unwrap();
        assert!(ask("0").ok && !ask("3").ok);
    }

    #[test]
    fn omp_gets_one_sign_in() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("a.db").display().to_string();
        let ask = |sql: &str| run_ok(&["/usr/bin/sqlite3", "-batch", "-bail", "-init", "/dev/null", &db, sql], 20);
        ask("PRAGMA journal_mode=WAL; CREATE TABLE auth_credentials (provider TEXT, data TEXT); INSERT INTO auth_credentials VALUES ('nvidia','key-one'),('anthropic','key-two');").unwrap();
        one_sign_in(&db, "nvidia").unwrap();
        assert_eq!(ask("SELECT provider FROM auth_credentials").unwrap(), "nvidia\n");
        // Not even as deleted data in the file.
        let left: Vec<u8> = fs::read_dir(d.path()).unwrap().flatten().flat_map(|e| fs::read(e.path()).unwrap()).collect();
        let has = |s: &str| left.windows(s.len()).any(|w| w == s.as_bytes());
        assert!(has("key-one") && !has("key-two"));
        ask("DROP TABLE auth_credentials").unwrap();
        assert!(one_sign_in(&db, "nvidia").is_err());
    }

    #[test]
    fn names_that_could_be_options_are_refused() {
        assert!(models("opencode", "opencode/x y\nopencode/$(id)\n").is_empty());
        assert!(is_argument("claude-opus-4-8[1m]") && !is_argument("--dangerously-skip-permissions") && !is_argument("low\"") && !is_argument(""));
    }

    #[test]
    fn finds_the_answer_or_the_tools_own_explanation() {
        let read = |key: &str, out: &str| read_reply(key, out, false).map(|r| (r.text, r.tokens));
        let good = |t: &str, n: Option<u64>| Ok((t.to_owned(), n));
        let claude = r#"{"type":"result","is_error":false,"result":"","structured_output":{"answers":[]},"usage":{"input_tokens":3,"cache_creation_input_tokens":10,"cache_read_input_tokens":0,"output_tokens":4}}"#;
        assert_eq!(read("claude", claude), good(r#"{"answers":[]}"#, Some(17)));
        assert_eq!(read("claude", r#"{"is_error":true,"result":"Please run /login"}"#), Err("Please run /login".into()));
        // The answer as it was written, only when it is an object, and never one of two.
        for key in ["claude", "agy"] {
            assert_eq!(read(key, r#"{"structured_output": {"a":1, "a":2} }"#), good(r#"{"a":1, "a":2}"#, None));
            assert_eq!(read(key, r#"{"result":"x","structured_output":null}"#), good("x", None));
            for twice in [r#""structured_output":{"a":1},"structured_output":{"a":2}"#, r#""structured_output":{"a":1},"result":"stop","result":"""#] {
                assert_eq!(read(key, &format!("{{{twice}}}")), Err(String::new()));
            }
            // What Claude Code really sends beside it is the same once more. Everything else is something else.
            let beside = |field: &str, text: &str| read(key, &json!({"structured_output": {"a": 1}, field: text}).to_string());
            for field in ["result", "response"] {
                for same in ["", " \n", r#"{"a":1}"#, "{\"a\":1}\n"] {
                    assert_eq!(beside(field, same), good(r#"{"a":1}"#, None), "{same}");
                }
                for other in ["stop", "Correction: stop it.", r#"{"a":2}"#, r#"{"a":1,"a":1}"#, r#"{"a":1} stop"#, "\u{200b}"] {
                    assert_eq!(beside(field, other), Err(TWO_ANSWERS.into()), "{other}");
                }
            }
            for shape in ["3", "\"stop\"", "[]"] {
                assert_eq!(read(key, &format!(r#"{{"result":"x","structured_output":{shape}}}"#)), Err(TWO_ANSWERS.into()), "{shape}");
            }
        }
        let codex = "{\"type\":\"thread.started\"}\n{\"type\":\"item.completed\",\"item\":{\"type\":\"reasoning\",\"text\":\"hm\"}}\n{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"ready\"}}\n{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":5,\"cached_input_tokens\":2,\"output_tokens\":1}}";
        assert_eq!(read("codex", codex), good("ready", Some(6)));
        let failed = |v: Value| format!("{}\n{v}", codex);
        assert_eq!(read("codex", &failed(json!({"type": "turn.failed", "error": {"message": "cut off"}}))), Err("cut off".into()));
        assert_eq!(read("codex", codex.rsplit_once('\n').unwrap().0), Err(String::new()), "the turn did not end");
        assert_eq!(read("codex", r#"{"type":"turn.failed","error":{"message":"usage limit reached"}}"#), Err("usage limit reached".into()));
        assert_eq!(read("opencode", "{\"type\":\"text\",\"part\":{\"text\":\"rea\"}}\n{\"type\":\"text\",\"part\":{\"text\":\"dy\"}}"), good("ready", None));
        assert_eq!(read("opencode", r#"{"type":"error","error":{"name":"APIError","data":{"message":"No subscription"}}}"#), Err("No subscription".into()));
        assert_eq!(read("opencode", "{\"type\":\"text\",\"part\":{\"text\":\"ready\"}}\n{\"type\":\"error\",\"error\":{\"message\":\"cut off\"}}"), Err("cut off".into()));
        let pi = r#"{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":"q"}]}}
{"type":"message_end","message":{"role":"assistant","content":[{"type":"thinking","thinking":"hm"},{"type":"text","text":"ready"}],"usage":{"totalTokens":9}}}"#;
        assert_eq!(read("pi", pi), good("ready", Some(9)));
        for end in [r#""stopReason":"error","errorMessage":"cut off""#, r#""errorMessage":"cut off""#] {
            assert_eq!(read("pi", &format!("{pi}\n{{\"type\":\"message_end\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"x\"}}],{end}}}}}")), Err("cut off".into()));
        }
        let two = format!("{pi}\n{}", pi.replace("ready", "then not"));
        assert_eq!(read("pi", &two), good("ready\nthen not", Some(18)));
        assert_eq!(read("pi", r#"{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"free limit reached"}}"#), Err("free limit reached".into()));
        for (key, ..) in TOOLS {
            assert!(read_reply(key, "", true).is_err_and(|e| e.is_empty()) || read_reply(key, "", true).is_ok_and(|r| r.text.is_empty()), "{key}");
        }
    }

    /// Codex, OpenCode and Pi can say several things in one answer. For a judgement only one may be there, whatever the others are.
    #[test]
    fn a_judgement_is_the_only_thing_a_tool_says() {
        let line = |key: &str, text: &str| match key {
            "codex" => json!({"type": "item.completed", "item": {"type": "agent_message", "text": text}}),
            "opencode" => json!({"type": "text", "part": {"text": text}}),
            _ => json!({"type": "message_end", "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}}),
        };
        for key in ["codex", "opencode", "pi"] {
            let read = |texts: &[&str]| {
                let lines: Vec<String> = texts.iter().map(|t| line(key, t).to_string()).collect();
                // The real Codex (0.178.0) also sends this harmless line every time.
                let warning = r#"{"type":"item.completed","item":{"type":"error","message":"Code Mode is unavailable"}}"#;
                read_reply(key, &format!("{warning}\n{}\n{{\"type\":\"turn.completed\"}}", lines.join("\n")), true).map(|r| r.text)
            };
            assert_eq!(read(&["{}"]), Ok("{}".into()), "{key}");
            assert!(read(&["", "{}", "\n"]).is_ok_and(|t| t.trim() == "{}"), "{key}");
            for two in [["{}", "Stop!"], ["Stop!", "{}"], ["{}", "{}"], ["{\"a\":", "1}"]] {
                assert_eq!(read(&two), Err(TWO_ANSWERS.into()), "{key} {two:?}");
            }
        }
        let parts = r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"{}"},{"type":"text","text":"stop"}]}}"#;
        assert!(read_reply("pi", parts, true).is_err());
    }
}
