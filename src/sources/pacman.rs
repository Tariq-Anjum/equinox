//! The Arch/CachyOS system (always a full upgrade, never single packages).
use super::*;
use crate::admin;
use crate::util::*;
use std::collections::BTreeSet;
use std::path::Path;

const NEWS: &str = "https://archlinux.org/feeds/news/";
const LOCK: &str = "/var/lib/pacman/db.lck";
const LOG: &str = "/var/log/pacman.log";
/// Room for a new kernel and its start-up image next to the old ones.
const BOOT_ROOM: u64 = 500_000_000;

pub fn scan_system(_: &Ctx) -> Result<Vec<Item>> {
    let mut item = new_item("system", "pacman", "CachyOS system");
    item.stage = Stage::System;
    item.actions = vec![Action::Update];
    let snapshots = ["/etc/snapper/configs/root", "/usr/share/libalpm/hooks/05-snap-pac-pre.hook"].iter().all(|p| std::path::Path::new(p).exists());
    item.undo = if snapshots {
        "A snapshot is taken first, and this app checks that it was. To go back, pick it in the start menu when the computer boots. \
         Your home folder is not part of snapshots."
    } else {
        "No automatic snapshots were found on this computer, so this cannot be undone."
    }
    .into();
    let installed = run_ok(&[PACMAN, "-Qq"], 20)?;
    item.installed = Some(format!("{} packages", installed.lines().count()));
    let count = pending(&mut item, &installed)?;

    let last = std::fs::read_to_string(LOG)
        .unwrap_or_default()
        .lines()
        .rfind(|l| l.contains("starting full system upgrade"))
        .and_then(|l| parse_time(l.trim_start_matches('[')));
    if count > 0 {
        item.status = Status::Available;
        item.advice = Advice::Update;
        item.target = Some(Candidate { version: format!("{count} updates"), channel: Channel::Stable, published: None });
        let key_parts: Vec<&str> = item.details.iter().filter_map(|l| l.split(' ').next())
            .filter(|n| ["linux-cachyos", "linux-cachyos-lts", "systemd", "glibc", "mesa", "hyprland", "limine", "mkinitcpio"].contains(n))
            .collect();
        if !key_parts.is_empty() {
            item.risk = Risk::Careful;
            item.reasons.push(format!("Core parts change ({}). Restart once this app says it is done.", key_parts.join(", ")));
        }
        if let Ok(found) = holes::of_system(&item.details) {
            item.meta.insert(HOLES.into(), found.join("\n"));
            item.reasons.extend(policy::closes(&item, ""));
        }
    }
    heed_news(&mut item, arch_news(), last.unwrap_or(0));
    let free = free_bytes("/");
    if free < 8_000_000_000 {
        item.risk = Risk::Danger;
        item.advice = Advice::FixFirst;
        item.reasons.push(format!("Only {} is free on the main disk. Clear some space first.", human(free)));
    }
    let boot = free_bytes("/boot");
    if boot < BOOT_ROOM {
        item.risk = Risk::Danger;
        item.advice = Advice::FixFirst;
        item.actions.clear();
        item.reasons.push(format!("Only {} is free where the start-up files go. A half-written update could stop the computer from starting.", human(boot)));
    }
    if !snapshots && count > 0 {
        item.risk = Risk::Danger;
        item.advice = Advice::FixFirst;
        item.reasons.push("Automatic snapshots are not set up, so there is no way back.".into());
    }
    if let Ok(lock) = std::fs::metadata(LOCK) {
        item.advice = Advice::FixFirst;
        item.reasons.push(lock_reason(lock.modified().ok(), started()).into());
    }
    let left: Vec<String> = run(&["pacdiff", "-o"], 20).map(|r| r.out.lines().map(str::to_owned).collect()).unwrap_or_default();
    if !left.is_empty() {
        item.reasons.push(format!("{} settings files have a new version to look at one day. Nothing is broken.", left.len()));
        item.details.extend(left.iter().map(|f| format!("New settings file: {f}")));
    }
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    if !std::path::Path::new("/usr/lib/modules").join(kernel.trim()).exists() {
        item.reasons.push("Restart the computer to finish the last update.".into());
    }
    Ok(vec![item])
}

/// The Arch news. Asked for at most once an hour, because the site refuses those who ask more often.
pub(crate) fn arch_news() -> Result<String> {
    kept_news(&crate::engine::state_dir().join("arch-news.xml"), &|| get(NEWS))
}

/// Only a page with news is saved or used.
fn kept_news(copy: &Path, fetch: &dyn Fn() -> Result<String>) -> Result<String> {
    let age = std::fs::metadata(copy).ok().and_then(|m| m.modified().ok()?.elapsed().ok());
    if let (Some(_), Ok(feed)) = (age.filter(|a| a.as_secs() < 3600), std::fs::read_to_string(copy).map_err(|e| e.to_string()).and_then(readable)) {
        return Ok(feed);
    }
    let feed = fetch().and_then(readable)?;
    write_atomic(copy, &feed)?;
    Ok(feed)
}

