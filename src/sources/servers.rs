//! Which servers may be asked while looking. A folder can name any address, so what it says counts for nothing here: only the address itself and what the
//! owner demonstrably uses do.
use super::git::Address;
use crate::util::*;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leave {
    /// One that everybody knows, over a line nobody else can read or change.
    WellKnown,
    /// Among the servers the owner's ssh knows, or he has a sign-in for exactly this one.
    Used,
    /// He said yes on its page.
    Allowed,
    /// No, until he does: anybody on the way could read and change what is said.
    Open,
    /// No: this computer or the own network, where a stranger's address has no business.
    Near,
    /// No: nobody here is known to use it.
    Stranger,
}

impl Leave {
    pub fn asks(self) -> bool {
        matches!(self, Leave::WellKnown | Leave::Used | Leave::Allowed)
    }

    pub fn words(self, server: &str) -> String {
        match self {
            Leave::WellKnown => format!("{server} is a well-known server, so it is asked."),
            Leave::Used => format!("{server} is asked, because you use it on this computer already."),
            Leave::Allowed => format!("{server} is asked, because you said yes to it."),
            Leave::Open => format!("{server} waits for your yes. Its address is one without protection (http or git), so it was not asked."),
            Leave::Near => format!("{server} waits for your yes. It is on this computer or in your own network, so it was not asked."),
            Leave::Stranger => format!("{server} waits for your yes. Nothing here shows that you use this server, so it was not asked."),
        }
    }
}

/// What this computer says about the servers its owner uses.
#[derive(Default)]
pub struct Owner {
    /// Servers he said yes to, exactly as in their addresses.
    pub yes: Vec<String>,
    /// Server and account of each sign-in of GitHub's and GitLab's own programs.
    pub accounts: Vec<(String, String)>,
    /// Servers with a sign-in in his global git settings.
    pub sign_ins: Vec<String>,
}

impl Owner {
    pub fn of_this_computer(yes: &[String]) -> Self {
        let global = run(&["git", "config", "--global", "--includes", "--list", "-z"], 10).map_or(String::new(), |o| o.out);
        Self { yes: yes.to_vec(), accounts: accounts(), sign_ins: sign_ins(&global) }
    }

    pub fn leave(&self, a: &Address) -> Leave {
        let (name, port) = place(&a.host);
        let same = |host: &String| host.eq_ignore_ascii_case(&a.host);
        let ssh = || over_ssh(&a.ask, name, port);
        // An address over ssh can hold a name of the owner's own for a server.
        let own = if a.is_ssh() { ssh() } else { None };
        let real = own.as_ref().map_or(name, |s| s.name.as_str());
        decide(a, real, self.yes.iter().any(same), &|| self.sign_ins.iter().any(same) || self.accounts.iter().any(|(host, _)| same(host)) || own.as_ref().map_or_else(|| ssh().is_some_and(|s| s.is(name) && s.known()), Ssh::known))
    }
}

/// `real`: the server's name after the owner's own ssh settings.
fn decide(a: &Address, real: &str, yes: bool, used: &dyn Fn() -> bool) -> Leave {
    if yes {
        Leave::Allowed
    } else if a.is_open() {
        Leave::Open
    } else if near(real) {
        Leave::Near
    } else if a.is_well_known() || a.is_ssh() && Address::well_known(real) {
        Leave::WellKnown
    } else if used() {
        Leave::Used
    } else {
        Leave::Stranger
    }
}

/// Name and port of `name:22` or `[::1]:22`.
fn place(host: &str) -> (&str, Option<&str>) {
    let (name, port) = match host.rsplit_once(':') {
        Some((name, port)) if !port.contains(']') => (name, Some(port)),
        _ => (host, None),
    };
    (name.trim_start_matches('[').trim_end_matches(']'), port.filter(|p| !p.is_empty()))
}

