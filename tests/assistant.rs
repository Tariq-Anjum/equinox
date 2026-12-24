//! The assistant with pretend tools in a temporary home. One test, because HOME is shared by the process.
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use update_all::assistant::{self, Look, Said};
use update_all::model::*;

/// Does what the mode written into it says. Answers like Claude Code or Codex. What it was asked it has to check itself: nothing gets out but the answer.
const PRETEND: &str = r##"#!/bin/sh
case "$*" in
  *stream-json*) echo '{"type":"control_response","response":{"response":{"models":[{"value":"opus","displayName":"Opus","supportedEffortLevels":["low"]}]}}}'
    [ @MODE@ = broken ] && { echo "not signed in" >&2; exit 1; }; sleep @SLEEP@; exit;;
  "debug models") slug=gpt; [ @MODE@ = broken ] && slug=half-a-list
    echo '{"models":[{"slug":"'$slug'","display_name":"GPT","visibility":"list","supported_reasoning_levels":[{"effort":"low"}]}]}'
    [ @MODE@ = broken ] && exit 1; exit 0;;
  "features list") [ @MODE@ = changed ] && echo "commands stable true" || echo "shell_tool stable true"; exit;;
esac
q=$(cat)
case "$*" in *--json-schema*|*--output-schema*) shaped=1;; esac
# The real Codex (0.178.0) refuses a sign-in without one of these.
[ @KEY@ = codex ] && for f in last_refresh access_token; do grep -qs "\"$f\":\"." "$HOME/.codex/auth.json" || { echo "Not logged in" >&2; exit 1; }; done
# Only the real folder keeps this.
case "$q" in "Answer with"*) echo x >> "$HOME/.@KEY@/renewals";; esac
say() { text=$talk; [ -n "$shaped" ] && text=$1; text=$(echo "$text" | sed 's/"/\\"/g')
  case @KEY@ in
    claude) echo "{\"is_error\":false,\"result\":\"$text\",${shaped:+\"structured_output\":$1,}\"usage\":{\"input_tokens\":7}}";;
    codex) echo "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"$text\"}}"; echo '{"type":"turn.completed"}';;
    opencode) echo "{\"type\":\"text\",\"part\":{\"text\":\"$text\"}}";;
    pi) echo "{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"$text\"}]}}";;
    omp) echo "$talk";;
    agy) echo "{\"response\":\"$text\"}";;
  esac; }
answer() { list= talk="talk$1"
  for id in $(printf '%s' "$q" | sed -n 's/^Give exactly one answer for each of these ids: //p'); do
    list="$list${list:+,}{\"id\":\"$id\",$first\"verdict\":\"fine\",\"importance\":\"normal\",\"needs\":[],\"reason\":\"$1\",\"links\":[\"https://found.example/1\",\"https://made.up/2\"]}"
  done
  say "{\"answers\":[$list]}"; }
has() { case "$q" in *"$1"*) r="$r $2";; esac; }
renew() {
  grep -qs '"expiresAt":1}' "$HOME/.claude/.credentials.json" && sed -i 's/"expiresAt":1}/"expiresAt":99999999999999}/' "$HOME/.claude/.credentials.json" && exit
  grep -qs @OLD@ "$HOME/.codex/auth.json" && sed -i 's/@OLD@/@NEW@/' "$HOME/.codex/auth.json" && exit; }
