//! What the window says about the items. No widgets here, so all of it can be tested without a display.
use super::helpers::*;
use crate::{engine, model::*, policy::{self, Known}, util::human};

/// Where an item belongs on the home page and in the ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// Nothing speaks against it, neither the fixed rules nor the assistant.
    Ready,
    /// Needs a word from the owner.
    Decide,
    /// Too fresh, nothing in it for the owner, or kept at its version.
    CanWait,
    Unknown,
    Current,
    /// Projects and disk space have their own pages.
    Elsewhere,
}

/// The opinion on exactly this update.
fn opinion<'a>(item: &Item, all: &Known<'a>) -> Option<&'a Opinion> {
    all.opinions.get(&item.id).filter(|o| o.about == item.change())
}

/// Why it does not go by itself, whether or not the owner allows that at all.
fn held(item: &Item, all: &Known) -> Option<policy::Held> {
    policy::may_run(item, &Known { approve: true, ..*all }).err()
}

pub(crate) fn place(item: &Item, all: &Known) -> Place {
    match &item.status {
        Status::Current => Place::Current,
        Status::Held => Place::CanWait,
        Status::CannotCheck(_) | Status::NotManaged => Place::Unknown,
        Status::Available if matches!(item.stage, Stage::Projects | Stage::Space) => Place::Elsewhere,
        Status::Available if matches!(item.advice, Advice::Wait | Advice::Keep) => Place::CanWait,
        Status::Available if policy::rules_allow(item, all.past).is_err() => Place::Decide,
        // Not looked at yet.
        Status::Available if opinion(item, all).is_none() => Place::Ready,
        Status::Available => held(item, all).map_or(Place::Ready, |h| if h.can_wait { Place::CanWait } else { Place::Decide }),
    }
}

/// Something new in a folder that a program looks after itself.
pub(super) fn theirs(item: &Item) -> bool {
    item.stage == Stage::Projects && item.advice == Advice::Wait
}

pub(super) fn in_words(place: Place, item: &Item) -> &'static str {
    match place {
        Place::Ready => "Ready to update",
        Place::Decide => "Waits for you",
        Place::CanWait if item.status == Status::Held || item.advice == Advice::Keep => "Kept at this version",
        Place::CanWait => "Can wait",
        Place::Unknown if item.status == Status::NotManaged => "Nobody checks this one",
        Place::Unknown if item.waits_for_yes().is_some() => "Waits for your yes",
        Place::Unknown => "Could not be checked",
        Place::Current => "Up to date",
        Place::Elsewhere => "Has something new",
    }
}

/// The one sentence in a row. Reasons come from a model: plain text only.
pub(super) fn sentence(item: &Item, all: &Known) -> String {
    let first = item.advice == Advice::FixFirst || item.status == Status::Held;
    let own = if first { item.reasons.first() } else { item.reasons.last() }.cloned();
    let held = held(item, all).map(|h| h.why);
    let allowed = policy::rules_allow(item, all.past).is_ok();
    let place = place(item, all);
    match (place, opinion(item, all)) {
        // The rule holds it back, so its reason matters more than a friendly opinion.
        (Place::Decide, o) if o.is_none_or(|o| o.verdict == Verdict::Fine) => {
            // Nothing in its own reasons speaks against a recommended one, so only the rule can say why it waits.
            let recommended = item.advice == Advice::Update && item.stage == Stage::Everyday;
            let by_rule = !first && (item.source == "system" || recommended || allowed);
            if by_rule { held.or(own) } else { own.or(held) }.unwrap_or_default()
        }
        (Place::Ready | Place::Decide, Some(o)) => match o.verdict {
            Verdict::Fine => format!("Fine. {}", o.reason),
            Verdict::Wait => format!("Wait. {}", o.reason),
            Verdict::Stop => format!("Look first. {}", o.reason),
        },
        (Place::CanWait, Some(_)) if allowed => held.unwrap_or_default(),
        (Place::Ready, None) => own.unwrap_or_else(|| "The assistant has not looked at it.".into()),
        (Place::Unknown, _) => match &item.status {
            Status::CannotCheck(why) => why.clone(),
            _ => own.unwrap_or_else(|| "Nobody checks this one for new versions.".into()),
        },
        (Place::Current, _) if item.source == "project" => own.unwrap_or_else(|| "Up to date.".into()),
        (Place::Current, _) => "Up to date.".into(),
        _ => own.unwrap_or_else(|| in_words(place, item).to_owned() + "."),
    }
}

/// The sentence in a row, and the word before it when the update matters. Without the maker's log nobody knows what it is worth.
pub(super) fn row_words(item: &Item, all: &Known) -> (&'static str, String) {
    let text = sentence(item, all);
    let lead = match worth_of(item, all) {
        Some(Importance::Critical) => "Critical.",
        Some(Importance::Important) => "Important.",
        _ => return ("", text),
    };
    // One word before the sentence is enough.
    (lead, text.strip_prefix("Fine. ").unwrap_or(&text).to_owned())
}

/// `None`: not known, or nothing waits.
fn worth_of(item: &Item, all: &Known) -> Option<Importance> {
    opinion(item, all).filter(|o| o.read && item.status == Status::Available).map(|o| o.importance)
}

/// One part of the list, by number in the check: the most important first, and beside each what it needs or is needed by.
pub(super) fn sorted(some: &[usize], all: &Known) -> Vec<usize> {
    let rank = |n: &usize| std::cmp::Reverse(worth_of(&all.items[*n], all).unwrap_or(Importance::Normal));
    let needs = |a: usize, b: usize| policy::needs(&all.items[a], all).iter().any(|(id, _)| *id == all.items[b].id);
    let mut groups: Vec<Vec<usize>> = vec![];
    for n in some {
        let (with, rest): (Vec<_>, Vec<_>) = groups.into_iter().partition(|g| g.iter().any(|m| needs(*n, *m) || needs(*m, *n)));
        groups = rest;
        groups.push(with.into_iter().flatten().chain([*n]).collect());
    }
    groups.iter_mut().for_each(|g| g.sort_by_key(|n| (rank(n), *n)));
    groups.sort_by_key(|g| (rank(&g[0]), g.iter().min().copied()));
    groups.concat()
}

