//! What a container must not reach outside of it: the keys of the account,
//! the virtual machine's host, and the terminal that Bolt was started from.
use std::{
    env, fs, io,
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Command, Output},
};

struct Place(PathBuf);

impl Place {
    /// A store with a test image that holds the probe.
    fn new() -> Self {
        let place = Self(env::temp_dir().join(format!("bolt-reach-{}", std::process::id())));
        // The probe lives apart from the store, which a bind may not overlap.
        fs::create_dir_all(place.0.join("probe")).unwrap();
        let target = format!("{}-unknown-linux-musl", env::consts::ARCH);
        let source = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/reach.rs");
        let build = Command::new("rustc")
            .args(["--edition", "2021", "--target", &target])
            .args(["-C", "linker=rust-lld", "-o"])
            .arg(place.0.join("probe/reach"))
            .arg(source)
            .output()
            .unwrap();
        assert!(build.status.success(), "{build:?}");
        let rootfs = env::var("BOLT_TEST_ROOTFS").unwrap();
        place.ok(&["import", "demo", &rootfs]);
        fs::write(
            place.0.join("allow.json"),
            r#"{"defaultAction":"SCMP_ACT_ALLOW"}"#,
        )
        .unwrap();
        place
    }

    /// A command whose session keyring holds a key, as after a login.
    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env("BOLT_HOME", self.0.join("store"))
            .env("BOLT", env!("CARGO_BIN_EXE_bolt"))
            .current_dir(&self.0);
        // SAFETY: the child makes three system calls before it starts.
        unsafe { command.pre_exec(|| add_key().map(drop)) };
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        let output = self.command(env!("CARGO_BIN_EXE_bolt")).args(args).output();
        output.unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.run(&["stop", "-t", "0", "app"]);
        let path = self.0.to_str().unwrap().to_owned();
        if !self.run(&["unshare", "rm", "-rf", &path]).status.success() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

/// Join a new session keyring and store a key in it. Returns its number.
fn add_key() -> io::Result<libc::c_long> {
    const SESSION: libc::c_long = -3;
    // SAFETY: the pointers name constants that outlive the calls.
    let key = unsafe {
        if libc::syscall(libc::SYS_keyctl, 1, std::ptr::null::<u8>()) < 0 {
            return Err(io::Error::last_os_error());
        }
        let (kind, name, value) = (c"user".as_ptr(), c"bolt-test".as_ptr(), c"secret".as_ptr());
        libc::syscall(libc::SYS_add_key, kind, name, value, 6, SESSION)
    };
    if key < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(key)
}

/// Runs `$BOLT run OPTIONS` in a shell on a terminal and reports whether the
/// shell finds typed input afterwards.
const SHELL: &str = r#"
    "$BOLT" run -v "$PWD/probe:/probe:ro" $OPTIONS demo /probe/reach 1
    read -r -t 1 -n 1 typed && echo "typed $typed"
    exit 0
"#;

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and the native musl target"]
fn containers_do_not_reach_keys_vsock_or_the_terminal() {
    let place = Place::new();
    let bind = format!("{}:/probe:ro", place.0.join("probe").display());
    // A key of the account that the container could link by its number.
    // SAFETY: the test thread gets a session keyring of its own.
    let key = add_key().unwrap().to_string();
    let probe = ["/probe/reach", &key];
    // The probe does find both keys when nothing isolates it.
    let host = place.command("./probe/reach").arg(&key).output().unwrap();
    let errors = String::from_utf8_lossy(&host.stderr).into_owned();
    let host = String::from_utf8(host.stdout).unwrap();
    // Some kernels refuse the link even outside a container (GitHub's runners
    // answer EACCES); the search for the key must work everywhere.
    assert!(host.starts_with("key\n"), "{host:?} {errors:?}");
    eprintln!("without a container: {host:?}");

    let modes = [
        &[][..],
        &["--read-only"],
        &["--cap-drop", "ALL"],
        &["--security-opt", "no-new-privileges"],
        &["--security-opt", "seccomp=unconfined"],
        &["--security-opt", "seccomp=allow.json"],
        &["--privileged"],
        &["--privileged", "--security-opt", "seccomp=allow.json"],
    ];
    for options in modes {
        let run = [&["run", "-v", &bind], options, &["demo"], &probe].concat();
        assert_eq!(place.ok(&run), "done\n", "{options:?}");

        let start = [&["run", "-d", "--name", "app", "-v", &bind], options].concat();
        place.ok(&[&start[..], &["demo", "sleep", "300"]].concat());
        let exec = place.ok(&[&["exec", "app"][..], &probe].concat());
        assert_eq!(exec, "done\n", "exec, {options:?}");
        place.ok(&["stop", "-t", "0", "app"]);

        let mut shell = place.command("script");
        shell.args(["-qec", "bash shell.sh", "/dev/null"]);
        fs::write(place.0.join("shell.sh"), SHELL).unwrap();
        let output = shell.env("OPTIONS", options.join(" ")).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).replace('\r', "");
        // Only the probe's character counts; the terminal may pass on an end of input.
        let typed = text.contains("typed #");
        assert!(text.contains("done\n") && !typed, "{options:?}: {text:?}");
    }
}
