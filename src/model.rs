//! Shared types. The engine produces them; the CLI and the window only read them.
use crate::util::Rules;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub type Result<T> = std::result::Result<T, String>;

/// Ordered from safest to riskiest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Channel {
    Stable,
    Rc,
    Beta,
    Alpha,
    Nightly,
}

impl Channel {
    pub fn label(self) -> &'static str {
        match self {
            Channel::Stable => "Stable",
            Channel::Rc => "Release candidate",
            Channel::Beta => "Beta",
            Channel::Alpha => "Alpha",
            Channel::Nightly => "Nightly",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Stage {
    System,
    Everyday,
    Decide,
    Projects,
    Space,
}

impl Stage {
    pub const ALL: [Stage; 5] =
        [Stage::System, Stage::Everyday, Stage::Decide, Stage::Projects, Stage::Space];
    pub fn title(self) -> &'static str {
        match self {
            Stage::System => "System",
            Stage::Everyday => "Everyday tools",
            Stage::Decide => "Needs your decision",
            Stage::Projects => "Projects",
            Stage::Space => "Disk space",
        }
    }
    pub fn subtitle(self) -> &'static str {
        match self {
            Stage::System => "The computer itself.",
            Stage::Everyday => "Programs and helpers.",
            Stage::Decide => "Changes this app never makes without you.",
            Stage::Projects => "Folders with git: your own projects, and what came from others.",
            Stage::Space => "Things that can be cleared to free space.",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Risk {
    Low,
    Careful,
    Danger,
}

impl Risk {
    pub fn label(self) -> &'static str {
        match self {
            Risk::Low => "Low risk",
            Risk::Careful => "Be careful",
            Risk::Danger => "Danger",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Advice {
    Update,
    Wait,
    YourCall,
    Keep,
    FixFirst,
    Nothing,
}

impl Advice {
    pub fn label(self) -> &'static str {
        match self {
            Advice::Update => "Recommended",
            Advice::Wait => "Wait a little",
            Advice::YourCall => "Your call",
            Advice::Keep => "Keep this version",
            Advice::FixFirst => "Fix first",
            Advice::Nothing => "Nothing to do",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    Current,
    Available,
    /// The owner asked to keep this version.
    Held,
    /// Installed, but there is no way to look up the newest version.
    CannotCheck(String),
    /// Found on disk, but no source knows it.
    NotManaged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    Update,
    Rollback,
    Backup,
    Uninstall,
    /// Run the project's own checks.
    Test,
    Clean,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::Update => "Update",
            Action::Rollback => "Go back to an older version",
            Action::Backup => "Back up",
            Action::Uninstall => "Uninstall",
            Action::Test => "Test",
            Action::Clean => "Clear",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub version: String,
    pub channel: Channel,
    /// Unix seconds.
    pub published: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    /// Unique and stable, for example `npm:@openai/codex`.
    pub id: String,
    pub source: String,
    pub name: String,
    pub path: Option<PathBuf>,
    pub installed: Option<String>,
    /// Newest first, all channels.
    pub candidates: Vec<Candidate>,
    /// What the engine suggests for the chosen channel. `None` when there is nothing newer.
    pub target: Option<Candidate>,
    pub channel: Channel,
    pub status: Status,
    pub stage: Stage,
    pub risk: Risk,
    pub advice: Advice,
    /// Plain sentences explaining the risk and the advice.
    pub reasons: Vec<String>,
    /// Plain sentence: how this can be undone, or that it cannot.
    pub undo: String,
    pub actions: Vec<Action>,
    /// Running processes that use this tool right now.
    pub in_use: Vec<String>,
    /// Extra lines, for example every package in the system update.
    pub details: Vec<String>,
    pub notes_url: Option<String>,
    pub bytes: Option<u64>,
    /// Source-specific facts needed to build a plan.
    #[serde(default)]
    pub meta: std::collections::BTreeMap<String, String>,
}

impl Item {
    /// Exactly what would change, and in which program. An opinion only counts for the same text.
    pub fn change(&self) -> String {
        let to = self.target.as_ref().map_or("", |t| t.version.as_str());
        let more: String = ["list", "replaces", NEW_COMMIT, CHANGED_FILES, FEED].iter().filter_map(|k| Some(format!("\n{k}: {}", self.meta.get(*k)?))).collect();
        let sum = self.sum(to).map(|s| format!("\nsum: {s}")).unwrap_or_default();
        format!("{}: {} -> {to}\n{}{more}{sum}", self.id, self.installed.as_deref().unwrap_or(""), self.details.join("\n"))
    }

    /// How its versions are compared: by the store they come from.
    pub fn rules(&self) -> Rules {
        match self.source.as_str() {
            "npm" => Rules::Npm,
            "uv" => Rules::Python,
            "tool" => self.meta.get(FEED).and_then(|f| f.split_once(':')).map_or(Rules::Plain, |(kind, _)| Rules::of(kind)),
            _ => Rules::Plain,
        }
    }

    /// The same for the versions a list of holes names: it can know a tool as a package of a store it was not taken from.
    pub fn hole_rules(&self) -> Rules {
        self.meta.get(PACKAGE).and_then(|p| p.split_once(':')).map_or_else(|| self.rules(), |(kind, _)| Rules::of(kind))
    }

    /// The checksum its download had for this version when it was looked up.
    pub fn sum(&self, version: &str) -> Option<&str> {
        self.meta.get(SUMS)?.lines().find_map(|l| l.split_once('\t').filter(|(v, _)| *v == version)).map(|(_, sum)| sum)
    }

    /// The server that is only asked after the owner said yes to it.
    pub fn waits_for_yes(&self) -> Option<&String> {
        self.meta.get(WAITS)
    }

    /// Nobody can look up its newest version, so that it could not be checked is no failure: the catalog says so, a project has no saved history yet, or its
    /// server waits for a yes.
    pub fn never_checked(&self) -> bool {
        let no_way = self.waits_for_yes().is_some() || self.meta.get(FEED).is_some_and(|f| f.starts_with("none:")) || self.source == "project" && self.installed.is_none();
        no_way && matches!(self.status, Status::CannotCheck(_))
    }
}

/// In `Item::meta` of a hand-installed tool: where the catalog says its versions come from.
pub const FEED: &str = "feed";
/// In `Item::meta` of a git folder: its server, which is not asked before the owner says yes to it.
pub const WAITS: &str = "waits_for_yes";
/// In `Item::meta` of a git folder that can be moved forward: `NewWork` as JSON.
pub const NEW_WORK: &str = "new_work";
/// In `Item::meta` of a Flatpak app: the full number of the build that waits. Of a community package: that of the newest state of its build files.
pub const NEW_COMMIT: &str = "new_commit";
/// In `Item::meta` of a community package: the difference between its old and new build files.
pub const CHANGED_FILES: &str = "changed_files";
/// In `Item::meta` of a community package: the address of the program itself, as its description says.
pub const HOME_PAGE: &str = "url";
/// In `Item::meta` of a community package: "1" when the fixed rules leave it to the assistant, otherwise why it is the owner's decision, in plain words.
pub const ROUTINE: &str = "routine";

/// In `Item::meta`: security holes of the installed version that somebody other than its maker confirms (`sources::holes`), one per line:
/// the versions that have it, who confirms it, what it is, with tabs between. Not there: nobody could be asked.
/// The versions are ranges with spaces between: `1.0<1.4` ends with the repair 1.4, `1.0<=1.3` with the last one known to have it, `2.0<` not at all;
/// `1.4` alone is everything before it. Without any the update as a whole closes it.
pub const HOLES: &str = "holes";
/// In `Item::meta` of a hand-installed tool: its exact package in the public lists of holes, as `npm:name`. Without one no hole of it counts as confirmed.
pub const PACKAGE: &str = "package";
/// In `Item::meta` of a tool this app downloads itself: the SHA-256 of each version's file, one per line: version, checksum, with a tab between.
pub const SUMS: &str = "sums";
/// In `Item::meta`: what the maker says a version needs, one per line: the version, the name of what it needs, the range, what is installed, with tabs between.
pub const REQUIRES: &str = "requires";
/// In `Item::meta` of a tool that can only take its newest version: the maker can be asked right before which one that is, the installed one is
/// copied first, and its version can be checked right after.
pub const COPY: &str = "copy";

/// Ordered from best to worst.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Fine,
    Wait,
    Stop,
}

/// What an update is worth to the owner. Ordered from least to most.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Importance {
    None,
    Normal,
    Important,
    Critical,
}

/// What the assistant thinks of one update.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Opinion {
    pub verdict: Verdict,
    pub importance: Importance,
    /// Ids of other updates of the same check that have to be done too for this one to work.
    pub needs: Vec<String>,
    /// For each of `needs` the version that waited then.
    pub needed: Vec<String>,
    /// Whether the maker's own update log for this version was there to read. For the system its full list and the news, for a community package its changed files.
    pub read: bool,
    /// One sentence of plain text. Written by a model, so never treat it as markup.
    pub reason: String,
    /// Only addresses the app itself had collected.
    pub links: Vec<String>,
    /// Which tool and model said so.
    pub by: String,
    /// Unix seconds.
    pub at: i64,
    /// `Item::change` of the update it is about.
    pub about: String,
}

/// One AI tool with one of its models. An empty effort means the model has no levels to choose.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub tool: String,
    pub model: String,
    #[serde(default)]
    pub effort: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub first: Choice,
    pub second: Option<Choice>,
    /// Updates that are fine by the assistant and by the fixed rules need no tick.
    pub approve: bool,
    /// The owner's answer to whether an AI tool may be asked at all. `None`: not answered yet, so nothing is sent.
    pub allowed: Option<bool>,
}

impl Settings {
    /// In the order they are asked. The same one twice would only cost twice.
    pub fn choices(&self) -> impl Iterator<Item = &Choice> {
        std::iter::once(&self.first).chain(self.second.iter().filter(|s| **s != self.first))
    }
}

impl Default for Settings {
    fn default() -> Self {
        let choice = |tool: &str, model: &str| Choice { tool: tool.into(), model: model.into(), effort: "medium".into() };
        Settings { first: choice("claude", "opus"), second: Some(choice("codex", "gpt-6.3-astra")), approve: true, allowed: None }
    }
}

/// One predefined operation. Remote data never becomes a shell string.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Step {
    Run { argv: Vec<String>, cwd: Option<PathBuf> },
    /// Runs in a terminal window so sudo and the package manager can ask their own questions.
    Terminal { commands: Vec<Vec<String>> },
    /// The only step with administrator rights.
    Admin(Admin),
    /// Copies paths into this transaction's backup folder.
    Backup { paths: Vec<PathBuf> },
    /// Puts back the paths saved by an earlier transaction.
    Restore { transaction: String },
    /// Stops unless the copy saved by an earlier transaction is undamaged.
    Verify { transaction: String },
    /// Downloads to the work folder and checks the SHA-256 before anything else may use it.
    Fetch { url: String, sha256: String, file: String },
    /// Unpacks a .tar.gz from the work folder into `work/unpacked`.
    Unpack { file: String },
    /// Moves a file or folder from the work folder over `to`.
    Swap { from: String, to: PathBuf },
    /// Deletes paths. Only used after a `Backup` of the same paths, or for caches.
    Remove { paths: Vec<PathBuf> },
    /// Stops unless this is still the newest version its maker offers: the tool can only be told to take that one.
    Newest { item: String, channel: Channel, version: String },
    /// Stops unless this read-only command prints exactly `prints`.
    Expect { argv: Vec<String>, cwd: PathBuf, prints: String },
    /// Git on this computer only, without starting anything a folder names.
    Git { dir: PathBuf, args: Vec<String> },
    /// Fetches the new work of a git folder into the work folder. The folder itself does not change.
    Bring(NewWork),
    /// Moves the folder forward to it. Stops if anything in the folder is not as it was at the check.
    Forward(NewWork),
}

/// What a check found out about a git folder and its server. Only exactly this may happen to the folder later.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewWork {
    pub folder: PathBuf,
    /// The branch and the state that were checked out.
    pub branch: String,
    pub head: String,
    /// The name of the server in the folder's settings, and the address that answered.
    pub server: String,
    pub address: String,
    /// The whole name of the branch or version there, and its state.
    pub from: String,
    pub state: String,
    /// `Settings::mark` of the folder. With another server or branch to follow it is another one.
    pub settings: u64,
}