/// "a, b and c"
fn listed(names: &[String]) -> String {
    match names {
        [more @ .., last] if !more.is_empty() => format!("{} and {last}", more.join(", ")),
        _ => names.concat(),
    }
}

/// For the update's own page: what it is worth, who confirmed a hole, what it belongs together with, and whether it asks anything of the owner.
pub(super) fn worth_in_words(item: &Item, all: &Known) -> Vec<String> {
    let Some(target) = item.target.as_ref().filter(|_| item.status == Status::Available) else { return vec![] };
    let hole = policy::closes(item, &target.version);
    let mut said = vec![];
    if opinion(item, all).is_some() {
        said.push(match worth_of(item, all) {
            None => "What it is worth is not known.".into(),
            Some(Importance::Critical) if hole.is_some() => "Critical: better not wait with it.".into(),
            Some(Importance::Critical) => "Critical, but only its maker says so. Nobody else has confirmed it.".into(),
            Some(Importance::Important) => "Important: it repairs something you could notice, or another update needs it.".into(),
            Some(Importance::Normal) => "Useful, but not urgent.".into(),
            Some(Importance::None) => "Nothing in it that you would notice.".to_owned(),
        });
    }
    said.extend(hole);
    // The page has the other reasons already: those of the fixed rules in a card of their own, and the assistant's above.
    let fine = opinion(item, all).is_some_and(|o| o.verdict == Verdict::Fine) && policy::rules_allow(item, all.past).is_ok();
    let why = held(item, all).map(|h| h.why).filter(|why| fine && why != policy::NOTHING_IN_IT);
    let first: Vec<String> = policy::needs(item, all).into_iter().map(|(_, name)| name).collect();
    // If it waits because of that, the reason below says it.
    if !first.is_empty() && !why.as_ref().is_some_and(|w| w.starts_with("It needs ")) {
        said.push(format!("It needs {}, which {} first.", listed(&first), if first.len() == 1 { "goes" } else { "go" }));
    }
    let by: Vec<String> = all.items.iter().filter(|i| i.status == Status::Available && policy::needs(i, all).iter().any(|(id, _)| *id == item.id)).map(|i| i.name.clone()).collect();
    if !by.is_empty() {
        said.push(format!("{} {} it.", listed(&by), if by.len() == 1 { "needs" } else { "need" }));
    }
    let asks = match place(item, all) {
        Place::CanWait => "It can wait. You do not have to do anything.",
        Place::Decide => "It waits for you.",
        _ => return said,
    };
    said.push(why.map_or(asks.to_owned(), |why| format!("{asks} {why}")));
    said
}

pub(super) fn many(n: usize, one: &str, more: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {more}") }
}

/// Beside the title of what can wait.
pub(super) fn nothing_to_do(n: usize) -> String {
    format!("{n}, nothing for you to do")
}

