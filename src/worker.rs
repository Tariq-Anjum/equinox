//! The engine in its own process, so that the password counts there and nowhere else, and a running step outlives the window.
//! One JSON line per message: `Order` in, `Event` out.
use crate::admin;
use crate::engine;
use crate::model::*;
use crate::util::{next_until, wipe};
use std::cell::Cell;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A message with a password fits, so no smaller copy of it is left behind while a buffer grows.
const ROOM: usize = 4096;

/// Seconds that the password counts at most without a batch.
const LONGEST: u64 = 15 * 60;
const UNREADABLE: &str = "The part that does the work got a message it could not read, so it stopped.";

// ---- inside the worker ----------------------------------------------------

/// No other program of this user may read this one's memory or open its files, and there is no memory dump after a crash.
fn close_off() -> Result<()> {
    unsafe extern "C" {
        fn prctl(option: i32, ...) -> i32;
    }
    const PR_SET_DUMPABLE: i32 = 4;
    // Safety: this option only takes numbers.
    match unsafe { prctl(PR_SET_DUMPABLE, 0_u64, 0_u64, 0_u64, 0_u64) } {
        0 => Ok(()),
        _ => Err("The password could not be protected from other programs, so this was stopped.".into()),
    }
}

/// Ends when its input closes. In the middle of a batch that means: stop after this item.
pub fn serve() -> Result<()> {
    close_off()?;
    let own = |fd: std::io::Result<OwnedFd>| fd.map(File::from).map_err(|e| e.to_string());
    let input = own(std::io::stdin().as_fd().try_clone_to_owned())?;
    let output = Mutex::new(own(std::io::stdout().as_fd().try_clone_to_owned())?);
    let on = |event: Event| {
        if let Ok(mut out) = output.lock() {
            // A window that is gone must not break a running step.
            drop(out.write_all(&line_of(&event)));
        }
    };
    let (stop, gone) = (AtomicBool::new(false), AtomicBool::new(false));
    let (send, orders) = channel();
    std::thread::scope(|s| {
        s.spawn(|| listen(input, send, &stop, &gone));
        on(Event::Ready);
        obey(&orders, &on, &stop, &gone);
        // Now, and not when the one who listens has heard another line: what could not be given up counts as long as this process lives.
        std::process::exit(0)
    })
}

/// What cannot be written down becomes an empty line, which nobody can read. The window must not wait for it for ever.
fn line_of(event: &Event) -> Vec<u8> {
    let mut line = serde_json::to_vec(event).unwrap_or_default();
    line.push(b'\n');
    line
}

/// How long the rights count without a batch, and until when that is now.
type Until = Option<(Duration, Instant)>;

/// The next order. If the time of the rights is over by then, `end` gives them up first, so that this very order has to ask again.
/// The outer `Err`: they could not be given up, so no order may be handled any more.
fn next<T>(orders: &Receiver<T>, until: &mut Until, clock: &dyn Fn() -> Instant, end: &mut dyn FnMut() -> Result<()>) -> Result<std::result::Result<T, RecvTimeoutError>> {
    let Some((_, last)) = *until else { return Ok(orders.recv().map_err(|_| RecvTimeoutError::Disconnected)) };
    let (order, over) = next_until(orders, last, clock);
    if over {
        *until = None;
        end()?;
    }
    Ok(order)
}