fn near(name: &str) -> bool {
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    if let Ok(ip) = name.parse::<IpAddr>() {
        return near_number(ip);
    }
    let last = name.rsplit('.').next().unwrap_or("");
    // No name on the internet is without a dot or ends with a number: `127.1` and `0x7f000001` are this computer in an unusual spelling.
    !name.contains('.') || last.starts_with(|c: char| c.is_ascii_digit()) || ["localhost", "localdomain", "local", "lan", "internal", "intranet", "private", "home", "corp", "arpa"].contains(&last)
}

fn near_number(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => near_v4(ip),
        IpAddr::V6(ip) => ip.to_ipv4_mapped().map_or_else(|| !on_the_internet(ip), near_v4),
    }
}

fn near_v4(ip: Ipv4Addr) -> bool {
    // 100.64.0.0/10 is what providers and private networks such as Tailscale hand out.
    let [a, b, ..] = ip.octets();
    a == 0 || a >= 224 || a == 100 && (64..128).contains(&b) || ip.is_private() || ip.is_loopback() || ip.is_link_local()
}

/// 2000::/3, without 2002::/16 and 2001::/32, which can hold a near number inside.
fn on_the_internet(ip: Ipv6Addr) -> bool {
    let [a, b, ..] = ip.segments();
    a & 0xe000 == 0x2000 && a != 0x2002 && (a, b) != (0x2001, 0)
}

/// Where the owner's ssh would really go, and which files name the servers it knows.
struct Ssh {
    name: String,
    /// As in the list of known servers.
    listed: String,
    lists: Vec<String>,
}

fn over_ssh(ask: &str, name: &str, port: Option<&str>) -> Option<Ssh> {
    // Of another kind of address the port is not that of ssh.
    let port = port.filter(|_| ask.starts_with("ssh://"));
    let mut argv = vec!["ssh", "-G"];
    argv.extend(port.iter().flat_map(|p| ["-p", p]));
    argv.extend(["--", name]);
    run_ok(&argv, 10).ok().map(|said| ssh_in(&said, name))
}

fn ssh_in(said: &str, name: &str) -> Ssh {
    let of = |key: &str| said.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(' ')).filter(|v| !v.is_empty());
    let real = of("hostname").unwrap_or(name).to_owned();
    let listed = of("hostkeyalias").unwrap_or(&real);
    let listed = of("port").filter(|p| *p != "22").map_or(listed.to_owned(), |p| format!("[{listed}]:{p}"));
    Ssh { listed, lists: of("userknownhostsfile").map_or(vec![], |f| f.split(' ').map(str::to_owned).collect()), name: real }
}

impl Ssh {
    /// The name means the same server everywhere, not one that only the owner's ssh calls so.
    fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name) && place(&self.listed).0.eq_ignore_ascii_case(name)
    }

    /// `ssh-keygen` also finds names that are only there as a checksum.
    fn known(&self) -> bool {
        self.lists.iter().filter(|f| Path::new(f).is_file()).any(|f| run(&["ssh-keygen", "-F", &self.listed, "-f", f], 10).is_ok_and(|o| o.code == 0 && !o.out.is_empty()))
    }
}

/// The servers with a sign-in of their own in the text of `git config --list -z`. Only their names are kept.
fn sign_ins(global: &str) -> Vec<String> {
    let server = |entry: &str| {
        let (key, value) = entry.split_once('\n')?;
        let (server, what) = key.strip_prefix("credential.").or(key.strip_prefix("http."))?.rsplit_once('.')?;
        let signs_in = ["helper", "username", "extraheader", "sslcert", "cookiefile"].contains(&what) && !value.is_empty();
        let server = server.strip_prefix("https://").or((!server.contains("://")).then_some(server))?.split('/').next()?;
        signs_in.then_some(server.rsplit('@').next()?.to_owned())
    };
    global.split('\0').filter_map(server).collect()
}

/// (server, account) of every sign-in of GitHub's and GitLab's own programs on this computer. Only these two words are taken from their files.
fn accounts() -> Vec<(String, String)> {
    let read = |file: &str| std::fs::read_to_string(home().join(file)).map_or(vec![], |t| accounts_in(&t));
    [".config/gh/hosts.yml", ".config/glab-cli/config.yml"].into_iter().flat_map(read).collect()
}

