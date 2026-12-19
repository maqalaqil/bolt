//! `bolt login` and `bolt logout`. Credentials are checked with the registry
//! and then kept where Docker's client and its credential helpers keep them.
use super::{auth, client, http::Client, settings::Settings, Credentials};
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, BufRead, BufReader, IsTerminal, Read, Write},
    os::fd::AsRawFd,
};

const LOGIN: &str = "usage: bolt login [-u USER] [-p PASSWORD | --password-stdin] [REGISTRY]";
const LOGOUT: &str = "usage: bolt logout [REGISTRY]";
const MAX_SECRET: u64 = 64 * 1024;

/// The registry in an address as users write it, such as a full URL.
pub(crate) fn registry(address: &str) -> Result<String> {
    let host = address
        .split_once("://")
        .map_or(address, |(_, rest)| rest)
        .split('/')
        .next()
        .unwrap_or_default();
    if matches!(
        host,
        "" | "docker.io" | "index.docker.io" | "registry-1.docker.io"
    ) {
        return Ok("docker.io".into());
    }
    super::http::Origin::parse(true, host)
        .with_context(|| format!("invalid registry address {address:?}"))?;
    Ok(host.to_owned())
}

/// Echo is off while this exists.
struct Hidden(File, libc::termios);

impl Hidden {
    fn new(terminal: File) -> io::Result<Self> {
        // SAFETY: tcgetattr initializes the settings on success, and only a
        // copy of them is changed.
        unsafe {
            let mut saved = std::mem::zeroed();
            if libc::tcgetattr(terminal.as_raw_fd(), &mut saved) < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut hidden: libc::termios = saved;
            hidden.c_lflag &= !libc::ECHO;
            hidden.c_lflag |= libc::ECHONL;
            if libc::tcsetattr(terminal.as_raw_fd(), libc::TCSAFLUSH, &hidden) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(terminal, saved))
        }
    }
}

impl Drop for Hidden {
    fn drop(&mut self) {
        // SAFETY: restores the unmodified settings of the same terminal.
        unsafe { libc::tcsetattr(self.0.as_raw_fd(), libc::TCSAFLUSH, &self.1) };
    }
}

fn line(input: impl Read) -> Result<String> {
    let mut text = String::new();
    BufReader::new(input.take(MAX_SECRET)).read_line(&mut text)?;
    Ok(text.trim_end_matches(['\r', '\n']).to_owned())
}

fn ask(question: &str, hidden: bool) -> Result<String> {
    ensure!(
        io::stdin().is_terminal(),
        "no terminal to ask for a user name or password, use -u and --password-stdin"
    );
    let terminal = File::options()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .context("opening the terminal")?;
    write!(&terminal, "{question}: ")?;
    if hidden {
        let _restore = Hidden::new(terminal.try_clone()?)?;
        line(&terminal)
    } else {
        line(&terminal)
    }
}

#[derive(Default)]
struct Options {
    user: Option<String>,
    password: Option<String>,
    stdin: bool,
    address: Option<String>,
}

impl Options {
    fn parse(args: Vec<OsString>) -> Result<Self> {
        let mut options = Self::default();
        let mut args = args
            .into_iter()
            .map(|arg| arg.into_string().ok().context(LOGIN));
        while let Some(arg) = args.next() {
            let arg = arg?;
            let (name, mut inline) = match arg.split_once('=') {
                Some((name, value)) if name.starts_with("--") => {
                    (name.to_owned(), Some(value.to_owned()))
                }
                _ => (arg, None),
            };
            let mut value = || match inline.take() {
                Some(value) => Ok(value),
                None => args.next().context(LOGIN)?,
            };
            match name.as_str() {
                "-u" | "--username" => options.user = Some(value()?),
                "-p" | "--password" => options.password = Some(value()?),
                "--password-stdin" if inline.is_none() => options.stdin = true,
                _ if name.starts_with('-') || options.address.is_some() => bail!("{LOGIN}"),
                _ => options.address = Some(name),
            }
        }
        ensure!(
            !(options.stdin && options.password.is_some()),
            "--password and --password-stdin are mutually exclusive"
        );
        ensure!(
            !options.stdin || options.user.is_some(),
            "--password-stdin needs --username"
        );
        Ok(options)
    }
}

pub(crate) fn login(args: Vec<OsString>) -> Result<i32> {
    let options = Options::parse(args)?;
    let registry = registry(options.address.as_deref().unwrap_or_default())?;
    let user = match options.user {
        Some(user) => user,
        None => ask("Username", false)?,
    };
    let password = match options.password {
        Some(password) => {
            eprintln!("bolt: other users can see -p in the process list, use --password-stdin");
            password
        }
        None if options.stdin => {
            let mut text = String::new();
            io::stdin()
                .lock()
                .take(MAX_SECRET)
                .read_to_string(&mut text)?;
            text.trim_end_matches(['\r', '\n']).to_owned()
        }
        None => ask("Password", true)?,
    };
    ensure!(
        !user.is_empty() && !password.is_empty(),
        "user name and password must not be empty"
    );
    ensure!(!user.contains(':'), "a user name cannot contain a colon");
    let credentials = Credentials::Password {
        user: user.clone(),
        password: password.clone(),
    };
    let client = Client::new(Settings::load()?);
    client::check(&client, &registry, &credentials)
        .with_context(|| format!("login to {registry}"))?;
    if let Some(path) = auth::save(&registry, &user, &password)? {
        eprintln!(
            "bolt: the password is stored unencrypted in {}, configure a credential helper to avoid that",
            path.display()
        );
    }
    println!("Login Succeeded");
    Ok(0)
}

pub(crate) fn logout(args: Vec<OsString>) -> Result<i32> {
    let address = match args.as_slice() {
        [] => "",
        [address] => address.to_str().context(LOGOUT)?,
        _ => bail!("{LOGOUT}"),
    };
    ensure!(!address.starts_with('-'), "{LOGOUT}");
    let registry = registry(address)?;
    if auth::erase(&registry)? {
        println!("Removed login credentials for {registry}");
    } else {
        println!("Not logged in to {registry}");
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_name_their_registry() -> Result<()> {
        for (address, expected) in [
            ("", "docker.io"),
            ("https://index.docker.io/v1/", "docker.io"),
            ("registry.example:5000", "registry.example:5000"),
            ("https://registry.example/v2/", "registry.example"),
            ("localhost:5000", "localhost:5000"),
        ] {
            assert_eq!(registry(address)?, expected);
        }
        assert!(registry("bad host").is_err());
        Ok(())
    }

    #[test]
    fn login_options_are_complete_and_unambiguous() {
        let parse = |args: &[&str]| Options::parse(args.iter().map(Into::into).collect());
        let options = parse(&["-u", "me", "--password-stdin", "host:5000"]).unwrap();
        assert_eq!(options.user.as_deref(), Some("me"));
        assert_eq!(options.address.as_deref(), Some("host:5000"));
        assert!(options.stdin);
        let options = parse(&["--username=me", "--password=a=b"]).unwrap();
        assert_eq!(options.password.as_deref(), Some("a=b"));
        for bad in [
            &["--password-stdin"][..],
            &["-u"],
            &["-u", "me", "-p", "x", "--password-stdin"],
            &["a", "b"],
            &["--other"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }
}