/// `None` among the orders is a line that nobody can read, and the last thing that comes.
fn obey(orders: &Receiver<Option<Order>>, on: &(dyn Fn(Event) + Sync), stop: &AtomicBool, gone: &AtomicBool) {
    let unreadable = Cell::new(false);
    let refused = |why| Event::Refused { why: if unreadable.get() { UNREADABLE.into() } else { why } };
    let unlock = || {
        admin::unlock(&|wrong| {
            on(Event::NeedPassword { wrong });
            let answer = orders.recv();
            unreadable.set(matches!(answer, Ok(None)));
            if let Ok(Some(Order::Password(p))) = answer { Some(p) } else { None }
        })
    };
    // They last for one batch, or with `until` for some time after each.
    let mut rights = admin::Rights::default();
    let mut until: Until = None;
    loop {
        let answer = match next(orders, &mut until, &Instant::now, &mut || rights.end()) {
            // As at the end of the loop, but before the order that is here is even looked at.
            Err(why) => {
                on(Event::Output { line: why.clone() });
                return on(Event::Refused { why });
            }
            Ok(Err(RecvTimeoutError::Disconnected)) => return,
            Ok(Err(RecvTimeoutError::Timeout)) => None,
            Ok(Ok(None)) => return on(Event::Refused { why: UNREADABLE.into() }),
            Ok(Ok(Some(Order::Unlock { seconds }))) => {
                rights.keep();
                let answer = if admin::ready() { Ok(()) } else { unlock() };
                let time = Duration::from_secs(seconds.min(LONGEST));
                until = answer.is_ok().then(|| (time, Instant::now() + time));
                Some(answer.map_or_else(refused, |()| Event::Unlocked))
            }
            Ok(Ok(Some(Order::Plans(plans)))) => {
                let end = engine::execute(plans, on, stop, &unlock, &mut rights);
                until = until.filter(|_| end.is_ok() && rights.kept()).map(|(time, _)| (time, Instant::now() + time));
                // Not at the beginning of a batch, because one can be stopped before it begins.
                stop.store(gone.load(Relaxed), Relaxed);
                Some(end.map_or_else(refused, |results| Event::BatchDone { results }))
            }
            Ok(Ok(Some(_))) => None,
        };
        // Before the answer, so that the owner's side knows that the password does not count any more, or why it may.
        let ended = if until.is_none() { rights.end() } else { Ok(()) };
        let warning = ended.as_ref().err().map(|why| Event::Output { line: why.clone() });
        warning.into_iter().chain(answer).for_each(on);
        if let Err(why) = ended {
            // For whoever sends the next order: this one does not take any more, so that a new one has to ask again.
            return on(Event::Refused { why });
        }
    }
}

fn listen(mut input: File, send: Sender<Option<Order>>, stop: &AtomicBool, gone: &AtomicBool) {
    let mut line = Vec::with_capacity(ROOM);
    loop {
        let whole = read_line(&mut input, &mut line);
        let order = whole.then(|| serde_json::from_slice(&line).ok());
        // Also half a line, which can hold half a password.
        wipe(&mut line);
        line.clear();
        let Some(order) = order else { break };
        if matches!(order, Some(Order::Stop)) {
            stop.store(true, Relaxed);
            continue;
        }
        // After one that cannot be read nobody knows what was meant, so nothing after it counts either.
        let last = order.is_none();
        if send.send(order).is_err() || last {
            break;
        }
    }
    gone.store(true, Relaxed);
    stop.store(true, Relaxed);
}

/// One byte at a time, so that no buffer keeps the password. `false`: the input ended before the line did.
fn read_line(input: &mut File, line: &mut Vec<u8>) -> bool {
    let mut byte = [0];
    while input.read_exact(&mut byte).is_ok() {
        if byte[0] == b'\n' {
            return true;
        }
        line.push(byte[0]);
    }
    false
}

// ---- the window's side ----------------------------------------------------

/// The way to the worker, for as many places as need it.
#[derive(Clone)]
pub struct Orders(Arc<Way>);

struct Way {
    line: UnixStream,
    /// Held for a whole message, because Stop and the plans come from different threads.
    turn: Mutex<()>,
}

impl Orders {
    fn new(line: UnixStream) -> Self {
        Orders(Arc::new(Way { line, turn: Mutex::new(()) }))
    }

    /// `Err`: it cannot be written down, so nothing was sent.
    pub fn send(&self, order: Order) -> Result<()> {
        let mut line = Vec::with_capacity(ROOM);
        let written = serde_json::to_writer(&mut line, &order);
        if written.is_ok() {
            line.push(b'\n');
            // A worker that is gone is noticed where its events are read.
            let _turn = self.0.turn.lock();
            drop((&self.0.line).write_all(&line));
        }
        wipe(&mut line);
        written.map_err(|_| "This could not be handed to the part that does the work, so nothing was changed.".into())
    }
}

/// This program itself, as it is running. What lies at its path may have been replaced since.
pub fn own_program() -> std::path::PathBuf {
    format!("/proc/{}/exe", std::process::id()).into()
}

/// A running worker. Dropping it closes its input and waits for its end; then the password does not count any more.
pub struct Worker {
    orders: Orders,
    events: BufReader<UnixStream>,
    child: Child,
}