/// The site always has news, so a page without any is something else.
fn readable(feed: String) -> Result<String> {
    if entries(&feed).is_empty() { Err("The page did not hold any news.".into()) } else { Ok(feed) }
}

/// Without the news or the exact list the app does not recommend the update, and so it never runs without a tick.
fn heed_news(item: &mut Item, feed: Result<String>, since: i64) {
    let waits = item.status == Status::Available;
    if waits && (feed.is_err() || !item.meta.contains_key("list")) {
        item.advice = Advice::YourCall;
    }
    match feed {
        Ok(feed) => {
            for (title, link) in manual_news(&feed, since) {
                item.risk = Risk::Danger;
                item.advice = if waits { Advice::FixFirst } else { Advice::Nothing };
                item.reasons.push(format!("Read this first: {title}"));
                item.notes_url = Some(link);
            }
        }
        Err(e) => item.reasons.push(format!("The Arch news could not be checked. {e}")),
    }
}

/// Fills in what the next upgrade would change and returns how much that is. Uses its own copy of the package lists: another
/// update tool working on a shared one makes the check fail.
fn pending(item: &mut Item, installed: &str) -> Result<usize> {
    let state = crate::engine::state_dir();
    let (copy, turn) = (state.join("package-lists"), state.join("package-lists.lock"));
    let db = copy.display().to_string();
    // Two checks at once would spoil each other's copy, so the second waits.
    let turn = std::fs::create_dir_all(&state).and_then(|()| std::fs::File::create(turn)).map_err(|e| e.to_string())?;
    turn.lock().map_err(|e| e.to_string())?;
    // checkupdates: 0 = updates, 2 = none, anything else = failure. It starts other programs by their short names.
    let ask = || run(&["/usr/bin/env", "PATH=/usr/bin", &format!("CHECKUPDATES_DB={db}"), "/usr/bin/checkupdates"], 90).ok().filter(|r| matches!(r.code, 0 | 2));
    let updates = ask().or_else(|| {
        // A check that was cut off leaves its mark in the copy.
        drop(std::fs::remove_file(copy.join("db.lck")));
        ask()
    });
    item.details = updates.ok_or("The system update list could not be downloaded.")?.out.lines().map(str::to_owned).collect();
    let list = match run_ok(&[PACMAN, "-Sup", "--dbpath", &db, "--print-format", "%r/%n %v"], 60) {
        Ok(list) => list,
        Err(e) => {
            item.reasons.push(format!("The system could not work out the whole update by itself ({e}). It will not go ahead without you."));
            return Ok(item.details.len());
        }
    };
    let names: Vec<&str> = list.lines().filter_map(|l| admin::without_store(l).split(' ').next()).collect();
    if names.is_empty() {
        if !item.details.is_empty() {
            item.reasons.push("The system could not work out the whole update by itself. It will not go ahead without you.".into());
        }
        return Ok(item.details.len());
    }
    let info = run_ok(&[&[PACMAN, "-Si", "--dbpath", &db, "--"], &names[..]].concat(), 60)?;
    // Without an answer it is not announced, and then pacman's question about it is answered with no.
    let replaces = replacements(&info, installed, &|condition| run(&[PACMAN, "-T", "--", condition], 20).is_ok_and(|r| r.code == 0));
    item.reasons.extend(replaces.iter().map(|(old, new)| format!("{old} is replaced by {new}.")));
    let installed: BTreeSet<&str> = installed.lines().collect();
    item.details.extend(list.lines().map(admin::without_store).filter(|l| l.split(' ').next().is_some_and(|n| !installed.contains(n))).map(|l| format!("New: {l}")));
    item.meta.insert("list".into(), list.trim_end().into());
    item.meta.insert("replaces".into(), replaces.iter().map(|(old, new)| format!("{old} {new}")).collect::<Vec<_>>().join("\n"));
    Ok(names.len())
}

/// (installed package, what takes its place) from the answer of `pacman -Si`. `holds` says whether a condition like `old<2` fits what is installed.
fn replacements(info: &str, installed: &str, holds: &dyn Fn(&str) -> bool) -> Vec<(String, String)> {
    let installed: BTreeSet<&str> = installed.lines().collect();
    let (mut name, mut found) = ("", BTreeSet::new());
    for (key, value) in info.lines().filter_map(|l| l.split_once(" : ")) {
        match key.trim_end() {
            "Name" => name = value.trim(),
            "Replaces" => {
                let split = |r| (r, str::split(r, ['<', '>', '=']).next().unwrap_or(r));
                let fits = |(whole, old): &(&str, &str)| installed.contains(old) && *old != name && (whole == old || holds(whole));
                found.extend(value.split_whitespace().map(split).filter(fits).map(|(_, old)| (old.to_owned(), name.to_owned())));
            }
            _ => {}
        }
    }
    found.into_iter().collect()
}

