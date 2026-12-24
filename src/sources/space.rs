//! What takes up room, and what can be cleared safely.
use super::*;
use crate::util::*;

struct Cache {
    key: &'static str,
    name: &'static str,
    path: &'static str,
    clean: &'static [&'static str],
    busy: &'static str,
    why: &'static str,
}

const CACHES: [Cache; 4] = [
    Cache { key: "uv", name: "Python downloads", path: "~/.cache/uv", clean: &["uv", "cache", "clean"], busy: "uv", why: "Copies kept to install faster. They are downloaded again when needed." },
    Cache { key: "npm", name: "npm downloads", path: "~/.npm/_cacache", clean: &["npm", "cache", "clean", "--force"], busy: "npm", why: "Copies kept to install faster. They are downloaded again when needed." },
    Cache { key: "gradle", name: "Android build downloads", path: "~/.gradle/caches", clean: &[], busy: "java", why: "Used when building Android apps. The next build downloads them again and is slower once." },
    Cache { key: "cargo", name: "Rust build downloads", path: "~/.cargo/registry", clean: &[], busy: "cargo", why: "Used when building Rust programs. They are downloaded again when needed." },
];
const WORTH_SHOWING: u64 = 200_000_000;

pub fn scan(ctx: &Ctx) -> Result<Vec<Item>> {
    std::thread::scope(|s| {
        let caches = s.spawn(|| CACHES.iter().filter_map(|c| cache_item(c, ctx)).collect::<Vec<_>>());
        let old = s.spawn(|| old_versions(ctx));
        let big = s.spawn(biggest);
        let mut items = vec![packages(), snapshots(), orphans()].into_iter().flatten().collect::<Vec<_>>();
        items.extend(caches.join().unwrap_or_default());
        items.extend(old.join().unwrap_or_default());
        items.extend(big.join().unwrap_or_default());
        items.sort_by_key(|i| std::cmp::Reverse(i.bytes));
        Ok(items)
    })
}

fn base(key: &str, name: &str, bytes: Option<u64>, why: &str) -> Item {
    let mut i = new_item("space", key, name);
    i.stage = Stage::Space;
    i.bytes = bytes;
    i.installed = bytes.map(human);
    i.reasons = vec![why.into()];
    i.undo = "Cleared files are gone, but they can be downloaded again.".into();
    i.actions = vec![Action::Clean];
    i.status = Status::Available;
    i.advice = Advice::YourCall;
    i
}

fn cache_item(c: &Cache, ctx: &Ctx) -> Option<Item> {
    let path = expand(c.path);
    let bytes = dir_size(std::slice::from_ref(&path));
    if bytes < WORTH_SHOWING {
        return None;
    }
    let mut i = base(c.key, c.name, Some(bytes), c.why);
    i.path = Some(path);
    if !c.clean.is_empty() {
        i.advice = Advice::Update;
    }
    i.in_use = ctx.running.iter().filter(|(n, ..)| n == c.busy).map(|(n, ..)| n.clone()).take(1).collect();
    Some(i)
}

fn packages() -> Option<Item> {
    let line = run(&["paccache", "-dk2"], 40).ok()?.out;
    let saved = line.lines().find_map(|l| l.split("disk space saved: ").nth(1))?.trim_end_matches(')').to_owned();
    let mut i = base("packages", "Old system packages", None, "The two newest of each stay, so you can still go back.");
    i.installed = Some(saved);
    i.advice = Advice::Update;
    Some(i)
}

fn snapshots() -> Option<Item> {
    std::path::Path::new("/etc/snapper/configs/root").exists().then(|| {
        let mut i = base("snapshots", "System snapshots", None, "Older snapshots hold on to deleted files. The size can only be seen with your password.");
        i.undo = "A deleted snapshot cannot be brought back. Your current system and files are not touched.".into();
        i.risk = Risk::Careful;
        i.reasons.push("A terminal shows the list and asks how many to keep. Only snapshots that system updates made are offered.".into());
        i
    })
}