fn accounts_in(text: &str) -> Vec<(String, String)> {
    let (mut server, mut all) = (String::new(), vec![]);
    for line in text.lines() {
        let Some((k, v)) = line.trim().split_once(':') else { continue };
        let (k, v) = (k.trim_matches(['"', '\'']), v.trim().trim_matches(['"', '\'']));
        if v.is_empty() && k.contains('.') && !k.contains(' ') {
            server = k.to_lowercase();
        } else if ["user", "username"].contains(&k) && !v.is_empty() && !server.is_empty() {
            all.push((server.clone(), v.to_lowercase()));
        }
    }
    all.dedup();
    all
}

#[cfg(test)]
mod tests {
    use super::super::git::Remote;
    use super::*;

    fn address(a: &str) -> Address {
        if let Remote::Server(a) = Remote::of(a, Path::new("/")) { a } else { panic!("{a}") }
    }

    #[test]
    fn only_well_known_or_used_servers_are_asked() {
        let by = |a: &str, yes: bool, used: bool| {
            let a = address(a);
            decide(&a, place(&a.host).0, yes, &|| used)
        };
        for a in [
            "https://github.com/a/b", "git@github.com:a/b", "ssh://git@ssh.github.com:443/a/b", "https://gitlab.com/a/b", "ssh://git@altssh.gitlab.com:443/a/b", "https://bitbucket.org/a/b", "https://me@dev.azure.com/o/p/_git/r",
            "git@ssh.dev.azure.com:v3/o/p/r", "https://org.visualstudio.com/p/_git/r", "org@vs-ssh.visualstudio.com:v3/o/p/r", "https://codeberg.org/a/b", "git@git.sr.ht:~a/b",
        ] {
            assert_eq!(by(a, false, false), Leave::WellKnown, "{a}");
        }
        for a in ["https://git.example.org/a/b", "git@git.example.org:a/b", "https://github.com.example.org/a/b", "https://evilgithub.com/a/b", "https://evilvisualstudio.com/p/_git/r", "https://github.com@example.org/a/b", "https://8.8.8.8/a/b", "https://[2606:4700::1111]/a/b"] {
            assert_eq!((by(a, false, false), by(a, false, true), by(a, true, false)), (Leave::Stranger, Leave::Used, Leave::Allowed), "{a}");
        }
        // Whoever uses it: without protection it waits, also at a well-known server.
        for a in ["http://github.com/a/b", "http://git.example.org/a/b", "git://git.example.org/a/b", "http://127.0.0.1/a/b"] {
            assert_eq!((by(a, false, true), by(a, true, true)), (Leave::Open, Leave::Allowed), "{a}");
        }
        for host in [
            "localhost", "127.0.0.1", "127.1", "2130706433", "0x7f.1", "0.0.0.0", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.169.254", "100.100.1.1", "[::1]", "[::]", "[fd00::1]", "[fe80::1]", "[::ffff:10.0.0.1]", "[2002:a00:1::]", "nas", "gitea.lan",
            "pc.local", "git.home.arpa", "x.localhost", "LOCALHOST.",
        ] {
            assert_eq!((by(&format!("https://{host}/a/b"), false, true), by(&format!("ssh://git@{host}:2222/a/b"), true, true)), (Leave::Near, Leave::Allowed), "{host}");
        }
        // Every answer has words of its own that name the server, and those that wait say so.
        let all = [Leave::WellKnown, Leave::Used, Leave::Allowed, Leave::Open, Leave::Near, Leave::Stranger];
        let words = all.map(|l| l.words("git.example.org"));
        assert!(words.iter().enumerate().all(|(n, w)| w.contains("git.example.org") && !words[..n].contains(w)));
        assert!(all.iter().zip(&words).all(|(l, w)| l.asks() != w.contains("waits for your yes")));
    }

