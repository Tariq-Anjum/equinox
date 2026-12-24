//! Python tools installed with `uv tool`. The receipt keeps extras, pins and the Python version.
use super::*;
use crate::util::*;

#[derive(serde::Deserialize)]
struct Receipt {
    tool: Tool,
}
#[derive(serde::Deserialize)]
struct Tool {
    requirements: Vec<Requirement>,
    python: Option<String>,
}
#[derive(serde::Deserialize)]
struct Requirement {
    name: String,
    #[serde(default)]
    extras: Vec<String>,
    specifier: Option<String>,
    git: Option<String>,
}

pub fn scan(ctx: &Ctx) -> Result<Vec<Item>> {
    let root = PathBuf::from(run_ok(&["uv", "tool", "dir"], 10)?.trim());
    let list = run_ok(&["uv", "tool", "list"], 30)?;
    let tools: Vec<(&str, &str)> = list.lines().filter(|l| !l.starts_with('-')).filter_map(|l| l.split_once(" v")).collect();
    let mut items: Vec<Item> = std::thread::scope(|s| {
        let jobs: Vec<_> = tools.iter().map(|(n, v)| s.spawn(|| look_up(&root, n, v.trim(), ctx))).collect();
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

fn look_up(root: &std::path::Path, name: &str, version: &str, ctx: &Ctx) -> Item {
    let mut item = from_registry("uv", root, name, version, ctx);
    item.notes_url = Some(format!("https://pypi.org/project/{name}/#history"));
    let receipt = std::fs::read_to_string(root.join(name).join("uv-receipt.toml")).ok().and_then(|t| toml::from_str::<Receipt>(&t).ok());
    let Some(Receipt { tool }) = receipt else {
        item.meta.insert("problem".into(), "Its install record could not be read.".into());
        item.actions = vec![Action::Uninstall];
        return item;
    };
    let main = tool.requirements.iter().find(|r| r.name == name);
    if let Some(r) = main {
        let extras = if r.extras.is_empty() { String::new() } else { format!("[{}]", r.extras.join(",")) };
        item.meta.insert("spec".into(), format!("{name}{extras}"));
        if let Some(pin) = r.specifier.as_deref().filter(|s| s.starts_with("==")) {
            item.meta.insert("keep".into(), format!("It was installed fixed at version {}.", pin.trim_start_matches('=')));
        }
        if r.git.is_some() {
            item.meta.insert("git".into(), "1".into());
        }
    }
    item.meta.insert("with".into(), tool.requirements.iter().filter(|r| r.name != name).map(|r| r.name.clone()).collect::<Vec<_>>().join(" "));
    item.meta.insert("python".into(), tool.python.unwrap_or_default());
    match versions(name) {
        Ok((list, wants)) => {
            // Without a fixed one uv finds a Python that fits by itself.
            let python = item.meta["python"].clone();
            if is_version(&python) {
                item.meta.insert(REQUIRES.into(), wants.iter().map(|(v, range)| format!("{v}\tPython\t{range}\t{python}")).collect::<Vec<_>>().join("\n"));
            }
            item.candidates = list;
        }
        Err(e) => {
            item.meta.insert("problem".into(), e);
        }
    }
    item
}

/// The versions, and which Python each wants, if it says so.
type Versions = (Vec<Candidate>, Vec<(String, String)>);

fn versions(name: &str) -> Result<Versions> {
    let doc = get_json(&format!("https://pypi.org/pypi/{name}/json"))?;
    Ok(candidates(&doc))
}

fn candidates(doc: &serde_json::Value) -> Versions {
    let mut list: Vec<Candidate> = doc["releases"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(v, files)| is_version(v) && files.as_array().is_some_and(|f| f.iter().any(|f| f["yanked"] == false)))
        .map(|(v, files)| Candidate { version: v.clone(), channel: Rules::Python.channel(v), published: last_upload(files) })
        .collect();
    list.sort_by(|a, b| Rules::Python.compare(&b.version, &a.version));
    list.truncate(60);
    let wants = |c: &Candidate| Some((c.version.clone(), doc["releases"][&c.version][0]["requires_python"].as_str().filter(|r| !r.contains(['\t', '\n']))?.to_owned()));
    let wants = list.iter().filter_map(wants).collect();
    (list, wants)
}

/// uv picks the file, and one can be added to an old version at any time. So the newest one says how long the version is out.
fn last_upload(files: &serde_json::Value) -> Option<i64> {
    files.as_array()?.iter().map(|f| f["upload_time_iso_8601"].as_str().and_then(parse_time)).collect::<Option<Vec<_>>>()?.into_iter().max()
}

pub fn plan(item: &Item, action: Action, target: Option<&Candidate>) -> Result<Plan> {
    let name = key(item);
    if action == Action::Uninstall {
        let mut p = new_plan(item, action, None, vec![Step::Run { argv: strings(&["uv", "tool", "uninstall", name]), cwd: None }]);
        p.undo = "It can be installed again later.".into();
        return Ok(p);
    }
    let v = want(target)?;
    let meta = |k: &str| item.meta.get(k).map_or("", String::as_str);
    // Reinstalling keeps extras and crosses fixed versions, which `uv tool upgrade` would not.
    let mut argv = strings(&["uv", "tool", "install", "--force", &format!("{}=={v}", meta("spec"))]);
    for extra in meta("with").split_whitespace() {
        argv.extend(strings(&["--with", extra]));
    }
    if !meta("python").is_empty() {
        argv.extend(strings(&["--python", meta("python")]));
    }
    // A file can be added to this version after the check, and uv would take it. What it needs is not limited by this.
    if let Some(last) = target.and_then(|t| t.published) {
        let end = run_ok(&["date", "-u", "-d", &format!("@{}", last + 1), "+%FT%TZ"], 5)?;
        argv.extend(["--exclude-newer-package".into(), format!("{name}={}", end.trim())]);
    }
    if Rules::Python.channel(v) != Channel::Stable {
        argv.extend(strings(&["--prerelease", "allow"]));
    }
    let mut p = new_plan(item, action, Some(v.into()), vec![Step::Run { argv, cwd: None }]);
    if !meta("git").is_empty() {
        p.warnings.push("It was installed straight from GitHub. This changes it to the published package.".into());
    }
    p.check = Some(Check { argv: strings(&["uv", "tool", "list"]), contains: Some(format!("{name} v{v}")), exit: 0 });
    if action == Action::Update {
        p.before = p.check.clone().map(|c| Check { contains: item.installed.as_ref().map(|i| format!("{name} v{i}")), ..c });
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_version_names_its_python() {
        let file = |yanked: bool| serde_json::json!([{"yanked": yanked, "upload_time_iso_8601": "2026-12-01T00:00:00.123456Z", "requires_python": ">=3.12"}]);
        let (list, wants) = candidates(&serde_json::json!({"releases": {"1.0": file(false), "1.1": file(true), "1.2": []}}));
        assert_eq!((list.len(), wants), (1, vec![("1.0".into(), ">=3.12".into())]));
    }

    #[test]
    fn a_file_that_was_added_later_makes_a_version_young_again() {
        let file = |day: &str| serde_json::json!({"yanked": false, "upload_time_iso_8601": day});
        let of = |files: &[&str]| candidates(&serde_json::json!({"releases": {"1.0": files.iter().map(|d| file(d)).collect::<Vec<_>>()}})).0[0].published;
        let (first, later) = ("2026-12-01T00:00:00.123456Z", "2026-12-20T00:00:00.123456Z");
        assert_eq!((of(&[first]), of(&[first, later]), of(&[later, first])), (parse_time(first), parse_time(later), parse_time(later)));
        assert_eq!(of(&[first, "?"]), None);
        // In the order of PyPI: a second try of a finished version is newer, a test version is not.
        let doc = serde_json::json!({"releases": {"1.0": [file(first)], "1.0.post1": [file(first)], "1.0rc1": [file(first)], "1.0.dev3": [file(first)], "0.9": [file(first)]}});
        assert_eq!(candidates(&doc).0.iter().map(|c| c.version.as_str()).collect::<Vec<_>>(), ["1.0.post1", "1.0", "1.0rc1", "1.0.dev3", "0.9"]);
    }

    #[test]
    fn update_keeps_extras_and_python() {
        let mut i = new_item("uv", "docling-mcp", "docling-mcp");
        i.actions = vec![Action::Update];
        i.meta = [("spec", "docling-mcp[local]"), ("python", "3.13"), ("with", "")].map(|(k, v)| (k.into(), v.into())).into();
        let command = |published: Option<i64>| {
            let c = Candidate { version: "3.5.1".into(), channel: Channel::Stable, published };
            let Step::Run { argv, .. } = &plan(&i, Action::Update, Some(&c)).unwrap().steps[0] else { panic!() };
            argv.join(" ")
        };
        assert_eq!(command(None), "uv tool install --force docling-mcp[local]==3.5.1 --python 3.13");
        // Only files that were there at the check, up to the second of the last one.
        assert_eq!(command(parse_time("2026-12-01T10:00:59.962271Z")), "uv tool install --force docling-mcp[local]==3.5.1 --python 3.13 --exclude-newer-package docling-mcp=2026-12-01T10:01:00Z");
    }
}