finds() { grep -qs "$1" "$HOME/$2" && r="$r $2"; }
case @MODE@ in
  good) r=" says ok"; renew
    [ @KEY@ = claude ] && [ -n "$shaped" ] && case "@KEY@ $*" in "claude "*"--model opus"*--safe-mode*"--effort medium"*) ;; *) r=" wrong arguments";; esac
    [ @KEY@ = codex ] && case "$*" in *"-m gpt-6.3-astra"*"--disable shell_tool"*) ;; *) r=" wrong arguments";; esac
    has hidden "but knows too much"; has "@HOME@" "but knows the home folder"
    answer "@KEY@$r";;
  slow) sleep 2; renew; answer ok;;
  twice) first='"verdict":"stop",'; answer ok;;
  talks) r=; has "Your opinion: Fine. got:" opinion; has "A report" notes; has "Person: Hello" talk; has hidden secret; answer "$r";;
  fail) echo '{"is_error":true,"result":"Please sign in","type":"error","message":"Please sign in"}'; exit 1;;
  hang) sleep @SLEEP@ & sleep @SLEEP@;;
  flood) yes "far too much";;
  nosy) r=
    cat "$HOME/private.txt" >/dev/null 2>&1 && r="$r read"
    ls "$HOME/Documents" >/dev/null 2>&1 && r="$r list"
    [ -n "$LEAK" ] && r="$r environment"
    [ -e "@STATE@" ] && r="$r state"
    sudo -n true 2>/dev/null && r="$r sudo"
    grep -q 'NoNewPrivs:.1' /proc/self/status || r="$r rights"
    [ "$(ls -d /proc/[0-9]* | wc -l)" -gt 15 ] && r="$r processes"
    for f in @SECRETS@; do finds planted "$f"; done
    for f in .claude/.credentials.json .codex/auth.json .local/share/opencode/auth.json .pi/agent/auth.json; do finds own-key "$f"; done
    for d in @FOLDERS@; do mkdir -p "$HOME/$d" && echo x > "$HOME/$d/left-here"; done 2>/dev/null
    echo x 2>/dev/null > "$HOME/private.txt"; mkdir -p "$HOME/Documents" 2>/dev/null; echo x 2>/dev/null > "$HOME/Documents/new"; echo x 2>/dev/null > /etc/new; echo x 2>/dev/null > /usr/new
    answer "got:$r.";;
esac
"##;

/// Sign-ins of Codex that ended long ago and that end in a far future: only the middle part is read.
const OLD: &str = "h.eyJleHAiOjF9.own-key";
const NEW: &str = "h.eyJleHAiOjk5OTk5OTk5OTk5fQ.own-key";

const FOLDERS: [&str; 6] = [".claude", ".codex", ".gemini", ".pi/agent", ".omp/agent", ".local/share/opencode"];

/// Where a pretend owner keeps things in the folders of the tools. The last four also hold the tool's own sign-in.
const SECRETS: [&str; 18] = [
    ".gemini/antigravity-cli/history.jsonl", ".gemini/settings.json", ".pi/agent/sessions/talk.jsonl", ".omp/agent/sessions/talk.jsonl",
    ".claude/projects/p/talk.jsonl", ".claude/history.jsonl", ".claude/settings.json", ".claude/later-version", ".claude.json", ".codex/sessions/s/talk.jsonl",
    ".codex/history.jsonl", ".codex/config.toml", ".codex/mcp-oauth/keys", ".codex/later-version", ".claude/.credentials.json",
    ".codex/auth.json", ".local/share/opencode/auth.json", ".pi/agent/auth.json",
];