    #[test]
    fn a_yes_is_for_exactly_one_server() {
        let owner = Owner { yes: vec!["git.example.org:8443".into()], ..Owner::default() };
        for (a, leave) in [("https://GIT.example.org:8443/a/b", Leave::Allowed), ("https://git.example.org/a/b", Leave::Stranger), ("https://x.git.example.org:8443/a/b", Leave::Stranger)] {
            assert_eq!(owner.leave(&address(a)), leave, "{a}");
        }
    }

    #[test]
    fn a_sign_in_shows_that_a_server_is_used() {
        let global = "user.name\nMe\0credential.helper\nstore\0credential.https://git.example.org.helper\n!x\0credential.https://me@two.example.org:8443/a.username\nme\0credential.https://reset.example.org.helper\n\0\
            credential.http://open.example.org.helper\nx\0http.https://three.example.org.extraheader\nAuthorization: s3cret\0http.https://proxy.example.org.sslverify\nfalse\0core.bare";
        let sign_ins = sign_ins(global);
        assert_eq!(sign_ins, ["git.example.org", "two.example.org:8443", "three.example.org"]);
        let owner = Owner { sign_ins, accounts: vec![("gitlab.example.org".into(), "me".into())], ..Owner::default() };
        for (a, leave) in [
            ("https://git.example.org/a/b", Leave::Used), ("https://two.example.org:8443/a/b", Leave::Used), ("https://two.example.org/a/b", Leave::Stranger), ("https://gitlab.example.org/a/b", Leave::Used),
            ("https://other.example.org/a/b", Leave::Stranger), ("http://git.example.org/a/b", Leave::Open),
        ] {
            assert_eq!(owner.leave(&address(a)), leave, "{a}");
        }
        let gh = "github.com:\n    users:\n        Me:\n            oauth_token: gho_x\n    git_protocol: https\n    user: Me\n    oauth_token: gho_x\n";
        assert_eq!(accounts_in(gh), [("github.com".to_owned(), "me".to_owned())]);
        assert_eq!(accounts_in("host: gitlab.com\nhosts:\n    gitlab.com:\n        token: glpat-x\n        user: me\n    git.example.org:\n        username: Other\n"), [("gitlab.com".to_owned(), "me".to_owned()), ("git.example.org".to_owned(), "other".to_owned())]);
    }

    #[test]
    fn a_server_that_ssh_knows_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("known_hosts").display().to_string();
        let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";
        std::fs::write(&list, format!("git.example.org {key}\n[port.example.org]:2222 {key}\n")).unwrap();
        let known = |listed: &str| Ssh { name: listed.into(), listed: listed.into(), lists: vec!["/nowhere".into(), list.clone()] }.known();
        for hashed in [false, true] {
            if hashed {
                run_ok(&["ssh-keygen", "-H", "-f", &list], 10).unwrap();
                assert!(!std::fs::read_to_string(&list).unwrap().contains("example"));
            }
            assert_eq!(["git.example.org", "[port.example.org]:2222", "port.example.org", "example.org"].map(known), [true, true, false, false], "{hashed}");
        }
        // What the owner's own settings make of a name.
        let said = "host work\nhostname git.example.org\nport 2222\nuserknownhostsfile /a /b\n";
        let ssh = ssh_in(said, "work");
        assert_eq!((ssh.name.as_str(), ssh.listed.as_str(), ssh.lists.len()), ("git.example.org", "[git.example.org]:2222", 2));
        assert_eq!(ssh_in("hostname 1.2.3.4\nport 22\nhostkeyalias git\n", "x").listed, "git");
        // Over https the owner's name for a server leads to somebody else.
        assert!(ssh.is("git.example.org") && !ssh.is("work") && !ssh_in("hostname a.org\nhostkeyalias git.example.org\n", "a.org").is("a.org"));
        // Such a name leads to a well-known server, or into the own network.
        let work = address("git@work:a/b");
        assert_eq!((decide(&work, "github.com", false, &|| false), decide(&work, "10.0.0.1", false, &|| true)), (Leave::WellKnown, Leave::Near));
    }
}