impl NewWork {
    /// The server, for people.
    pub fn at(&self) -> String {
        let rest = self.address.split_once("://").map_or(self.address.as_str(), |(_, rest)| rest);
        let host = rest.split('/').next().unwrap_or(rest);
        let host = host.rsplit('@').next().unwrap_or(host);
        if self.address.contains("://") { host.into() } else { host.split(':').next().unwrap_or(host).into() }
    }
}

/// What may be done with administrator rights. `admin.rs` turns each into one fixed command.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Admin {
    /// A full upgrade. Goes ahead only if pacman's final list is exactly `list` ("store/name version"), and replaces only what is in `replaces` (old, new).
    Upgrade { list: Vec<String>, replaces: Vec<(String, String)> },
    /// Installs package files this app saved or built, only if each still has its SHA-256. `list` as above.
    /// With `built_from` the files are built right before that, without any rights, and only then written down here.
    Install {
        files: Vec<(PathBuf, String)>,
        list: Vec<String>,
        #[serde(default)]
        built_from: Option<Recipe>,
    },
    /// Goes ahead only if exactly the packages in `list` (names) go.
    Remove { names: Vec<String>, list: Vec<String> },
    /// Clears all but the two newest files of each package.
    OldPackages,
    /// Puts back an older build of an app installed for the whole computer.
    FlatpakBack { reference: String, commit: String },
}

