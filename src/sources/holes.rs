//! Known security holes of what is installed. Looked up by the app and confirmed by somebody other than the maker, so no release and no model can claim one.
//! Only public names and version numbers are asked about.
use super::*;
use crate::util::*;
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// One hole of the installed version, as a line of `Item::meta[HOLES]`.
fn line(ranges: &str, who: &str, what: &str) -> String {
    let what: String = what.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("{ranges}\t{who}\t{}", crate::assistant::clean(&what, 160))
}

/// The kind of package, as the list at osv.dev names it, and its exact name. That list also has everything GitHub reviewed (compared on 2026-12-23).
/// A name that only looks like it could be another program's, so a hand-installed tool has one only when the catalog names it.
fn package(item: &Item) -> Option<(&str, &str)> {
    match item.source.as_str() {
        "npm" => Some(("npm", key(item))),
        "uv" => Some(("PyPI", key(item))),
        "tool" => item.meta.get(PACKAGE)?.split_once(':'),
        _ => None,
    }
}

/// Fills in `HOLES` for everything that has a newer version. A name its public store does not know has none, so it is not asked about either.
pub fn look_up(items: &mut [Item]) {
    std::thread::scope(|s| {
        for item in items {
            s.spawn(|| {
                let Some(installed) = item.installed.as_deref().filter(|i| item.candidates.iter().any(|c| item.rules().compare(&c.version, i).is_gt())) else { return };
                let Some((kind, name)) = package(item) else { return };
                let question = json!({"package": {"name": name, "ecosystem": kind}, "version": installed});
                // shortcut: only the first page of the answer; a version with hundreds of known holes would need the next ones too.
                let found = ask_json("https://api.osv.dev/v1/query", &question).map(|a| from_osv(&a, kind, name, installed));
                if let Ok(found) = found {
                    item.meta.insert(HOLES.into(), found.join("\n"));
                }
            });
        }
    });
}

