//! Decides which version to suggest, how risky it is and what to advise. Pure functions.
use crate::model::*;
use crate::util::{Rules, fits, is_version};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::PathBuf;

const DAY: i64 = 86_400;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub holds: Vec<String>,
    /// Item id to the one version to hide.
    pub skipped: BTreeMap<String, String>,
    pub channels: BTreeMap<String, Channel>,
    pub assistant: Settings,
    pub folders: Folders,
    /// Servers of git folders the owner said yes to, exactly as in their addresses.
    pub servers: Vec<String>,
}

/// Where the search for git folders also goes, and where it does not.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Folders {
    pub also: Vec<PathBuf>,
    pub not: Vec<PathBuf>,
}

/// So long is out whatever is offered, so that broken or hijacked releases are found by others first. Less only for the confirmed repair of a hole.
const SOONEST: i64 = 3;

/// How many days a version has to be out before it runs by itself. `repair`: somebody other than its maker names exactly this version as the repair of a hole.
/// Without that a "critical" is only the maker's word.
fn floor_days(importance: Importance, repair: bool) -> i64 {
    match importance {
        Importance::Critical if repair => 0,
        Importance::Critical | Importance::Important => SOONEST,
        Importance::Normal | Importance::None => 7,
    }
}

/// Why a version that came out at `published` should wait a little. `None`: it has been out for that many days.
fn too_new(version: &str, published: i64, days: i64, now: i64) -> Option<String> {
    let old = (now - published) / DAY;
    (old < days).then(|| {
        let old = match old {
            ..=0 => "a few hours".into(),
            1 => "1 day".into(),
            d => format!("{d} days"),
        };
        format!("Version {version} is only {old} old. Waiting {days} days lets others find problems first.")
    })
}

/// Whether a version is in one of the ranges, written as in `HOLES`.
pub fn affected(rules: Rules, ranges: &str, version: &str) -> bool {
    let compare = |a: &str, b: &str| rules.compare(a, b);
    ranges.split_whitespace().any(|r| {
        let (from, to) = r.split_once('<').unwrap_or(("0", r));
        let before_end = match to.strip_prefix('=') {
            Some(last) => compare(version, last).is_le(),
            None => to.is_empty() || compare(version, to).is_lt(),
        };
        before_end && (from == "0" || compare(version, from).is_ge())
    })
}

/// The versions these ranges name as the repair. One that is in another range itself repairs nothing.
pub fn repairs(rules: Rules, ranges: &str) -> impl Iterator<Item = &str> {
    let ends = ranges.split_whitespace().map(|r| r.split_once('<').map_or(r, |(_, to)| to));
    ends.filter(move |v| !v.is_empty() && !v.starts_with('=') && !affected(rules, ranges, v))
}

/// The confirmed holes of the installed version: which versions have it, who confirms it, and what it is.
fn holes(item: &Item) -> impl Iterator<Item = (&str, &str, &str)> {
    let lines = item.meta.get(HOLES).into_iter().flat_map(|h| h.lines());
    lines.filter_map(|l| if let [ranges, who, what] = l.split('\t').collect::<Vec<_>>()[..] { Some((ranges, who, what)) } else { None })
}

/// The confirmed holes of the installed version that `version` closes: who confirms it, and what it is.
pub fn closed<'a>(item: &'a Item, version: &str) -> Vec<(&'a str, &'a str)> {
    holes(item).filter(|(ranges, ..)| !affected(item.hole_rules(), ranges, version)).map(|(_, who, what)| (who, what)).collect()
}

/// Whether exactly this version is the confirmed repair of a hole. A later one contains the repair too, but nobody else has looked at that one.
fn is_repair(item: &Item, version: &str) -> bool {
    holes(item).any(|(ranges, ..)| repairs(item.hole_rules(), ranges).any(|v| v == version))
}

/// The one of the newer versions (newest first) to suggest: of those that are out long enough or a confirmed repair, one that closes the most holes.
fn offered<'a>(item: &Item, newer: &[&'a Candidate], latest_only: bool, now: i64) -> &'a Candidate {
    let old_enough = |c: &Candidate| c.published.is_some_and(|p| too_new(&c.version, p, SOONEST, now).is_none());
    let closes = |c: &Candidate| closed(item, &c.version).len();
    let mut good = newer[..if latest_only { 1 } else { newer.len() }].to_vec();
    good.retain(|c| old_enough(c) || c.published.is_some() && is_repair(item, &c.version));
    let most = good.iter().map(|c| closes(c)).max();
    good.retain(|c| Some(closes(c)) == most);
    good.iter().find(|c| old_enough(c)).or(good.last()).unwrap_or(&newer[0])
}

/// The same in a sentence for the owner.
pub fn closes(item: &Item, version: &str) -> Option<String> {
    let all = closed(item, version);
    let (who, what) = all.first()?;
    let more = if all.len() > 1 { format!(" And {} more.", all.len() - 1) } else { String::new() };
    Some(format!("It closes a security hole of your version, confirmed by {who}: {}.{more}", what.trim_end_matches('.')))
}

/// Safest channel that has anything, or the channel already in use when it is ahead of every stable version.
fn default_channel(item: &Item) -> Channel {
    let safest = item.candidates.iter().map(|c| c.channel).min().unwrap_or(Channel::Stable);
    let Some(installed) = &item.installed else { return safest };
    let newest_safe = item.candidates.iter().find(|c| c.channel == safest);
    match newest_safe {
        Some(c) if item.rules().compare(installed, &c.version) == Ordering::Greater => item.rules().channel(installed).max(safest),
        _ => safest,
    }
}

