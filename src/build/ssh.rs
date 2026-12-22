//! Lend the user's SSH agent to one RUN step. The step can list keys and ask
//! for signatures. Every other request, such as adding or removing keys, is
//! refused here and never reaches the agent.
use super::{beneath, worker::Worker};
use anyhow::{ensure, Result};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::Path,
};

const FAILURE: [u8; 5] = [0, 0, 0, 1, 5];
const LIST_KEYS: u8 = 11;
const SIGN: u8 = 13;
/// The limit of OpenSSH's own agent.
const MAX_MESSAGE: usize = 256 * 1024;
const MAX_CLIENTS: usize = 64;

/// One length-prefixed message, or None at the end of the connection.
fn message(stream: &mut UnixStream) -> io::Result<Option<Vec<u8>>> {
    let mut size = [0; 4];
    match stream.read_exact(&mut size) {
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        result => result?,
    }
    let length = u32::from_be_bytes(size) as usize;
    if length == 0 || length > MAX_MESSAGE {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = size.to_vec();
    bytes.resize(4 + length, 0);
    stream.read_exact(&mut bytes[4..])?;
    Ok(Some(bytes))
}

/// A store's path can be longer than a socket's path may be.
fn connect(agent: &Path) -> io::Result<UnixStream> {
    let (Some(parent), Some(name)) = (agent.parent(), agent.file_name()) else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let parent = File::open(match parent.as_os_str().is_empty() {
        true => Path::new("."),
        false => parent,
    })?;
    UnixStream::connect(Path::new(&beneath::proc_path(&parent)).join(name))
}

fn serve(mut client: UnixStream, agent: &Path) -> io::Result<()> {
    let mut upstream = connect(agent)?;
    while let Some(request) = message(&mut client)? {
        if !matches!(request[4], LIST_KEYS | SIGN) {
            client.write_all(&FAILURE)?;
            continue;
        }
        upstream.write_all(&request)?;
        let Some(reply) = message(&mut upstream)? else {
            return Ok(());
        };
        client.write_all(&reply)?;
    }
    Ok(())
}

/// Answer until the returned process is dropped.
pub fn lend(listener: UnixListener, agent: &Path) -> Result<Worker> {
    ensure!(
        connect(agent).is_ok(),
        "cannot connect to the SSH agent at {agent:?}"
    );
    Worker::start::<()>(0, || {
        let clients = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| loop {
            use std::sync::atomic::Ordering::Relaxed;
            let (client, _) = listener.accept()?;
            if clients.fetch_add(1, Relaxed) >= MAX_CLIENTS {
                clients.fetch_sub(1, Relaxed);
                continue;
            }
            let clients = &clients;
            scope.spawn(move || {
                // A broken connection only concerns the program that made it.
                let _ = serve(client, agent);
                clients.fetch_sub(1, Relaxed);
            });
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn only_listing_and_signing_reach_the_agent() -> Result<()> {
        // Worker::start forks a single-threaded launcher. Keep other test
        // threads out of that process and start the fake agent after fork.
        const CHILD: &str = "BOLT_SSH_RELAY_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "build::ssh::tests::only_listing_and_signing_reach_the_agent",
                    "--test-threads=1",
                ])
                .env(CHILD, "1")
                .output()?;
            let stdout = String::from_utf8_lossy(&output.stdout);
            ensure!(
                output.status.success() && stdout.contains("1 passed"),
                "isolated SSH relay test failed: {stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return Ok(());
        }

        let base = std::env::temp_dir().join(format!("bolt-ssh-{}", std::process::id()));
        std::fs::create_dir(&base)?;
        let agent = UnixListener::bind(base.join("agent"))?;
        let lent = lend(UnixListener::bind(base.join("lent"))?, &base.join("agent"))?;
        let timeout = Some(Duration::from_secs(10));
        let responder = std::thread::spawn(move || -> io::Result<Vec<u8>> {
            drop(agent.accept()?); // lend's initial connection check
            let (mut upstream, _) = agent.accept()?;
            upstream.set_read_timeout(timeout)?;
            let mut forwarded = Vec::new();
            while let Some(request) = message(&mut upstream)? {
                forwarded.push(request[4]);
                upstream.write_all(&[0, 0, 0, 1, request[4]])?;
            }
            Ok(forwarded)
        });
        let mut client = UnixStream::connect(base.join("lent"))?;
        client.set_read_timeout(timeout)?;
        client.set_write_timeout(timeout)?;
        let mut ask = |kind: u8| -> Result<u8> {
            client.write_all(&[0, 0, 0, 2, kind, 0])?;
            Ok(message(&mut client)?.unwrap()[4])
        };
        assert_eq!(ask(LIST_KEYS)?, LIST_KEYS);
        assert_eq!(ask(SIGN)?, SIGN);
        // Add, remove all, lock, and an extension.
        for kind in [17, 19, 22, 27] {
            assert_eq!(ask(kind)?, 5);
        }
        client.write_all(&[255; 4])?;
        assert!(message(&mut client)?.is_none());
        assert_eq!(responder.join().unwrap()?, [LIST_KEYS, SIGN]);
        drop(lent);
        Ok(std::fs::remove_dir_all(base)?)
    }
}
