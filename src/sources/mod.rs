//! One file per kind of software. Each scans read-only and turns a wish into steps.
pub mod aur;
pub mod catalog;
pub mod discover;
pub mod flatpak;
pub mod folders;
pub mod forward;
pub mod git;
pub mod holes;
pub mod npm;
pub mod pacman;
pub mod projects;
pub mod rustup;
pub mod servers;
pub mod space;
pub mod uv;

use crate::model::*;
use crate::policy::{self, Prefs};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub struct Ctx {
    pub now: i64,
    pub prefs: Prefs,
    pub running: Vec<(String, PathBuf, PathBuf)>,
}

pub type ScanFn = fn(&Ctx) -> Result<Vec<Item>>;

/// Name shown while scanning, start of its item ids, and the function that does it.
pub const ALL: [(&str, &str, ScanFn); 10] = [
    ("System", "system", pacman::scan_system),
    ("Community packages", "aur", aur::scan),
    ("Flatpak apps", "flatpak", flatpak::scan),
    ("npm tools", "npm", npm::scan),
    ("Python tools", "uv", uv::scan),
    ("Rust", "rustup", rustup::scan),
    ("AI and hand-installed tools", "tool", catalog::scan),
    ("Projects", "project", projects::scan),
    ("Disk space", "space", space::scan),
    ("Everything else", "other", discover::scan),
];

pub fn new_item(source: &str, key: &str, name: &str) -> Item {
    Item {
        id: format!("{source}:{key}"),
        source: source.into(),
        name: name.into(),
        path: None,
        installed: None,
        candidates: vec![],
        target: None,
        channel: Channel::Stable,
        status: Status::Current,
        stage: Stage::Everyday,
        risk: Risk::Low,
        advice: Advice::Nothing,
        reasons: vec![],
        undo: String::new(),
        actions: vec![],
        in_use: vec![],
        details: vec![],
        notes_url: None,
        bytes: None,
        meta: Default::default(),
    }
}

pub fn key(item: &Item) -> &str {
    item.id.split_once(':').map_or("", |(_, k)| k)
}

pub fn new_plan(item: &Item, action: Action, to: Option<String>, steps: Vec<Step>) -> Plan {
    // The reasons are about updating, so they would only confuse elsewhere.
    let mut warnings = if matches!(action, Action::Update | Action::Clean) { item.reasons.clone() } else { vec![] };
    warnings.extend(item.notes_url.iter().filter(|_| action == Action::Update && item.risk != Risk::Low).map(|u| format!("Release notes: {u}")));
    Plan {
        item: item.id.clone(),
        name: item.name.clone(),
        action,
        from: item.installed.clone(),
        to,
        steps,
        before: None,
        check: None,
        warnings,
        undo: item.undo.clone(),
        busy: item.path.iter().map(|p| p.display().to_string()).collect(),
        needs: vec![],
    }
}

/// Curated remarks for tools found by npm, uv and others (`[[note]]` in the catalog) and known security holes, then the policy.
pub fn assess_all(items: &mut [Item], ctx: &Ctx) {
    holes::look_up(items);
    for item in items {
        catalog::annotate(item);
        policy::assess(item, &ctx.prefs, ctx.now);
    }
}

pub fn plan(item: &Item, action: Action, target: Option<&Candidate>) -> Result<Plan> {
    if !item.actions.contains(&action) {
        let why = if item.advice == Advice::FixFirst { format!(" {}", item.reasons.join(" ")) } else { String::new() };
        return Err(format!("“{}” is not possible for {}.{why}", action.label(), item.name));
    }
    match item.source.as_str() {
        "system" => pacman::plan_system(item, action),
        "aur" => aur::plan(item, action),
        "flatpak" => flatpak::plan(item, action),
        "npm" => npm::plan(item, action, target),
        "uv" => uv::plan(item, action, target),
        "rustup" => rustup::plan(item, action, target),
        "tool" => catalog::plan(item, action, target),
        "project" => projects::plan(item, action),
        "space" => space::plan(item, action),
        _ => Err(format!("{} is not managed yet.", item.name)),
    }
}

/// A program that npm or uv installed under this folder.
fn from_registry(source: &str, root: &std::path::Path, name: &str, version: &str, ctx: &Ctx) -> Item {
    let mut item = new_item(source, name, name);
    let path = root.join(name);
    item.installed = Some(version.into());
    item.in_use = crate::util::using(&[path.display().to_string()], &ctx.running);
    item.path = Some(path);
    item.actions = vec![Action::Update, Action::Rollback, Action::Uninstall];
    item.undo = "The earlier version can be downloaded again. Your settings stay as they are.".into();
    item
}