/// When the computer was started, from `/proc/stat`.
fn booted(stat: &str) -> Option<std::time::SystemTime> {
    let seconds = stat.lines().find_map(|l| l.strip_prefix("btime "))?.trim().parse().ok()?;
    Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
}

fn started() -> Option<std::time::SystemTime> {
    booted(&std::fs::read_to_string("/proc/stat").ok()?)
}

/// Only a lock from before this start of the computer can be left over: a running program made its own since then.
fn is_old(lock: Option<std::time::SystemTime>, boot: Option<std::time::SystemTime>) -> bool {
    matches!((lock, boot), (Some(l), Some(b)) if l < b)
}

/// `fuser` ends with 1 both for "nobody has it open" and for its own failures, but it reports those.
fn nobody_holds(code: Option<i32>, said: &[u8]) -> bool {
    code == Some(1) && said.is_empty()
}

/// Interactive, inside a terminal: removes a lock that is left over for certain. In any doubt it stays.
pub fn clear_lock() -> Result<()> {
    use std::process::Command;
    let lock = match std::fs::metadata(LOCK) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err("There is no mark to clear.".into()),
        m => m.map_err(|e| e.to_string())?,
    };
    if !is_old(lock.modified().ok(), started()) {
        return Err("Another program is changing system packages right now, so the mark stays.".into());
    }
    println!("Your password is needed to clear the mark.");
    let sudo = |args: &[&str]| Command::new("sudo").args(args).status().is_ok_and(|s| s.success());
    // Asked for first, so that nothing but the answer is read below.
    if !sudo(&["-v"]) {
        return Err("Nothing was changed.".into());
    }
    let r = Command::new("sudo").args(["fuser", LOCK]).output().map_err(|e| e.to_string())?;
    if !nobody_holds(r.status.code(), &[r.stdout, r.stderr].concat()) {
        return Err("It is not certain that no program uses the mark, so it stays.".into());
    }
    if !sudo(&["rm", LOCK]) {
        return Err("The mark could not be cleared.".into());
    }
    println!("Cleared. Check for updates again.");
    Ok(())
}

/// Snapshots are taken while pacman holds its lock, so going back to one brings an old lock along.
fn lock_reason(lock: Option<std::time::SystemTime>, boot: Option<std::time::SystemTime>) -> &'static str {
    if is_old(lock, boot) {
        "A mark from an earlier, unfinished change blocks every system update. This is normal after going back to a snapshot. \
         To clear it, type in a terminal: update-all clear-lock"
    } else {
        "Another program is changing system packages right now."
    }
}

/// News since the last upgrade whose title asks for work by hand.
fn manual_news(feed: &str, since: i64) -> Vec<(String, String)> {
    let asks = |title: &str| title.to_lowercase().contains("manual intervention");
    entries(feed).into_iter().filter(|(title, _, when)| *when > since && asks(title)).map(|(title, link, _)| (title, link)).collect()
}

/// (title, address, date) of every entry that has a readable title and a date.
fn entries(feed: &str) -> Vec<(String, String, i64)> {
    let tag = |s: &str, t: &str| -> Option<String> {
        let start = s.find(&format!("<{t}>"))? + t.len() + 2;
        Some(s[start..start + s[start..].find("</")?].replace("&gt;", ">").replace("&lt;", "<").replace("&amp;", "&"))
    };
    feed.split("<item>")
        .skip(1)
        .filter_map(|i| Some((tag(i, "title").filter(|t| t.contains(char::is_alphanumeric))?, tag(i, "link").unwrap_or(NEWS.into()), rfc822(&tag(i, "pubDate")?)?)))
        .collect()
}

pub(crate) fn rfc822(s: &str) -> Option<i64> {
    let p: Vec<&str> = s.split_whitespace().collect();
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let m = months.iter().position(|m| p.get(2) == Some(m))? + 1;
    parse_time(&format!("{}-{m:02}-{:0>2}T{}", p.get(3)?, p.get(1)?, p.get(4)?))
}

pub fn free_bytes(path: &str) -> u64 {
    run_ok(&["df", "-B1", "--output=avail", path], 10)
        .ok()
        .and_then(|o| o.lines().last()?.trim().parse().ok())
        .unwrap_or(u64::MAX)
}

