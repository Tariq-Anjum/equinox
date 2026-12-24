//! Finds the folders with git in them: below the home folder and in the owner's folders on other local disks. Reads names only.
use crate::policy::Folders;
use crate::util::home;
use std::collections::BTreeSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// Everything the search came by. What it left out is counted, so that nothing is missing silently.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// Folders with `.git`, and the place below which each was found.
    pub folders: Vec<(PathBuf, PathBuf)>,
    /// Caches, trash, downloaded parts, results of builds, containers.
    pub caches: usize,
    pub foreign: usize,
    /// Other disks below a folder are places of their own.
    pub other_disk: usize,
    pub not_wanted: usize,
    /// Mounted, but not on this computer.
    pub network: Vec<PathBuf>,
    /// The time was over before everything was looked at.
    pub cut_short: bool,
}

const LOCAL: [&str; 14] = ["ext2", "ext3", "ext4", "btrfs", "xfs", "f2fs", "bcachefs", "zfs", "jfs", "ntfs", "ntfs3", "fuseblk", "exfat", "vfat"];
const NETWORK: [&str; 12] = ["nfs", "nfs4", "cifs", "smb3", "smbfs", "ceph", "9p", "afs", "fuse.sshfs", "fuse.rclone", "fuse.glusterfs", "davfs"];
/// Places of the system itself. Removable disks are below `/run/media`.
const SYSTEM: [&str; 16] = ["/boot", "/efi", "/usr", "/var", "/etc", "/root", "/nix", "/snap", "/proc", "/sys", "/dev", "/tmp", "/opt", "/srv", "/run", "/.snapshots"];

pub fn my_uid() -> u32 {
    std::fs::metadata("/proc/self").map_or(u32::MAX, |m| m.uid())
}

/// The home folder and the other local disks, from the text of `/proc/self/mountinfo`, and the mounted places that are elsewhere.
pub fn places(mounts: &str, home: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (mut here, mut network) = (vec![home.to_owned()], vec![]);
    for line in mounts.lines() {
        let Some((first, second)) = line.split_once(" - ") else { continue };
        let mut fields = first.split(' ').skip(3);
        let (Some(part), Some(at), Some(kind)) = (fields.next(), fields.next(), second.split(' ').next()) else { continue };
        // Blanks and the like are written as numbers there.
        let at = PathBuf::from(["\\040", "\\011", "\\012", "\\134"].iter().zip([" ", "\t", "\n", "\\"]).fold(at.to_owned(), |a, (code, sign)| a.replace(code, sign)));
        let system = at == Path::new("/") || SYSTEM.iter().any(|s| at.starts_with(s)) && !at.starts_with("/run/media");
        // The same disk again, as it was once.
        let snapshot = part.to_lowercase().contains("snapshot") || at.components().any(|c| c.as_os_str() == ".snapshots");
        if NETWORK.contains(&kind) {
            network.push(at);
        } else if LOCAL.contains(&kind) && !system && !snapshot && !home.starts_with(&at) && !here.contains(&at) {
            here.push(at);
        }
    }
    (here, network)
}

pub fn everywhere(choice: &Folders, longest: Duration) -> Found {
    let (mut roots, network) = places(&std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default(), &home());
    roots.extend(choice.also.iter().cloned());
    Found { network, ..below(&roots, &choice.not, longest) }
}

/// Folders that wait, and how many are being read right now.
struct Queue {
    waiting: Vec<Next>,
    busy: usize,
}

/// A folder, its disk, and the number of the place it was found below.
type Next = (PathBuf, u64, usize);

struct Search<'a> {
    queue: Mutex<Queue>,
    more: Condvar,
    found: Mutex<Found>,
    roots: &'a [PathBuf],
    not: &'a [PathBuf],
    end: Instant,
    uid: u32,
}

/// More would only stand in each other's way on a slow disk.
const READERS: usize = 6;

pub fn below(roots: &[PathBuf], not: &[PathBuf], longest: Duration) -> Found {
    let (mut found, uid) = (Found::default(), my_uid());
    let waiting = starts(roots, uid, &mut found);
    let search = Search { queue: Mutex::new(Queue { waiting, busy: 0 }), more: Condvar::new(), found: Mutex::new(found), roots, not, end: Instant::now() + longest, uid };
    std::thread::scope(|s| (0..READERS).for_each(|_| drop(s.spawn(|| search.work()))));
    let mut found = search.found.into_inner().unwrap_or_else(|e| e.into_inner());
    // One disk can be mounted at two places, and a chosen folder can lie below another.
    let mut seen = BTreeSet::new();
    found.folders.sort_by_key(|(f, root)| (f.clone(), root.as_os_str().len()));
    found.folders.retain(|(f, _)| std::fs::metadata(f).is_ok_and(|m| seen.insert((m.dev(), m.ino()))));
    found
}

fn starts(roots: &[PathBuf], uid: u32, found: &mut Found) -> Vec<Next> {
    let mut start = vec![];
    for (n, root) in roots.iter().enumerate() {
        let Ok(m) = std::fs::metadata(root) else { continue };
        if m.uid() == uid {
            start.push((root.clone(), m.dev(), n));
            continue;
        }
        // A disk often belongs to the system, and the owner's folders are right below.
        for d in std::fs::read_dir(root).into_iter().flatten().flatten() {
            match d.path().symlink_metadata() {
                Ok(i) if i.is_dir() && i.uid() == uid && i.dev() == m.dev() => start.push((d.path(), m.dev(), n)),
                Ok(i) if i.is_dir() => found.foreign += 1,
                _ => {}
            }
        }
    }
    start
}

