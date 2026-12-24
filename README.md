<p align="center">
  <img src="docs/media/hero.svg" width="100%" alt="Equinox. Every update on your computer, read, explained and in balance.">
</p>

<p align="center">
  <a href="#-get-it"><b>Get it</b></a> &nbsp;·&nbsp;
  <a href="#-what-you-see">What you see</a> &nbsp;·&nbsp;
  <a href="#-the-assistant">The assistant</a> &nbsp;·&nbsp;
  <a href="#-promises">Promises</a> &nbsp;·&nbsp;
  <a href="#-questions-ideas-or-problems">Questions</a>
</p>

**Equinox looks after every update on your computer, in one window and in plain words.**

It finds what is new, reads what the makers wrote about it, tells you what is worth having,
and changes only what you approve. For Arch Linux and its relatives, such as CachyOS.

> [!IMPORTANT]
> Equinox installs system updates, so have a backup and a way back before you try it.
> Read [Good to know](#-good-to-know) first.

<p align="center">
  <img src="docs/media/home.webp" width="560" alt="The home page: a ring with the number of updates that are ready, one button, and the list with a short reason for each.">
</p>

## 🌗 The idea

At an equinox, day and night are equally long. That is what this app is for: not everything new at once,
and nothing important forgotten. The ring shows it at a glance:

| | |
|:--|:--|
| 🟢 **Mint** | Up to date |
| 🟠 **Orange** | Ready to update |
| 🟣 **Pink** | Needs a word from you |
| ⚪ **Grey** | Can wait |

## ✨ What you see

<p align="center">
  <img src="docs/media/pages.webp" width="100%" alt="Three pages: one update in detail, a talk with the assistant, and a finished run.">
</p>

| | |
|:--|:--|
| 💻 **The system** | Always the whole update, never half of it. |
| 📦 **Apps and tools** | Flatpak, npm, Python tools (uv), Rust, community packages (AUR), and programs you once downloaded by hand. |
| 📁 **Your projects** | Every folder with git, from GitHub, GitLab, Codeberg and others. It only ever moves forward, and never over unsaved work. |
| 🧹 **Free up space** | Leftovers that can go. |
| 🕰️ **History** | What was done and when. Most apps and tools can go back to the version before. |

## 🚀 Get it

You need Arch Linux or a relative of it, on a normal 64-bit PC, brought up to date.

**1.** What it needs from the system:

```sh
sudo pacman -Syu --needed gtk4 libadwaita pacman-contrib fakeroot bubblewrap git curl
```

**2.** Equinox itself, ready-made:

```sh
curl -fLO https://github.com/Tariq-Anjum/equinox/releases/latest/download/equinox-linux-x86_64.tar.gz
curl -fL https://github.com/Tariq-Anjum/equinox/releases/latest/download/SHA256SUMS | sha256sum -c
tar -xzf equinox-linux-x86_64.tar.gz
cd equinox
./install.sh
```

The second line has to answer `OK`; if not, stop there.

Then open **Equinox** from your app menu, or type `equinox`. It installs for you only, without administrator rights.

Just looking? This opens a harmless demo with made-up updates. It changes nothing:

```sh
UPDATE_ALL_DEMO=tests/fixtures/demo.json equinox
```

To remove it: `./install.sh --remove`

### 🔄 Staying up to date

**Equinox updates itself, like everything else in its list.** When a new version is out, "Equinox" shows up there. It checks the download,
saves the version you have, puts the new one in its place and offers to restart. In History you can go back.

## 🤖 The assistant

If you have Claude Code, Codex, OpenCode, Pi, OMP or Antigravity on your computer, Equinox can ask it to read the update notes.
It answers in a sentence or two: fine, wait, or stop, and where it read that.

- **It only reads and judges.** It cannot run or change anything. Fixed rules have the last word.
- **It needs the internet.** The names and versions of waiting updates, their public notes, changed build files of community packages, and what you type to it
  go to the company behind the AI tool you chose. Your projects and files do not.
- **It asks you first.** Before anything is sent for the first time, Equinox asks whether the assistant may. It asks once and remembers your answer; a switch in Settings changes it.
- **After a yes it starts by itself** after every check, if such a tool is signed in.
- **It can be wrong.** Without an assistant everything is still shown, and you tick what you want.

## 🤝 Promises

- 🖐️ **You decide.** You see what will happen before it happens.
- 🔑 **One password, handled with care.** Asked once per run, passed only to the system's own `sudo`, never saved.
- 🐢 **No rush.** A new version waits a few days, unless it closes a confirmed security hole.
- 🔇 **Quiet.** Nothing runs in the background, nothing is counted, nobody is told that you use it.
- 🎯 **Honest.** If something could not be checked, it says so.

## 💡 Good to know

- **The system update wants automatic snapshots** (`snapper` with `snap-pac`). Without them there is no way back, so Equinox does not offer it.
- One system package alone cannot be put back; you go back to the snapshot in the start menu.
- Going back brings back a program, not settings that the newer version has already changed.
- Community packages (AUR) are looked up with `paru`. They are made by volunteers: only routine changes are done in the window; everything else waits for you.
- The web is searched for known problems only if a program called `web-search` is there. Otherwise the assistant is told that this part is missing.
- Tried on one real computer, in containers and in a virtual computer, all with CachyOS. Other relatives of Arch have not been tried.
- Saved copies of programs can get large. To keep them on another disk, make a link to a folder there: `ln -s /that/folder ~/.local/state/update-all/saved`.
- With the [Noctalia](https://noctalia.dev) shell a small ring can sit in your bar. Switch it on in the settings.

## 💬 Questions, ideas or problems?

[Open an issue](https://github.com/Tariq-Anjum/equinox/issues/new/choose) to report a problem or ask for something new. Everyone is welcome to do that.

Equinox is made and looked after by one person, so only the owner changes the files here. Pull requests are switched off;
good ideas from issues are added by the owner, with credit. See [CONTRIBUTING.md](CONTRIBUTING.md).

Found a security problem? Please report it [privately](SECURITY.md).

## 📄 Licence

Free to use, change and share under [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), as you like.
The icons come from [Tabler](https://tabler.io/icons) (MIT, see [their licence](assets/icons/LICENSE.txt)). Names and logos of other programs belong to their owners.

<details>
<summary><b>🛠️ For developers</b></summary>

<br>

Rust, GTK 4 and libadwaita. The technical name is `update-all`: that is the program, its folders and the second command.

To build it yourself instead of using the download:

```sh
sudo pacman -S --needed base-devel git rust gtk4 libadwaita glib2-devel pacman-contrib bubblewrap curl
git clone https://github.com/Tariq-Anjum/equinox && cd equinox && ./install.sh
```

```sh
cargo test --locked
cargo clippy --locked --all-targets
update-all help          # everything it can do in a terminal
scripts/shots.sh out     # a picture of every page, on a hidden screen
```

- The engine (`src/engine.rs`) runs plans made of typed steps, never a shell sentence from outside. `src/policy.rs` holds the rules.
- Only the few fixed commands in `src/admin.rs` can get administrator rights.
- A program installed by hand is one table in `catalog/tools.toml`. Your own go in `~/.config/update-all/tools.toml`.
- Choices and history are in `~/.local/state/update-all`.

</details>