fn orphans() -> Option<Item> {
    let list = run(&["pacman", "-Qtdq"], 20).ok()?.out;
    let names: Vec<String> = list.lines().map(str::to_owned).collect();
    if names.is_empty() {
        return None;
    }
    let mut i = base("orphans", "Packages nothing else needs", None, "They came along with other software. You may still use some of them yourself, so read the list first.");
    i.installed = Some(format!("{} packages", names.len()));
    i.details = names;
    i.risk = Risk::Careful;
    i.actions.clear();
    i.reasons.push("This app only lists them. Tell your assistant which ones to remove.".into());
    Some(i)
}

/// Older copies that some tools leave behind. The one in use and the one before it stay.
fn old_versions(ctx: &Ctx) -> Vec<Item> {
    let Ok(current) = std::fs::canonicalize(expand("~/.local/bin/claude")) else { return vec![] };
    let Some(dir) = current.parent().filter(|d| d.ends_with("claude/versions")) else { return vec![] };
    let mut others: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| *p != current && is_program_version(p)).collect();
    others.sort_by(|a, b| compare(&b.file_name().unwrap_or_default().to_string_lossy(), &a.file_name().unwrap_or_default().to_string_lossy()));
    let old: Vec<PathBuf> = others.into_iter().skip(1).filter(|p| using(&[p.display().to_string()], &ctx.running).is_empty()).collect();
    if old.is_empty() {
        return vec![];
    }
    let mut i = base("claude", "Old Claude versions", Some(dir_size(&old)), "The version in use and the one before it stay.");
    i.advice = Advice::Update;
    i.meta.insert("current".into(), current.display().to_string());
    i.meta.insert("paths".into(), old.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n"));
    vec![i]
}

/// A plain file named like `2.1.354`. Anything else in that folder is not ours to clear.
fn is_program_version(p: &std::path::Path) -> bool {
    let name = p.file_name().unwrap_or_default().to_string_lossy();
    p.symlink_metadata().is_ok_and(|m| m.is_file()) && is_version(&name) && name.chars().all(|c| c.is_ascii_digit() || c == '.')
}

fn biggest() -> Vec<Item> {
    let home = home().display().to_string();
    let Ok(r) = run(&["du", "-xB1", "--max-depth=2", &home], 60) else { return vec![] };
    let mut rows: Vec<(u64, &str)> = r.out.lines().filter_map(|l| l.split_once('\t')).filter_map(|(b, p)| Some((b.parse().ok()?, p))).filter(|(_, p)| *p != home).collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.0));
    let mut i = base("biggest", "Largest folders in your home", None, "Only a list. These can be your own files, so nothing is cleared here.");
    i.status = Status::Current;
    i.advice = Advice::Nothing;
    i.actions.clear();
    i.undo.clear();
    i.details = rows.iter().take(20).map(|(b, p)| format!("{:>9}  {}", human(*b), p.replacen(&home, "Home", 1))).collect();
    vec![i]
}

pub fn plan(item: &Item, action: Action) -> Result<Plan> {
    let old_claude: Vec<String> = item.meta.get("paths").map(|p| p.lines().map(str::to_owned).collect()).unwrap_or_default();
    let steps = match key(item) {
        "packages" => vec![Step::Admin(Admin::OldPackages)],
        "snapshots" => {
            let me = std::env::current_exe().map_err(|e| e.to_string())?.display().to_string();
            vec![Step::Terminal { commands: vec![vec![me, "clear-snapshots".into()]] }]
        }
        "claude" => vec![
            // The version in use may have changed since the list was made.
            Step::Expect {
                argv: strings(&["readlink", "-f", &expand("~/.local/bin/claude").display().to_string()]),
                cwd: home(),
                prints: item.meta.get("current").cloned().ok_or("The version in use is unknown.")?,
            },
            Step::Remove { paths: old_claude.iter().map(PathBuf::from).collect() },
        ],
        k => {
            let c = CACHES.iter().find(|c| c.key == k).ok_or("Nothing to clear here.")?;
            if c.clean.is_empty() { vec![Step::Remove { paths: vec![expand(c.path)] }] } else { vec![Step::Run { argv: strings(c.clean), cwd: None }] }
        }
    };
    let mut p = new_plan(item, action, None, steps);
    // Looked at again just before clearing.
    p.busy = if key(item) == "claude" { old_claude } else { CACHES.iter().filter(|c| c.key == key(item)).map(|c| c.busy.to_owned()).collect() };
    Ok(p)
}