/// Fills target, status, stage, risk, advice and reasons. Needs `candidates` (newest first) and `installed`.
/// Reads these facts from `meta`: notes, keep, careful, latest_only, breaking (`version|text` lines).
pub fn assess(item: &mut Item, prefs: &Prefs, now: i64) {
    let fact = |k: &str| item.meta.get(k).cloned().unwrap_or_default();
    let (notes, keep, careful, latest_only) =
        (fact("notes"), fact("keep"), !fact("careful").is_empty(), !fact("latest_only").is_empty());
    let rules = item.rules();
    let mut reasons: Vec<String> = notes.lines().map(str::to_owned).collect();
    item.channel = prefs.channels.get(&item.id).copied().unwrap_or_else(|| default_channel(item));
    item.target = None;
    item.stage = Stage::Everyday;
    item.risk = Risk::Low;

    let Some(installed) = item.installed.clone() else {
        item.status = Status::CannotCheck("The installed version could not be read.".into());
        item.advice = Advice::Nothing;
        item.reasons = reasons;
        return;
    };
    let skipped = prefs.skipped.get(&item.id);
    let newer: Vec<&Candidate> = item
        .candidates
        .iter()
        .filter(|c| c.channel <= item.channel && Some(&c.version) != skipped)
        .filter(|c| rules.compare(&c.version, &installed) == Ordering::Greater)
        .collect();
    let Some(newest) = newer.first().copied() else {
        item.status = Status::Current;
        item.advice = Advice::Nothing;
        item.reasons = reasons;
        return;
    };
    let too_new = |c: &Candidate| c.published.map(|p| too_new(&c.version, p, SOONEST, now));
    let target = offered(item, &newer, latest_only, now).clone();

    item.status = Status::Available;
    item.advice = Advice::Update;
    match too_new(&target) {
        None => {
            item.risk = Risk::Careful;
            item.advice = Advice::YourCall;
            reasons.push("The release date is not known.".into());
        }
        Some(Some(why)) if !is_repair(item, &target.version) => {
            item.advice = Advice::Wait;
            reasons.push(why);
        }
        _ if target.version != newest.version && too_new(newest) != Some(None) => reasons.push(format!("{} is newer but very fresh, so the one that has been out longer is suggested.", newest.version)),
        _ => {}
    }
    reasons.extend(closes(item, &target.version));
    if target.channel != Channel::Stable {
        // Whoever chose test versions, or has one already, gets the next one like any other update.
        let chosen = prefs.channels.get(&item.id).copied().max(Some(rules.channel(&installed)));
        if chosen < Some(target.channel) {
            item.stage = Stage::Decide;
            item.risk = Risk::Careful;
            if item.advice == Advice::Update {
                item.advice = Advice::YourCall;
            }
        }
        let stable_exists = item.candidates.iter().any(|c| c.channel == Channel::Stable);
        reasons.push(format!(
            "This is a test version ({}).{}",
            target.channel.label().to_lowercase(),
            if stable_exists { "" } else { " The maker has not published a stable one yet." }
        ));
    }
    if careful {
        item.risk = item.risk.max(Risk::Careful);
    }
    for line in fact("breaking").lines() {
        if let Some((at, text)) = line.split_once('|')
            && rules.compare(&installed, at) == Ordering::Less
            && rules.compare(&target.version, at) != Ordering::Less
        {
            item.stage = Stage::Decide;
            item.risk = Risk::Danger;
            if item.advice == Advice::Update {
                item.advice = Advice::YourCall;
            }
            reasons.push(text.to_owned());
        }
    }
    if !keep.is_empty() {
        item.stage = Stage::Decide;
        item.risk = item.risk.max(Risk::Careful);
        item.advice = Advice::Keep;
        reasons.push(keep);
    }
    item.target = Some(target);
    item.reasons = reasons;
}

/// Applies to every item, also those that do not use `assess`.
pub fn finish(item: &mut Item, prefs: &Prefs) {
    if prefs.holds.contains(&item.id) {
        item.status = Status::Held;
        item.advice = Advice::Keep;
        item.reasons.insert(0, "You asked to keep this version.".into());
    } else if !item.in_use.is_empty() && item.status == Status::Available && item.advice != Advice::Keep {
        item.advice = Advice::FixFirst;
        item.reasons.insert(0, "It is running now. Close it before updating.".into());
    } else if item.status == Status::Available && item.advice == Advice::Update && newest_only(item) {
        // The last reason is the one a list shows.
        item.reasons.push(NEWEST_ONLY.into());
    }
}

/// How long an opinion counts.
pub fn is_fresh(o: &Opinion, now: i64) -> bool {
    let days = if o.verdict == Verdict::Fine { 3 } else { 1 };
    (0..days * DAY).contains(&(now - o.at))
}

/// One check for updates with everything that is known about it. What may run depends on all of it, because updates can need each other.
pub struct Known<'a> {
    pub items: &'a [Item],
    /// By item id.
    pub opinions: &'a BTreeMap<String, Opinion>,
    /// The owner's setting.
    pub approve: bool,
    /// The history of this app.
    pub past: &'a [Transaction],
    pub now: i64,
}

/// Why an update does not run by itself, in plain words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub why: String,
    /// There is nothing to decide: it is too new, or there is nothing in it for the owner.
    pub can_wait: bool,
}

/// The only place that decides what may run without a tick by the owner.
pub fn may_run(item: &Item, all: &Known) -> std::result::Result<(), Held> {
    // Only what is part of the check, exactly as it is there, was looked at.
    if !all.items.iter().any(|i| i.id == item.id && i.status == item.status && i.target == item.target && i.change() == item.change()) {
        return Err(Held { why: "It is not part of this check any more.".into(), can_wait: false });
    }
    held_back(all).remove(item.id.as_str()).map_or(Ok(()), Err)
}

/// An update nothing of its own speaks against, with its opinion and the ids of what it needs.
type Good<'a> = (&'a Item, &'a Opinion, Vec<&'a str>);

/// Everything that does not run by itself, by id.
fn held_back<'a>(all: &Known<'a>) -> BTreeMap<&'a str, Held> {
    let (mut good, mut held): (BTreeMap<&str, Good>, BTreeMap<&str, Held>) = Default::default();
    for item in all.items {
        match fine_by_itself(item, all).and_then(|o| Ok((item, o, needed(item, Some(o), all.items)?))) {
            Ok(g) => drop(good.insert(&item.id, g)),
            Err(why) => drop(held.insert(&item.id, Held { why, can_wait: item.advice == Advice::Wait })),
        }
    }
    // Whatever goes can take others along, so it is looked at again until nothing goes any more. What is left needs only what is left too:
    // of those that need each other all run or none.
    loop {
        let worth = worth(&good);
        let out: Vec<(&str, Held)> = good.iter().filter_map(|(id, g)| Some((*id, not_yet(g, worth[id], &held, all)?))).collect();
        if out.is_empty() {
            return held;
        }
        for (id, why) in out {
            good.remove(id);
            held.insert(id, why);
        }
    }
}

/// What each is worth: its own importance, or the higher one of what needs it. Only of what may run itself, so nothing else can lend any.
fn worth<'a>(good: &BTreeMap<&'a str, Good<'a>>) -> BTreeMap<&'a str, Importance> {
    let mut worth: BTreeMap<&str, Importance> = good.iter().map(|(id, (_, o, _))| (*id, o.importance)).collect();
    loop {
        let before = worth.clone();
        for (id, (.., needs)) in good {
            for n in needs {
                let higher = before[id];
                worth.entry(n).and_modify(|w| *w = higher.max(*w));
            }
        }
        if worth == before {
            return worth;
        }
    }
}

