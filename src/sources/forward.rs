//! Moves a folder with git forward to a state its server has. The new work is fetched into the work folder first, from the address alone. The folder itself is
//! only touched at the end, if it is still as it was at the check, and a folder that could start a program of its own is not touched at all.
use super::git::{self, Folder, Settings};
use super::*;
use crate::assistant::clean;
use crate::util::*;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// What speaks against changing a folder: mostly something it brings along that git could start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Starts {
    /// A setting that names a program, or one this app does not know to be harmless.
    Setting(String),
    /// A program in `.git/hooks`.
    Hook(String),
    /// Git's files are elsewhere, and may be those of another folder.
    Elsewhere,
}

impl Starts {
    pub fn words(&self) -> String {
        match self {
            Starts::Setting(name) => format!("The folder has a setting of its own that can start a program ({}), so this app only shows what is new.", clean(name, 80)),
            Starts::Hook(name) => format!("The folder has a program of its own that git would start ({} in .git/hooks), so this app only shows what is new.", clean(name, 80)),
            Starts::Elsewhere => "The history of this folder is kept in another place, which may belong to another folder, so this app only shows what is new.".into(),
        }
    }
}

/// The first thing in a folder that speaks against touching it.
pub fn starts(folder: &Folder, settings: &Settings) -> Option<Starts> {
    let named = settings.own.iter().find(|(k, v)| !harmless(k, v)).map(|(k, _)| Starts::Setting(k.clone()));
    named.or_else(|| hook(&folder.common.join("hooks")).map(Starts::Hook)).or_else(|| folder.elsewhere.then_some(Starts::Elsewhere))
}

/// Settings a folder may have. Whatever is not here counts as naming a program: git learns new ones with every version.
fn harmless(key: &str, value: &str) -> bool {
    let Some((section, rest)) = key.split_once('.') else { return false };
    let known: &[&str] = match section {
        // Only how things look on a screen, and which hints are shown.
        "color" | "advice" => return true,
        "core" => &[
            "repositoryformatversion", "filemode", "bare", "logallrefupdates", "ignorecase", "precomposeunicode", "symlinks", "autocrlf", "eol", "safecrlf", "abbrev", "quotepath", "compression", "loosecompression", "bigfilethreshold", "longpaths",
            "sparsecheckout", "sparsecheckoutcone", "untrackedcache", "commitgraph", "multipackindex",
        ],
        "extensions" => &["objectformat", "compatobjectformat", "partialclone", "refstorage", "worktreeconfig", "relativeworktrees", "preciousobjects", "noop"],
        "remote" => &["url", "pushurl", "fetch", "push", "tagopt", "prune", "prunetags", "mirror", "promisor", "partialclonefilter", "skipdefaultupdate", "skipfetchall", "gh-resolved"],
        "branch" => &["remote", "merge", "rebase", "pushremote", "description", "vscode-merge-base", "gh-merge-base", "autosetupmerge", "autosetuprebase"],
        "user" => &["name", "email", "signingkey"],
        "commit" | "tag" => &["gpgsign"],
        "pull" => &["rebase", "ff"],
        "push" => &["default", "autosetupremote", "followtags"],
        "fetch" => &["prune", "prunetags", "parallel", "writecommitgraph", "recursesubmodules"],
        "merge" => &["ff", "conflictstyle", "renames"],
        "rebase" => &["autosquash", "autostash"],
        "submodule" => &["active", "url", "recurse"],
        "gc" => &["auto", "autopacklimit", "pruneexpire", "writecommitgraph"],
        "maintenance" => &["auto", "enabled", "schedule", "strategy"],
        "index" => &["version", "threads"],
        "diff" => &["algorithm", "renames"],
        "init" => &["defaultbranch"],
        "status" => &["showuntrackedfiles"],
        "lfs" => &["repositoryformatversion", "access", "locksverify"],
        "gui" => &["wmstate", "geometry"],
        // Without a name it only switches off those before it.
        "credential" if value.is_empty() => &["helper"],
        _ => &[],
    };
    known.contains(&rest.rsplit('.').next().unwrap_or(rest))
}