impl Worker {
    /// `exe`: `own_program` for the window.
    pub fn start(exe: &Path) -> Result<Worker> {
        const AWAKE: [&str; 5] = ["/usr/bin/systemd-inhibit", "--what=shutdown:sleep", "--who=Equinox", "--why=Updating this computer", "/usr/bin/setsid"];
        // Without the block on sleeping if the system does not allow that.
        for before in [&AWAKE[..], &AWAKE[4..]] {
            // Not pipes: other programs of this user could write their own orders into those.
            let pair = || UnixStream::pair().map_err(|e| e.to_string());
            let ((orders, input), (events, output)) = (pair()?, pair()?);
            let mut cmd = Command::new(before[0]);
            cmd.args(&before[1..]).arg(exe).arg("work").stdin(OwnedFd::from(input)).stdout(Stdio::from(OwnedFd::from(output)));
            let child = cmd.spawn();
            drop(cmd); // closes our copies
            let Ok(child) = child else { continue };
            let mut worker = Worker { orders: Orders::new(orders), events: BufReader::new(events), child };
            if matches!(worker.next(), Some(Event::Ready)) {
                return Ok(worker);
            }
        }
        Err("The part that does the work could not be started. Nothing was changed.".into())
    }

    pub fn orders(&self) -> Orders {
        self.orders.clone()
    }

    /// Asks for the password now, for all batches until the worker ends or `seconds` pass without one. The inner `Err` is a refusal.
    pub fn unlock(&mut self, seconds: u64, on: &dyn Fn(Event)) -> Result<Result<()>> {
        self.carry_out(Order::Unlock { seconds }, on).map(|answer| answer.map(|_| ()))
    }

    /// Runs one batch and hands its events on. The inner `Err` is a refusal: nothing was changed.
    pub fn run(&mut self, plans: Vec<Plan>, on: &dyn Fn(Event)) -> Result<Result<Vec<Transaction>>> {
        self.carry_out(Order::Plans(plans), on)
    }

    fn carry_out(&mut self, order: Order, on: &dyn Fn(Event)) -> Result<Result<Vec<Transaction>>> {
        if let Err(why) = self.orders.send(order) {
            return Ok(Err(why));
        }
        while let Some(event) = self.next() {
            match event {
                Event::BatchDone { results } => return Ok(Ok(results)),
                Event::Unlocked => return Ok(Ok(vec![])),
                Event::Refused { why } => return Ok(Err(why)),
                event => on(event),
            }
        }
        Err("The part that does the work stopped by itself, or its answer could not be read. Check again to see what was finished.".into())
    }