/// Goes right before a command that can only take the newest version, so that nothing else than what was judged gets installed.
fn still_newest(item: &Item, version: &str) -> Step {
    Step::Newest { item: item.id.clone(), channel: item.channel, version: version.into() }
}

/// What the maker offers right now to a tool that can only take the newest version.
pub fn newest(id: &str, channel: Channel) -> Result<String> {
    match id.split_once(':') {
        Some(("tool", key)) => catalog::newest(key, channel),
        Some(("rustup", key)) => rustup::newest(key),
        _ => Err("This is not asked for its newest version.".into()),
    }
}

pub fn want(target: Option<&Candidate>) -> Result<&str> {
    let v = target.map(|t| t.version.as_str()).ok_or("Choose a version first.")?;
    if crate::util::is_version(v) { Ok(v) } else { Err(format!("“{v}” does not look like a version.")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The steps of an update, made only from what the item says and an opinion is about (`Item::change`).
    fn tied(item: &Item) -> Vec<Step> {
        let (name, version, fact) = (key(item), item.target.as_ref().unwrap().version.as_str(), |k: &str| item.meta[k].clone());
        let run = |line: String| Step::Run { argv: line.split(' ').map(str::to_owned).collect(), cwd: None };
        match item.source.as_str() {
            "system" => vec![Step::Admin(Admin::Upgrade { list: vec![fact("list")], replaces: vec![("old".into(), "new".into())] })],
            "aur" => {
                let list = fact("packages").split(' ').map(|p| format!("local/{p} {version}")).collect();
                let built_from = Some(Recipe { repo: fact("repo").into(), commit: fact(NEW_COMMIT) });
                vec![Step::Backup { paths: vec!["/old".into()] }, Step::Admin(Admin::Install { files: vec![], list, built_from })]
            }
            "flatpak" => {
                let update = |how: &str| run(format!("/usr/bin/flatpak update {how} --noninteractive {} {}", fact("scope"), fact("ref")));
                let argv = vec!["/usr/bin/ostree".into(), "rev-parse".into(), format!("--repo={}", fact("repo")), format!("{}:{}", fact("origin"), fact("ref"))];
                vec![update("--no-deploy"), Step::Expect { argv, cwd: crate::util::home(), prints: fact(NEW_COMMIT) }, update("--no-pull")]
            }
            "npm" => vec![run(format!("npm install -g {name}@{version}"))],
            "uv" => vec![run(format!("uv tool install --force {name}=={version} --exclude-newer-package {name}=1970-01-01T00:00:01Z"))],
            // It can only be told to take the newest: compared right before, and with a copy to go back to.
            "rustup" => vec![Step::Backup { paths: vec![fact("toolchain").into(), fact("hash").into()] }, Step::Newest { item: item.id.clone(), channel: Channel::Stable, version: version.into() }, run(format!("rustup update {name}"))],
            other => panic!("{other} runs by itself and is not compared here"),
        }
    }

    #[test]
    fn whatever_runs_by_itself_is_tied_to_the_judged_version() {
        let mut free = vec![];
        for (_, source, _) in ALL {
            let mut item = policy::tests::update(source, "judged");
            // What a check for updates adds.
            let facts: &[(&str, &str)] = match source {
                "system" => &[("list", "extra/a 2-1"), ("replaces", "old new")],
                "aur" => &[("packages", "judged judged-docs"), (NEW_COMMIT, "c0ffee"), ("repo", "/copies/judged.git"), (ROUTINE, "1")],
                "flatpak" => &[("ref", "app/org.x/x86_64/stable"), ("scope", "--system"), ("origin", "hub"), ("repo", "/r")],
                "uv" => &[("spec", "judged")],
                "rustup" => &[(COPY, "1"), ("toolchain", "/toolchains/judged"), ("hash", "/update-hashes/judged")],
                _ => &[],
            };
            item.meta.extend(facts.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())));
            let past = Transaction { id: "1".into(), plan: new_plan(&item, Action::Update, None, vec![]), started: 0, finished: None, outcome: Outcome::Done, backup: None };
            // Hand-installed tools: test in `catalog`.
            if source == "tool" || policy::rules_allow(&item, &[past]).is_err() {
                continue;
            }
            // Which packages are installed here must not matter.
            let p = if source == "aur" { aur::with_old_files(&item, Action::Update, &["judged", "judged-docs"], Some(vec!["/old".into()])) } else { plan(&item, Action::Update, item.target.as_ref()) };
            assert_eq!(p.unwrap().steps, tied(&item), "{source}");
            free.push(source);
        }
        assert_eq!(free, ["system", "aur", "flatpak", "npm", "uv", "rustup"]);
    }
}
