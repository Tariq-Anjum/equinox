//! The whole story without touching anything: a pretend check, assistant and run. The story is the file UPDATE_ALL_DEMO names.
//! UPDATE_ALL_DEMO_SPEED makes it faster (2: twice as fast).
use super::*;
use crate::assistant::{self, Look};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::mpsc::Receiver;

const STUCK: &str = "The administrator rights could not be given up, so nothing more was started.";

#[derive(Clone)]
pub(super) struct Demo {
    file: PathBuf,
    speed: f64,
    /// Questions so far, in the talk.
    asked: Arc<std::sync::atomic::AtomicUsize>,
    /// The password was given and counts.
    open: Arc<AtomicBool>,
    /// The list has changed once in this check.
    changed: Arc<AtomicBool>,
    /// Those of `unplanned` that have had their first try.
    tried: Arc<Mutex<HashSet<String>>>,
    /// The story's history and what was pretended since.
    past: Arc<Mutex<Option<Vec<Transaction>>>>,
}

/// What the file holds besides the scan.
#[derive(Deserialize, Default)]
#[serde(default)]
pub(super) struct Story {
    /// By item id: verdict, importance, the ids it needs, and why. Without any the assistant does not answer.
    opinions: BTreeMap<String, (Verdict, Importance, Vec<String>, String)>,
    /// Those whose maker's log was not found.
    unread: Vec<String>,
    /// Addresses that go with an opinion.
    links: BTreeMap<String, Vec<String>>,
    /// Endings other than "Done", by item id.
    run: BTreeMap<String, Outcome>,
    /// Lines that join the list of an item while the run has already begun, once.
    changes: BTreeMap<String, Vec<String>>,
    /// Those the second look brings nothing about.
    silent: Vec<String>,
    /// Those whose first plan cannot be made.
    unplanned: Vec<String>,
    /// The rights cannot be given up, so nothing without them is started.
    stuck: bool,
    /// The package of the kernel that is running.
    pub kernel: String,
    /// Why the icon in the bar cannot be had.
    pub no_icon: Option<String>,
    /// What packages are built from, where it is not their own name.
    pub bases: BTreeMap<String, String>,
    pub history: Vec<Transaction>,
    pub settings: Settings,
}

impl Demo {
    pub fn from_env() -> Option<Self> {
        let file = std::env::var_os("UPDATE_ALL_DEMO").map(PathBuf::from)?;
        let speed = std::env::var("UPDATE_ALL_DEMO_SPEED").ok().and_then(|s| s.parse().ok()).filter(|s| *s > 0.).unwrap_or(1.);
        Some(Self::new(file, speed))
    }

    pub fn new(file: impl Into<PathBuf>, speed: f64) -> Self {
        Self { file: file.into(), speed, asked: Arc::default(), open: Arc::default(), changed: Arc::default(), tried: Arc::default(), past: Arc::default() }
    }

    fn kept<R>(&self, f: impl FnOnce(&mut Vec<Transaction>) -> R) -> R {
        f(self.past.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(|| self.story().history))
    }

    pub fn history(&self) -> Vec<Transaction> {
        self.kept(|past| past.clone())
    }

    pub fn try_plan(&self, item: &Item, action: Action, target: Option<Candidate>) -> Result<Plan> {
        let first = self.tried.lock().unwrap_or_else(|e| e.into_inner()).insert(item.id.clone());
        if first && self.story().unplanned.contains(&item.id) {
            return Err("The download did not finish.".into());
        }
        Ok(Self::plan(item.clone(), action, target))
    }

    fn read<T: serde::de::DeserializeOwned>(&self) -> Result<T> {
        let text = std::fs::read(&self.file).map_err(|e| format!("Could not read the demo file. {e}"))?;
        serde_json::from_slice(&text).map_err(|e| format!("Could not open the demo data. {e}"))
    }

    pub fn story(&self) -> Story {
        self.read().unwrap_or_default()
    }

    fn nap(&self, ms: u64) {
        std::thread::sleep(Duration::from_secs_f64(ms as f64 / 1000. / self.speed));
    }

