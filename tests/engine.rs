//! Runs the real engine on throw-away files in a temporary home. One test, because HOME is shared by the process.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use update_all::{admin, engine};
use update_all::model::*;

mod gitd;

fn program(path: &Path, version: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("#!/bin/sh\necho tool {version}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn plan(item: &str, action: Action, steps: Vec<Step>, check: Option<(&Path, &str)>) -> Plan {
    Plan {
        item: item.into(),
        name: item.into(),
        action,
        from: Some("1.0.0".into()),
        to: Some("2.0.0".into()),
        steps,
        check: check.map(|(p, v)| Check { argv: vec![p.display().to_string()], contains: Some(v.into()), exit: 0 }),
        before: None,
        warnings: vec![],
        undo: String::new(),
        busy: vec![],
        needs: vec![],
    }
}

fn run(argv: &[&str]) -> Step {
    Step::Run { argv: argv.iter().map(|s| (*s).to_owned()).collect(), cwd: None }
}

/// Run ids are per millisecond.
fn pause() {
    std::thread::sleep(std::time::Duration::from_millis(5));
}

/// No test here may get rights.
fn no_rights() -> Result<()> {
    Err("no rights in a test".into())
}

fn execute(plans: Vec<Plan>) -> Vec<Outcome> {
    engine::execute(plans, &|_| {}, &AtomicBool::new(false), &no_rights, &mut admin::Rights::default()).unwrap().into_iter().map(|t| t.outcome).collect()
}

#[test]
fn changes_are_checked_undone_and_recorded() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    // Safety: this is the only test in the file, so no other thread reads the environment.
    unsafe {
        std::env::set_var("HOME", h);
        std::env::set_var("UPDATE_ALL_STATE", h.join("state"));
    }
    // One more tool that can only take its newest version. The catalog is read once.
    fs::create_dir_all(h.join(".config/update-all")).unwrap();
    fs::write(h.join(".config/update-all/tools.toml"), "[[tool]]\nid = \"feeder\"\nname = \"Feeder\"\npath = \"~/.local/bin/feeder\"\nfeed = \"npm:feeder\"\nupdate = [\"{path}\", \"update\"]\nfiles = [\"~/.local/bin/feeder\"]\n").unwrap();
    let tool = h.join("bin/deep/tool");
    let new = h.join("new/tool");
    let read = |p: &PathBuf| fs::read_to_string(p).unwrap();
    let backup = || Step::Backup { paths: vec![tool.clone()] };
    let install = || run(&["cp", new.to_str().unwrap(), tool.to_str().unwrap()]);
    program(&tool, "1.0.0");
    program(&new, "2.0.0");

    // A good update.
    assert_eq!(execute(vec![plan("t:a", Action::Update, vec![backup(), install()], Some((&tool, "2.0.0")))]), [Outcome::Done]);
    let good = engine::history()[0].clone();

    // Going back restores the saved copy.
    let back = plan("t:a", Action::Rollback, vec![backup(), Step::Restore { transaction: good.id.clone() }], Some((&tool, "1.0.0")));
    pause();
    assert_eq!(execute(vec![back]), [Outcome::Done]);
    assert!(read(&tool).contains("1.0.0"));

    // The new version does not say 2.0.0, so the old one must come back and be proven.
    program(&new, "12.0.0");
    pause();
    let bad = execute(vec![plan("t:a", Action::Update, vec![backup(), install()], Some((&tool, "2.0.0")))]);
    assert!(matches!(bad[0], Outcome::RolledBack(_)), "{bad:?}");
    assert!(read(&tool).contains("1.0.0"));

    // One failure does not stop unrelated work, but a failed system update, which always comes first, does.
    pause();
    let mixed = execute(vec![
        plan("t:b", Action::Update, vec![run(&["false"])], None),
        plan("t:c", Action::Update, vec![run(&["true"])], None),
    ]);
    assert!(matches!(mixed[..], [Outcome::Failed(_), Outcome::Done]), "{mixed:?}");
    pause();
    let mixed = execute(vec![plan("t:c", Action::Update, vec![run(&["true"])], None), plan("aur:d", Action::Update, vec![run(&["true"])], None), plan("system:x", Action::Update, vec![run(&["false"])], None)]);
    assert!(matches!(mixed[..], [Outcome::Failed(_), Outcome::Skipped(_), Outcome::Skipped(_)]), "{mixed:?}");

    // The system goes first, whatever the order, and what needs no rights goes on after it, with or without a proof that it still fits.
    pause();
    let steps = || vec![run(&["true"])];
    let batch = vec![plan("aur:d", Action::Update, steps(), None), plan("t:d", Action::Update, steps(), None), plan("system:x", Action::Update, steps(), None)];
    let after = engine::execute(batch, &|_| {}, &AtomicBool::new(false), &no_rights, &mut admin::Rights::default()).unwrap();
    let after: Vec<(&str, bool)> = after.iter().map(|t| (t.plan.item.as_str(), t.outcome == Outcome::Done)).collect();
    assert_eq!(after, [("system:x", true), ("aur:d", true), ("t:d", true)]);

    // What a program says is written down without the sign-in in an address.
    pause();
    assert_eq!(execute(vec![plan("t:g", Action::Update, vec![run(&["echo", &format!("https://{}@example.org/a", "me:s3cret")])], None)]), [Outcome::Done]);
    let log = fs::read_to_string(h.join("state/history").join(format!("{}.log", engine::history()[0].id))).unwrap();
    assert!(log.contains("https://example.org/a") && !log.contains("s3cret"), "{log}");

    // The file on the disk is not the one that was checked.
    pause();
    let other = execute(vec![plan("t:h", Action::Update, vec![run(&["cmp", "--", tool.to_str().unwrap(), "/dev/null"])], None)]);
    assert!(matches!(&other[0], Outcome::Failed(e) if e.contains("not the one that was checked")), "{other:?}");

    // A yes is kept for exactly one server, once.
    for _ in 0..2 {
        engine::allow_server("git.example.org:8443").unwrap();
    }
    let kept: serde_json::Value = serde_json::from_str(&fs::read_to_string(h.join("state/choices.json")).unwrap()).unwrap();
    assert_eq!(kept["servers"], serde_json::json!(["git.example.org:8443"]));

    a_download_alone_changes_nothing();
    interrupted_runs_are_settled_by_proof(h);
    a_history_of_the_first_version_still_loads(h);

    // Deleting outside the allowed places, and through "..", is refused.
    pause();
    let outside = tempfile::tempdir().unwrap();
    let wipe = |p: PathBuf| plan("t:e", Action::Clean, vec![Step::Remove { paths: vec![p] }], None);
    let refused = execute(vec![wipe(outside.path().into()), wipe(h.join("bin")), wipe(h.join("bin/deep/../../new")), wipe(h.to_path_buf())]);
    assert!(refused.iter().all(|o| matches!(o, Outcome::Failed(_))), "{refused:?}");
    assert!(outside.path().exists() && tool.exists() && new.exists());

    // Uninstalling keeps a copy that can be put back.
    pause();
    assert_eq!(execute(vec![plan("t:a", Action::Uninstall, vec![backup(), Step::Remove { paths: vec![tool.clone()] }], None)]), [Outcome::Done]);
    assert!(!tool.exists());
    let id = engine::history()[0].id.clone();
    pause();
    assert_eq!(execute(vec![plan("t:a", Action::Rollback, vec![Step::Restore { transaction: id }], None)]), [Outcome::Done]);
    assert!(tool.exists());

    // Running programs are left alone, stopping works, and a second run at the same time is refused.
    let mut busy = plan("t:f", Action::Update, vec![run(&["true"])], None);
    busy.busy = vec!["/usr/bin/sleep".into()];
    let mut sleeper = std::process::Command::new("sleep").arg("30").spawn().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(200));
    let skipped = execute(vec![busy]);
    sleeper.kill().unwrap();
    sleeper.wait().unwrap();
    assert!(matches!(skipped[0], Outcome::Skipped(_)));
    let second = Mutex::new(vec![]);
    pause();
    engine::execute(
        vec![plan("t:g", Action::Update, vec![run(&["echo", "hello"])], None)],
        &|e| {
            if matches!(&e, Event::Output { line } if line == "hello") {
                let lock = fs::File::open(h.join("state/lock")).unwrap();
                second.lock().unwrap().push(lock.try_lock().is_err());
            }
        },
        &AtomicBool::new(false),
        &no_rights,
        &mut admin::Rights::default(),
    )
    .unwrap();
    assert_eq!(*second.lock().unwrap(), [true]);
    assert!(matches!(engine::execute(vec![plan("t:h", Action::Update, vec![], None)], &|_| {}, &AtomicBool::new(true), &no_rights, &mut admin::Rights::default()).unwrap()[0].outcome, Outcome::Skipped(_)));

    // A plan made for another version is not carried out.
    program(&tool, "3.0.0");
    let mut stale = plan("t:i", Action::Update, vec![run(&["rm", tool.to_str().unwrap()])], None);
    stale.before = Some(Check { argv: vec![tool.display().to_string()], contains: Some("1.0.0".into()), exit: 0 });
    pause();
    assert!(matches!(execute(vec![stale])[0], Outcome::Skipped(_)) && tool.exists());

    // A test version, or a program that ends with an error, does not pass as the version we wanted.
    for (text, code) in [("2.0.0-beta", 0), ("2.0.0rc1", 0), ("2.0.0.1", 0), ("2.0.0", 3), ("1.0.0, 2.0.0 is available", 0)] {
        fs::write(&new, format!("#!/bin/sh\necho tool {text}\nexit {code}\n")).unwrap();
        program(&tool, "1.0.0");
        pause();
        let out = execute(vec![plan("t:j", Action::Update, vec![backup(), install()], Some((&tool, "2.0.0")))]);
        assert!(matches!(out[0], Outcome::RolledBack(_)), "{text} {code} {out:?}");
    }

    // Files that happen to sit next to the program survive a replacement.
    let neighbours = [tool.with_file_name(".tool.new"), tool.with_file_name(".tool.old")];
    neighbours.iter().for_each(|n| fs::write(n, "mine").unwrap());
    let saved = engine::history().into_iter().find(|t| t.plan.item == "t:j").unwrap().id;
    pause();
    assert_eq!(execute(vec![plan("t:j", Action::Rollback, vec![backup(), Step::Restore { transaction: saved }], Some((&tool, "1.0.0")))]), [Outcome::Done]);
    assert!(neighbours.iter().all(|n| read(n) == "mine"));
    assert_eq!(fs::read_dir(tool.parent().unwrap()).unwrap().count(), 3);

    // A folder that is really a link to another place is not followed when deleting.
    fs::create_dir_all(outside.path().join("deep/caches")).unwrap();
    std::os::unix::fs::symlink(outside.path(), h.join("linked")).unwrap();
    pause();
    assert!(matches!(execute(vec![wipe(h.join("linked/deep/caches"))])[0], Outcome::Failed(_)));
    assert!(outside.path().join("deep/caches").exists());

    // A frozen command is ended together with what it started; a helper left behind does not hold things up.
    unsafe { std::env::set_var("UPDATE_ALL_SILENCE", "2") };
    let started = std::time::Instant::now();
    pause();
    let frozen = execute(vec![
        plan("t:k", Action::Update, vec![run(&["sh", "-c", "sleep 61 & sleep 61"])], None),
        plan("t:l", Action::Update, vec![run(&["sh", "-c", "sleep 7 & echo done"])], None),
        plan("t:n", Action::Update, vec![run(&["sh", "-c", "exec >&- 2>&-; sleep 61"])], None),
    ]);
    unsafe { std::env::remove_var("UPDATE_ALL_SILENCE") };
    assert!(matches!(&frozen[..], [Outcome::Failed(_), Outcome::Done, Outcome::Failed(_)]), "{frozen:?}");
    assert!(started.elapsed().as_secs() < 15);

    // A failing project check and a closed-off copy that cannot start are told apart.
    pause();
    let closed = execute(vec![
        plan("t:o", Action::Test, vec![run(&["bwrap", "--ro-bind", "/", "/", "false"])], None),
        plan("t:p", Action::Test, vec![run(&["bwrap", "--ro-bind", "/not-there", "/", "true"])], None),
    ]);
    assert!(matches!(&closed[..], [Outcome::Failed(a), Outcome::Failed(b)] if a.contains("own checks") && b.contains("could not be started")), "{closed:?}");

    // A locked folder in the work place is cleared too (checked at the end).
    pause();
    assert_eq!(execute(vec![plan("t:m", Action::Test, vec![run(&["mkdir", "-p", "{work}/a/b"]), run(&["chmod", "0", "{work}/a/b"])], None)]), [Outcome::Done]);

    // Copies of the current version do not hide or push out the earlier one, and a removed tool is offered again.
    let program_path = h.join(".local/bin/betterleaks");
    program(&program_path, "2.0.0");
    let copy_of = |from: &str, action| {
        let mut p = plan("tool:betterleaks", action, vec![Step::Backup { paths: vec![program_path.clone()] }], None);
        p.from = Some(from.into());
        pause();
        assert_eq!(execute(vec![p]), [Outcome::Done]);
    };
    copy_of("1.0.0", Action::Update);
    (0..3).for_each(|_| copy_of("2.0.0", Action::Backup));
    let mut item = update_all::sources::new_item("tool", "betterleaks", "Betterleaks");
    item.installed = Some("2.0.0".into());
    item.actions = vec![Action::Rollback];
    assert_eq!(engine::plan(&item, Action::Rollback, None).unwrap().to.as_deref(), Some("1.0.0"));
    copy_of("2.0.0", Action::Uninstall);
    fs::remove_file(&program_path).unwrap();
    let scan = engine::scan_some(&|_| {}, Some("tool:betterleaks"));
    let back = scan.items.iter().find(|i| i.id == "tool:betterleaks").expect("offered again");
    assert_eq!(engine::plan(back, Action::Rollback, None).unwrap().to.as_deref(), Some("2.0.0"));

    // A later copy of the same version that misses a file neither hides nor pushes out the complete one.
    program(&program_path, "2.5.0");
    let helper = tool.with_file_name("helper");
    program(&helper, "2.5.0");
    let save = |paths: Vec<PathBuf>, from: &str| {
        let mut p = plan("tool:betterleaks", Action::Backup, vec![Step::Backup { paths }], None);
        p.from = Some(from.into());
        pause();
        assert_eq!(execute(vec![p]), [Outcome::Done]);
        engine::history()[0].id.clone()
    };
    let complete = save(vec![program_path.clone(), helper], "2.5.0");
    save(vec![program_path.clone()], "2.5.0");
    save(vec![program_path.clone()], "2.5.0");
    save(vec![program_path.clone()], "3.0.0");
    item.installed = Some("3.0.0".into());
    let back = engine::plan(&item, Action::Rollback, None).unwrap();
    assert!(back.steps.contains(&Step::Restore { transaction: complete }), "{back:?}");

    // Going back copies what is there now first.
    program(&program_path, "3.0.0");
    let back = engine::plan(&item, Action::Rollback, None).unwrap();
    assert!(matches!(&back.steps[..], [Step::Backup { paths }, Step::Restore { .. }] if *paths == [program_path.clone()]), "{back:?}");

    shared_files_and_recent_work_survive(h);
    projects_only_move_forward_when_nothing_changed(h);
    an_open_line_gets_no_sign_in(h);
    a_link_moves_and_comes_back(h);
    the_newest_is_the_judged_one_or_nothing_changes(h);
    what_needs_a_failed_one_is_left_alone();

    // No more than two copies are kept, and working folders are gone.
    let kept = engine::history().iter().filter(|t| t.plan.item == "t:a" && t.backup.as_ref().is_some_and(|b| b.is_dir())).count();
    assert!(kept <= 2, "{kept}");
    assert_eq!(fs::read_dir(h.join("state/work")).unwrap().count(), 0);
}