/// The rules and the opinion on this one alone.
fn fine_by_itself<'a>(item: &Item, all: &Known<'a>) -> Result<&'a Opinion> {
    if !all.approve {
        return Err("Automatic approval is switched off, so you decide.".into());
    }
    rules_allow(item, all.past)?;
    let o = all.opinions.get(&item.id).ok_or("The assistant has not given an opinion.")?;
    let why = match o {
        _ if o.about != item.change() => "The update changed after the assistant looked at it.",
        _ if o.verdict == Verdict::Wait => "The assistant says to wait.",
        _ if o.verdict == Verdict::Stop => "The assistant advises against it.",
        _ if !is_fresh(o, all.now) => "The assistant's opinion is too old.",
        _ if !o.read => NOTHING_READ,
        _ => return Ok(o),
    };
    Err(why.into())
}

pub const NOTHING_IN_IT: &str = "There is nothing in it for you.";
const NOTHING_READ: &str = "Its maker's update log could not be found, so you decide.";

fn reaches(rules: Rules, version: Option<&str>, needed: &str) -> bool {
    version.is_some_and(|v| v == needed || is_version(needed) && rules.compare(v, needed).is_ge())
}

/// Whether what an opinion needs is installed by now. That nothing waits any more does not say so: the owner can have hidden that version.
fn arrived(i: &Item, opinion: Option<&Opinion>) -> bool {
    match i.source.as_str() {
        // shortcut: the system names only how many updates wait, so that nothing waits any more has to do; name its packages when somebody hides one.
        "system" => i.status == Status::Current,
        // Exactly that build: a store can take one back, and then nothing waits either.
        "flatpak" => i.installed.as_deref() == Some(version_needed(opinion, &i.id)),
        _ => reaches(i.rules(), i.installed.as_deref(), version_needed(opinion, &i.id)),
    }
}

fn version_needed<'a>(opinion: Option<&'a Opinion>, id: &str) -> &'a str {
    opinion.and_then(|o| o.needs.iter().zip(&o.needed).find(|(n, _)| *n == id)).map_or("", |(_, version)| version)
}

/// What depends on its worth and on the others. `held`: what is known not to run.
fn not_yet((item, opinion, needs): &Good, worth: Importance, held: &BTreeMap<&str, Held>, all: &Known) -> Option<Held> {
    let wait = |why: String, can_wait: bool| Some(Held { why, can_wait });
    for id in needs {
        let there = all.items.iter().find(|i| i.id == *id);
        match (held.get(id), there) {
            (None, Some(i)) if !matches!(i.source.as_str(), "system" | "flatpak") && !reaches(i.rules(), i.target.as_ref().map(|t| t.version.as_str()), version_needed(Some(opinion), id)) => {
                return wait(format!("It needs {} {} first, and that version is not offered now.", i.name, version_needed(Some(opinion), id)), false);
            }
            (Some(h), Some(i)) if h.can_wait => return wait(format!("It needs {0} first, and {0} is not ready yet.", i.name), true),
            (Some(_), Some(i)) => return wait(format!("It needs {0} first, and {0} waits for you.", i.name), false),
            (_, None) => return wait("It needs something first that is not in the list any more.".into(), false),
            _ => {}
        }
    }
    if worth == Importance::None {
        return wait(NOTHING_IN_IT.into(), true);
    }
    let target = item.target.as_ref()?;
    match target.published {
        // Their stores test and release by themselves, and name no day.
        _ if matches!(item.source.as_str(), "system" | "flatpak") => None,
        None => wait("The release date is not known, so you decide.".into(), false),
        Some(p) => too_new(&target.version, p, floor_days(worth, is_repair(item, &target.version)), all.now).and_then(|why| wait(why, true)),
    }
}

/// Ids of the updates that still have to be done before this one, by the assistant and by the maker. What is there already is not needed any more. `Err`: it needs something no update here brings.
fn needed<'a>(item: &'a Item, opinion: Option<&'a Opinion>, items: &'a [Item]) -> Result<Vec<&'a str>> {
    let mut ids: Vec<&str> = opinion.iter().flat_map(|o| &o.needs).map(String::as_str).collect();
    let version = item.target.as_ref().map_or("", |t| &t.version);
    for line in item.meta.get(REQUIRES).into_iter().flat_map(|r| r.lines()) {
        let [of, what, range, have] = line.split('\t').collect::<Vec<_>>()[..] else { continue };
        if of != version || fits(range, have) != Some(false) {
            continue;
        }
        // shortcut: only Node.js is known by its package names (nodejs, nodejs-lts-*); add others when a maker's fact names them.
        let brings = |l: &String| matches!(l.split(' ').collect::<Vec<_>>()[..], [name, _, "->", new] if what == "Node.js" && name.starts_with("nodejs") && fits(range, crate::assistant::upstream(new)) == Some(true));
        match items.iter().find(|i| i.source == "system" && i.status == Status::Available && i.details.iter().any(brings)) {
            Some(system) => ids.push(&system.id),
            None => return Err(format!("It needs {what} {range}, and this computer has {have}.")),
        }
    }
    ids.retain(|id| !items.iter().any(|i| i.id == *id && arrived(i, opinion)));
    Ok(ids)
}

/// For the plan of an update: what has to be done before it and still waits, as id and name.
pub fn needs(item: &Item, all: &Known) -> Vec<(String, String)> {
    let opinion = all.opinions.get(&item.id).filter(|o| o.about == item.change());
    let ids = needed(item, opinion, all.items).unwrap_or_default();
    all.items.iter().filter(|i| ids.contains(&i.id.as_str())).map(|i| (i.id.clone(), i.name.clone())).collect()
}

const NEWEST_ONLY: &str = "You decide: it always takes the newest version, and that cannot be checked before or undone after.";

/// It can only take its newest version, and that cannot be made safe, see `COPY`.
fn newest_only(item: &Item) -> bool {
    (item.source == "rustup" || item.meta.contains_key("latest_only")) && !item.meta.contains_key(COPY)
}

