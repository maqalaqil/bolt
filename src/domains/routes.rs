//! Remembers which port a name leads to. The server reports every change of a
//! container as an event, and any event makes all names unknown again. While
//! no event stream is open nothing is remembered.
use crate::client::Client;
use anyhow::Result;
use std::{
    collections::HashMap,
    io::Read,
    path::Path,
    sync::{Mutex, MutexGuard, PoisonError},
    thread,
    time::Duration,
};

const RETRY: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Known {
    following: bool,
    changes: u64,
    ports: HashMap<String, u16>,
}

impl Known {
    fn forget(&mut self, following: bool) {
        self.following = following;
        self.changes += 1;
        self.ports.clear();
    }
}

/// The state of the containers that an answer of the server belongs to.
#[derive(Clone, Copy)]
pub(super) struct Mark(Option<u64>);

#[derive(Default)]
pub(super) struct Routes(Mutex<Known>);

impl Routes {
    // No update leaves the map half changed, so a panic elsewhere is harmless.
    fn known(&self) -> MutexGuard<'_, Known> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn get(&self, name: &str) -> Option<u16> {
        self.known().ports.get(name).copied()
    }

    /// Take this before asking the server.
    pub(super) fn mark(&self) -> Mark {
        let known = self.known();
        Mark(known.following.then_some(known.changes))
    }

    /// Keep an answer unless something changed since the question.
    pub(super) fn keep(&self, name: &str, port: u16, mark: Mark) {
        let mut known = self.known();
        if known.following && mark.0 == Some(known.changes) {
            known.ports.insert(name.to_owned(), port);
        }
    }

    /// Follow the server for as long as this process lives. It can stop and
    /// start again meanwhile.
    pub(super) fn follow(&self, socket: &Path) -> ! {
        loop {
            // A server that is not running is normal. Requests report it.
            let _ = self.events(socket);
            self.known().forget(false);
            thread::sleep(RETRY);
        }
    }

    fn events(&self, socket: &Path) -> Result<()> {
        let mut client = Client::new(socket, None);
        let mut events = client.send("GET", "/v1.44/events", None)?.success()?;
        self.known().forget(true);
        let mut data = [0; 4096];
        while events.read(&mut data)? > 0 {
            self.known().forget(true);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_answers_to_the_current_state_are_kept() {
        let routes = Routes::default();
        routes.keep("web", 1, routes.mark());
        assert_eq!(routes.get("web"), None, "nothing reports changes yet");

        let before = routes.mark();
        routes.known().forget(true);
        routes.keep("web", 1, before);
        assert_eq!(routes.get("web"), None, "asked before the stream opened");

        let current = routes.mark();
        routes.keep("web", 2, current);
        assert_eq!(routes.get("web"), Some(2));
        routes.known().forget(true);
        assert_eq!(routes.get("web"), None, "a container changed");
        routes.keep("web", 2, current);
        assert_eq!(routes.get("web"), None, "a late answer is old");

        routes.keep("web", 3, routes.mark());
        routes.known().forget(false);
        assert_eq!(routes.get("web"), None, "the server is gone");
    }
}