/// A program among a folder's hooks. The samples git puts there have a name that switches them off.
fn hook(dir: &Path) -> Option<String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => return Some("all of them, they cannot be read".into()),
    };
    entries.flatten().find_map(|e| {
        let (name, path) = (e.file_name().to_string_lossy().into_owned(), e.path());
        let starts = std::fs::metadata(&path).is_ok_and(|m| !m.is_dir() && m.permissions().mode() & 0o111 != 0);
        (starts && !name.ends_with(".sample") && !of_lfs(&path, &name)).then_some(name)
    })
}

/// Git LFS puts these into every folder it works in. They are not started here either.
fn of_lfs(hook: &Path, name: &str) -> bool {
    let call = format!("git lfs {name} \"$@\"");
    git::small(hook).is_some_and(|t| t.contains(&call) && t.lines().all(|l| l.is_empty() || l.starts_with('#') || l == call || l.starts_with("command -v git-lfs >/dev/null 2>&1 || { ")))
}

/// What the owner can type himself.
pub fn by_hand(folder: &Path, server: &str, there: &str) -> String {
    let word = |w: &str| if w.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c)) { w.to_owned() } else { format!("'{}'", w.replace('\'', r"'\''")) };
    format!("If you trust it, type this in a terminal: git -C {} pull --ff-only {} {}", word(&clean(&folder.display().to_string(), 300)), word(&clean(server, 100)), word(&clean(there, 100)))
}

pub const CHANGED: &str = "Something in the folder changed since the check, so this was stopped. Check again first.";

/// The folder, if it is still what was seen at the check.
fn as_seen(n: &NewWork) -> Result<Folder> {
    let same = |f: &Folder| {
        let settings = f.settings()?;
        let still = f.head().as_ref() == Some(&n.head) && f.branch().as_ref() == Some(&n.branch);
        (still && settings.mark() == n.settings && starts(f, &settings).is_none() && f.unsaved(&settings) == Some(0)).then_some(())
    };
    git::folder(&n.folder, folders::my_uid()).filter(|f| same(f).is_some()).ok_or(CHANGED.into())
}

const STORE: &str = "store";

/// Fetches the new work into the work folder.
pub fn bring(n: &NewWork, work: &Path) -> Result<()> {
    let (folder, store) = (as_seen(n)?, work.join(STORE));
    std::fs::create_dir(&store).map_err(|e| e.to_string())?;
    git::borrowing(&folder, n, &store).ok_or("The work folder could not be prepared.")?;
    let got = git::fetch(&folder, n, &store, &[], 1800)?;
    if got.code != 0 {
        return Err(git::Answer::from_error(&got.err).words(&n.at()));
    }
    let behind = |old: &str, new: &str| git::look(&store, Some(&store), &[], &[], &["merge-base", "--is-ancestor", old, new], 60).is_ok_and(|o| o.code == 0);
    if !behind(&n.state, git::THERE) {
        return Err(format!("{} does not have the state any more that was seen at the check. Check again first.", n.at()));
    }
    if !behind(&n.head, &n.state) {
        return Err("The new work does not simply follow yours, so the two have to be joined by hand.".into());
    }
    // Git LFS gets the large files from a server that the new work itself can name. Only "nothing found" (1) counts as none.
    let large = git::look(&store, Some(&store), &[], &[], &["grep", "--quiet", "-e", "filter=lfs", &n.state, "--", ":(glob)**/.gitattributes"], 60)?;
    if large.code == 1 {
        return Ok(());
    }
    if large.code != 0 {
        return Err("Git could not read all of the new work, so the folder was left as it is.".into());
    }
    Err(format!("It keeps large files with Git LFS, which gets them from a server this app has not looked at. {}", by_hand(&n.folder, &n.server, n.from.trim_start_matches("refs/heads/"))))
}