pub fn plan_system(item: &Item, action: Action) -> Result<Plan> {
    let lines = |k: &str| item.meta.get(k).into_iter().flat_map(|t| t.lines()).map(str::to_owned);
    let replaces = lines("replaces").filter_map(|l| l.split_once(' ').map(|(old, new)| (old.to_owned(), new.to_owned()))).collect();
    let steps = vec![Step::Admin(Admin::Upgrade { list: lines("list").collect(), replaces })];
    let mut p = new_plan(item, action, item.target.as_ref().map(|t| t.version.clone()), steps);
    p.busy.clear();
    let me = std::env::current_exe().map_err(|e| e.to_string())?.display().to_string();
    // Everything the log gains from here on has to prove itself.
    let start = std::fs::metadata(LOG).map_or(0, |m| m.len());
    p.check = Some(Check { argv: vec![me, "check-system".into(), start.to_string()], ..Check::default() });
    Ok(p)
}

/// Reads the system log to prove that every upgrade since `start` (a length of the log) finished, has its snapshot and wrote its start-up files.
pub fn check_system(start: &str) -> Result<()> {
    let log = std::fs::read(LOG).map_err(|_| "The system log could not be read, so the update could not be confirmed.")?;
    let log = log.get(start.parse::<usize>().map_err(|_| "Bad place in the system log.")?..).ok_or("The system log was replaced, so the update could not be confirmed.")?;
    let new = String::from_utf8_lossy(log);
    let (kernels, hook) = (kernels(Path::new("/usr/lib/modules"))?, rebuild_hook()?);
    // A practice computer has neither; one without the other means something is wrong.
    let rebuilders = if kernels.is_empty() && hook.is_none() { vec![] } else { rebuilders(&new, &hook.unwrap_or_default())? };
    if kernels.is_empty() && !rebuilders.is_empty() {
        return Err(UNSURE.into());
    }
    upgrades(&new, &kernels, &rebuilders)
}

const UNSURE: &str = "It could not be checked whether the start-up files are complete. Do not restart the computer yet. Ask your assistant to look at it.";

/// The start-up tool's own list of files that make it rebuild. `None` when it is not installed.
fn rebuild_hook() -> Result<Option<String>> {
    for dir in ["/etc/pacman.d/hooks", "/usr/share/libalpm/hooks"] {
        match std::fs::read_to_string(format!("{dir}/90-mkinitcpio-install.hook")) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            r => return r.map(Some).map_err(|_| UNSURE.into()),
        }
    }
    Ok(None)
}

/// Names of the kernels on this computer. The start-up tool asks pacman for them and silently skips what pacman does not know, so this looks itself.
fn kernels(modules: &Path) -> Result<Vec<String>> {
    let read = || -> std::io::Result<Vec<String>> {
        let mut found = vec![];
        for entry in std::fs::read_dir(modules)? {
            let dir = entry?.path();
            let mut is_kernel = false;
            for f in ["pkgbase", "vmlinuz", "modules.builtin"] {
                is_kernel |= dir.join(f).try_exists()?;
            }
            if is_kernel {
                found.push(std::fs::read_to_string(dir.join("pkgbase"))?.trim().to_owned());
            }
        }
        Ok(found)
    };
    match read() {
        Err(_) if !modules.try_exists().unwrap_or(true) => Ok(vec![]),
        r => r.map_err(|_| UNSURE.into()),
    }
}

/// Changed packages with files that make the start-up tool rebuild the images of all kernels, according to its list `hook`.
fn rebuilders(log: &str, hook: &str) -> Result<Vec<String>> {
    // A new kernel itself only needs its own image.
    let wanted: Vec<&str> = hook.lines().filter_map(|l| l.trim().strip_prefix("Target = ")).filter(|t| t.contains('/') && !t.ends_with("/modules.builtin")).collect();
    let mut packages = BTreeSet::new();
    for line in log.lines() {
        if let Some(p) = changed(line) {
            packages.insert(p);
        } else if let Some(p) = removed(line) {
            // What went away again has no list of files any more.
            packages.remove(p);
        }
    }
    let mut argv = vec![PACMAN, "-Ql", "--"];
    argv.extend(&packages);
    if argv.len() == 3 {
        return Ok(vec![]);
    }
    // pacman can leave a package out, say so, and still end well.
    let answer = run(&argv, 60).map_err(|_| UNSURE)?;
    if wanted.is_empty() || answer.code != 0 || !answer.err.trim().is_empty() {
        return Err(UNSURE.into());
    }
    let files = answer.out;
    let mut found: Vec<String> = files.lines().filter_map(|l| l.split_once(" /")).filter(|(_, f)| wanted.iter().any(|w| matches(w, f))).map(|(p, _)| p.to_owned()).collect();
    found.dedup();
    Ok(found)
}