/// Every range of versions that an entry lists for this package, written as `HOLES` has them. `None`: something in it cannot be read.
fn ranges(hole: &Value, kind: &str, name: &str) -> Option<String> {
    let own: Vec<&Value> = hole["affected"].as_array()?.iter().filter(|a| a["package"]["ecosystem"] == kind && a["package"]["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(name))).collect();
    let plain = |v: &str| v.starts_with(|c: char| c.is_ascii_digit()) && v.chars().all(|c| c.is_ascii_alphanumeric() || ".-+_:~".contains(c));
    let mut all: Vec<String> = vec![];
    // Those of the kind GIT name states of the source instead of versions.
    for range in own.iter().flat_map(|a| a["ranges"].as_array().into_iter().flatten()).filter(|r| r["type"] != "GIT") {
        let mut events = vec![];
        for e in range["events"].as_array()? {
            let kinds = [("fixed", 0), ("introduced", 1), ("last_affected", 2)];
            let (version, what) = kinds.iter().find_map(|(k, n)| Some((e[*k].as_str()?, *n)))?;
            events.push((version, what));
        }
        if !events.iter().all(|(v, _)| plain(v)) {
            return None;
        }
        // They can stand in any order.
        events.sort_by(|a, b| Rules::of(kind).compare(a.0, b.0).then(a.1.cmp(&b.1)));
        let mut from = None;
        for (version, what) in events {
            match what {
                1 => from = from.or(Some(version)),
                _ => all.extend(from.take().map(|f| format!("{f}<{}{version}", if what == 2 { "=" } else { "" }))),
            }
        }
        all.extend(from.map(|f| format!("{f}<")));
    }
    // Some also list single versions.
    for v in own.iter().flat_map(|a| a["versions"].as_array().into_iter().flatten()).filter_map(Value::as_str).filter(|v| plain(v)) {
        if !policy::affected(Rules::of(kind), &all.join(" "), v) {
            all.push(format!("{v}<={v}"));
        }
    }
    Some(all.join(" "))
}

/// Only what GitHub's own people reviewed or the Python community's list has. Holes without a version that closes them are no reason to update.
fn from_osv(answer: &Value, kind: &str, name: &str, installed: &str) -> Vec<String> {
    let mut found = BTreeSet::new();
    let mut seen: Vec<&str> = vec![];
    for hole in answer["vulns"].as_array().into_iter().flatten() {
        let id = hole["id"].as_str().unwrap_or("");
        let who = match id {
            _ if hole.get("withdrawn").is_some_and(|w| !w.is_null()) => continue,
            _ if id.starts_with("GHSA-") && hole["database_specific"]["github_reviewed"] == true => "GitHub",
            _ if id.starts_with("PYSEC-") => "the Python community",
            _ => continue,
        };
        // The same one stands in several lists.
        let names: Vec<&str> = hole["aliases"].as_array().into_iter().flatten().filter_map(Value::as_str).chain([id]).collect();
        if names.iter().any(|n| seen.contains(n)) {
            continue;
        }
        let Some(ranges) = ranges(hole, kind, name).filter(|r| policy::affected(Rules::of(kind), r, installed)) else { continue };
        if policy::repairs(Rules::of(kind), &ranges).any(|v| is_version(v) && Rules::of(kind).compare(v, installed).is_gt()) {
            seen.extend(names);
            let what = hole["summary"].as_str().or(hole["details"].as_str()).unwrap_or("no description");
            found.insert(line(&ranges, who, what));
        }
    }
    found.into_iter().collect()
}

/// For system packages: what Arch Linux says it closed between the installed and the new version. `details`: `name old -> new`.
/// `order` compares two versions the way pacman does.
pub fn in_system(issues: &Value, details: &[String], order: &dyn Fn(&str, &str) -> Option<std::cmp::Ordering>) -> Vec<String> {
    let changes: Vec<[&str; 3]> = details.iter().filter_map(|l| if let [name, old, "->", new] = l.split(' ').collect::<Vec<_>>()[..] { Some([name, old, new]) } else { None }).collect();
    let mut found = BTreeSet::new();
    for issue in issues.as_array().into_iter().flatten().filter(|i| i["status"] == "Fixed") {
        let Some(by) = issue["fixed"].as_str() else { continue };
        let named = |name: &str| issue["packages"].as_array().is_some_and(|p| p.iter().any(|p| p == name));
        for [name, old, new] in changes.iter().filter(|c| named(c[0])) {
            if order(old, by).is_some_and(|o| o.is_lt()) && order(by, new).is_some_and(|o| o.is_le()) {
                found.insert(line("", "Arch Linux", &format!("{name}, {}", issue["type"].as_str().unwrap_or("unknown"))));
            }
        }
    }
    found.into_iter().collect()
}

/// `in_system` for real.
pub fn of_system(details: &[String]) -> Result<Vec<String>> {
    let issues = get_json("https://security.archlinux.org/issues/all.json")?;
    let order = |a: &str, b: &str| run_ok(&["/usr/bin/vercmp", a, b], 5).ok()?.trim().parse::<i32>().ok().map(|n| n.cmp(&0));
    Ok(in_system(&issues, details, &order))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn osv(id: &str, package: &str, events: Value, reviewed: bool) -> Value {
        json!({"id": id, "summary": format!("Hole\n{id}"), "aliases": [format!("CVE-{}", &id[id.len() - 1..])], "database_specific": {"github_reviewed": reviewed},
            "affected": [{"package": {"ecosystem": "npm", "name": package}, "ranges": [{"type": "SEMVER", "events": events}]}]})
    }

    #[test]
    fn only_reviewed_holes_of_this_version_count() {
        let range = |from: &str, to: &str| json!([{"introduced": from}, {"fixed": to}]);
        let mut withdrawn = osv("GHSA-5", "x", range("0", "9.0.0"), true);
        withdrawn["withdrawn"] = "2026-12-01T00:00:00Z".into();
        let doc = json!({"vulns": [
            osv("GHSA-1", "x", range("0", "1.2.0"), true), osv("GHSA-2", "x", range("0", "9.0.0"), false), osv("GHSA-3", "other", range("0", "9.0.0"), true),
            osv("GHSA-4", "x", range("1.1.0", "9.0.0"), true), withdrawn, osv("GHSA-6", "x", json!([{"introduced": "0"}]), true), osv("MAL-7", "x", range("0", "9.0.0"), true),
            osv("PYSEC-8", "x", json!([{"introduced": "0"}, {"fixed": "0.5.0"}, {"introduced": "0.9.0"}, {"fixed": "1.0.5"}]), false), osv("PYSEC-1", "x", range("0", "1.2.0"), false),
        ]});
        assert_eq!(from_osv(&doc, "npm", "x", "1.0.0"), ["0<0.5.0 0.9.0<1.0.5\tthe Python community\tHole PYSEC-8", "0<1.2.0\tGitHub\tHole GHSA-1"]);
        assert!(from_osv(&doc, "npm", "x", "9.0.0").is_empty() && from_osv(&json!({}), "npm", "x", "1.0.0").is_empty());
    }

    #[test]
    fn every_range_of_an_entry_counts() {
        let of = |events: Value| from_osv(&json!({"vulns": [osv("GHSA-1", "x", events, true)]}), "npm", "x", "1.0.0");
        // Repaired in 1.0.3, back in 1.1.0, repaired again in 1.1.2; the events in any order.
        let lines = of(json!([{"fixed": "1.1.2"}, {"introduced": "1.1.0"}, {"introduced": "0"}, {"fixed": "1.0.3"}]));
        assert_eq!(lines, ["0<1.0.3 1.1.0<1.1.2\tGitHub\tHole GHSA-1"]);
        let mut item = new_item("npm", "x", "x");
        item.meta.insert(HOLES.into(), lines.join("\n"));
        let closes = |v: &str| !policy::closed(&item, v).is_empty();
        assert!(closes("1.0.3") && closes("1.0.9") && closes("1.1.2") && !closes("1.0.2") && !closes("1.1.0") && !closes("1.1.1"));
        // Never repaired after it came back, or only the last bad one is known.
        assert_eq!(of(json!([{"introduced": "0"}, {"fixed": "1.0.3"}, {"introduced": "2.0.0"}])), ["0<1.0.3 2.0.0<\tGitHub\tHole GHSA-1"]);
        assert_eq!(of(json!([{"introduced": "0"}, {"fixed": "1.0.3"}, {"introduced": "2.0.0"}, {"last_affected": "2.0.4"}])), ["0<1.0.3 2.0.0<=2.0.4\tGitHub\tHole GHSA-1"]);
        // Nobody names a repair, or the one named is bad itself.
        assert!(of(json!([{"introduced": "0"}, {"last_affected": "1.0.3"}])).is_empty());
        // What cannot be read is no confirmation.
        assert!(of(json!([{"introduced": "0"}, {"fixed": "1.0.3"}, {"introduced": "x y"}])).is_empty() && of(json!([{"introduced": "0"}, {"fixed": "1.0.3"}, {"other": "2.0.0"}])).is_empty());
        let mut two = osv("GHSA-1", "x", json!([{"introduced": "0"}, {"fixed": "1.0.3"}]), true);
        two["affected"].as_array_mut().unwrap().push(json!({"package": {"ecosystem": "npm", "name": "x"}, "versions": ["1.0.1", "1.0.3"], "ranges": [{"type": "GIT", "events": [{"introduced": "0"}, {"fixed": "c0ffee"}]}]}));
        assert!(from_osv(&json!({"vulns": [two.clone()]}), "npm", "x", "1.0.0").is_empty());
        two["affected"][1]["versions"] = json!(["1.0.5"]);
        assert_eq!(from_osv(&json!({"vulns": [two]}), "npm", "x", "1.0.0"), ["0<1.0.3 1.0.5<=1.0.5\tGitHub\tHole GHSA-1"]);
    }

    #[test]
    fn only_the_exact_package_is_looked_up() {
        let of = |source: &str, key: &str, meta: &[(&str, &str)]| {
            let mut i = new_item(source, key, key);
            i.meta = meta.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect();
            package(&i).map(|(kind, name)| format!("{kind} {name}"))
        };
        assert_eq!(of("npm", "@a/b", &[]).as_deref(), Some("npm @a/b"));
        assert_eq!(of("uv", "b", &[]).as_deref(), Some("PyPI b"));
        assert_eq!(of("tool", "pi", &[(FEED, "github:earendil-works/pi"), (PACKAGE, "npm:@earendil-works/pi-coding-agent")]).as_deref(), Some("npm @earendil-works/pi-coding-agent"));
        // A repository alone names none, and neither do the others.
        assert_eq!((of("tool", "pi", &[(FEED, "github:earendil-works/pi")]), of("rustup", "stable", &[]), of("flatpak", "x", &[])), (None, None, None));
        // The same hole of another package whose name holds this one, or of another kind of the same name.
        let entry = |kind: &str, name: &str| json!({"vulns": [{"id": "GHSA-1", "database_specific": {"github_reviewed": true}, "affected": [{"package": {"ecosystem": kind, "name": name}, "ranges": [{"type": "SEMVER", "events": [{"introduced": "0"}, {"fixed": "1.0.3"}]}]}]}]});
        let found = |kind: &str, name: &str| from_osv(&entry(kind, name), "npm", "pi", "1.0.0").len();
        assert_eq!((found("npm", "pi"), found("npm", "pi-mail"), found("npm", "@x/pi"), found("PyPI", "pi")), (1, 0, 0, 0));
    }

    #[test]
    #[ignore = "uses the network"]
    fn the_real_lists_know_old_versions() {
        let old = |source: &str, key: &str, feed: &str, installed: &str, new: &str| {
            let mut i = new_item(source, key, key);
            i.installed = Some(installed.into());
            i.candidates = vec![Candidate { version: new.into(), channel: Channel::Stable, published: None }];
            i.meta.insert(FEED.into(), feed.into());
            i
        };
        let mut items = [old("npm", "@anthropic-ai/claude-code", "", "1.0.0", "2.1.0"), old("uv", "jupyterlab", "", "4.0.0", "4.5.0"), old("npm", "@openai/codex", "", "0.3.0", "0.178.0"), old("npm", "left-pad", "", "1.2.0", "1.3.0")];
        look_up(&mut items);
        let lines = items.map(|i| i.meta[HOLES].lines().count());
        assert!(lines[..3].iter().all(|n| *n > 0) && lines[3] == 0, "{lines:?}");
        assert!(!of_system(&strings(&["vim 8.0-1 -> 9.2-1", "openssl 1.1.1-1 -> 3.6.0-1"])).unwrap().is_empty());
    }

    #[test]
    fn arch_names_what_the_system_update_closes() {
        let issue = |package: &str, status: &str, fixed: Value| json!({"packages": [package], "status": status, "fixed": fixed, "type": "arbitrary code execution"});
        let issues = json!([issue("vim", "Fixed", "9.1-2".into()), issue("vim", "Vulnerable", Value::Null), issue("mesa", "Fixed", "1-1".into()), issue("curl", "Fixed", "9-1".into()), issue("zsh", "Not affected", "2-1".into())]);
        let details = strings(&["vim 9.1-1 -> 9.1-3", "mesa 2-1 -> 3-1", "curl 7-1 -> 8-1", "zsh 1-1 -> 3-1", "New: vim 9.1-3"]);
        assert_eq!(in_system(&issues, &details, &|a, b| Some(a.cmp(b))), ["\tArch Linux\tvim, arbitrary code execution"]);
        assert!(in_system(&issues, &details, &|_, _| None).is_empty());
    }
}
