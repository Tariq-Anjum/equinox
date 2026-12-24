//! The exact steps of a plan, as they would be typed.
use super::*;

/// Would be shown as nothing, or could change how the rest looks.
pub(super) fn unseen(c: char) -> bool {
    !matches!(c, '\n' | '\'' | '"' | '\\') && c.escape_debug().len() > 1
}

/// One word of a command line. Quoted only when a shell would read it as something else.
fn word(text: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || "_@%+=:,./-".contains(c);
    // Line breaks stay as they are inside quotes. Whatever cannot be seen is spelled out.
    if !text.is_empty() && text.replace("{work}", "").chars().all(plain) {
        text.into()
    } else if text.chars().any(unseen) {
        format!("$'{}'", text.escape_debug())
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

fn line(argv: &[String]) -> String {
    argv.iter().map(|a| word(a)).collect::<Vec<_>>().join(" ")
}

fn path(p: &std::path::Path) -> String {
    word(&p.display().to_string())
}

fn paths(all: &[PathBuf]) -> String {
    all.iter().map(|p| path(p)).collect::<Vec<_>>().join(" ")
}

fn step(step: &Step) -> String {
    match step {
        Step::Run { argv, cwd: Some(dir) } => format!("Run in {}\n{}", path(dir), line(argv)),
        Step::Run { argv, cwd: None } => format!("Run {}", line(argv)),
        Step::Terminal { commands } => format!("In a terminal\n{}", commands.iter().map(|c| line(c)).collect::<Vec<_>>().join("\n")),
        Step::Admin(step) => format!("With your password\n{}", line(&admin::argv(step))),
        Step::Backup { paths: p } => format!("Back up {}", paths(p)),
        Step::Restore { transaction } => format!("Restore {}", word(transaction)),
        Step::Verify { transaction } => format!("Check the saved copy {}", word(transaction)),
        Step::Fetch { url, sha256, file } => format!("Download {} as {}\nCheck SHA-256 {}", word(url), word(file), word(sha256)),
        Step::Unpack { file } => format!("Unpack {}", word(file)),
        Step::Swap { from, to } => format!("Move {} to {}", word(from), path(to)),
        Step::Remove { paths: p } => format!("Remove {}", paths(p)),
        Step::Newest { version, .. } => format!("Stop unless {} is still the newest version", word(version)),
        Step::Git { dir, args } => format!("Run in {}\ngit {}", path(dir), line(args)),
        Step::Bring(n) => format!("Fetch {} from {}\ninto the work folder", word(&n.from), word(&n.address)),
        Step::Forward(n) => format!("Stop unless {} is still at {}, on {} and without unsaved changes\nMove it forward to {}", path(&n.folder), word(&n.head), word(&n.branch), word(&n.state)),
        Step::Expect { argv, cwd, prints } => format!("Stop unless {} in {} says {}", line(argv), path(cwd), word(prints)),
    }
}

pub(super) fn steps(plan: &Plan) -> String {
    let mut lines: Vec<_> = plan.steps.iter().enumerate().map(|(n, s)| format!("{}. {}", n + 1, step(s))).collect();
    if let Some(check) = &plan.check {
        lines.push(format!("Check {}", line(&check.argv)));
        lines.extend(check.contains.as_ref().map(|text| format!("Look for {}", word(text))));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::strings;

    #[test]
    fn only_what_needs_quotes_has_them() {
        for (text, want) in [
            ("x@1.2.3", "x@1.2.3"), ("@openai/codex", "@openai/codex"), ("{work}/a_b", "{work}/a_b"), ("/home/you/über", "/home/you/über"),
            ("", "''"), ("one argument", "'one argument'"), ("it's", r"'it'\''s'"), ("a\"b", "'a\"b'"), ("$HOME", "'$HOME'"), ("a;b", "'a;b'"), ("~/x", "'~/x'"), ("*", "'*'"),
            ("a\nb", "'a\nb'"), ("a\u{202e}b", r"$'a\u{202e}b'"),
        ] {
            assert_eq!(word(text), want);
        }
    }

    /// A shell reads back exactly the words that are run.
    #[test]
    fn a_shell_agrees() {
        let argv = strings(&["one", "two words", "it's \"x\"", "", "$HOME `id` \\", "a\nb", "#", "x=1"]);
        let said = crate::util::run_ok(&["/usr/bin/bash", "-c", &format!("printf '%s\\0' {}", line(&argv))], 5).unwrap();
        assert_eq!(said.split_terminator('\0').collect::<Vec<_>>(), argv);
    }

    #[test]
    fn steps_read_like_a_command_line() {
        let mut plan = crate::sources::new_plan(&policy::tests::update("npm", "x"), Action::Update, None, vec![
            Step::Run { argv: strings(&["npm", "install", "-g", "x@1.2.3"]), cwd: None },
            Step::Run { argv: strings(&["editor", "one argument"]), cwd: Some("/demo folder".into()) },
            Step::Backup { paths: vec!["/a/b".into(), "/a/c d".into()] },
            Step::Terminal { commands: vec![strings(&["paru", "-S", "x"])] },
            Step::Admin(Admin::OldPackages),
            Step::Expect { argv: strings(&["git", "status"]), cwd: "/a".into(), prints: String::new() },
        ]);
        plan.check = Some(Check { argv: strings(&["x", "--version"]), contains: Some("1.2.3".into()), exit: 0 });
        let want = "1. Run npm install -g x@1.2.3\n2. Run in '/demo folder'\neditor 'one argument'\n3. Back up /a/b '/a/c d'\n4. In a terminal\nparu -S x\n5. With your password\n/usr/bin/paccache -rk2\n\
            6. Stop unless git status in /a says ''\nCheck x --version\nLook for 1.2.3";
        assert_eq!(steps(&plan), want);
    }
}