impl Search<'_> {
    /// Until nothing waits and nobody can find anything more.
    fn work(&self) {
        while let Some((dir, disk, root)) = self.next() {
            let (inside, seen) = read(&dir, disk, self.uid, self.not);
            self.note(dir, root, &seen);
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.busy -= 1;
            q.waiting.extend(inside.into_iter().map(|d| (d, disk, root)));
            self.more.notify_all();
        }
        self.more.notify_all();
    }

    fn next(&self) -> Option<Next> {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if Instant::now() >= self.end && !q.waiting.is_empty() {
                q.waiting.clear();
                self.found.lock().unwrap_or_else(|e| e.into_inner()).cut_short = true;
            }
            if let Some(next) = q.waiting.pop() {
                q.busy += 1;
                return Some(next);
            }
            if q.busy == 0 {
                return None;
            }
            q = self.more.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn note(&self, dir: PathBuf, root: usize, seen: &Seen) {
        let mut all = self.found.lock().unwrap_or_else(|e| e.into_inner());
        all.folders.extend(seen.git.then(|| (dir, self.roots[root].clone())));
        all.caches += seen.caches;
        all.foreign += seen.foreign;
        all.other_disk += seen.other_disk;
        all.not_wanted += seen.not_wanted;
    }
}

#[derive(Default)]
struct Seen {
    git: bool,
    caches: usize,
    foreign: usize,
    other_disk: usize,
    not_wanted: usize,
}

/// The folders in one folder that are worth a look. Links are not followed.
fn read(dir: &Path, disk: u64, uid: u32, not: &[PathBuf]) -> (Vec<PathBuf>, Seen) {
    let mut seen = Seen::default();
    let entries: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().collect();
    let has = |name: &str| entries.iter().any(|e| e.file_name() == name);
    seen.git = has(".git");
    // Programs mark their caches with this file (bford.info/cachedir). The other two are stores of containers and rooms of Python.
    if !seen.git && (has("CACHEDIR.TAG") || has("overlay-containers") || has("pyvenv.cfg")) {
        return (vec![], Seen { caches: 1, ..seen });
    }
    let mut inside = vec![];
    for e in entries.iter().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) {
        let (path, name) = (e.path(), e.file_name());
        let name = name.to_string_lossy();
        if name == ".git" {
            continue;
        }
        if not.contains(&path) {
            seen.not_wanted += 1;
        } else if matches!(&*name, ".cache" | "Cache" | "CacheStorage" | "node_modules" | "__pycache__" | "Trash" | ".snapshots" | "lost+found") || name.starts_with(".Trash") || dir.ends_with(".local/share") && name == "flatpak" {
            seen.caches += 1;
        } else {
            match path.symlink_metadata() {
                Ok(m) if m.uid() != uid => seen.foreign += 1,
                Ok(m) if m.dev() != disk => seen.other_disk += 1,
                Ok(_) => inside.push(path),
                Err(_) => {}
            }
        }
    }
    (inside, seen)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_disks_are_searched_and_nothing_else() {
        let line = |part: &str, at: &str, kind: &str| format!("29 1 0:25 {part} {at} rw,relatime shared:1 - {kind} /dev/x rw\n");
        let mounts = [
            line("/@", "/", "btrfs"), line("/@home", "/home", "btrfs"), line("/", "/mnt/big", "ext4"), line("/", "/run/media/me/My\\040Stick", "exfat"), line("/", "/mnt/nas", "nfs4"),
            line("/@log", "/var/log", "btrfs"), line("/", "/boot", "vfat"), line("/@home/.snapshots/3/snapshot", "/mnt/old", "btrfs"), line("/", "/mnt/app", "fuse.x.AppImage"), line("/", "/run/user/1000", "tmpfs"), line("/", "/home/me/data", "xfs"),
        ];
        let (here, network) = places(&mounts.concat(), Path::new("/home/me"));
        assert_eq!(here, ["/home/me", "/mnt/big", "/run/media/me/My Stick", "/home/me/data"].map(PathBuf::from));
        assert_eq!(network, [PathBuf::from("/mnt/nas")]);
    }

    #[test]
    fn what_is_left_out_is_counted() {
        let dir = tempfile::tempdir().unwrap();
        let make = |p: &str| std::fs::create_dir_all(dir.path().join(p)).unwrap();
        for p in ["a/.git", "a/inside/.git", ".cache/x/.git", "b/node_modules/y/.git", "b/target/debug/z/.git", "target/own/.git", ".local/share/.Trash-1000/t/.git", "private/w/.git"] {
            make(p);
        }
        std::fs::write(dir.path().join("b/target/CACHEDIR.TAG"), "Signature: 8a477f597d28d172789f06886806bc55").unwrap();
        std::os::unix::fs::symlink(dir.path().join("a"), dir.path().join("link")).unwrap();
        let roots = [dir.path().to_owned()];
        let look = |not: &[PathBuf], longest: u64| below(&roots, not, Duration::from_secs(longest));
        let names = |f: &Found| f.folders.iter().map(|(p, _)| p.strip_prefix(dir.path()).unwrap().display().to_string()).collect::<Vec<_>>();
        let all = look(&[], 60);
        assert_eq!(names(&all), ["a", "a/inside", "private/w", "target/own"]);
        assert_eq!((all.caches, all.foreign, all.not_wanted, all.cut_short), (4, 0, 0, false));
        let less = look(&[dir.path().join("private")], 60);
        assert_eq!((names(&less).len(), less.not_wanted), (3, 1));
        // The time is over at once, and that is said.
        assert!(look(&[], 0).cut_short);
        // Everything here belongs to somebody else.
        assert_eq!(read(dir.path(), dir.path().metadata().unwrap().dev(), my_uid() + 1, &[]).1.foreign, 5);
    }
}
