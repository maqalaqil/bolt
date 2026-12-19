//! An SSH server and an agent of this test, for the user who runs it.
use std::{
    fs,
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

pub struct Ssh {
    directory: PathBuf,
    pub agent: PathBuf,
    /// `ssh://user@host:port`, for an absolute path to follow.
    pub address: String,
    server: Child,
    keys: Child,
}

fn done(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(output.status.success(), "{command:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn eventually(ready: impl Fn() -> bool) {
    for _ in 0..500 {
        if ready() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("the SSH programs did not start");
}

impl Ssh {
    pub fn start(directory: PathBuf) -> Self {
        fs::create_dir(&directory).unwrap();
        let agent = directory.join("agent");
        for name in ["host", "user"] {
            let path = directory.join(name);
            done(
                Command::new("ssh-keygen")
                    .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                    .arg(path),
            );
        }
        let keys = Command::new("ssh-agent")
            .args(["-D", "-a"])
            .arg(&agent)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        eventually(|| agent.exists());
        done(
            Command::new("ssh-add")
                .arg("-q")
                .arg(directory.join("user"))
                .env("SSH_AUTH_SOCK", &agent),
        );
        // Ask the system for a free port. The server cannot do that itself.
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let config = format!(
            "ListenAddress 127.0.0.1\nPort {port}\nHostKey {0}/host\nPidFile none\n\
             AuthorizedKeysFile {0}/user.pub\nStrictModes no\nUsePAM no\n\
             PasswordAuthentication no\nKbdInteractiveAuthentication no\n",
            directory.display()
        );
        fs::write(directory.join("config"), config).unwrap();
        let server = Command::new("/usr/sbin/sshd")
            .args(["-D", "-e", "-f"])
            .arg(directory.join("config"))
            .stderr(fs::File::create(directory.join("log")).unwrap())
            .spawn()
            .unwrap();
        eventually(|| TcpStream::connect(("127.0.0.1", port)).is_ok());
        let user = done(Command::new("id").arg("-un"));
        Self {
            directory,
            agent,
            address: format!("ssh://{user}@127.0.0.1:{port}"),
            server,
            keys,
        }
    }

    /// Give the server another key.
    pub fn change_host_key(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
        fs::copy(self.directory.join("user"), self.directory.join("host")).unwrap();
        let config = self.directory.join("config");
        self.server = Command::new("/usr/sbin/sshd")
            .args(["-D", "-f"])
            .arg(config)
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let port = self.address.rsplit(':').next().unwrap().parse().unwrap();
        eventually(|| TcpStream::connect(("127.0.0.1", port)).is_ok());
    }
}

/// A repository with one commit of this directory.
pub fn commit(directory: &Path) {
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["add", "-A"],
        &["commit", "-q", "-m", "one"],
    ] {
        done(
            Command::new("git")
                .current_dir(directory)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args),
        );
    }
}

impl Drop for Ssh {
    fn drop(&mut self) {
        for child in [&mut self.server, &mut self.keys] {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
