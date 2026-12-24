//! The icon in the Noctalia bar: its script against a pretend shell, and its widget. Nothing here talks to the real shell.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const END: &str = "[ 'tray', 'notifications', 'clock' ]\n";

struct Shell {
    home: tempfile::TempDir,
    pretend: PathBuf,
}

impl Shell {
    fn new() -> Self {
        let home = tempfile::Builder::new().prefix("a home ").tempdir().unwrap();
        let pretend = home.path().join("shell");
        let shell = Self { pretend, home };
        for (name, text) in [
            ("shell/bar.order", "[ 'default', 'my bar' ]\n"),
            ("shell/bar.default.start", "[ 'launcher', 'group:g1' ]\n"),
            ("shell/bar.default.end", END),
            ("shell/bar.default.capsule_group", "[\n  { id = 'g1', members = [ 'temp', 'battery' ], o = 0.5 }\n]\n"),
            ("shell/bar.my bar.end", "[ ]\n"),
            ("shell/plugins.enabled", "[ 'other/one' ]\n"),
            ("config/noctalia/config.toml", "mine = 1\n"),
            ("state/noctalia/settings.toml", "mine = 2\n"),
        ] {
            shell.write(name, text);
        }
        shell
    }

    fn write(&self, name: &str, text: &str) {
        let file = self.home.path().join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.home.path().join(name)).unwrap_or_default()
    }

    fn run(&self, args: &[&str], with: &[(&str, &str)]) -> (bool, String) {
        let home = self.home.path();
        drop(std::fs::remove_file(self.pretend.join("calls")));
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        let Output { status, stdout, stderr } = Command::new("bash")
            .arg(here.join("packaging/noctalia/install.sh"))
            .args(args)
            .env_clear()
            .env("PATH", format!("{}:/usr/bin", here.join("tests/noctalia").display()))
            .envs([("HOME", home.to_path_buf()), ("PRETEND", self.pretend.clone()), ("XDG_CONFIG_HOME", home.join("config"))])
            .envs([("XDG_STATE_HOME", home.join("state")), ("XDG_DATA_HOME", home.join("data")), ("UPDATE_ALL_STATE", home.join("ours"))])
            .envs(with.iter().copied())
            .output()
            .unwrap();
        (status.success(), String::from_utf8([stdout, stderr].concat()).unwrap())
    }

    /// Every file with its contents, lists without spaces. Not the copies, and not what the pretend shell notes for itself.
    fn all(&self) -> BTreeMap<String, String> {
        fn walk(dir: &Path, root: &Path, all: &mut BTreeMap<String, String>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let (path, name) = (entry.path(), entry.path().strip_prefix(root).unwrap().display().to_string());
                if path.is_dir() {
                    walk(&path, root, all);
                } else if !name.starts_with("ours/") && !["shell/calls", "shell/edited"].contains(&name.as_str()) {
                    all.insert(name, std::fs::read_to_string(&path).unwrap().replace([' ', '\n'], ""));
                }
            }
        }
        let mut all = BTreeMap::new();
        walk(self.home.path(), self.home.path(), &mut all);
        all
    }

    fn calls(&self) -> usize {
        self.read("shell/calls").lines().count()
    }

    fn end(&self) -> String {
        self.read("shell/bar.default.end").trim().into()
    }
}

#[test]
fn it_goes_beside_the_notifications_and_away_again() {
    let s = Shell::new();
    let before = s.all();
    let (ok, said) = s.run(&[], &[]);
    assert!(ok && said.contains("beside the notifications"), "{said}");
    assert_eq!(s.end(), "[ 'tray', 'update-all', 'notifications', 'clock' ]");
    assert_eq!(s.read("shell/widget.update-all.type"), "'tariq-anjum/update-all:status'\n");
    let copy = std::fs::read_dir(s.home.path().join("ours/bar")).unwrap().next().unwrap().unwrap().path();
    assert_eq!((std::fs::read_to_string(copy.join("settings.toml")).unwrap(), std::fs::read_to_string(copy.join("config.toml")).unwrap()), ("mine = 2\n".into(), "mine = 1\n".into()));
    // Once more only brings the files up to date.
    let added = s.all();
    s.write("data/noctalia/plugins/update-all/widget.luau", "an old one");
    assert!(s.run(&[], &[]).0);
    assert_eq!(s.all(), added);
    assert!(s.run(&["--remove"], &[]).0);
    assert_eq!(s.all(), before);
    let (ok, said) = s.run(&["--remove"], &[]);
    assert!(ok && said.contains("not in your bar") && s.all() == before, "{said}");
}