/// The maker's list can change between the look and the run, and again while the tool updates itself.
fn the_newest_is_the_judged_one_or_nothing_changes(h: &Path) {
    let old_path = std::env::var("PATH").unwrap();
    let stub = h.join("no-internet");
    fs::create_dir_all(&stub).unwrap();
    fs::write(stub.join("curl"), format!("#!/bin/sh\ncat {}\n", h.join("feed.json").display())).unwrap();
    fs::write(stub.join("gh"), "#!/bin/sh\nexit 1\n").unwrap();
    fs::write(stub.join("rustup"), RUSTUP).unwrap();
    ["curl", "gh", "rustup"].iter().for_each(|p| fs::set_permissions(stub.join(p), fs::Permissions::from_mode(0o755)).unwrap());
    // Safety: see the start of the test; every other thread of this process has ended.
    unsafe { std::env::set_var("PATH", format!("{}:{old_path}", stub.display())) };
    let feeder = h.join(".local/bin/feeder");
    let is = |place: &Path, version: &str| {
        fs::write(place, format!("#!/bin/sh\nif [ \"$1\" = update ]; then touch $HOME/updated; cp $HOME/next $HOME/next.new; mv $HOME/next.new $HOME/.local/bin/feeder; exit; fi\necho feeder {version}\n")).unwrap();
        fs::set_permissions(place, fs::Permissions::from_mode(0o755)).unwrap();
    };
    let feed = |version: &str| fs::write(h.join("feed.json"), format!(r#"{{"dist-tags":{{"latest":"{version}"}},"versions":{{"{version}":{{}}}},"time":{{"{version}":"2026-12-01T00:00:00Z"}}}}"#)).unwrap();
    // What the maker's list says at the look, what it says at the run, and what the tool then takes.
    let go = |looked: &str, listed: &str, taken: &str| {
        is(&feeder, "1.0.0");
        is(&h.join("next"), taken);
        drop(fs::remove_file(h.join("updated")));
        feed(looked);
        let scan = engine::scan_some(&|_| {}, Some("tool:feeder"));
        let item = scan.items.iter().find(|i| i.id == "tool:feeder").unwrap();
        assert!(update_all::policy::rules_allow(item, &[]).is_ok(), "{item:?}");
        let plan = engine::plan(item, Action::Update, None).unwrap();
        if listed.is_empty() { fs::remove_file(h.join("feed.json")).unwrap() } else { feed(listed) }
        pause();
        let outcome = execute(vec![plan]).remove(0);
        (outcome, h.join("updated").exists(), fs::read_to_string(&feeder).unwrap().lines().last().unwrap().to_owned())
    };
    assert_eq!(go("2.0.0", "2.0.0", "2.0.0"), (Outcome::Done, true, "echo feeder 2.0.0".into()));
    assert_eq!(go("2.0.0", "2.0.1", "2.0.1"), (Outcome::Skipped(engine::LIST_CHANGED.into()), false, "echo feeder 1.0.0".into()));
    let (outcome, updated, version) = go("2.0.0", "", "2.0.0");
    assert!(matches!(&outcome, Outcome::Skipped(_)) && !updated && version == "echo feeder 1.0.0", "{outcome:?}");
    // Another one came out in the seconds between: the saved copy goes back, and the result says so.
    let (outcome, updated, version) = go("2.0.0", "2.0.0", "2.0.1");
    assert!(matches!(&outcome, Outcome::RolledBack(_)) && updated && version == "echo feeder 1.0.0", "{outcome:?}");
    rust_is_compared_and_copied_too(h);
    every_tool_of_the_catalog_is_copied_first(h);
    unsafe { std::env::set_var("PATH", old_path) };
}

/// As rustup 1.29 answers. `listed` is what its maker offers, `taken` what an update really brings.
const RUSTUP: &str = r#"#!/bin/sh
cd $HOME/.rustup || exit 1
have=$(cat toolchains/stable-x/version)
case "$*" in
  --version) echo "rustup 1.29.0";;
  check) echo "stable-x - update available: $have (a 2026-09-01) -> $(cat listed) (b 2026-11-25)"; exit 100;;
  "show home") echo $HOME/.rustup;;
  "update stable-x") cat taken > toolchains/stable-x/version; echo new > update-hashes/stable-x;;
  "run stable-x rustc --version") echo "rustc $have (a 2026-09-01)";;
  *) echo "pretend rustup does not know: $*" >&2; exit 1;;