    pub fn scan(&self, on: &(dyn Fn(Event) + Sync)) -> Result<Scan> {
        let mut scan: Scan = self.read()?;
        // As the real one does with what was cut off.
        self.kept(|past| past.iter_mut().filter(|t| t.outcome == Outcome::Running).for_each(|t| t.outcome = Outcome::Unknown));
        let sources: Vec<(&str, &str)> = crate::sources::ALL.iter().map(|(name, key, _)| (*name, *key)).collect();
        on(Event::ScanStarted { sources: sources.iter().map(|(n, _)| (*n).to_owned()).collect() });
        for (name, key) in sources {
            self.nap(260);
            let found = scan.items.iter().filter(|i| i.source == key).count();
            let problem = scan.problems.iter().find(|(s, _)| s == name).map(|(_, p)| p.clone());
            on(Event::SourceDone { source: name.into(), found, problem });
        }
        scan.finished = crate::util::now();
        self.changed.store(false, Ordering::Release);
        Ok(scan)
    }

    /// Everything as it is after the list has changed.
    pub fn look_again(&self) -> Vec<Item> {
        self.nap(1200);
        let (mut scan, Story { changes, silent, .. }): (Scan, _) = (self.read().unwrap_or_default(), self.story());
        scan.items.retain(|i| !silent.contains(&i.id));
        for item in &mut scan.items {
            for line in changes.get(&item.id).into_iter().flatten() {
                item.details.push(line.clone());
                if let [name, _, _, new] = line.split(' ').collect::<Vec<_>>()[..] {
                    item.meta.entry("list".into()).or_default().push_str(&format!("\nextra/{name} {new}"));
                }
            }
            let count = item.details.iter().filter(|l| state::package(l).is_some()).count();
            if let Some(t) = item.target.as_mut().filter(|_| changes.contains_key(&item.id)) {
                t.version = format!("{count} updates");
            }
        }
        scan.items
    }

    pub fn lists(&self)-> Vec<assistant::Listed> {
        self.nap(900);
        let model = |id: &str, name: &str, efforts: &str| assistant::Model { id: id.into(), name: name.into(), efforts: efforts.split_whitespace().map(str::to_owned).collect() };
        let listed = |tool: &str, models: Vec<assistant::Model>| assistant::Listed { tool: tool.into(), name: assistant::tool_name(tool).into(), models, problem: None };
        let many = ["deepseek-v4", "glm-5.3", "kimi-k3", "llama-5-70b", "mistral-large-4", "qwen-4-coder", "gemma-4-27b", "nemotron-4", "phi-6", "command-b", "minimax-m3"].map(|m| {
            let id = format!("openrouter/maker/{m}");
            model(&id, &id, "low medium high xhigh")
        });
        vec![
            listed("claude", vec![model("opus", "Opus 5.6", "low medium high xhigh max"), model("sonnet", "Sonnet 5.6", "low medium high max"), model("haiku", "Haiku 5.5", "")]),
            listed("codex", vec![model("gpt-6.3-astra", "Astra 6.3", "low medium high"), model("gpt-6.2-sol", "Sol 6.2", "low medium high xhigh max ultra persistent")]),
            listed("pi", many.into_iter().chain([model("google/gemini-4-pro", "google/gemini-4-pro", "low medium high")]).collect()),
            listed("opencode", vec![]),
        ]
    }

    /// Codex is the one that does not work.
    pub fn try_out(&self, choice: &Choice) -> Result<f64> {
        self.nap(1500);
        if choice.tool == "codex" { Err("Codex could not answer: you are not signed in there.".into()) } else { Ok(3.1) }
    }

    pub fn switch_icon(&self, on: bool) -> String {
        self.nap(1500);
        format!("Demo: the icon would be {} your bar now.", if on { "in" } else { "out of" })
    }