/// Exactly one state of a community package's build files.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recipe {
    pub repo: PathBuf,
    pub commit: String,
}

/// Passes when it ends with `exit` and prints `contains` as a whole version.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub argv: Vec<String>,
    pub contains: Option<String>,
    /// 0 for nearly every program.
    #[serde(default)]
    pub exit: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Plan {
    pub item: String,
    pub name: String,
    pub action: Action,
    pub from: Option<String>,
    pub to: Option<String>,
    pub steps: Vec<Step>,
    /// Proves that the installed version is still the one the plan was made for.
    #[serde(default)]
    pub before: Option<Check>,
    /// Run after the steps.
    pub check: Option<Check>,
    /// Plain sentences shown before the owner approves.
    pub warnings: Vec<String>,
    pub undo: String,
    /// Files, folders or program names that must not be in use.
    pub busy: Vec<String>,
    /// Other updates that have to be done before this one: id and name. If one of them is not, this one is left alone.
    #[serde(default)]
    pub needs: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Running,
    Done,
    Failed(String),
    /// Failed, and the previous version was put back and checked.
    RolledBack(String),
    Skipped(String),
    /// The program or window closed before a result was recorded.
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Transaction {
    pub id: String,
    pub plan: Plan,
    pub started: i64,
    pub finished: Option<i64>,
    pub outcome: Outcome,
    pub backup: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Scan {
    pub finished: i64,
    pub items: Vec<Item>,
    /// (source, plain sentence) for each source that could not be checked.
    pub problems: Vec<(String, String)>,
}

/// Sent from the engine, through the worker's output when the window started it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Event {
    ScanStarted { sources: Vec<String> },
    SourceDone { source: String, found: usize, problem: Option<String> },
    Started { index: usize, total: usize, name: String },
    Output { line: String },
    Finished { transaction: Box<Transaction> },
    /// How far the current item is, from 0 to 1.
    Part { done: f64, text: String },
    /// The worker listens.
    Ready,
    /// The worker waits for `Order::Password` or `Order::NoPassword`. `wrong`: how many were wrong so far.
    NeedPassword { wrong: u32 },
    /// The answer to `Order::Unlock`: the password was right.
    Unlocked,
    /// Nothing was started and nothing recorded.
    Refused { why: String },
    BatchDone { results: Vec<Transaction> },
}

/// Sent to the worker. No `Debug` on purpose: it can hold the password.
#[derive(Serialize, Deserialize)]
pub enum Order {
    Plans(Vec<Plan>),
    Password(Password),
    NoPassword,
    /// Ends the run after the current item, or before the first one of the next run.
    Stop,
    /// Asks for the password now. It counts for this long after the answer or the last batch, at most 15 minutes, and never longer than the worker lives.
    Unlock { seconds: u64 },
}

/// What the owner typed. Wiped when dropped. No `Debug` on purpose.
#[derive(Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct Password(String);

impl Password {
    /// In characters.
    pub const LONGEST: usize = 500;

    pub fn text(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Password {
    type Error = &'static str;

    fn try_from(text: String) -> std::result::Result<Self, Self::Error> {
        // Held first, so that a refused one is wiped too.
        let password = Password(text);
        match password.0.chars().count() {
            1..=Self::LONGEST if !password.0.contains(char::is_control) => Ok(password),
            _ => Err("This cannot be a password."),
        }
    }
}

impl Drop for Password {
    fn drop(&mut self) {
        crate::util::wipe(&mut std::mem::take(&mut self.0).into_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_possible_password_is_held() {
        let ok = |t: &str| Password::try_from(t.to_owned()).is_ok();
        assert!(ok("a") && ok("grüße \\ \"x\"") && ok(&"ü".repeat(500)));
        assert!(!ok("") && !ok("a\nb") && !ok("a\0") && !ok(&"a".repeat(501)));
        let sent = serde_json::to_string(&Order::Password(Password::try_from("p\"ü".to_owned()).unwrap())).unwrap();
        assert!(matches!(serde_json::from_str(&sent), Ok(Order::Password(p)) if p.text() == "p\"ü"));
        assert!(serde_json::from_str::<Order>(r#"{"Password":"a\nb"}"#).is_err());
    }
}
