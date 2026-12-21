//! Engine commands and the background process that serves the pipe.
use crate::{
    guest::Guest,
    mux::{self, Endpoint, Link},
    pipe::{Listener, Pipe},
};
use std::{
    fs::{self, File},
    io::{self, Read},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT},
    System::{
        Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
        SystemInformation::GetSystemDirectoryW,
        Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW},
    },
};

const DOCKER: &str = r"\\.\pipe\bolt_engine";
const CONTROL: &str = r"\\.\pipe\bolt_engine_control";
const ADDRESS: &str = "npipe:////./pipe/bolt_engine";
const CLIENTS: usize = 512;
const START_LIMIT: Duration = Duration::from_secs(120);
const USAGE: &str =
    "usage: bolt-engine start | stop | restart | status [--json] | context create|use|rm";

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub fn command(args: Vec<String>) -> Result<()> {
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["start"] => start(),
        ["stop"] => stop(),
        ["restart"] => stop().and_then(|()| start()),
        ["status"] => {
            match ask("status")? {
                Some(_) => println!("running\nDOCKER_HOST={ADDRESS}"),
                None => println!("stopped"),
            }
            Ok(())
        }
        ["status", "--json"] => {
            let stopped = || serde_json::json!({"state": "stopped"}).to_string();
            println!("{}", ask("status")?.unwrap_or_else(stopped));
            Ok(())
        }
        // Docker's own command writes its configuration, and only on request.
        ["context", "create"] => docker(&[
            "context",
            "create",
            "bolt",
            "--description",
            "Bolt",
            "--docker",
            &format!("host={ADDRESS}"),
        ]),
        ["context", "use"] => docker(&["context", "use", "bolt"]),
        ["context", "rm"] => docker(&["context", "rm", "--force", "bolt"]),
        ["serve"] => serve(),
        _ => Err(USAGE.into()),
    }
}

fn docker(args: &[&str]) -> Result<()> {
    let status = Command::new("docker")
        .args(args)
        .status()
        .map_err(|_| "Install the Docker CLI first. Bolt does not include it.")?;
    if !status.success() {
        return Err(format!("docker {} failed", args[..2].join(" ")).into());
    }
    Ok(())
}

/// Only a missing pipe confirms that the engine is absent. A busy pipe
/// or dropped reply must not make restart reuse a running process.
fn ask(question: &str) -> io::Result<Option<String>> {
    let pipe = match Pipe::connect(CONTROL) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    pipe.write_all(question.as_bytes())?;
    let mut answer = vec![0; 4096];
    let size = pipe.read(&mut answer)?;
    if size == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(
        String::from_utf8(answer[..size].to_vec()).map_err(|_| io::ErrorKind::InvalidData)?,
    ))
}

fn folder() -> Result<PathBuf> {
    let data = std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA is not set")?;
    Ok(PathBuf::from(data).join("Bolt").join("Runtime"))
}

/// Never searched on PATH, as in Bolt Desktop.
fn wsl() -> Result<PathBuf> {
    let mut buffer = [0u16; 512];
    // SAFETY: the buffer is writable for its whole length.
    let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if length == 0 || length >= buffer.len() {
        return Err(io::Error::last_os_error().into());
    }
    Ok(PathBuf::from(String::from_utf16(&buffer[..length])?).join("wsl.exe"))
}

/// Windows hands every inheritable handle to a child, not only its own three.
/// The server would keep the pipe of a caller open that reads our output to
/// its end, so that caller would wait until the engine stops.
fn keep_own_streams() {
    for stream in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: an unset or closed handle only makes the call fail.
        unsafe { SetHandleInformation(GetStdHandle(stream), HANDLE_FLAG_INHERIT, 0) };
    }
}

