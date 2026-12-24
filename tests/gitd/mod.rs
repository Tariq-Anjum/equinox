//! A git server for the tests here and those in src/.
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};

/// A real server with everything below a folder.
pub struct Server(Child, pub u16);

impl Server {
    pub fn new(root: &Path) -> Self {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut c = Command::new("git");
        c.args(["daemon", "--export-all", "--reuseaddr", "--listen=127.0.0.1"]).arg(format!("--port={port}")).arg(format!("--base-path={}", root.display())).arg(root);
        let child = c.stderr(Stdio::null()).spawn().unwrap();
        for _ in 0..100 {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        Self(child, port)
    }

    pub fn at(&self, name: &str) -> String {
        format!("git://127.0.0.1:{}/{name}", self.1)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // The daemon has a second process that would go on.
        drop(Command::new("pkill").args(["-P", &self.0.id().to_string()]).status());
        drop(self.0.kill());
        drop(self.0.wait());
    }
}
