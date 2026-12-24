use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::sync::atomic::AtomicBool;
use update_all::model::*;
use update_all::{admin, assistant, bar, engine, policy, sources, util, window, worker};

const HELP: &str = "Equinox: one place to update this computer

  update-all                      open the window
  update-all status               check everything and list it (changes nothing)
  update-all status --json        the same, for other programs
  update-all update [ID...]       update the recommended items, or the ones named
  update-all rollback ID [VERSION]
  update-all backup ID | uninstall ID | test ID | clean ID
  update-all hold ID | unhold ID
  update-all history
  update-all assistant            let the assistant check what waits now (changes nothing)
  update-all assistant tools      the AI tools and models on this computer
  update-all assistant try        test the chosen ones with one tiny question each
  update-all assistant ask “…”    ask the assistant something about the updates
  update-all clear-lock           clear the old mark that blocks updates after going back to a snapshot
  update-all help

IDs come from “status”, for example npm:@openai/codex. Every change is shown first and needs a yes.";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let administrator = std::fs::metadata("/proc/self").is_ok_and(|m| m.uid() == 0);
    let result = if administrator { Err("Start this app as yourself, not as administrator. It asks for your password when it needs it.".into()) } else { command(&words) };
    if let Err(e) = result {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn command(words: &[&str]) -> Result<()> {
    match words {
        [] => std::process::exit(window::run()),
        ["status" | "scan"] | ["update", "--check"] => {
            show(&scan());
            Ok(())
        }
        ["status" | "scan", "--json"] => serde_json::to_string_pretty(&tell_bar(engine::scan(&|_| {}))).map(|t| println!("{t}")).map_err(|e| e.to_string()),
        ["update", ids @ ..] => update(ids),
        ["rollback", id] => act(id, Action::Rollback, None),
        ["rollback", id, version] => act(id, Action::Rollback, Some(version)),
        ["backup", id] => act(id, Action::Backup, None),
        ["uninstall", id] => act(id, Action::Uninstall, None),
        ["test", id] => act(id, Action::Test, None),
        ["clean", id] => act(id, Action::Clean, None),
        ["hold", id] => engine::set_hold(id, true),
        ["unhold", id] => engine::set_hold(id, false),
        ["clear-lock"] => sources::pacman::clear_lock(),
        ["history"] => {
            engine::history().iter().for_each(|t| println!("{}  {:<28} {:<26} {}", t.id, t.plan.name, t.plan.action.label(), outcome(&t.outcome)));
            Ok(())
        }
        // Used by the app itself.
        ["terminal", id] => engine::run_in_terminal(id, true),
        ["work"] => worker::serve(),
        ["check-system", start] => sources::pacman::check_system(start),
        ["appimage-version", file] => sources::catalog::appimage_version(file).map(|v| println!("{v}")),
        ["clear-snapshots"] => sources::space::clear_snapshots(),
        ["help" | "--help" | "-h"] => {
            println!("{HELP}");
            Ok(())
        }
        ["--version" | "-V"] => {
            println!("update-all {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        ["assistant", rest @ ..] => assist(rest),
        _ => unknown(words),
    }
}

fn scan() -> Scan {
    eprintln!("Checking everything. Nothing is changed.");
    tell_bar(scan_some(None))
}

/// The icon in the Noctalia bar shows what a full check found.
fn tell_bar(scan: Scan) -> Scan {
    found(&scan).save(&bar::file());
    scan
}

fn found(scan: &Scan) -> bar::Shown {
    let opinions = assistant::opinions(&scan.items);
    bar::Shown::new(scan, &opinions, &engine::history())
}

fn scan_some(id: Option<&str>) -> Scan {
    engine::scan_some(&|e| {
        match e {
            Event::SourceDone { source, found, problem } => eprintln!("  {source}: {}", problem.unwrap_or_else(|| format!("{found} found"))),
            Event::Output { line } => eprintln!("{line}"),
            _ => {}
        }
    }, id)
}

fn show(scan: &Scan) {
    for stage in Stage::ALL {
        let items: Vec<&Item> = scan.items.iter().filter(|i| i.stage == stage && i.status == Status::Available).collect();
        if items.is_empty() {
            continue;
        }
        println!("\n{} ({})", stage.title(), items.len());
        for i in items {
            let to = i.target.as_ref().map(|t| format!(" -> {}", t.version)).unwrap_or_default();
            println!("  {:<30} {}{to}\n    {} · {}  [{}]", i.name, i.installed.as_deref().unwrap_or("size unknown"), i.advice.label(), i.risk.label(), i.id);
            i.reasons.iter().for_each(|r| println!("    {r}"));
        }
    }
    let list = |title: &str, pick: &dyn Fn(&Item) -> Option<String>| {
        let lines: Vec<String> = scan.items.iter().filter_map(pick).collect();
        if !lines.is_empty() {
            println!("\n{title} ({})\n{}", lines.len(), lines.join("\n"));
        }
    };
    list("Kept at this version", &|i| (i.status == Status::Held).then(|| format!("  {} {}", i.name, i.installed.as_deref().unwrap_or(""))));
    let unasked = |yes: bool| move |i: &Item| match &i.status {
        Status::CannotCheck(why) if i.waits_for_yes().is_some() == yes => Some(format!("  {}: {why}", i.name)),
        _ => None,
    };
    list("Servers that wait for your yes (a press in the window)", &unasked(true));
    list("Could not be checked", &unasked(false));
    list("Not managed yet", &|i| (i.status == Status::NotManaged).then(|| format!("  {}", i.path.as_ref().map(|p| p.display().to_string()).unwrap_or_default())));
    let current = scan.items.iter().filter(|i| i.status == Status::Current).count();
    println!("\nUp to date: {current}");
    scan.problems.iter().for_each(|(s, p)| println!("Problem in {s}: {p}"));
}

fn update(ids: &[&str]) -> Result<()> {
    let scan = scan();
    if let Some(unknown) = ids.iter().find(|id| scan.items.iter().all(|i| i.id != **id)) {
        return Err(format!("Nothing here is called {unknown}."));
    }
    let chosen: Vec<&Item> = scan
        .items
        .iter()
        .filter(|i| if ids.is_empty() { i.advice == Advice::Update && i.risk == Risk::Low && i.actions.contains(&Action::Update) } else { ids.contains(&i.id.as_str()) })
        .filter(|i| {
            let ready = i.status == Status::Available;
            if !ready {
                println!("{}: there is nothing newer to install, or it could not be checked.", i.name);
            }
            ready
        })
        .collect();
    let (opinions, past) = (assistant::opinions(&scan.items), engine::history());
    let all = policy::Known { items: &scan.items, opinions: &opinions, approve: false, past: &past, now: util::now() };
    let (mut plans, mut problems) = (vec![], 0);
    for i in &chosen {
        match engine::plan(i, Action::Update, i.target.as_ref()) {
            Ok(mut p) => {
                // The owner chose these, so nothing waits for one that was not chosen.
                p.needs = policy::needs(i, &all).into_iter().filter(|(id, _)| chosen.iter().any(|c| c.id == *id)).collect();
                plans.push(p);
            }
            Err(e) => {
                println!("{}: {e}", i.name);
                problems += 1;
            }
        }
    }
    apply(plans, Some(scan))?;
    if problems == 0 { Ok(()) } else { Err(format!("{problems} could not be prepared.")) }
}

fn unknown(words: &[&str]) -> Result<()> {
    Err(format!("I do not know “{}”.\n\n{HELP}", words.join(" ")))
}

fn assist(words: &[&str]) -> Result<()> {
    if words != ["tools"] {
        assistant::allowed()?;
    }
    match words {
        [] => look(),
        ["tools"] => {
            assistant::lists(true, &|_| {}).iter().for_each(show_tool);
            Ok(())
        }
        ["try"] => try_out(),
        ["ask", question] => ask(question),
        _ => unknown(words),
    }
}

fn look() -> Result<()> {
    use assistant::Look;
    let settings = assistant::settings()?;
    let items = scan().items;
    let start = std::time::Instant::now();
    eprintln!("The assistant reads about what waits. Nothing is changed.");
    let opinions = assistant::look(&items, &settings, &AtomicBool::new(false), &|l| match l {
        Look::Reading { id, what } => eprintln!("  {id}: reading {what}"),
        Look::Asking { ids, by } => eprintln!("  Asking {by} about {} updates", ids.len()),
        Look::Trouble { id, text } => eprintln!("  {id}{}{text}", if id.is_empty() { "" } else { ": " }),
        Look::Opinion { .. } => {}
        Look::Finished { asked, answered, tokens } => {
            eprintln!("  {answered} of {asked} answered in {:.0} s{}", start.elapsed().as_secs_f64(), if tokens > 0 { format!(", {tokens} tokens used") } else { String::new() });
        }
    });
    let past = engine::history();
    let all = policy::Known { items: &items, opinions: &opinions, approve: settings.approve, past: &past, now: util::now() };
    for (item, o) in items.iter().filter_map(|i| Some((i, opinions.get(&i.id)?))) {
        let word = match o.verdict {
            Verdict::Fine => "Fine",
            Verdict::Wait => "Wait",
            Verdict::Stop => "Stop",
        };
        let importance = match o.importance {
            Importance::Critical => "critical",
            Importance::Important => "important",
            Importance::Normal => "normal",
            Importance::None => "nothing in it for you",
        };
        println!("\n{} -> {}\n  {word}, {importance}: {}  ({})", item.name, item.target.as_ref().map_or("", |t| &t.version), o.reason, o.by);
        o.links.iter().for_each(|l| println!("  {l}"));
        let needs: Vec<String> = policy::needs(item, &all).into_iter().map(|(_, name)| name).collect();
        if !needs.is_empty() {
            println!("  Needs first: {}", needs.join(", "));
        }
        match policy::may_run(item, &all) {
            Ok(()) => println!("  Would run without a tick."),
            Err(held) => println!("  {}: {}", if held.can_wait { "Can wait" } else { "Needs you" }, held.why),
        }
    }
    if opinions.is_empty() { Err("The assistant gave no opinion, so nothing is approved for you.".into()) } else { Ok(()) }
}

fn show_tool(l: &assistant::Listed) {
    println!("\n{} ({} models)", l.name, l.models.len());
    l.problem.iter().for_each(|p| println!("  Not refreshed: {p}"));
    l.models.iter().for_each(|m| println!("  {:<50} {:<36} {}", m.id, if m.name == m.id { "" } else { &m.name }, m.efforts.join(" ")));
}

fn try_out() -> Result<()> {
    let s = assistant::settings()?;
    let mut works = false;
    for c in s.choices() {
        let name = format!("{} {} {}", assistant::tool_name(&c.tool), c.model, c.effort);
        match assistant::try_out(c, &AtomicBool::new(false)) {
            Ok(seconds) => {
                works = true;
                println!("{name}: answered in {seconds:.1} s");
            }
            Err(why) => println!("{name}: {why}"),
        }
    }
    if works { Ok(()) } else { Err("No assistant answers.".into()) }
}

fn ask(question: &str) -> Result<()> {
    let settings = assistant::settings()?;
    let items = scan().items;
    let opinions = assistant::opinions(&items);
    println!("{}", assistant::chat(&settings, &items, &opinions, &[], question, &AtomicBool::new(false))?);
    Ok(())
}

fn act(id: &str, action: Action, version: Option<&str>) -> Result<()> {
    let scan = scan_some(Some(id));
    let item = scan.items.iter().find(|i| i.id == id).ok_or(format!("Nothing here is called {id}."))?;
    let target = match version {
        Some(v) => Some(item.candidates.iter().find(|c| c.version == v).ok_or(format!("Version {v} is not available."))?),
        None => None,
    };
    apply(vec![engine::plan(item, action, target)?], None)
}

/// `checked`: the full check it follows from, for the icon in the bar.
fn apply(plans: Vec<Plan>, checked: Option<Scan>) -> Result<()> {
    if plans.is_empty() {
        println!("\nNothing to do.");
        return Ok(());
    }
    println!();
    for p in &plans {
        println!("{}: {}  {} -> {}", p.action.label(), p.name, p.from.as_deref().unwrap_or("?"), p.to.as_deref().unwrap_or("-"));
        p.warnings.iter().for_each(|w| println!("    {w}"));
        println!("    Undo: {}", p.undo);
        p.steps.iter().for_each(|s| println!("    Step: {s:?}"));
    }
    print!("\nGo ahead with {}? Type yes: ", if plans.len() == 1 { "this".into() } else { format!("these {}", plans.len()) });
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().read_line(&mut answer);
    if answer.trim() != "yes" {
        println!("Nothing was changed.");
        return Ok(());
    }
    let mut rights = admin::Rights::default();
    let live = checked.as_ref().map(|scan| bar::Live::start(bar::file(), found(scan), bar::Running { total: plans.len(), ..Default::default() }));
    let done = engine::execute(
        plans,
        &|e| match e {
            Event::Started { index, total, name } => {
                println!("\n[{}/{total}] {name}", index + 1);
                live.iter().for_each(|l| l.tell(bar::Running { done: index, total, name: name.clone() }));
            }
            Event::Output { line } => println!("  {line}"),
            _ => {}
        },
        &AtomicBool::new(false),
        &admin::on_terminal,
        &mut rights,
    );
    drop(live);
    if let Some(mut scan) = checked {
        let updated = |i: &&mut Item| done.iter().flatten().any(|t| t.plan.item == i.id && t.outcome == Outcome::Done);
        scan.items.iter_mut().filter(updated).for_each(|i| i.status = Status::Current);
        tell_bar(scan);
    }
    let done = done.map_err(|why| format!("Nothing was changed. {why}"))?;
    println!();
    done.iter().for_each(|t| println!("{}: {}", t.plan.name, outcome(&t.outcome)));
    rights.end().map_err(|why| format!("{why} Close this terminal."))?;
    if done.iter().all(|t| t.outcome == Outcome::Done) { Ok(()) } else { Err("Not everything finished.".into()) }
}

fn outcome(o: &Outcome) -> String {
    match o {
        Outcome::Running => "Running".into(),
        Outcome::Done => "Done".into(),
        Outcome::Failed(e) => format!("Failed. {e}"),
        Outcome::RolledBack(e) => format!("Failed, and the earlier version is back and works. {e}"),
        Outcome::Skipped(e) => format!("Skipped. {e}"),
        Outcome::Unknown => "Unknown. No result came back.".into(),
    }
}