    /// Two answers, then an error, then from the start.
    pub fn chat(&self, question: &str, stop: &AtomicBool) -> Result<String> {
        for _ in 0..25 {
            self.nap(100);
            if stop.load(Ordering::Relaxed) {
                return Err("You stopped the answer.".into());
            }
        }
        let n = self.asked.fetch_add(1, Ordering::Relaxed);
        match n % 3 {
            2 => Err("Claude Code did not answer in time.".into()),
            _ if question.contains("Hermes") => Ok("Version 1.0.8 is new, and two people wrote that their settings were gone after the update. The maker says a repair comes this week.\n\nYour 0.22.5 keeps working. I would look again on Saturday.".into()),
            _ => Ok("This is a pretend answer, because this is the demo. In the real window the assistant answers here with what it has read about your updates.".into()),
        }
    }

    pub fn look(&self, items: &[Item], stop: &AtomicBool, on: &(dyn Fn(Look) + Sync)) {
        let story = self.story();
        let by = format!("{}, {}", assistant::tool_name(&story.settings.first.tool), story.settings.first.model);
        let asked: Vec<&Item> = items.iter().filter(|i| assistant::is_asked(i)).collect();
        let mut answered = 0;
        for some in asked.chunks(4) {
            for (n, i) in some.iter().enumerate() {
                self.nap(280);
                on(Look::Reading { id: i.id.clone(), what: if n % 2 == 0 { "the release notes" } else { "problem reports" }.into() });
            }
            self.nap(500);
            on(Look::Asking { ids: some.iter().map(|i| i.id.clone()).collect(), by: assistant::tool_name(&story.settings.first.tool).into() });
            for i in some {
                self.nap(330);
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                if let Some((verdict, importance, needs, reason)) = story.opinions.get(&i.id).cloned() {
                    answered += 1;
                    let links = story.links.get(&i.id).cloned().unwrap_or_default();
                    let needed = needs.iter().map(|n| items.iter().find(|i| i.id == *n).and_then(|i| i.target.as_ref()).map_or(String::new(), |t| t.version.clone())).collect();
                    let opinion = Opinion { verdict, importance, needs, needed, read: !story.unread.contains(&i.id), reason, links, by: by.clone(), at: crate::util::now(), about: i.change() };
                    on(Look::Opinion { id: i.id.clone(), opinion });
                }
            }
        }
        if answered < asked.len() {
            on(Look::Trouble { id: String::new(), text: format!("Claude Code gave no usable answer for {} of {} updates.", asked.len() - answered, asked.len()) });
        }
        on(Look::Finished { asked: asked.len(), answered, tokens: 0 });
    }

    /// The steps are never carried out. Those for the system and routine community packages are there so that the password is asked for.
    pub fn plan(item: Item, action: Action, target: Option<Candidate>) -> Plan {
        let routine = item.source == "aur" && item.meta.get(ROUTINE).is_some_and(|r| r == "1");
        let list: Vec<String> = item.details.iter().filter(|l| state::package(l).is_some()).cloned().collect();
        let version = target.map(|c| c.version);
        Plan {
            item: item.id,
            name: item.name,
            action,
            from: item.installed,
            to: version.clone(),
            warnings: item.reasons,
            undo: item.undo,
            busy: vec![],
            needs: vec![],
            steps: match item.source.as_str() {
                "system" => vec![Step::Admin(Admin::Upgrade { list, replaces: vec![] })],
                "aur" if routine && action == Action::Update => vec![Step::Admin(Admin::Install { files: vec![], list: item.details, built_from: None })],
                _ => vec![],
            },
            before: None,
            check: (action == Action::Update).then(|| Check { contains: version, ..Check::default() }),
        }
    }

    /// The word "wrong" is the only wrong password.
    fn password(&self, on: &(dyn Fn(Event) + Sync), answers: &Receiver<Option<Password>>) -> Result<()> {
        for wrong in 0..3 {
            on(Event::NeedPassword { wrong });
            let word = answers.recv().ok().flatten().ok_or("No password was given.")?;
            self.nap(500);
            if word.text() != "wrong" {
                self.open.store(true, Ordering::Release);
                return Ok(());
            }
        }
        Err("Too many wrong passwords. On a real run the computer would now lock your password for about ten minutes.".into())
    }

