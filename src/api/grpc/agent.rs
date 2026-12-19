//! The client's SSH agents as local sockets. Only steps that mount an agent
//! connect to one, and the engine decides which requests pass.
use super::{
    session::Session,
    wire::{fields, send, Incoming, Message},
};
use anyhow::{ensure, Context, Result};
use bytes::Bytes;
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    task::JoinHandle,
};

const CHECK: &str = "/moby.sshforward.v1.SSH/CheckAgent";
const FORWARD: &str = "/moby.sshforward.v1.SSH/ForwardAgent";

/// Sockets that go away with this value.
pub struct Agents {
    directory: PathBuf,
    /// By ID, for the engine.
    pub sockets: Vec<(String, PathBuf)>,
    tasks: Vec<JoinHandle<()>>,
}

impl Agents {
    /// Offer those of the wanted agents that the client has.
    pub async fn open(base: &Path, session: &Session, wanted: &[String]) -> Result<Self> {
        let mut agents = Self {
            directory: base.join("build").join("sessions"),
            sockets: Vec::new(),
            tasks: Vec::new(),
        };
        for id in wanted {
            let message = Message::default().bytes(1, id.as_bytes());
            if session.ask(CHECK, &message).await.ok().flatten().is_none() {
                // A step that cannot do without it says so.
                continue;
            }
            agents.add(session, id)?;
        }
        Ok(agents)
    }

    fn add(&mut self, session: &Session, id: &str) -> Result<()> {
        static NUMBER: AtomicU64 = AtomicU64::new(0);
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        let name = format!("agent-{}-{number}", std::process::id());
        let path = self.directory.join(name);
        // A path that is too long for a socket is reachable through the
        // descriptor of its directory.
        let directory = super::session::private(&self.directory)?;
        let short = super::session::socket(&directory, path.file_name().context("no name")?);
        let listener = UnixListener::bind(&short).context("offering an SSH agent")?;
        self.sockets.push((id.to_owned(), path));
        let (session, id) = (session.clone(), id.to_owned());
        self.tasks.push(tokio::task::spawn_local(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (session, id) = (session.clone(), id.clone());
                tokio::task::spawn_local(async move {
                    // A broken connection only concerns the program that made it.
                    let _ = forward(&session, &id, stream).await;
                });
            }
        }));
        Ok(())
    }
}

impl Drop for Agents {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        for (_, path) in &self.sockets {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// One connection to the agent, until the client's side of it ends.
async fn forward(session: &Session, id: &str, stream: UnixStream) -> Result<()> {
    let (mut sender, response) = session.call(FORWARD, &[("buildkit.ssh.id", id)]).await?;
    let (mut input, mut output) = stream.into_split();
    let requests = tokio::task::spawn_local(async move {
        let mut buffer = vec![0; 32 << 10];
        loop {
            let count = input.read(&mut buffer).await?;
            if count == 0 {
                sender.send_data(Bytes::new(), true)?;
                return anyhow::Ok(());
            }
            send(&mut sender, &Message::default().bytes(1, &buffer[..count])).await?;
        }
    });
    let replies = async {
        let mut body = Incoming::new(response.await?.into_body());
        while let Some(message) = body.next().await? {
            let mut data = Vec::new();
            fields(&message, |number, value| {
                if number == 1 {
                    data.extend_from_slice(value.bytes()?);
                }
                Ok(())
            })?;
            ensure!(!data.is_empty(), "empty reply from the SSH agent");
            output.write_all(&data).await?;
        }
        Ok(())
    }
    .await;
    requests.abort();
    replies
}
