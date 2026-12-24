//! The worker of one round: started when it is first needed, kept for all its batches so that the password is asked once, and ended with the round.
use super::*;
use worker::{Orders, Worker};

/// Said when a worker was gone before the next batch.
pub(super) const REPLACED: &str = "The part that does the work had ended, so a new one was started. If something needs your password, it asks once more.";
/// How the sentence of `admin::Rights::end` begins.
const STUCK: &str = "The administrator rights could not be given up";

/// The rights may still be there, so the worker that has them ends.
pub(super) fn is_stuck(line: &str) -> bool {
    line.starts_with(STUCK)
}

/// Seconds that the password counts without a batch.
const LONGEST: u64 = 15 * 60;

type On<'a> = &'a (dyn Fn(Event) + Sync);
type Answer<T> = Result<Result<T>>;

pub(super) struct Crew {
    exe: PathBuf,
    /// Between two orders. Whoever uses it takes it out.
    worker: Mutex<Option<Worker>>,
    /// The way to it, also while it works.
    line: Mutex<Option<Orders>>,
    pub stop: AtomicBool,
    over: AtomicBool,
    demo: Option<Pretend>,
}

struct Pretend {
    demo: Demo,
    say: mpsc::Sender<Option<Password>>,
    answers: Mutex<mpsc::Receiver<Option<Password>>>,
}

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Crew {
    /// `exe`: `worker::own_program()`, except in tests.
    pub fn new(exe: PathBuf, demo: Option<Demo>) -> Arc<Self> {
        let demo = demo.map(|demo| {
            let (say, answers) = mpsc::channel();
            Pretend { demo, say, answers: Mutex::new(answers) }
        });
        Arc::new(Self { exe, worker: Mutex::default(), line: Mutex::default(), stop: AtomicBool::default(), over: AtomicBool::default(), demo })
    }

    fn start(&self) -> Result<Worker> {
        let worker = Worker::start(&self.exe)?;
        *held(&self.line) = Some(worker.orders());
        // Pressed before there was anybody to tell.
        if self.stop.load(Ordering::Acquire) {
            worker.orders().send(Order::Stop)?;
        }
        Ok(worker)
    }

    /// Only one that has answered can take another order.
    fn keep<T>(&self, worker: Worker, answer: Answer<T>) -> Answer<T> {
        let mut place = held(&self.worker);
        if matches!(answer, Ok(Ok(_))) && !self.over.load(Ordering::Acquire) {
            *place = Some(worker);
        }
        answer
    }

    /// Asks for the password now. It counts until the end of the round, at most 15 minutes without a batch.
    pub fn unlock(&self, on: On) -> Answer<()> {
        if let Some(p) = &self.demo {
            return Ok(p.demo.unlock(on, &held(&p.answers)));
        }
        let mut worker = self.start()?;
        let answer = worker.unlock(LONGEST, on);
        self.keep(worker, answer)
    }

    pub fn run(&self, plans: Vec<Plan>, on: On) -> Answer<Vec<Transaction>> {
        if let Some(p) = &self.demo {
            return Ok(p.demo.run(plans, on, &self.stop, &held(&p.answers)));
        }
        let kept = held(&self.worker).take();
        if let Some(mut worker) = kept {
            let started = Cell::new(false);
            let answer = worker.run(plans.clone(), &|event| {
                started.set(started.get() || matches!(event, Event::Started { .. }));
                on(event);
            });
            let gone = match &answer {
                Err(_) => true,
                Ok(Err(why)) => is_stuck(why),
                Ok(Ok(_)) => false,
            };
            // `Started` comes before anything is done, so without it nothing of this batch was. With it the batch is never sent again.
            if !gone || started.get() {
                return self.keep(worker, answer);
            }
            drop(worker);
            on(Event::Output { line: REPLACED.into() });
        }
        let mut worker = self.start()?;
        // Asked for by the batch itself, the password would count for that one only, and a second one would ask again.
        if plans.iter().any(admin::needed) && !self.stop.load(Ordering::Acquire) {
            let answer = worker.unlock(LONGEST, on);
            if !matches!(answer, Ok(Ok(()))) {
                return answer.map(|a| a.map(|()| vec![]));
            }
        }
        let answer = worker.run(plans, on);
        self.keep(worker, answer)
    }

    pub fn answer(&self, password: Option<Password>) {
        match &self.demo {
            Some(p) => drop(p.say.send(password)),
            None => self.tell(password.map_or(Order::NoPassword, Order::Password)),
        }
    }

    /// Ends the run after what is going on now.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.tell(Order::Stop);
    }

    fn tell(&self, order: Order) {
        if let Some(orders) = &*held(&self.line) {
            // Stop and a password can always be written down.
            drop(orders.send(order));
        }
    }

    /// The round is over: the worker ends, and the password with it. Not waited for here.
    pub fn end(&self) {
        self.over.store(true, Ordering::Release);
        if let Some(p) = &self.demo {
            p.demo.end();
        }
        let worker = held(&self.worker).take();
        std::thread::spawn(move || drop(worker));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Speaks as the real one does, but has no rights to give: what needs them is refused until the password came, and every line it gets is written down.
    const WORKER: &str = r#"#!/usr/bin/python3 -I
import json, os, sys, time
here = os.path.dirname(os.path.abspath(sys.argv[0]))
def say(e): print(json.dumps(e), flush=True)
def log(what): open(f"{here}/log", "a").write(f"{what}\n")
def hear():
    line = sys.stdin.readline()
    if not line:
        log("end"); sys.exit()
    return json.loads(line)
def unlock():
    say({"NeedPassword": {"wrong": 0}})
    return isinstance(hear(), dict)
log("begin"); say("Ready"); rights = kept = False
while True:
    order = hear()
    if "Unlock" in order:
        log("unlock"); rights = kept = unlock()
        say("Unlocked" if rights else {"Refused": {"why": "No password was given."}})
        continue
    if order == "Stop": continue
    plans = order["Plans"]
    if any("Admin" in s for p in plans for s in p["steps"]) and not rights:
        rights = unlock()
        if not rights:
            say({"Refused": {"why": "No password was given."}}); continue
    results = []
    for n, p in enumerate(plans):
        say({"Started": {"index": n, "total": len(plans), "name": p["name"]}})
        log(p["name"])
        if p["name"] == "dies": os._exit(1)
        t = {"id": "1", "plan": p, "started": 1, "finished": 2, "outcome": "Done", "backup": None}
        say({"Finished": {"transaction": t}}); results.append(t)
    # Only `Unlock` makes them last longer than one batch, and a plan without rights ends them.
    if not kept or not all("Admin" in s for p in plans for s in p["steps"] or [""]): rights = kept = False
    names = [p["name"] for p in plans]
    if "stuck" in names: say({"Output": {"line": "The administrator rights could not be given up, so nothing more was started."}})
    say({"BatchDone": {"results": results}})
    if "stuck" in names:
        say({"Refused": {"why": "The administrator rights could not be given up, so nothing more was started."}}); sys.exit()
    if "last" in names: os._exit(1)
"#;

    struct Place {
        dir: tempfile::TempDir,
        crew: Arc<Crew>,
        heard: Mutex<Vec<String>>,
    }

    impl Place {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let exe = dir.path().join("worker");
            std::fs::write(&exe, WORKER).unwrap();
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
            Place { crew: Crew::new(exe, None), dir, heard: Mutex::default() }
        }

        fn hear(&self, event: Event) {
            match event {
                Event::NeedPassword { .. } => {
                    self.heard.lock().unwrap().push("password?".into());
                    self.crew.answer(Password::try_from("x".to_owned()).ok());
                }
                Event::Output { line } => self.heard.lock().unwrap().push(line),
                _ => {}
            }
        }

        fn run(&self, name: &str, rights: bool) -> Answer<Vec<Transaction>> {
            let mut plan = crate::sources::new_plan(&policy::tests::update("npm", name), Action::Update, None, vec![]);
            plan.steps = if rights { vec![Step::Admin(Admin::OldPackages)] } else { vec![] };
            self.crew.run(vec![plan], &|e| self.hear(e))
        }

        fn heard(&self) -> Vec<String> {
            std::mem::take(&mut *self.heard.lock().unwrap())
        }

        fn log(&self) -> String {
            std::fs::read_to_string(self.dir.path().join("log")).unwrap().replace('\n', " ")
        }

        /// `end` does not wait, so this does.
        fn ends(&self, log: &str) {
            let end = std::time::Instant::now() + Duration::from_secs(10);
            while self.log() != log && std::time::Instant::now() < end {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(self.log(), log);
        }
    }

    #[test]
    fn one_password_for_two_batches() {
        let p = Place::new();
        p.crew.unlock(&|e| p.hear(e)).unwrap().unwrap();
        assert!(p.run("a", true).unwrap().is_ok() && p.run("b", true).unwrap().is_ok());
        assert_eq!(p.heard(), ["password?"]);
        p.crew.end();
        p.ends("begin unlock a b end ");
        // The same when the password is first asked for by a batch.
        let p = Place::new();
        assert!(p.run("a", true).unwrap().is_ok() && p.run("b", true).unwrap().is_ok());
        assert_eq!(p.heard(), ["password?"]);
    }

    #[test]
    fn not_now_ends_the_worker_and_runs_nothing() {
        let p = Place::new();
        p.crew.unlock(&|e| p.hear(e)).unwrap().unwrap();
        p.crew.end();
        p.ends("begin unlock end ");
        // The owner gives no password: refused, and nothing is kept.
        let p = Place::new();
        let no = |e| if matches!(e, Event::NeedPassword { .. }) { p.crew.answer(None) };
        assert_eq!(p.crew.unlock(&no).unwrap().unwrap_err(), "No password was given.");
        assert!(held(&p.crew.worker).is_none());
        p.ends("begin unlock end ");
    }

    #[test]
    fn a_worker_that_is_gone_is_replaced_once_and_says_so() {
        // It died between the batches.
        let p = Place::new();
        assert!(p.run("last", true).unwrap().is_ok());
        assert!(p.run("b", true).unwrap().is_ok());
        assert_eq!(p.heard(), ["password?", REPLACED, "password?"]);
        assert_eq!(p.log(), "begin unlock last begin unlock b ");
        // It could not give up the rights: the reason stands before the new one.
        let p = Place::new();
        assert!(p.run("stuck", true).unwrap().is_ok());
        assert!(p.run("b", false).unwrap().is_ok());
        let heard = p.heard();
        assert!(heard.len() == 3 && is_stuck(&heard[1]) && heard[2] == REPLACED, "{heard:?}");
    }

    #[test]
    fn what_was_begun_is_never_sent_a_second_time() {
        let p = Place::new();
        assert!(p.run("a", false).unwrap().is_ok());
        assert!(p.run("dies", false).is_err());
        assert_eq!(p.log(), "begin a dies ");
        assert!(p.heard().is_empty() && held(&p.crew.worker).is_none());
    }

    #[test]
    fn the_sentence_about_the_rights_is_still_the_same() {
        assert!(include_str!("../admin.rs").contains(&format!("Err(\"{STUCK}")));
    }
}