/// The part of `may_run` that no assistant can change. What it allows must be tied to the version that was judged:
/// by its version in the command, a checksum, an exact build, or a look at the maker's list right before (test in `sources`).
pub fn rules_allow(item: &Item, past: &[Transaction]) -> Result<()> {
    let no = |why: &str| Err(why.to_owned());
    if item.status == Status::Held || item.advice == Advice::Keep {
        return no("This version is kept on purpose.");
    }
    if item.status != Status::Available || !item.actions.contains(&Action::Update) {
        return no("There is nothing here that this app can install.");
    }
    if item.advice == Advice::FixFirst {
        return no("Something else has to be done first.");
    }
    if item.advice == Advice::Wait {
        return no("It is so new that waiting a few days is safer.");
    }
    if item.risk == Risk::Danger {
        return no("It is marked as dangerous, so you decide.");
    }
    if let ("aur", Some(why)) = (item.source.as_str(), item.meta.get(ROUTINE).map(|r| r.trim()).filter(|r| !["", "1"].contains(r))) {
        return no(why);
    }
    if !matches!(item.stage, Stage::System | Stage::Everyday) {
        return no("This kind of change is always your decision.");
    }
    match item.source.as_str() {
        "system" | "flatpak" | "npm" | "uv" | "rustup" | "tool" if item.advice != Advice::Update => no("The app does not recommend it, so you decide."),
        "system" if !past.iter().any(|t| t.plan.item.starts_with("system:") && t.plan.action == Action::Update && t.outcome == Outcome::Done) => {
            no("The first system update with this app needs your own tick.")
        }
        "aur" if item.meta.get(ROUTINE).is_some_and(|r| r.trim() == "1") => Ok(()),
        "aur" => no("It is not known what changed in this community package, so you decide."),
        "flatpak" if item.meta.get(NEW_COMMIT).is_none_or(|c| c.trim().is_empty()) => no("The store did not say which build it offers, so you decide."),
        "rustup" | "tool" if newest_only(item) => no(NEWEST_ONLY),
        "system" | "flatpak" | "npm" | "uv" | "rustup" | "tool" => Ok(()),
        _ => no("This kind of change is always your decision."),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::sources::{new_item, new_plan};
    use crate::util::channel_of;

    const NOW: i64 = 100 * DAY;
    fn item(installed: &str, versions: &[(&str, i64)]) -> Item {
        let mut i = new_item("npm", "x", "X");
        i.installed = Some(installed.into());
        i.candidates = versions
            .iter()
            .map(|(v, days)| Candidate { version: (*v).into(), channel: channel_of(v), published: Some(NOW - days * DAY) })
            .collect();
        i
    }
    fn assessed(mut i: Item) -> Item {
        assess(&mut i, &Prefs::default(), NOW);
        i
    }

    #[test]
    fn suggests_newest_proven_version() {
        let i = assessed(item("1.0.0", &[("1.0.3", 1), ("1.0.2", 5), ("1.0.1", 9)]));
        assert_eq!(i.target.unwrap().version, "1.0.2");
        assert_eq!((i.advice, i.risk, i.stage), (Advice::Update, Risk::Low, Stage::Everyday));
    }

    #[test]
    fn waits_three_days_whatever_the_step() {
        for new in ["1.0.1", "1.1.0", "2.0.0"] {
            assert_eq!(assessed(item("1.0.0", &[(new, 2)])).advice, Advice::Wait);
            let i = assessed(item("1.0.0", &[(new, 3)]));
            assert_eq!((i.advice, i.risk, i.stage), (Advice::Update, Risk::Low, Stage::Everyday), "{new}");
        }
    }

    /// 1.0.0 is installed; the hole is closed by the given version.
    fn with_hole(versions: &[(&str, i64)], by: &str) -> Item {
        let mut i = item("1.0.0", versions);
        i.meta.insert(HOLES.into(), format!("{by}\tGitHub\tA web page could read any file"));
        i
    }

    #[test]
    fn only_a_confirmed_hole_makes_a_fresher_one_the_target() {
        let target = |i: Item| {
            let i = assessed(i);
            (i.target.unwrap().version, i.advice)
        };
        let list = [("1.0.4", 0), ("1.0.3", 1), ("1.0.2", 5)];
        assert_eq!(target(item("1.0.0", &list)), ("1.0.2".into(), Advice::Update));
        // Closed by the proven one already, or by none of them.
        assert_eq!(target(with_hole(&list, "1.0.1")), ("1.0.2".into(), Advice::Update));
        assert_eq!(target(with_hole(&list, "1.0.9")), ("1.0.2".into(), Advice::Update));
        // The repair itself, and nothing newer: a hijacked 1.0.4 does not get in because 1.0.3 was urgent.
        assert_eq!(target(with_hole(&list, "1.0.3")), ("1.0.3".into(), Advice::Update));
        // The repair is not on offer (any more): the newer one that contains it is like any other.
        let without: Vec<_> = list.iter().copied().filter(|(v, _)| *v != "1.0.3").collect();
        assert_eq!(target(with_hole(&without, "1.0.3")), ("1.0.2".into(), Advice::Update));
        assert_eq!(target(with_hole(&without[..1], "1.0.3")), ("1.0.4".into(), Advice::Wait));
        // A version that has the hole again is not better than the repair, however long it is out.
        assert_eq!(target(with_hole(&[("1.1.0", 9), ("1.0.3", 1)], "0<1.0.3 1.1.0<1.1.2")), ("1.0.3".into(), Advice::Update));
        // One that is out long enough and closes it too goes before the fresh repair of a later line.
        assert_eq!(target(with_hole(&[("2.0.1", 0), ("1.0.4", 5), ("1.0.3", 9)], "0<1.0.3 2.0.0<2.0.1")), ("1.0.4".into(), Advice::Update));
        let i = assessed(with_hole(&list, "1.0.3"));
        assert!(i.reasons.iter().any(|r| r == "It closes a security hole of your version, confirmed by GitHub: A web page could read any file."), "{:?}", i.reasons);
        // A tool that can only take the newest one has to wait when that is not the repair itself.
        let only = |by: &str| {
            let mut i = with_hole(&list, by);
            i.meta.insert("latest_only".into(), "1".into());
            i
        };
        assert_eq!(target(only("1.0.3")), ("1.0.4".into(), Advice::Wait));
        assert_eq!(target(only("1.0.4")), ("1.0.4".into(), Advice::Update));
        // Without a date nobody knows how long it is out.
        let mut dateless = with_hole(&list[..1], "1.0.3");
        dateless.candidates[0].published = None;
        assert_eq!(target(dateless), ("1.0.4".into(), Advice::YourCall));
    }

    #[test]
    fn latest_only_tools_never_get_an_older_target() {
        let mut i = item("1.0.0", &[("1.0.3", 1), ("1.0.2", 5)]);
        i.meta.insert("latest_only".into(), "1".into());
        let i = assessed(i);
        assert_eq!((i.target.unwrap().version.as_str(), i.advice), ("1.0.3", Advice::Wait));
    }

    #[test]
    fn stable_users_never_see_test_versions() {
        assert_eq!(assessed(item("1.0.0", &[("1.1.0-beta.1", 30), ("1.0.0", 60)])).status, Status::Current);
    }

    #[test]
    fn without_a_stable_version_the_best_test_version_is_used() {
        let i = assessed(item("0.3.0-rc.2", &[("0.3.0-rc.4", 20), ("0.3.0-alpha.1", 40)]));
        assert_eq!((i.channel, i.advice, i.stage), (Channel::Rc, Advice::Update, Stage::Everyday));
        assert_eq!(i.target.unwrap().version, "0.3.0-rc.4");
        assert!(i.reasons.iter().any(|r| r.contains("not published a stable")));
        // Whoever has a finished version does not slip into test versions; whoever asked for them gets them like any other.
        let mut i = item("0.2.0", &[("0.3.0-rc.4", 20)]);
        assert_eq!(assessed(i.clone()).stage, Stage::Decide);
        assess(&mut i, &Prefs { channels: [("npm:x".into(), Channel::Rc)].into(), ..Prefs::default() }, NOW);
        assert_eq!((i.advice, i.stage), (Advice::Update, Stage::Everyday));
    }

    #[test]
    fn known_breaks_and_pins_need_a_decision() {
        let mut i = item("1.7.0", &[("2.1.0", 30)]);
        assert_eq!(assessed(i.clone()).stage, Stage::Everyday);
        i.meta.insert("breaking".into(), "2.0.0|Commands were renamed.".into());
        assert_eq!(assessed(i.clone()).risk, Risk::Danger);
        i.meta.insert("keep".into(), "Tested here at 1.7.0.".into());
        assert_eq!(assessed(i).advice, Advice::Keep);
    }

    fn everyday(source: &str) -> Item {
        update(source, "x")
    }
    /// A small update nothing speaks against.
    pub(crate) fn update(source: &str, key: &str) -> Item {
        let mut i = new_item(source, key, key);
        i.installed = Some("1.0.0".into());
        i.target = Some(Candidate { version: "1.0.1".into(), channel: Channel::Stable, published: Some(0) });
        i.status = Status::Available;
        i.advice = Advice::Update;
        i.actions = vec![Action::Update];
        if source == "flatpak" {
            i.meta.insert(NEW_COMMIT.into(), "abc123".into());
        }
        i
    }
    pub(crate) fn fine(i: &Item) -> Opinion {
        Opinion { verdict: Verdict::Fine, importance: Importance::Normal, needs: vec![], needed: vec![], read: true, reason: "ok".into(), links: vec![], by: "test".into(), at: NOW, about: i.change() }
    }
    /// What `may_run` says about the first one when these are all there is.
    fn asked(all: &[(Item, Opinion)], past: &[Transaction]) -> std::result::Result<(), Held> {
        let items: Vec<Item> = all.iter().map(|(i, _)| i.clone()).collect();
        let opinions = all.iter().map(|(i, o)| (i.id.clone(), o.clone())).collect();
        may_run(&items[0], &Known { items: &items, opinions: &opinions, approve: true, past, now: NOW })
    }
    fn alone(i: &Item, o: &Opinion, past: &[Transaction]) -> String {
        asked(&[(i.clone(), o.clone())], past).err().map_or("runs".into(), |h| h.why)
    }
    fn system_update(outcome: Outcome, action: Action) -> Transaction {
        Transaction { id: "1".into(), plan: new_plan(&everyday("system"), action, None, vec![]), started: 0, finished: None, outcome, backup: None }
    }

    fn system() -> Item {
        Item { stage: Stage::System, risk: Risk::Careful, ..everyday("system") }
    }
    fn community() -> Item {
        let mut i = Item { risk: Risk::Careful, advice: Advice::YourCall, ..everyday("aur") };
        i.meta.insert(ROUTINE.into(), "1".into());
        i
    }

    fn old(source: &str, days: i64) -> Item {
        let mut i = everyday(source);
        i.target.as_mut().unwrap().published = Some(NOW - days * DAY);
        i
    }
    fn set(mut i: Item, key: &str, value: &str) -> Item {
        i.meta.insert(key.into(), value.into());
        i
    }
    const RUNS: &str = "runs by itself";
    const WAITS: &str = "can wait";
    const ASKS: &str = "waits for the owner";
    /// Name, update, importance, what becomes of it, and why.
    type Row<'a> = (&'a str, Item, Importance, &'a str, &'a str);
    /// Each alone, with a friendly opinion.
    fn table(rows: Vec<Row>) {
        for (what, item, importance, end, why) in rows {
            let o = Opinion { importance, ..fine(&item) };
            let (is, said) = match asked(&[(item, o)], &[system_update(Outcome::Done, Action::Update)]) {
                Ok(()) => (RUNS, String::new()),
                Err(h) => (if h.can_wait { WAITS } else { ASKS }, h.why),
            };
            assert!(is == end && said.contains(why), "{what}: {is}, {said}");
        }
    }

    // The next two read like the table of the design.
    #[test]
    fn what_runs_by_itself_and_what_can_wait() {
        use Importance::{Critical, Important, None as Nothing, Normal};
        let to = |version: &str, channel| {
            let mut i = old("npm", 30);
            i.target = Some(Candidate { version: version.into(), channel, published: Some(NOW - 30 * DAY) });
            i
        };
        let hole = "1.0.1\tGitHub\tA web page could read any file";
        table(vec![
            // Runs by itself
            ("a small step", old("npm", 7), Normal, RUNS, ""),
            ("a big step", to("9.0.0", Channel::Stable), Normal, RUNS, ""),
            ("a test version of a chosen channel", to("9.0.0-rc.1", Channel::Rc), Normal, RUNS, ""),
            ("a tool other things rely on", Item { risk: Risk::Careful, ..old("tool", 7) }, Normal, RUNS, ""),
            ("only the newest, with a copy", set(set(old("tool", 7), "latest_only", "1"), COPY, "1"), Normal, RUNS, ""),
            ("Rust, with a copy", set(old("rustup", 7), COPY, "1"), Normal, RUNS, ""),
            ("a Python tool", old("uv", 7), Normal, RUNS, ""),
            ("an app from the store", old("flatpak", 0), Normal, RUNS, ""),
            ("the system", system(), Normal, RUNS, ""),
            ("a community package", community(), Normal, RUNS, ""),
            // Its age
            ("important, 3 days", old("npm", 3), Important, RUNS, ""),
            ("important, 2 days", old("npm", 2), Important, WAITS, "only 2 days old. Waiting 3 days"),
            ("normal, 6 days", old("npm", 6), Normal, WAITS, "only 6 days old. Waiting 7 days"),
            ("critical and confirmed, just out", set(old("npm", 0), HOLES, hole), Critical, RUNS, ""),
            ("critical by the maker's word only", old("npm", 2), Critical, WAITS, "Waiting 3 days"),
            ("critical by the maker's word, 3 days", old("npm", 3), Critical, RUNS, ""),
            ("a confirmed hole that a later version closes", set(old("npm", 2), HOLES, "1.0.2\tGitHub\tx"), Critical, WAITS, "Waiting 3 days"),
            ("a newer one than the repair", set(old("npm", 2), HOLES, "1.0.0.5\tGitHub\tx"), Critical, WAITS, "Waiting 3 days"),
            ("a newer one than the repair, 3 days", set(old("npm", 3), HOLES, "1.0.0.5\tGitHub\tx"), Critical, RUNS, ""),
            ("a newer one than the repair, only the newest", set(set(set(old("tool", 2), HOLES, "1.0.0.5\tGitHub\tx"), "latest_only", "1"), COPY, "1"), Critical, WAITS, "Waiting 3 days"),
            ("almost the name of the repair", set(old("tool", 0), HOLES, "1.0.1+1\tGitHub\tx"), Critical, WAITS, "Waiting 3 days"),
            ("a confirmed hole in what is not critical", set(old("npm", 2), HOLES, hole), Important, WAITS, "Waiting 3 days"),
            // Nothing in it
            ("nothing in it", old("npm", 30), Nothing, WAITS, "nothing in it for you"),
            ("a Node.js that fits", set(old("npm", 30), REQUIRES, "1.0.1\tNode.js\t>=22\t26.1.0\n1.0.2\tNode.js\t>=28\t26.1.0"), Normal, RUNS, ""),
        ]);
    }

    #[test]
    fn what_waits_for_the_owner() {
        use Importance::{Critical, Normal};
        table(vec![
            ("no release date", { let mut i = old("npm", 9); i.target.as_mut().unwrap().published = None; i }, Critical, ASKS, "release date is not known"),
            ("only the newest, without a copy", set(old("tool", 30), "latest_only", "1"), Normal, ASKS, "newest version"),
            ("Rust, without a copy", old("rustup", 30), Normal, ASKS, "newest version"),
            ("kept", Item { status: Status::Held, ..old("npm", 30) }, Critical, ASKS, "kept"),
            ("kept by the catalog", Item { advice: Advice::Keep, ..system() }, Critical, ASKS, "kept"),
            ("nothing newer", Item { status: Status::Current, ..old("npm", 30) }, Critical, ASKS, "nothing here"),
            ("nothing to press", Item { actions: vec![], ..old("npm", 30) }, Critical, ASKS, "nothing here"),
            ("something is running", Item { advice: Advice::FixFirst, ..community() }, Critical, ASKS, "done first"),
            ("very fresh", Item { advice: Advice::Wait, ..community() }, Critical, WAITS, "so new"),
            ("a break the catalog names", Item { stage: Stage::Decide, risk: Risk::Danger, ..old("tool", 30) }, Critical, ASKS, "dangerous"),
            ("a decision", Item { stage: Stage::Decide, ..old("npm", 30) }, Critical, ASKS, "always your decision"),
            ("a decision about a community package", Item { stage: Stage::Decide, ..community() }, Critical, ASKS, "always your decision"),
            ("a project", old("project", 30), Critical, ASKS, "always your decision"),
            ("space", old("space", 30), Critical, ASKS, "always your decision"),
            ("anything else", old("other", 30), Critical, ASKS, "always your decision"),
            ("not recommended", Item { advice: Advice::YourCall, ..system() }, Critical, ASKS, "does not recommend"),
            ("not recommended, a tool", Item { advice: Advice::YourCall, ..old("tool", 30) }, Critical, ASKS, "does not recommend"),
            ("an unknown community package", Item { meta: Default::default(), ..community() }, Critical, ASKS, "not known"),
            ("a changed community package", set(community(), ROUTINE, "Its build file downloads from another place now."), Critical, ASKS, "from another place now"),
            ("an unknown build", Item { meta: Default::default(), ..old("flatpak", 30) }, Critical, ASKS, "which build"),
            ("an empty build", set(old("flatpak", 30), NEW_COMMIT, ""), Critical, ASKS, "which build"),
            ("a missing Node.js", set(old("npm", 30), REQUIRES, "1.0.1\tNode.js\t>=28\t26.1.0"), Critical, ASKS, "It needs Node.js >=28, and this computer has 26.1.0."),
        ]);
        // The owner's switch, and the first system update.
        let done = [system_update(Outcome::Done, Action::Update)];
        let (i, o) = (everyday("npm"), fine(&everyday("npm")));
        let off = Known { items: std::slice::from_ref(&i), opinions: &[(i.id.clone(), o)].into(), approve: false, past: &done, now: NOW };
        assert!(may_run(&i, &off).unwrap_err().why.contains("switched off"));
        for past in [vec![], vec![system_update(Outcome::Failed("x".into()), Action::Update)], vec![system_update(Outcome::Done, Action::Clean)]] {
            assert!(alone(&system(), &fine(&system()), &past).contains("first system update"));
        }
    }

    #[test]
    fn runs_by_itself_only_with_a_good_opinion() {
        let i = everyday("npm");
        let o = fine(&i);
        for (o, why) in [
            (Opinion { verdict: Verdict::Wait, ..o.clone() }, "to wait"),
            (Opinion { verdict: Verdict::Stop, ..o.clone() }, "against"),
            (Opinion { about: "1.0.0 -> 1.0.2".into(), ..o.clone() }, "changed after"),
            (Opinion { at: NOW - 3 * DAY, ..o.clone() }, "too old"),
            (Opinion { read: false, ..o.clone() }, "update log could not be found, so you decide"),
        ] {
            let said = alone(&i, &Opinion { importance: Importance::Critical, ..o }, &[]);
            assert!(said.contains(why), "{said}");
        }
        let nobody = Known { items: std::slice::from_ref(&i), opinions: &BTreeMap::new(), approve: true, past: &[], now: NOW };
        assert!(may_run(&i, &nobody).unwrap_err().why.contains("not given"));
        // Nor is anything approved that is not in the check, or was there with another version.
        let mut other = i.clone();
        other.target.as_mut().unwrap().version = "9.0.0".into();
        let known = Known { items: std::slice::from_ref(&i), opinions: &[(i.id.clone(), o)].into(), approve: true, past: &[], now: NOW };
        assert!(may_run(&i, &known).is_ok() && may_run(&other, &known).is_err() && may_run(&update("npm", "z"), &known).is_err());
    }

    /// `(name, days out, importance, verdict, needs)`
    type One<'a> = (&'a str, i64, Importance, Verdict, &'a [&'a str]);
    fn group(list: &[One]) -> Vec<(Item, Opinion)> {
        let one = |(key, days, importance, verdict, needs): &One| {
            let mut i = update("npm", key);
            i.target.as_mut().unwrap().published = Some(NOW - days * DAY);
            let o = Opinion { importance: *importance, verdict: *verdict, needs: needs.iter().map(|n| format!("npm:{n}")).collect(), needed: vec!["1.0.1".into(); needs.len()], ..fine(&i) };
            (i, o)
        };
        list.iter().map(one).collect()
    }
    /// Who runs by itself, and why the others do not.
    fn together(all: &[(Item, Opinion)]) -> (Vec<String>, String) {
        let (mut runs, mut held) = (vec![], vec![]);
        for n in 0..all.len() {
            let mut all = all.to_vec();
            all.swap(0, n);
            match asked(&all, &[]) {
                Ok(()) => runs.push(all[0].0.name.clone()),
                Err(h) => held.push(format!("{}: {}", all[0].0.name, h.why)),
            }
        }
        (runs, held.join("\n"))
    }

    #[test]
    fn what_belongs_together_goes_together() {
        use Importance::{Critical, Important, None as Nothing, Normal};
        use Verdict::{Fine, Stop, Wait};
        let all = |list: &[One]| together(&group(list));
        // A needed one takes over the higher importance, also over two steps.
        assert_eq!(all(&[("a", 4, Important, Fine, &["b"]), ("b", 4, Nothing, Fine, &["c"]), ("c", 4, Normal, Fine, &[])]).0, ["a", "b", "c"]);
        assert_eq!(all(&[("a", 4, Important, Fine, &[]), ("b", 4, Nothing, Fine, &[]), ("c", 4, Normal, Fine, &[])]).0, ["a"]);
        // But never a better verdict, and then the one that needs it waits too.
        for v in [Wait, Stop] {
            let (runs, held) = all(&[("a", 9, Critical, Fine, &["b"]), ("b", 9, Critical, v, &[])]);
            assert!(runs.is_empty() && held.contains("a: It needs b first, and b waits for you."), "{held}");
        }
        // What is held back lends nothing.
        assert_eq!(all(&[("a", 9, Important, Wait, &["b"]), ("b", 9, Nothing, Fine, &[])]).0, Vec::<String>::new());
        // Too young even for the higher one.
        let (runs, held) = all(&[("a", 9, Important, Fine, &["b"]), ("b", 1, Normal, Fine, &[])]);
        assert!(runs.is_empty() && held.contains("a: It needs b first, and b is not ready yet."), "{held}");
        // Circles: all of them or none.
        assert_eq!(all(&[("a", 4, Important, Fine, &["b"]), ("b", 4, Nothing, Fine, &["a"])]).0, ["a", "b"]);
        assert!(all(&[("a", 9, Normal, Fine, &["b"]), ("b", 9, Normal, Fine, &["c"]), ("c", 9, Normal, Stop, &["a"])]).0.is_empty());
        // Without anything in it for anybody, nothing goes.
        assert!(all(&[("a", 9, Nothing, Fine, &["b"]), ("b", 9, Nothing, Fine, &["a"])]).0.is_empty());
        // One that is not in the list holds back; one that was done in the meantime does not.
        let mut group = group(&[("a", 9, Normal, Fine, &["b"]), ("b", 9, Normal, Stop, &[])]);
        group[1].0.status = Status::Current;
        // Nothing waits any more, but the version that was needed never came: the owner hid it, or it was withdrawn.
        assert!(asked(&group, &[]).unwrap_err().why.contains("needs b first"));
        let left = |group: &[(Item, Opinion)]| {
            let items: Vec<Item> = group.iter().map(|(i, _)| i.clone()).collect();
            needs(&items[0], &Known { items: &items, opinions: &[(items[0].id.clone(), group[0].1.clone())].into(), approve: true, past: &[], now: NOW }).len()
        };
        assert_eq!(left(&group), 1);
        group[1].0.installed = Some("1.0.1".into());
        assert!(asked(&group, &[]).is_ok() && asked(&group[..1], &[]).is_err() && left(&group) == 0);
        // Installed, and by now something newer waits.
        group[1].0.status = Status::Available;
        assert!(asked(&group, &[]).is_ok());
        // An older one than the needed one is offered now.
        group[1] = super::tests::group(&[("b", 9, Normal, Fine, &[])]).remove(0);
        assert!(asked(&group, &[]).is_ok());
        group[0].1.needed = vec!["1.0.2".into()];
        assert_eq!(asked(&group, &[]).unwrap_err().why, "It needs b 1.0.2 first, and that version is not offered now.");
        group[0].1.needed = vec!["1.0.1".into()];
        group[1].0.installed = Some("1.0.0".into());
        // Nor past any other rule.
        group[1].0.status = Status::Held;
        assert!(asked(&group, &[]).unwrap_err().why.contains("b waits for you"));
    }

    /// Nothing waits any more also when the store took the build back.
    #[test]
    fn a_needed_app_is_there_only_with_the_build_that_was_named() {
        let mut pair = group(&[("a", 9, Importance::Normal, Verdict::Fine, &["b"]), ("b", 9, Importance::Normal, Verdict::Fine, &[])]);
        pair[0].1.needed = vec!["1.0.1 (build bbbbbbb)".into()];
        pair[1].0.source = "flatpak".into();
        pair[1].0.status = Status::Current;
        for (build, there) in [("1.0.0 (build aaaaaaa)", false), ("1.0.1 (build bbbbbbb)", true)] {
            pair[1].0.installed = Some(build.into());
            assert_eq!(asked(&pair, &[]).is_ok(), there, "{build}");
        }
    }

    #[test]
    fn what_is_there_already_makes_nothing_more_important() {
        use Importance::{Important, None as Nothing, Normal};
        use Verdict::Fine;
        // Only the newer "b" waits now, and nobody needs that one.
        for (days, worth, version, want) in [(4, Normal, "1.0.1", &["a"][..]), (4, Normal, "1.0.0", &["a", "b"]), (9, Nothing, "1.0.1", &["a"]), (9, Normal, "1.0.1", &["a", "b"])] {
            let mut pair = group(&[("a", 9, Important, Fine, &["b"]), ("b", days, worth, Fine, &[])]);
            pair[1].0.installed = Some(version.into());
            pair[1].0.target.as_mut().unwrap().version = "1.0.2".into();
            pair[1].1 = Opinion { importance: worth, ..fine(&pair[1].0) };
            assert_eq!(together(&pair).0, want, "{days} {version}");
        }
    }

    /// Notes can make a model answer anything in the fields it has. That must not open anything.
    #[test]
    fn no_text_talks_an_update_past_the_rules() {
        use Importance::{Critical, None as Nothing, Normal};
        use Verdict::Fine;
        // A release that shouts "critical security fix", and one that is needed by such a one.
        assert!(together(&group(&[("a", 1, Critical, Fine, &[])])).0.is_empty());
        assert!(together(&group(&[("a", 1, Critical, Fine, &["b"]), ("b", 1, Normal, Fine, &["a"])])).0.is_empty());
        // Another one's confirmed hole lends its importance, not its proof: b still has to be out for 3 days.
        let mut pair = group(&[("a", 0, Critical, Fine, &["b"]), ("b", 2, Nothing, Fine, &[])]);
        pair[0].0.meta.insert(HOLES.into(), "1.0.1\tGitHub\tx".into());
        assert!(together(&pair).0.is_empty());
        pair[1].0.target.as_mut().unwrap().published = Some(NOW - 3 * DAY);
        assert_eq!(together(&pair).0, ["a", "b"]);
        // Being needed does not get anything past a fixed rule either.
        for change in [|i: &mut Item| i.stage = Stage::Decide, |i: &mut Item| i.risk = Risk::Danger, |i: &mut Item| i.advice = Advice::Keep, |i: &mut Item| i.target.as_mut().unwrap().published = None] {
            let mut pair = pair.clone();
            change(&mut pair[1].0);
            assert!(together(&pair).0.is_empty());
        }
    }

    #[test]
    fn a_new_node_can_come_with_the_system() {
        let mut tool = everyday("npm");
        tool.meta.insert(REQUIRES.into(), "1.0.1\tNode.js\t>=28\t26.1.0".into());
        let with = |line: &str| Item { details: vec![line.into()], ..system() };
        let done = [system_update(Outcome::Done, Action::Update)];
        let pair = |line: &str| [(tool.clone(), fine(&tool)), (with(line), fine(&with(line)))];
        assert_eq!(asked(&pair("nodejs 26.1.0-1 -> 28.0.0-1"), &done), Ok(()));
        assert!(asked(&pair("nodejs 26.1.0-1 -> 26.2.0-1"), &done).unwrap_err().why.contains("this computer has 26.1.0"));
        // The system waits for its first tick, so the tool waits too.
        assert!(asked(&pair("nodejs 26.1.0-1 -> 28.0.0-1"), &[]).unwrap_err().why.contains("needs system first") || asked(&pair("nodejs 26.1.0-1 -> 28.0.0-1"), &[]).unwrap_err().why.contains("waits for you"));
        let all = pair("nodejs 26.1.0-1 -> 28.0.0-1").map(|(i, _)| i);
        let known = Known { items: &all, opinions: &BTreeMap::new(), approve: true, past: &[], now: NOW };
        assert_eq!(needs(&all[0], &known), [(all[1].id.clone(), all[1].name.clone())]);
    }

    #[test]
    fn an_opinion_is_about_one_exact_change() {
        let mut i = everyday("system");
        i.details = vec!["mesa 1 -> 2".into()];
        let before = i.change();
        i.details.push("linux 1 -> 2".into());
        assert_ne!(i.change(), before);
        let mut i = everyday("aur");
        let before = i.change();
        i.meta.insert(CHANGED_FILES.into(), "+curl".into());
        assert_ne!(i.change(), before);
        // What is hidden from the shown list, and another program with the same version numbers.
        for (source, key) in [("system", "list"), ("system", "replaces"), ("flatpak", NEW_COMMIT), ("tool", "feed")] {
            let mut i = everyday(source);
            i.meta.insert(key.into(), "a".into());
            let o = fine(&i);
            i.meta.insert(key.into(), "b".into());
            let said = alone(&i, &o, &[system_update(Outcome::Done, Action::Update)]);
            assert!(said.contains("changed after"), "{key}: {said}");
        }
        let (a, b) = (everyday("npm"), update("npm", "another"));
        assert!(alone(&b, &fine(&a), &[]).contains("changed after"));
    }

    #[test]
    fn opinions_age() {
        let o = |verdict, at| Opinion { verdict, at, ..fine(&everyday("npm")) };
        assert!(is_fresh(&o(Verdict::Fine, NOW - 3 * DAY + 1), NOW) && !is_fresh(&o(Verdict::Fine, NOW - 3 * DAY), NOW));
        for v in [Verdict::Wait, Verdict::Stop] {
            assert!(is_fresh(&o(v, NOW - DAY + 1), NOW) && !is_fresh(&o(v, NOW - DAY), NOW));
        }
        // A clock that was set back must not keep an opinion alive.
        assert!(!is_fresh(&o(Verdict::Fine, NOW + 1), NOW));
    }

    #[test]
    fn choices_saved_before_the_assistant_still_load() {
        let old = r#"{"holds":["npm:x"],"skipped":{},"channels":{"npm:y":"Beta"}}"#;
        let p: Prefs = serde_json::from_str(old).unwrap();
        assert_eq!((p.holds.len(), &p.assistant), (1, &Settings::default()));
        let p: Prefs = serde_json::from_str(r#"{"assistant":{"second":null,"approve":false}}"#).unwrap();
        assert_eq!(p.assistant, Settings { second: None, approve: false, ..Settings::default() });
    }

    #[test]
    fn skip_hides_one_version_and_hold_hides_all() {
        let mut prefs = Prefs::default();
        prefs.skipped.insert("npm:x".into(), "1.0.2".into());
        let mut i = item("1.0.0", &[("1.0.2", 9), ("1.0.1", 20)]);
        assess(&mut i, &prefs, NOW);
        assert_eq!(i.target.as_ref().unwrap().version, "1.0.1");
        prefs.holds.push("npm:x".into());
        finish(&mut i, &prefs);
        assert_eq!((i.status, i.advice), (Status::Held, Advice::Keep));
    }
}