    /// `None`: it has ended, or this line cannot be read. That one is not passed over, because it can be the answer somebody waits for.
    fn next(&mut self) -> Option<Event> {
        serde_json::from_str(&self.events.by_ref().lines().next()?.ok()?).ok()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        drop(self.orders.0.line.shutdown(std::net::Shutdown::Write));
        drop(self.child.wait());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plans(text: &str) -> Order {
        let item = crate::sources::new_item("npm", "x", "x");
        Order::Plans(vec![crate::sources::new_plan(&item, Action::Update, None, vec![Step::Run { argv: vec![text.into()], cwd: None }])])
    }

    /// What arrives at the worker's side: the orders, whether to stop, whether the input is over.
    fn heard(input: UnixStream) -> (Vec<Option<Order>>, bool, bool) {
        let (send, orders) = channel();
        let (stop, gone) = (AtomicBool::new(false), AtomicBool::new(false));
        listen(File::from(OwnedFd::from(input)), send, &stop, &gone);
        (orders.iter().collect(), stop.into_inner(), gone.into_inner())
    }

    #[test]
    fn messages_of_two_threads_stay_whole() {
        let (mine, theirs) = UnixStream::pair().unwrap();
        let (large, small) = (Orders::new(mine), "x".repeat(1_000_000));
        let other = large.clone();
        let arrived = std::thread::scope(|s| {
            let arrived = s.spawn(|| heard(theirs));
            let many = s.spawn(move || (0..20_000).for_each(|n| other.send(plans(&n.to_string())).unwrap()));
            (0..3).for_each(|_| large.send(plans(&small)).unwrap());
            many.join().unwrap();
            drop(large); // ends the input
            arrived.join().unwrap().0
        });
        let texts: Vec<&String> = arrived.iter().map(|o| if let Some(Order::Plans(p)) = o && let [Step::Run { argv, .. }] = &p[0].steps[..] { &argv[0] } else { panic!("a broken message") }).collect();
        assert_eq!((texts.len(), texts.iter().filter(|t| ***t == small).count()), (20_003, 3));
    }

    #[test]
    fn what_cannot_be_read_ends_the_run_with_a_reason() {
        let send = |text: &str| {
            let (mut mine, theirs) = UnixStream::pair().unwrap();
            mine.write_all(text.as_bytes()).unwrap();
            theirs
        };
        let (orders, stop, gone) = heard(send("{\"Password\":\"secret\"\n\"NoPassword\"\n"));
        assert!(matches!(orders[..], [None]) && stop && gone);
        // Half a line at the end is no order.
        assert!(matches!(heard(send("\"NoPassword\"\n{\"Password\":\"sec")).0[..], [Some(Order::NoPassword)]));

        let (send, orders) = channel();
        send.send(None).unwrap();
        let said = Mutex::new(vec![]);
        obey(&orders, &|e| said.lock().unwrap().push(e), &AtomicBool::new(false), &AtomicBool::new(false));
        assert!(matches!(&said.lock().unwrap()[..], [Event::Refused { why }] if why == UNREADABLE));
    }

    /// What `next` hands over, how often it gave up the rights, and whether their time still runs. An order is waiting;
    /// the clock shows `before` when the wait begins and `after` when the order is here. The time is over at 1000 ms.
    fn next_at(before: u64, after: u64, gives_up: Result<()>) -> (Result<std::result::Result<i32, RecvTimeoutError>>, u32, bool) {
        let (send, orders) = channel();
        send.send(1).unwrap();
        let (start, looks, mut ended) = (Instant::now(), Cell::new(0), 0);
        let mut until = Some((Duration::from_secs(1), start + Duration::from_secs(1)));
        let clock = || start + Duration::from_millis(if looks.replace(looks.get() + 1) == 0 { before } else { after });
        let order = next(&orders, &mut until, &clock, &mut || {
            ended += 1;
            gives_up.clone()
        });
        (order, ended, until.is_some())
    }

    #[test]
    fn an_order_that_came_too_late_has_to_ask_again() {
        assert_eq!(next_at(0, 999, Ok(())), (Ok(Ok(1)), 0, true));
        // It came just after the time was over, or waited until then: the rights are gone before it is handed over, and it is not lost.
        assert_eq!(next_at(999, 1000, Ok(())), (Ok(Ok(1)), 1, false));
        assert_eq!(next_at(1500, 1500, Ok(())), (Ok(Ok(1)), 1, false));
        // They stay: the order is not handed over.
        assert_eq!(next_at(999, 1000, Err("stuck".into())), (Err("stuck".into()), 1, false));
    }

    #[test]
    fn nobody_waits_for_what_cannot_be_written_or_read() {
        use std::os::unix::ffi::OsStrExt;
        let odd = std::ffi::OsStr::from_bytes(b"/a\xff").into();
        let plan = crate::sources::new_plan(&crate::sources::new_item("npm", "x", "x"), Action::Update, None, vec![Step::Backup { paths: vec![odd] }]);
        let (orders, _input) = UnixStream::pair().map(|(mine, theirs)| (Orders::new(mine), theirs)).unwrap();
        assert!(orders.send(Order::Plans(vec![plan.clone()])).is_err());
        let results = vec![Transaction { id: "1".into(), plan, started: 1, finished: None, outcome: Outcome::Done, backup: None }];
        assert_eq!(line_of(&Event::BatchDone { results }), b"\n");

        // Nothing after a line that cannot be read is taken for the answer.
        let (events, mut says) = UnixStream::pair().unwrap();
        says.write_all(b"\n\"Unlocked\"\n").unwrap();
        let mut worker = Worker { orders, events: BufReader::new(events), child: Command::new("/usr/bin/true").spawn().unwrap() };
        assert!(worker.unlock(1, &|_| {}).is_err());
    }

    #[test]
    fn the_worker_is_this_very_program() {
        assert_eq!(std::fs::read_link(own_program()).unwrap(), std::env::current_exe().unwrap());
    }
}