#[test]
fn it_finds_its_place_in_every_kind_of_bar() {
    let group = "[ { id = 'g1', members = [ 'notifications' ] } ]\n";
    for (file, text, then) in [
        ("shell/bar.default.capsule_group", group, "[{id='g1',members=['update-all','notifications']}]"),
        ("shell/bar.my bar.end", "[ 'notifications' ]\n", "['update-all','notifications']"),
        ("shell/bar.default.end", "[ 'clock' ]\n", "['update-all','clock']"),
        ("shell/bar.default.end", "[ ]\n", "['update-all']"),
    ] {
        let s = Shell::new();
        s.write("shell/bar.default.end", "[ 'clock' ]\n");
        s.write(file, text);
        let before = s.all();
        let (ok, said) = s.run(&[], &[]);
        assert!(ok && s.all()[file] == then, "{file}: {said}\n{:?}", s.all());
        assert!(s.run(&["--remove"], &[]).0 && s.all() == before);
    }
    // Moved and copied by hand: all of them go, and nothing else.
    let s = Shell::new();
    assert!(s.run(&[], &[]).0);
    s.write("shell/bar.default.end", "[ 'update-all', 'update-all', 'clock', 'update-all' ]\n");
    s.write("shell/bar.default.start", "[ 'a', 'update-all' ]\n");
    assert!(s.run(&["--remove"], &[]).0);
    assert_eq!((s.end(), s.read("shell/bar.default.start").trim()), ("[ 'clock' ]".into(), "[ 'a' ]"));
}

#[test]
fn nothing_begins_when_it_cannot_be_right() {
    let refused = |prepare: &dyn Fn(&Shell), with: &[(&str, &str)], why: &str| {
        let s = Shell::new();
        prepare(&s);
        let before = s.all();
        for args in [&[][..], &["--remove"]] {
            let (ok, said) = s.run(args, with);
            assert!(!ok && said.contains(why) && said.contains("Nothing was changed"), "{why}: {said}");
            assert_eq!(s.all(), before);
        }
    };
    let nothing = |_: &Shell| {};
    refused(&nothing, &[("PRETEND_VERSION", "5.7.9")], "needs Noctalia 5.8 or newer, and here is 5.7");
    refused(&nothing, &[("FAIL_AT", "1")], "not running");
    refused(&nothing, &[("FAIL_AT", "4")], "did not show its settings");
    refused(&|s| s.write("shell/bar.order", "[ 'default', \"it's mine\" ]\n"), &[], "did not show its settings");
    refused(&|s| s.write("config/noctalia/update-all.toml", "[widget.update-all]\n"), &[], "not from this script");
    refused(&|s| s.write("shell/widget.update-all.type", "'xtariq-anjum/update-all:status'\n"), &[], "another widget");
    refused(&|s| s.write("shell/bar.default.end", "[ 'update-all' ]\n"), &[], "already has something");
    refused(&|s| s.write("data/noctalia/plugins/update-all/plugin.toml", "id = \"other/one\"\n[metadata]\nid = \"tariq-anjum/update-all\"\n"), &[], "not from this script");
    let s = Shell::new();
    let link = s.home.path().join("config/noctalia/update-all.toml");
    std::os::unix::fs::symlink(s.home.path().join("elsewhere"), link).unwrap();
    assert!(s.run(&[], &[]).1.contains("is a link") && !s.home.path().join("elsewhere").exists());
}