fn start() -> Result<()> {
    if ask("status")?.is_some() {
        return Ok(());
    }
    let folder = folder()?;
    Guest::load(&folder)?;
    let path = folder.join("engine.log");
    let log = File::create(&path)?;
    keep_own_streams();
    let mut server = Command::new(std::env::current_exe()?)
        .arg("serve")
        // Do not keep the folder of the caller in use.
        .current_dir(&folder)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
        .spawn()?;
    let until = Instant::now() + START_LIMIT;
    while !matches!(ask("status"), Ok(Some(_))) {
        if server.try_wait()?.is_some() || Instant::now() > until {
            let _ = server.kill();
            let reason = fs::read_to_string(&path).unwrap_or_default();
            return Err(format!("the engine did not start. {}", reason.trim()).into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

fn stop() -> Result<()> {
    let until = Instant::now() + Duration::from_secs(30);
    let mut command = "stop";
    loop {
        match ask(command) {
            Ok(None) => return Ok(()),
            Ok(Some(_)) => command = "status",
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return Err(e.into()),
            Err(_) => {}
        }
        if Instant::now() >= until {
            return Err("could not confirm engine shutdown".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn launch(guest: &Guest) -> Result<Child> {
    let wsl = wsl()?;
    let command = |arguments: Vec<String>| {
        let mut command = Command::new(&wsl);
        command.args(arguments).creation_flags(CREATE_NO_WINDOW);
        command
    };
    let identity = command(guest.identity()).stdin(Stdio::null()).output()?;
    if !identity.status.success() || !guest.is(&identity.stdout) {
        return Err("This WSL guest is not the one that Bolt set up.".into());
    }
    let helper = std::env::current_exe()?.with_file_name("bolt-idmap");
    let helper = helper
        .to_str()
        .ok_or("Bolt's folder has an unsupported name.")?;
    Ok(command(guest.relay(helper))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?)
}

/// Runs in the background until somebody stops it or Linux ends.
fn serve() -> Result<()> {
    let started = Instant::now();
    let taken = "Another program or Windows account already uses Bolt's pipe name.";
    let mut clients = Listener::bind(DOCKER).map_err(|e| format!("{taken} {e}"))?;
    let guest = Guest::load(&folder()?)?;
    let mut linux = launch(&guest)?;
    let mut output = linux.stdout.take().ok_or("no output from WSL")?;
    let mut greeting = vec![0; mux::GREETING.len()];
    output
        .read_exact(&mut greeting)
        .ok()
        .filter(|()| greeting == mux::GREETING)
        .ok_or("Linux did not start Bolt's API server.")?;
    let link = Link::new(linux.stdin.take().ok_or("no input to WSL")?, CLIENTS);

    let (ended, end) = mpsc::channel::<&'static str>();
    let reader = (link.clone(), ended.clone());
    std::thread::spawn(move || {
        let _ = reader
            .0
            .run(output, || Err(io::ErrorKind::Unsupported.into()));
        let _ = reader.1.send("Linux ended the connection");
    });
    let boot = started.elapsed().as_millis();
    let mut control = Listener::bind(CONTROL)?;
    let status = link.clone();
    std::thread::spawn(move || loop {
        let Ok(client) = control.accept() else {
            continue;
        };
        let mut question = [0; 16];
        let size = client.read(&mut question).unwrap_or(0);
        let state = if &question[..size] == b"stop" {
            "stopping"
        } else {
            "running"
        };
        let answer = serde_json::json!({
            "state": state, "pid": std::process::id(), "bootMilliseconds": boot,
            "connections": status.active(), "dockerHost": ADDRESS,
        });
        let _ = client.write_all(answer.to_string().as_bytes());
        // Wait until the client has read the answer and closed its end.
        let _ = client.read(&mut question);
        if state == "stopping" {
            let _ = ended.send("");
        }
    });
    let clients_link = link.clone();
    std::thread::spawn(move || {
        let number = AtomicU32::new(1);
        loop {
            let Ok(client) = clients.accept() else {
                continue;
            };
            let (link, number) = (clients_link.clone(), number.fetch_add(1, Ordering::Relaxed));
            std::thread::spawn(move || link.open(number, Arc::new(client)));
        }
    });
    let reason = end.recv()?;
    // EOF lets the guest relay stop and reap its API server before the pipe
    // can be claimed by a new engine. Killing wsl.exe races that cleanup.
    while !link.close_guest_input() && linux.try_wait()?.is_none() {
        std::thread::sleep(Duration::from_millis(10));
    }
    linux.wait()?;
    if reason.is_empty() {
        return Ok(());
    }
    Err(reason.into())
}