    pub fn unlock(&self, on: &(dyn Fn(Event) + Sync), answers: &Receiver<Option<Password>>) -> Result<()> {
        self.password(on, answers)
    }

    /// Ends the rights with the round, as the end of the real worker does.
    pub fn end(&self) {
        self.open.store(false, Ordering::Release);
    }

    pub fn run(&self, plans: Vec<Plan>, on: &(dyn Fn(Event) + Sync), stop: &AtomicBool, answers: &Receiver<Option<Password>>) -> Result<Vec<Transaction>> {
        if plans.iter().any(admin::needed) && !self.open.load(Ordering::Acquire) {
            self.password(on, answers)?;
        }
        let (Story { run: endings, changes, stuck, .. }, total) = (self.story(), plans.len());
        let mut waits = false;
        let mut done = vec![];
        for (index, plan) in plans.into_iter().enumerate() {
            on(Event::Started { index, total, name: plan.name.clone() });
            let started = crate::util::now();
            let outcome = if stop.load(Ordering::Acquire) {
                Outcome::Skipped("You stopped the run.".into())
            } else if stuck && !admin::needed(&plan) {
                Outcome::Skipped(STUCK.into())
            } else if waits {
                Outcome::Skipped(engine::NOT_STARTED.into())
            } else if changes.contains_key(&plan.item) && plan.action == Action::Update && !self.changed.swap(true, Ordering::AcqRel) {
                on(Event::Output { line: format!("Demo: the list of {} has changed", plan.name) });
                self.nap(900);
                waits = plan.item.starts_with("system:");
                Outcome::Skipped(engine::LIST_CHANGED.into())
            } else {
                on(Event::Output { line: format!("Demo: pretending to change {}", plan.name) });
                self.work(&plan, on);
                endings.get(&plan.item).filter(|_| plan.action == Action::Update).cloned().unwrap_or(Outcome::Done)
            };
            let backup = (outcome == Outcome::Done && !admin::needed(&plan) && plan.action == Action::Update).then(PathBuf::new);
            let t = Transaction { id: format!("demo-{started}-{index}"), plan, started, finished: Some(crate::util::now()), outcome, backup };
            on(Event::Finished { transaction: Box::new(t.clone()) });
            done.push(t);
        }
        if stuck {
            on(Event::Output { line: STUCK.into() });
        }
        self.kept(|past| drop(past.splice(..0, done.iter().rev().cloned())));
        Ok(done)
    }