/// Interactive, inside a terminal: lists snapshots and deletes older automatic ones after a typed yes.
pub fn clear_snapshots() -> Result<()> {
    use std::io::Write;
    use std::process::Command;
    let ask = |q: &str| -> String {
        print!("{q}");
        let _ = std::io::stdout().flush();
        let mut s = String::new();
        let _ = std::io::stdin().read_line(&mut s);
        s.trim().to_owned()
    };
    println!("Your password is needed to see the snapshots.\n");
    let list = Command::new("sudo").args(["snapper", "--jsonout", "-c", "root", "list"]).stderr(std::process::Stdio::inherit()).output().map_err(|e| e.to_string())?;
    let doc: serde_json::Value = serde_json::from_slice(&list.stdout).map_err(|_| "The snapshot list could not be read.")?;
    let log = std::fs::read("/var/log/pacman.log").map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    let auto = automatic(&doc, &pacman::snapshot_numbers(&log));
    println!("{} snapshots that were made by system updates for certain. All others are not listed and always stay.\n", auto.len());
    for (n, date, text) in &auto {
        println!("{n:>5}  {date}  {text}");
    }
    let keep: usize = ask("\nHow many of the newest should stay? [10] ").parse().unwrap_or(10).max(2);
    let old: Vec<String> = auto.iter().rev().skip(keep).map(|(n, ..)| n.to_string()).collect();
    if old.is_empty() {
        println!("Nothing to delete.");
        return Ok(());
    }
    if ask(&format!("Delete {} older snapshots? They cannot be brought back. Type yes: ", old.len())) != "yes" {
        return Err("Nothing was deleted.".into());
    }
    let done = Command::new("sudo").args(["snapper", "-c", "root", "delete", "--sync"]).args(&old).status().map_err(|e| e.to_string())?;
    if done.success() { Ok(()) } else { Err("Some snapshots could not be deleted.".into()) }
}

/// (number, date, description), oldest first. Only those the system log proves were made by pacman, and that snapper would clean up one day.
fn automatic(doc: &serde_json::Value, by_pacman: &[u64]) -> Vec<(u64, String, String)> {
    let mut v: Vec<_> = doc["root"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| (s["type"] == "pre" || s["type"] == "post") && s["number"].as_u64().is_some_and(|n| by_pacman.contains(&n)))
        .filter(|s| s["cleanup"] == "number" && s["active"] != true && s["default"] != true && s["userdata"]["important"] != "yes")
        .filter_map(|s| Some((s["number"].as_u64().filter(|n| *n > 0)?, s["date"].as_str().unwrap_or("").into(), s["description"].as_str().unwrap_or("").chars().take(60).collect())))
        .collect();
    v.sort();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hand_made_active_and_important_snapshots_stay() {
        let doc = serde_json::json!({"root": [
            {"number": 0, "cleanup": ""}, {"number": 6, "type": "pre", "cleanup": "", "description": "mine"},
            {"number": 7, "type": "single", "cleanup": "number", "description": "made by hand"},
            {"number": 9, "type": "pre", "cleanup": "number", "active": true}, {"number": 8, "type": "pre", "cleanup": "number", "userdata": {"important": "yes"}},
            {"number": 12, "type": "post", "cleanup": "number", "description": "b"}, {"number": 11, "type": "pre", "cleanup": "number", "description": "a", "userdata": null},
            {"number": 13, "type": "pre", "cleanup": "number", "description": "not in the system log"}
        ]});
        assert_eq!(automatic(&doc, &[0, 6, 7, 8, 9, 11, 12]).iter().map(|s| s.0).collect::<Vec<_>>(), [11, 12]);
    }
}