/// The package of a line such as `[ALPM] upgraded systemd (1 -> 2)`.
fn changed(line: &str) -> Option<&str> {
    let mut words = line.split_once("[ALPM] ")?.1.split(' ');
    ["upgraded", "installed", "reinstalled", "downgraded"].contains(&words.next()?).then(|| words.next())?
}

fn removed(line: &str) -> Option<&str> {
    line.split_once("[ALPM] removed ")?.1.split(' ').next()
}

/// Packages known to cause a rebuild for all kernels, whatever pacman says about their files, also when they are removed.
fn always_rebuilds(package: &str) -> bool {
    package.ends_with("-dkms")
        || package.starts_with("linux-firmware") && !["linux-firmware", "linux-firmware-whence"].contains(&package) // no firmware in these two
        || ["sof-firmware", "alsa-firmware", "dmraid", "ostree", "systemd", "mkinitcpio", "mkinitcpio-busybox", "limine-mkinitcpio-hook", "cryptsetup", "lvm2", "plymouth", "btrfs-progs", "amd-ucode", "intel-ucode", "wireless-regdb"].contains(&package)
}

/// `*` stands for anything, also for `/`, as in pacman's own hooks.
fn matches(pattern: &str, file: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == file,
        Some((start, rest)) => file.strip_prefix(start).is_some_and(|f| f.char_indices().map(|(i, _)| i).chain([f.len()]).any(|i| matches(rest, &f[i..]))),
    }
}

fn upgrades(new: &str, kernels: &[String], rebuilders: &[String]) -> Result<()> {
    let mut upgrades = new.split("starting full system upgrade").skip(1).peekable();
    upgrades.peek().ok_or("The system log shows no update.")?;
    upgrades.try_for_each(|log| upgrade(log, kernels, rebuilders))
}

/// `log` begins right after "starting full system upgrade".
fn upgrade(log: &str, kernels: &[String], rebuilders: &[String]) -> Result<()> {
    // Whatever pacman was started for later proves nothing about this update.
    let part = log.split("[PACMAN] Running '").next().unwrap_or("");
    let has = |s: &str| part.contains(s);
    let packages: Vec<&str> = part.lines().filter_map(|l| changed(l).or_else(|| removed(l))).collect();
    if packages.is_empty() && !has("[ALPM] transaction ") {
        return Ok(()); // there was nothing to install
    }
    let warn = "Do not restart the computer yet. Ask your assistant to look at it.";
    if !has("transaction started") || !has("transaction completed") || has("transaction failed") || has("transaction interrupted") {
        return Err(format!("The system log says the update did not finish. {warn}"));
    }
    if let Some(l) = part.lines().find(|l| l.contains("ERROR:") || l.contains("command failed to execute correctly")) {
        return Err(format!("The update was installed, but one part reported a problem: {}. {warn}", l.rsplit("] ").next().unwrap_or(l)));
    }
    // Every new kernel needs both of its own files, for example `-> /boot/<id>/linux-cachyos/vmlinuz`.
    let written = |kernel: &str, file: &str| part.lines().any(|l| l.contains("-> /boot/") && l.trim_end().ends_with(&format!("/{kernel}/{file}")));
    let known = ["linux-cachyos", "linux-cachyos-lts"].into_iter().chain(kernels.iter().map(String::as_str));
    let new_kernel = known.filter(|k| ["upgraded", "installed"].iter().any(|v| has(&format!("[ALPM] {v} {k} ")))).any(|k| !(written(k, "vmlinuz") && written(k, "initramfs")));
    // Other updates rebuild the start-up image of the kernels that stay. The start-up tool does not copy an image identical to
    // the one in place, but then it still reports the build and enters it in the start menu; a failed copy ends before that.
    let unproven = part.split("Building initramfs for ").skip(1).any(|build| {
        let kernel = build.split(' ').next().unwrap_or("");
        !(written(kernel, "initramfs") || build.contains("Initcpio image generation successful") && build.lines().any(|l| l.contains("Updated:") && l.trim_end().ends_with("/boot/limine.conf")))
    });
    // Such a rebuild is for every kernel, and a skipped one is not reported.
    let skipped = packages.iter().any(|p| always_rebuilds(p) || rebuilders.iter().any(|r| r == p)) && kernels.iter().any(|k| !has(&format!("Building initramfs for {k} ")));
    if new_kernel || unproven || skipped {
        return Err(format!("The new start-up files could not be confirmed. {warn}"));
    }
    // Only a snapshot from before the change is a way back.
    if snapshot_numbers(part.split("transaction started").next().unwrap_or("")).is_empty() {
        return Err("The update was installed, but no snapshot was taken, so it cannot be undone.".into());
    }
    Ok(())
}