#[test]
fn whatever_call_is_refused_the_words_are_true() {
    let s = Shell::new();
    assert!(s.run(&[], &[]).0);
    let calls = s.calls();
    assert!(calls > 15);
    for n in 1..=calls {
        let s = Shell::new();
        let before = s.all();
        let (ok, said) = s.run(&[], &[("FAIL_AT", &n.to_string())]);
        if ok {
            assert_eq!(s.end(), "[ 'tray', 'update-all', 'notifications', 'clock' ]");
        } else if said.contains("Nothing was changed") || said.contains("nothing of it is left") {
            assert_eq!(s.all(), before, "call {n}: {said}");
        } else {
            assert!(said.contains("did not confirm") && s.end() == END.trim(), "call {n}: {said}");
            assert!(s.run(&["--remove"], &[]).0 && s.all() == before, "call {n}: not finished");
        }
        // Taking it out: what one try leaves behind the next one finishes.
        let s = Shell::new();
        assert!(s.run(&[], &[]).0);
        let (ok, said) = s.run(&["--remove"], &[("FAIL_AT", &n.to_string())]);
        assert!(ok == (s.all() == before) || said.contains("once more"), "call {n}: {said}");
        assert!(s.run(&["--remove"], &[]).0 && s.all() == before, "call {n}");
    }
}

#[test]
fn a_change_by_somebody_else_stays() {
    // Just before the script changes the bar, and while the shell refuses that.
    for call in ["config-reload", "config-set"] {
        let s = Shell::new();
        let (ok, said) = s.run(&[], &[("EDIT", call)]);
        assert!(!ok && said.contains("nothing of it is left"), "{said}");
        assert_eq!(s.end(), "[ 'tray', 'notifications', 'mine' ]");
    }
}

#[test]
fn an_answer_that_comes_late_finds_its_files() {
    let s = Shell::new();
    let (ok, said) = s.run(&[], &[("LATE", "4")]);
    assert!(!ok && said.contains("did not confirm"), "{said}");
    std::thread::sleep(std::time::Duration::from_secs(5));
    assert!(s.home.path().join("data/noctalia/plugins/update-all/plugin.toml").exists());
    assert!(s.run(&["--remove"], &[]).0);
    assert_eq!(s.all(), Shell::new().all());
}

#[test]
fn the_widget_says_what_the_file_says() {
    // Luau is not on this computer. The widget uses only what the older language has too.
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let r = Command::new("luajit").arg(here.join("tests/noctalia/widget.lua")).arg(here.join("packaging/noctalia/widget.luau")).output().expect("luajit");
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
}

/// What the switch in the settings does: the files in the program itself, in a process with a home of its own.
#[test]
fn the_switch_brings_its_own_script() {
    let s = Shell::new();
    let before = s.all();
    let home = s.home.path();
    let r = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "switched_on_and_off"])
        .envs([("HOME", home.to_path_buf()), ("PRETEND", s.pretend.clone()), ("XDG_CONFIG_HOME", home.join("config"))])
        .envs([("XDG_STATE_HOME", home.join("state")), ("XDG_DATA_HOME", home.join("data")), ("UPDATE_ALL_STATE", home.join("ours"))])
        .env("PATH", format!("{}/tests/noctalia:/usr/bin", env!("CARGO_MANIFEST_DIR")))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&r.stdout);
    assert!(r.status.success() && said.contains("1 passed"), "{said}");
    assert_eq!(s.all(), before);
}

#[test]
#[ignore = "started by the test above"]
fn switched_on_and_off() {
    use update_all::bar;
    // Never against the real shell.
    let config = std::env::var_os("PRETEND").and(std::env::var_os("XDG_CONFIG_HOME")).expect("a pretend shell");
    assert_eq!((bar::missing(), bar::is_on()), (None, false));
    assert_eq!(bar::switch(true).unwrap(), "The icon is in your bar now, beside the notifications.");
    assert!(bar::is_on() && Path::new(&config).join("noctalia/update-all.toml").exists());
    assert_eq!(bar::switch(false).unwrap(), "The icon is out of your bar.");
    assert!(!bar::is_on());
}