/// What the big words at the top depend on.
#[derive(Clone, Debug, Default)]
pub(super) struct Facts {
    pub ready: usize,
    /// How many of the ready ones the assistant called fine.
    pub fine: usize,
    pub decide: usize,
    pub wait: usize,
    pub projects: usize,
    pub unchecked: usize,
    pub all: usize,
    pub ticked: usize,
    pub approve: bool,
    /// The assistant may be asked.
    pub allowed: bool,
    pub who: String,
    /// Clock time of the check.
    pub at: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Press {
    Start,
    /// Takes back a press that waits for the assistant.
    NotNow,
    Again,
    Stop,
    History,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Hero {
    /// The number in the ring with the words below it. `None`: a tick.
    pub number: Option<(usize, String)>,
    pub title: String,
    pub sub: String,
    /// What the button does, says, and whether it can be pressed.
    pub press: Option<(Press, String, bool)>,
}

/// The home page when nothing is going on.
pub(super) fn at_rest(f: &Facts) -> Hero {
    let (number, title) = match f {
        Facts { ready: 1, .. } => (Some((1, "ready")), "One update is ready.".into()),
        Facts { ready: n @ 1.., .. } => (Some((*n, "ready")), format!("{n} updates are ready.")),
        Facts { decide: 1, .. } => (Some((1, "for you")), "One update needs a word from you.".into()),
        Facts { decide: n @ 1.., .. } => (Some((*n, "for you")), format!("{n} updates need a word from you.")),
        Facts { unchecked: n @ 1.., all: 0, .. } => (Some((*n, "not checked")), "Nothing could be checked.".into()),
        Facts { unchecked: n @ 1.., .. } => (Some((*n, "not checked")), "Not everything could be checked.".into()),
        Facts { wait: 0, projects: 0, .. } => (None, "Everything is up to date.".into()),
        _ => (None, "Nothing to do right now.".into()),
    };
    let mut sub = vec![];
    if f.ready > 0 {
        sub.push(match f {
            Facts { approve: false, .. } => "Ticking by itself is switched off, so you choose.".into(),
            Facts { allowed: false, fine: 0, .. } => "The assistant is switched off, so nothing is ticked for you. Tick what you want.".into(),
            Facts { fine: 0, .. } => "The assistant did not answer, so nothing is ticked for you. Tick what you want.".into(),
            Facts { ready: 1, .. } => format!("{} looked at it and found nothing worrying.", f.who),
            Facts { fine, ready, .. } if fine == ready => format!("{} looked at all of them and found nothing worrying.", f.who),
            _ => format!("{} found nothing worrying in {} of them.", f.who, f.fine),
        });
        if f.decide > 0 {
            sub.push(many(f.decide, "more needs a word from you.", "more need a word from you."));
        }
    } else if f.decide > 0 {
        sub.push("Nothing of this runs without your tick.".into());
    } else if f.all == 0 {
        sub.push("Is this computer connected to the internet?".into());
    } else {
        sub.push(format!("{} programs looked up at {}.", f.all, f.at));
        if f.wait > 0 {
            sub.push(many(f.wait, "new version can wait.", "new versions can wait."));
        }
        if f.projects > 0 {
            sub.push(many(f.projects, "project has something new.", "projects have something new."));
        }
    }
    if f.unchecked > 0 && (f.ready > 0 || f.decide > 0) {
        sub.push(format!("{} could not be checked.", f.unchecked));
    }
    let press = match f {
        Facts { ticked: 0, ready: 0, decide: 0, .. } => (Press::Again, "Check again".into(), true),
        Facts { ticked: n, .. } => start(*n),
    };
    Hero { number: number.map(|(n, w)| (n, w.into())), title, sub: sub.join(" "), press: Some(press) }
}

pub(super) fn start(ticked: usize) -> (Press, String, bool) {
    let text = match ticked {
        0 => "Tick what you want to update".into(),
        1 => "Update this one".into(),
        n => format!("Update these {n}"),
    };
    (Press::Start, text, ticked > 0)
}

/// The main button while the assistant reads. `could`: how many are ticked or may still get their tick from it.
pub(super) fn while_reading(waits: bool, could: usize) -> (Press, String, bool) {
    match (waits, could) {
        (true, _) => (Press::NotNow, "Not now".into(), true),
        (_, 0) => (Press::Start, "Still reading".into(), false),
        _ => (Press::Start, "Update when it is read".into(), true),
    }
}

/// Exactly what the owner said yes to: this change, with this opinion or none.
#[derive(Clone, Debug)]
pub(super) struct Yes {
    about: String,
    seen: Option<Opinion>,
}

impl Yes {
    pub fn to(item: &Item, seen: Option<Opinion>) -> Self {
        Yes { about: item.change(), seen }
    }

    /// Never another change, and never an opinion against it that the owner has not seen.
    pub fn covers(&self, item: &Item, now: Option<&Opinion>) -> bool {
        let known = |o: &Opinion| self.seen.as_ref().is_some_and(|s| (s.verdict, &s.reason) == (o.verdict, &o.reason));
        self.about == item.change() && now.is_none_or(|o| o.verdict == Verdict::Fine || known(o))
    }
}

/// Whether something the owner ticked is in the run that starts after the reading. `Err`: one sentence why not.
pub(super) fn after_reading(item: &Item, now: Option<&Opinion>, by_itself: bool, yes: Option<&Yes>) -> Result<()> {
    match (yes, now) {
        _ if by_itself => Ok(()),
        (Some(yes), _) if yes.covers(item, now) => Ok(()),
        (Some(_), Some(o)) => Err(format!("{}, and you had not seen that yet. It stays ticked.", verdict(o))),
        _ => Err("You ticked it after you had pressed the button, so it was left out. It stays ticked.".into()),
    }
}

/// After a press that waited for the reading, when nothing of it may run. With what was left out: name and reason.
pub(super) fn nothing_to_run(left: &[(&str, &str)]) -> String {
    let left: String = left.iter().map(|(name, why)| format!("\n{name}: {why}")).collect();
    format!("Nothing was left to update after the reading, so nothing was started.{left}")
}

/// What a changed list left undone and is looked at once more: what changed itself, and what waited for the system. Nothing after a stop or a second time.
pub(super) fn to_look_at(results: &[Transaction], again: bool, stopped: bool) -> Vec<String> {
    let changed = |t: &&Transaction| t.plan.action == Action::Update && undone(t);
    if again || stopped { vec![] } else { results.iter().filter(changed).map(|t| t.plan.item.clone()).collect() }
}

fn undone(t: &Transaction) -> bool {
    matches!(&t.outcome, Outcome::Skipped(why) if why == engine::LIST_CHANGED || why == engine::NOT_STARTED)
}

/// The second look brought nothing about the system.
pub(super) const UNCHECKED: &str = "The system could not be checked again, so this was left alone.";

/// When the system has to wait, community packages and everything else with rights wait too, as in `engine::left_alone`.
pub(super) fn waits_with_system(id: &str, rights: bool) -> bool {
    rights || id.starts_with("aur:")
}

/// Which of those looked at once more run now: (item, may run in the form it has now, needs the password).
/// `system`: it is one of those that were left undone. If the second look says nothing about it, it waits.
pub(super) fn second_part(all: &[(&Item, bool, bool)], system: bool) -> Vec<bool> {
    let system_waits = system && !all.iter().any(|(i, may, _)| i.source == "system" && *may);
    all.iter().map(|(i, may, rights)| *may && !(system_waits && waits_with_system(&i.id, *rights))).collect()
}

/// Fills in what has to go before each update. What the owner ticked goes without what the owner left out;
/// what goes without something is the answer, with the id of both. `failed`: was to be in this run too, but could not be planned. That is nobody's choice.
pub(super) fn needs_at_first(plans: &mut [Plan], failed: &[&str], all: &Known) -> Vec<(String, String)> {
    let ids: Vec<String> = plans.iter().map(|p| p.item.as_str()).chain(failed.iter().copied()).map(str::to_owned).collect();
    let mut alone = vec![];
    for p in plans.iter_mut().filter(|p| p.action == Action::Update) {
        let Some(item) = all.items.iter().find(|i| i.id == p.item) else { continue };
        p.needs = policy::needs(item, all);
        if policy::may_run(item, all).is_err() {
            alone.extend(p.needs.extract_if(.., |(id, _)| !ids.contains(id)).map(|(id, _)| (p.item.clone(), id)));
        }
    }
    alone
}

/// The same at the second look. Only what the owner let go without something from the beginning still does. Whatever else is needed and left out now
/// holds it back, and the engine says so.
pub(super) fn needs_again(plans: &mut [Plan], all: &Known, alone: &[(String, String)]) {
    for p in plans {
        let Some(item) = all.items.iter().find(|i| i.id == p.item) else { continue };
        p.needs = policy::needs(item, all);
        if policy::may_run(item, all).is_err() {
            p.needs.retain(|(id, _)| !alone.iter().any(|(who, what)| *who == p.item && what == id));
        }
    }
}

/// False for an entry of the history that a second try in the same round has made pointless: nothing was changed by it.
pub(super) fn is_last_word(past: &[Transaction], n: usize) -> bool {
    // shortcut: a round is not marked in the history, so anything within the hour after it counts; mark it there when two rounds that close matter.
    let t = &past[n];
    !undone(t) || !past[..n].iter().any(|later| later.plan.item == t.plan.item && (0..3600).contains(&(later.started - t.started)))
}

/// What pressing the button will ask for: each item, and whether it needs the password.
pub(super) fn hint(ticked: &[(&Item, bool)]) -> Option<(&'static str, String)> {
    let password = ticked.iter().any(|(_, rights)| *rights);
    let mut said = vec![];
    if password {
        said.push("Asks for your password once.".to_owned());
    }
    if let Some(bytes) = ticked.iter().find(|(i, _)| i.source == "system").and_then(|(i, _)| i.bytes) {
        said.push(format!("{} to download.", human(bytes)));
    }
    // Routine community packages need no terminal.
    let by_hand: Vec<&str> = ticked.iter().filter(|(i, rights)| i.source == "aur" && !rights).map(|(i, _)| i.name.as_str()).collect();
    if !by_hand.is_empty() {
        let what = if let [one] = by_hand[..] { one.to_owned() } else { format!("{} community packages", by_hand.len()) };
        said.push(format!("A terminal opens for {what}{}.", if password { " and asks once more" } else { "" }));
    }
    let icon = if password { "ua-lock-symbolic" } else { "ua-terminal-2-symbolic" };
    (!said.is_empty()).then(|| (icon, said.join(" ")))
}

/// The items of each line on the page with everything, by number. The same program from two sources is one line.
pub(super) fn same_programs(items: &[Item]) -> Vec<Vec<usize>> {
    let key = |i: &Item| {
        let name = i.name.to_lowercase();
        // `@openai/codex` is Codex.
        name.rsplit('/').next().unwrap_or(&name).to_owned()
    };
    let mut lines: Vec<Vec<usize>> = vec![];
    for (n, item) in items.iter().enumerate() {
        // Two entries of one source are two things, such as an app for one user and for all.
        let twin = |line: &&mut Vec<usize>| line.iter().all(|m| items[*m].source != item.source && key(&items[*m]) == key(item));
        let alone = matches!(item.source.as_str(), "system" | "space");
        match lines.iter_mut().find(|l| !alone && !matches!(items[l[0]].source.as_str(), "system" | "space") && twin(l)) {
            Some(line) => line.push(n),
            None => lines.push(vec![n]),
        }
    }
    lines
}

/// Which part of the side bar a source that failed belongs to, by its name in `sources::ALL`.
pub(super) fn stage_of(source: &str) -> Stage {
    match source {
        "System" => Stage::System,
        "Projects" => Stage::Projects,
        "Disk space" => Stage::Space,
        _ => Stage::Everyday,
    }
}

/// "old -> new" of a package line. Other lines (new settings files, new packages) are not updates.
pub(super) fn package(line: &str) -> Option<&str> {
    let (name, rest) = line.split_once(' ')?;
    rest.contains(" -> ").then_some(name)
}

/// The package of the kernel that is running now. Empty when its files are gone: then the last update still waits for a restart, and the check says so.
pub(super) fn running_kernel() -> String {
    let of = |release: String| std::fs::read_to_string(format!("/usr/lib/modules/{}/pkgbase", release.trim()));
    std::fs::read_to_string("/proc/sys/kernel/osrelease").and_then(of).map(|p| p.trim().to_owned()).unwrap_or_default()
}

/// Whether the computer has to be started again to use what was installed: only when the running kernel (`running_kernel`) itself changes.
pub(super) fn new_kernel(details: &[String], running: &str) -> bool {
    details.iter().filter_map(|l| package(l)).any(|n| n == running)
}

pub(super) fn took(seconds: i64) -> String {
    match seconds {
        ..=1 => "a moment".into(),
        s @ 2..=99 => format!("{s} seconds"),
        s => many(((s + 30) / 60) as usize, "minute", "minutes"),
    }
}

/// For one line in a list. A moment is not worth a number.
pub(super) fn done_in(t: &Transaction) -> String {
    match t.finished.unwrap_or(t.started) - t.started {
        ..=1 => "Done.".into(),
        s => format!("Done in {}.", took(s)),
    }
}

/// What a source answered during the check. The system is one entry, however many packages it has.
pub(super) fn looked_up(source: &str, found: usize) -> String {
    match found {
        0 => "Nothing here.".into(),
        _ if source == "System" => "Looked up.".into(),
        n => format!("{n} looked up."),
    }
}

/// Whether the main button takes the keyboard when the owner's turn comes. `held`: something has it already and is still there.
/// Otherwise their next Enter would start the updates by accident.
pub(super) fn takes_focus(at_home: bool, held: bool) -> bool {
    at_home && !held
}

/// "Wait, says Claude"
pub(super) fn verdict(o: &Opinion) -> String {
    let word = match o.verdict {
        Verdict::Fine => "Fine",
        Verdict::Wait => "Wait",
        Verdict::Stop => "Look first",
    };
    format!("{word}, says {}", short_name(o.by.split(',').next().unwrap_or(&o.by)))
}

/// "Claude Code" is the tool, the owner talks about Claude.
pub(super) fn short_name(tool: &str) -> String {
    if tool == "Claude Code" { "Claude".into() } else { tool.into() }
}

/// The big words after a run.
pub(super) fn after(results: &[Transaction], seconds: i64, kernel: bool) -> Hero {
    let count = |want: fn(&Outcome) -> bool| results.iter().filter(|t| want(&t.outcome)).count();
    let done = count(|o| *o == Outcome::Done);
    let back = count(|o| matches!(o, Outcome::RolledBack(_)));
    let broken = count(|o| matches!(o, Outcome::Failed(_) | Outcome::Unknown | Outcome::Running));
    let left = count(|o| matches!(o, Outcome::Skipped(_)));
    let all = results.len();
    let title = match results {
        [t] if done == 1 => format!("{} is done.", t.plan.name),
        _ if done == all => format!("All {all} are done."),
        _ => format!("{done} of {all} are done."),
    };
    let mut sub = vec![format!("It took {}.", took(seconds))];
    if broken > 0 {
        sub.push(many(broken, "needs a look.", "need a look."));
    }
    if back > 0 {
        sub.push(many(back, "did not work, and its old version is back.", "did not work, and their old versions are back."));
    }
    if left > 0 {
        sub.push(many(left, "was left as it is.", "were left as they are."));
    }
    if kernel {
        sub.push("There is a new kernel: restart when it suits you.".into());
    }
    Hero {
        number: (done < all).then(|| (done, format!("of {all} done"))),
        title,
        sub: sub.join(" "),
        press: Some((Press::History, "See what changed".into(), true)),
    }
}

/// What happened to one item, in one sentence.
pub(super) fn result_line(t: &Transaction, undo: &str) -> String {
    let update = t.plan.action == Action::Update;
    match &t.outcome {
        Outcome::Done if update && t.plan.item.starts_with("system:") => {
            let packages = t.plan.from.as_deref().and(t.plan.to.as_deref()).map_or("", |to| to.split(' ').next().unwrap_or(""));
            // The check after a system update proves that the snapshot was taken.
            let snapshot = if undo.starts_with("A snapshot is taken") { " A snapshot from before is in the start menu." } else { "" };
            format!("{packages} packages.{snapshot}")
        }
        // Some checks only prove that the program is there, not which version.
        Outcome::Done if update && t.plan.check.as_ref().is_some_and(|c| c.contains.is_some()) => "Checked: the new version is in place.".into(),
        Outcome::Done => done_in(t),
        other => outcome(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::tests::{fine, update};

    fn says(item: &Item, verdict: Verdict) -> Opinion {
        Opinion { verdict, reason: "Because.".into(), by: "Claude Code, opus".into(), ..fine(item) }
    }
    /// Alone in the check, at the time the opinion was given.
    fn alone<R>(item: &Item, opinion: Option<&Opinion>, ask: impl Fn(&Item, &Known) -> R) -> R {
        let opinions = opinion.map(|o| (item.id.clone(), o.clone())).into_iter().collect();
        ask(item, &Known { items: std::slice::from_ref(item), opinions: &opinions, approve: false, past: &[], now: fine(item).at })
    }

    #[test]
    fn every_item_has_one_place() {
        let place = |i: &Item, o: Option<&Opinion>| alone(i, o, place);
        let i = update("npm", "a");
        assert_eq!(place(&i, None), Place::Ready);
        assert_eq!(place(&i, Some(&says(&i, Verdict::Fine))), Place::Ready);
        assert_eq!(place(&i, Some(&says(&i, Verdict::Wait))), Place::Decide);
        assert_eq!(place(&i, Some(&Opinion { importance: Importance::None, ..says(&i, Verdict::Fine) })), Place::CanWait);
        assert_eq!(place(&i, Some(&Opinion { read: false, ..says(&i, Verdict::Fine) })), Place::Decide);
        let with = |change: &dyn Fn(&mut Item)| {
            let mut i = i.clone();
            change(&mut i);
            place(&i, None)
        };
        assert_eq!(with(&|i| i.advice = Advice::Wait), Place::CanWait);
        assert_eq!(with(&|i| i.status = Status::Held), Place::CanWait);
        assert_eq!(with(&|i| i.stage = Stage::Decide), Place::Decide);
        assert_eq!(with(&|i| i.advice = Advice::FixFirst), Place::Decide);
        assert_eq!(with(&|i| i.stage = Stage::Space), Place::Elsewhere);
        assert_eq!(with(&|i| i.status = Status::CannotCheck("x".into())), Place::Unknown);
        assert_eq!(with(&|i| i.status = Status::Current), Place::Current);
        // The first system update always waits for the owner.
        assert_eq!(place(&update("system", "pacman"), None), Place::Decide);
    }

    #[test]
    fn a_rule_speaks_before_a_friendly_opinion() {
        let sentence = |i: &Item, o: Option<&Opinion>| alone(i, o, sentence);
        let mut i = update("npm", "a");
        assert_eq!(sentence(&i, Some(&says(&i, Verdict::Fine))), "Fine. Because.");
        assert_eq!(sentence(&i, Some(&Opinion { importance: Importance::None, ..says(&i, Verdict::Fine) })), "There is nothing in it for you.");
        assert_eq!(sentence(&i, Some(&Opinion { read: false, ..says(&i, Verdict::Fine) })), "Its maker's update log could not be found, so you decide.");
        i.stage = Stage::Decide;
        i.reasons = vec!["This is a test version.".into()];
        assert_eq!(sentence(&i, Some(&says(&i, Verdict::Fine))), "This is a test version.");
        assert_eq!(sentence(&i, Some(&says(&i, Verdict::Stop))), "Look first. Because.");
        i.advice = Advice::FixFirst;
        i.reasons.insert(0, "It is running now.".into());
        assert_eq!(sentence(&i, None), "It is running now.");
        assert!(sentence(&update("system", "pacman"), None).contains("first system update"));
    }

    /// `(name, importance, needs)`, all fine and old enough.
    fn check<R>(list: &[(&str, Importance, &[&str])], ask: impl Fn(&[Item], &Known) -> R) -> R {
        let items: Vec<Item> = list.iter().map(|(n, ..)| update("npm", n)).collect();
        let opinions = items.iter().zip(list).map(|(i, (_, importance, needs))| (i.id.clone(), Opinion { importance: *importance, needs: needs.iter().map(|n| format!("npm:{n}")).collect(), needed: vec!["1.0.1".into(); needs.len()], ..says(i, Verdict::Fine) })).collect();
        ask(&items, &Known { items: &items, opinions: &opinions, approve: true, past: &[], now: fine(&items[0]).at })
    }

    #[test]
    fn the_most_important_comes_first_with_what_belongs_to_it() {
        use Importance::{Critical, Important, None as Nothing, Normal};
        let order = |list: &[(&str, Importance, &[&str])]| check(list, |items, all| sorted(&(0..items.len()).collect::<Vec<_>>(), all).iter().map(|n| items[*n].name.clone()).collect::<Vec<_>>().join(" "));
        assert_eq!(order(&[("a", Nothing, &[]), ("b", Normal, &[]), ("c", Important, &[]), ("d", Critical, &[]), ("e", Normal, &[])]), "d c b e a");
        // The one that is needed stands with the one that needs it, also over two steps and wherever they are in the check.
        assert_eq!(order(&[("a", Nothing, &[]), ("b", Important, &[]), ("c", Normal, &[]), ("d", Important, &["a"])]), "d a b c");
        assert_eq!(order(&[("a", Normal, &["b"]), ("x", Important, &[]), ("b", Normal, &["c"]), ("c", Critical, &[])]), "c a b x");
        // Only what is in this part of the list.
        assert_eq!(check(&[("a", Normal, &["b"]), ("b", Critical, &[])], |_, all| sorted(&[0], all)), [0]);
    }

    #[test]
    fn a_word_says_that_it_matters() {
        let i = update("npm", "a");
        let words = |o: Opinion| alone(&i, Some(&o), row_words);
        let with = |importance| Opinion { importance, ..says(&i, Verdict::Fine) };
        assert_eq!(words(with(Importance::Critical)), ("Critical.", "Because.".into()));
        assert_eq!(words(with(Importance::Important)), ("Important.", "Because.".into()));
        assert_eq!(words(with(Importance::Normal)), ("", "Fine. Because.".into()));
        assert_eq!(words(Opinion { verdict: Verdict::Wait, ..with(Importance::Important) }), ("Important.", "Wait. Because.".into()));
        // Without the maker's log nobody knows, and what is done does not matter any more.
        assert_eq!(words(Opinion { read: false, ..with(Importance::Critical) }).0, "");
        let done = Item { status: Status::Current, ..i.clone() };
        assert_eq!(alone(&done, Some(&with(Importance::Critical)), row_words), ("", "Up to date.".into()));
        assert_eq!(alone(&i, None, row_words).0, "");
    }

    #[test]
    fn its_own_page_says_what_it_is_worth() {
        use Importance::{Critical, Important, None as Nothing, Normal};
        let mut i = update("npm", "a");
        let on_page = |i: &Item, o: &Opinion| alone(i, Some(o), worth_in_words).join(" ");
        let with = |i: &Item, importance| Opinion { importance, ..says(i, Verdict::Fine) };
        assert!(on_page(&i, &with(&i, Critical)).contains("only its maker says so"));
        assert_eq!(on_page(&i, &with(&i, Normal)), "Useful, but not urgent.");
        assert_eq!(on_page(&i, &with(&i, Nothing)), "Nothing in it that you would notice. It can wait. You do not have to do anything.");
        let unread = on_page(&i, &Opinion { read: false, ..with(&i, Critical) });
        assert_eq!(unread, "What it is worth is not known. It waits for you. Its maker's update log could not be found, so you decide.");
        assert!(on_page(&i, &Opinion { verdict: Verdict::Stop, ..with(&i, Normal) }).ends_with("It waits for you."));
        i.meta.insert(HOLES.into(), "1.0.1\tGitHub\tA web page could read any file".into());
        let said = on_page(&i, &with(&i, Critical));
        assert!(said.contains("confirmed by GitHub: A web page") && !said.contains("only its maker"), "{said}");
        // Too new: it says so, and asks nothing.
        i.meta.clear();
        i.target.as_mut().unwrap().published = Some(fine(&i).at - 5 * 86_400);
        assert!(on_page(&i, &with(&i, Normal)).contains("You do not have to do anything. Version 1.0.1 is only 5 days old."));
        // Both sides of what belongs together.
        let pair = check(&[("a", Important, &["b", "c"]), ("b", Nothing, &[]), ("c", Normal, &[])], |items, all| items.iter().map(|i| worth_in_words(i, all).join(" ")).collect::<Vec<_>>());
        assert!(pair[0].ends_with("It needs b and c, which go first.") && pair[1] == "Nothing in it that you would notice. a needs it.", "{pair:?}");
        // What it needs waits, said once.
        let waits = check(&[("a", Important, &["b"]), ("b", Normal, &[])], |items, all| {
            let mut opinions = all.opinions.clone();
            opinions.get_mut("npm:b").unwrap().verdict = Verdict::Wait;
            worth_in_words(&items[0], &Known { opinions: &opinions, ..*all }).join(" ")
        });
        assert!(waits.ends_with("needs it. It waits for you. It needs b first, and b waits for you.") && !waits.contains("goes first"), "{waits}");
        assert!(alone(&Item { status: Status::Current, ..i.clone() }, None, worth_in_words).is_empty());
    }

    #[test]
    fn the_big_words_stay_true() {
        let f = Facts { ready: 12, fine: 12, decide: 3, wait: 3, all: 90, ticked: 12, approve: true, allowed: true, who: "Claude".into(), ..Default::default() };
        let h = at_rest(&f);
        assert_eq!((h.title.as_str(), h.number), ("12 updates are ready.", Some((12, "ready".into()))));
        assert_eq!(h.sub, "Claude looked at all of them and found nothing worrying. 3 more need a word from you.");
        assert_eq!(h.press, Some((Press::Start, "Update these 12".into(), true)));
        // Nobody looked, so nobody "found nothing worrying".
        for f in [Facts { fine: 0, ticked: 0, ..f.clone() }, Facts { approve: false, ticked: 0, ..f.clone() }] {
            let h = at_rest(&f);
            assert!(!h.sub.contains("worrying") && h.press == Some((Press::Start, "Tick what you want to update".into(), false)), "{h:?}");
        }
        assert!(at_rest(&Facts { fine: 0, allowed: false, ..f }).sub.contains("switched off"));
        // Fresh versions and failed checks are not "up to date".
        let none = Facts { all: 90, ..Default::default() };
        assert_eq!(at_rest(&none).title, "Everything is up to date.");
        assert_eq!(at_rest(&Facts { wait: 1, ..none.clone() }).title, "Nothing to do right now.");
        let h = at_rest(&Facts { unchecked: 2, ..none });
        assert!(h.number == Some((2, "not checked".into())) && !h.title.contains("up to date"), "{h:?}");
    }

    #[test]
    fn the_end_tells_what_failed() {
        let t = |outcome| Transaction { id: String::new(), plan: crate::sources::new_plan(&update("npm", "a"), Action::Update, None, vec![]), started: 0, finished: Some(9), outcome, backup: None };
        let h = after(&[t(Outcome::Done), t(Outcome::Done)], 360, true);
        assert_eq!((h.title.as_str(), h.number), ("All 2 are done.", None));
        assert_eq!(h.sub, "It took 6 minutes. There is a new kernel: restart when it suits you.");
        let h = after(&[t(Outcome::Done), t(Outcome::RolledBack("x".into())), t(Outcome::Skipped("y".into())), t(Outcome::Unknown)], 5, false);
        assert_eq!((h.title.as_str(), h.number), ("1 of 4 are done.", Some((1, "of 4 done".into()))));
        assert_eq!(h.sub, "It took 5 seconds. 1 needs a look. 1 did not work, and its old version is back. 1 was left as it is.");
        let mut done = t(Outcome::Done);
        assert_eq!(result_line(&done, ""), "Done in 9 seconds.");
        done.plan.check = Some(Default::default());
        assert_eq!(result_line(&done, ""), "Done in 9 seconds.");
        done.plan.check.as_mut().unwrap().contains = Some("2".into());
        assert_eq!(result_line(&done, ""), "Checked: the new version is in place.");
    }

    #[test]
    fn lists_do_not_promise_and_do_not_count_the_system() {
        let mut t = Transaction { id: String::new(), plan: crate::sources::new_plan(&update("npm", "a"), Action::Backup, None, vec![]), started: 5, finished: Some(6), outcome: Outcome::Done, backup: None };
        assert_eq!((done_in(&t), result_line(&t, "")), ("Done.".into(), "Done.".into()));
        t.finished = Some(14);
        assert_eq!(done_in(&t), "Done in 9 seconds.");
        assert_eq!([looked_up("System", 1), looked_up("npm tools", 7), looked_up("Rust", 0)], ["Looked up.", "7 looked up.", "Nothing here."]);
    }

    #[test]
    fn the_main_button_never_takes_the_keyboard_away() {
        assert!(takes_focus(true, false));
        assert!(!takes_focus(true, true) && !takes_focus(false, false));
    }

    #[test]
    fn a_program_from_two_sources_is_one_line() {
        let named = |source: &str, key: &str, name: &str| Item { name: name.into(), ..update(source, key) };
        let items = [
            named("npm", "@openai/codex", "@openai/codex"), named("npm", "a", "a"), named("tool", "codex", "Codex"),
            named("flatpak", "user/x", "Zed"), named("flatpak", "system/x", "Zed"), named("space", "npm", "a"),
        ];
        assert_eq!(same_programs(&items), [vec![0, 2], vec![1], vec![3], vec![4], vec![5]]);
    }

    #[test]
    fn only_the_running_kernel_asks_for_a_restart() {
        let new = |l: &[&str], running: &str| new_kernel(&l.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(), running);
        let both = ["mesa 1 -> 2", "linux-cachyos 7.3 -> 7.4", "linux-cachyos-headers 7.3 -> 7.4"];
        assert!(new(&both, "linux-cachyos"));
        assert!(!new(&both, "linux-cachyos-lts") && !new(&both, ""));
        assert!(!new(&["linux-firmware 1 -> 2", "New: linux-cachyos 7.4"], "linux-cachyos"));
        // On this computer: what owns the modules of `uname -r`.
        let running = running_kernel();
        assert!(running.is_empty() || crate::util::run_ok(&["pacman", "-Q", &running], 20).is_ok(), "{running}");
    }

    #[test]
    fn the_button_can_be_pressed_while_it_reads() {
        assert_eq!(while_reading(false, 0), (Press::Start, "Still reading".into(), false));
        assert_eq!(while_reading(false, 1), (Press::Start, "Update when it is read".into(), true));
        // Also when nothing is left that could run: the press can always be taken back.
        assert_eq!((while_reading(true, 0).0, while_reading(true, 3).2), (Press::NotNow, true));
    }

    #[test]
    fn a_yes_never_covers_an_opinion_nobody_has_seen() {
        let i = update("npm", "a");
        let (fine, wait) = (says(&i, Verdict::Fine), says(&i, Verdict::Wait));
        let unseen = Yes::to(&i, None);
        assert!(after_reading(&i, None, false, Some(&unseen)).is_ok() && after_reading(&i, Some(&fine), false, Some(&unseen)).is_ok());
        assert_eq!(after_reading(&i, Some(&wait), false, Some(&unseen)).unwrap_err(), "Wait, says Claude, and you had not seen that yet. It stays ticked.");
        // Shown at the press, so the owner knew. Another reason is another opinion, and so is a worse one.
        let seen = Yes::to(&i, Some(wait.clone()));
        assert!(after_reading(&i, Some(&wait), false, Some(&seen)).is_ok());
        for other in [Opinion { reason: "It deletes files.".into(), ..wait.clone() }, says(&i, Verdict::Stop)] {
            assert!(after_reading(&i, Some(&other), false, Some(&seen)).is_err());
        }
        // Ticked after the press: nobody was asked about it, but what may run without a tick does.
        assert!(after_reading(&i, None, false, None).unwrap_err().contains("after you had pressed"));
        assert!(after_reading(&i, Some(&fine), true, None).is_ok());
        // A yes to one version is none to the next.
        let mut newer = i.clone();
        newer.target.as_mut().unwrap().version = "9.0.0".into();
        assert!(!seen.covers(&newer, None));
    }

    fn ended(source: &str, action: Action, outcome: Outcome, started: i64) -> Transaction {
        Transaction { id: String::new(), plan: crate::sources::new_plan(&update(source, "x"), action, None, vec![]), started, finished: None, outcome, backup: None }
    }

    #[test]
    fn a_changed_list_is_looked_at_once_more_and_only_once() {
        let left = |why: &str| Outcome::Skipped(why.into());
        let all = [
            ended("system", Action::Update, left(engine::LIST_CHANGED), 0), ended("npm", Action::Update, left(engine::NOT_STARTED), 0), ended("uv", Action::Update, Outcome::Done, 0),
            ended("flatpak", Action::Update, left(&format!("{} x", engine::ASKED)), 0), ended("aur", Action::Uninstall, left(engine::LIST_CHANGED), 0),
        ];
        assert_eq!(to_look_at(&all, false, false), ["system:x", "npm:x"]);
        assert!(to_look_at(&all, true, false).is_empty() && to_look_at(&all, false, true).is_empty());
    }

    #[test]
    fn without_the_system_only_what_needs_no_rights_goes_on() {
        let [system, aur, npm, tool] = ["system", "aur", "npm", "tool"].map(|s| update(s, "x"));
        let all = |may| [(&system, may, true), (&aur, true, false), (&npm, true, false), (&tool, true, true), (&npm, false, false)];
        assert_eq!(second_part(&all(true), true), [true, true, true, true, false]);
        assert_eq!(second_part(&all(false), true), [false, false, true, false, false]);
        // It has to wait as well when the second look brought nothing about it, but not when it was never part of this.
        assert_eq!(second_part(&all(true)[1..], true), [false, true, false, false]);
        assert_eq!(second_part(&all(true)[1..], false), [true, true, true, false]);
    }

    /// b13's report: at the second look an update ticked by hand went without a needed one that had been left out.
    #[test]
    fn what_is_left_out_at_the_second_look_holds_back_what_needs_it() {
        check(&[("a", Importance::Normal, &["b"]), ("b", Importance::Normal, &[]), ("c", Importance::Normal, &["b"])], |items, all| {
            // Everything is ticked by hand.
            let by_hand = Known { approve: false, ..*all };
            let plan = |n: usize| crate::sources::new_plan(&items[n], Action::Update, None, vec![]);
            let needs = |plans: &[Plan]| plans.iter().map(|p| p.needs.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>()).collect::<Vec<_>>();
            // "a" together with "b", and "b" is left out later.
            let mut plans = [plan(0), plan(1)];
            let alone = needs_at_first(&mut plans, &[], &by_hand);
            assert_eq!((needs(&plans), alone.len()), (vec![vec!["npm:b".to_owned()], vec![]], 0));
            // "b" was ticked too, but could not be planned: "a" does not go without it, now or later.
            let mut plans = [plan(0)];
            let alone = needs_at_first(&mut plans, &["npm:b"], &by_hand);
            assert_eq!((needs(&plans), alone.len()), (vec![vec!["npm:b".to_owned()]], 0));
            let mut later = [plan(0)];
            needs_again(&mut later, &by_hand, &alone);
            assert_eq!(needs(&later), [["npm:b"]]);
            // "c" without "b" from the beginning: that was the owner's word, and it stays.
            let mut plans = [plan(2)];
            let alone = needs_at_first(&mut plans, &[], &by_hand);
            assert_eq!((needs(&plans), &alone[..]), (vec![vec![]], &[("npm:c".to_owned(), "npm:b".to_owned())][..]));
            needs_again(&mut plans, &by_hand, &alone);
            assert_eq!(needs(&plans), [[""; 0]]);
            // By themselves they never go without it.
            needs_at_first(&mut plans, &[], all);
            assert_eq!(needs(&plans), [["npm:b"]]);
        });
    }

    #[test]
    fn the_history_shows_a_round_once() {
        let changed = |at| ended("system", Action::Update, Outcome::Skipped(engine::LIST_CHANGED.into()), at);
        let past = [ended("system", Action::Update, Outcome::Done, 10_300), ended("npm", Action::Update, Outcome::Done, 10_200), changed(10_000), changed(5_000), ended("system", Action::Update, Outcome::Failed("x".into()), 4_000)];
        // The one before belongs to another round, and a failure is always worth knowing.
        assert_eq!((0..5).map(|n| is_last_word(&past, n)).collect::<Vec<_>>(), [true, true, false, true, true]);
    }

    #[test]
    fn the_password_is_announced_exactly_when_something_needs_it() {
        let [system, aur, npm] = ["system", "aur", "npm"].map(|s| update(s, "x"));
        let says = |ticked: &[(&Item, bool)]| hint(ticked).map(|(icon, text)| (icon == "ua-lock-symbolic", text.contains("password once"), text.contains("terminal")));
        assert_eq!(says(&[(&npm, false)]), None);
        assert_eq!(says(&[(&system, true), (&npm, false)]), Some((true, true, false)));
        assert_eq!(says(&[(&aur, true)]), Some((true, true, false)));
        assert_eq!(says(&[(&aur, false)]), Some((false, false, true)));
        assert_eq!(says(&[(&npm, true)]), Some((true, true, false)));
        // One of each kind: only the one that is not routine is named.
        let odd = Item { name: "odd".into(), ..update("aur", "odd") };
        assert_eq!(hint(&[(&aur, true), (&odd, false)]).unwrap().1, "Asks for your password once. A terminal opens for odd and asks once more.");
        assert_eq!(hint(&[(&aur, false), (&odd, false)]).unwrap().1, "A terminal opens for 2 community packages.");
    }

    #[test]
    fn a_rule_against_a_recommended_update_says_why() {
        let sentence = |i: &Item, o: Option<&Opinion>| alone(i, o, sentence);
        // As for Rust and tools that can only take the newest: nothing in their own reasons explains it.
        let mut i = update("flatpak", "a");
        i.meta.remove(NEW_COMMIT);
        i.reasons = vec!["Projects keep using theirs.".into()];
        assert!(sentence(&i, Some(&says(&i, Verdict::Fine))).contains("which build it offers"));
        i.advice = Advice::YourCall;
        assert_eq!(sentence(&i, None), "Projects keep using theirs.");
    }
}