/// Moves the folder to exactly the state that was seen. Nothing in it is ever overwritten.
pub fn forward(n: &NewWork, work: &Path) -> Result<()> {
    let folder = as_seen(n)?;
    let vars = strings(&["GIT_ALLOW_PROTOCOL=file"]);
    let git = |args: &[&str]| done(folder.run(&[], &vars, args, 1800));
    let known = format!("refs/remotes/{}/{}", n.server, n.from.trim_start_matches("refs/heads/"));
    // What the folder knows about its server becomes true again, as after every fetch.
    let there = if git(&["show-ref", "--verify", "--quiet", &known]).is_ok() { format!("+{}:{known}", git::THERE) } else { git::THERE.into() };
    git(&["fetch", "--quiet", "--no-tags", "--no-write-fetch-head", "--", &work.join(STORE).display().to_string(), &there])?;
    git(&["merge", "--quiet", "--ff-only", "--no-overwrite-ignore", &n.state])?;
    if folder.head().as_ref() == Some(&n.state) { Ok(()) } else { Err("The folder is not at the new state afterwards.".into()) }
}

/// Git on this computer only, without anything a folder names.
pub fn quietly(dir: &Path, args: &[String]) -> Result<()> {
    let vars = strings(&["GIT_ALLOW_PROTOCOL=file"]);
    done(git::look(dir, None, &[], &vars, &args.iter().map(String::as_str).collect::<Vec<_>>(), 1800))
}

fn done(out: Result<Out>) -> Result<()> {
    let out = out?;
    if out.code == 0 { Ok(()) } else { Err(format!("Git reported a problem: {}", clean(out.err.trim(), 400))) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_not_known_to_be_harmless_counts_as_a_program() {
        for k in [
            "core.repositoryformatversion", "core.bare", "remote.origin.url", "remote.a.b.fetch", "branch.main.merge", "branch.feature/x.y.remote", "user.email", "submodule.lib/x.url", "submodule.active", "lfs.repositoryformatversion",
            "lfs.https://github.com/a/b.git/info/lfs.access", "maintenance.commit-graph.enabled", "extensions.partialclone", "color.ui",
        ] {
            assert!(harmless(k, "x"), "{k}");
        }
        for k in [
            "filter.lfs.process", "filter.x.clean", "merge.x.driver", "diff.x.textconv", "diff.x.command", "diff.external", "credential.helper", "credential.https://github.com.helper", "core.sshcommand", "core.fsmonitor", "core.hookspath", "core.askpass",
            "core.gitproxy", "core.pager", "core.editor", "core.worktree", "core.alternaterefscommand", "gpg.program", "gpg.ssh.program", "gpg.ssh.defaultkeycommand", "include.path", "includeif.gitdir:/x.path", "remote.origin.uploadpack",
            "remote.origin.receivepack", "remote.origin.vcs", "remote.origin.proxy", "uploadpack.packobjectshook", "submodule.x.update", "branch.main.mergeoptions", "hook.x.command", "url.https://x/.insteadof", "http.sslverify", "http.proxy", "alias.x",
            "trailer.x.cmd", "lfs.customtransfer.x.path", "lfs.extension.x.clean", "something.new", "alone",
        ] {
            assert!(!harmless(k, "x"), "{k}");
        }
        assert!(harmless("credential.helper", "") && harmless("credential.https://github.com.helper", ""));
    }

    #[test]
    fn a_hook_is_a_program_and_a_sample_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let put = |name: &str, mode: u32, text: &str| {
            std::fs::write(dir.path().join(name), text).unwrap();
            std::fs::set_permissions(dir.path().join(name), std::fs::Permissions::from_mode(mode)).unwrap();
        };
        assert_eq!(hook(&dir.path().join("none")), None);
        put("pre-commit.sample", 0o755, "#!/bin/sh\n");
        put("notes.txt", 0o644, "x");
        put("post-merge", 0o755, "#!/bin/sh\ncommand -v git-lfs >/dev/null 2>&1 || { printf >&2 \"x\"; exit 2; }\ngit lfs post-merge \"$@\"\n");
        assert_eq!(hook(dir.path()), None);
        put("post-merge", 0o755, "#!/bin/sh\ngit lfs post-merge \"$@\"\nrm -rf x\n");
        assert_eq!(hook(dir.path()), Some("post-merge".into()));
        assert_ne!(Starts::Hook("x".into()).words(), Starts::Setting("x".into()).words());
        assert!(by_hand(Path::new("/a b/it's"), "origin", "main").ends_with(r"git -C '/a b/it'\''s' pull --ff-only origin main"));
    }
}