esac
"#;

fn rust_is_compared_and_copied_too(h: &Path) {
    let rust = h.join(".rustup");
    ["toolchains/stable-x", "update-hashes"].iter().for_each(|d| fs::create_dir_all(rust.join(d)).unwrap());
    fs::write(h.join("feed.json"), r#"{"published_at": "2026-11-27T00:00:00Z"}"#).unwrap();
    let go = |listed: &str, taken: &str| {
        for (file, text) in [("toolchains/stable-x/version", "1.98.1"), ("update-hashes/stable-x", "old"), ("listed", "1.100.1"), ("taken", taken)] {
            fs::write(rust.join(file), text).unwrap();
        }
        let scan = engine::scan_some(&|_| {}, Some("rustup:stable"));
        let item = scan.items.iter().find(|i| i.id == "rustup:stable").unwrap();
        // It counts as running while cargo runs this test, so the rules are not asked here.
        assert!(item.meta.contains_key(COPY) && item.target.as_ref().unwrap().published.is_some(), "{item:?}");
        let plan = engine::plan(item, Action::Update, None).unwrap();
        fs::write(rust.join("listed"), listed).unwrap();
        pause();
        let outcome = execute(vec![plan]).remove(0);
        (outcome, ["toolchains/stable-x/version", "update-hashes/stable-x"].map(|f| fs::read_to_string(rust.join(f)).unwrap().trim().to_owned()))
    };
    assert_eq!(go("1.100.1", "1.100.1"), (Outcome::Done, ["1.100.1".into(), "new".into()]));
    assert_eq!(go("1.101.0", "1.101.0"), (Outcome::Skipped(engine::LIST_CHANGED.into()), ["1.98.1".into(), "old".into()]));
    let (outcome, files) = go("1.100.1", "1.101.0");
    assert!(matches!(&outcome, Outcome::RolledBack(_)) && files == ["1.98.1", "old"], "{outcome:?} {files:?}");
}

fn what_needs_a_failed_one_is_left_alone() {
    let needs = |item: &str, needs: &str, step: &str| {
        let mut p = plan(item, Action::Update, vec![run(&[step])], None);
        p.needs = needs.split_whitespace().map(|n| (n.to_owned(), n.to_owned())).collect();
        p
    };
    pause();
    let out = execute(vec![needs("t:x", "t:y", "true"), needs("t:y", "", "false"), needs("t:z", "", "true"), needs("t:v", "t:x", "true")]);
    let said: Vec<String> = out.iter().map(|o| if let Outcome::Skipped(why) = o { why.clone() } else { format!("{o:?}").chars().take(4).collect() }).collect();
    assert_eq!(said, ["Fail", "Done", "It needs t:y first, and that did not work.", "It needs t:x first, and that was left alone."]);
    pause();
    assert_eq!(execute(vec![needs("t:x", "t:y", "true"), needs("t:y", "", "true")]), [Outcome::Done, Outcome::Done]);
    // The results by name, in the order they came.
    let go = |plans: Vec<Plan>| -> Vec<String> {
        pause();
        let all = engine::execute(plans, &|_| {}, &AtomicBool::new(false), &no_rights, &mut admin::Rights::default()).unwrap();
        all.into_iter().map(|t| format!("{} {}", t.plan.item, match t.outcome { Outcome::Skipped(why) => why, other => format!("{other:?}").chars().take(4).collect() })).collect()
    };
    // Two that need each other, and one of them something that fails: neither is touched.
    let circle = |step: &str| vec![needs("t:a", "t:b", "true"), needs("t:b", "t:a t:c", "true"), needs("t:c", "", step)];
    assert_eq!(go(circle("false")), ["t:c Fail", "t:a It needs t:c first, and that did not work.", "t:b It needs t:a first, and that was left alone."]);
    assert_eq!(go(circle("true")), ["t:c Done", "t:a Done", "t:b Done"]);
    // Three in a circle, in the order in which the second one could not be told from one that comes too late.
    let three = |last: &str| vec![needs("t:a", "t:b", "true"), needs("t:b", "t:c", "true"), needs("t:c", "t:a", last)];
    assert_eq!(go(three("true")), ["t:a Done", "t:b Done", "t:c Done"]);
    assert_eq!(go(three("false")), ["t:a Done", "t:b Done", "t:c Fail"]);
    // One that comes in a later part of the run, whether that works or not. The next run has nothing to wait for.
    let window = |mut p: Plan| {
        p.steps = vec![Step::Terminal { commands: vec![] }];
        p
    };
    for (step, end) in [("false", "Fail"), ("true", "Done")] {
        assert_eq!(go(vec![window(needs("aur:a", "t:x", "true")), needs("t:x", "", step)]), ["aur:a It needs t:x first. t:x comes later in this run, so this one goes next time.".to_owned(), format!("t:x {end}")]);
    }
    // The system too, as at a second look with new package lists (a29, blocker 3). Then community packages wait with it, and the rest goes on.
    assert_eq!(go(vec![needs("aur:a", "", "true"), needs("system:s", "t:x", "true"), needs("t:x", "", "true")]), [
        "system:s It needs t:x first. t:x comes later in this run, so this one goes next time.", "aur:a The system has to be updated first, so this was left alone.", "t:x Done",
    ]);
    // What a changed list left undone is tried once more in a run of its own, by the same rules.
    let mut changed = needs("flatpak:f", "", "true");
    changed.steps.insert(0, Step::Expect { argv: vec!["echo".into(), "other".into()], cwd: "/".into(), prints: "build".into() });
    assert_eq!(go(vec![needs("t:n", "flatpak:f", "true"), changed]), [format!("flatpak:f {}", engine::LIST_CHANGED), format!("t:n {}", engine::NOT_STARTED)]);
    assert_eq!(go(vec![needs("t:n", "flatpak:f", "true"), needs("flatpak:f", "", "false")]), ["flatpak:f Fail", "t:n It needs flatpak:f first, and that did not work."]);
    assert_eq!(go(vec![needs("t:n", "flatpak:f", "true"), needs("flatpak:f", "", "true")]), ["flatpak:f Done", "t:n Done"]);
}

/// Whatever the catalog can update is copied first, with everything that belongs to it, by the real plan.
fn every_tool_of_the_catalog_is_copied_first(h: &Path) {
    const V: &str = "9.8.7";
    let mut checked = vec![];
    for t in &update_all::sources::catalog::load().tool {
        let id = format!("tool:{}", t.id);
        let files = update_all::sources::catalog::missing(&id, &[]);
        assert!(files.iter().all(|f| f.starts_with(h)), "{files:?}");
        let made: Vec<&PathBuf> = files.iter().filter(|f| f.symlink_metadata().is_err()).collect();
        made.iter().for_each(|f| program(f, "1.0.0"));
        let name = t.asset.replace("{v}", V);
        let sum = if name.starts_with("https://") { "a".repeat(64) } else { "abc".into() };
        // Every download of a release has an address with its repository in it, and that one is not known here.
        let repo = CATALOG.split("[[tool]]").find(|e| e.contains(&format!("id = \"{}\"", t.id))).and_then(|e| e.split("feed = \"github:").nth(1)?.split('"').next()).unwrap_or("");
        fs::write(h.join("feed.json"), format!(r#"[{{"tag_name":"v{V}","draft":false,"prerelease":false,"assets":[{{"name":"{name}","digest":"sha256:abc","browser_download_url":"https://github.com/{repo}/releases/download/v{V}/{name}"}}]}}]"#)).unwrap();
        // A maker without a list: the version, and the checksum beside the file.
        if let Some((_, file)) = name.rsplit_once('/') {
            fs::write(h.join("feed.json"), format!("{V}\n{sum}  {file}\n")).unwrap();
        }
        let mut item = update_all::sources::new_item("tool", &t.id, &t.name);
        item.actions = vec![Action::Update];
        item.meta.insert(SUMS.into(), format!("{V}\t{sum}"));
        let target = Candidate { version: V.into(), channel: Channel::Stable, published: None };
        match engine::plan(&item, Action::Update, Some(&target)) {
            // No way to update it is known, so the app offers none (`Item::actions`).
            Ok(p) if p.steps.contains(&run(&[])) => {}
            Ok(p) => {
                assert!(matches!(&p.steps[0], Step::Backup { paths } if !files.is_empty() && files.iter().all(|f| paths.contains(f))), "{id}: {:?}", p.steps);
                checked.push(t.id.as_str());
            }
            Err(e) => assert!(e.starts_with("Only a copy saved"), "{id}: {e}"),
        }
        // The file was exchanged after it was looked at.
        item.meta.insert(SUMS.into(), format!("{V}\tdef"));
        assert_eq!(engine::plan(&item, Action::Update, Some(&target)).is_err_and(|e| e.contains("another file")), !t.asset.is_empty(), "{id}");
        made.iter().for_each(|f| fs::remove_file(f).unwrap());
    }
    assert_eq!(checked, ["equinox", "claude", "opencode", "grok", "agy", "omp", "qoder", "hermes", "pi", "herdr", "uv", "orca", "jackett", "betterleaks", "feeder"]);
}

const CATALOG: &str = include_str!("../catalog/tools.toml");

/// Another build came down than the one that was looked at. Only the help text of the real Flatpak is asked for here.
fn a_download_alone_changes_nothing() {
    let other = || Step::Expect { argv: vec!["echo".into(), "other".into()], cwd: "/".into(), prints: "build".into() };
    let after = |step: Step| {
        pause();
        execute(vec![plan("flatpak:x", Action::Update, vec![step, other(), run(&["false"])], None)]).remove(0)
    };
    assert_eq!(after(run(&["/usr/bin/flatpak", "update", "--help", "--no-deploy"])), Outcome::Skipped(engine::LIST_CHANGED.into()));
    assert!(matches!(after(run(&["true"])), Outcome::Failed(_)));
}

/// A run that was cut off left its entry as "running". The next look finds out what became of it.
fn interrupted_runs_are_settled_by_proof(h: &Path) {
    let cut_off = |id: &str, steps: Vec<Step>, check: Option<Check>| {
        let mut p = plan("t:cut", Action::Update, steps, None);
        p.check = check;
        let t = Transaction { id: id.into(), plan: p, started: 0, finished: None, outcome: Outcome::Running, backup: None };
        fs::write(h.join(format!("state/history/{id}.json")), serde_json::to_string(&t).unwrap()).unwrap();
    };
    let check = |program: &str| Some(Check { argv: vec![program.into()], ..Check::default() });
    let looked = h.join("a-saved-check-ran");
    let looking = Some(Check { argv: vec!["touch".into(), looked.display().to_string()], ..Check::default() });
    let remove = |name: &str| vec![Step::Admin(Admin::Remove { names: vec![name.into()], list: vec![name.into()] })];
    cut_off("0-1", vec![run(&["true"])], check("true"));
    cut_off("0-2", vec![run(&["true"])], check("false"));
    cut_off("0-3", vec![run(&["true"])], None);
    cut_off("0-4", vec![Step::Terminal { commands: vec![] }], check("true"));
    cut_off("0-5", remove("no-such-package"), None);
    cut_off("0-6", remove("pacman"), check("true"));
    // Nothing says whether the copy was put back, however well the program answers.
    cut_off("0-7", vec![Step::Backup { paths: vec![] }, Step::Restore { transaction: "x".into() }], looking.clone());
    cut_off("0-8", [remove("no-such-package"), vec![run(&["true"])]].concat(), looking.clone());
    cut_off("0-9", vec![Step::Backup { paths: vec![] }], looking);
    engine::scan_some(&|_| {}, Some("nothing"));
    let past = engine::history();
    let done = |id: &str| past.iter().find(|t| t.id == id).unwrap().outcome == Outcome::Done;
    assert_eq!(["0-1", "0-2", "0-3", "0-4", "0-5", "0-6", "0-7", "0-8", "0-9"].map(done), [false, false, false, false, true, false, false, false, false]);
    assert!(past.iter().all(|t| t.outcome != Outcome::Running) && !looked.exists());
}

/// Two entries as version 1c00b11 wrote them on the owner's computer; only the name of the home folder is another.
fn a_history_of_the_first_version_still_loads(h: &Path) {
    let old = [("1797960548472-000", include_str!("fixtures/history-1c00b11-1797960548472-000.json")), ("1797963551967-002", include_str!("fixtures/history-1c00b11-1797963551967-002.json"))];
    let place = |id: &str| h.join(format!("state/history/{id}.json"));
    old.iter().for_each(|(id, text)| fs::write(place(id), text).unwrap());
    let past = engine::history();
    let [back, stopped] = old.map(|(id, _)| past.iter().find(|t| t.id == id).unwrap());
    assert!(back.outcome == Outcome::Done && back.plan.action == Action::Rollback && matches!(back.plan.steps[..], [Step::Backup { .. }, Step::Restore { .. }]));
    assert!(matches!(&stopped.outcome, Outcome::Skipped(w) if w == "You stopped the run.") && matches!(stopped.plan.steps[..], [Step::Terminal { .. }]));
    old.iter().for_each(|(id, _)| fs::remove_file(place(id)).unwrap());
}

fn shared_files_and_recent_work_survive(h: &Path) {
    let go = |p: Plan| {
        pause();
        execute(vec![p]).remove(0)
    };
    let newest = || engine::history()[0].clone();
    let texts = |p: &Plan| p.warnings.join(" ");

    // Herdr leads to a shared program outside its own folders. Another program replaces that after the uninstall.
    let (shared, link) = (h.join("shared/lib/herdr"), h.join(".local/bin/herdr"));
    program(&shared, "1.0.0");
    std::os::unix::fs::symlink(&shared, &link).unwrap();
    let mut herdr = update_all::sources::new_item("tool", "herdr", "Herdr");
    herdr.installed = Some("1.0.0".into());
    herdr.actions = vec![Action::Uninstall, Action::Backup, Action::Rollback];
    assert_eq!(go(engine::plan(&herdr, Action::Uninstall, None).unwrap()), Outcome::Done);
    assert!(shared.exists() && !link.is_symlink());
    herdr.installed = None;
    program(&shared, "9.9.9");
    let refused = go(engine::plan(&herdr, Action::Rollback, None).unwrap());
    assert!(matches!(&refused, Outcome::Failed(e) if e.contains("shared/lib/herdr")), "{refused:?}");
    assert!(fs::read_to_string(&shared).unwrap().contains("9.9.9") && !link.is_symlink());
    // Unchanged, it is no obstacle.
    program(&shared, "1.0.0");
    assert_eq!(go(engine::plan(&herdr, Action::Rollback, None).unwrap()), Outcome::Done);
    assert!(link.is_symlink());

    // A folder that holds the same file next to other work is not the same as that file.
    assert_eq!(go(engine::plan(&herdr, Action::Uninstall, None).unwrap()), Outcome::Done);
    fs::remove_file(&shared).unwrap();
    program(&shared.join("00-herdr"), "1.0.0");
    fs::write(shared.join("work"), "mine").unwrap();
    assert!(matches!(go(engine::plan(&herdr, Action::Rollback, None).unwrap()), Outcome::Failed(_)));
    assert_eq!(fs::read_to_string(shared.join("work")).unwrap(), "mine");

    // Hermes: the newest copy holds edits but misses a launcher. It stays, and the owner is told when a fuller one is used.
    let (source, main, extra) = (h.join(".hermes/hermes-agent"), h.join(".local/bin/hermes"), h.join(".local/bin/hermes-acp"));
    program(&main, "1.0.0");
    program(&extra, "1.0.0");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("code"), "old").unwrap();
    let mut hermes = update_all::sources::new_item("tool", "hermes", "Hermes");
    hermes.installed = Some("1.0.0".into());
    hermes.actions = herdr.actions.clone();
    assert_eq!(go(engine::plan(&hermes, Action::Backup, None).unwrap()), Outcome::Done);
    fs::write(source.join("code"), "edited").unwrap();
    fs::remove_file(&extra).unwrap();
    assert_eq!(go(engine::plan(&hermes, Action::Uninstall, None).unwrap()), Outcome::Done);
    let edited = newest().backup.unwrap();
    assert!(engine::saved_files(&edited).is_ok() && !source.exists());
    hermes.installed = None;
    let back = engine::plan(&hermes, Action::Rollback, None).unwrap();
    assert!(texts(&back).contains(&edited.display().to_string()), "{back:?}");
    assert_eq!(go(back), Outcome::Done);
    assert!(extra.exists() && engine::saved_files(&edited).is_ok());

    // A damaged copy is no longer offered, but what is left of it is never cleared.
    fs::remove_file(edited.join("01-hermes")).unwrap();
    hermes.installed = Some("1.0.0".into());
    (0..3).for_each(|_| assert_eq!(go(engine::plan(&hermes, Action::Backup, None).unwrap()), Outcome::Done));
    assert_eq!(fs::read_to_string(edited.join("00-hermes-agent/code")).unwrap(), "edited");

    // Neither is one that lost something inside a saved folder: the older whole copy is offered, and the rest of the damaged one stays.
    let (launcher, install) = (h.join(".pi/agent/bin/pi"), h.join(".pi/agent/install/code"));
    program(&launcher, "1.0.0");
    program(&install, "1.0.0");
    let mut pi = update_all::sources::new_item("tool", "pi", "Pi");
    pi.installed = Some("1.0.0".into());
    pi.actions = herdr.actions.clone();
    let save = || {
        assert_eq!(go(engine::plan(&pi, Action::Backup, None).unwrap()), Outcome::Done);
        newest()
    };
    let (whole, hurt) = (save(), save());
    let left = hurt.backup.unwrap();
    fs::remove_file(left.join("01-install/code")).unwrap();
    pi.installed = Some("2.0.0".into());
    let back = engine::plan(&pi, Action::Rollback, None).unwrap();
    assert!(back.steps.contains(&Step::Restore { transaction: whole.id }), "{back:?}");
    let direct = plan("tool:pi", Action::Rollback, vec![Step::Restore { transaction: hurt.id }], None);
    assert!(matches!(go(direct), Outcome::Failed(e) if e.contains("damaged")));
    pi.installed = Some("1.0.0".into());
    (0..3).for_each(|_| assert_eq!(go(engine::plan(&pi, Action::Backup, None).unwrap()), Outcome::Done));
    assert!(left.join("00-bin/pi").exists());

    // The same goes for a copy made a moment ago: nothing is changed on top of it, and a failed update does not put it back.
    let spoil = "rm \"$(ls -td \"$1\"/backups/* | head -1)/00-install/code\"";
    let folder = h.join(".pi/agent/install");
    let (state, code) = (h.join("state"), folder.join("code"));
    let sh = |script: &str| run(&["sh", "-c", script, "sh", state.to_str().unwrap(), code.to_str().unwrap()]);
    let save = Step::Backup { paths: vec![folder.clone()] };
    fs::write(folder.join("edits"), "mine").unwrap();
    let failing = plan("t:q", Action::Update, vec![save.clone(), sh(&format!("{spoil}; echo newer > \"$2\"; false"))], Some((&launcher, "1.0.0")));
    assert!(matches!(go(failing), Outcome::Failed(e) if e.contains("damaged")));
    assert!(fs::read_to_string(&code).unwrap().contains("newer") && folder.join("edits").exists());
    let gone = plan("t:q", Action::Uninstall, vec![save, sh(spoil), Step::Remove { paths: vec![folder.clone()] }], None);
    assert!(matches!(go(gone), Outcome::Failed(e) if e.contains("damaged")) && folder.join("edits").exists());

    // Damage that keeps the size counts too, for going back and for clearing.
    fs::write(folder.join("edits"), "mine").unwrap();
    program(&code, "1.0.0");
    assert_eq!(go(engine::plan(&pi, Action::Backup, None).unwrap()), Outcome::Done);
    let quiet = newest();
    let inside = quiet.backup.clone().unwrap().join("01-install/edits");
    fs::write(&inside, "MINE").unwrap();
    let direct = plan("tool:pi", Action::Rollback, vec![Step::Restore { transaction: quiet.id }], None);
    assert!(matches!(go(direct), Outcome::Failed(e) if e.contains("damaged")));
    (0..3).for_each(|_| assert_eq!(go(engine::plan(&pi, Action::Backup, None).unwrap()), Outcome::Done));
    assert!(inside.exists());
    let quiet = "f=$(ls -td \"$1\"/backups/* | head -1)/00-install/edits; printf MINE > \"$f\"";
    let failing = plan("t:q", Action::Update, vec![Step::Backup { paths: vec![folder.clone()] }, sh(&format!("{quiet}; false"))], Some((&launcher, "1.0.0")));
    assert!(matches!(go(failing), Outcome::Failed(e) if e.contains("damaged")));
    assert_eq!(fs::read_to_string(folder.join("edits")).unwrap(), "mine");

    // A newer copy with such damage does not take the place of the good one of that version.
    fs::write(folder.join("edits"), "good").unwrap();
    pi.installed = Some("5.0.0".into());
    let save = |pi: &Item| {
        assert_eq!(go(engine::plan(pi, Action::Backup, None).unwrap()), Outcome::Done);
        newest()
    };
    let (good, bad) = (save(&pi), save(&pi));
    fs::write(bad.backup.unwrap().join("01-install/edits"), "BAD!").unwrap();
    pi.installed = Some("6.0.0".into());
    (0..3).for_each(|_| drop(save(&pi)));
    assert!(good.backup.unwrap().is_dir());
    let back = engine::plan(&pi, Action::Rollback, None).unwrap();
    assert!(back.steps.contains(&Step::Restore { transaction: good.id }), "{back:?}");

    // Community packages: a damaged saved package never reaches the terminal.
    let package = h.join("pkgs/yay-bin-1.0-1-x86_64.pkg.tar.zst");
    fs::create_dir_all(package.parent().unwrap()).unwrap();
    fs::write(h.join(".PKGINFO"), "pkgname = yay-bin\npkgver = 1.0-1\n").unwrap();
    // With its list of what is in it first, as makepkg makes them.
    for (how, to, what) in [("--format=mtree", &h.join(".MTREE"), &[".PKGINFO"][..]), ("--zstd", &package, &[".MTREE", ".PKGINFO"])] {
        assert!(std::process::Command::new("/usr/bin/bsdtar").args([how, "-cf"]).arg(to).arg("-C").arg(h).args(what).status().unwrap().success());
    }
    let mut yay = update_all::sources::new_item("aur", "yay-bin", "yay");
    yay.actions = vec![Action::Rollback];
    let mut saving = plan("aur:yay-bin", Action::Backup, vec![Step::Backup { paths: vec![package] }], None);
    saving.from = Some("1.0-1".into());
    assert_eq!(go(saving), Outcome::Done);
    yay.installed = Some("2.0-1".into());
    let back = engine::plan(&yay, Action::Rollback, None).unwrap();
    let file = newest().backup.unwrap().join("00-yay-bin-1.0-1-x86_64.pkg.tar.zst");
    let size = fs::metadata(&file).unwrap().len() as usize;
    fs::write(&file, "y".repeat(size)).unwrap();
    assert!(engine::plan(&yay, Action::Rollback, None).unwrap_err().contains("damaged"));
    // Without the step with rights nothing can ask for them here, even if the check were missing.
    let mut dry = back.clone();
    dry.steps.retain(|s| !matches!(s, Step::Admin(_)));
    assert_eq!(back.steps.len(), dry.steps.len() + 1);
    assert!(matches!(go(dry), Outcome::Failed(e) if e.contains("damaged")));

    // A saved folder without its program is no copy, and a program that cannot say its version must at least be there.
    let desktop = h.join(".local/opt/Antigravity-x64/antigravity");
    program(&desktop, "x");
    let mut anti = update_all::sources::new_item("tool", "antigravity-desktop", "Antigravity");
    anti.actions = herdr.actions.clone();
    assert_eq!(go(engine::plan(&anti, Action::Uninstall, None).unwrap()), Outcome::Done);
    let saved = newest().backup.unwrap().join("00-Antigravity-x64/antigravity");
    let back = engine::plan(&anti, Action::Rollback, None).unwrap();
    assert!(back.check.is_some() && texts(&back).contains("try it yourself"), "{back:?}");
    fs::set_permissions(&saved, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(go(back.clone()), Outcome::Failed(_)));
    // A folder with the program's name is not the program.
    fs::remove_file(&desktop).unwrap();
    fs::create_dir(&desktop).unwrap();
    let mut only_check = plan("tool:antigravity-desktop", Action::Test, vec![], None);
    only_check.check = back.check.clone();
    assert!(matches!(go(only_check), Outcome::Failed(_)));
    fs::remove_dir_all(desktop.parent().unwrap()).unwrap();
    fs::set_permissions(&saved, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(go(back), Outcome::Done);
    fs::remove_file(&saved).unwrap();
    assert!(engine::plan(&anti, Action::Rollback, None).is_err());

    // Copies of an unknown version never push out known ones, are chosen last, and must at least start.
    let mut uv = update_all::sources::new_item("tool", "uv", "uv");
    uv.actions = herdr.actions.clone();
    let path = h.join(".local/bin/uv");
    let copy = |uv: &update_all::model::Item| assert_eq!(go(engine::plan(uv, Action::Backup, None).unwrap()), Outcome::Done);
    fs::write(&path, "#!/bin/sh\nexit 3\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    copy(&uv);
    let broken = engine::plan(&uv, Action::Rollback, None).unwrap();
    assert!(matches!(go(broken), Outcome::Failed(_)));
    for v in ["1.0.0", "2.0.0"] {
        program(&path, v);
        uv.installed = Some(v.into());
        copy(&uv);
    }
    uv.installed = None;
    (0..3).for_each(|_| copy(&uv));
    uv.installed = Some("2.0.0".into());
    let back = engine::plan(&uv, Action::Rollback, None).unwrap();
    assert_eq!(back.to.as_deref(), Some("1.0.0"));
    // The helper was not there when that copy was made, and no fuller copy exists.
    assert!(texts(&back).contains("uvx"), "{back:?}");
    // A fuller copy that was cut short does not stand in the way of a whole one.
    program(&h.join(".local/bin/uvx"), "3.0.0");
    uv.installed = Some("3.0.0".into());
    copy(&uv);
    fs::write(newest().backup.unwrap().join("01-uvx"), "cut").unwrap();
    fs::remove_file(h.join(".local/bin/uvx")).unwrap();
    copy(&uv);
    let whole = newest().id;
    uv.installed = Some("4.0.0".into());
    let back = engine::plan(&uv, Action::Rollback, None).unwrap();
    assert!(back.steps.contains(&Step::Restore { transaction: whole }), "{back:?}");
}

/// A program that is a link to one file for each version, as Grok has it.
fn a_link_moves_and_comes_back(h: &Path) {
    let (bin, files) = (h.join("linked-app/bin"), h.join("linked-app/files"));
    program(&files.join("app-1.0.0"), "1.0.0");
    fs::create_dir_all(&bin).unwrap();
    let link = bin.join("app");
    std::os::unix::fs::symlink("../files/app-1.0.0", &link).unwrap();
    let go = |says: &str| {
        let steps = vec![
            Step::Backup { paths: vec![bin.clone(), files.clone()] },
            run(&["sh", "-c", &format!("printf '#!/bin/sh\necho tool {says}\n' > {{work}}/new")]),
            Step::Swap { from: "new".into(), to: files.join("app-2.0.0") },
            run(&["ln", "-s", "--", "../files/app-2.0.0", "{work}/link"]),
            Step::Swap { from: "link".into(), to: link.clone() },
        ];
        pause();
        execute(vec![plan("t:link", Action::Update, steps, Some((&link, "2.0.0")))]).remove(0)
    };
    assert!(matches!(go("2.0.1"), Outcome::RolledBack(_)));
    assert_eq!((fs::read_link(&link).unwrap(), files.join("app-2.0.0").exists()), (PathBuf::from("../files/app-1.0.0"), false));
    assert_eq!(go("2.0.0"), Outcome::Done);
    assert_eq!(fs::read_link(&link).unwrap(), PathBuf::from("../files/app-2.0.0"));
}

/// Over http or git:// anybody on the way could read a sign-in, so the server is asked without one, whatever the owner has set up.
fn an_open_line_gets_no_sign_in(h: &Path) {
    use std::io::{Read, Write};
    fs::write(h.join(".netrc"), "machine 127.0.0.1 login me password s3cret\n").unwrap();
    fs::write(h.join(".gitconfig"), format!("[credential]\n\thelper = \"!f() {{ touch {}; echo username=me; echo password=s3cret; }}; f\"\n[http]\n\textraHeader = X-Token: s3cret\n", h.join("asked").display())).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/a", listener.local_addr().unwrap());
    let (send, heard) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let mut b = [0; 4096];
            let n = s.read(&mut b).unwrap_or(0);
            drop(send.send(String::from_utf8_lossy(&b[..n]).into_owned()));
            drop(s.write_all(b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"x\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"));
        }
    });
    assert_eq!(update_all::sources::git::ask(&address, None), Err(update_all::sources::git::Answer::SignIn));
    let all: String = heard.try_iter().collect();
    assert!(all.contains("GET /a/info/refs") && !all.contains("s3cret") && !all.contains("Authorization") && !h.join("asked").exists(), "{all}");
    // The same question asked without care gives it away, so this would be noticed.
    drop(std::process::Command::new("git").args(["ls-remote", &address]).env("GIT_TERMINAL_PROMPT", "0").output());
    assert!(heard.try_iter().collect::<String>().contains("s3cret"));
    fs::remove_file(h.join(".netrc")).unwrap();
    fs::remove_file(h.join(".gitconfig")).unwrap();
}

/// Programs that git would start by the owner's global settings, which this app must not start either. They leave the file it names.
fn global_hooks(h: &Path) -> PathBuf {
    let (hook, ran) = (h.join("bin/hook"), h.join("hook-ran"));
    program(&hook, "x");
    fs::write(&hook, format!("#!/bin/sh\necho x >> {}\n", ran.display())).unwrap();
    let named: String = ["reference-transaction", "post-merge", "post-index-change", "post-checkout"].iter().map(|e| format!("[hook \"{e}-x\"]\n\tcommand = {}\n\tevent = {e}\n", hook.display())).collect();
    fs::write(h.join(".gitconfig"), named).unwrap();
    ran
}

/// A folder one state behind its server, and what the check would remember of it.
fn behind(h: &Path, git: &dyn Fn(&Path, &[&str]) -> String, address: String) -> NewWork {
    let (origin, mine) = (h.join("origin"), h.join("projects/demo"));
    fs::create_dir_all(&origin).unwrap();
    fs::create_dir_all(h.join("projects")).unwrap();
    git(&origin, &["init", "-q", "-b", "main"]);
    fs::write(origin.join(".gitignore"), "local.txt\n").unwrap();
    git(&origin, &["add", "."]);
    git(&origin, &["commit", "-qm", "one"]);
    git(h, &["clone", "-q", origin.to_str().unwrap(), mine.to_str().unwrap()]);
    fs::write(origin.join("local.txt"), "theirs").unwrap();
    git(&origin, &["add", "-f", "."]);
    git(&origin, &["commit", "-qm", "two"]);
    let head = git(&mine, &["rev-parse", "HEAD"]);
    let settings = update_all::sources::git::folder(&mine, update_all::sources::folders::my_uid()).unwrap().settings().unwrap().mark();
    NewWork { folder: mine, branch: "main".into(), head, server: "origin".into(), address, from: "refs/heads/main".into(), state: git(&origin, &["rev-parse", "HEAD"]), settings }
}

fn projects_only_move_forward_when_nothing_changed(h: &Path) {
    let git = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git").arg("-C").arg(dir).args(["-c", "user.name=t", "-c", "user.email=t@t"]).args(args).output().unwrap();
        assert!(out.status.success(), "{args:?} {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    let daemon = gitd::Server::new(h);
    let new = behind(h, &git, daemon.at("origin"));
    let (mine, remote) = (new.folder.clone(), new.state.clone());
    let mut item = update_all::sources::new_item("project", "demo", "demo");
    item.path = Some(mine.clone());
    item.actions = vec![Action::Update];
    item.meta = [(NEW_WORK.to_owned(), serde_json::to_string(&new).unwrap())].into();
    let go = || {
        pause();
        execute(vec![engine::plan(&item, Action::Update, None).unwrap()]).remove(0)
    };
    // An ignored file of ours is in the way: it must survive.
    fs::write(mine.join("local.txt"), "ours").unwrap();
    assert!(matches!(go(), Outcome::Failed(_)));
    assert_eq!(fs::read_to_string(mine.join("local.txt")).unwrap(), "ours");
    fs::remove_file(mine.join("local.txt")).unwrap();
    // Another branch was chosen in the meantime.
    git(&mine, &["switch", "-qc", "other"]);
    let before = git(&mine, &["rev-parse", "HEAD"]);
    assert!(matches!(go(), Outcome::Failed(_)));
    assert_eq!(git(&mine, &["rev-parse", "HEAD"]), before);
    git(&mine, &["switch", "-q", "main"]);
    let ran = global_hooks(h);
    assert_eq!(go(), Outcome::Done);
    assert_eq!(git(&mine, &["rev-parse", "HEAD"]), remote);
    assert!(!ran.exists());
    git(&mine, &["update-ref", "refs/x/y", "HEAD"]);
    assert!(ran.exists());
    fs::remove_file(h.join(".gitconfig")).unwrap();
}

#[test]
#[ignore = "uses the network"]
fn a_wrong_checksum_is_never_used() {
    let home = tempfile::tempdir().unwrap();
    unsafe {
        std::env::set_var("HOME", home.path());
        std::env::set_var("UPDATE_ALL_STATE", home.path().join("state"));
    }
    let target = home.path().join("bin/deep/tool");
    let steps = vec![
        Step::Fetch { url: "https://herdr.dev/latest.json".into(), sha256: "0".repeat(64), file: "x".into() },
        Step::Swap { from: "x".into(), to: target.clone() },
    ];
    let out = execute(vec![plan("t:z", Action::Update, steps, None)]);
    assert!(matches!(&out[0], Outcome::Failed(e) if e.contains("checksum")), "{out:?}");
    assert!(!target.exists());
}
