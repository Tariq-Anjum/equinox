//! Global npm tools. Versions come from the registry's own dates, because "latest" can be a test version.
use super::*;
use crate::util::*;
use serde_json::Value;

pub fn scan(ctx: &Ctx) -> Result<Vec<Item>> {
    let root = PathBuf::from(run_ok(&["npm", "root", "-g"], 20)?.trim());
    let list: Value = serde_json::from_str(&run(&["npm", "ls", "-g", "--depth=0", "--json"], 30)?.out).map_err(|_| "npm gave an unexpected answer.")?;
    let packages: Vec<(String, String)> = list["dependencies"]
        .as_object()
        .map(|d| d.iter().map(|(n, v)| (n.clone(), v["version"].as_str().unwrap_or("").to_owned())).collect())
        .unwrap_or_default();
    let node = run_ok(&["node", "--version"], 10).ok().and_then(|v| find_version(&v)).unwrap_or_default();
    let mut items: Vec<Item> = std::thread::scope(|s| {
        let jobs: Vec<_> = packages.iter().map(|(name, version)| s.spawn(|| look_up(&root, name, version, &node, ctx))).collect();
        jobs.into_iter().filter_map(|j| j.join().ok()).collect()
    });
    assess_all(&mut items, ctx);
    for i in &mut items {
        if let Some(why) = i.meta.get("problem") {
            i.status = Status::CannotCheck(why.clone());
        }
    }
    Ok(items)
}

fn look_up(root: &std::path::Path, name: &str, version: &str, node: &str, ctx: &Ctx) -> Item {
    let mut item = from_registry("npm", root, name, version, ctx);
    match registry(name) {
        Ok(doc) => {
            item.candidates = candidates(&doc);
            if !node.is_empty() {
                item.meta.insert(REQUIRES.into(), engines(&doc, &item.candidates, node));
            }
        }
        Err(e) => {
            item.meta.insert("problem".into(), e);
        }
    }
    item.notes_url = Some(format!("https://www.npmjs.com/package/{name}?activeTab=versions"));
    item
}

pub fn versions(name: &str) -> Result<Vec<Candidate>> {
    registry(name).map(|doc| candidates(&doc))
}

fn registry(name: &str) -> Result<Value> {
    get_json(&format!("https://registry.npmjs.org/{}", name.replace('/', "%2f")))
}

/// Lines of `REQUIRES`: which Node.js each version wants.
fn engines(doc: &Value, list: &[Candidate], node: &str) -> String {
    let wants = |c: &Candidate| doc["versions"][&c.version]["engines"]["node"].as_str().filter(|r| !r.contains(['\t', '\n'])).map(|r| format!("{}\tNode.js\t{r}\t{node}", c.version));
    list.iter().filter_map(wants).collect::<Vec<_>>().join("\n")
}

fn candidates(doc: &Value) -> Vec<Candidate> {
    let latest = doc["dist-tags"]["latest"].as_str().unwrap_or("");
    let mut list: Vec<Candidate> = doc["versions"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(v, meta)| is_version(v) && meta.get("deprecated").is_none())
        // Some packages publish one extra "version" per platform.
        .filter(|(v, _)| !["linux", "darwin", "win32"].iter().any(|p| v.contains(p)))
        .map(|(v, _)| Candidate { version: v.clone(), channel: Rules::Npm.channel(v), published: doc["time"][v].as_str().and_then(parse_time) })
        // A stable-looking version above "latest" was not released to everyone.
        .filter(|c| c.channel != Channel::Stable || Rules::Npm.channel(latest) != Channel::Stable || Rules::Npm.compare(&c.version, latest).is_le())
        .collect();
    list.sort_by(|a, b| Rules::Npm.compare(&b.version, &a.version));
    list.truncate(60);
    list
}

pub fn plan(item: &Item, action: Action, target: Option<&Candidate>) -> Result<Plan> {
    let name = key(item);
    if action == Action::Uninstall {
        let mut p = new_plan(item, action, None, vec![Step::Run { argv: strings(&["npm", "uninstall", "-g", name]), cwd: None }]);
        p.undo = "It can be installed again later. Its settings stay on the computer.".into();
        return Ok(p);
    }
    let v = want(target)?;
    let mut p = new_plan(item, action, Some(v.into()), vec![Step::Run { argv: strings(&["npm", "install", "-g", &format!("{name}@{v}")]), cwd: None }]);
    p.check = Some(Check { argv: strings(&["npm", "ls", "-g", "--depth=0", name]), contains: Some(format!("{name}@{v}")), exit: 0 });
    if action == Action::Update {
        p.before = p.check.clone().map(|c| Check { contains: item.installed.as_ref().map(|i| format!("{name}@{i}")), ..c });
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_answer_becomes_sorted_channels() {
        let doc = serde_json::json!({
            "dist-tags": {"latest": "1.2.0"},
            "versions": {"1.1.0": {}, "1.2.0": {"engines": {"node": ">=22"}}, "1.3.0": {}, "1.3.0-beta.1": {}, "1.2.0-linux-x64": {}, "1.1.5": {"deprecated": "bad"}},
            "time": {"1.2.0": "2026-12-01T00:00:00.000Z"}
        });
        let c = candidates(&doc);
        assert_eq!(c.iter().map(|c| c.version.as_str()).collect::<Vec<_>>(), ["1.3.0-beta.1", "1.2.0", "1.1.0"]);
        assert!(c[1].published.is_some());
        assert_eq!(engines(&doc, &c, "26.1.0"), "1.2.0\tNode.js\t>=22\t26.1.0");
        // A number behind the `-` is a test version too, and older than the finished one.
        let doc = serde_json::json!({"dist-tags": {"latest": "1.2.0"}, "versions": {"1.2.0-1": {}, "1.2.0-10": {}, "1.2.0": {}, "1.2.0-pre": {}, "1.3.0-0": {}}});
        let c = candidates(&doc);
        assert_eq!(c.iter().map(|c| (c.version.as_str(), c.channel == Channel::Stable)).collect::<Vec<_>>(), [("1.3.0-0", false), ("1.2.0", true), ("1.2.0-pre", false), ("1.2.0-10", false), ("1.2.0-1", false)]);
    }
}
