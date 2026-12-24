//! Rust toolchains. rustup itself belongs to pacman.
use super::*;
use crate::util::*;

/// (toolchain, installed version, newest version if it is another one) of every line of `rustup check`.
fn toolchains(answer: &str) -> Vec<(&str, Option<String>, Option<String>)> {
    let named = |l| str::split_once(l, " - ").filter(|(name, _)| ["stable", "beta", "nightly"].iter().any(|c| name.starts_with(c)));
    let versions = |(name, rest)| {
        let mut found = str::split(rest, " -> ").map(find_version);
        (name, found.next().flatten(), found.next().flatten())
    };
    answer.lines().filter_map(named).map(versions).collect()
}

/// `stable-x86_64-unknown-linux-gnu` is the stable one.
fn channel(toolchain: &str) -> &str {
    toolchain.split('-').next().unwrap_or(toolchain)
}

fn check() -> Result<String> {
    // It ends with 100 when there are updates.
    run(&["rustup", "check"], 40).map(|r| r.out)
}

/// What tells the toolchains apart. The only one of its channel is called by that, as it always was; of several each has its whole name.
fn keys<'a>(names: &[&'a str]) -> Vec<&'a str> {
    let alone = |name: &&str| names.iter().filter(|n| channel(n) == channel(name)).count() == 1;
    names.iter().map(|n| if alone(n) { channel(n) } else { n }).collect()
}

pub fn newest(key: &str) -> Result<String> {
    let answer = check()?;
    let all = toolchains(&answer);
    let at = keys(&all.iter().map(|(name, ..)| *name).collect::<Vec<_>>()).iter().position(|k| *k == key);
    at.map(|n| all[n].clone()).and_then(|(_, installed, newest)| newest.or(installed)).ok_or("Rust did not say which version is the newest.".into())
}

pub fn scan(ctx: &Ctx) -> Result<Vec<Item>> {
    if run(&["rustup", "--version"], 5).is_err() {
        return Ok(vec![]);
    }
    let answer = check()?;
    let home = run_ok(&["rustup", "show", "home"], 10).map(|h| PathBuf::from(h.trim())).unwrap_or_default();
    let all = toolchains(&answer);
    let keys = keys(&all.iter().map(|(name, ..)| *name).collect::<Vec<_>>());
    let mut items: Vec<Item> = all
        .into_iter()
        .zip(keys)
        .map(|((name, installed, new), key)| {
            let mut item = new_item("rustup", key, &if key == name { format!("Rust ({name})") } else { "Rust".into() });
            item.installed = installed;
            item.notes_url = Some("https://blog.rust-lang.org/releases/".into());
            item.actions = vec![Action::Update, Action::Rollback];
            item.undo = "The earlier version can be downloaded again.".into();
            item.in_use = ctx.running.iter().filter(|(n, ..)| n == "cargo" || n == "rustc").map(|(n, ..)| n.clone()).take(1).collect();
            // Both belong to a toolchain: without the second one rustup does not know which build it has.
            let files = [home.join("toolchains").join(name), home.join("update-hashes").join(name)];
            if files.iter().all(|f| f.exists()) {
                item.meta.extend([("toolchain", &files[0]), ("hash", &files[1])].map(|(k, f)| (k.to_owned(), f.display().to_string())));
                item.meta.insert(COPY.into(), "1".into());
            }
            if let Some(version) = new {
                item.meta.insert("notes".into(), "Projects that ask for a fixed Rust version keep using theirs.".into());
                item.meta.insert("latest_only".into(), "1".into());
                item.candidates = vec![Candidate { channel: channel_of(&version), published: released(&version), version }];
            }
            item
        })
        .collect();
    assess_all(&mut items, ctx);
    for i in &mut items {
        // The nightly one of today has the version number of yesterday's.
        if let (Status::Current, Some(new)) = (&i.status, i.candidates.first()) {
            i.status = Status::Available;
            i.advice = Advice::YourCall;
            i.target = Some(new.clone());
        }
    }
    Ok(items)
}

/// rustup itself only names the day the code was finished.
fn released(version: &str) -> Option<i64> {
    parse_time(catalog::github(&format!("repos/rust-lang/rust/releases/tags/{version}")).ok()?["published_at"].as_str()?)
}

pub fn plan(item: &Item, action: Action, target: Option<&Candidate>) -> Result<Plan> {
    let v = want(target)?;
    // By its whole name: "stable" alone is the one for this computer's own processor, also when only another one is installed.
    let name = item.meta.get("toolchain").and_then(|t| t.rsplit('/').next()).unwrap_or(key(item));
    let steps = match action {
        Action::Update => {
            let update = Step::Run { argv: strings(&["rustup", "update", name]), cwd: None };
            match (item.meta.get("toolchain"), item.meta.get("hash")) {
                (Some(t), Some(h)) => vec![Step::Backup { paths: vec![t.into(), h.into()] }, still_newest(item, v), update],
                _ => vec![still_newest(item, v), update],
            }
        }
        Action::Rollback => vec![
            Step::Run { argv: strings(&["rustup", "toolchain", "install", v]), cwd: None },
            Step::Run { argv: strings(&["rustup", "default", v]), cwd: None },
        ],
        _ => return Err("Not possible for Rust.".into()),
    };
    let toolchain = if action == Action::Update { name } else { v };
    let mut p = new_plan(item, action, Some(v.into()), steps);
    p.check = Some(Check { argv: strings(&["rustup", "run", toolchain, "rustc", "--version"]), contains: Some(v.into()), exit: 0 });
    if action == Action::Update {
        p.before = p.check.clone().map(|c| Check { contains: item.installed.clone(), ..c });
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_rustup_says() {
        let said = "stable-x86_64-unknown-linux-gnu - update available: 1.98.1 (48a229cea 2026-09-01) -> 1.100.1 (20ddd0171 2026-11-25)\n1.98.1-x86_64-unknown-linux-gnu - up to date: 1.98.1 (48a229cea 2026-09-01)\nnightly-x - up to date: 1.102.0-nightly (1 2026-12-20)\nrustup - Up to date : 1.29.0\n";
        assert_eq!(keys(&["stable-x86_64-unknown-linux-gnu", "nightly-x"]), ["stable", "nightly"]);
        // Two of one channel are two, or a copy of one would be made and the other one updated.
        assert_eq!(keys(&["stable-x86_64-unknown-linux-gnu", "beta-x", "stable-i686-unknown-linux-gnu"]), ["stable-x86_64-unknown-linux-gnu", "beta", "stable-i686-unknown-linux-gnu"]);
        assert_eq!(toolchains(said), [("stable-x86_64-unknown-linux-gnu", Some("1.98.1".into()), Some("1.100.1".into())), ("nightly-x", Some("1.102.0-nightly".into()), None)]);
    }
}