    /// Progress in the words the real worker uses.
    fn work(&self, plan: &Plan, on: &(dyn Fn(Event) + Sync)) {
        let Some(Step::Admin(Admin::Upgrade { list, .. })) = plan.steps.first() else {
            return self.nap(1100);
        };
        let names: Vec<&str> = list.iter().filter_map(|l| l.split(' ').next()).collect();
        let part = |done: f64, text: String| {
            on(Event::Output { line: format!("{text}...") });
            on(Event::Part { done, text });
        };
        for (from, verb, nap) in [(0., "Downloading", 30), (0.4, "Upgrading", 60)] {
            for (n, name) in names.iter().enumerate() {
                part(from + 0.4 * (n + 1) as f64 / names.len() as f64, format!("{verb} {name}"));
                self.nap(nap);
            }
        }
        for (n, text) in ["Reloading system manager configuration", "Updating module dependencies", "Writing the start-up files"].iter().enumerate() {
            part(0.8 + 0.2 * (n + 1) as f64 / 3., (*text).into());
            self.nap(500);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(id: &str) -> Plan {
        Demo::plan(crate::policy::tests::update("npm", id), Action::Update, None)
    }

    fn quick() -> Demo {
        Demo::new("tests/fixtures/demo.json", 1000.)
    }

    #[test]
    fn stop_finishes_the_current_item_only() {
        let stop = AtomicBool::new(false);
        let on = |ev| {
            if let Event::Started { index, total, .. } = ev
                && index == 0
            {
                assert_eq!(total, 2);
                stop.store(true, Ordering::Release);
            }
        };
        // The first one was already allowed when the stop came.
        let first = |ev: Event| {
            if matches!(ev, Event::Output { .. }) {
                on(Event::Started { index: 0, total: 2, name: String::new() });
            }
        };
        let rows = quick().run(vec![plan("a"), plan("b")], &first, &stop, &mpsc::channel().1).unwrap();
        assert_eq!(rows[0].outcome, Outcome::Done);
        assert!(matches!(rows[1].outcome, Outcome::Skipped(_)));
    }

    #[test]
    fn the_story_has_every_part() {
        let demo = quick();
        let scan = demo.scan(&|_| {}).unwrap();
        let story = demo.story();
        let known = |id: &String| scan.items.iter().any(|i| i.id == *id);
        assert!(story.opinions.keys().chain(story.run.keys()).chain(story.changes.keys()).all(known) && story.changes.len() == 1);
        assert!(crew::is_stuck(STUCK));
        // Every importance is there, and one that goes along only because another one needs it.
        let opinions: BTreeMap<String, Opinion> = {
            let all = std::sync::Mutex::new(BTreeMap::new());
            demo.look(&scan.items, &AtomicBool::new(false), &|l| if let Look::Opinion { id, opinion } = l { drop(all.lock().unwrap().insert(id, opinion)) });
            all.into_inner().unwrap()
        };
        let runs = |opinions: &BTreeMap<String, Opinion>, id: &str| {
            let all = policy::Known { items: &scan.items, opinions, approve: true, past: &story.history, now: crate::util::now() };
            policy::may_run(scan.items.iter().find(|i| i.id == id).unwrap(), &all).is_ok()
        };
        assert_eq!(opinions.values().map(|o| o.importance).collect::<std::collections::BTreeSet<_>>().len(), 4);
        let (by, needed) = opinions.iter().find_map(|(id, o)| Some((id, o.needs.first()?))).unwrap();
        assert!(opinions[needed].importance == Importance::None && runs(&opinions, by) && runs(&opinions, needed));
        let mut without = opinions.clone();
        without.remove(by);
        assert!(!runs(&without, needed));
        // A hole somebody else confirms, a log nobody found, and a word against it. The first runs, the others wait for the owner.
        let holes = scan.items.iter().filter(|i| i.meta.contains_key(HOLES)).map(|i| &i.id).collect::<Vec<_>>();
        assert!(!holes.is_empty() && holes.iter().all(|id| opinions[*id].importance == Importance::Critical && runs(&opinions, id)));
        assert!(!story.unread.is_empty() && story.unread.iter().all(|id| known(id) && !runs(&opinions, id)));
        // One that waits only because what it needs waits.
        assert!(opinions.iter().any(|(id, o)| o.verdict == Verdict::Fine && !runs(&opinions, id) && o.needs.iter().any(|n| opinions[n].verdict == Verdict::Wait)));
        assert!([Verdict::Wait, Verdict::Stop].iter().all(|v| opinions.values().any(|o| o.verdict == *v)));
        assert!(story.run.values().any(|o| matches!(o, Outcome::RolledBack(_))));
        let waits = scan.items.iter().filter(|i| assistant::is_asked(i)).count();
        assert_eq!(story.opinions.len(), waits);
        let (send, answers) = mpsc::channel();
        let system: Vec<Plan> = scan.items.iter().filter(|i| i.source == "system").map(|i| Demo::plan(i.clone(), Action::Update, None)).collect();
        for word in ["wrong", "right"] {
            send.send(Password::try_from(word.to_owned()).ok()).unwrap();
        }
        let asked = std::sync::Mutex::new(vec![]);
        let on = |e| {
            if let Event::NeedPassword { wrong } = e {
                asked.lock().unwrap().push(wrong);
            }
        };
        assert_eq!(demo.run(system, &on, &AtomicBool::new(false), &answers).unwrap().len(), 1);
        assert_eq!(*asked.lock().unwrap(), [0, 1]);
    }
}