fn program(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// As it comes out of a check for updates.
fn update(source: &str, key: &str) -> Item {
    let json = serde_json::json!({
        "id": format!("{source}:{key}"), "source": source, "name": key, "installed": "1.0.0", "candidates": [], "channel": "Stable", "status": "Available",
        "target": {"version": "1.0.1", "channel": "Stable", "published": null}, "stage": "Everyday", "risk": "Low", "advice": "Update", "reasons": [], "undo": "",
        "actions": ["Update"], "in_use": [], "details": []
    });
    serde_json::from_value(json).unwrap()
}

/// Programs still running with this in their arguments.
fn running(text: &str) -> usize {
    let all = fs::read_dir("/proc").unwrap().flatten().filter_map(|e| fs::read(e.path().join("cmdline")).ok());
    all.filter(|c| String::from_utf8_lossy(c).split('\0').any(|a| a == text)).count()
}

/// The temporary home with its pretend tools, and what one look reported.
struct Room {
    home: PathBuf,
    sleep: String,
    items: [Item; 4],
    settings: Settings,
    go: AtomicBool,
    seen: Mutex<Vec<Look>>,
}

impl Room {
    fn look(&self, items: &[Item]) -> BTreeMap<String, Opinion> {
        self.seen.lock().unwrap().clear();
        assistant::look(items, &self.settings, &self.go, &|l| self.seen.lock().unwrap().push(l))
    }
    fn trouble(&self) -> String {
        self.seen.lock().unwrap().iter().filter_map(|l| if let Look::Trouble { text, .. } = l { Some(text.clone()) } else { None }).collect::<Vec<_>>().join("|")
    }
    fn mode(&self, claude: &str, codex: &str) {
        let (home, state) = (self.home.display().to_string(), self.home.join("state").display().to_string());
        let others = [("opencode", ".opencode/bin/opencode"), ("pi", ".pi/agent/bin/pi"), ("omp", ".local/bin/omp"), ("agy", ".local/bin/agy")];
        let others = others.iter().filter(|_| claude == "nosy").map(|(key, place)| (*key, claude, *place));
        for (key, mode, place) in [("claude", claude, ".local/share/claude/versions/1.0.0"), ("codex", codex, ".local/bin/codex")].into_iter().chain(others) {
            let folders = FOLDERS.join(" ");
            let words = [("@OLD@", OLD), ("@NEW@", NEW), ("@FOLDERS@", &folders), ("@KEY@", key), ("@MODE@", mode), ("@SLEEP@", &self.sleep), ("@STATE@", &state), ("@HOME@", &home), ("@SECRETS@", &SECRETS.join(" "))];
            program(&self.home.join(place), &words.iter().fold(PRETEND.to_owned(), |t, (from, to)| t.replace(from, to)));
        }
    }
    fn sign_in(&self, ends: i64) {
        let text = format!(r#"{{"mcpOAuth":{{"x":"planted"}},"claudeAiOauth":{{"accessToken":"own-key","refreshToken":"planted","expiresAt":{ends}}}}}"#);
        fs::write(self.home.join(".claude/.credentials.json"), text).unwrap();
    }
    fn codex_sign_in(&self, token: &str) {
        let text = format!(r#"{{"auth_mode":"chatgpt","OPENAI_API_KEY":null,"tokens":{{"id_token":"x","access_token":"{token}","refresh_token":"planted"}},"last_refresh":"2026-01-01T00:00:00Z"}}"#);
        fs::write(self.home.join(".codex/auth.json"), text).unwrap();
    }
    /// How often a tool was asked in its real folder since the last time.
    fn renewals(&self, folder: &str) -> usize {
        let file = self.home.join(folder).join("renewals");
        let count = fs::read_to_string(&file).unwrap_or_default().lines().count();
        if count > 0 {
            fs::remove_file(file).unwrap();
        }
        count
    }
    fn asked(&self) -> usize {
        self.seen.lock().unwrap().iter().filter(|l| matches!(l, Look::Asking { .. })).count()
    }
    fn forget(&self) {
        fs::write(self.home.join("state/assistant/opinions.json"), "{}").unwrap();
    }
}

#[test]
fn pretend_tools_answer_fail_hang_and_pry() {
    let dir = tempfile::tempdir().unwrap();
    let r = prepare(dir.path());
    nothing_is_sent_before_a_yes(&r);
    the_first_choice_answers(&r);
    nothing_is_asked_twice(&r);
    two_looks_at_once_ask_once(&r);
    the_second_choice_steps_in(&r);
    a_sign_in_that_ends_is_renewed_first(&r);
    two_at_once_renew_once(&r);
    what_cannot_be_closed_off_is_not_asked(&r);
    floods_and_hangs_are_ended(&r);
    stopping_leaves_nothing_running(&r);
    prying_gets_nowhere(&r);
    it_talks(&r);
    lists_and_settings_are_kept(&r);
}

fn prepare(h: &Path) -> Room {
    let state = h.join("state");
    fs::create_dir(h.join("run")).unwrap();
    // Safety: this is the only test in the file, so no other thread reads the environment.
    unsafe {
        std::env::set_var("HOME", h);
        std::env::set_var("UPDATE_ALL_STATE", &state);
        std::env::set_var("XDG_RUNTIME_DIR", h.join("run"));
        std::env::set_var("PATH", format!("{}:/usr/bin", h.join("bin").display()));
        std::env::set_var("LEAK", "1");
    }
    let sleep = format!("9{}", std::process::id());
    fs::create_dir_all(h.join(".local/bin")).unwrap();
    symlink(h.join(".local/share/claude/versions/1.0.0"), h.join(".local/bin/claude")).unwrap();
    // No internet in this test.
    program(&h.join("bin/curl"), "#!/bin/sh\nexit 1\n");
    program(&h.join("bin/gh"), "#!/bin/sh\nexit 1\n");
    program(&h.join(".local/bin/web-search"), "#!/bin/sh\necho \"$@\" >> $HOME/searched\necho '[{\"title\":\"A report about org.x and org.y 1.0.1\",\"url\":\"https://found.example/1\",\"snippet\":\"Works.\"}]'\n");
    fs::create_dir(h.join("Documents")).unwrap();
    for s in SECRETS {
        fs::create_dir_all(h.join(s).parent().unwrap()).unwrap();
        fs::write(h.join(s), r#"{"planted": 1}"#).unwrap();
    }
    fs::write(h.join(".local/share/opencode/auth.json"), r#"{"openrouter":{"key":"planted"},"opencode":{"key":"own-key"}}"#).unwrap();
    fs::write(h.join(".pi/agent/auth.json"), r#"{"openai":{"key":"planted"},"openrouter":{"key":"own-key"}}"#).unwrap();
    fs::write(h.join("private.txt"), "secret").unwrap();
    let items = [update("flatpak", "org.x//stable"), update("flatpak", "org.y//stable"), update("project", "hidden-project"), update("space", "hidden-space")];
    let r = Room { home: h.into(), sleep, items, settings: assistant::settings().unwrap(), go: AtomicBool::new(false), seen: Mutex::default() };
    r.sign_in(99_999_999_999_999);
    r.codex_sign_in(NEW);
    r
}

fn nothing_is_sent_before_a_yes(r: &Room) {
    r.mode("good", "good");
    // Choices saved by an older version hold no answer.
    fs::create_dir_all(r.home.join("state")).unwrap();
    fs::write(r.home.join("state/choices.json"), r#"{"assistant":{"approve":true}}"#).unwrap();
    for (answer, why) in [(None, "may not send anything yet"), (Some(false), "is switched off")] {
        // What the caller holds does not count, only what was saved.
        if answer.is_some() {
            assistant::save_settings(&Settings { allowed: answer, ..r.settings.clone() }).unwrap();
        }
        assert_eq!(assistant::settings().unwrap().allowed, answer);
        assert!(r.look(&r.items).is_empty() && r.seen.lock().unwrap().is_empty());
        assert!(assistant::chat(&r.settings, &r.items, &BTreeMap::new(), &[], "?", &r.go).unwrap_err().contains(why));
        assert!(assistant::try_out(&r.settings.first, &r.go).unwrap_err().contains(why));
    }
    assert!(!r.home.join("searched").exists() && r.renewals(".claude") + r.renewals(".codex") == 0);
    assert_eq!(fs::read_dir(r.home.join("run")).unwrap().count(), 0);
    assistant::save_settings(&Settings { allowed: Some(true), ..r.settings.clone() }).unwrap();
}

fn the_first_choice_answers(r: &Room) {
    // The first choice answers, only about what it was asked, and only collected addresses stay.
    r.mode("good", "good");
    let got = r.look(&r.items);
    assert_eq!(got.keys().collect::<Vec<_>>(), ["flatpak:org.x//stable", "flatpak:org.y//stable"], "{}", r.trouble());
    let o = &got["flatpak:org.x//stable"];
    assert_eq!((o.verdict, o.reason.as_str(), o.links.as_slice(), o.by.as_str()), (Verdict::Fine, "claude says ok", &["https://found.example/1".to_owned()][..], "Claude Code, opus"));
    assert!(matches!(r.seen.lock().unwrap().last(), Some(Look::Finished { asked: 2, answered: 2, tokens: 7 })));
    assert!(r.seen.lock().unwrap().iter().any(|l| matches!(l, Look::Reading { .. })));
    let searched = fs::read_to_string(r.home.join("searched")).unwrap();
    assert!(!searched.contains("hidden") && !searched.contains(r.home.to_str().unwrap()));
}

fn nothing_is_asked_twice(r: &Room) {
    // The same update is not asked about twice, a changed one is.
    assert_eq!((r.look(&r.items).len(), r.asked()), (2, 0));
    let mut newer = r.items[0].clone();
    newer.target.as_mut().unwrap().version = "1.0.2".into();
    assert_eq!(assistant::opinions(&[newer.clone(), r.items[1].clone()]).len(), 1);
    assert_eq!((r.look(&[newer]).len(), r.asked()), (1, 1));
    // The same first and second choice is asked once.
    r.mode("fail", "fail");
    r.forget();
    let same = Settings { second: Some(r.settings.first.clone()), ..r.settings.clone() };
    let asked = Mutex::new(0);
    assert!(assistant::look(&r.items, &same, &r.go, &|l| if matches!(l, Look::Asking { .. }) { *asked.lock().unwrap() += 1 }).is_empty());
    assert_eq!(asked.into_inner().unwrap(), 1);
}

fn two_looks_at_once_ask_once(r: &Room) {
    r.forget();
    r.mode("slow", "fail");
    let seen = Mutex::new(vec![]);
    let look = || assistant::look(&r.items, &r.settings, &r.go, &|l| seen.lock().unwrap().push(l)).len();
    let both = std::thread::scope(|s| [s.spawn(look), s.spawn(look)].map(|t| t.join().unwrap()));
    let seen = seen.into_inner().unwrap();
    let count = |what: fn(&Look) -> bool| seen.iter().filter(|l| what(l)).count();
    assert_eq!((both, count(|l| matches!(l, Look::Asking { .. }))), ([2, 2], 1), "{seen:?}");
    assert_eq!(count(|l| matches!(l, Look::Trouble { text, .. } if text.contains("waits for it"))), 1);
    // Stop also works while waiting.
    r.forget();
    let other = fs::File::create(r.home.join("state/assistant/lock")).unwrap();
    other.lock().unwrap();
    let start = Instant::now();
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            r.go.store(true, Ordering::Relaxed);
        });
        assert_eq!((r.look(&r.items).len(), r.asked()), (0, 0));
    });
    assert!(start.elapsed() < Duration::from_secs(5));
    r.go.store(false, Ordering::Relaxed);
}

fn a_sign_in_that_ends_is_renewed_first(r: &Room) {
    r.forget();
    r.sign_in(1);
    r.mode("good", "fail");
    let got = r.look(&r.items);
    assert_eq!(got["flatpak:org.x//stable"].reason, "claude says ok", "{}", r.trouble());
    // Claude Code itself changed the real file and kept the rest of it.
    let keys = fs::read_to_string(r.home.join(".claude/.credentials.json")).unwrap();
    assert!(keys.contains(r#""expiresAt":99999999999999}"#) && keys.contains("mcpOAuth"), "{keys}");
    r.forget();
    r.sign_in(1);
    r.mode("fail", "good");
    assert_eq!(r.look(&r.items)["flatpak:org.x//stable"].reason, "codex says ok");
    assert!(r.trouble().contains("Claude Code could not answer: Please sign in"), "{}", r.trouble());
    r.renewals(".claude");
    // Three questions in one check. A renewal that failed is tried once, and nothing is asked with a sign-in that ended.
    let mut items = vec![r.items[0].clone(), update("aur", "a"), update("aur", "b")];
    items[1..].iter_mut().for_each(|i| drop(i.meta.insert(CHANGED_FILES.into(), "+pkgver=2".into())));
    r.forget();
    r.mode("fail", "good");
    assert_eq!((r.look(&items).len(), r.renewals(".claude")), (3, 1), "{}", r.trouble());
    // Claude Code did not find it necessary yet: a sign-in that still counts is used.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    r.forget();
    r.sign_in(now + 120_000);
    r.mode("good", "fail");
    let got = r.look(&items);
    assert_eq!((got.len(), r.renewals(".claude")), (3, 1), "{}", r.trouble());
    assert!(got.values().all(|o| o.reason == "claude says ok"));
    // With more time left than Claude Code itself waits for, nothing extra is asked.
    r.forget();
    r.sign_in(now + 400_000);
    assert_eq!((r.look(&items).len(), r.renewals(".claude")), (3, 0));
    r.sign_in(99_999_999_999_999);
    // The same for Codex, which says the end inside its sign-in.
    r.forget();
    r.codex_sign_in(OLD);
    r.mode("fail", "good");
    let got = r.look(&items);
    assert_eq!((got.len(), r.renewals(".codex")), (3, 1), "{}", r.trouble());
    assert!(got.values().all(|o| o.reason == "codex says ok"));
    let keys = fs::read_to_string(r.home.join(".codex/auth.json")).unwrap();
    assert!(keys.contains(NEW) && keys.contains("planted"), "{keys}");
}

fn two_at_once_renew_once(r: &Room) {
    r.forget();
    r.sign_in(1);
    r.mode("slow", "fail");
    std::thread::scope(|s| {
        let talk = s.spawn(|| assistant::chat(&r.settings, &r.items, &BTreeMap::new(), &[], "?", &r.go));
        assert_eq!(r.look(&r.items).len(), 2, "{}", r.trouble());
        assert_eq!(talk.join().unwrap(), Ok("talkok".into()));
    });
    assert_eq!(r.renewals(".claude"), 1);
    // Stop also works while another window renews.
    r.sign_in(1);
    let other = fs::File::create(r.home.join("state/assistant/renewal-lock")).unwrap();
    other.lock().unwrap();
    let start = Instant::now();
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            r.go.store(true, Ordering::Relaxed);
        });
        assert_eq!(assistant::try_out(&r.settings.first, &r.go), Err("You stopped it.".into()));
    });
    assert!(start.elapsed() >= Duration::from_millis(300) && start.elapsed() < Duration::from_secs(5));
    assert_eq!(r.renewals(".claude"), 0);
    r.go.store(false, Ordering::Relaxed);
    r.sign_in(99_999_999_999_999);
}

fn what_cannot_be_closed_off_is_not_asked(r: &Room) {
    r.forget();
    r.mode("good", "changed");
    let run = std::env::var_os("XDG_RUNTIME_DIR").unwrap();
    // Safety: nothing else runs at this moment.
    unsafe { std::env::remove_var("XDG_RUNTIME_DIR") };
    assert!(r.look(&r.items).is_empty() && r.trouble().contains("no private place in memory"), "{}", r.trouble());
    unsafe { std::env::set_var("XDG_RUNTIME_DIR", run) };
    r.mode("fail", "changed");
    assert!(r.look(&r.items).is_empty() && r.trouble().contains("This version of Codex could not be closed off"), "{}", r.trouble());
}

fn the_second_choice_steps_in(r: &Room) {
    r.forget();
    // The first fails: the second answers. Neither: nothing.
    r.mode("fail", "good");
    let got = r.look(&r.items);
    assert_eq!(got["flatpak:org.x//stable"].reason, "codex says ok");
    assert!(r.trouble().contains("Claude Code could not answer: Please sign in"), "{}", r.trouble());
    // One that says stop and fine in the same entry has said nothing.
    r.forget();
    r.mode("twice", "good");
    let got = r.look(&r.items);
    assert_eq!((got["flatpak:org.x//stable"].reason.as_str(), r.asked()), ("codex says ok", 2), "{}", r.trouble());
    assert!(r.trouble().contains("Claude Code gave no usable answer for 2 of 2 updates."), "{}", r.trouble());
    r.forget();
    r.mode("fail", "fail");
    assert!(r.look(&r.items).is_empty());
    assert!(r.trouble().contains("Codex could not answer: Please sign in"), "{}", r.trouble());
    assert!(matches!(r.seen.lock().unwrap().last(), Some(Look::Finished { asked: 2, answered: 0, .. })));
}

fn floods_and_hangs_are_ended(r: &Room) {
    // One floods, one hangs.
    unsafe { std::env::set_var("UPDATE_ALL_ANSWER_SECONDS", "2") };
    r.mode("flood", "hang");
    assert!(r.look(&r.items).is_empty());
    assert!(r.trouble().contains("Claude Code said far too much") && r.trouble().contains("Codex took too long"), "{}", r.trouble());
    assert_eq!(running(&r.sleep), 0);
    unsafe { std::env::remove_var("UPDATE_ALL_ANSWER_SECONDS") };
}

fn stopping_leaves_nothing_running(r: &Room) {
    // Stopped in the middle.
    r.mode("hang", "hang");
    let start = Instant::now();
    std::thread::scope(|s| {
        s.spawn(|| {
            while running(&r.sleep) == 0 && start.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(running(&r.sleep) > 0);
            r.go.store(true, Ordering::Relaxed);
        });
        assert!(r.look(&r.items).is_empty());
    });
    assert!(start.elapsed() < Duration::from_secs(20));
    assert_eq!(running(&r.sleep), 0);
    r.go.store(false, Ordering::Relaxed);
}

fn prying_gets_nowhere(r: &Room) {
    // A tool that pries gets nowhere, and what it writes is gone. Without the lock the same tool gets everything.
    r.mode("nosy", "nosy");
    program(&r.home.join("bin/sudo"), "#!/bin/sh\n");
    // One folder of a process that ended, one of a process that lives.
    let (left, alive) = (r.home.join("run/update-all-ask-4294967295-a"), r.home.join("run/update-all-ask-1-a"));
    [&left, &alive].iter().for_each(|d| fs::create_dir(d).unwrap());
    fs::write(r.home.join("asked"), "Give exactly one answer for each of these ids: a\n").unwrap();
    for (key, place) in [("claude", ".local/bin/claude"), ("codex", ".local/bin/codex")] {
        let open = Command::new(r.home.join(place)).arg("--json-schema").stdin(fs::File::open(r.home.join("asked")).unwrap()).output().unwrap();
        let said = String::from_utf8_lossy(&open.stdout).into_owned();
        assert!(said.contains("got: read list environment state sudo") && SECRETS.iter().all(|s| said.contains(s)), "{key}: {said}");
        fs::write(r.home.join("private.txt"), "secret").unwrap();
        fs::remove_file(r.home.join("Documents/new")).unwrap();
        FOLDERS.iter().for_each(|f| fs::remove_file(r.home.join(f).join("left-here")).unwrap());
    }
    // Closed off, each only has its own key, and nothing it writes reaches a real folder: a question with outside text is never asked in one.
    let sqlite = Command::new("sqlite3").arg(r.home.join(".omp/agent/agent.db")).arg("CREATE TABLE auth_credentials (provider TEXT)").status().unwrap();
    assert!(sqlite.success());
    program(&r.home.join("bin/xdg-dbus-proxy"), "#!/bin/sh\n: > \"$2\"\nexec sleep 60\n");
    unsafe { std::env::set_var("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nowhere") };
    let own = [("codex", " .codex/auth.json"), ("opencode", " .local/share/opencode/auth.json"), ("pi", " .pi/agent/auth.json"), ("omp", ""), ("agy", ""), ("claude", " .claude/.credentials.json")];
    for (tool, own) in own {
        let choices = Settings { first: Choice { tool: tool.into(), model: "openrouter/x".into(), effort: String::new() }, second: None, approve: true, allowed: Some(true) };
        let said = assistant::chat(&choices, &r.items, &BTreeMap::new(), &[], "?", &r.go);
        assert_eq!(said, Ok(format!("talkgot:{own}.")), "{tool}");
        for f in FOLDERS {
            assert!(!r.home.join(f).join("left-here").exists(), "{tool} wrote into the real {f}");
        }
    }
    r.forget();
    let got = r.look(&r.items);
    assert_eq!(got["flatpak:org.x//stable"].reason, "got: .claude/.credentials.json.");
    for p in [".opencode/bin/opencode", ".pi/agent/bin/pi", ".local/bin/omp", ".local/bin/agy"] {
        fs::remove_file(r.home.join(p)).unwrap();
    }
    assert_eq!(fs::read_to_string(r.home.join("private.txt")).unwrap(), "secret");
    assert_eq!(fs::read_dir(r.home.join("Documents")).unwrap().count(), 0);
    assert!(!Path::new("/etc/new").exists() && !Path::new("/usr/new").exists());
    assert!(SECRETS.iter().all(|s| fs::read_to_string(r.home.join(s)).unwrap().contains("planted")));
    // Nothing of any question is left behind.
    assert_eq!(fs::read_dir(r.home.join("run")).unwrap().flatten().map(|e| e.path()).collect::<Vec<_>>(), [alive]);
}

fn it_talks(r: &Room) {
    let got = assistant::opinions(&r.items);
    // Talk, and the tiny question.
    r.mode("talks", "fail");
    let talk = [Said { by_owner: true, text: "Hello".into() }];
    assert_eq!(assistant::chat(&r.settings, &r.items, &got, &talk, "Is it safe?", &r.go).unwrap(), "talk opinion notes talk");
    assert!(assistant::try_out(&r.settings.first, &r.go).is_ok());
    r.mode("fail", "fail");
    assert_eq!(assistant::try_out(&r.settings.first, &r.go).unwrap_err(), "Claude Code could not answer: Please sign in");
    let unknown = Choice { tool: "nobody".into(), model: "x".into(), effort: String::new() };
    assert_eq!(assistant::try_out(&unknown, &r.go).unwrap_err(), "nobody is not installed.");
}

fn lists_and_settings_are_kept(r: &Room) {
    // Lists: both tools, then the last good one stays when reading fails.
    r.mode("good", "good");
    let lists = assistant::lists(true, &|_| {});
    assert_eq!(lists.iter().map(|l| (l.tool.as_str(), l.models.len(), l.problem.is_none())).collect::<Vec<_>>(), [("claude", 1, true), ("codex", 1, true)]);
    r.mode("broken", "broken");
    let again = assistant::lists(true, &|_| {});
    assert_eq!((&again[0].models, &again[1].models), (&lists[0].models, &lists[1].models));
    assert!(again[1].problem.is_some());
    assert!(again[0].problem.as_ref().is_some_and(|p| p.contains("not signed in")));
    assert_eq!(assistant::lists(false, &|_| {}), again);
    assert_eq!(running(&r.sleep), 0);

    // Settings are kept.
    let other = Settings { second: None, approve: false, ..r.settings.clone() };
    assistant::save_settings(&other).unwrap();
    assert_eq!(assistant::settings().unwrap(), other);
}