/// Snapshots that pacman itself made, from lines such as `==> root: 258`.
pub fn snapshot_numbers(log: &str) -> Vec<u64> {
    log.lines().filter_map(|l| l.split_once("[ALPM-SCRIPTLET] ==> root: ")?.1.trim().parse().ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn whole(log: &str) -> Result<()> {
        upgrades(log, &strings(&["linux-cachyos", "linux-cachyos-lts"]), &strings(&["systemd"]))
    }

    #[test]
    fn the_log_must_prove_the_upgrade() {
        let good = "[t] [PACMAN] starting full system upgrade\n[t] [ALPM-SCRIPTLET] ==> root: 257\n[t] [ALPM] transaction started\n\
                    [t] [ALPM] upgraded linux-cachyos (1-1 -> 2-1)\n[t] [ALPM] transaction completed\n\
                    [t] [ALPM-SCRIPTLET] Copied: /tmp/x/initramfs -> /boot/a/linux-cachyos/initramfs\n[t] [ALPM-SCRIPTLET] Copied: /usr/lib/vmlinuz -> /boot/a/linux-cachyos/vmlinuz\n\
                    [t] [ALPM-SCRIPTLET] ==> root: 258\n";
        assert_eq!(whole(good), Ok(()));
        assert_eq!(snapshot_numbers(good), [257, 258]);
        assert_eq!(whole("[t] [PACMAN] starting full system upgrade\n"), Ok(()));
        for (cut, why) in [("transaction completed", "did not finish"), ("==> root: 257", "no snapshot"), ("/vmlinuz -> /boot", "start-up files"), ("a/linux-cachyos/initramfs", "start-up files")] {
            assert!(whole(&good.replace(cut, "-")).unwrap_err().contains(why), "{cut}");
        }
        // A rebuild without a new kernel needs its file too, and a later command proves nothing.
        let rebuilt = "[t] [PACMAN] starting full system upgrade\n==> root: 1\n[t] [ALPM-SCRIPTLET] ==> root: 1\n[t] [ALPM] transaction started\n[t] [ALPM] transaction completed\n\
                       [t] [ALPM-SCRIPTLET] Building initramfs for linux-cachyos-lts (6-1)\n[t] [ALPM-SCRIPTLET] Copied: /tmp/x -> /boot/a/linux-cachyos-lts/initramfs\n";
        assert_eq!(whole(rebuilt), Ok(()));
        let not_copied = rebuilt.replace("Copied", "").replace("-> /boot", "");
        assert!(whole(&not_copied).unwrap_err().contains("start-up files"));
        // An image identical to the one in place is not copied again (as on 2026-10-11), but it must be built and entered in the start menu.
        let same = format!("{not_copied}[t] [ALPM-SCRIPTLET] ==> Initcpio image generation successful\n[t] [ALPM-SCRIPTLET] Updated: /boot/limine.conf\n");
        assert_eq!(whole(&same), Ok(()));
        assert!(whole(&same.replace("Updated:", "-")).unwrap_err().contains("start-up files"));
        assert!(whole(&same.replace("generation successful", "-")).unwrap_err().contains("start-up files"));
        assert!(whole(&format!("{same}[t] [ALPM-SCRIPTLET] \u{1b}[1;31mERROR: mkinitcpio failed\n")).unwrap_err().contains("mkinitcpio failed"));
        // The second kernel's success does not speak for the first.
        let second = "[t] [ALPM-SCRIPTLET] Building initramfs for linux-cachyos (7-1)\n[t] [ALPM-SCRIPTLET] ==> Initcpio image generation successful\n[t] [ALPM-SCRIPTLET] Updated: /boot/limine.conf\n";
        assert!(whole(&format!("{not_copied}{second}")).unwrap_err().contains("start-up files"));
        let later = "[t] [PACMAN] Running 'pacman -S x'\n[t] [ALPM] transaction started\n[t] [ALPM] transaction completed\n";
        assert!(whole(&format!("{}{later}", good.replace("transaction completed", "-"))).unwrap_err().contains("did not finish"));
        assert!(whole(&format!("{good}[t] [ALPM-SCRIPTLET] ==> ERROR: no module\n")).unwrap_err().contains("no module"));
    }

    #[test]
    fn every_upgrade_must_prove_itself() {
        let (bad, idle) = ("[t] [PACMAN] starting full system upgrade\n[t] [ALPM] transaction started\n", "[t] [PACMAN] starting full system upgrade\n");
        assert_eq!(whole(idle), Ok(()));
        // A second upgrade that finds nothing to do does not hide the first.
        assert!(whole(&format!("{bad}{idle}")).unwrap_err().contains("did not finish"));
        assert!(whole("").is_err() && check_system("999999999999").is_err());
    }

    #[test]
    fn a_skipped_kernel_is_noticed() {
        let build = |k: &str| format!("[t] [ALPM-SCRIPTLET] Building initramfs for {k} (6-1)\n[t] [ALPM-SCRIPTLET] Copied: /tmp/x -> /boot/a/{k}/initramfs\n");
        let log = |package: &str, builds: &str| format!("[t] [PACMAN] starting full system upgrade\n[t] [ALPM-SCRIPTLET] ==> root: 1\n[t] [ALPM] transaction started\n[t] [ALPM] upgraded {package} (1 -> 2)\n[t] [ALPM] transaction completed\n{builds}");
        let (one, both) = (build("linux-cachyos"), build("linux-cachyos") + &build("linux-cachyos-lts"));
        assert_eq!(whole(&log("systemd", &both)), Ok(()));
        assert!(whole(&log("systemd", &one)).unwrap_err().contains("start-up files"));
        assert!(whole(&log("systemd", "")).unwrap_err().contains("start-up files"));
        assert_eq!(whole(&log("tree", "")), Ok(()));
        // Well-known ones count without their list of files, also when they are removed.
        assert!(whole(&log("virtualbox-host-dkms", &one)).unwrap_err().contains("start-up files"));
        assert!(whole(&log("tree", &one).replace("upgraded tree (1 -> 2)", "removed acpi_call-dkms (1)")).unwrap_err().contains("start-up files"));
        for p in ["sof-firmware", "alsa-firmware", "dmraid", "ostree"] {
            assert!(whole(&log(p, &one)).unwrap_err().contains("start-up files"), "{p}");
        }
        assert_eq!(whole(&log("linux-firmware-whence", "")), Ok(())); // licence text only
        assert!(whole(&log("linux-firmware-intel", &one)).is_err());
        // A change without its beginning is not "nothing to install".
        assert!(whole(&log("tree", "").replace("transaction started", "-")).unwrap_err().contains("did not finish"));
        assert!(whole(&log("tree", "").replace("transaction started", "-").replace("transaction completed", "-")).unwrap_err().contains("did not finish"));
        assert!(matches("usr/lib/initcpio/*", "usr/lib/initcpio/hooks/x") && matches("usr/src/*/dkms.conf", "usr/src/a/b/dkms.conf"));
        assert!(!matches("usr/lib/systemd/systemd", "usr/lib/systemd/systemd-udevd") && !matches("usr/src/*/dkms.conf", "usr/src/a/dkms.conf.d"));
    }

    #[test]
    fn an_old_lock_is_told_from_a_busy_pacman() {
        let at = |s| Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(s));
        assert!(lock_reason(at(1), at(2)).contains("snapshot") && booted("cpu 1 2\nbtime 2\nprocesses 3\n") == at(2) && booted("cpu 1\n").is_none());
        assert!([lock_reason(at(3), at(2)), lock_reason(None, at(2)), lock_reason(at(1), None)].iter().all(|r| r.contains("right now")));
        // Only the clear answer counts: held, failed with a message, and stopped all leave the lock alone.
        assert!(nobody_holds(Some(1), b"") && ![(Some(0), &b"123"[..]), (Some(1), b"Cannot open"), (Some(127), b""), (None, b"")].iter().any(|(c, s)| nobody_holds(*c, s)));
    }

    #[test]
    fn missing_evidence_is_no_success() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let mode = |m| std::fs::set_permissions(dir.path().join("6-lts"), std::fs::Permissions::from_mode(m)).unwrap();
        std::fs::create_dir_all(dir.path().join("6-lts")).unwrap();
        assert_eq!(kernels(dir.path()), Ok(vec![])); // leftovers of a removed kernel
        std::fs::write(dir.path().join("6-lts/pkgbase"), "linux-cachyos-lts\n").unwrap();
        assert_eq!(kernels(dir.path()), Ok(strings(&["linux-cachyos-lts"])));
        mode(0);
        assert!(kernels(dir.path()).is_err());
        mode(0o755);
        assert!(kernels(&dir.path().join("6-lts/pkgbase")).is_err());
        assert_eq!(kernels(&dir.path().join("none")), Ok(vec![]));
        let hook = "Target = usr/lib/systemd/systemd\nTarget = usr/lib/modules/*/modules.builtin\n";
        let up = |p: &str| format!("[t] [ALPM] upgraded {p} (1 -> 2)\n");
        assert_eq!(rebuilders(&up("systemd"), hook), Ok(strings(&["systemd"])));
        assert!(rebuilders(&(up("systemd") + &up("no-such-package")), hook).is_err());
        assert_eq!(rebuilders(&format!("{}{}[t] [ALPM] removed no-such-package (2)\n", up("systemd"), up("no-such-package")), hook), Ok(strings(&["systemd"])));
        let away = "[t] [ALPM] removed systemd (1)\n";
        assert_eq!(rebuilders(&(away.to_owned() + &up("systemd")), hook), Ok(strings(&["systemd"])));
        assert_eq!(rebuilders(&(up("systemd") + away), hook), Ok(vec![]));
        assert!(rebuilders(&up("systemd"), "").is_err());
    }

    #[test]
    fn replacements_are_found_with_and_without_a_condition() {
        let info = "Repository      : extra\nName            : new\nReplaces        : old<2  away<3  new  plain\n\nRepository      : extra\nName            : other\nReplaces        : None\nDescription     : x : y\n";
        let asked = std::cell::RefCell::new(vec![]);
        let found = |holds: bool| {
            replacements(info, "old\nnew\nplain\nbase\n", &|c| {
                asked.borrow_mut().push(c.to_owned());
                holds
            })
        };
        let plain = ("plain".to_owned(), "new".to_owned());
        assert_eq!(found(true), [("old".into(), "new".into()), plain.clone()]);
        assert_eq!(found(false), [plain]);
        assert_eq!(*asked.borrow(), ["old<2", "old<2"]);
    }

    #[test]
    fn without_news_or_list_it_is_the_owners_call() {
        let advice = |list: bool, feed: Result<String>| {
            let mut i = new_item("system", "pacman", "x");
            (i.status, i.advice) = (Status::Available, Advice::Update);
            if list {
                i.meta.insert("list".into(), "a 2-1".into());
            }
            heed_news(&mut i, feed, 0);
            (i.advice, i.reasons.len())
        };
        let manual = "<item><title>x requires manual intervention</title><link>https://a</link><pubDate>Tue, 21 Jul 2026 13:01:46 +0000</pubDate></item>";
        let calm = "<item><title>Leader election</title><link>https://b</link><pubDate>Tue, 08 Dec 2026 15:42:33 +0000</pubDate></item>";
        assert_eq!(advice(true, Ok(calm.into())), (Advice::Update, 0));
        assert_eq!(advice(true, Err("x".into())), (Advice::YourCall, 1));
        assert_eq!(advice(false, Ok(calm.into())), (Advice::YourCall, 0));
        assert_eq!(advice(false, Ok(manual.into())), (Advice::FixFirst, 1));
    }

    #[test]
    fn only_a_page_with_news_is_kept() {
        let d = tempfile::tempdir().unwrap();
        let copy = d.path().join("arch-news.xml");
        let good = "<item><title>Leader election</title><link>https://b</link><pubDate>Tue, 08 Dec 2026 15:42:33 +0000</pubDate></item>";
        let news = |page: std::result::Result<&str, &str>| {
            let asked = std::cell::Cell::new(false);
            let got = kept_news(&copy, &|| {
                asked.set(true);
                page.map(Into::into).map_err(Into::into)
            });
            (got, asked.get())
        };
        // A bad page, or none, is an error and leaves nothing behind.
        let no_headline = ["", " \n ", "-"].map(|t| good.replace("Leader election", t));
        for bad in ["", "<html>Too many requests</html>", "<item><title>x</title><pubDate>soon</pubDate></item>"].into_iter().chain(no_headline.iter().map(String::as_str)) {
            assert_eq!(news(Ok(bad)), (Err("The page did not hold any news.".into()), true), "{bad}");
            assert!(!copy.exists(), "{bad}");
        }
        assert_eq!(news(Err("offline")), (Err("offline".into()), true));
        // A good one is saved and used for an hour.
        assert_eq!(news(Ok(good)), (Ok(good.into()), true));
        assert_eq!(news(Err("offline")), (Ok(good.into()), false));
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3700);
        std::fs::File::options().write(true).open(&copy).unwrap().set_modified(old).unwrap();
        assert_eq!(news(Ok(good)), (Ok(good.into()), true));
        // A bad saved copy is not used, however new it is.
        for bad in ["<html></html>"].into_iter().chain(no_headline.iter().map(String::as_str)) {
            std::fs::write(&copy, bad).unwrap();
            assert_eq!(news(Ok(good)), (Ok(good.into()), true), "{bad}");
            assert_eq!(std::fs::read_to_string(&copy).unwrap(), good);
        }
    }

    #[test]
    fn only_new_manual_news_blocks() {
        let feed = "<item><title>virtualbox &gt;= 7 requires manual intervention</title><link>https://a</link><pubDate>Tue, 21 Jul 2026 13:01:46 +0000</pubDate></item>\
                    <item><title>Leader election</title><link>https://b</link><pubDate>Tue, 08 Dec 2026 15:42:33 +0000</pubDate></item>";
        assert_eq!(manual_news(feed, 0), vec![("virtualbox >= 7 requires manual intervention".into(), "https://a".into())]);
        assert!(manual_news(feed, parse_time("2026-08-01T00:00:00").unwrap()).is_empty());
    }
}
