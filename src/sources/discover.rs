//! Programs on disk that no other source knows, so nothing is silently missed.
use super::*;
use crate::util::*;

pub fn scan(_: &Ctx) -> Result<Vec<Item>> {
    let mut claimed: Vec<PathBuf> = catalog::load().tool.iter().flat_map(|t| std::iter::once(&t.path).chain(&t.claims)).map(|p| expand(p)).collect();
    claimed.extend([home().join(".local/lib/node_modules"), home().join(".local/share/uv")]);
    claimed.extend(std::env::current_exe());
    let mut found = vec![];
    for dir in ["~/.local/bin", "~/.local/opt", "~/bin", "/usr/local/bin", "/opt"] {
        for entry in std::fs::read_dir(expand(dir)).into_iter().flatten().flatten() {
            let path = entry.path();
            let real = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            // A link into a folder with git: that one has a line of its own.
            let project = || real.ancestors().skip(1).any(|a| !path.starts_with(a) && a.join(".git").exists());
            let known = claimed.iter().any(|c| path.starts_with(c) || real.starts_with(c)) || project();
            let owned = !real.starts_with(home()) && run(&["pacman", "-Qqo", &real.display().to_string()], 10).is_ok_and(|r| r.code == 0);
            if known || owned {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let mut item = new_item("other", &path.display().to_string(), &name);
            item.status = Status::NotManaged;
            let script = std::fs::File::open(&real).is_ok_and(|mut f| {
                let mut b = [0; 2];
                std::io::Read::read_exact(&mut f, &mut b).is_ok() && &b == b"#!"
            });
            item.reasons.push(if script { "A small script, probably made for this computer.".into() } else { "No update source is known for this program yet.".into() });
            item.path = Some(path);
            found.push(item);
        }
    }
    Ok(found)
}
